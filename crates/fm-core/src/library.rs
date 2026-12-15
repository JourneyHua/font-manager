//! Location snapshots are disposable. Favorites and projects refer to content IDs.
use crate::{AppPaths, FontFace, FontOrigin, Workspace, scan};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::UNIX_EPOCH,
};
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    #[serde(default)]
    pub metadata_version: u8,
    pub size: u64,
    pub modified: u128,
    pub faces: Vec<FontFace>,
    pub offline: bool,
}
#[derive(Debug, Clone, Default)]
pub struct Library {
    pub faces: BTreeMap<String, FontFace>,
    pub locations: HashMap<String, Vec<(PathBuf, FontOrigin)>>,
    pub groups: BTreeMap<String, Vec<String>>,
    pub terms: HashMap<String, String>,
    pub offline: Vec<PathBuf>,
    pub issues: Vec<String>,
}
impl Library {
    pub fn from_records(records: &HashMap<String, Record>) -> Self {
        let mut lib = Self::default();
        let mut rows: Vec<_> = records.iter().filter(|(_, r)| !r.offline).collect();
        rows.sort_by_key(|(key, r)| {
            (
                r.faces.first().map(|f| match f.origin {
                    FontOrigin::Archive => 0,
                    FontOrigin::SystemInstalled | FontOrigin::UserInstalled => 1,
                    _ => 2,
                }),
                *key,
            )
        });
        for (_, r) in rows {
            lib.extend(r.faces.iter().cloned());
        }
        lib
    }
    pub fn extend(&mut self, faces: impl IntoIterator<Item = FontFace>) {
        for f in faces {
            let locations = self.locations.entry(f.sha256.clone()).or_default();
            if !locations.iter().any(|(p, _)| p == &f.path) {
                locations.push((f.path.clone(), f.origin));
            }
            if self.faces.contains_key(&f.id) {
                continue;
            }
            self.terms.insert(
                f.id.clone(),
                format!(
                    "{} {} {} {} {} {} {}",
                    f.family,
                    f.full_name,
                    f.subfamily,
                    f.version,
                    f.manufacturer,
                    f.aliases.join(" "),
                    f.path.display()
                )
                .to_lowercase(),
            );
            self.groups
                .entry(f.family.to_lowercase())
                .or_default()
                .push(f.id.clone());
            self.faces.insert(f.id.clone(), f);
        }
    }
    pub fn installed(&self, hash: &str) -> bool {
        self.locations.get(hash).is_some_and(|v| {
            v.iter()
                .any(|(_, o)| matches!(o, FontOrigin::UserInstalled | FontOrigin::SystemInstalled))
        })
    }
    pub fn roots(
        paths: &AppPaths,
        w: &Workspace,
        mut roots: Vec<(PathBuf, FontOrigin)>,
    ) -> Vec<(PathBuf, FontOrigin)> {
        roots.push((paths.archive.clone(), FontOrigin::Archive));
        roots.push((paths.downloads.clone(), FontOrigin::Downloaded));
        roots.extend(w.folders.iter().cloned().map(|p| (p, FontOrigin::Folder)));
        roots
    }
}
pub fn stamp(path: &Path) -> Option<(u64, u128)> {
    let m = fs::symlink_metadata(path).ok()?;
    if !m.is_file() || scan::is_reparse_or_symlink(&m) {
        return None;
    }
    Some((
        m.len(),
        m.modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_nanos(),
    ))
}

pub struct Refresh {
    pub library: Library,
    pub records: HashMap<String, Record>,
    pub changed: bool,
    pub hashed: HashSet<String>,
}

/// Keep file I/O bounded even when the library contains thousands of files.
/// The caller owns all index updates and receives results as they become ready.
fn parallel_scan<T: Sync, U: Send>(
    jobs: &[T],
    cancel: &AtomicBool,
    scan: impl Fn(&T) -> U + Sync,
    mut apply: impl FnMut(&T, U),
) {
    let count = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(6)
        .min(jobs.len());
    if count == 0 {
        return;
    }
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        let (tx, rx) = mpsc::sync_channel(count);
        for _ in 0..count {
            let (tx, next, scan) = (tx.clone(), &next, &scan);
            scope.spawn(move || {
                while !cancel.load(Ordering::Relaxed) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else { break };
                    if tx.send((i, scan(job))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for (i, result) in rx {
            apply(&jobs[i], result);
        }
    });
}

struct PendingFile {
    path: PathBuf,
    key: String,
    origin: FontOrigin,
    ext: String,
    size: u64,
    modified: u128,
}

impl Library {
    pub fn verify_contents(
        &self,
        already: &HashSet<String>,
        cancel: &AtomicBool,
    ) -> (HashSet<String>, HashSet<String>) {
        let mut seen = HashSet::new();
        let jobs: Vec<_> = self
            .faces
            .values()
            .filter(|f| !already.contains(&f.sha256) && seen.insert(&f.sha256))
            .collect();
        let (mut valid, mut failed) = (HashSet::new(), HashSet::new());
        parallel_scan(
            &jobs,
            cancel,
            |f| scan::mapped(&f.path, |b| Ok(scan::digest(b) == f.sha256)).unwrap_or(false),
            |f, ok| {
                if ok {
                    valid.insert(f.sha256.clone());
                } else {
                    failed.insert(f.sha256.clone());
                }
            },
        );
        (valid, failed)
    }
}
/// Polling handles network volumes and removable disks as well as local folders.
pub fn refresh(
    roots: &[(PathBuf, FontOrigin)],
    mut records: HashMap<String, Record>,
    force: bool,
    cancel: &AtomicBool,
    mut progress: impl FnMut(Vec<FontFace>),
) -> Option<Refresh> {
    let mut seen = HashSet::new();
    let mut issues = vec![];
    let mut offline = vec![];
    let mut unreadable = vec![];
    let mut hashed = HashSet::new();
    let mut changed = force;
    let mut batch = vec![];
    let mut jobs = Vec::new();
    for (root, origin) in roots {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if !fs::symlink_metadata(root).is_ok_and(|m| !scan::is_reparse_or_symlink(&m)) {
            offline.push(root.clone());
            continue;
        }
        let entries = WalkDir::new(root)
            .follow_root_links(false)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                !e.file_type().is_symlink()
                    && e.metadata().is_ok_and(|m| !scan::is_reparse_or_symlink(&m))
            });
        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let e = match entry {
                Ok(e) => e,
                Err(err) => {
                    unreadable.push(err.path().unwrap_or(root).to_owned());
                    issues.push(err.to_string());
                    continue;
                }
            };
            let path = e.path();
            let Some(ext) = scan::font_extension(path) else {
                continue;
            };
            let Some((size, modified)) = stamp(path) else {
                continue;
            };
            let key = path.to_string_lossy().replace('\\', "/").to_lowercase();
            if !seen.insert(key.clone()) {
                continue;
            }
            if !force
                && let Some(r) = records.get_mut(&key)
                && (size, modified) == (r.size, r.modified)
                && r.metadata_version == 1
                && r.faces.first().is_some_and(|f| f.origin == *origin)
            {
                changed |= r.offline;
                r.offline = false;
                continue;
            }
            jobs.push(PendingFile {
                path: path.to_owned(),
                key,
                origin: *origin,
                ext,
                size,
                modified,
            });
        }
    }
    parallel_scan(
        &jobs,
        cancel,
        |job| scan::scan_single_file(&job.path, &job.ext, job.origin),
        |job, result| {
            let (size, modified) = (job.size, job.modified);
            match result {
                Ok(faces) if stamp(&job.path) == Some((size, modified)) => {
                    changed = true;
                    hashed.extend(faces.iter().map(|f| f.sha256.clone()));
                    batch.extend(faces.iter().cloned());
                    records.insert(
                        job.key.clone(),
                        Record {
                            metadata_version: 1,
                            size,
                            modified,
                            faces,
                            offline: false,
                        },
                    );
                    if batch.len() >= 12 {
                        progress(std::mem::take(&mut batch));
                    }
                }
                result => {
                    issues.push(format!(
                        "{} · {}",
                        job.path.display(),
                        result
                            .err()
                            .map(|e| e.to_string())
                            .unwrap_or_else(|| "扫描期间内容已改变".into())
                    ));
                    if let Some(old) = records.get_mut(&job.key) {
                        changed |= !old.offline;
                        old.offline = true;
                    }
                }
            }
        },
    );
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    if !batch.is_empty() {
        progress(batch);
    }
    records.retain(|k, r| {
        if seen.contains(k) {
            return true;
        }
        if r.faces.first().is_some_and(|f| {
            offline
                .iter()
                .chain(&unreadable)
                .any(|p| f.path.starts_with(p))
        }) {
            changed |= !r.offline;
            r.offline = true;
            true
        } else {
            changed = true;
            false
        }
    });
    let mut library = Library::from_records(&records);
    library.offline = offline;
    library.issues = issues;
    Some(Refresh {
        library,
        records,
        changed,
        hashed,
    })
}

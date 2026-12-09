//! Read-only font discovery. No installation or font directory writes occur here.
use crate::model::{FontFace, FontOrigin};
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use ttf_parser::{Face, Tag};
use walkdir::WalkDir;

/// Bound allocations even when a file changes while it is being read.
pub const MAX_FONT_FILE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_COLLECTION_FACES: u32 = 4096;

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub faces: Vec<FontFace>,
    pub issues: Vec<String>,
    /// All requested roots were traversed without I/O failures and without cancellation.
    /// A malformed font is an issue, but does not make traversal incomplete.
    pub completed: bool,
    pub cancelled: bool,
    /// Replacing these origins could delete records that could not be observed.
    pub incomplete_origins: Vec<FontOrigin>,
}

impl ScanReport {
    /// The caller chooses the intended origins, including origins with no configured roots.
    pub fn can_replace_origin(&self, origin: FontOrigin) -> bool {
        !self.cancelled && !self.incomplete_origins.contains(&origin)
    }

    fn incomplete(&mut self, origin: FontOrigin) {
        if !self.incomplete_origins.contains(&origin) {
            self.incomplete_origins.push(origin);
        }
    }

    fn finish(mut self, cancel: &AtomicBool) -> Self {
        self.cancelled = cancel.load(Ordering::Relaxed);
        self.completed = !self.cancelled && self.incomplete_origins.is_empty();
        self
    }
}

/// Windows paths are case insensitive. Canonicalization also collapses overlapping roots.
pub(crate) fn path_key(path: &Path) -> String {
    let absolute = fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().unwrap_or_default().join(path)
        }
    });
    absolute.to_string_lossy().replace('\\', "/").to_lowercase()
}

fn font_extension(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc").then_some(ext)
}

fn is_link(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Junctions and other reparse points must not escape the requested tree either.
        if metadata.file_attributes() & 0x0400 != 0 {
            return true;
        }
    }
    false
}

fn may_descend(entry: &walkdir::DirEntry) -> bool {
    if entry.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    if entry.file_type().is_dir() && entry.metadata().is_ok_and(|metadata| is_link(&metadata)) {
        return false;
    }
    true
}

/// Scan roots in order. Earlier roots win when roots overlap or differ only in case.
/// Partial results remain usable when cancellation is requested.
pub fn scan_paths(roots: &[(PathBuf, FontOrigin)], cancel: &AtomicBool) -> ScanReport {
    scan_paths_with_progress(roots, cancel, |_| {})
}

/// Publish each successfully parsed file on the calling thread, after its fresh SHA-256 is known.
/// Progress batches are nonempty and also remain present in the returned report.
/// The callback may request cancellation; completeness is still decided by the final scan state.
pub fn scan_paths_with_progress(
    roots: &[(PathBuf, FontOrigin)],
    cancel: &AtomicBool,
    mut progress: impl FnMut(&[FontFace]),
) -> ScanReport {
    let mut report = ScanReport::default();
    let mut seen = HashSet::new();
    for (root, origin) in roots {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let metadata = match fs::symlink_metadata(root) {
            Ok(metadata) => metadata,
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && matches!(origin, FontOrigin::UserInstalled | FontOrigin::Downloaded) =>
            {
                // These managed directories may not exist until their first installation/download.
                // A missing selected folder or system root remains incomplete instead.
                continue;
            }
            Err(error) => {
                report.issues.push(format!("{}: {error}", root.display()));
                report.incomplete(*origin);
                continue;
            }
        };
        if is_link(&metadata) {
            report.issues.push(format!(
                "{}: root is a symlink or reparse point and was not followed",
                root.display()
            ));
            report.incomplete(*origin);
            continue;
        }
        for entry in WalkDir::new(root)
            .follow_links(false)
            .follow_root_links(false)
            .max_open(16)
            .into_iter()
            .filter_entry(may_descend)
        {
            if cancel.load(Ordering::Relaxed) {
                return report.finish(cancel);
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    report.issues.push(error.to_string());
                    report.incomplete(*origin);
                    continue;
                }
            };
            if !entry.file_type().is_file() || font_extension(entry.path()).is_none() {
                continue;
            }
            if !seen.insert(path_key(entry.path())) {
                continue;
            }
            match parse_file_inner(entry.path(), *origin, cancel, &mut report.issues) {
                Ok(mut faces) => {
                    if !faces.is_empty() {
                        progress(&faces);
                    }
                    report.faces.append(&mut faces);
                }
                Err(error) if !cancel.load(Ordering::Relaxed) => {
                    if error.chain().any(|cause| cause.is::<std::io::Error>()) {
                        report.incomplete(*origin);
                    }
                    report
                        .issues
                        .push(format!("{}: {error:#}", entry.path().display()));
                }
                Err(_) => return report.finish(cancel),
            }
        }
    }
    report.finish(cancel)
}

/// Parse every readable face in an SFNT file or collection.
/// Bad individual collection faces do not discard the collection's valid faces.
pub fn parse_file(path: &Path, origin: FontOrigin) -> Result<Vec<FontFace>> {
    parse_file_inner(path, origin, &AtomicBool::new(false), &mut Vec::new())
}

fn parse_file_inner(
    path: &Path,
    origin: FontOrigin,
    cancel: &AtomicBool,
    issues: &mut Vec<String>,
) -> Result<Vec<FontFace>> {
    let format = font_extension(path).context("unsupported font extension")?;
    let metadata = fs::symlink_metadata(path).context("read font metadata")?;
    if is_link(&metadata) || !metadata.is_file() {
        bail!("font must be a regular non-symlink file");
    }
    if metadata.len() > MAX_FONT_FILE_BYTES {
        bail!(
            "font exceeds {} MiB limit",
            MAX_FONT_FILE_BYTES / 1024 / 1024
        );
    }
    let mut file = File::open(path).context("open font")?;
    let mut bytes = Vec::with_capacity(metadata.len().min(1024 * 1024) as usize);
    let mut block = [0u8; 64 * 1024];
    let mut hasher = Sha256::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("scan cancelled");
        }
        let count = file.read(&mut block).context("read font")?;
        if count == 0 {
            break;
        }
        if bytes.len() as u64 + count as u64 > MAX_FONT_FILE_BYTES {
            bail!("font exceeds size limit");
        }
        hasher.update(&block[..count]);
        bytes.extend_from_slice(&block[..count]);
    }
    let sha256 = format!("{:x}", hasher.finalize());
    let count = ttf_parser::fonts_in_collection(&bytes).unwrap_or(1);
    if count == 0 || count > MAX_COLLECTION_FACES {
        bail!("invalid or excessive collection face count: {count}");
    }
    let normalized = path_key(path);
    let absolute = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut faces = Vec::new();
    for face_index in 0..count {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let face = match Face::parse(&bytes, face_index) {
            Ok(face) => face,
            Err(error) => {
                issues.push(format!("{} face {face_index}: {error:?}", path.display()));
                continue;
            }
        };
        let family = read_name(&face, 16)
            .or_else(|| read_name(&face, 1))
            .unwrap_or_else(|| {
                path.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
        let subfamily = read_name(&face, 17)
            .or_else(|| read_name(&face, 2))
            .unwrap_or_else(|| "Regular".into());
        let full_name = read_name(&face, 4).unwrap_or_else(|| format!("{family} {subfamily}"));
        let embedding_flags = face
            .raw_face()
            .table(Tag::from_bytes(b"OS/2"))
            .and_then(|table| table.get(8..10))
            .map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]));
        // The identity is stable across rescans and metadata changes, and distinct per file/face.
        let id = format!(
            "{:x}",
            Sha256::digest(format!("{normalized}#{face_index}").as_bytes())
        );
        faces.push(FontFace {
            id,
            path: absolute.clone(),
            face_index,
            family,
            subfamily,
            full_name,
            postscript_name: read_name(&face, 6).unwrap_or_default(),
            version: read_name(&face, 5).unwrap_or_default(),
            manufacturer: read_name(&face, 8).unwrap_or_default(),
            license_text: read_name(&face, 13),
            license_url: read_name(&face, 14),
            embedding_flags,
            sha256: sha256.clone(),
            origin,
            format: format.to_ascii_uppercase(),
            glyph_count: face.number_of_glyphs(),
            is_variable: face.is_variable(),
        });
    }
    if faces.is_empty() && !cancel.load(Ordering::Relaxed) {
        bail!("no readable font faces");
    }
    Ok(faces)
}

fn read_name(face: &Face<'_>, name_id: u16) -> Option<String> {
    face.names()
        .into_iter()
        .filter(|name| name.name_id == name_id)
        .filter_map(|name| {
            let text = name.to_string().or_else(|| {
                // Older Latin Macintosh records are useful when Unicode names are absent.
                (name.platform_id == ttf_parser::PlatformId::Macintosh
                    && name.encoding_id == 0
                    && name.name.is_ascii())
                .then(|| String::from_utf8_lossy(name.name).into_owned())
            })?;
            let text = text.trim_matches(['\0', ' ', '\r', '\n', '\t']).to_owned();
            if text.is_empty() {
                return None;
            }
            let score = if matches!(name.language_id, 0x0404 | 0x0804 | 0x0c04 | 0x1004 | 0x1404) {
                40
            } else if name.language_id & 0x03ff == 9 {
                30
            } else if name.platform_id == ttf_parser::PlatformId::Unicode {
                20
            } else if name.is_unicode() {
                10
            } else {
                0
            };
            Some((score, text))
        })
        .max_by_key(|(score, _)| *score)
        .map(|(_, text)| text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn fixture() -> Vec<u8> {
        let mut head = vec![0; 54];
        head[12..16].copy_from_slice(&0x5f0f3cf5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut hhea = vec![0; 36];
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes());
        let mut maxp = vec![0, 0, 0x50, 0, 0, 2];
        maxp[4..6].copy_from_slice(&2u16.to_be_bytes());
        let entries = [
            (1, 0x0409, "Example"),
            (1, 0x0804, "示例字体"),
            (2, 0x0409, "Regular"),
            (5, 0x0409, "Version 1.2"),
        ];
        let mut names = vec![0; 6 + entries.len() * 12];
        names[2..4].copy_from_slice(&(entries.len() as u16).to_be_bytes());
        names[4..6].copy_from_slice(&((6 + entries.len() * 12) as u16).to_be_bytes());
        let mut strings = Vec::new();
        for (i, (id, language, text)) in entries.iter().enumerate() {
            let encoded: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            let pos = 6 + i * 12;
            for (index, value) in [
                3u16,
                1,
                *language,
                *id,
                encoded.len() as u16,
                strings.len() as u16,
            ]
            .iter()
            .enumerate()
            {
                names[pos + index * 2..pos + index * 2 + 2].copy_from_slice(&value.to_be_bytes());
            }
            strings.extend(encoded);
        }
        names.extend(strings);
        let mut os2 = vec![0; 96];
        os2[8..10].copy_from_slice(&0x0102u16.to_be_bytes());
        // SFNT requires ascending table tags; RawFace uses binary search.
        let tables = [
            (b"OS/2", os2),
            (b"head", head),
            (b"hhea", hhea),
            (b"maxp", maxp),
            (b"name", names),
        ];
        let mut result = vec![0; 12 + tables.len() * 16];
        result[..4].copy_from_slice(&0x00010000u32.to_be_bytes());
        result[4..6].copy_from_slice(&(tables.len() as u16).to_be_bytes());
        for (i, (tag, data)) in tables.into_iter().enumerate() {
            let pos = 12 + i * 16;
            result[pos..pos + 4].copy_from_slice(tag);
            let offset = result.len() as u32;
            result[pos + 8..pos + 12].copy_from_slice(&offset.to_be_bytes());
            result[pos + 12..pos + 16].copy_from_slice(&(data.len() as u32).to_be_bytes());
            result.extend(data);
            while !result.len().is_multiple_of(4) {
                result.push(0);
            }
        }
        result
    }

    #[test]
    fn parses_chinese_names_flags_and_stable_identity() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("Example.TTF");
        fs::write(&path, fixture()).unwrap();
        let faces = parse_file(&path, FontOrigin::Folder).unwrap();
        assert_eq!(faces[0].family, "示例字体");
        assert_eq!(faces[0].version, "Version 1.2");
        assert_eq!(faces[0].embedding_flags, Some(0x0102));
        assert_eq!(faces[0].face_index, 0);
        assert_eq!(faces[0].sha256.len(), 64);
        assert_eq!(
            faces[0].id,
            parse_file(&path, FontOrigin::Folder).unwrap()[0].id
        );
    }

    #[test]
    fn collection_keeps_face_indices() {
        let dir = tempdir().unwrap();
        let mut collection = b"ttcf\0\x01\0\0\0\0\0\x02".to_vec();
        let first = fixture();
        collection.extend_from_slice(&20u32.to_be_bytes());
        collection.extend_from_slice(&(20u32 + first.len() as u32).to_be_bytes());
        for mut font in [first, fixture()] {
            let base = collection.len() as u32;
            let count = u16::from_be_bytes([font[4], font[5]]) as usize;
            for i in 0..count {
                let p = 12 + i * 16 + 8;
                let offset = u32::from_be_bytes(font[p..p + 4].try_into().unwrap());
                font[p..p + 4].copy_from_slice(&(base + offset).to_be_bytes());
            }
            collection.extend(font);
        }
        let path = dir.path().join("collection.otc");
        fs::write(&path, collection).unwrap();
        let faces = parse_file(&path, FontOrigin::Folder).unwrap();
        assert_eq!(
            faces.iter().map(|face| face.face_index).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_ne!(faces[0].id, faces[1].id);
    }

    #[test]
    fn bad_fonts_are_skipped_and_overlapping_roots_are_deduplicated() {
        let dir = tempdir().unwrap();
        let good = dir.path().join("good.ttf");
        fs::write(&good, fixture()).unwrap();
        fs::write(dir.path().join("bad.otf"), b"not a font").unwrap();
        let report = scan_paths(
            &[
                (dir.path().into(), FontOrigin::Folder),
                (good, FontOrigin::Folder),
            ],
            &AtomicBool::new(false),
        );
        assert_eq!(report.faces.len(), 1);
        assert!(!report.issues.is_empty());
        assert!(report.completed);
        assert!(report.can_replace_origin(FontOrigin::Folder));
    }

    #[test]
    fn progress_publishes_each_successful_file_synchronously_without_changing_results() {
        let dir = tempdir().unwrap();
        let first = dir.path().join("one.ttf");
        fs::write(&first, fixture()).unwrap();
        fs::write(dir.path().join("two.otf"), fixture()).unwrap();
        fs::write(dir.path().join("bad.ttf"), b"broken font").unwrap();
        let roots = [
            (dir.path().into(), FontOrigin::Folder),
            (first, FontOrigin::Folder),
        ];
        let caller = std::thread::current().id();
        let mut batches = 0;
        let mut ids = HashSet::new();
        let progressive = scan_paths_with_progress(&roots, &AtomicBool::new(false), |faces| {
            assert_eq!(std::thread::current().id(), caller);
            assert!(!faces.is_empty());
            batches += 1;
            for face in faces {
                assert_eq!(face.sha256.len(), 64);
                assert!(ids.insert(face.id.clone()));
            }
        });
        assert_eq!(batches, 2);
        assert!(progressive.completed);
        assert!(!progressive.issues.is_empty());
        assert_eq!(
            ids,
            progressive
                .faces
                .iter()
                .map(|face| face.id.clone())
                .collect()
        );
        let regular = scan_paths(&roots, &AtomicBool::new(false));
        assert_eq!(
            ids,
            regular.faces.iter().map(|face| face.id.clone()).collect()
        );
        assert_eq!(progressive.completed, regular.completed);
    }

    #[test]
    fn progress_can_cancel_before_the_next_file_without_losing_delivered_faces() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("one.ttf"), fixture()).unwrap();
        fs::write(dir.path().join("two.ttf"), fixture()).unwrap();
        let roots = [(dir.path().into(), FontOrigin::Folder)];
        let cancel = AtomicBool::new(false);
        let mut callbacks = 0;
        let mut delivered = 0;
        let report = scan_paths_with_progress(&roots, &cancel, |faces| {
            callbacks += 1;
            delivered += faces.len();
            cancel.store(true, Ordering::Relaxed);
        });
        assert_eq!(callbacks, 1);
        assert_eq!(report.faces.len(), delivered);
        assert!(report.cancelled);
        assert!(!report.completed);
        assert!(!report.can_replace_origin(FontOrigin::Folder));
        let already_cancelled = scan_paths_with_progress(&roots, &cancel, |_| {
            panic!("cancelled scan must not publish progress")
        });
        assert!(already_cancelled.faces.is_empty());
        assert!(already_cancelled.cancelled);
    }

    #[test]
    fn root_io_failure_only_blocks_replacement_of_the_affected_origin() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("good.ttf"), fixture()).unwrap();
        let report = scan_paths(
            &[
                (dir.path().into(), FontOrigin::Downloaded),
                (dir.path().join("unavailable"), FontOrigin::Folder),
            ],
            &AtomicBool::new(false),
        );
        assert_eq!(report.faces.len(), 1);
        assert!(!report.completed);
        assert!(!report.cancelled);
        assert_eq!(report.incomplete_origins, [FontOrigin::Folder]);
        assert!(!report.can_replace_origin(FontOrigin::Folder));
        assert!(report.can_replace_origin(FontOrigin::Downloaded));
        let empty = scan_paths(&[], &AtomicBool::new(false));
        assert!(empty.completed);
        assert!(empty.can_replace_origin(FontOrigin::Folder));
    }

    #[test]
    fn missing_managed_roots_are_empty_but_selected_or_system_roots_are_retained() {
        let dir = tempdir().unwrap();
        for origin in [FontOrigin::UserInstalled, FontOrigin::Downloaded] {
            let report = scan_paths(
                &[(dir.path().join("not-created"), origin)],
                &AtomicBool::new(false),
            );
            assert!(report.completed);
            assert!(report.issues.is_empty());
            assert!(report.can_replace_origin(origin));
        }
        for origin in [FontOrigin::Folder, FontOrigin::SystemInstalled] {
            let report = scan_paths(
                &[(dir.path().join("temporarily-unavailable"), origin)],
                &AtomicBool::new(false),
            );
            assert!(!report.completed);
            assert!(!report.issues.is_empty());
            assert!(!report.can_replace_origin(origin));
        }
    }

    #[test]
    fn cancellation_does_not_touch_files_and_size_limit_is_enforced() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("large.ttf");
        File::create(&path)
            .unwrap()
            .set_len(MAX_FONT_FILE_BYTES + 1)
            .unwrap();
        let report = scan_paths(
            &[(dir.path().into(), FontOrigin::Folder)],
            &AtomicBool::new(true),
        );
        assert!(report.faces.is_empty() && report.issues.is_empty());
        assert!(report.cancelled);
        assert!(!report.completed);
        assert!(!report.can_replace_origin(FontOrigin::Folder));
        assert!(
            parse_file(&path, FontOrigin::Folder)
                .unwrap_err()
                .to_string()
                .contains("limit")
        );
    }

    #[cfg(windows)]
    #[test]
    fn junctions_are_not_followed_and_junction_roots_are_incomplete() {
        let dir = tempdir().unwrap();
        let outside = tempdir().unwrap();
        fs::write(outside.path().join("outside.ttf"), fixture()).unwrap();
        let junction = dir.path().join("junction");
        let result = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(outside.path())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "junction fixture failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let report = scan_paths(
            &[(dir.path().into(), FontOrigin::Folder)],
            &AtomicBool::new(false),
        );
        assert!(report.faces.is_empty());
        assert!(report.completed);
        let direct = scan_paths(&[(junction, FontOrigin::Folder)], &AtomicBool::new(false));
        assert!(!direct.completed);
        assert!(!direct.can_replace_origin(FontOrigin::Folder));
    }

    #[cfg(windows)]
    #[test]
    fn case_variations_share_one_face_identity() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("Example.ttf");
        fs::write(&path, fixture()).unwrap();
        let uppercase = PathBuf::from(path.to_string_lossy().to_uppercase());
        let report = scan_paths(
            &[
                (path.clone(), FontOrigin::Folder),
                (uppercase.clone(), FontOrigin::Folder),
            ],
            &AtomicBool::new(false),
        );
        assert_eq!(report.faces.len(), 1);
        assert_eq!(
            parse_file(&path, FontOrigin::Folder).unwrap()[0].id,
            parse_file(&uppercase, FontOrigin::Folder).unwrap()[0].id
        );
    }

    #[cfg(unix)]
    #[test]
    fn never_follows_directory_or_file_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = tempdir().unwrap();
        let other = tempdir().unwrap();
        let font = other.path().join("outside.ttf");
        fs::write(&font, fixture()).unwrap();
        symlink(other.path(), dir.path().join("linked")).unwrap();
        symlink(&font, dir.path().join("linked.ttf")).unwrap();
        let report = scan_paths(
            &[(dir.path().into(), FontOrigin::Folder)],
            &AtomicBool::new(false),
        );
        assert!(report.faces.is_empty());
    }
}

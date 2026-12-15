use crate::{AppPaths, FontFace, OperationEntry, evidence::Grant, scan};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub fn now() -> String {
    Utc::now().to_rfc3339()
}

/// A project refers to an exact file and face, never to a mutable path.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Instance {
    pub id: String,
    pub axes: BTreeMap<String, f32>,
    pub label: String,
    pub original: PathBuf,
}
impl Instance {
    pub fn axis_summary(&self) -> String {
        self.axes
            .iter()
            .map(|(k, v)| format!("{k} {v:.1}"))
            .collect::<Vec<_>>()
            .join(" · ")
    }
    pub fn of(f: &FontFace) -> Self {
        Self {
            id: f.id.clone(),
            label: format!("{} · {}", f.full_name, f.version),
            original: f.path.clone(),
            ..Self::default()
        }
    }
    pub fn same(&self, b: &Self) -> bool {
        self.id == b.id && self.axes == b.axes
    }
    pub fn hash(&self) -> &str {
        self.id.split('#').next().unwrap_or_default()
    }
    pub fn variations(&self) -> Vec<([u8; 4], f32)> {
        self.axes
            .iter()
            .filter_map(|(k, v)| Some((k.as_bytes().try_into().ok()?, *v)))
            .collect()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Pairing {
    pub enabled: bool,
    pub latin: Option<Instance>,
    pub digits: Option<Instance>,
    pub digits_follow_primary: bool,
    pub punctuation_follows_primary: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Typeset {
    pub text: String,
    pub size: f32,
    pub tracking: f32,
    pub leading: f32,
    pub align: u8,
    pub ink: String,
    pub paper: String,
    pub pairing: Pairing,
}
impl Default for Typeset {
    fn default() -> Self {
        Self {
            text: "字里行间，皆有风景。Studio 2026".into(),
            size: 34.,
            tracking: 0.,
            leading: 1.5,
            align: 0,
            ink: String::new(),
            paper: String::new(),
            pairing: Pairing::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Draft {
    pub fonts: Vec<Instance>,
    pub layout: Typeset,
    pub client: String,
    pub purpose: String,
}
impl Draft {
    pub fn instances(&self) -> impl Iterator<Item = &Instance> {
        let p = &self.layout.pairing;
        self.fonts.iter().chain(
            [p.latin.as_ref(), p.digits.as_ref()]
                .into_iter()
                .flatten()
                .filter(|_| p.enabled),
        )
    }
    pub fn toggle(&mut self, item: Instance) {
        if let Some(i) = self.fonts.iter().position(|s| s.same(&item)) {
            self.fonts.remove(i);
        } else {
            self.fonts.push(item);
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Revision {
    pub name: String,
    pub saved: String,
    pub draft: Draft,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub created: String,
    pub accessed: String,
    pub archived: bool,
    pub draft: Draft,
    pub versions: Vec<Revision>,
}
impl Project {
    pub fn new(name: String) -> Self {
        let time = now();
        Self {
            id: Uuid::new_v4().to_string(),
            name,
            created: time.clone(),
            accessed: time,
            archived: false,
            draft: Draft::default(),
            versions: vec![],
        }
    }
    pub fn snapshot(&mut self, name: String) {
        self.versions.push(Revision {
            name,
            saved: now(),
            draft: self.draft.clone(),
        });
    }
    pub fn restore(&mut self, index: usize) -> Result<()> {
        let draft = self
            .versions
            .get(index)
            .context("版本不存在")?
            .draft
            .clone();
        self.snapshot("恢复前自动备份".into());
        self.draft = draft;
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Workspace {
    pub folders: Vec<PathBuf>,
    pub favorites: BTreeSet<String>,
    pub projects: Vec<Project>,
    pub grants: Vec<Grant>,
    pub history: Vec<OperationEntry>,
    pub historical_evidence: Vec<String>,
    pub templates: BTreeMap<String, Typeset>,
    pub compare: Vec<Instance>,
    pub layout: Typeset,
    pub current: Option<String>,
    pub active: BTreeSet<String>,
    pub manual: BTreeSet<String>,
    pub auto_restore: bool,
    pub ui: serde_json::Value,
}
impl Workspace {
    pub fn project(&self) -> Option<&Project> {
        self.projects
            .iter()
            .find(|p| Some(&p.id) == self.current.as_ref())
    }
    pub fn update_draft(&mut self) {
        if let Some(p) = self
            .projects
            .iter_mut()
            .find(|p| Some(&p.id) == self.current.as_ref())
        {
            p.draft.layout = self.layout.clone();
        }
    }
    pub fn select(&mut self, id: Option<String>) {
        self.update_draft();
        self.current = id;
        if let Some(p) = self
            .projects
            .iter_mut()
            .find(|p| Some(&p.id) == self.current.as_ref())
        {
            p.accessed = now();
            self.layout = p.draft.layout.clone();
        }
    }
    pub fn protected_hashes(&self) -> BTreeSet<String> {
        let mut hashes: BTreeSet<_> = self
            .projects
            .iter()
            .flat_map(|p| std::iter::once(&p.draft).chain(p.versions.iter().map(|v| &v.draft)))
            .flat_map(Draft::instances)
            .chain(&self.compare)
            .map(|s| s.hash().to_owned())
            .collect();
        for id in self.favorites.iter().chain(&self.manual) {
            hashes.insert(id.split('#').next().unwrap_or_default().to_string());
        }
        let project_layouts = self
            .projects
            .iter()
            .flat_map(|p| std::iter::once(&p.draft).chain(p.versions.iter().map(|v| &v.draft)))
            .map(|draft| &draft.layout);
        for layout in self
            .templates
            .values()
            .chain([&self.layout])
            .chain(project_layouts)
        {
            for item in [&layout.pairing.latin, &layout.pairing.digits]
                .into_iter()
                .flatten()
            {
                hashes.insert(item.hash().into());
            }
        }
        hashes.extend(self.grants.iter().map(|g| g.hash.clone()));
        hashes
    }
}

pub fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)?;
    let result = file.write_all(bytes).and_then(|_| file.sync_all());
    if result.is_err() {
        drop(file);
        let _ = fs::remove_file(path);
    }
    Ok(result?)
}

/// Create one immutable copy per digest. A concurrent copy may win the rename.
fn stash(dir: &Path, bytes: &[u8], ext: &str) -> Result<PathBuf> {
    let hash = scan::digest(bytes);
    let dest = dir.join(format!("{hash}.{ext}"));
    if !dest.exists() {
        let tmp = dir.join(format!("{}.tmp", Uuid::new_v4()));
        write_new(&tmp, bytes)?;
        let result = fs::rename(&tmp, &dest);
        if result.is_err() {
            fs::remove_file(&tmp)?;
        }
        if !dest.exists() {
            result?;
        }
    }
    ensure!(
        scan::digest(&scan::read_regular(&dest)?) == hash,
        "资料副本已改变"
    );
    Ok(dest)
}
pub fn freeze(paths: &AppPaths, face: &FontFace) -> Result<PathBuf> {
    let bytes = scan::checked_bytes(face)?;
    let ext = match bytes.get(..4) {
        Some(b"ttcf") => "ttc",
        Some(b"OTTO") => "otf",
        _ => "ttf",
    };
    stash(&paths.archive, &bytes, ext)
}
pub fn attach(paths: &AppPaths, source: &Path) -> Result<PathBuf> {
    let bytes = scan::read_regular(source)?;
    let ext = source
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("bin")
        .to_ascii_lowercase();
    ensure!(
        matches!(
            ext.as_str(),
            "pdf" | "jpg" | "jpeg" | "png" | "txt" | "webp"
        ),
        "凭据支持 PDF、图片和 TXT"
    );
    stash(&paths.attachments, &bytes, &ext)
}
pub fn backup_bytes(entry: &OperationEntry) -> Result<Vec<u8>> {
    let bytes = scan::read_regular(entry.backup_path.as_deref().context("无备份")?)?;
    ensure!(
        entry.sha256.is_empty() || scan::digest(&bytes).eq_ignore_ascii_case(&entry.sha256),
        "备份与记录摘要不符"
    );
    ttf_parser::Face::parse(&bytes, 0).map_err(|_| anyhow::anyhow!("无效的备份字体"))?;
    Ok(bytes)
}
pub fn usage(dir: &Path) -> u64 {
    walkdir::WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}
pub fn prune(paths: &AppPaths, w: &Workspace) -> Result<usize> {
    let hashes = w.protected_hashes();
    let mut count = 0;
    for dir in [&paths.archive, &paths.attachments] {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let p = entry.path();
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            if !entry.file_type()?.is_file() || !scan::valid_hash(stem) {
                continue;
            }
            let protected = if dir == &paths.archive {
                hashes.contains(stem)
            } else {
                w.grants.iter().any(|g| g.attachment.as_ref() == Some(&p))
            };
            if !protected && scan::digest(&scan::read_regular(&p)?) == stem {
                fs::remove_file(p)?;
                count += 1;
            }
        }
    }
    Ok(count)
}

use crate::{Sources, transport, trust};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use font_core::model::{CatalogFamily, CatalogFile, LicenseKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    sync::atomic::AtomicBool,
};

const BUNDLED: &str = include_str!("../../../assets/catalog-official.json");
const MAX_CATALOG: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct LicenseDocument {
    pub path: String,
    pub url: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RepositoryRevision {
    pub repository: String,
    pub commit: String,
    pub committed_at: String,
    pub tree_url: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub schema_version: u32,
    pub generated_at: String,
    pub repositories: Vec<RepositoryRevision>,
    pub families: Vec<CatalogFamily>,
    pub license_documents: BTreeMap<String, Vec<LicenseDocument>>,
}

pub(crate) fn bundled() -> Result<Snapshot> {
    let snapshot: Snapshot = serde_json::from_str(BUNDLED).context("invalid bundled catalog")?;
    validate(&snapshot)?;
    Ok(snapshot)
}

pub(crate) fn validate(snapshot: &Snapshot) -> Result<()> {
    ensure!(
        snapshot.schema_version == 1 && snapshot.families.len() <= 20_000,
        "unsupported catalog format or size"
    );
    let mut ids = BTreeSet::new();
    for family in &snapshot.families {
        ensure!(
            ids.insert(&family.id) && !family.name.is_empty() && family.name.len() < 512,
            "duplicate or malformed catalog family"
        );
        let revision = family
            .commit
            .as_deref()
            .context("catalog family lacks immutable revision")?;
        let (repository, directory) = trust::parse_source(&family.source_url, revision)?;
        ensure!(
            !family.files.is_empty() && family.files.len() <= 1024,
            "invalid catalog file count"
        );
        let mut paths = BTreeSet::new();
        for file in &family.files {
            trust::validate_path(&file.path)?;
            ensure!(
                paths.insert(&file.path)
                    && trust::is_font_file(&file.path)
                    && trust::is_under(&file.path, &directory),
                "font file outside catalog family"
            );
            trust::validate_raw(&file.download_url, &repository, revision, &file.path)?;
            ensure!(
                file.sha256.as_ref().is_none_or(
                    |hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                ),
                "invalid catalog hash"
            );
        }
        let documents = snapshot
            .license_documents
            .get(&family.id)
            .context("missing family license manifest")?;
        ensure!(documents.len() <= 32, "too many license documents");
        for document in documents {
            ensure!(
                trust::is_license_file(&document.path),
                "not a license or NOTICE document"
            );
            trust::validate_raw(&document.url, &repository, revision, &document.path)?;
            let applies = if repository == "google/fonts" {
                trust::is_under(&document.path, &directory)
            } else {
                trust::license_applies(&document.path, &directory)
            };
            ensure!(applies, "license is unrelated to this catalog family");
        }
        if documents.is_empty() {
            ensure!(
                family.license_kind == LicenseKind::Unknown && family.license_url.is_empty(),
                "missing license cannot be claimed as verified"
            );
        } else {
            let primary = documents
                .iter()
                .find(|d| d.url == family.license_url)
                .context("primary license is absent from bound manifest")?;
            ensure!(
                trust::license_applies(&primary.path, &directory),
                "primary license is not an ancestor of this family"
            );
        }
    }
    Ok(())
}

pub(crate) struct CachedSnapshot {
    stamp: Option<(u64, Option<std::time::SystemTime>)>,
    snapshot: std::sync::Arc<Snapshot>,
}

impl Sources {
    pub(crate) fn snapshot(&self) -> Result<std::sync::Arc<Snapshot>> {
        let path = self.paths.root.join("catalog-cache.json");
        let metadata = fs::metadata(&path).ok();
        let stamp = metadata.as_ref().map(|m| (m.len(), m.modified().ok()));
        let mut memo = self
            .snapshots
            .lock()
            .map_err(|_| anyhow::anyhow!("catalog cache lock poisoned"))?;
        if let Some(cached) = memo.as_ref()
            && cached.stamp == stamp
        {
            return Ok(cached.snapshot.clone());
        }
        let loaded = metadata
            .filter(|m| m.len() <= MAX_CATALOG)
            .and_then(|_| fs::read(&path).ok())
            .and_then(|raw| serde_json::from_slice::<Snapshot>(&raw).ok())
            .filter(|snapshot| validate(snapshot).is_ok() && snapshot.families.len() >= 1000);
        let snapshot = std::sync::Arc::new(match loaded {
            Some(snapshot) => snapshot,
            None => bundled()?,
        });
        *memo = Some(CachedSnapshot {
            stamp,
            snapshot: snapshot.clone(),
        });
        Ok(snapshot)
    }

    /// Loads the complete bundled official snapshot without network access. A valid
    /// successfully refreshed cache takes precedence; damaged caches fall back.
    pub fn load_catalog(&self) -> Result<Vec<CatalogFamily>> {
        Ok(self.snapshot()?.families.clone())
    }

    /// Checks the current official commit first. An unchanged commit skips both
    /// metadata and repository-tree downloads. A changed commit fetches metadata
    /// and one complete tree, then atomically replaces only the catalog cache.
    /// This operation never downloads or installs any font bytes.
    pub fn refresh_catalog(&self, cancel: &AtomicBool) -> Result<Vec<CatalogFamily>> {
        transport::check_cancel(cancel)?;
        let current = self.snapshot()?;
        let head: Value = serde_json::from_slice(&transport::bytes(
            &self.client,
            "https://api.github.com/repos/google/fonts/commits/main",
            cancel,
            2 * 1024 * 1024,
        )?)?;
        let revision = head["sha"].as_str().context("official head lacks commit")?;
        ensure!(
            trust::is_revision(revision),
            "official head is not an immutable commit"
        );
        if google_is_current(&current, revision) {
            transport::check_cancel(cancel)?;
            return Ok(current.families.clone());
        }
        let bytes = transport::bytes(
            &self.client,
            "https://fonts.google.com/metadata/fonts",
            cancel,
            16 * 1024 * 1024,
        )?;
        let text = std::str::from_utf8(&bytes)?;
        let text = if text.starts_with(")]}'") {
            text.split_once('\n')
                .context("invalid XSSI metadata prefix")?
                .1
        } else {
            text
        };
        let metadata: Value =
            serde_json::from_str(text).context("invalid Google Fonts metadata")?;
        let date = head["commit"]["committer"]["date"]
            .as_str()
            .context("official head lacks date")?;
        let tree_url =
            format!("https://api.github.com/repos/google/fonts/git/trees/{revision}?recursive=1");
        let tree: Tree = serde_json::from_slice(&transport::bytes(
            &self.client,
            &tree_url,
            cancel,
            MAX_CATALOG,
        )?)?;
        ensure!(
            !tree.truncated,
            "official tree was truncated; previous catalog preserved"
        );
        let mut updated = build_google(&metadata, &tree, revision, date, cancel)?;
        ensure!(
            updated.families.len() >= 1000,
            "incomplete official catalog; previous catalog preserved"
        );
        let supplement = bundled()?;
        updated.repositories.extend(
            supplement
                .repositories
                .into_iter()
                .filter(|p| p.repository != "google/fonts"),
        );
        for family in supplement
            .families
            .into_iter()
            .filter(|f| !f.id.starts_with("google-fonts:"))
        {
            if let Some(docs) = supplement.license_documents.get(&family.id) {
                updated
                    .license_documents
                    .insert(family.id.clone(), docs.clone());
            }
            updated.families.push(family);
        }
        updated
            .families
            .sort_by_cached_key(|f| f.name.to_lowercase());
        validate(&updated)?;
        transport::check_cancel(cancel)?;
        let mut temporary = tempfile::NamedTempFile::new_in(&self.paths.root)?;
        serde_json::to_writer(&mut temporary, &updated)?;
        temporary.flush()?;
        temporary.as_file().sync_all()?;
        transport::check_cancel(cancel)?;
        temporary
            .persist(self.paths.root.join("catalog-cache.json"))
            .map_err(|e| e.error)
            .context("cannot atomically save catalog")?;
        Ok(updated.families)
    }
}

pub(crate) fn google_is_current(snapshot: &Snapshot, revision: &str) -> bool {
    let families: Vec<_> = snapshot
        .families
        .iter()
        .filter(|f| f.id.starts_with("google-fonts:"))
        .collect();
    snapshot
        .repositories
        .iter()
        .any(|r| r.repository == "google/fonts" && r.commit == revision)
        && families.len() >= 1000
        && families
            .iter()
            .all(|f| f.commit.as_deref() == Some(revision))
}

#[derive(Deserialize)]
struct Tree {
    #[serde(default)]
    truncated: bool,
    tree: Vec<TreeEntry>,
}
#[derive(Deserialize)]
struct TreeEntry {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    mode: String,
}

pub(crate) fn normalize(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn build_google(
    metadata: &Value,
    tree: &Tree,
    revision: &str,
    date: &str,
    cancel: &AtomicBool,
) -> Result<Snapshot> {
    let entries = metadata["familyMetadataList"]
        .as_array()
        .context("missing Google Fonts familyMetadataList")?;
    let names: BTreeMap<_, _> = entries
        .iter()
        .filter_map(|v| v["family"].as_str().map(|n| (normalize(n), v)))
        .collect();
    let all_paths: Vec<_> = tree
        .tree
        .iter()
        .filter(|e| e.kind == "blob" && e.mode != "120000")
        .map(|e| e.path.as_str())
        .collect();
    let mut groups: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for path in &all_paths {
        transport::check_cancel(cancel)?;
        let parts: Vec<_> = path.split('/').collect();
        if parts.len() >= 3
            && matches!(parts[0], "ofl" | "apache" | "ufl")
            && trust::is_font_file(path)
        {
            trust::validate_path(path)?;
            groups
                .entry(format!("{}/{}", parts[0], parts[1]))
                .or_default()
                .push(path);
        }
    }
    let mut snapshot = Snapshot {
        schema_version: 1,
        generated_at: Utc::now().to_rfc3339(),
        repositories: vec![RepositoryRevision {
            repository: "google/fonts".into(),
            commit: revision.into(),
            committed_at: date.into(),
            tree_url: format!(
                "https://api.github.com/repos/google/fonts/git/trees/{revision}?recursive=1"
            ),
        }],
        families: Vec::new(),
        license_documents: BTreeMap::new(),
    };
    for (directory, mut paths) in groups {
        transport::check_cancel(cancel)?;
        paths.sort();
        let fallback = paths[0]
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .split(['-', '['])
            .next()
            .unwrap_or_default();
        let key = normalize(directory.split('/').nth(1).unwrap_or_default());
        let meta = names.get(&key).copied();
        let name = meta
            .and_then(|v| v["family"].as_str())
            .unwrap_or(fallback)
            .to_string();
        let mut docs: Vec<_> = all_paths
            .iter()
            .filter(|p| trust::is_under(p, &directory) && trust::is_license_file(p))
            .map(|p| {
                Ok(LicenseDocument {
                    path: p.to_string(),
                    url: trust::raw_url("google/fonts", revision, p)?.to_string(),
                })
            })
            .collect::<Result<_>>()?;
        docs.sort_by(|a, b| a.path.cmp(&b.path));
        let kind = if directory.starts_with("ofl/") {
            LicenseKind::OfL
        } else if directory.starts_with("apache/") {
            LicenseKind::Apache2
        } else {
            LicenseKind::Ufl
        };
        let primary = docs.iter().find(|d| {
            trust::license_applies(&d.path, &directory)
                && !d.path.to_ascii_uppercase().contains("NOTICE")
        });
        let license_url = primary.map(|d| d.url.clone()).unwrap_or_default();
        let kind = if primary.is_some() {
            kind
        } else {
            LicenseKind::Unknown
        };
        let id = format!("google-fonts:{directory}");
        let files = paths
            .into_iter()
            .map(|path| {
                Ok(CatalogFile {
                    path: path.into(),
                    download_url: trust::raw_url("google/fonts", revision, path)?.to_string(),
                    style: path
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .rsplit_once('.')
                        .map(|p| p.0)
                        .unwrap_or_default()
                        .into(),
                    sha256: None,
                })
            })
            .collect::<Result<_>>()?;
        snapshot.families.push(CatalogFamily {
            id: id.clone(),
            name,
            category: meta
                .and_then(|v| v["category"].as_str())
                .unwrap_or("unknown")
                .into(),
            designer: meta
                .and_then(|v| v["designer"].as_str())
                .unwrap_or_default()
                .into(),
            subsets: meta
                .and_then(|v| v["subsets"].as_array())
                .map(|v| {
                    v.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            source_url: trust::source_url("google/fonts", revision, &directory)?.to_string(),
            license_kind: kind,
            license_url,
            license_text: None,
            files,
            commit: Some(revision.into()),
            updated_at: date.into(),
        });
        snapshot.license_documents.insert(id, docs);
    }
    Ok(snapshot)
}

use crate::{DownloadProgress, Sources, catalog, transport};
use anyhow::{Context, Result, ensure};
use font_core::model::{CatalogFamily, CatalogFile, FontFace, LicenseEvidence};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    path::Path,
    sync::atomic::AtomicBool,
};

/// One actually compared official physical file, bound to its local catalog
/// identity and immutable revision. `matched` describes SHA-256 equality only;
/// consumers must still parse every face and assess the complete license.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FontVerificationCandidate {
    pub family_id: String,
    pub family_name: String,
    pub revision: String,
    pub official_file_path: String,
    pub official_file_sha256: String,
    pub evidence: LicenseEvidence,
    pub matched: bool,
}

/// A byte comparison against a bounded selection of immutable official files.
/// `matched` is not a license verdict: consumers still assess the full evidence.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FontVerification {
    pub candidates: Vec<String>,
    #[serde(default)]
    pub candidate_records: Vec<FontVerificationCandidate>,
    pub evidence: Vec<LicenseEvidence>,
    pub compared_files: usize,
    pub matched: bool,
    pub message: String,
}

const MAX_CANDIDATES: usize = 3;
const MAX_LOCAL_FONT_BYTES: u64 = 512 * 1024 * 1024;

fn current_hash(path: &Path, cancel: &AtomicBool) -> Result<String> {
    transport::check_cancel(cancel)?;
    let metadata = fs::symlink_metadata(path).context("read current local font metadata")?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "local font must be a regular non-symlink file"
    );
    ensure!(
        metadata.len() <= MAX_LOCAL_FONT_BYTES,
        "local font exceeds verification size limit"
    );
    let mut file = File::open(path).context("read current local font bytes")?;
    let mut digest = Sha256::new();
    let mut total = 0u64;
    let mut block = [0; 64 * 1024];
    loop {
        transport::check_cancel(cancel)?;
        let read = file.read(&mut block)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        ensure!(
            total <= MAX_LOCAL_FONT_BYTES,
            "local font exceeds verification size limit"
        );
        digest.update(&block[..read]);
    }
    transport::check_cancel(cancel)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn file_score(face: &FontFace, file: &CatalogFile) -> u32 {
    let local_name = face
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let official_path = Path::new(&file.path);
    let official_name = official_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let official_stem = official_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let exact = local_name.eq_ignore_ascii_case(official_name);
    let postscript = !face.postscript_name.is_empty()
        && catalog::normalize(&face.postscript_name) == catalog::normalize(official_stem);
    let extension = face
        .path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let same_format = official_path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case(extension));
    let style = catalog::normalize(&file.style);
    let local_style = catalog::normalize(&face.subfamily).replace("normal", "regular");
    let same_style = !local_style.is_empty() && style.contains(&local_style);
    let local_italic = local_style.contains("italic") || local_style.contains("oblique");
    let official_italic = style.contains("italic") || style.contains("oblique");
    u32::from(!exact && !postscript) * 10_000
        + u32::from(!same_format) * 1_000
        + u32::from(local_italic != official_italic) * 500
        + u32::from(!same_style) * 100
        + u32::from(face.is_variable != file.path.contains('[')) * 10
}

impl Sources {
    /// Re-resolves a reviewed selection against the current trusted local
    /// catalog. Unknown identities, stale revisions and unknown paths fail
    /// before any network request. Only this one physical font file and its
    /// complete bound license manifest can be acquired or revalidated.
    pub fn acquire_candidate(
        &self,
        family_id: &str,
        revision: &str,
        official_file_path: &str,
        cancel: &AtomicBool,
        progress: impl Fn(DownloadProgress),
    ) -> Result<LicenseEvidence> {
        transport::check_cancel(cancel)?;
        let snapshot = self.snapshot()?;
        let family = snapshot
            .families
            .iter()
            .find(|family| family.id == family_id)
            .context("unknown official family; select a current catalog candidate")?;
        ensure!(
            family.commit.as_deref() == Some(revision),
            "official candidate revision changed; select a current catalog candidate"
        );
        let index = family
            .files
            .iter()
            .position(|file| file.path == official_file_path)
            .context("unknown official font path; select a current catalog candidate")?;
        if let Some(record) = self.cached_font(family, index, cancel)? {
            progress(DownloadProgress {
                message: format!("已重新校验官方缓存：{}", family.name),
                received: 0,
                total: None,
            });
            transport::check_cancel(cancel)?;
            return Ok(record);
        }
        self.download_selected(family, Some(&[index]), cancel, progress)?
            .into_iter()
            .next()
            .context("official candidate file missing")
    }

    /// Looks up local catalog candidates, obtains at most one relevant file from
    /// each of at most three candidates, and compares current local SHA-256. No
    /// font bytes or personal paths are sent to the official upstream.
    pub fn verify_font(
        &self,
        face: &FontFace,
        cancel: &AtomicBool,
        progress: impl Fn(DownloadProgress),
    ) -> Result<FontVerification> {
        let hash = current_hash(&face.path, cancel)?;
        ensure!(
            hash.eq_ignore_ascii_case(&face.sha256),
            "local font changed since scan; rescan before verification"
        );
        let mut candidates = self.lookup(face, cancel)?;
        candidates.sort_by_key(|family| {
            (
                family
                    .files
                    .iter()
                    .map(|file| file_score(face, file))
                    .min()
                    .unwrap_or(u32::MAX),
                catalog::normalize(&family.name) != catalog::normalize(&face.family),
                family.id.clone(),
            )
        });
        candidates.truncate(MAX_CANDIDATES);
        let mut result = FontVerification {
            candidates: candidates.iter().map(|f| f.name.clone()).collect(),
            candidate_records: Vec::new(),
            evidence: Vec::new(),
            compared_files: 0,
            matched: false,
            message: String::new(),
        };
        for family in &candidates {
            transport::check_cancel(cancel)?;
            let Some((index, _)) = family
                .files
                .iter()
                .enumerate()
                .min_by_key(|(_, file)| (file_score(face, file), file.path.clone()))
            else {
                continue;
            };
            let record = if let Some(record) = self.cached_font(family, index, cancel)? {
                progress(DownloadProgress {
                    message: format!("已重新校验官方缓存：{}", family.name),
                    received: 0,
                    total: None,
                });
                record
            } else {
                self.download_selected(family, Some(&[index]), cancel, &progress)?
                    .into_iter()
                    .next()
                    .context("official comparison file missing")?
            };
            result.compared_files += 1;
            result.matched = record.sha256.eq_ignore_ascii_case(&hash);
            result.candidate_records.push(FontVerificationCandidate {
                family_id: family.id.clone(),
                family_name: family.name.clone(),
                revision: record.revision.clone(),
                official_file_path: family.files[index].path.clone(),
                official_file_sha256: record.sha256.clone(),
                evidence: record.clone(),
                matched: result.matched,
            });
            result.evidence.push(record);
            if result.matched {
                break;
            }
        }
        transport::check_cancel(cancel)?;
        ensure!(
            current_hash(&face.path, cancel)? == hash,
            "local font changed during verification; rescan before verification"
        );
        result.message = if result.matched {
            format!(
                "当前本机字体 SHA-256 与固定版本官方文件完全一致；已比较 {} 个文件，许可结论需结合完整证据。",
                result.compared_files
            )
        } else if result.candidates.is_empty() {
            "本地官方目录未找到名称候选，无法自动核实来源或商用许可。".into()
        } else {
            format!(
                "已比较 {} 个候选官方文件，当前本机字节均不一致；可能是其他版本、格式或改动，保持待核实。",
                result.compared_files
            )
        };
        Ok(result)
    }

    /// Acquires one regular, upright representative and the complete license
    /// manifest at the catalog's immutable revision. Never downloads a family.
    pub fn preview_font(
        &self,
        family: &CatalogFamily,
        cancel: &AtomicBool,
        progress: impl Fn(DownloadProgress),
    ) -> Result<LicenseEvidence> {
        let index = family
            .files
            .iter()
            .enumerate()
            .min_by_key(|(_, file)| {
                let style = catalog::normalize(&file.style);
                (
                    !style.contains("regular"),
                    style.contains("italic"),
                    file.path.clone(),
                )
            })
            .map(|(index, _)| index)
            .context("official family has no preview font")?;
        if let Some(record) = self.cached_font(family, index, cancel)? {
            progress(DownloadProgress {
                message: format!("已重新校验官方缓存：{}", family.name),
                received: 0,
                total: None,
            });
            transport::check_cancel(cancel)?;
            return Ok(record);
        }
        self.download_selected(family, Some(&[index]), cancel, progress)?
            .into_iter()
            .next()
            .context("official preview missing")
    }
}

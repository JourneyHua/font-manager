use crate::{
    DownloadProgress, Sources,
    catalog::{self, LicenseDocument},
    transport, trust,
};
use anyhow::{Context, Result, ensure};
use chrono::Utc;
use font_core::model::{CatalogFamily, LicenseEvidence, LicenseKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

const MAX_FONT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_FAMILY_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_LICENSE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LICENSE_TOTAL: u64 = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct SavedLicense {
    path: String,
    url: String,
    sha256: String,
    file_path: PathBuf,
}
#[derive(Serialize)]
struct EvidenceSidecar<'a> {
    schema_version: u32,
    evidence: &'a LicenseEvidence,
    license_documents: &'a [SavedLicense],
}

pub(crate) fn identify_complete_license(text: &str) -> Result<LicenseKind> {
    let upper = text.to_ascii_uppercase();
    // Completeness checks guard against a short label, link or truncated response
    // being presented as the actual license. Preserve every byte in the sidecar.
    let ofl = text.len() >= 3500
        && [
            "SIL OPEN FONT LICENSE",
            "VERSION 1.1",
            "PREAMBLE",
            "DEFINITIONS",
            "PERMISSION & CONDITIONS",
            "TERMINATION",
            "DISCLAIMER",
        ]
        .iter()
        .all(|s| upper.contains(s));
    let apache = text.len() >= 8500
        && [
            "APACHE LICENSE",
            "VERSION 2.0",
            "TERMS AND CONDITIONS",
            "END OF TERMS AND CONDITIONS",
            "LIMITATION OF LIABILITY",
        ]
        .iter()
        .all(|s| upper.contains(s));
    let ufl = text.len() >= 3500
        && [
            "UBUNTU FONT LICENCE",
            "VERSION 1.0",
            "DEFINITIONS",
            "PERMISSION",
            "TERMINATION",
            "DISCLAIMER",
        ]
        .iter()
        .all(|s| upper.contains(s));
    match (ofl, apache, ufl) {
        (true, false, false) => Ok(LicenseKind::OfL),
        (false, true, false) => Ok(LicenseKind::Apache2),
        (false, false, true) => Ok(LicenseKind::Ufl),
        _ => anyhow::bail!(
            "official license is incomplete, ambiguous or unsupported; no verified evidence produced"
        ),
    }
}

#[derive(Deserialize)]
struct CachedSidecar {
    schema_version: u32,
    evidence: LicenseEvidence,
    license_documents: Vec<SavedLicense>,
}

fn bounded_cached_bytes(
    path: &Path,
    directory: &Path,
    maximum: u64,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    transport::check_cancel(cancel)?;
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink() && metadata.len() <= maximum,
        "invalid cached asset"
    );
    ensure!(
        path.canonicalize()?.starts_with(directory.canonicalize()?),
        "cached asset escaped transaction"
    );
    let mut file = File::open(path)?;
    let mut bytes = Vec::new();
    let mut block = [0; 64 * 1024];
    loop {
        transport::check_cancel(cancel)?;
        let read = file.read(&mut block)?;
        if read == 0 {
            break;
        }
        ensure!(
            bytes.len() as u64 + read as u64 <= maximum,
            "cached asset exceeds size limit"
        );
        bytes.extend_from_slice(&block[..read]);
    }
    transport::check_cancel(cancel)?;
    Ok(bytes)
}

impl Sources {
    /// Reads only completed transactions and rechecks current font and complete
    /// license bytes. A broken cache is a miss and can be acquired again.
    pub(crate) fn cached_font(
        &self,
        requested: &CatalogFamily,
        index: usize,
        cancel: &AtomicBool,
    ) -> Result<Option<LicenseEvidence>> {
        transport::check_cancel(cancel)?;
        let (family, documents) = self.resolve_family(requested)?;
        let font = family
            .files
            .get(index)
            .context("invalid official font selection")?;
        let revision = family
            .commit
            .as_deref()
            .context("missing immutable revision")?;
        let (repository, _) = trust::parse_source(&family.source_url, revision)?;
        trust::validate_raw(&font.download_url, &repository, revision, &font.path)?;
        let key = format!("{:x}", Sha256::digest(family.id.as_bytes()));
        let parent = self.paths.downloads.join(&key[..24]);
        if !parent.exists() {
            return Ok(None);
        }
        ensure!(
            parent.canonicalize()?.starts_with(&self.paths.downloads),
            "cache directory escaped app library"
        );
        for entry in fs::read_dir(parent)? {
            transport::check_cancel(cancel)?;
            let entry = entry?;
            if !entry.file_type()?.is_dir()
                || !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(&format!("{revision}-"))
            {
                continue;
            }
            let directory = entry.path();
            let target = directory.join("fonts").join(&font.path);
            let read = (|| -> Result<LicenseEvidence> {
                let sidecar = target.with_file_name(format!(
                    "{}.fontmanager-evidence.json",
                    target
                        .file_name()
                        .context("font lacks filename")?
                        .to_string_lossy()
                ));
                let saved: CachedSidecar = serde_json::from_slice(&bounded_cached_bytes(
                    &sidecar,
                    &directory,
                    MAX_LICENSE_TOTAL + 1024 * 1024,
                    cancel,
                )?)?;
                let record = saved.evidence;
                ensure!(
                    saved.schema_version == 1 && saved.license_documents.len() == documents.len(),
                    "incomplete cached manifest"
                );
                ensure!(
                    record.family == family.name
                        && record.source_url == family.source_url
                        && record.download_url == font.download_url
                        && record.revision == revision
                        && record.license_kind == family.license_kind
                        && record.file_path == target,
                    "cached provenance differs from official selection"
                );
                let bytes = bounded_cached_bytes(&target, &directory, MAX_FONT_BYTES, cancel)?;
                ensure!(
                    bytes.len() >= 12
                        && matches!(&bytes[..4], b"\0\x01\0\0" | b"OTTO" | b"ttcf" | b"true"),
                    "cached file is not an sfnt font"
                );
                let hash = format!("{:x}", Sha256::digest(&bytes));
                ensure!(
                    hash == record.sha256
                        && font
                            .sha256
                            .as_ref()
                            .is_none_or(|expected| expected.eq_ignore_ascii_case(&hash)),
                    "cached font hash changed"
                );
                let mut combined = String::new();
                let mut primary_kind = None;
                let mut license_total = 0u64;
                for (document, saved) in documents.iter().zip(saved.license_documents) {
                    trust::validate_raw(&document.url, &repository, revision, &document.path)?;
                    let path = directory.join("licenses").join(&document.path);
                    ensure!(
                        saved.path == document.path
                            && saved.url == document.url
                            && saved.file_path == path,
                        "cached license provenance changed"
                    );
                    let bytes = bounded_cached_bytes(&path, &directory, MAX_LICENSE_BYTES, cancel)?;
                    license_total += bytes.len() as u64;
                    ensure!(
                        license_total <= MAX_LICENSE_TOTAL
                            && format!("{:x}", Sha256::digest(&bytes)) == saved.sha256,
                        "cached license hash changed"
                    );
                    let text = std::str::from_utf8(&bytes)?;
                    ensure!(!text.contains('\0'), "invalid cached license text");
                    if document.url == family.license_url {
                        primary_kind = Some(identify_complete_license(text)?);
                    }
                    combined.push_str(&format!(
                        "\n===== {} =====\nOfficial URL: {}\nRevision: {revision}\n\n",
                        document.path, document.url
                    ));
                    combined.push_str(text);
                    combined.push('\n');
                }
                ensure!(
                    primary_kind == Some(family.license_kind) && combined == record.license_text,
                    "cached full license changed"
                );
                Ok(record)
            })();
            transport::check_cancel(cancel)?;
            if let Ok(record) = read {
                return Ok(Some(record));
            }
        }
        Ok(None)
    }

    pub(crate) fn resolve_family(
        &self,
        requested: &CatalogFamily,
    ) -> Result<(CatalogFamily, Vec<LicenseDocument>)> {
        let current = self.snapshot()?;
        let snapshot = if current
            .families
            .iter()
            .any(|f| f.id == requested.id && f.commit == requested.commit)
        {
            current
        } else {
            std::sync::Arc::new(catalog::bundled()?)
        };
        if let Some(family) = snapshot
            .families
            .iter()
            .find(|f| f.id == requested.id && f.commit == requested.commit)
        {
            // Callers cannot splice an unrelated official license or URL into
            // a real family. All safety-critical fields come from the snapshot.
            ensure!(
                serde_json::to_value(family)? == serde_json::to_value(requested)?,
                "catalog selection changed or was modified; select the official family again"
            );
            let documents = snapshot
                .license_documents
                .get(&family.id)
                .cloned()
                .context("missing bound license manifest")?;
            ensure!(
                !documents.is_empty() && family.license_kind != LicenseKind::Unknown,
                "this official snapshot has no complete bound license; download withheld"
            );
            return Ok((family.clone(), documents));
        }
        anyhow::bail!("family is not in the official catalog; refresh and select a candidate")
    }

    /// Downloads untouched official font files into the app's library. License
    /// documents are acquired first at the same immutable revision. A whole
    /// family becomes visible through one directory rename only after success.
    pub fn download(
        &self,
        family: &CatalogFamily,
        cancel: &AtomicBool,
        progress: impl Fn(DownloadProgress),
    ) -> Result<Vec<LicenseEvidence>> {
        self.download_selected(family, None, cancel, progress)
    }

    pub(crate) fn download_selected(
        &self,
        family: &CatalogFamily,
        selection: Option<&[usize]>,
        cancel: &AtomicBool,
        progress: impl Fn(DownloadProgress),
    ) -> Result<Vec<LicenseEvidence>> {
        transport::check_cancel(cancel)?;
        let (family, documents) = self.resolve_family(family)?;
        let selected: Vec<_> = match selection {
            Some(indices) => indices
                .iter()
                .map(|index| {
                    family
                        .files
                        .get(*index)
                        .context("invalid official font selection")
                })
                .collect::<Result<_>>()?,
            None => family.files.iter().collect(),
        };
        ensure!(
            !selected.is_empty(),
            "official family has no selected font files"
        );
        let revision = family
            .commit
            .as_deref()
            .context("missing immutable revision")?;
        let (repository, _) = trust::parse_source(&family.source_url, revision)?;
        let key = format!("{:x}", Sha256::digest(family.id.as_bytes()));
        let parent = self.paths.downloads.join(&key[..24]);
        fs::create_dir_all(&parent)?;
        let canonical_parent = parent.canonicalize()?;
        ensure!(
            canonical_parent.starts_with(&self.paths.downloads),
            "download directory escaped app library"
        );
        let staging = tempfile::Builder::new()
            .prefix(".fontmanager-partial-")
            .tempdir_in(&canonical_parent)?;
        let suffix = staging
            .path()
            .file_name()
            .context("missing transaction name")?
            .to_string_lossy();
        let final_directory = canonical_parent.join(format!(
            "{revision}-{}",
            suffix.trim_start_matches(".fontmanager-partial-")
        ));
        ensure!(
            !final_directory.exists(),
            "download transaction already exists"
        );
        let mut saved_documents = Vec::new();
        let mut license_text = String::new();
        let mut primary_kind = None;
        let mut license_total = 0u64;
        for document in &documents {
            transport::check_cancel(cancel)?;
            trust::validate_raw(&document.url, &repository, revision, &document.path)?;
            progress(DownloadProgress {
                message: format!("正在保存完整许可：{}", document.path),
                received: 0,
                total: None,
            });
            let bytes = self.asset_bytes(&document.url, cancel, MAX_LICENSE_BYTES)?;
            license_total += bytes.len() as u64;
            ensure!(
                license_total <= MAX_LICENSE_TOTAL,
                "family license documents exceed size limit"
            );
            let text = std::str::from_utf8(&bytes)
                .context("official license is not UTF-8; cannot safely retain and display it")?;
            ensure!(!text.contains('\0'), "invalid official license text");
            if document.url == family.license_url {
                primary_kind = Some(identify_complete_license(text)?);
            }
            let relative = PathBuf::from("licenses").join(&document.path);
            let target = staging.path().join(&relative);
            fs::create_dir_all(target.parent().context("license has no parent")?)?;
            let mut output = File::create(&target)?;
            output.write_all(&bytes)?;
            output.sync_all()?;
            saved_documents.push(SavedLicense {
                path: document.path.clone(),
                url: document.url.clone(),
                sha256: format!("{:x}", Sha256::digest(&bytes)),
                file_path: final_directory.join(relative),
            });
            license_text.push_str(&format!(
                "\n===== {} =====\nOfficial URL: {}\nRevision: {revision}\n\n",
                document.path, document.url
            ));
            license_text.push_str(text);
            license_text.push('\n');
        }
        ensure!(
            primary_kind == Some(family.license_kind),
            "downloaded license differs from the catalog declaration; no verified evidence produced"
        );
        let mut evidence = Vec::new();
        let mut total_received = 0u64;
        for font in selected {
            transport::check_cancel(cancel)?;
            trust::validate_raw(&font.download_url, &repository, revision, &font.path)?;
            let relative = PathBuf::from("fonts").join(&font.path);
            let target = staging.path().join(&relative);
            fs::create_dir_all(target.parent().context("font has no parent")?)?;
            let (mut response, expected) =
                self.asset_response(&font.download_url, cancel, MAX_FONT_BYTES)?;
            let mut output = File::create(&target)?;
            let mut digest = Sha256::new();
            let mut received = 0u64;
            let mut magic = Vec::with_capacity(4);
            let mut chunk = [0u8; 64 * 1024];
            progress(DownloadProgress {
                message: format!("正在下载：{}", font.path),
                received,
                total: expected,
            });
            loop {
                transport::check_cancel(cancel)?;
                let n = response
                    .read(&mut chunk)
                    .context("font download interrupted")?;
                if n == 0 {
                    break;
                }
                received += n as u64;
                total_received += n as u64;
                ensure!(
                    received <= MAX_FONT_BYTES && total_received <= MAX_FAMILY_BYTES,
                    "font or family exceeds download size limit"
                );
                if magic.len() < 4 {
                    magic.extend_from_slice(&chunk[..n.min(4 - magic.len())]);
                }
                output.write_all(&chunk[..n])?;
                digest.update(&chunk[..n]);
                progress(DownloadProgress {
                    message: format!("正在下载：{}", font.path),
                    received,
                    total: expected,
                });
            }
            ensure!(
                expected.is_none_or(|n| n == received),
                "font response was truncated"
            );
            ensure!(
                received >= 12
                    && matches!(
                        magic.as_slice(),
                        b"\0\x01\0\0" | b"OTTO" | b"ttcf" | b"true"
                    ),
                "official response is not an sfnt font (HTML or Git LFS pointer refused)"
            );
            output.sync_all()?;
            let hash = format!("{:x}", digest.finalize());
            ensure!(
                font.sha256
                    .as_ref()
                    .is_none_or(|expected| expected.eq_ignore_ascii_case(&hash)),
                "official font hash differs from the pinned catalog"
            );
            let record = LicenseEvidence {
                sha256: hash,
                family: family.name.clone(),
                file_path: final_directory.join(&relative),
                source_url: family.source_url.clone(),
                download_url: font.download_url.clone(),
                revision: revision.into(),
                license_kind: family.license_kind,
                license_text: license_text.clone(),
                acquired_at: Utc::now().to_rfc3339(),
            };
            let sidecar = target.with_file_name(format!(
                "{}.fontmanager-evidence.json",
                target
                    .file_name()
                    .context("font lacks filename")?
                    .to_string_lossy()
            ));
            let mut output = File::create(sidecar)?;
            serde_json::to_writer_pretty(
                &mut output,
                &EvidenceSidecar {
                    schema_version: 1,
                    evidence: &record,
                    license_documents: &saved_documents,
                },
            )?;
            output.flush()?;
            output.sync_all()?;
            evidence.push(record);
        }
        transport::check_cancel(cancel)?;
        // Staging remains owned by TempDir. On every error/cancellation its drop
        // removes fonts, licenses and sidecars; a completed transaction is atomic.
        fs::rename(staging.path(), &final_directory)
            .context("cannot atomically publish downloaded family")?;
        progress(DownloadProgress {
            message: format!(
                "已保存 {}：{} 个原始字体文件与完整许可",
                family.name,
                evidence.len()
            ),
            received: total_received,
            total: Some(total_received),
        });
        Ok(evidence)
    }
}

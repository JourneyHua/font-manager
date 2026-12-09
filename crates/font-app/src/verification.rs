//! Incremental verification shared by the desktop worker and command line.
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Duration, Utc};
use font_core::{FontFace, LicenseAssessment, LicenseEvidence, LicenseStatus, store::Store};
use font_sources::{FontVerificationCandidate, SourceReference, Sources};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const AUDIT_CACHE_SCHEMA: u32 = 2;

#[derive(Clone, Copy, Debug, Default)]
pub struct AuditOptions {
    pub force: bool,
    pub offline: bool,
}

#[derive(Clone, Debug)]
pub struct AuditProgress {
    pub completed: usize,
    pub total: usize,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FontAudit {
    pub font_id: String,
    pub path: PathBuf,
    pub face_index: u32,
    pub sha256: String,
    pub candidates: Vec<String>,
    /// Concrete official files actually compared; a mismatch cannot license local bytes.
    #[serde(default)]
    pub candidate_records: Vec<FontVerificationCandidate>,
    /// Reading material only; it never authenticates this file or grants a license status.
    #[serde(default)]
    pub source_references: Vec<SourceReference>,
    pub compared_files: usize,
    pub matched: bool,
    pub reused: bool,
    pub assessment: LicenseAssessment,
    pub message: String,
    pub checked_at: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AuditReport {
    pub fonts: Vec<FontAudit>,
    pub checked: usize,
    pub reused: usize,
    pub verified: usize,
    pub errors: usize,
    pub cancelled: bool,
    pub offline: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedAudit {
    schema: u32,
    sha256: String,
    face_index: u32,
    catalog_revision: String,
    #[serde(default)]
    reference_catalog_revision: String,
    evidence_revision: String,
    checked_at: String,
    candidates: Vec<String>,
    #[serde(default)]
    candidate_records: Vec<FontVerificationCandidate>,
    #[serde(default)]
    source_references: Vec<SourceReference>,
    compared_files: usize,
    matched: bool,
    message: String,
}

impl CachedAudit {
    fn is_current(&self, face: &FontFace, catalog: &str, references: &str, evidence: &str) -> bool {
        let age = DateTime::parse_from_rfc3339(&self.checked_at)
            .map(|checked| Utc::now().signed_duration_since(checked));
        self.schema == AUDIT_CACHE_SCHEMA
            && self.sha256.eq_ignore_ascii_case(&face.sha256)
            && self.face_index == face.face_index
            && self.catalog_revision == catalog
            && self.reference_catalog_revision == references
            && self.evidence_revision == evidence
            && age.is_ok_and(|age| age >= Duration::zero() && age < Duration::days(7))
    }
}

/// Rehashes each supplied face's file before consulting persistent audit state.
/// Only complete checks are cached. Offline assessment never creates a successful
/// online check. Cancellation retains completed faces and returns an unbound error
/// row for the interrupted face.
pub fn run_audit(
    store: &Store,
    sources: &Sources,
    fonts: &[FontFace],
    options: AuditOptions,
    cancel: &AtomicBool,
    progress: impl Fn(AuditProgress),
) -> Result<AuditReport> {
    let mut report = AuditReport {
        offline: options.offline,
        ..Default::default()
    };
    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        return Ok(report);
    }
    let catalog = sources.load_catalog()?;
    let catalog_revision = digest(&serde_json::to_vec(&catalog)?);
    let reference_catalog_revision = sources.reference_catalog_revision()?;
    let mut evidence = store.load_evidence()?;
    for face in fonts {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let completed = report.fonts.len();
        progress(AuditProgress {
            completed,
            total: fonts.len(),
            message: format!("核查 {} · {}", face.family, face.subfamily),
        });
        // An unreadable or changed local file must not inherit a former hash verdict.
        let mut unbound = face.clone();
        unbound.sha256.clear();
        let mut row = FontAudit {
            font_id: face.id.clone(),
            path: face.path.clone(),
            face_index: face.face_index,
            sha256: face.sha256.clone(),
            candidates: Vec::new(),
            candidate_records: Vec::new(),
            source_references: Vec::new(),
            compared_files: 0,
            matched: false,
            reused: false,
            assessment: font_core::license::assess(&unbound, &evidence, &catalog),
            message: String::new(),
            checked_at: None,
            error: None,
        };
        let mut checked = false;
        let mut cache_key = String::new();
        let outcome = (|| -> Result<()> {
            cache_key = format!(
                "font-audit:v1:{}",
                digest(&serde_json::to_vec(&(&face.path, face.face_index))?)
            );
            let actual_hash = hash_file(&face.path, cancel)?;
            row.sha256.clone_from(&actual_hash);
            ensure!(
                actual_hash.eq_ignore_ascii_case(&face.sha256),
                "本地文件已变化，请重新扫描后核查"
            );
            row.assessment = font_core::license::assess(face, &evidence, &catalog);
            row.source_references = sources.query_references(face, cancel)?;
            let existing_evidence_revision = evidence_revision(face, &evidence)?;
            let cached = store
                .setting(&cache_key)?
                .and_then(|value| serde_json::from_str::<CachedAudit>(&value).ok())
                .filter(|cached| {
                    cached.is_current(
                        face,
                        &catalog_revision,
                        &reference_catalog_revision,
                        &existing_evidence_revision,
                    )
                });
            if let Some(cached) = cached.filter(|_| !options.force) {
                ensure!(!cancel.load(Ordering::Relaxed), "核查已取消");
                row.candidates = cached.candidates;
                row.candidate_records = cached.candidate_records;
                row.source_references = cached.source_references;
                row.compared_files = cached.compared_files;
                row.matched = cached.matched;
                row.message = if options.offline {
                    format!("离线复用：{}", cached.message)
                } else {
                    format!("复用核查：{}", cached.message)
                };
                row.checked_at = Some(cached.checked_at);
                row.reused = true;
                return Ok(());
            }
            if options.offline {
                row.candidates = sources
                    .lookup(face, cancel)?
                    .into_iter()
                    .map(|family| family.name)
                    .collect();
                ensure!(!cancel.load(Ordering::Relaxed), "核查已取消");
                row.message = "离线评估：仅使用本地证据，尚未进行本次官方文件比对".into();
                return Ok(());
            }
            // A forced/expired failed attempt must be retried on the next run.
            store.set_setting(&cache_key, "")?;
            checked = true;
            let verified = sources.verify_font(face, cancel, |update| {
                progress(AuditProgress {
                    completed,
                    total: fonts.len(),
                    message: update.message,
                })
            })?;
            ensure!(!cancel.load(Ordering::Relaxed), "核查已取消");
            for item in verified.evidence {
                store.add_evidence(&item)?;
                evidence.push(item);
            }
            row.assessment = font_core::license::assess(face, &evidence, &catalog);
            row.candidates = verified.candidates;
            row.candidate_records = verified.candidate_records;
            row.compared_files = verified.compared_files;
            row.matched = verified.matched;
            row.message = verified.message;
            row.checked_at = Some(Utc::now().to_rfc3339());
            let cached = CachedAudit {
                schema: AUDIT_CACHE_SCHEMA,
                sha256: face.sha256.to_ascii_lowercase(),
                face_index: face.face_index,
                catalog_revision: catalog_revision.clone(),
                reference_catalog_revision: reference_catalog_revision.clone(),
                evidence_revision: evidence_revision(face, &evidence)?,
                checked_at: row.checked_at.clone().unwrap_or_default(),
                candidates: row.candidates.clone(),
                candidate_records: row.candidate_records.clone(),
                source_references: row.source_references.clone(),
                compared_files: row.compared_files,
                matched: row.matched,
                message: row.message.clone(),
            };
            ensure!(!cancel.load(Ordering::Relaxed), "核查已取消");
            store.set_setting(&cache_key, &serde_json::to_string(&cached)?)?;
            Ok(())
        })();
        if let Err(error) = outcome {
            // Return the interrupted face too so callers can revoke its old proof.
            // A failed check cannot bind old evidence to the current local file.
            row.assessment = font_core::license::assess(&unbound, &evidence, &catalog);
            row.candidates.clear();
            row.candidate_records.clear();
            row.compared_files = 0;
            row.matched = false;
            row.reused = false;
            row.message = format!("核查失败：{error:#}");
            row.error = Some(format!("{error:#}"));
            row.checked_at = None;
            if !cache_key.is_empty() {
                store.set_setting(&cache_key, "")?;
            }
            report.errors += 1;
        }
        report.checked += usize::from(checked);
        report.reused += usize::from(row.reused);
        report.verified += usize::from(row.assessment.status == LicenseStatus::VerifiedOpen);
        let message = format!("{}：{}", face.family, row.message);
        report.fonts.push(row);
        progress(AuditProgress {
            completed: report.fonts.len(),
            total: fonts.len(),
            message,
        });
    }
    report.cancelled = cancel.load(Ordering::Relaxed);
    Ok(report)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn evidence_revision(face: &FontFace, evidence: &[LicenseEvidence]) -> Result<String> {
    // Evidence acquisition time/path are incidental; Store deduplicates the same way.
    let mut canonical = BTreeSet::new();
    for item in evidence
        .iter()
        .filter(|item| item.sha256.eq_ignore_ascii_case(&face.sha256))
    {
        let mut item = item.clone();
        item.sha256 = item.sha256.to_ascii_lowercase();
        item.acquired_at.clear();
        item.file_path = PathBuf::new();
        canonical.insert(serde_json::to_vec(&item)?);
    }
    Ok(digest(&serde_json::to_vec(&canonical)?))
}

fn hash_file(path: &Path, cancel: &AtomicBool) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("无法读取字体 {}", path.display()))?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        ensure!(!cancel.load(Ordering::Relaxed), "核查已取消");
        let count = file.read(&mut buffer).context("无法计算字体指纹")?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use font_core::{AppPaths, FontOrigin, LicenseKind};
    use font_sources::OfficialFontTransport;
    use std::{
        fs,
        sync::{Arc, atomic::AtomicUsize},
        time::{SystemTime, UNIX_EPOCH},
    };

    struct OfficialAssets(std::collections::BTreeMap<String, Vec<u8>>);
    impl OfficialFontTransport for OfficialAssets {
        fn fetch(&self, url: &str, _: &AtomicBool, _: u64) -> Result<Vec<u8>> {
            self.0
                .get(url)
                .cloned()
                .with_context(|| format!("unexpected fixture URL: {url}"))
        }
    }

    struct ReplacingAssets {
        assets: OfficialAssets,
        font_url: String,
        local_path: PathBuf,
        replacement: Vec<u8>,
        cancel_during_fetch: bool,
    }
    impl OfficialFontTransport for ReplacingAssets {
        fn fetch(&self, url: &str, cancel: &AtomicBool, maximum: u64) -> Result<Vec<u8>> {
            let bytes = self.assets.fetch(url, cancel, maximum)?;
            if url == self.font_url {
                fs::write(&self.local_path, &self.replacement)?;
                if self.cancel_during_fetch {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
            Ok(bytes)
        }
    }

    struct UnavailableTransport(Arc<AtomicUsize>);
    impl OfficialFontTransport for UnavailableTransport {
        fn fetch(&self, _url: &str, _cancel: &AtomicBool, _maximum: u64) -> Result<Vec<u8>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            anyhow::bail!("simulated unavailable upstream")
        }
    }

    struct TestData(PathBuf);
    impl TestData {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("font-manager-audit-{}-{nonce}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn paths(&self) -> AppPaths {
            AppPaths::new(self.0.join("data"))
        }
        fn font(&self) -> FontFace {
            let path = self.0.join("AuditFixtureUnlisted7249.ttf");
            fs::write(&path, font_bytes()).unwrap();
            font_core::scan::parse_file(&path, FontOrigin::Folder)
                .unwrap()
                .remove(0)
        }
    }
    impl Drop for TestData {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn font_bytes() -> Vec<u8> {
        let mut head = vec![0; 54];
        head[12..16].copy_from_slice(&0x5f0f3cf5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut hhea = vec![0; 36];
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes());
        let tables = [
            (b"head", head),
            (b"hhea", hhea),
            (b"maxp", vec![0, 0, 0x50, 0, 0, 2]),
        ];
        let mut bytes = vec![0; 12 + tables.len() * 16];
        bytes[..4].copy_from_slice(&0x00010000u32.to_be_bytes());
        bytes[4..6].copy_from_slice(&(tables.len() as u16).to_be_bytes());
        for (i, (tag, data)) in tables.into_iter().enumerate() {
            let pos = 12 + i * 16;
            bytes[pos..pos + 4].copy_from_slice(tag);
            let offset = bytes.len() as u32;
            bytes[pos + 8..pos + 12].copy_from_slice(&offset.to_be_bytes());
            bytes[pos + 12..pos + 16].copy_from_slice(&(data.len() as u32).to_be_bytes());
            bytes.extend(data);
            while !bytes.len().is_multiple_of(4) {
                bytes.push(0);
            }
        }
        bytes
    }

    #[test]
    fn failed_force_check_cannot_keep_verified_evidence_after_local_file_changes() {
        assert_interrupted_evidence_check(false);
    }

    #[test]
    fn cancelled_force_check_returns_unbound_inflight_font_after_local_file_changes() {
        assert_interrupted_evidence_check(true);
    }

    fn assert_interrupted_evidence_check(cancel_during_fetch: bool) {
        let data = TestData::new();
        let mut font = data.font();
        font.family = "ZCOOL KuaiLe".into();
        font.full_name = "ZCOOL KuaiLe Regular".into();
        font.postscript_name = "ZCOOLKuaiLe-Regular".into();
        let selected = Sources::new(data.paths())
            .unwrap()
            .load_catalog()
            .unwrap()
            .into_iter()
            .find(|family| family.name == font.family)
            .unwrap();
        let assets = std::collections::BTreeMap::from([
            (
                selected.license_url.clone(),
                include_bytes!("../../font-core/tests/fixtures/zcool-kuaile-OFL.txt").to_vec(),
            ),
            (selected.files[0].download_url.clone(), font_bytes()),
        ]);
        let sources =
            Sources::with_transport(data.paths(), Arc::new(OfficialAssets(assets.clone())))
                .unwrap();
        let store = Store::open(&data.paths()).unwrap();
        let cancel = AtomicBool::new(false);
        let initial = run_audit(
            &store,
            &sources,
            std::slice::from_ref(&font),
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!((initial.verified, initial.errors), (1, 0));
        let mut replacement = font_bytes();
        replacement.push(99);
        let replacing = Sources::with_transport(
            AppPaths::new(data.0.join("fresh-source-cache")),
            Arc::new(ReplacingAssets {
                assets: OfficialAssets(assets),
                font_url: selected.files[0].download_url.clone(),
                local_path: font.path.clone(),
                replacement: replacement.clone(),
                cancel_during_fetch,
            }),
        )
        .unwrap();
        let failed = run_audit(
            &store,
            &replacing,
            std::slice::from_ref(&font),
            AuditOptions {
                force: true,
                offline: false,
            },
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(fs::read(&font.path).unwrap(), replacement);
        assert_eq!(
            failed.fonts.len(),
            1,
            "the interrupted font must be returned to revoke its old proof"
        );
        assert_eq!(failed.cancelled, cancel_during_fetch);
        assert_eq!((failed.checked, failed.errors, failed.verified), (1, 1, 0));
        assert!(failed.fonts[0].error.is_some());
        assert_ne!(
            failed.fonts[0].assessment.status,
            LicenseStatus::VerifiedOpen
        );
        assert!(!failed.fonts[0].matched);
        assert!(failed.fonts[0].checked_at.is_none());
        fs::write(&font.path, font_bytes()).unwrap();
        cancel.store(false, Ordering::Relaxed);
        let retried = run_audit(
            &store,
            &sources,
            std::slice::from_ref(&font),
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(
            (
                retried.checked,
                retried.reused,
                retried.verified,
                retried.errors
            ),
            (1, 0, 1, 0)
        );
    }

    #[test]
    fn early_force_errors_and_cancellation_revoke_persisted_exact_candidates() {
        for cancel_before_hash in [false, true] {
            let data = TestData::new();
            let mut font = data.font();
            font.family = "ZCOOL KuaiLe".into();
            font.full_name = "ZCOOL KuaiLe Regular".into();
            font.postscript_name = "ZCOOLKuaiLe-Regular".into();
            let selected = Sources::new(data.paths())
                .unwrap()
                .load_catalog()
                .unwrap()
                .into_iter()
                .find(|family| family.name == font.family)
                .unwrap();
            let sources = Sources::with_transport(
                data.paths(),
                Arc::new(OfficialAssets(std::collections::BTreeMap::from([
                    (
                        selected.license_url.clone(),
                        include_bytes!("../../font-core/tests/fixtures/zcool-kuaile-OFL.txt")
                            .to_vec(),
                    ),
                    (selected.files[0].download_url.clone(), font_bytes()),
                ]))),
            )
            .unwrap();
            let store = Store::open(&data.paths()).unwrap();
            let cancel = AtomicBool::new(false);
            let initial = run_audit(
                &store,
                &sources,
                std::slice::from_ref(&font),
                AuditOptions::default(),
                &cancel,
                |_| {},
            )
            .unwrap();
            assert_eq!((initial.verified, initial.errors), (1, 0));
            assert_eq!(initial.fonts[0].candidate_records.len(), 1);
            if !cancel_before_hash {
                let mut changed = font_bytes();
                changed.push(77);
                fs::write(&font.path, changed).unwrap();
            }
            let failed = run_audit(
                &store,
                &sources,
                std::slice::from_ref(&font),
                AuditOptions {
                    offline: false,
                    force: true,
                },
                &cancel,
                |update| {
                    if cancel_before_hash && update.completed == 0 {
                        cancel.store(true, Ordering::Relaxed);
                    }
                },
            )
            .unwrap();
            assert_eq!((failed.errors, failed.verified, failed.reused), (1, 0, 0));
            assert_eq!(failed.cancelled, cancel_before_hash);
            assert!(failed.fonts[0].candidate_records.is_empty());
            assert!(failed.fonts[0].candidates.is_empty());
            assert!(!failed.fonts[0].matched);
            assert!(failed.fonts[0].checked_at.is_none());
            fs::write(&font.path, font_bytes()).unwrap();
            cancel.store(false, Ordering::Relaxed);
            drop(store);
            let reopened = Store::open(&data.paths()).unwrap();
            let restarted = Sources::with_transport(
                data.paths(),
                Arc::new(UnavailableTransport(Arc::new(AtomicUsize::new(0)))),
            )
            .unwrap();
            let offline = run_audit(
                &reopened,
                &restarted,
                &[font],
                AuditOptions {
                    offline: true,
                    force: false,
                },
                &cancel,
                |_| {},
            )
            .unwrap();
            assert_eq!(
                (offline.checked, offline.reused, offline.errors),
                (0, 0, 0),
                "an attempted forced check must revoke the previous replaceable candidate even when interrupted before hashing"
            );
            assert!(offline.fonts[0].candidate_records.is_empty());
            assert!(!offline.fonts[0].matched);
            assert!(offline.fonts[0].checked_at.is_none());
        }
    }

    #[test]
    fn exact_official_evidence_survives_offline_restart_but_cannot_license_changed_bytes() {
        let data = TestData::new();
        let mut font = data.font();
        font.family = "ZCOOL KuaiLe".into();
        font.full_name = "ZCOOL KuaiLe Regular".into();
        font.postscript_name = "ZCOOLKuaiLe-Regular".into();
        let selected = Sources::new(data.paths())
            .unwrap()
            .load_catalog()
            .unwrap()
            .into_iter()
            .find(|family| family.name == font.family)
            .unwrap();
        let assets = OfficialAssets(std::collections::BTreeMap::from([
            (
                selected.license_url.clone(),
                include_bytes!("../../font-core/tests/fixtures/zcool-kuaile-OFL.txt").to_vec(),
            ),
            (selected.files[0].download_url.clone(), font_bytes()),
        ]));
        let sources = Sources::with_transport(data.paths(), Arc::new(assets)).unwrap();
        let cancel = AtomicBool::new(false);
        {
            let store = Store::open(&data.paths()).unwrap();
            let first = run_audit(
                &store,
                &sources,
                &[font.clone()],
                AuditOptions::default(),
                &cancel,
                |_| {},
            )
            .unwrap();
            assert_eq!(
                (first.checked, first.reused, first.verified, first.errors),
                (1, 0, 1, 0)
            );
            assert!(first.fonts[0].matched);
            assert!(first.fonts[0].checked_at.is_some());
            let json = serde_json::to_value(&first.fonts[0]).unwrap();
            let candidates = json["candidate_records"]
                .as_array()
                .expect("exact official candidates must be part of the public audit output");
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0]["family_id"], selected.id);
            assert_eq!(candidates[0]["family_name"], "ZCOOL KuaiLe");
            assert_eq!(candidates[0]["revision"], selected.commit.clone().unwrap());
            assert_eq!(candidates[0]["official_file_path"], selected.files[0].path);
            assert_eq!(candidates[0]["official_file_sha256"], font.sha256);
            assert_eq!(candidates[0]["evidence"]["sha256"], font.sha256);
            assert_eq!(candidates[0]["matched"], true);
        }
        let store = Store::open(&data.paths()).unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let restarted = Sources::with_transport(
            data.paths(),
            Arc::new(UnavailableTransport(attempts.clone())),
        )
        .unwrap();
        let offline = run_audit(
            &store,
            &restarted,
            &[font.clone()],
            AuditOptions {
                offline: true,
                force: false,
            },
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(
            (offline.checked, offline.reused, offline.verified),
            (0, 1, 1)
        );
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
        let offline_json = serde_json::to_value(&offline.fonts[0]).unwrap();
        assert_eq!(
            offline_json["candidate_records"][0]["official_file_sha256"],
            font.sha256
        );
        assert_eq!(offline_json["candidate_records"][0]["matched"], true);
        let mut modified = font_bytes();
        modified.push(42);
        fs::write(&font.path, &modified).unwrap();
        font.sha256 = digest(&modified);
        let changed = run_audit(
            &store,
            &restarted,
            &[font],
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(
            (
                changed.checked,
                changed.reused,
                changed.verified,
                changed.errors
            ),
            (1, 0, 0, 0)
        );
        assert!(!changed.fonts[0].matched);
        assert_eq!(changed.fonts[0].candidate_records.len(), 1);
        let candidate = &changed.fonts[0].candidate_records[0];
        assert_eq!(candidate.family_id, selected.id);
        assert_eq!(candidate.official_file_sha256, digest(&font_bytes()));
        assert_ne!(candidate.official_file_sha256, changed.fonts[0].sha256);
        assert!(
            !candidate.matched,
            "a same-name mismatch must never inherit the previous exact match"
        );
        assert_eq!(
            attempts.load(Ordering::Relaxed),
            0,
            "intact official asset cache should be reread without a fetch"
        );
    }

    #[test]
    fn only_changed_file_rechecks_and_stale_scan_cannot_reuse_a_previous_verdict() {
        let data = TestData::new();
        let first = data.font();
        let second_path = data.0.join("AnotherAuditFixtureUnlisted2001.ttf");
        fs::write(&second_path, font_bytes()).unwrap();
        let second = font_core::scan::parse_file(&second_path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let store = Store::open(&data.paths()).unwrap();
        let sources = Sources::new(data.paths()).unwrap();
        let cancel = AtomicBool::new(false);
        let initial = run_audit(
            &store,
            &sources,
            &[first.clone(), second.clone()],
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!((initial.checked, initial.reused), (2, 0));
        let mut changed = font_bytes();
        changed.push(42);
        fs::write(&first.path, changed).unwrap();
        let stale = run_audit(
            &store,
            &sources,
            &[first.clone(), second.clone()],
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!((stale.errors, stale.reused), (1, 1));
        assert_ne!(
            stale.fonts[0].assessment.status,
            LicenseStatus::VerifiedOpen
        );
        let fresh = font_core::scan::parse_file(&first.path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let next = run_audit(
            &store,
            &sources,
            &[fresh, second],
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!((next.checked, next.reused, next.errors), (1, 1, 0));
    }

    #[test]
    fn new_evidence_rechecks_only_the_affected_fingerprint() {
        let data = TestData::new();
        let first = data.font();
        let second_path = data.0.join("AnotherAuditFixtureUnlisted2001.ttf");
        let mut second_bytes = font_bytes();
        second_bytes.push(7);
        fs::write(&second_path, second_bytes).unwrap();
        let second = font_core::scan::parse_file(&second_path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let store = Store::open(&data.paths()).unwrap();
        let sources = Sources::new(data.paths()).unwrap();
        let cancel = AtomicBool::new(false);
        run_audit(
            &store,
            &sources,
            &[first.clone(), second.clone()],
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        store
            .add_evidence(&LicenseEvidence {
                sha256: first.sha256.clone(),
                family: first.family.clone(),
                file_path: first.path.clone(),
                source_url: "https://example.invalid/source".into(),
                download_url: "https://example.invalid/font.ttf".into(),
                revision: "a".repeat(40),
                license_kind: LicenseKind::Unknown,
                license_text: "untrusted partial text".into(),
                acquired_at: Utc::now().to_rfc3339(),
            })
            .unwrap();
        let next = run_audit(
            &store,
            &sources,
            &[first, second],
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!((next.checked, next.reused, next.verified), (1, 1, 0));
    }

    #[test]
    fn offline_never_fetches_or_caches_a_success_and_network_errors_retry_per_font() {
        let data = TestData::new();
        let mut font = data.font();
        font.family = "ZCOOL KuaiLe".into();
        font.full_name = "ZCOOL KuaiLe Regular".into();
        let untouched_path = data.0.join("AnotherAuditFixtureUnlisted2001.ttf");
        fs::write(&untouched_path, font_bytes()).unwrap();
        let untouched = font_core::scan::parse_file(&untouched_path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let store = Store::open(&data.paths()).unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let sources = Sources::with_transport(
            data.paths(),
            Arc::new(UnavailableTransport(attempts.clone())),
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let offline = run_audit(
            &store,
            &sources,
            &[font.clone()],
            AuditOptions {
                offline: true,
                force: false,
            },
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
        assert_eq!((offline.checked, offline.reused, offline.errors), (0, 0, 0));
        assert!(offline.fonts[0].checked_at.is_none());
        assert!(!offline.fonts[0].matched);
        let first = run_audit(
            &store,
            &sources,
            &[font.clone(), untouched],
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(
            (first.checked, first.reused, first.errors, first.fonts.len()),
            (2, 0, 1, 2)
        );
        assert!(
            first.fonts[0]
                .error
                .as_ref()
                .unwrap()
                .contains("simulated unavailable upstream")
        );
        let before = attempts.load(Ordering::Relaxed);
        let retried = run_audit(
            &store,
            &sources,
            &[font],
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!((retried.checked, retried.reused, retried.errors), (1, 0, 1));
        assert!(attempts.load(Ordering::Relaxed) > before);
    }

    #[test]
    fn cancellation_keeps_completed_faces_and_does_not_cache_unstarted_faces() {
        let data = TestData::new();
        let first = data.font();
        let second_path = data.0.join("AnotherAuditFixtureUnlisted2001.ttf");
        fs::write(&second_path, font_bytes()).unwrap();
        let second = font_core::scan::parse_file(&second_path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let store = Store::open(&data.paths()).unwrap();
        let sources = Sources::new(data.paths()).unwrap();
        let cancel = AtomicBool::new(false);
        let interrupted = run_audit(
            &store,
            &sources,
            &[first.clone(), second.clone()],
            AuditOptions::default(),
            &cancel,
            |update| {
                if update.completed == 1 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        )
        .unwrap();
        assert!(interrupted.cancelled);
        assert_eq!((interrupted.checked, interrupted.fonts.len()), (1, 1));
        cancel.store(false, Ordering::Relaxed);
        let resumed = run_audit(
            &store,
            &sources,
            &[first, second],
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!((resumed.checked, resumed.reused, resumed.errors), (1, 1, 0));
    }

    #[test]
    fn offline_reference_material_remains_separate_from_file_evidence_and_survives_restart() {
        let data = TestData::new();
        let mut font = data.font();
        font.family = "Arial".into();
        font.full_name = "Arial Regular".into();
        font.postscript_name = "ArialMT".into();
        let attempts = Arc::new(AtomicUsize::new(0));
        let sources = Sources::with_transport(
            data.paths(),
            Arc::new(UnavailableTransport(attempts.clone())),
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let first;
        {
            let store = Store::open(&data.paths()).unwrap();
            first = run_audit(
                &store,
                &sources,
                std::slice::from_ref(&font),
                AuditOptions {
                    offline: true,
                    force: false,
                },
                &cancel,
                |_| {},
            )
            .unwrap();
            let json = serde_json::to_value(&first.fonts[0]).unwrap();
            let references = json["source_references"].as_array().expect(
                "official reading references must be exposed separately from file candidates",
            );
            assert!(
                references
                    .iter()
                    .any(|reference| reference["id"] == "ms-arial"
                        && reference["source_urls"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|url| url
                                == "https://learn.microsoft.com/en-us/typography/font-list/arial")
                        && reference["license_urls"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|url| url
                                == "https://learn.microsoft.com/en-us/typography/fonts/font-faq"))
            );
            assert!(json["candidate_records"].as_array().unwrap().is_empty());
            assert!(first.fonts[0].candidates.is_empty());
            assert!(!first.fonts[0].matched);
            assert!(first.fonts[0].checked_at.is_none());
            assert_ne!(
                first.fonts[0].assessment.status,
                LicenseStatus::VerifiedOpen
            );
            assert_eq!(
                (first.checked, first.reused, first.errors, first.verified),
                (0, 0, 0, 0)
            );
            assert!(store.load_evidence().unwrap().is_empty());
        }
        let store = Store::open(&data.paths()).unwrap();
        let online = run_audit(
            &store,
            &sources,
            std::slice::from_ref(&font),
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(
            (
                online.checked,
                online.reused,
                online.verified,
                online.errors
            ),
            (1, 0, 0, 0)
        );
        drop(store);
        let reopened = Store::open(&data.paths()).unwrap();
        let restarted = Sources::with_transport(
            data.paths(),
            Arc::new(UnavailableTransport(attempts.clone())),
        )
        .unwrap();
        let cached = run_audit(
            &reopened,
            &restarted,
            &[font],
            AuditOptions {
                offline: true,
                force: false,
            },
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(
            (
                cached.checked,
                cached.reused,
                cached.verified,
                cached.errors
            ),
            (0, 1, 0, 0)
        );
        assert_eq!(
            serde_json::to_value(&cached.fonts[0]).unwrap()["source_references"],
            serde_json::to_value(&first.fonts[0]).unwrap()["source_references"]
        );
        assert!(reopened.load_evidence().unwrap().is_empty());
        assert_eq!(attempts.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn stale_reference_rules_and_legacy_schema_cannot_reuse_persisted_audit_rows() {
        let data = TestData::new();
        let mut font = data.font();
        font.family = "Arial".into();
        font.full_name = "Arial Regular".into();
        let store = Store::open(&data.paths()).unwrap();
        let sources = Sources::with_transport(
            data.paths(),
            Arc::new(UnavailableTransport(Arc::new(AtomicUsize::new(0)))),
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let initial = run_audit(
            &store,
            &sources,
            std::slice::from_ref(&font),
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!((initial.checked, initial.reused, initial.errors), (1, 0, 0));
        // Settings are the public persistence boundary: simulate a prior build's
        // completed audit while keeping the same path, bytes, and file catalog.
        let key = format!(
            "font-audit:v1:{}",
            digest(&serde_json::to_vec(&(&font.path, font.face_index)).unwrap())
        );
        for legacy_schema in [false, true] {
            let mut persisted: serde_json::Value =
                serde_json::from_str(&store.setting(&key).unwrap().unwrap()).unwrap();
            persisted["reference_catalog_revision"] =
                "local-reference-previous:outdated-content".into();
            persisted["source_references"] = serde_json::json!([]);
            persisted["candidates"] = serde_json::json!(["Stale family-only candidate"]);
            if legacy_schema {
                persisted["schema"] = 1.into();
                let row = persisted.as_object_mut().unwrap();
                row.remove("candidate_records");
                row.remove("source_references");
                row.remove("reference_catalog_revision");
            }
            store
                .set_setting(&key, &serde_json::to_string(&persisted).unwrap())
                .unwrap();
            let offline = run_audit(
                &store,
                &sources,
                std::slice::from_ref(&font),
                AuditOptions {
                    offline: true,
                    force: false,
                },
                &cancel,
                |_| {},
            )
            .unwrap();
            assert_eq!(
                (offline.checked, offline.reused, offline.errors),
                (0, 0, 0),
                "stale rules and old schemas must never be presented as a completed current audit"
            );
            assert!(offline.fonts[0].checked_at.is_none());
            assert!(offline.fonts[0].candidate_records.is_empty());
            assert!(offline.fonts[0].candidates.is_empty());
            assert!(
                offline.fonts[0]
                    .source_references
                    .iter()
                    .any(|reference| reference.id == "ms-arial")
            );
            assert_ne!(
                offline.fonts[0].assessment.status,
                LicenseStatus::VerifiedOpen
            );
            let fresh = run_audit(
                &store,
                &sources,
                std::slice::from_ref(&font),
                AuditOptions::default(),
                &cancel,
                |_| {},
            )
            .unwrap();
            assert_eq!((fresh.checked, fresh.reused, fresh.errors), (1, 0, 0));
        }
    }

    #[test]
    fn unchanged_font_reuses_persisted_audit_after_reopen_and_force_rechecks() {
        let data = TestData::new();
        let font = data.font();
        let sources = Sources::new(data.paths()).unwrap();
        let cancel = AtomicBool::new(false);
        {
            let store = Store::open(&data.paths()).unwrap();
            let first = run_audit(
                &store,
                &sources,
                std::slice::from_ref(&font),
                AuditOptions::default(),
                &cancel,
                |_| {},
            )
            .unwrap();
            assert_eq!(
                (first.checked, first.reused, first.verified, first.errors),
                (1, 0, 0, 0)
            );
        }
        let store = Store::open(&data.paths()).unwrap();
        let second = run_audit(
            &store,
            &sources,
            std::slice::from_ref(&font),
            AuditOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(
            (
                second.checked,
                second.reused,
                second.verified,
                second.errors
            ),
            (0, 1, 0, 0)
        );
        let forced = run_audit(
            &store,
            &sources,
            &[font],
            AuditOptions {
                force: true,
                offline: false,
            },
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!((forced.checked, forced.reused), (1, 0));
    }
}

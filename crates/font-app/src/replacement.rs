//! Read-only preparation for a separately confirmed physical font replacement.
use anyhow::{Context, Result, ensure};
use font_core::model::{FontFace, LicenseEvidence};
use font_sources::{DownloadProgress, FontVerificationCandidate, Sources};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub enum ReplacementPolicy {
    #[default]
    PreserveStyle,
    /// Explicit user choice; the complete family and style must still match.
    StaticToVariable,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct ReplacementDifference {
    pub old_face_index: u32,
    pub new_face_index: u32,
    pub version_changed: bool,
    pub style_changed: bool,
    pub variable_changed: bool,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct ReplacementPlan {
    pub installed: FontFace,
    pub old_faces: Vec<FontFace>,
    pub new_faces: Vec<FontFace>,
    pub replacement: FontFace,
    pub evidence: LicenseEvidence,
    pub candidate: FontVerificationCandidate,
    pub differences: Vec<ReplacementDifference>,
    pub policy: ReplacementPolicy,
}

/// Resolves one exact official candidate and validates every affected face.
/// A plan does not install, uninstall, replace, or update the application database.
pub fn prepare_replacement(
    sources: &Sources,
    installed: &FontFace,
    candidate: &FontVerificationCandidate,
    cancel: &AtomicBool,
    progress: impl Fn(DownloadProgress),
) -> Result<ReplacementPlan> {
    prepare_replacement_with_policy(
        sources,
        installed,
        candidate,
        ReplacementPolicy::PreserveStyle,
        cancel,
        progress,
    )
}

pub fn prepare_replacement_with_policy(
    sources: &Sources,
    installed: &FontFace,
    candidate: &FontVerificationCandidate,
    policy: ReplacementPolicy,
    cancel: &AtomicBool,
    progress: impl Fn(DownloadProgress),
) -> Result<ReplacementPlan> {
    let old_faces = scan_complete_file(&installed.path, installed.origin, cancel)?;
    ensure!(
        old_faces
            .iter()
            .all(|face| face.sha256.eq_ignore_ascii_case(&installed.sha256)),
        "installed font changed since scan; rescan before preparing replacement"
    );
    let evidence = sources.acquire_candidate(
        &candidate.family_id,
        &candidate.revision,
        &candidate.official_file_path,
        cancel,
        progress,
    )?;
    let new_faces = scan_complete_file(
        &evidence.file_path,
        font_core::FontOrigin::Downloaded,
        cancel,
    )?;
    ensure!(
        candidate
            .official_file_sha256
            .eq_ignore_ascii_case(&evidence.sha256)
            && candidate
                .evidence
                .sha256
                .eq_ignore_ascii_case(&evidence.sha256)
            && new_faces
                .iter()
                .all(|face| face.sha256.eq_ignore_ascii_case(&evidence.sha256)),
        "official font SHA-256 changed; verify and select the candidate again"
    );
    ensure!(
        old_faces.len() == new_faces.len(),
        "replacement collection must preserve every face in the installed physical file"
    );
    let catalog = sources.load_catalog()?;
    for face in &new_faces {
        check_cancel(cancel)?;
        let assessment =
            font_core::license::assess(face, std::slice::from_ref(&evidence), &catalog);
        ensure!(
            assessment.status == font_core::LicenseStatus::VerifiedOpen,
            "official font complete license is not verified for face {}: {}",
            face.face_index,
            assessment.reasons.join("; ")
        );
    }
    let correspondence = face_correspondence(&old_faces, &new_faces)?;
    for (index, old) in old_faces.iter().enumerate() {
        let new = &new_faces[correspondence[index]];
        ensure!(
            old.is_variable == new.is_variable
                || (policy == ReplacementPolicy::StaticToVariable
                    && !old.is_variable
                    && new.is_variable),
            "static/variable changes require a separate static-to-variable upgrade selection; the current plan preserves font technology"
        );
    }
    let selected_index = old_faces
        .iter()
        .position(|face| face.face_index == installed.face_index)
        .context("installed font face is no longer present")?;
    let selected = &old_faces[selected_index];
    let replacement = new_faces[correspondence[selected_index]].clone();
    let family = normalized_name(&selected.family);
    ensure!(
        !family.is_empty()
            && family == normalized_name(&replacement.family)
            && family == normalized_name(&evidence.family)
            && family == normalized_name(&candidate.family_name),
        "replacement must have the same complete family identity as the installed font and official candidate"
    );
    let differences = old_faces
        .iter()
        .enumerate()
        .filter_map(|(index, old)| {
            let new = &new_faces[correspondence[index]];
            let difference = ReplacementDifference {
                old_face_index: old.face_index,
                new_face_index: new.face_index,
                version_changed: old.version != new.version,
                style_changed: old.subfamily != new.subfamily,
                variable_changed: old.is_variable != new.is_variable,
            };
            (difference.version_changed || difference.style_changed || difference.variable_changed)
                .then_some(difference)
        })
        .collect();
    // Official acquisition can take long enough for the installed file to change.
    // Revalidate it after all progress callbacks before exposing a confirmation plan.
    let current_old_faces = scan_complete_file(&installed.path, installed.origin, cancel)?;
    ensure!(
        current_old_faces
            .iter()
            .all(|face| face.sha256.eq_ignore_ascii_case(&installed.sha256)),
        "installed font changed since scan; rescan before preparing replacement"
    );
    check_cancel(cancel)?;
    Ok(ReplacementPlan {
        installed: selected.clone(),
        old_faces,
        new_faces,
        replacement,
        evidence,
        candidate: candidate.clone(),
        differences,
        policy,
    })
}

fn scan_complete_file(
    path: &std::path::Path,
    origin: font_core::FontOrigin,
    cancel: &AtomicBool,
) -> Result<Vec<FontFace>> {
    check_cancel(cancel)?;
    let metadata = std::fs::symlink_metadata(path).context("read replacement font metadata")?;
    ensure!(
        metadata.is_file(),
        "replacement input must be a regular physical file"
    );
    let report = font_core::scan::scan_paths(&[(path.to_path_buf(), origin)], cancel);
    check_cancel(cancel)?;
    ensure!(
        report.completed && report.issues.is_empty() && !report.faces.is_empty(),
        "font collection could not be completely read: {}",
        report.issues.join("; ")
    );
    Ok(report.faces)
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(
        !cancel.load(std::sync::atomic::Ordering::Relaxed),
        "replacement preparation cancelled"
    );
    Ok(())
}

fn face_correspondence(old_faces: &[FontFace], new_faces: &[FontFace]) -> Result<Vec<usize>> {
    let identity = |face: &FontFace| {
        (
            normalized_name(&face.family),
            normalized_name(&face.subfamily),
        )
    };
    let mut new_identities = std::collections::BTreeMap::new();
    for (index, face) in new_faces.iter().enumerate() {
        let key = identity(face);
        ensure!(
            !key.0.is_empty() && !key.1.is_empty() && new_identities.insert(key, index).is_none(),
            "replacement collection has ambiguous family/subfamily identities"
        );
    }
    let mut old_identities = std::collections::BTreeSet::new();
    old_faces
        .iter()
        .map(|face| {
            let key = identity(face);
            ensure!(
                !key.0.is_empty() && !key.1.is_empty() && old_identities.insert(key.clone()),
                "installed collection has ambiguous family/subfamily identities"
            );
            new_identities
                .get(&key)
                .copied()
                .context("replacement collection must preserve every family/subfamily identity")
        })
        .collect()
}

fn normalized_name(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use font_core::{AppPaths, FontOrigin, scan};
    use font_sources::OfficialFontTransport;
    use std::{
        collections::BTreeMap,
        fs,
        path::PathBuf,
        sync::Arc,
        time::{SystemTime, UNIX_EPOCH},
    };

    struct OfficialAssets(BTreeMap<String, Vec<u8>>);
    impl OfficialFontTransport for OfficialAssets {
        fn fetch(&self, url: &str, _: &AtomicBool, _: u64) -> Result<Vec<u8>> {
            self.0
                .get(url)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("unexpected official asset: {url}"))
        }
    }

    struct TestData {
        root: PathBuf,
        sources: Sources,
        installed: FontFace,
        candidate: FontVerificationCandidate,
    }

    impl TestData {
        fn new(old: Vec<u8>, new: Vec<u8>, extension: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "font-manager-replacement-{}-{nonce}-{sequence}",
                std::process::id()
            ));
            fs::create_dir_all(&root).unwrap();
            let audit_paths = AppPaths::new(root.join("audit-cache"));
            let family = Sources::new(audit_paths.clone())
                .unwrap()
                .load_catalog()
                .unwrap()
                .into_iter()
                .find(|f| f.name == "ZCOOL KuaiLe")
                .unwrap();
            let assets = BTreeMap::from([
                (
                    family.license_url.clone(),
                    include_bytes!("../../font-core/tests/fixtures/zcool-kuaile-OFL.txt").to_vec(),
                ),
                (family.files[0].download_url.clone(), new),
            ]);
            let audit_sources =
                Sources::with_transport(audit_paths, Arc::new(OfficialAssets(assets.clone())))
                    .unwrap();
            let evidence = audit_sources
                .preview_font(&family, &AtomicBool::new(false), |_| {})
                .unwrap();
            let candidate = FontVerificationCandidate {
                family_id: family.id.clone(),
                family_name: family.name.clone(),
                revision: family.commit.clone().unwrap(),
                official_file_path: family.files[0].path.clone(),
                official_file_sha256: evidence.sha256.clone(),
                evidence,
                matched: false,
            };
            let installed_path = root.join(format!("installed.{extension}"));
            fs::write(&installed_path, old).unwrap();
            let installed = scan::parse_file(&installed_path, FontOrigin::UserInstalled)
                .unwrap()
                .remove(0);
            let sources = Sources::with_transport(
                AppPaths::new(root.join("plan-cache")),
                Arc::new(OfficialAssets(assets)),
            )
            .unwrap();
            Self {
                root,
                sources,
                installed,
                candidate,
            }
        }
    }

    impl Drop for TestData {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    // Minimal parseable SFNTs exercise the real core parser and official evidence
    // pipeline without redistributing or depending on installed machine fonts.
    fn font_bytes(family: &str, style: &str, version: &str) -> Vec<u8> {
        font_bytes_with_license(family, style, version, None)
    }

    fn font_bytes_with_license(
        family: &str,
        style: &str,
        version: &str,
        license: Option<&str>,
    ) -> Vec<u8> {
        font_bytes_with_options(family, style, version, license, false)
    }

    fn font_bytes_with_options(
        family: &str,
        style: &str,
        version: &str,
        license: Option<&str>,
        variable: bool,
    ) -> Vec<u8> {
        let mut head = vec![0; 54];
        head[12..16].copy_from_slice(&0x5f0f3cf5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut hhea = vec![0; 36];
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes());
        let mut entries = vec![(1u16, family), (2, style), (5, version)];
        if let Some(license) = license {
            entries.push((13, license));
        }
        let mut names = vec![0; 6 + entries.len() * 12];
        names[2..4].copy_from_slice(&(entries.len() as u16).to_be_bytes());
        names[4..6].copy_from_slice(&((6 + entries.len() * 12) as u16).to_be_bytes());
        let mut strings = Vec::new();
        for (i, (id, text)) in entries.iter().enumerate() {
            let encoded: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            let pos = 6 + i * 12;
            for (index, value) in [
                3u16,
                1,
                0x0409,
                *id,
                encoded.len() as u16,
                strings.len() as u16,
            ]
            .into_iter()
            .enumerate()
            {
                names[pos + index * 2..pos + index * 2 + 2].copy_from_slice(&value.to_be_bytes());
            }
            strings.extend(encoded);
        }
        names.extend(strings);
        let mut tables = vec![
            (b"head", head),
            (b"hhea", hhea),
            (b"maxp", vec![0, 0, 0x50, 0, 0, 2]),
            (b"name", names),
        ];
        if variable {
            let mut fvar = vec![0; 36];
            fvar[..2].copy_from_slice(&1u16.to_be_bytes());
            fvar[4..6].copy_from_slice(&16u16.to_be_bytes());
            fvar[6..8].copy_from_slice(&2u16.to_be_bytes());
            fvar[8..10].copy_from_slice(&1u16.to_be_bytes());
            fvar[10..12].copy_from_slice(&20u16.to_be_bytes());
            fvar[14..16].copy_from_slice(&8u16.to_be_bytes());
            fvar[16..20].copy_from_slice(b"wght");
            for (offset, value) in [(20, 100i32), (24, 400), (28, 900)] {
                fvar[offset..offset + 4].copy_from_slice(&(value << 16).to_be_bytes());
            }
            fvar[34..36].copy_from_slice(&256u16.to_be_bytes());
            tables.push((b"fvar", fvar));
        }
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

    fn collection_bytes(fonts: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = vec![0; 12 + fonts.len() * 4];
        bytes[..4].copy_from_slice(b"ttcf");
        bytes[4..8].copy_from_slice(&0x00010000u32.to_be_bytes());
        bytes[8..12].copy_from_slice(&(fonts.len() as u32).to_be_bytes());
        for (index, font) in fonts.iter().enumerate() {
            let base = bytes.len() as u32;
            bytes[12 + index * 4..16 + index * 4].copy_from_slice(&base.to_be_bytes());
            let mut embedded = font.clone();
            let count = u16::from_be_bytes([embedded[4], embedded[5]]) as usize;
            for table in 0..count {
                let offset = 12 + table * 16 + 8;
                let relative = u32::from_be_bytes(embedded[offset..offset + 4].try_into().unwrap());
                embedded[offset..offset + 4].copy_from_slice(&(relative + base).to_be_bytes());
            }
            bytes.extend(embedded);
        }
        bytes
    }

    #[test]
    fn incomplete_current_official_license_cannot_reuse_the_audit_evidence() {
        let new = font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0");
        let mut data = TestData::new(
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
            new.clone(),
            "ttf",
        );
        let family = data
            .sources
            .load_catalog()
            .unwrap()
            .into_iter()
            .find(|family| family.id == data.candidate.family_id)
            .unwrap();
        data.sources = Sources::with_transport(
            AppPaths::new(data.root.join("incomplete-license-cache")),
            Arc::new(OfficialAssets(BTreeMap::from([
                (
                    family.license_url,
                    b"SIL OPEN FONT LICENSE Version 1.1".to_vec(),
                ),
                (data.candidate.evidence.download_url.clone(), new),
            ]))),
        )
        .unwrap();
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap_err();
        assert!(error.to_string().contains("license"), "{error:#}");
    }

    #[test]
    fn current_official_bytes_changed_after_cache_validation_are_rehashed() {
        let data = TestData::new(
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
            "ttf",
        );
        let cached = data
            .sources
            .acquire_candidate(
                &data.candidate.family_id,
                &data.candidate.revision,
                &data.candidate.official_file_path,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        let changed = font_bytes("ZCOOL KuaiLe", "Regular", "Version 9.0");
        let callback_seen = AtomicBool::new(false);
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {
                callback_seen.store(true, std::sync::atomic::Ordering::Relaxed);
                fs::write(&cached.file_path, &changed).unwrap();
            },
        )
        .unwrap_err();
        assert!(callback_seen.load(std::sync::atomic::Ordering::Relaxed));
        assert!(error.to_string().contains("SHA-256"), "{error:#}");
    }

    #[test]
    fn ambiguous_collection_identities_cannot_be_mapped_by_index() {
        let data = TestData::new(
            collection_bytes(&[
                font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
                font_bytes("ZCOOL KuaiLe", "Bold", "Version 1.0"),
            ]),
            collection_bytes(&[
                font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
                font_bytes("ZCOOL KuaiLe", "Regular", "Version 3.0"),
            ]),
            "ttc",
        );
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap_err();
        assert!(error.to_string().contains("ambiguous"), "{error:#}");
    }

    #[test]
    fn default_replacement_rejects_style_and_static_variable_changes() {
        let data = TestData::new(
            font_bytes("ZCOOL KUAILE", "Regular", "Version 1.0"),
            font_bytes_with_options("zcool   kuaile", "Bold", "Version 2.0", None, true),
            "ttf",
        );
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("preserve every family/subfamily"),
            "{error:#}"
        );
        let data = TestData::new(
            font_bytes("ZCOOL KUAILE", "Regular", "Version 1.0"),
            font_bytes_with_options("zcool   kuaile", "Regular", "Version 2.0", None, true),
            "ttf",
        );
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap_err();
        assert!(error.to_string().contains("static/variable"), "{error:#}");
        let plan = prepare_replacement_with_policy(
            &data.sources,
            &data.installed,
            &data.candidate,
            ReplacementPolicy::StaticToVariable,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        assert_eq!(plan.policy, ReplacementPolicy::StaticToVariable);
        assert!(plan.replacement.is_variable);
        assert!(!plan.differences[0].style_changed);
        assert!(plan.differences[0].version_changed && plan.differences[0].variable_changed);
    }

    #[test]
    fn punctuation_similar_family_is_not_a_replacement_identity() {
        let data = TestData::new(
            font_bytes("ZCOOL-KuaiLe", "Regular", "Version 1.0"),
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
            "ttf",
        );
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap_err();
        assert!(error.to_string().contains("family/subfamily"), "{error:#}");
    }

    #[test]
    fn cancellation_before_and_after_acquisition_never_exposes_a_plan() {
        let data = TestData::new(
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
            "ttf",
        );
        let original = fs::read(&data.installed.path).unwrap();
        let cancelled = AtomicBool::new(true);
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &cancelled,
            |_| {},
        )
        .unwrap_err();
        assert!(error.to_string().contains("cancel"), "{error:#}");
        cancelled.store(false, std::sync::atomic::Ordering::Relaxed);
        let reached_saved = AtomicBool::new(false);
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &cancelled,
            |progress| {
                if progress.message.starts_with("已保存") {
                    reached_saved.store(true, std::sync::atomic::Ordering::Relaxed);
                    cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            },
        )
        .unwrap_err();
        assert!(reached_saved.load(std::sync::atomic::Ordering::Relaxed));
        assert!(error.to_string().contains("cancel"), "{error:#}");
        assert_eq!(fs::read(&data.installed.path).unwrap(), original);
    }

    #[test]
    fn reordered_collection_preserves_all_faces_and_selects_the_matching_identity() {
        let mut data = TestData::new(
            collection_bytes(&[
                font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
                font_bytes("ZCOOL KuaiLe", "Bold", "Version 1.0"),
            ]),
            collection_bytes(&[
                font_bytes("ZCOOL KuaiLe", "Bold", "Version 2.0"),
                font_bytes("ZCOOL KuaiLe", "Regular", "Version 3.0"),
            ]),
            "ttc",
        );
        data.installed = scan::parse_file(&data.installed.path, FontOrigin::UserInstalled)
            .unwrap()
            .remove(1);
        let database = data.root.join("plan-cache").join("library.sqlite3");
        fs::write(&database, b"existing isolated library bytes").unwrap();
        let plan = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        assert_eq!((plan.old_faces.len(), plan.new_faces.len()), (2, 2));
        assert_eq!(plan.installed.face_index, 1);
        assert_eq!(plan.replacement.face_index, 0);
        assert_eq!(plan.replacement.subfamily, "Bold");
        assert_eq!(plan.replacement.version, "Version 2.0");
        assert_eq!(
            plan.differences
                .iter()
                .map(|d| (d.old_face_index, d.new_face_index))
                .collect::<Vec<_>>(),
            vec![(0, 1), (1, 0)]
        );
        assert!(
            plan.differences
                .iter()
                .all(|d| d.version_changed && !d.style_changed && !d.variable_changed)
        );
        assert_eq!(
            fs::read(&database).unwrap(),
            b"existing isolated library bytes"
        );
    }

    #[test]
    fn installed_file_changed_during_official_acquisition_cannot_produce_a_plan() {
        let data = TestData::new(
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
            "ttf",
        );
        let changed = font_bytes("ZCOOL KuaiLe", "Regular", "Version 9.0");
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {
                fs::write(&data.installed.path, &changed).unwrap();
            },
        )
        .expect_err("old file freshness must survive official acquisition");
        assert!(
            error.to_string().contains("changed since scan"),
            "{error:#}"
        );
        assert_eq!(fs::read(&data.installed.path).unwrap(), changed);
    }

    #[test]
    fn conflicting_license_in_an_unselected_collection_face_prevents_a_plan() {
        let data = TestData::new(
            collection_bytes(&[
                font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
                font_bytes("ZCOOL KuaiLe", "Bold", "Version 1.0"),
            ]),
            collection_bytes(&[
                font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
                font_bytes_with_license(
                    "ZCOOL KuaiLe",
                    "Bold",
                    "Version 2.0",
                    Some("Proprietary; personal use only"),
                ),
            ]),
            "ttc",
        );
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .expect_err("all official faces must have verified complete license evidence");
        assert!(error.to_string().contains("license"), "{error:#}");
    }

    #[test]
    fn official_candidate_sha_must_still_match_the_reacquired_physical_file() {
        let mut data = TestData::new(
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
            "ttf",
        );
        data.candidate.official_file_sha256 = "0".repeat(64);
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .expect_err("a different official SHA must require a new selection");
        assert!(error.to_string().contains("SHA-256"), "{error:#}");
    }

    #[test]
    fn unreadable_collection_face_is_rejected_instead_of_silently_ignored() {
        let mut old = collection_bytes(&[
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
            font_bytes("ZCOOL KuaiLe", "Bold", "Version 1.0"),
        ]);
        old[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        let data = TestData::new(
            old,
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
            "ttc",
        );
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .expect_err("every declared collection face must be readable");
        assert!(error.to_string().contains("complete"), "{error:#}");
    }

    #[test]
    fn equal_face_count_cannot_substitute_a_different_collection_identity() {
        let data = TestData::new(
            collection_bytes(&[
                font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
                font_bytes("ZCOOL KuaiLe", "Bold", "Version 1.0"),
            ]),
            collection_bytes(&[
                font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
                font_bytes("ZCOOL KuaiLe", "Italic", "Version 2.0"),
            ]),
            "ttc",
        );
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .expect_err("equal counts cannot hide a missing collection identity");
        assert!(error.to_string().contains("collection"), "{error:#}");
    }

    #[test]
    fn collection_cannot_drop_another_subfamily_from_the_same_physical_file() {
        let data = TestData::new(
            collection_bytes(&[
                font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
                font_bytes("ZCOOL KuaiLe", "Bold", "Version 1.0"),
            ]),
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
            "ttc",
        );
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .expect_err("replacing one TTC face must not discard its other face");
        assert!(error.to_string().contains("collection"), "{error:#}");
    }

    #[test]
    fn family_prefix_or_wrong_official_metadata_never_counts_as_same_family() {
        for (old_family, new_family) in [
            ("ZCOOL KuaiLe Extra", "ZCOOL KuaiLe"),
            ("ZCOOL KuaiLe", "ZCOOL KuaiLe Extra"),
        ] {
            let data = TestData::new(
                font_bytes(old_family, "Regular", "Version 1.0"),
                font_bytes(new_family, "Regular", "Version 2.0"),
                "ttf",
            );
            let error = prepare_replacement(
                &data.sources,
                &data.installed,
                &data.candidate,
                &AtomicBool::new(false),
                |_| {},
            )
            .expect_err("a different complete family name must not produce a plan");
            assert!(error.to_string().contains("family"), "{error:#}");
        }
    }

    #[test]
    fn stale_installed_physical_file_is_rejected_before_a_plan_is_returned() {
        let data = TestData::new(
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
            "ttf",
        );
        fs::write(
            &data.installed.path,
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 9.0"),
        )
        .unwrap();
        let error = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .expect_err("a stale scan must not produce a replacement plan");
        assert!(
            error.to_string().contains("changed since scan"),
            "{error:#}"
        );
    }

    #[test]
    fn verified_candidate_prepares_a_read_only_plan_with_fresh_complete_evidence() {
        let data = TestData::new(
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 1.0"),
            font_bytes("ZCOOL KuaiLe", "Regular", "Version 2.0"),
            "ttf",
        );
        let old_bytes = fs::read(&data.installed.path).unwrap();
        let plan = prepare_replacement(
            &data.sources,
            &data.installed,
            &data.candidate,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        assert_eq!(plan.old_faces.len(), 1);
        assert_eq!(plan.new_faces.len(), 1);
        assert_eq!(plan.installed.origin, FontOrigin::UserInstalled);
        assert_eq!(plan.replacement.version, "Version 2.0");
        assert_eq!(plan.evidence.sha256, data.candidate.official_file_sha256);
        assert_ne!(
            plan.evidence.file_path, data.candidate.evidence.file_path,
            "preparation reacquires the exact candidate into its own source cache"
        );
        assert_eq!(plan.differences.len(), 1);
        assert!(plan.differences[0].version_changed);
        assert!(!plan.differences[0].style_changed);
        assert!(!plan.differences[0].variable_changed);
        assert_eq!(fs::read(&data.installed.path).unwrap(), old_bytes);
        assert!(
            !data
                .root
                .join("plan-cache")
                .join("library.sqlite3")
                .exists()
        );
    }
}

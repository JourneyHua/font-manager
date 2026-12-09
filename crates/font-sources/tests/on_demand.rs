use anyhow::Result;
use font_core::model::{AppPaths, CatalogFamily};
use font_sources::{OfficialFontTransport, Sources};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::AtomicBool},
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

fn family(sources: &Sources, name: &str) -> CatalogFamily {
    sources
        .load_catalog()
        .unwrap()
        .into_iter()
        .find(|f| f.name == name)
        .unwrap()
}

fn local_face(path: std::path::PathBuf, bytes: &[u8]) -> font_core::model::FontFace {
    use sha2::{Digest, Sha256};
    font_core::model::FontFace {
        id: "local-face".into(),
        path,
        face_index: 0,
        family: "ZCOOL KuaiLe".into(),
        subfamily: "Regular".into(),
        full_name: "ZCOOL KuaiLe Regular".into(),
        postscript_name: "ZCOOLKuaiLe-Regular".into(),
        version: "Version 1.0".into(),
        manufacturer: String::new(),
        license_text: None,
        license_url: None,
        embedding_flags: None,
        sha256: format!("{:x}", Sha256::digest(bytes)),
        origin: font_core::model::FontOrigin::Folder,
        format: "ttf".into(),
        glyph_count: 0,
        is_variable: false,
    }
}

#[test]
fn verification_compares_actual_bytes_and_never_confirms_a_name_only_match() {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(directory.path().join("app"));
    let selected = family(&Sources::new(paths.clone()).unwrap(), "ZCOOL KuaiLe");
    let official = b"OTTO\0\0\0\0\0\0\0\0official font".to_vec();
    let assets = OfficialAssets(BTreeMap::from([
        (
            selected.license_url.clone(),
            include_bytes!("../../font-core/tests/fixtures/zcool-kuaile-OFL.txt").to_vec(),
        ),
        (selected.files[0].download_url.clone(), official.clone()),
    ]));
    let sources = Sources::with_transport(paths, Arc::new(assets)).unwrap();
    let path = directory.path().join("ZCOOLKuaiLe-Regular.ttf");
    std::fs::write(&path, &official).unwrap();
    let matched = sources
        .verify_font(
            &local_face(path.clone(), &official),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
    assert!(matched.matched);
    assert_eq!(matched.compared_files, 1);
    assert_eq!(matched.candidate_records.len(), 1);
    let candidate = &matched.candidate_records[0];
    assert_eq!(candidate.family_id, "google-fonts:ofl/zcoolkuaile");
    assert_eq!(candidate.family_name, "ZCOOL KuaiLe");
    assert_eq!(candidate.revision, selected.commit.as_deref().unwrap());
    assert_eq!(
        candidate.official_file_path,
        "ofl/zcoolkuaile/ZCOOLKuaiLe-Regular.ttf"
    );
    assert_eq!(candidate.official_file_sha256, matched.evidence[0].sha256);
    assert_eq!(
        candidate.evidence.download_url,
        selected.files[0].download_url
    );
    assert!(candidate.matched);
    let modified = b"OTTO\0\0\0\0\0\0\0\0modified local font";
    std::fs::write(&path, modified).unwrap();
    let mismatch = sources
        .verify_font(&local_face(path, modified), &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(
        !mismatch.matched,
        "same family, names and version are not a byte match"
    );
    assert_eq!(mismatch.compared_files, 1);
    assert_eq!(mismatch.candidate_records.len(), 1);
    assert!(!mismatch.candidate_records[0].matched);
    assert_eq!(
        mismatch.candidate_records[0].official_file_sha256,
        candidate.official_file_sha256
    );
    let restored: font_sources::FontVerification =
        serde_json::from_value(serde_json::to_value(&mismatch).unwrap()).unwrap();
    assert_eq!(
        restored.candidate_records[0].family_id,
        "google-fonts:ofl/zcoolkuaile"
    );
    assert!(!restored.candidate_records[0].matched);
}

#[test]
fn candidate_reacquisition_requires_the_current_exact_catalog_identity() {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(directory.path().join("app"));
    let selected = family(&Sources::new(paths.clone()).unwrap(), "ZCOOL KuaiLe");
    let official = b"OTTO\0\0\0\0\0\0\0\0official font".to_vec();
    let assets = OfficialAssets(BTreeMap::from([
        (
            selected.license_url.clone(),
            include_bytes!("../../font-core/tests/fixtures/zcool-kuaile-OFL.txt").to_vec(),
        ),
        (selected.files[0].download_url.clone(), official),
    ]));
    let sources = Sources::with_transport(paths.clone(), Arc::new(assets)).unwrap();
    let acquired = sources
        .acquire_candidate(
            &selected.id,
            selected.commit.as_deref().unwrap(),
            &selected.files[0].path,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
    assert_eq!(acquired.download_url, selected.files[0].download_url);
    assert!(acquired.license_text.contains("SIL OPEN FONT LICENSE"));
    let restarted = Sources::with_transport(paths, Arc::new(NoNetwork)).unwrap();
    let reused = restarted
        .acquire_candidate(
            &selected.id,
            selected.commit.as_deref().unwrap(),
            &selected.files[0].path,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
    assert_eq!(reused.file_path, acquired.file_path);
    for (id, revision, path, expected) in [
        (
            "unknown-family",
            selected.commit.as_deref().unwrap(),
            selected.files[0].path.as_str(),
            "unknown official family",
        ),
        (
            selected.id.as_str(),
            "0000000000000000000000000000000000000000",
            selected.files[0].path.as_str(),
            "revision changed",
        ),
        (
            selected.id.as_str(),
            selected.commit.as_deref().unwrap(),
            "other-font.ttf",
            "unknown official font path",
        ),
    ] {
        let error = restarted
            .acquire_candidate(id, revision, path, &AtomicBool::new(false), |_| {})
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error:#}");
    }
}

#[test]
fn changed_cached_font_or_license_is_not_reused_as_official_evidence() {
    for change_license in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(directory.path().to_path_buf());
        let selected = family(&Sources::new(paths.clone()).unwrap(), "ZCOOL KuaiLe");
        let assets = OfficialAssets(BTreeMap::from([
            (
                selected.license_url.clone(),
                include_bytes!("../../font-core/tests/fixtures/zcool-kuaile-OFL.txt").to_vec(),
            ),
            (
                selected.files[0].download_url.clone(),
                b"OTTO\0\0\0\0\0\0\0\0official font".to_vec(),
            ),
        ]));
        let acquired = Sources::with_transport(paths.clone(), Arc::new(assets))
            .unwrap()
            .preview_font(&selected, &AtomicBool::new(false), |_| {})
            .unwrap();
        let target = if change_license {
            let sidecar = acquired
                .file_path
                .with_file_name("ZCOOLKuaiLe-Regular.ttf.fontmanager-evidence.json");
            let saved: serde_json::Value =
                serde_json::from_slice(&std::fs::read(sidecar).unwrap()).unwrap();
            std::path::PathBuf::from(saved["license_documents"][0]["file_path"].as_str().unwrap())
        } else {
            acquired.file_path
        };
        std::fs::write(target, b"changed after trusted acquisition").unwrap();
        let restarted = Sources::with_transport(paths, Arc::new(NoNetwork)).unwrap();
        assert!(
            restarted
                .preview_font(&selected, &AtomicBool::new(false), |_| {})
                .is_err(),
            "changed cached assets must require a fresh official acquisition"
        );
    }
}

#[test]
fn preview_preserves_catalog_provenance_and_cancellation_guards() {
    let directory = tempfile::tempdir().unwrap();
    let sources = Sources::with_transport(
        AppPaths::new(directory.path().to_path_buf()),
        Arc::new(NoNetwork),
    )
    .unwrap();
    let mut selected = family(&sources, "ZCOOL KuaiLe");
    let cancelled = sources
        .preview_font(&selected, &AtomicBool::new(true), |_| {})
        .unwrap_err();
    assert!(cancelled.to_string().contains("cancelled"));
    selected.files[0].download_url = selected.license_url.clone();
    let modified = sources
        .preview_font(&selected, &AtomicBool::new(false), |_| {})
        .unwrap_err();
    assert!(modified.to_string().contains("modified"));
}

#[test]
fn cancelled_transfer_never_becomes_a_reusable_preview() {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(directory.path().to_path_buf());
    let selected = family(&Sources::new(paths.clone()).unwrap(), "ZCOOL KuaiLe");
    let assets = OfficialAssets(BTreeMap::from([
        (
            selected.license_url.clone(),
            include_bytes!("../../font-core/tests/fixtures/zcool-kuaile-OFL.txt").to_vec(),
        ),
        (
            selected.files[0].download_url.clone(),
            b"OTTO\0\0\0\0\0\0\0\0official font".to_vec(),
        ),
    ]));
    let sources = Sources::with_transport(paths.clone(), Arc::new(assets)).unwrap();
    let cancelled = AtomicBool::new(false);
    let result = sources.preview_font(&selected, &cancelled, |progress| {
        if progress.received > 0 {
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    assert!(result.unwrap_err().to_string().contains("cancelled"));
    let restarted = Sources::with_transport(paths, Arc::new(NoNetwork)).unwrap();
    assert!(
        restarted
            .preview_font(&selected, &AtomicBool::new(false), |_| {})
            .is_err()
    );
}

#[test]
#[ignore = "explicit official HTTPS preview and byte-verification smoke; temporary data only"]
fn official_preview_and_current_local_verification_smoke() {
    use font_core::model::{FontOrigin, LicenseStatus};
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(directory.path().to_path_buf());
    let sources = Sources::new(paths.clone()).unwrap();
    let selected = family(&sources, "ZCOOL KuaiLe");
    let evidence = sources
        .preview_font(&selected, &AtomicBool::new(false), |_| {})
        .expect("official representative and full license");
    let face = font_core::scan::parse_file(&evidence.file_path, FontOrigin::Downloaded)
        .unwrap()
        .remove(0);
    let restarted = Sources::with_transport(paths, Arc::new(NoNetwork)).unwrap();
    let compared = restarted
        .verify_font(&face, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(compared.matched);
    assert_eq!(compared.compared_files, 1);
    let assessment =
        font_core::license::assess(&face, &compared.evidence, std::slice::from_ref(&selected));
    assert_eq!(
        assessment.status,
        LicenseStatus::VerifiedOpen,
        "{assessment:?}"
    );
    eprintln!(
        "REAL_PREVIEW family={} sha256={} bytes={} compared={} status={:?}",
        selected.name,
        evidence.sha256,
        std::fs::metadata(&evidence.file_path).unwrap().len(),
        compared.compared_files,
        assessment.status
    );
}

struct NoNetwork;
impl OfficialFontTransport for NoNetwork {
    fn fetch(&self, _: &str, _: &AtomicBool, _: u64) -> Result<Vec<u8>> {
        anyhow::bail!("network must not be required for an intact cache")
    }
}

#[test]
fn cancellation_is_honored_even_when_preview_is_already_cached() {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(directory.path().to_path_buf());
    let selected = family(&Sources::new(paths.clone()).unwrap(), "ZCOOL KuaiLe");
    let assets = OfficialAssets(BTreeMap::from([
        (
            selected.license_url.clone(),
            include_bytes!("../../font-core/tests/fixtures/zcool-kuaile-OFL.txt").to_vec(),
        ),
        (
            selected.files[0].download_url.clone(),
            b"OTTO\0\0\0\0\0\0\0\0official font".to_vec(),
        ),
    ]));
    let sources = Sources::with_transport(paths.clone(), Arc::new(assets)).unwrap();
    sources
        .preview_font(&selected, &AtomicBool::new(false), |_| {})
        .unwrap();
    let restarted = Sources::with_transport(paths, Arc::new(NoNetwork)).unwrap();
    let cancelled = AtomicBool::new(false);
    let error = restarted
        .preview_font(&selected, &cancelled, |_| {
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed)
        })
        .unwrap_err();
    assert!(error.to_string().contains("cancelled"));
}

#[test]
fn preview_reuses_a_completed_download_without_network() {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(directory.path().to_path_buf());
    let selected = family(&Sources::new(paths.clone()).unwrap(), "ZCOOL KuaiLe");
    let assets = OfficialAssets(BTreeMap::from([
        (
            selected.license_url.clone(),
            include_bytes!("../../font-core/tests/fixtures/zcool-kuaile-OFL.txt").to_vec(),
        ),
        (
            selected.files[0].download_url.clone(),
            b"OTTO\0\0\0\0\0\0\0\0official font".to_vec(),
        ),
    ]));
    let acquired = Sources::with_transport(paths.clone(), Arc::new(assets))
        .unwrap()
        .download(&selected, &AtomicBool::new(false), |_| {})
        .unwrap()
        .remove(0);
    let restarted = Sources::with_transport(paths, Arc::new(NoNetwork)).unwrap();
    let reused = restarted
        .preview_font(&selected, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(reused.file_path, acquired.file_path);
    assert_eq!(reused.sha256, acquired.sha256);
}

#[test]
fn preview_acquires_one_representative_instead_of_the_entire_cjk_family() {
    let directory = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(directory.path().to_path_buf());
    let selected = Sources::new(paths.clone())
        .unwrap()
        .load_catalog()
        .unwrap()
        .into_iter()
        .find(|f| f.id == "adobe-fonts/source-han-serif:OTF/SimplifiedChinese")
        .unwrap();
    assert_eq!(selected.files.len(), 7);
    let regular = selected
        .files
        .iter()
        .find(|f| f.path.ends_with("-Regular.otf"))
        .unwrap();
    let font = b"OTTO\0\0\0\0\0\0\0\0official representative".to_vec();
    let assets = OfficialAssets(BTreeMap::from([
        (
            selected.license_url.clone(),
            include_bytes!("../../font-core/tests/fixtures/source-han-serif-OFL.txt").to_vec(),
        ),
        (regular.download_url.clone(), font.clone()),
    ]));
    let sources = Sources::with_transport(paths, Arc::new(assets)).unwrap();
    let evidence = sources
        .preview_font(&selected, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(std::fs::read(&evidence.file_path).unwrap(), font);
    assert_eq!(evidence.download_url, regular.download_url);
    assert!(evidence.license_text.contains("SIL OPEN FONT LICENSE"));
}

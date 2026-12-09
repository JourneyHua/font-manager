use super::*;
use crate::{catalog, download, trust};
use font_core::model::LicenseKind;
use std::sync::atomic::{AtomicBool, Ordering};

const REVISION: &str = "4662aa00aa3cbe69de11428b65ead922c2ab9683";

fn sources() -> (tempfile::TempDir, Sources) {
    let temporary = tempfile::tempdir().expect("temporary app data");
    let sources = Sources::new(AppPaths::new(temporary.path().to_path_buf())).expect("sources");
    (temporary, sources)
}

#[test]
fn bundled_catalog_is_large_real_pinned_and_offline() {
    let (_temporary, sources) = sources();
    let snapshot = catalog::bundled().expect("valid real official snapshot");
    assert!(snapshot.families.len() >= 2000);
    assert!(
        snapshot
            .families
            .iter()
            .map(|f| f.files.len())
            .sum::<usize>()
            >= 4000
    );
    assert_eq!(snapshot.repositories.len(), 5);
    assert!(snapshot.families.iter().any(|f| f.name == "Abel"));
    assert!(
        snapshot
            .families
            .iter()
            .any(|f| f.id.starts_with("lxgw/LxgwWenKai:"))
    );
    assert!(
        snapshot
            .families
            .iter()
            .any(|f| f.id.starts_with("adobe-fonts/source-han-serif:"))
    );
    assert!(
        snapshot
            .families
            .iter()
            .all(|f| f.files.iter().all(|file| file.sha256.is_none()))
    );
    assert_eq!(
        sources.load_catalog().unwrap().len(),
        snapshot.families.len()
    );
}

#[test]
fn trusted_urls_require_exact_official_repo_revision_and_file() {
    let path = "ofl/abel/Abel-Regular.ttf";
    let trusted = trust::raw_url("google/fonts", REVISION, path).unwrap();
    trust::validate_raw(trusted.as_str(), "google/fonts", REVISION, path).unwrap();
    for url in [
        trusted.as_str().replace("https://", "http://"),
        trusted.as_str().replace(
            "raw.githubusercontent.com",
            "raw.githubusercontent.com.evil.example",
        ),
        trusted.as_str().replace(
            "raw.githubusercontent.com",
            "attacker@raw.githubusercontent.com",
        ),
        trusted
            .as_str()
            .replace("raw.githubusercontent.com", "raw.githubusercontent.com:444"),
        trusted.as_str().replace("google/fonts", "attacker/fonts"),
        trusted.as_str().replace(REVISION, "main"),
        trusted.as_str().replace("Abel-Regular.ttf", "OFL.txt"),
        format!("{trusted}?download=1"),
        format!("{trusted}#license"),
    ] {
        assert!(
            trust::validate_raw(&url, "google/fonts", REVISION, path).is_err(),
            "{url}"
        );
    }
    assert!(
        trust::validate_request_url("https://api.github.com/repos/attacker/fonts/commits/main")
            .is_err()
    );
    assert!(trust::raw_url("google/fonts", "release-v1", path).is_err());
}

#[test]
fn paths_reject_traversal_encoded_paths_and_windows_devices() {
    for path in [
        "../font.ttf",
        "/font.ttf",
        "a/../font.ttf",
        "a/./font.ttf",
        "a//font.ttf",
        "a/%2e%2e/font.ttf",
        "C:/font.ttf",
        "a\\font.ttf",
        "a/CON.ttf",
        "a/LPT1.otf",
        "a/file.",
        "a/file ",
        "a/x:y.ttf",
    ] {
        assert!(trust::validate_path(path).is_err(), "{path}");
    }
    trust::validate_path("ofl/noto/NotoSans[wdth,wght].ttf").unwrap();
    trust::validate_path("字体/霞鹜文楷.ttf").unwrap();
}

#[test]
fn license_cannot_be_spliced_from_another_family_or_revision() {
    let mut snapshot = catalog::bundled().unwrap();
    let family = snapshot
        .families
        .iter_mut()
        .find(|f| f.name == "Abel")
        .unwrap();
    family.license_url = trust::raw_url("google/fonts", REVISION, "ofl/abeezee/OFL.txt")
        .unwrap()
        .to_string();
    assert!(catalog::validate(&snapshot).is_err());
    let mut snapshot = catalog::bundled().unwrap();
    let family = snapshot
        .families
        .iter_mut()
        .find(|f| f.name == "Abel")
        .unwrap();
    family.commit = Some("0000000000000000000000000000000000000000".into());
    assert!(catalog::validate(&snapshot).is_err());
    assert!(!trust::license_applies(
        "Serif/LICENSE",
        "Sans/OTF/SimplifiedChinese"
    ));
    assert!(trust::license_applies(
        "Sans/LICENSE",
        "Sans/OTF/SimplifiedChinese"
    ));
}

#[test]
fn a_license_label_or_truncated_license_is_not_evidence() {
    assert!(download::identify_complete_license("SIL OPEN FONT LICENSE Version 1.1").is_err());
    assert!(download::identify_complete_license(&"Open Font License".repeat(1000)).is_err());
    assert!(download::identify_complete_license("Apache License Version 2.0").is_err());
}

#[test]
fn cancel_stops_refresh_and_download_before_network_or_partial_files() {
    let (temporary, sources) = sources();
    let cancel = AtomicBool::new(true);
    assert!(
        sources
            .refresh_catalog(&cancel)
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    let family = sources
        .load_catalog()
        .unwrap()
        .into_iter()
        .find(|f| f.name == "Abel")
        .unwrap();
    assert!(
        sources
            .download(&family, &cancel, |_| {})
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    assert_eq!(
        fs::read_dir(temporary.path().join("downloads"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn tampered_catalog_arguments_are_rejected_without_network() {
    let (_temporary, sources) = sources();
    let mut family = sources
        .load_catalog()
        .unwrap()
        .into_iter()
        .find(|f| f.name == "Abel")
        .unwrap();
    family.files[0].path = "../outside.ttf".into();
    assert!(
        sources
            .download(&family, &AtomicBool::new(false), |_| {})
            .unwrap_err()
            .to_string()
            .contains("modified")
    );
}

#[test]
fn damaged_cache_keeps_offline_catalog_usable() {
    let (temporary, sources) = sources();
    fs::write(
        temporary.path().join("catalog-cache.json"),
        b"truncated JSON",
    )
    .unwrap();
    assert!(sources.load_catalog().unwrap().len() >= 2000);
}

#[test]
fn missing_upstream_license_stays_unknown() {
    let snapshot = catalog::bundled().unwrap();
    let unknown: Vec<_> = snapshot
        .families
        .iter()
        .filter(|f| snapshot.license_documents[&f.id].is_empty())
        .collect();
    assert!(!unknown.is_empty());
    assert!(
        unknown
            .iter()
            .all(|f| f.license_kind == LicenseKind::Unknown && f.license_url.is_empty())
    );
}

#[test]
fn unchanged_google_revision_skips_tree_but_changed_revision_does_not() {
    let mut snapshot = catalog::bundled().unwrap();
    assert!(catalog::google_is_current(&snapshot, REVISION));
    assert!(!catalog::google_is_current(
        &snapshot,
        "0000000000000000000000000000000000000000"
    ));
    snapshot
        .families
        .iter_mut()
        .find(|f| f.id.starts_with("google-fonts:"))
        .unwrap()
        .commit = None;
    assert!(!catalog::google_is_current(&snapshot, REVISION));
}

#[test]
#[ignore = "explicit official API smoke test; writes only temporary app data"]
fn official_refresh_smoke() {
    let (temporary, sources) = sources();
    let cache = temporary.path().join("catalog-cache.json");
    let before = serde_json::to_vec(&catalog::bundled().unwrap()).unwrap();
    fs::write(&cache, &before).unwrap();
    let started = std::time::Instant::now();
    let families = sources
        .refresh_catalog(&AtomicBool::new(false))
        .expect("real official refresh");
    assert!(families.len() >= 2000);
    assert!(
        families
            .iter()
            .any(|f| f.id.starts_with("lxgw/LxgwWenKai:"))
    );
    assert_eq!(sources.load_catalog().unwrap().len(), families.len());
    assert!(cache.is_file());
    assert!(
        fs::read_dir(&sources.paths.downloads)
            .unwrap()
            .next()
            .is_none()
    );
    let after = fs::read(&cache).unwrap();
    if families
        .iter()
        .filter(|f| f.id.starts_with("google-fonts:"))
        .all(|f| f.commit.as_deref() == Some(REVISION))
    {
        assert_eq!(
            before, after,
            "unchanged commit must leave cache bytes untouched"
        );
    }
    eprintln!(
        "REFRESH elapsed_ms={} families={} files={} cache_bytes={}",
        started.elapsed().as_millis(),
        families.len(),
        families.iter().map(|f| f.files.len()).sum::<usize>(),
        fs::metadata(cache).unwrap().len()
    );
}

#[test]
#[ignore = "explicit official HTTPS smoke test; writes only temporary app data, never installs"]
fn official_download_smoke() {
    let (_temporary, sources) = sources();
    let family = sources
        .load_catalog()
        .unwrap()
        .into_iter()
        .find(|f| f.name == "Abel")
        .unwrap();
    let cancel = AtomicBool::new(false);
    let evidence = sources
        .download(&family, &cancel, |progress| {
            if progress.total == Some(progress.received) {
                eprintln!("{} {} bytes", progress.message, progress.received);
            }
        })
        .expect("real official download");
    assert_eq!(evidence.len(), 1);
    let record = &evidence[0];
    assert!(record.file_path.is_file());
    assert_eq!(record.revision, REVISION);
    assert_eq!(record.license_kind, LicenseKind::OfL);
    assert!(record.license_text.contains("SIL OPEN FONT LICENSE"));
    assert!(record.license_text.len() >= 3500);
    use sha2::{Digest, Sha256};
    assert_eq!(
        format!("{:x}", Sha256::digest(fs::read(&record.file_path).unwrap())),
        record.sha256
    );
    let sidecar = record.file_path.with_file_name(format!(
        "{}.fontmanager-evidence.json",
        record.file_path.file_name().unwrap().to_string_lossy()
    ));
    let json: serde_json::Value = serde_json::from_slice(&fs::read(sidecar).unwrap()).unwrap();
    assert_eq!(json["evidence"]["sha256"], record.sha256);
    assert!(!json["license_documents"].as_array().unwrap().is_empty());
    let report = font_core::scan::scan_paths(
        &[(
            record.file_path.clone(),
            font_core::model::FontOrigin::Downloaded,
        )],
        &cancel,
    );
    assert!(report.issues.is_empty(), "{:?}", report.issues);
    assert_eq!(report.faces.len(), 1);
    let assessment =
        font_core::license::assess(&report.faces[0], &evidence, std::slice::from_ref(&family));
    assert_eq!(
        assessment.status,
        font_core::model::LicenseStatus::VerifiedOpen,
        "{:?}",
        assessment
    );
    assert!(
        sources
            .lookup(&report.faces[0], &cancel)
            .unwrap()
            .iter()
            .any(|f| f.id == family.id)
    );
    eprintln!(
        "SMOKE revision={} sha256={} bytes={} license_bytes={} assessment={:?}",
        record.revision,
        record.sha256,
        fs::metadata(&record.file_path).unwrap().len(),
        record.license_text.len(),
        assessment.status
    );
    // Cancel after actual font bytes have reached staging, including the case
    // where a small file arrives in one chunk. No transaction may be published.
    let cancelled = AtomicBool::new(false);
    assert!(
        sources
            .download(&family, &cancelled, |progress| {
                if progress.received > 0 {
                    cancelled.store(true, Ordering::Relaxed);
                }
            })
            .is_err()
    );
    let retried = sources
        .download(&family, &AtomicBool::new(false), |_| {})
        .expect("retry after cancellation");
    assert_eq!(retried[0].sha256, record.sha256);
    assert_ne!(retried[0].file_path, record.file_path);
    assert!(
        record.file_path.is_file(),
        "retry must retain the first successful download"
    );
    for parent in fs::read_dir(&sources.paths.downloads).unwrap() {
        for entry in fs::read_dir(parent.unwrap().path()).unwrap() {
            assert!(
                !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".fontmanager-partial")
            );
        }
    }
}

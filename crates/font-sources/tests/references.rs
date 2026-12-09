use font_core::model::{AppPaths, FontFace, FontOrigin};
use font_sources::{SourceReferenceCatalog, Sources};
use std::sync::atomic::AtomicBool;

fn face(family: &str, manufacturer: &str) -> FontFace {
    FontFace {
        id: "reference-query".into(),
        path: "not-read.ttf".into(),
        face_index: 0,
        family: family.into(),
        subfamily: "Regular".into(),
        full_name: format!("{family} Regular"),
        postscript_name: family.replace(' ', ""),
        version: "Version 1.0".into(),
        manufacturer: manufacturer.into(),
        license_text: None,
        license_url: None,
        embedding_flags: None,
        sha256: String::new(),
        origin: FontOrigin::Folder,
        format: "ttf".into(),
        glyph_count: 0,
        is_variable: false,
    }
}

#[test]
fn reference_query_requires_an_exact_alias_and_any_required_manufacturer() {
    let json = r#"{
        "schema_version": 1,
        "revision": "reference-query-fixture",
        "references": [{
            "id": "vendor-example",
            "label": "Official family documentation",
            "kind": "software_entitlement",
            "family_aliases": ["Example Sans", "示例黑体"],
            "manufacturer_contains": ["Example Foundry"],
            "source_urls": ["https://example.org/fonts/example-sans"],
            "license_urls": ["https://example.org/font-licensing"],
            "summary": "Family documentation alone does not establish a file license.",
            "conditions": ["Check the software entitlement separately."],
            "checked_at": "2026-12-08"
        }]
    }"#;
    let catalog = SourceReferenceCatalog::from_json(json).unwrap();
    let changed_catalog =
        SourceReferenceCatalog::from_json(&json.replace("Example Sans", "Other Sans")).unwrap();
    assert_ne!(
        catalog.revision(),
        changed_catalog.revision(),
        "rule changes invalidate a cache even when the declared revision is unchanged"
    );
    let cancel = AtomicBool::new(false);
    let matched = catalog
        .query(&face("  EXAMPLE   Sans  ", "Example Foundry Ltd."), &cancel)
        .unwrap();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].id, "vendor-example");
    assert_eq!(matched[0].kind, "software_entitlement");
    assert_eq!(
        matched[0].conditions,
        ["Check the software entitlement separately."]
    );
    for (family, manufacturer) in [
        ("Example Sans Pro", "Example Foundry"),
        ("Example", "Example Foundry"),
        ("ExampleSans", "Example Foundry"),
        ("Other Family", "Example Foundry"),
        ("Example Sans", "Different vendor"),
        ("Example Sans", ""),
    ] {
        assert!(
            catalog
                .query(&face(family, manufacturer), &cancel)
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        catalog
            .query(&face("示例黑体", "Example Foundry"), &cancel)
            .unwrap()
            .len(),
        1
    );
    assert!(
        catalog
            .query(
                &face("Example Sans", "Example Foundry"),
                &AtomicBool::new(true)
            )
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    let directory = tempfile::tempdir().unwrap();
    let sources = Sources::new(AppPaths::new(directory.path().to_path_buf())).unwrap();
    assert!(!sources.reference_catalog_revision().unwrap().is_empty());
    assert!(
        sources
            .query_references(&face("Definitely Not A Registered Reference", ""), &cancel)
            .unwrap()
            .is_empty()
    );
}

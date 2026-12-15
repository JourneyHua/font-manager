use super::*;
use crate::{
    evidence::{Grant, Scope, explain},
    library::refresh,
    project::*,
    scan::{face_id, scan_single_file},
};
use rusqlite::Connection;
use std::{fs, path::Path, sync::atomic::AtomicBool};
use tempfile::tempdir;

#[test]
fn migration_preserves_history_and_content_and_never_repeats() {
    let temp = tempdir().unwrap();
    let paths = AppPaths::new(temp.path().to_owned());
    let db = paths.root.join("fontmanager2.sqlite3");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch("PRAGMA user_version=3;
    CREATE TABLE fonts(id,sha256,face_index,full_name,path,activated);CREATE TABLE folders(path);CREATE TABLE favorites(font_id);
    CREATE TABLE collections(name,active);CREATE TABLE collection_members(collection_name,font_id);
    CREATE TABLE user_attestations(sha256,kind,note,updated_at);CREATE TABLE verified_hashes(sha256,family_name,family_id,license_kind,source_url,license_url,verified_at);
    CREATE TABLE operations(id,created_at,kind,scope,status,path,backup_path,message);
    INSERT INTO collections VALUES('书籍',1);INSERT INTO collection_members VALUES('书籍','a'),('书籍','missing');INSERT INTO favorites VALUES('a');
    INSERT INTO operations VALUES('1','2026','replace','user','completed','x','y','legacy');").unwrap();
    let hash = "a".repeat(64);
    conn.execute(
        "INSERT INTO fonts VALUES('a',?1,2,'demo','missing.ttc',1)",
        [&hash],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO user_attestations VALUES(?1,'client','no client name','2026')",
        [&hash],
    )
    .unwrap();
    drop(conn);
    let old = fs::read(&db).unwrap();
    let store = Store::open(&paths).unwrap();
    let w = store.workspace().unwrap();
    assert_eq!(w.projects.len(), 1);
    assert!(w.active.contains(&w.projects[0].id));
    assert!(w.manual.is_empty() && !w.auto_restore);
    assert_eq!(w.projects[0].draft.fonts.len(), 2);
    assert!(w.favorites.contains(&face_id(&hash, 2)));
    assert_eq!(w.grants[0].scope, Scope::Unassigned);
    assert_eq!(w.history[0].message, "legacy");
    drop(store);
    assert_eq!(
        Store::open(&paths)
            .unwrap()
            .workspace()
            .unwrap()
            .projects
            .len(),
        1
    );
    assert_eq!(old, fs::read(db).unwrap());
}
#[test]
fn malformed_legacy_import_is_retryable_and_atomic() {
    let tmp = tempdir().unwrap();
    let paths = AppPaths::new(tmp.path().to_owned());
    let mut store = Store::open(&paths).unwrap();
    let path = paths.root.join("library.sqlite3");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA user_version=1;CREATE TABLE fonts(id,face_index,payload);CREATE TABLE folders(path);INSERT INTO folders VALUES('external');CREATE TABLE favorites(font_id);INSERT INTO favorites VALUES('old');CREATE TABLE groups(name);CREATE TABLE group_members(group_name,font_id);INSERT INTO groups VALUES('old');INSERT INTO group_members VALUES('old','old');").unwrap();
    conn.execute(
        "INSERT INTO fonts VALUES('old',1,?1)",
        [
            serde_json::json!({"path":"external/f.ttc","sha256":"d".repeat(64),"full_name":"demo"})
                .to_string(),
        ],
    )
    .unwrap();
    assert!(store.import_v1(&path).is_err());
    assert!(store.workspace().unwrap().projects.is_empty());
    conn.execute_batch(
        "CREATE TABLE evidence(payload);INSERT INTO evidence VALUES('raw evidence');",
    )
    .unwrap();
    assert!(store.import_v1(&path).unwrap());
    assert!(!store.import_v1(&path).unwrap());
    let w = store.workspace().unwrap();
    assert_eq!(w.projects[0].draft.fonts[0].id, face_id(&"d".repeat(64), 1));
    assert_eq!(w.historical_evidence, ["raw evidence"]);
}
#[test]
fn exact_edition_follows_move_but_not_overwrite_and_offline_preserves_index() {
    let temp = tempdir().unwrap();
    let paths = AppPaths::new(temp.path().to_owned());
    paths.ensure().unwrap();
    let root = paths.root.join("external");
    fs::create_dir(&root).unwrap();
    let p = root.join("a.ttf");
    let other = root.join("b.ttf");
    fs::copy(r"C:\Windows\Fonts\segoeui.ttf", &p).unwrap();
    fs::copy(&p, &other).unwrap();
    let roots = [(root.clone(), FontOrigin::Folder)];
    let cancel = AtomicBool::new(false);
    let first = refresh(&roots, Default::default(), false, &cancel, |_| {}).unwrap();
    assert_eq!(first.library.faces.len(), 1);
    let face = first.library.faces.values().next().unwrap().clone();
    assert_eq!(first.library.locations[&face.sha256].len(), 2);
    assert!(!first.library.installed(&face.sha256));
    let incremental = refresh(&roots, first.records, false, &cancel, |_| panic!()).unwrap();
    assert!(incremental.hashed.is_empty());
    let archive = freeze(&paths, &face).unwrap();
    assert_eq!(archive, freeze(&paths, &face).unwrap());
    fs::remove_file(&other).unwrap();
    fs::rename(&p, &other).unwrap();
    let moved = refresh(&roots, incremental.records, false, &cancel, |_| {}).unwrap();
    assert!(moved.library.faces.contains_key(&face.id));
    fs::copy(r"C:\Windows\Fonts\arial.ttf", &other).unwrap();
    assert!(freeze(&paths, &moved.library.faces[&face.id]).is_err());
    let new = refresh(&roots, moved.records, false, &cancel, |_| {}).unwrap();
    assert!(!new.library.faces.contains_key(&face.id));
    fs::rename(&root, temp.path().join("away")).unwrap();
    let offline = refresh(&roots, new.records, false, &cancel, |_| {}).unwrap();
    assert!(offline.library.faces.is_empty());
    assert_eq!(offline.records.len(), 1);
    assert!(
        refresh(
            &roots,
            offline.records,
            true,
            &AtomicBool::new(true),
            |_| {}
        )
        .is_none()
    );
}
#[test]
fn project_revision_restores_axes_and_retains_originals_during_cleanup() {
    let temp = tempdir().unwrap();
    let paths = AppPaths::new(temp.path().to_owned());
    paths.ensure().unwrap();
    let mut w = Workspace::default();
    let f = scan_single_file(
        Path::new(r"C:\Windows\Fonts\segoeui.ttf"),
        "ttf",
        FontOrigin::Folder,
    )
    .unwrap()
    .remove(0);
    let archived = freeze(&paths, &f).unwrap();
    let mut item = Instance::of(&f);
    item.axes.insert("wght".into(), 550.);
    let mut project = Project::new("A".into());
    project.draft.toggle(item.clone());
    project.snapshot("v1".into());
    project.draft.fonts.clear();
    w.projects.push(project);
    assert_eq!(prune(&paths, &w).unwrap(), 0);
    assert!(archived.is_file());
    w.projects[0].restore(0).unwrap();
    assert_eq!(w.projects[0].draft.fonts, [item]);
    assert_eq!(w.projects[0].versions.len(), 2);
    w.projects.clear();
    assert_eq!(prune(&paths, &w).unwrap(), 1);
    assert!(!archived.exists());
}
#[test]
fn evidence_keeps_sources_and_scopes_separate_and_conflicts_order_independent() {
    let catalog = CatalogIndex::bundled().unwrap();
    let f = FontFace {
        sha256: "a".repeat(64),
        family: "思源黑体".into(),
        ..Default::default()
    };
    let mut p = Project::new("a".into());
    p.draft.client = "A".into();
    let a = Grant {
        hash: f.sha256.clone(),
        scope: Scope::Client("A".into()),
        kind: AttestationKind::ClientAuthorized,
        ..Default::default()
    };
    let b = Grant {
        scope: Scope::Global,
        kind: AttestationKind::PersonalOnly,
        ..a.clone()
    };
    let expired = Grant {
        expires: "2000-01-01".into(),
        ..a.clone()
    };
    assert!(!expired.applies(Some(&p)));
    for g in [[a.clone(), b.clone()], [b, a]] {
        let result = explain(&catalog, &f, true, &g, Some(&p));
        assert!(result.conflict);
        assert_eq!(result.source, VerifyStatus::ReferenceMatch);
        assert!(result.references.len() > 1);
        assert_eq!(explain(&catalog, &f, true, &g, None).applicable.len(), 1);
        assert!(
            explain(&catalog, &f, false, &g, Some(&p))
                .applicable
                .is_empty()
        );
    }
    let changed = FontFace {
        family: "Renamed".into(),
        sha256: catalog
            .snapshot
            .families
            .iter()
            .flat_map(|x| &x.files)
            .find(|f| !f.sha256.is_empty())
            .unwrap()
            .sha256
            .clone(),
        ..Default::default()
    };
    assert_eq!(
        explain(&catalog, &changed, true, &[], None).source,
        VerifyStatus::VerifiedOfficial
    );
}
#[test]
fn listings_require_corroboration_and_never_certify_a_file() {
    let catalog = CatalogIndex::bundled().unwrap();
    let mut f = FontFace {
        family: "Arial".into(),
        full_name: "Arial".into(),
        path: "ARIAL.TTF".into(),
        version: "Version 7.00; vendor".into(),
        sha256: "a".repeat(64),
        ..Default::default()
    };
    let grade = |f: &FontFace, verified| explain(&catalog, f, verified, &[], None).grade();
    assert_eq!(grade(&f, true), 'B');
    f.version = "Version 9.01".into();
    assert_eq!(grade(&f, true), 'C');
    f.family = "Example".into();
    f.full_name.clear();
    assert_eq!(grade(&f, true), 'D');
    f.sha256 = catalog.snapshot.provenance.releases[0].files[0].1.clone();
    assert_eq!(grade(&f, false), '?');
    assert_eq!(grade(&f, true), 'A');
}
#[test]
fn custom_directory_cannot_certify_content() {
    let dir = tempdir().unwrap();
    let paths = AppPaths::new(dir.path().into());
    let mut snapshot = CatalogIndex::bundled().unwrap().snapshot;
    snapshot.provenance.releases[0].files[0].1 = "b".repeat(64);
    let mut family = snapshot.families.remove(7);
    family.files[0].sha256 = "b".repeat(64);
    snapshot.families = vec![family];
    fs::write(&paths.catalog_cache, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    let catalog = CatalogIndex::load(&paths).unwrap();
    assert_ne!(
        explain(
            &catalog,
            &FontFace {
                sha256: "b".repeat(64),
                ..Default::default()
            },
            true,
            &[],
            None
        )
        .grade(),
        'A'
    );
    assert!(catalog.matches(&"b".repeat(64)).is_empty());
    assert!(
        catalog
            .download(&paths, catalog.snapshot.families.len() - 1, 0)
            .is_err()
    );
}
#[test]
fn changed_backup_cannot_be_exported() {
    let dir = tempdir().unwrap();
    let p = dir.path().join("font.bin");
    fs::copy(r"C:\Windows\Fonts\segoeui.ttf", &p).unwrap();
    let op = OperationEntry {
        sha256: scan::digest(&fs::read(&p).unwrap()),
        backup_path: Some(p.clone()),
        ..Default::default()
    };
    assert!(backup_bytes(&op).is_ok());
    fs::copy(r"C:\Windows\Fonts\arial.ttf", p).unwrap();
    assert!(backup_bytes(&op).is_err());
}
#[test]
#[ignore = "explicit upstream smoke check"]
fn fetch_regular_with_all_licenses_and_reject_tampering() {
    let tmp = tempdir().unwrap();
    let p = AppPaths::new(tmp.path().to_owned());
    p.ensure().unwrap();
    let mut cat = CatalogIndex::bundled().unwrap();
    let i = cat
        .snapshot
        .families
        .iter()
        .position(|f| f.name == "Lato")
        .unwrap();
    let j = cat
        .family(i)
        .files
        .iter()
        .position(|f| f.style == "Lato-Regular")
        .unwrap();
    assert!(j >= 6);
    let item = cat.download(&p, i, j).unwrap();
    assert!(!item.reused);
    assert!(cat.download(&p, i, j).unwrap().reused);
    assert_eq!(cat.restore_downloads(&p).unwrap(), 0);
    assert_eq!(cat.matches(&item.receipt.sha256), [(i, j)]);
    let dir = item.path.parent().unwrap();
    let original = fs::read(&item.path).unwrap();
    let raw = fs::read(dir.join("receipt.json")).unwrap();
    let mut other = item.receipt.clone();
    fs::copy(r"C:\Windows\Fonts\arial.ttf", &item.path).unwrap();
    other.sha256 = scan::digest(&fs::read(&item.path).unwrap());
    fs::write(
        dir.join("receipt.json"),
        serde_json::to_vec_pretty(&other).unwrap(),
    )
    .unwrap();
    assert_eq!(cat.restore_downloads(&p).unwrap(), 1);
    assert!(cat.matches(&other.sha256).is_empty());
    fs::write(&item.path, original).unwrap();
    fs::write(dir.join("receipt.json"), raw).unwrap();
    fs::write(dir.join("license-0.txt"), "changed").unwrap();
    assert!(cat.download(&p, i, j).is_err());
    assert_eq!(cat.restore_downloads(&p).unwrap(), 1);
    assert!(cat.matches(&item.receipt.sha256).is_empty());
    let ubuntu = cat
        .snapshot
        .families
        .iter()
        .position(|f| f.name == "Ubuntu")
        .unwrap();
    let item = cat.download(&p, ubuntu, 0).unwrap();
    assert_eq!(item.receipt.documents.len(), 2);
    assert!(item.path.parent().unwrap().join("license-1.txt").is_file());
}

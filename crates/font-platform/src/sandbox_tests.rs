//! The engine is exercised only against temporary font directories and an
//! in-memory registry adapter. Native font mutation APIs are never called.
use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};

struct MockBackend {
    user: PathBuf,
    global: PathBuf,
    entries: Mutex<Vec<(InstallScope, RegistryEntry)>>,
    deny_protection: AtomicBool,
    fail_delete: AtomicBool,
    fail_put_once: AtomicBool,
    fail_add: AtomicBool,
    load_outcomes: Mutex<std::collections::VecDeque<bool>>,
    fail_partial_write: AtomicBool,
    fail_cleanup: AtomicBool,
    is_elevated: AtomicBool,
    helper_requests: AtomicU32,
    tamper_staged_replacement: AtomicBool,
    fail_completed_persist: AtomicBool,
    fail_progress_record: Mutex<Option<String>>,
    fail_repair_final_writes: AtomicBool,
    fail_rollback_move: AtomicBool,
    gdi_references: AtomicU32,
}
impl Backend for MockBackend {
    fn root(&self, scope: InstallScope) -> Result<PathBuf> {
        Ok(if scope == InstallScope::User {
            &self.user
        } else {
            &self.global
        }
        .clone())
    }
    fn entries(&self, scope: InstallScope) -> Result<Vec<RegistryEntry>> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, _)| *s == scope)
            .map(|(_, e)| e.clone())
            .collect())
    }
    fn put(&self, scope: InstallScope, entry: &RegistryEntry) -> Result<()> {
        ensure!(
            !self.fail_put_once.swap(false, Ordering::SeqCst),
            "injected registry write failure"
        );
        let mut values = self.entries.lock().unwrap();
        if let Some((_, old)) = values
            .iter()
            .find(|(s, e)| *s == scope && e.name.eq_ignore_ascii_case(&entry.name))
        {
            ensure!(old == entry, "simulated conflict");
        } else {
            values.push((scope, entry.clone()));
        }
        Ok(())
    }
    fn delete(&self, scope: InstallScope, entry: &RegistryEntry) -> Result<()> {
        ensure!(
            !self.fail_delete.load(Ordering::SeqCst),
            "simulated registry denial"
        );
        let mut values = self.entries.lock().unwrap();
        let pos = values
            .iter()
            .position(|(s, e)| *s == scope && e == entry)
            .context("changed registry entry")?;
        values.remove(pos);
        Ok(())
    }
    fn protect(&self, _: &Path) -> Result<()> {
        ensure!(
            !self.deny_protection.load(Ordering::SeqCst),
            "simulated unknown protection"
        );
        Ok(())
    }
    fn load(&self, _: &Path) -> Result<()> {
        ensure!(
            self.load_outcomes
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(true),
            "injected GDI reload failure"
        );
        ensure!(
            !self.fail_add.load(Ordering::SeqCst),
            "simulated GDI failure"
        );
        self.gdi_references.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn unload(&self, _: &Path) -> Result<u32> {
        Ok(self.gdi_references.swap(0, Ordering::SeqCst))
    }
    fn persist_record(&self, path: &Path, record: &OperationRecord) -> Result<()> {
        ensure!(
            !(self.fail_repair_final_writes.load(Ordering::SeqCst)
                && record.status != OperationStatus::Prepared),
            "injected journal storage unavailable"
        );
        let mut failed = self.fail_progress_record.lock().unwrap();
        if failed.as_deref() == Some(record.id.as_str()) {
            *failed = None;
            bail!("injected original progress journal failure");
        }
        drop(failed);
        ensure!(
            !(record.status == OperationStatus::Completed
                && self.fail_completed_persist.swap(false, Ordering::SeqCst)),
            "injected completed journal write failure"
        );
        atomic_json(path, record)
    }
    fn elevated(&self) -> bool {
        self.is_elevated.load(Ordering::SeqCst)
    }
    fn elevate(
        &self,
        manager: &FontManager,
        operation: HelperOperation,
        registry_plan: HelperRegistryPlan,
    ) -> Result<OperationRecord> {
        self.helper_requests.fetch_add(1, Ordering::SeqCst);
        let id = Uuid::new_v4().to_string();
        let requests = manager.paths.root.join("requests");
        let staged = stage_helper_operation(&requests, &id, operation.clone())?;
        if self.tamper_staged_replacement.load(Ordering::SeqCst)
            && let HelperOperation::Replace { source, .. } = &staged
        {
            fs::write(source, font_fixture_named("Modified Staged Font"))?;
        }
        let request_bytes = serde_json::to_vec(&HelperRequest {
            version: HELPER_REQUEST_VERSION,
            id: id.clone(),
            operation: staged,
            registry_plan: registry_plan.clone(),
        })?;
        let request_sha256 = digest(&request_bytes);
        self.is_elevated.store(true, Ordering::SeqCst);
        let result = execute_authorized_helper_request(
            manager,
            &requests,
            &request_bytes,
            &request_sha256,
            &id,
        );
        self.is_elevated.store(false, Ordering::SeqCst);
        let record = result?;
        validate_helper_result(
            &manager.paths,
            &self.global,
            &operation,
            &registry_plan,
            &record,
        )?;
        let persisted: OperationRecord = read_json(&manager.journal_path(&record.id))?;
        let target_sha256 = if record.path.exists() {
            Some(digest(&font_bytes(&record.path)?))
        } else {
            None
        };
        let actual_registry = self.entries(InstallScope::Global)?;
        validate_helper_postconditions(
            &record,
            &persisted,
            &registry_plan,
            target_sha256.as_deref(),
            &actual_registry,
        )?;
        Ok(record)
    }
    fn move_font(&self, source: &Path, target: &Path) -> Result<()> {
        ensure!(
            !(self.fail_rollback_move.load(Ordering::SeqCst)
                && source
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".fontmanager-"))),
            "injected rollback move failure"
        );
        rename_new(source, target)
    }
    fn remove_font(&self, path: &Path) -> Result<()> {
        ensure!(
            !(self.fail_cleanup.load(Ordering::SeqCst)
                && path.extension().is_some_and(|e| e == "tmp")),
            "injected quarantine cleanup failure"
        );
        Ok(fs::remove_file(path)?)
    }
    fn commit_font(&self, path: &Path, bytes: &[u8], operation_id: &str) -> Result<()> {
        commit_font_with(path, bytes, operation_id, |file, bytes| {
            if self.fail_partial_write.load(Ordering::SeqCst) {
                file.write_all(&bytes[..bytes.len() / 2])?;
                Err(std::io::Error::other("injected partial font write"))
            } else {
                file.write_all(bytes)
            }
        })
    }
}
struct Sandbox {
    manager: FontManager,
    backend: Arc<MockBackend>,
    source: PathBuf,
    _temp: tempfile::TempDir,
}
impl Sandbox {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(temp.path().join("data"));
        paths.ensure().unwrap();
        fs::create_dir(paths.root.join("operations")).unwrap();
        fs::create_dir(paths.root.join("requests")).unwrap();
        let backend = Arc::new(MockBackend {
            user: temp.path().join("user-fonts"),
            global: temp.path().join("global-fonts"),
            entries: Mutex::new(Vec::new()),
            deny_protection: AtomicBool::new(false),
            fail_delete: AtomicBool::new(false),
            fail_put_once: AtomicBool::new(false),
            fail_add: AtomicBool::new(false),
            load_outcomes: Mutex::new(std::collections::VecDeque::new()),
            fail_partial_write: AtomicBool::new(false),
            fail_cleanup: AtomicBool::new(false),
            is_elevated: AtomicBool::new(true),
            helper_requests: AtomicU32::new(0),
            tamper_staged_replacement: AtomicBool::new(false),
            fail_completed_persist: AtomicBool::new(false),
            fail_progress_record: Mutex::new(None),
            fail_repair_final_writes: AtomicBool::new(false),
            fail_rollback_move: AtomicBool::new(false),
            gdi_references: AtomicU32::new(0),
        });
        fs::create_dir(&backend.user).unwrap();
        fs::create_dir(&backend.global).unwrap();
        let manager = FontManager {
            _directories: DirectoryPins::new(&[&paths.root, &paths.backups]).unwrap(),
            paths,
            backend: backend.clone(),
        };
        let source = temp.path().join("sandbox.ttf");
        fs::write(&source, font_fixture()).unwrap();
        Self {
            manager,
            backend,
            source,
            _temp: temp,
        }
    }
    fn install(&self) -> OperationRecord {
        self.manager
            .install(&self.source, InstallScope::User)
            .unwrap()
    }
}
fn font_fixture() -> Vec<u8> {
    font_fixture_named("Sandbox Font")
}
fn font_fixture_named(title: &str) -> Vec<u8> {
    let mut head = vec![0; 54];
    head[12..16].copy_from_slice(&0x5f0f3cf5u32.to_be_bytes());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    let mut hhea = vec![0; 36];
    hhea[34..36].copy_from_slice(&1u16.to_be_bytes());
    let maxp = vec![0, 0, 0x50, 0, 0, 2];
    let text: Vec<u8> = title.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let mut name = vec![0, 0, 0, 1, 0, 18, 0, 3, 0, 1, 4, 9, 0, 4];
    name.extend((text.len() as u16).to_be_bytes());
    name.extend(0u16.to_be_bytes());
    name.extend(text);
    let tables = [
        (b"head", head),
        (b"hhea", hhea),
        (b"maxp", maxp),
        (b"name", name),
    ];
    let mut output = vec![0; 12 + 16 * tables.len()];
    output[..4].copy_from_slice(&0x00010000u32.to_be_bytes());
    output[4..6].copy_from_slice(&(tables.len() as u16).to_be_bytes());
    for (i, (tag, bytes)) in tables.into_iter().enumerate() {
        let at = 12 + i * 16;
        output[at..at + 4].copy_from_slice(tag);
        let offset = output.len() as u32;
        output[at + 8..at + 12].copy_from_slice(&offset.to_be_bytes());
        output[at + 12..at + 16].copy_from_slice(&(bytes.len() as u32).to_be_bytes());
        output.extend(bytes);
        while !output.len().is_multiple_of(4) {
            output.push(0);
        }
    }
    output
}
fn collection_fixture(titles: [&str; 2]) -> Vec<u8> {
    let mut output = b"ttcf".to_vec();
    output.extend(0x00010000u32.to_be_bytes());
    output.extend(2u32.to_be_bytes());
    output.extend([0; 8]);
    for (index, title) in titles.into_iter().enumerate() {
        let start = output.len() as u32;
        output[12 + index * 4..16 + index * 4].copy_from_slice(&start.to_be_bytes());
        let mut font = font_fixture_named(title);
        let tables = u16::from_be_bytes(font[4..6].try_into().unwrap()) as usize;
        for table in 0..tables {
            let at = 12 + table * 16 + 8;
            let offset = u32::from_be_bytes(font[at..at + 4].try_into().unwrap());
            font[at..at + 4].copy_from_slice(&(offset + start).to_be_bytes());
        }
        output.extend(font);
    }
    output
}

#[test]
fn user_font_path_matches_target_canonical_installed_path() {
    let env = Sandbox::new();
    let installed = env.install();
    let entries = env.backend.entries.lock().unwrap();
    let entry = &entries[0].1;
    let units: Vec<u16> = entry
        .value
        .as_chunks::<2>()
        .0
        .iter()
        .map(|bytes| u16::from_le_bytes(*bytes))
        .collect();
    let stored_path = String::from_utf16(&units[..units.len() - 1]).unwrap();
    let canonical = installed.path.canonicalize().unwrap();

    assert!(
        registry_targets(entry, &canonical, InstallScope::User),
        "registry path {stored_path:?}; record path {:?}; canonical path {canonical:?}; user root {:?}",
        installed.path,
        env.backend.user,
    );
}

#[test]
fn global_helper_result_matches_expected_target_path() {
    let env = Sandbox::new();
    env.backend.is_elevated.store(false, Ordering::SeqCst);
    let error = env.manager.install(&env.source, InstallScope::Global).err();
    let history = env.manager.history().unwrap();
    let expected = env.backend.global.join("sandbox.ttf");
    let canonical = expected.canonicalize().ok();

    assert!(
        error.is_none(),
        "helper error={error:?}; global root={:?}; expected target={expected:?}; canonical target={canonical:?}; records={:?}",
        env.backend.global,
        history
            .iter()
            .map(|record| (&record.kind, &record.path, &record.sha256, &record.status))
            .collect::<Vec<_>>(),
    );
}

#[test]
fn confirmed_install_rejects_changed_bytes_before_any_transaction() {
    let env = Sandbox::new();
    let face = font_core::scan::parse_file(&env.source, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    env.manager
        .preflight_install(&face, InstallScope::User)
        .unwrap();
    fs::write(
        &env.source,
        font_fixture_named("Changed After Confirmation"),
    )
    .unwrap();
    assert!(
        env.manager
            .install_checked(&face, InstallScope::User)
            .is_err()
    );
    assert!(env.backend.entries.lock().unwrap().is_empty());
    assert!(fs::read_dir(&env.backend.user).unwrap().next().is_none());
    assert!(env.manager.history().unwrap().is_empty());
}

#[test]
fn batch_preflight_is_read_only_and_preserves_actual_global_scope() {
    let env = Sandbox::new();
    let face = font_core::scan::parse_file(&env.source, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    env.manager
        .preflight_install(&face, InstallScope::Global)
        .unwrap();
    assert!(env.manager.history().unwrap().is_empty());
    let installed = env
        .manager
        .install_checked(&face, InstallScope::Global)
        .unwrap();
    let actual = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    assert_eq!(
        env.manager.installed_scope(&actual).unwrap(),
        InstallScope::Global
    );
    assert_eq!(
        env.manager.preflight_uninstall(&actual).unwrap(),
        InstallScope::Global
    );
    assert!(
        env.manager
            .preflight_install(&face, InstallScope::Global)
            .is_err()
    );
    assert!(installed.backup_path.as_ref().unwrap().exists());
    env.backend.deny_protection.store(true, Ordering::SeqCst);
    assert!(env.manager.preflight_uninstall(&actual).is_err());
    assert!(installed.path.exists());
    assert_eq!(env.manager.history().unwrap().len(), 1);
}

#[test]
fn collection_replacement_and_uninstall_back_up_restore_and_protect_the_whole_file() {
    let env = Sandbox::new();
    let source = env.source.with_file_name("collection.ttc");
    let old_bytes = collection_fixture(["Collection Regular", "Collection Bold"]);
    fs::write(&source, &old_bytes).unwrap();
    let installed = env.manager.install(&source, InstallScope::User).unwrap();
    assert_eq!(installed.registry_entries.len(), 2);
    let old = font_core::scan::parse_file(&installed.path, FontOrigin::Folder).unwrap();
    assert_eq!(old.len(), 2);
    let official_path = env.source.with_file_name("official.ttc");
    let new_bytes = collection_fixture(["Official Collection Regular", "Official Collection Bold"]);
    fs::write(&official_path, &new_bytes).unwrap();
    let official = font_core::scan::parse_file(&official_path, FontOrigin::Downloaded).unwrap();
    env.backend.deny_protection.store(true, Ordering::SeqCst);
    assert!(env.manager.replace(&old[1], &official[1]).is_err());
    assert_eq!(fs::read(&installed.path).unwrap(), old_bytes);
    env.backend.deny_protection.store(false, Ordering::SeqCst);
    let replaced = env.manager.replace(&old[1], &official[1]).unwrap();
    assert_eq!(
        fs::read(replaced.backup_path.as_ref().unwrap()).unwrap(),
        old_bytes
    );
    assert_eq!(replaced.registry_entries.len(), 2);
    assert_eq!(replaced.replacement_registry_entries.len(), 2);
    assert_eq!(fs::read(&installed.path).unwrap(), new_bytes);
    env.manager.restore(&replaced.id).unwrap();
    assert_eq!(fs::read(&installed.path).unwrap(), old_bytes);
    let removed = env.manager.uninstall(&old[0]).unwrap();
    assert_eq!(
        fs::read(removed.backup_path.as_ref().unwrap()).unwrap(),
        old_bytes
    );
    env.manager.restore(&removed.id).unwrap();
    assert_eq!(fs::read(&installed.path).unwrap(), old_bytes);
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
}

#[test]
fn replacement_file_and_registry_failures_restore_original_bytes_and_resources() {
    for failure in [
        "partial-write",
        "registry-delete",
        "registry-put",
        "quarantine-cleanup",
    ] {
        let env = Sandbox::new();
        let installed = env.install();
        let old = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let source = env.source.with_file_name("official.ttf");
        fs::write(&source, font_fixture_named("Official Sandbox Font")).unwrap();
        let official = font_core::scan::parse_file(&source, FontOrigin::Downloaded)
            .unwrap()
            .remove(0);
        env.backend.gdi_references.store(3, Ordering::SeqCst);
        match failure {
            "partial-write" => env.backend.fail_partial_write.store(true, Ordering::SeqCst),
            "registry-delete" => env.backend.fail_delete.store(true, Ordering::SeqCst),
            "registry-put" => env.backend.fail_put_once.store(true, Ordering::SeqCst),
            "quarantine-cleanup" => env.backend.fail_cleanup.store(true, Ordering::SeqCst),
            _ => unreachable!(),
        }
        assert!(env.manager.replace(&old, &official).is_err(), "{failure}");
        assert_eq!(
            fs::read(&installed.path).unwrap(),
            font_fixture(),
            "{failure}"
        );
        assert_eq!(
            env.backend.entries(InstallScope::User).unwrap(),
            installed.registry_entries,
            "{failure}"
        );
        assert_eq!(
            env.backend.gdi_references.load(Ordering::SeqCst),
            3,
            "{failure}"
        );
        let failed = env
            .manager
            .history()
            .unwrap()
            .into_iter()
            .find(|r| r.kind == OperationKind::Replace)
            .unwrap();
        assert_eq!(failed.status, OperationStatus::Failed, "{failure}");
        assert!(failed.quarantine_path.is_none(), "{failure}");
        assert_eq!(
            fs::read(failed.backup_path.unwrap()).unwrap(),
            font_fixture()
        );
    }
}

#[test]
fn replacement_preflight_refusals_leave_files_registry_and_history_untouched() {
    for refusal in [
        "installed-hash",
        "replacement-hash",
        "metadata",
        "protection",
        "registry-conflict",
    ] {
        let env = Sandbox::new();
        let installed = env.install();
        let mut old = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let source = env.source.with_file_name("official.ttf");
        fs::write(&source, font_fixture_named("Official Sandbox Font")).unwrap();
        let mut official = font_core::scan::parse_file(&source, FontOrigin::Downloaded)
            .unwrap()
            .remove(0);
        match refusal {
            "installed-hash" => old.sha256 = "stale".into(),
            "replacement-hash" => official.sha256 = "stale".into(),
            "metadata" => official.full_name = "stale metadata".into(),
            "protection" => env.backend.deny_protection.store(true, Ordering::SeqCst),
            "registry-conflict" => {
                env.backend.entries.lock().unwrap().push((
                    InstallScope::User,
                    RegistryEntry {
                        name: "Official Sandbox Font (TrueType)".into(),
                        value_type: 1,
                        value: "unrelated.ttf\0"
                            .encode_utf16()
                            .flat_map(u16::to_le_bytes)
                            .collect(),
                    },
                ));
            }
            _ => unreachable!(),
        }
        let entries = env.backend.entries(InstallScope::User).unwrap();
        assert!(env.manager.replace(&old, &official).is_err(), "{refusal}");
        assert_eq!(
            fs::read(&installed.path).unwrap(),
            font_fixture(),
            "{refusal}"
        );
        assert_eq!(
            env.backend.entries(InstallScope::User).unwrap(),
            entries,
            "{refusal}"
        );
        assert_eq!(env.manager.history().unwrap().len(), 1, "{refusal}");
    }
}

#[test]
fn old_operation_json_and_helper_uninstall_requests_keep_safe_defaults() {
    let env = Sandbox::new();
    let installed = env.install();
    let mut json = serde_json::to_value(&installed).unwrap();
    let object = json.as_object_mut().unwrap();
    for key in [
        "replacement_sha256",
        "replacement_registry_entries",
        "quarantine_path",
        "removed_resource_count",
    ] {
        object.remove(key);
    }
    let old: OperationRecord = serde_json::from_value(json).unwrap();
    assert!(old.replacement_sha256.is_none());
    assert!(old.replacement_registry_entries.is_empty());
    assert!(old.quarantine_path.is_none());
    assert_eq!(old.removed_resource_count, 0);
    let request: HelperOperation = serde_json::from_value(
        serde_json::json!({"Uninstall": {"name": "legacy.ttf", "sha256": "hash"}}),
    )
    .unwrap();
    assert!(matches!(
        request,
        HelperOperation::Uninstall {
            keep_backup: true,
            ..
        }
    ));
}

#[test]
fn replacement_keeps_original_scope_and_backs_up_previous_bytes() {
    for scope in [InstallScope::User, InstallScope::Global] {
        let env = Sandbox::new();
        let installed = env.manager.install(&env.source, scope).unwrap();
        let old = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let source = env.source.with_file_name("official.ttf");
        let official_bytes = font_fixture_named("Official Sandbox Font");
        fs::write(&source, &official_bytes).unwrap();
        let official = font_core::scan::parse_file(&source, FontOrigin::Downloaded)
            .unwrap()
            .remove(0);
        let replaced = env.manager.replace(&old, &official).unwrap();
        assert_eq!(replaced.kind, OperationKind::Replace);
        assert_eq!(replaced.status, OperationStatus::Completed);
        assert_eq!(replaced.scope, scope);
        assert!(font_path_matches_target(&replaced.path, &installed.path));
        assert_eq!(replaced.sha256, installed.sha256);
        assert_eq!(
            replaced.replacement_sha256.as_deref(),
            Some(official.sha256.as_str())
        );
        assert_eq!(
            fs::read(replaced.backup_path.as_ref().unwrap()).unwrap(),
            font_fixture()
        );
        assert_eq!(fs::read(&installed.path).unwrap(), official_bytes);
        let entries = env.backend.entries(scope).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "Official Sandbox Font (TrueType)");
        let other_scope = if scope == InstallScope::User {
            InstallScope::Global
        } else {
            InstallScope::User
        };
        assert!(env.backend.entries(other_scope).unwrap().is_empty());
        assert!(
            !env.backend
                .root(other_scope)
                .unwrap()
                .join("sandbox.ttf")
                .exists()
        );
    }
}

#[test]
fn unavailable_recovery_journals_block_replay_of_unconfirmed_resource_progress() {
    for keep_backup in [true, false] {
        let env = Sandbox::new();
        let installed = env.install();
        let face = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        env.backend.gdi_references.store(3, Ordering::SeqCst);
        env.backend.fail_delete.store(true, Ordering::SeqCst);
        *env.backend.load_outcomes.lock().unwrap() = [true, false, false].into();
        assert!(
            env.manager
                .uninstall_with_backup(&face, keep_backup)
                .is_err()
        );
        let original = env
            .manager
            .history()
            .unwrap()
            .into_iter()
            .find(|r| r.kind == OperationKind::Uninstall)
            .unwrap();
        env.backend.fail_delete.store(false, Ordering::SeqCst);
        *env.backend.load_outcomes.lock().unwrap() = [true, false].into();
        env.backend
            .fail_repair_final_writes
            .store(true, Ordering::SeqCst);
        assert!(env.manager.restore(&original.id).is_err());
        assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 2);
        env.backend
            .fail_repair_final_writes
            .store(false, Ordering::SeqCst);
        let error = env.manager.restore(&original.id).unwrap_err().to_string();
        assert!(error.contains("恢复进度未确认"), "{error}");
        assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 2);
        assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
        assert!(
            original
                .backup_path
                .as_ref()
                .or(original.quarantine_path.as_ref())
                .unwrap()
                .exists()
        );
    }
}

#[test]
fn recovery_progress_write_failure_does_not_repeat_successful_resource_loads() {
    for keep_backup in [true, false] {
        let env = Sandbox::new();
        let installed = env.install();
        let face = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        env.backend.gdi_references.store(3, Ordering::SeqCst);
        env.backend.fail_delete.store(true, Ordering::SeqCst);
        *env.backend.load_outcomes.lock().unwrap() = [true, false, false].into();
        assert!(
            env.manager
                .uninstall_with_backup(&face, keep_backup)
                .is_err()
        );
        let original = env
            .manager
            .history()
            .unwrap()
            .into_iter()
            .find(|r| r.kind == OperationKind::Uninstall)
            .unwrap();
        assert_eq!(original.removed_resource_count, 2);
        env.backend.fail_delete.store(false, Ordering::SeqCst);
        *env.backend.load_outcomes.lock().unwrap() = [true, false].into();
        *env.backend.fail_progress_record.lock().unwrap() = Some(original.id.clone());
        let error = env.manager.restore(&original.id).unwrap_err().to_string();
        assert!(error.contains("progress journal failure"), "{error}");
        assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 2);
        let repaired = env.manager.restore(&original.id).unwrap();
        assert_eq!(repaired.status, OperationStatus::Completed);
        assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 3);
        assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
        assert!(env.manager.restore(&original.id).is_err());
    }
}

#[test]
fn backed_up_uninstall_repairs_only_missing_resources_and_closes_original() {
    for outcomes in [[true, false, true], [false, false, true]] {
        let env = Sandbox::new();
        let installed = env.install();
        let face = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        env.backend.gdi_references.store(3, Ordering::SeqCst);
        env.backend.fail_delete.store(true, Ordering::SeqCst);
        *env.backend.load_outcomes.lock().unwrap() = outcomes.into();
        assert!(env.manager.uninstall(&face).is_err());
        let failed = env
            .manager
            .history()
            .unwrap()
            .into_iter()
            .find(|r| r.kind == OperationKind::Uninstall)
            .unwrap();
        assert_eq!(failed.status, OperationStatus::RecoveryRequired);
        env.backend.fail_delete.store(false, Ordering::SeqCst);
        let repaired = env.manager.restore(&failed.id).unwrap();
        assert_eq!(repaired.status, OperationStatus::Completed);
        assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
        assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 3);
        assert!(env.manager.restore(&failed.id).is_err());
        assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 3);
    }
}

#[test]
fn interrupted_replacement_with_new_bytes_restores_original_resource_count_once() {
    let env = Sandbox::new();
    let installed = env.install();
    let old = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    let source = env.source.with_file_name("official.ttf");
    fs::write(&source, font_fixture_named("Official Sandbox Font")).unwrap();
    let official = font_core::scan::parse_file(&source, FontOrigin::Downloaded)
        .unwrap()
        .remove(0);
    env.backend.gdi_references.store(3, Ordering::SeqCst);
    let mut interrupted = env.manager.replace(&old, &official).unwrap();
    interrupted.status = OperationStatus::Prepared;
    let quarantine = installed
        .path
        .parent()
        .unwrap()
        .join(format!(".fontmanager-{}.tmp", interrupted.id));
    fs::write(&quarantine, font_fixture()).unwrap();
    interrupted.quarantine_path = Some(quarantine.clone());
    env.manager.persist(&interrupted).unwrap();
    env.backend.gdi_references.store(0, Ordering::SeqCst);
    let repaired = env.manager.restore(&interrupted.id).unwrap();
    assert_eq!(repaired.status, OperationStatus::Completed);
    assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
    assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 3);
    assert!(!quarantine.exists());
    let original = env
        .manager
        .history()
        .unwrap()
        .into_iter()
        .find(|r| r.id == interrupted.id)
        .unwrap();
    assert_eq!(original.status, OperationStatus::Failed);
    assert_eq!(original.removed_resource_count, 0);
    assert!(env.manager.restore(&interrupted.id).is_err());
    assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 3);
}

#[test]
fn partial_gdi_rollback_history_reloads_only_missing_references() {
    let env = Sandbox::new();
    let installed = env.install();
    let old = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    let source = env.source.with_file_name("official.ttf");
    fs::write(&source, font_fixture_named("Official Sandbox Font")).unwrap();
    let official = font_core::scan::parse_file(&source, FontOrigin::Downloaded)
        .unwrap()
        .remove(0);
    env.backend.gdi_references.store(3, Ordering::SeqCst);
    *env.backend.load_outcomes.lock().unwrap() = [false, true, false, true].into();
    assert!(env.manager.replace(&old, &official).is_err());
    assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 2);
    let failed = env
        .manager
        .history()
        .unwrap()
        .into_iter()
        .find(|r| r.kind == OperationKind::Replace)
        .unwrap();
    assert_eq!(failed.status, OperationStatus::RecoveryRequired);
    let restored = env.manager.restore(&failed.id).unwrap();
    assert_eq!(restored.status, OperationStatus::Completed);
    assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 3);
}

#[test]
fn failed_commit_journal_rolls_back_replacement_and_no_backup_uninstall() {
    for replace in [true, false] {
        let env = Sandbox::new();
        let installed = env.install();
        let old = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
            .unwrap()
            .remove(0);
        let source = env.source.with_file_name("official.ttf");
        fs::write(&source, font_fixture_named("Official Sandbox Font")).unwrap();
        let official = font_core::scan::parse_file(&source, FontOrigin::Downloaded)
            .unwrap()
            .remove(0);
        env.backend.gdi_references.store(4, Ordering::SeqCst);
        env.backend
            .fail_completed_persist
            .store(true, Ordering::SeqCst);
        let error = if replace {
            env.manager.replace(&old, &official)
        } else {
            env.manager.uninstall_with_backup(&old, false)
        }
        .unwrap_err()
        .to_string();
        assert!(error.contains("journal write failure"), "{error}");
        assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
        assert_eq!(
            env.backend.entries(InstallScope::User).unwrap(),
            installed.registry_entries
        );
        assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 4);
        let failed = env
            .manager
            .history()
            .unwrap()
            .into_iter()
            .find(|r| r.kind != OperationKind::Install)
            .unwrap();
        assert_eq!(failed.status, OperationStatus::Failed);
        assert!(failed.quarantine_path.is_none());
        if !replace {
            assert!(failed.backup_path.is_none());
        }
    }
}

#[test]
fn replacement_gdi_rollback_failure_is_recorded_and_history_repairs_original() {
    let env = Sandbox::new();
    let installed = env.install();
    let old = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    let source = env.source.with_file_name("official.ttf");
    fs::write(&source, font_fixture_named("Official Sandbox Font")).unwrap();
    let official = font_core::scan::parse_file(&source, FontOrigin::Downloaded)
        .unwrap()
        .remove(0);
    env.backend.gdi_references.store(3, Ordering::SeqCst);
    env.backend.fail_add.store(true, Ordering::SeqCst);
    let error = env
        .manager
        .replace(&old, &official)
        .unwrap_err()
        .to_string();
    assert!(error.contains("回滚错误"), "{error}");
    assert!(error.contains("simulated GDI failure"), "{error}");
    let failed = env
        .manager
        .history()
        .unwrap()
        .into_iter()
        .find(|r| r.kind == OperationKind::Replace)
        .unwrap();
    assert_eq!(failed.status, OperationStatus::RecoveryRequired);
    assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
    env.backend.fail_add.store(false, Ordering::SeqCst);
    let repaired = env.manager.restore(&failed.id).unwrap();
    assert_eq!(repaired.status, OperationStatus::Completed);
    assert_eq!(
        repaired.related_record_id.as_deref(),
        Some(failed.id.as_str())
    );
    assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
    assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 3);
}

#[test]
fn sandbox_helper_rejects_changed_staged_replacement_before_global_mutation() {
    let env = Sandbox::new();
    let installed = env
        .manager
        .install(&env.source, InstallScope::Global)
        .unwrap();
    let old = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    let source = env.source.with_file_name("official.ttf");
    fs::write(&source, font_fixture_named("Official Sandbox Font")).unwrap();
    let official = font_core::scan::parse_file(&source, FontOrigin::Downloaded)
        .unwrap()
        .remove(0);
    env.backend.is_elevated.store(false, Ordering::SeqCst);
    env.backend
        .tamper_staged_replacement
        .store(true, Ordering::SeqCst);
    let error = env
        .manager
        .replace(&old, &official)
        .unwrap_err()
        .to_string();
    assert!(error.contains("暂存字体摘要不符"), "{error}");
    assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
    assert_eq!(
        env.backend.entries(InstallScope::Global).unwrap(),
        installed.registry_entries
    );
    assert!(env.backend.entries(InstallScope::User).unwrap().is_empty());
    assert_eq!(env.manager.history().unwrap().len(), 1);
}

#[test]
fn helper_request_hash_rejects_substituted_operation() {
    let id = Uuid::new_v4().to_string();
    let request = HelperRequest {
        version: HELPER_REQUEST_VERSION,
        id: id.clone(),
        operation: HelperOperation::Uninstall {
            name: "Approved.ttf".into(),
            sha256: "a".repeat(64),
            keep_backup: true,
        },
        registry_plan: HelperRegistryPlan {
            target: PathBuf::from("target.ttf"),
            target_sha256_after: None,
            before: Vec::new(),
            after: Vec::new(),
            record_entries: Vec::new(),
            record_replacement_entries: Vec::new(),
        },
    };
    let authorized = serde_json::to_vec(&request).unwrap();
    let expected_hash = digest(&authorized);
    let mut substituted: serde_json::Value = serde_json::from_slice(&authorized).unwrap();
    substituted["operation"]["Uninstall"]["name"] = "Substituted.ttf".into();
    let substituted = serde_json::to_vec(&substituted).unwrap();

    assert!(decode_helper_request(&substituted, &expected_hash, &id).is_err());
}

#[test]
fn helper_rejects_stale_registry_plan_before_global_mutation() {
    let env = Sandbox::new();
    let id = Uuid::new_v4().to_string();
    let requests = env.manager.paths.root.join("requests");
    let source_operation = HelperOperation::Install {
        source: env.source.clone(),
        sha256: digest(&font_bytes(&env.source).unwrap()),
    };
    let mut registry_plan = helper_registry_plan(&env.manager, None, &source_operation).unwrap();
    let expected_target = registry_plan.target.clone();
    registry_plan.after.clear();
    let operation = stage_helper_operation(&requests, &id, source_operation).unwrap();
    let request_bytes = serde_json::to_vec(&HelperRequest {
        version: HELPER_REQUEST_VERSION,
        id: id.clone(),
        operation,
        registry_plan,
    })
    .unwrap();
    let request_sha256 = digest(&request_bytes);
    env.backend.is_elevated.store(true, Ordering::SeqCst);

    let error = execute_authorized_helper_request(
        &env.manager,
        &requests,
        &request_bytes,
        &request_sha256,
        &id,
    )
    .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("helper 注册表计划或目标字体状态在授权后已变化")
    );
    assert!(!expected_target.exists());
    assert!(
        env.backend
            .entries(InstallScope::Global)
            .unwrap()
            .is_empty()
    );
    assert!(env.manager.history().unwrap().is_empty());
}

#[test]
fn confirmed_restore_rejects_changed_journal_before_mutation() {
    let env = Sandbox::new();
    let installed = env
        .manager
        .install(&env.source, InstallScope::Global)
        .unwrap();
    env.backend.is_elevated.store(false, Ordering::SeqCst);
    let mut changed: OperationRecord = read_json(&env.manager.journal_path(&installed.id)).unwrap();
    changed.message.push_str(" replaced after confirmation");
    atomic_json(&env.manager.journal_path(&installed.id), &changed).unwrap();

    assert!(env.manager.restore_confirmed(&installed).is_err());
    assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
    assert_eq!(
        env.backend.entries(InstallScope::Global).unwrap(),
        installed.registry_entries
    );
    assert_eq!(env.manager.history().unwrap().len(), 1);
}

#[test]
fn helper_request_is_single_use_and_postconditions_reject_forged_success() {
    let env = Sandbox::new();
    let id = Uuid::new_v4().to_string();
    let requests = env.manager.paths.root.join("requests");
    let source_operation = HelperOperation::Install {
        source: env.source.clone(),
        sha256: digest(&font_bytes(&env.source).unwrap()),
    };
    let registry_plan = helper_registry_plan(&env.manager, None, &source_operation).unwrap();
    let operation = stage_helper_operation(&requests, &id, source_operation).unwrap();
    let request_bytes = serde_json::to_vec(&HelperRequest {
        version: HELPER_REQUEST_VERSION,
        id: id.clone(),
        operation,
        registry_plan: registry_plan.clone(),
    })
    .unwrap();
    let request_sha256 = digest(&request_bytes);
    env.backend.is_elevated.store(true, Ordering::SeqCst);
    let record = execute_authorized_helper_request(
        &env.manager,
        &requests,
        &request_bytes,
        &request_sha256,
        &id,
    )
    .unwrap();
    let replay = execute_authorized_helper_request(
        &env.manager,
        &requests,
        &request_bytes,
        &request_sha256,
        &id,
    )
    .unwrap_err();
    env.backend.is_elevated.store(false, Ordering::SeqCst);
    assert!(replay.to_string().contains("helper 请求已执行或正在执行"));
    assert_eq!(fs::read(&record.path).unwrap(), font_fixture());
    assert_eq!(env.manager.history().unwrap().len(), 1);

    let actual_hash = digest(&font_bytes(&record.path).unwrap());
    let entries = env.backend.entries(InstallScope::Global).unwrap();
    let plan = HelperRegistryPlan {
        target: record.path.clone(),
        target_sha256_after: Some(actual_hash.clone()),
        before: Vec::new(),
        after: record.registry_entries.clone(),
        record_entries: record.registry_entries.clone(),
        record_replacement_entries: Vec::new(),
    };
    validate_helper_postconditions(&record, &record, &plan, Some(&actual_hash), &entries).unwrap();

    let mut forged_persisted = record.clone();
    forged_persisted.message.push_str(" forged");
    assert!(
        validate_helper_postconditions(
            &record,
            &forged_persisted,
            &plan,
            Some(&actual_hash),
            &entries,
        )
        .is_err()
    );
    fs::remove_file(&record.path).unwrap();
    assert!(validate_helper_postconditions(&record, &record, &plan, None, &entries).is_err());
}

#[test]
fn sandbox_helper_replaces_restores_and_uninstalls_only_global_scope() {
    let env = Sandbox::new();
    let installed = env
        .manager
        .install(&env.source, InstallScope::Global)
        .unwrap();
    let old = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    let source = env.source.with_file_name("official.ttf");
    fs::write(&source, font_fixture_named("Official Sandbox Font")).unwrap();
    let official = font_core::scan::parse_file(&source, FontOrigin::Downloaded)
        .unwrap()
        .remove(0);
    env.backend.is_elevated.store(false, Ordering::SeqCst);
    let replaced = env.manager.replace(&old, &official).unwrap();
    assert_eq!(replaced.scope, InstallScope::Global);
    let restored = env.manager.restore(&replaced.id).unwrap();
    assert_eq!(restored.scope, InstallScope::Global);
    assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
    let face = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    let removed = env.manager.uninstall_with_backup(&face, false).unwrap();
    assert_eq!(removed.status, OperationStatus::Completed);
    assert!(removed.backup_path.is_none());
    assert_eq!(env.backend.helper_requests.load(Ordering::SeqCst), 3);
    assert!(env.backend.entries(InstallScope::User).unwrap().is_empty());
    assert!(!installed.path.exists());
}

#[test]
fn replacement_history_restores_original_and_can_be_undone() {
    let env = Sandbox::new();
    let installed = env.install();
    let old = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    let source = env.source.with_file_name("official.ttf");
    let official_bytes = font_fixture_named("Official Sandbox Font");
    fs::write(&source, &official_bytes).unwrap();
    let official = font_core::scan::parse_file(&source, FontOrigin::Downloaded)
        .unwrap()
        .remove(0);
    let replaced = env.manager.replace(&old, &official).unwrap();
    let restored = env.manager.restore(&replaced.id).unwrap();
    assert_eq!(restored.status, OperationStatus::Completed);
    assert_eq!(
        restored.related_record_id.as_deref(),
        Some(replaced.id.as_str())
    );
    assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
    let undone = env.manager.restore(&restored.id).unwrap();
    assert_eq!(undone.status, OperationStatus::Completed);
    assert_eq!(fs::read(&installed.path).unwrap(), official_bytes);
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        replaced.replacement_registry_entries
    );
}

#[test]
fn uninstall_without_backup_has_no_persistent_copy_and_cannot_be_restored() {
    let env = Sandbox::new();
    let installed = env.install();
    let face = font_core::scan::parse_file(&installed.path, FontOrigin::UserInstalled)
        .unwrap()
        .remove(0);
    let removed = env.manager.uninstall_with_backup(&face, false).unwrap();
    assert_eq!(removed.status, OperationStatus::Completed);
    assert!(removed.backup_path.is_none());
    assert!(!env.manager.paths.backups.join(&removed.id).exists());
    assert!(!installed.path.exists());
    assert!(env.backend.entries(InstallScope::User).unwrap().is_empty());
    assert!(removed.message.contains("不可恢复"));
    let error = env.manager.restore(&removed.id).unwrap_err().to_string();
    assert!(error.contains("未保留备份"), "{error}");
}

#[test]
fn no_backup_partial_resource_rollback_keeps_retryable_recovery_copy() {
    let env = Sandbox::new();
    let installed = env.install();
    let face = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    env.backend.gdi_references.store(3, Ordering::SeqCst);
    env.backend.fail_delete.store(true, Ordering::SeqCst);
    *env.backend.load_outcomes.lock().unwrap() = [true, false, true].into();
    assert!(env.manager.uninstall_with_backup(&face, false).is_err());
    let failed = env
        .manager
        .history()
        .unwrap()
        .into_iter()
        .find(|r| r.kind == OperationKind::Uninstall)
        .unwrap();
    assert_eq!(failed.status, OperationStatus::RecoveryRequired);
    assert_eq!(failed.removed_resource_count, 1);
    let quarantine = failed
        .quarantine_path
        .as_ref()
        .expect("failed no-backup rollback must retain recovery bytes");
    assert_eq!(fs::read(quarantine).unwrap(), font_fixture());
    env.backend.fail_delete.store(false, Ordering::SeqCst);
    *env.backend.load_outcomes.lock().unwrap() = [false].into();
    assert!(env.manager.restore(&failed.id).is_err());
    assert!(
        quarantine.exists(),
        "failed repair must retain its recovery source"
    );
    assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 2);
    let repaired = env.manager.restore(&failed.id).unwrap();
    assert_eq!(repaired.status, OperationStatus::Completed);
    assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 3);
    assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
    assert!(!quarantine.exists());
    assert!(env.manager.restore(&failed.id).is_err());
}

#[test]
fn no_backup_uninstall_recovers_validated_quarantine_after_failed_rollback() {
    let env = Sandbox::new();
    let installed = env.install();
    let face = font_core::scan::parse_file(&installed.path, FontOrigin::Folder)
        .unwrap()
        .remove(0);
    env.backend.gdi_references.store(3, Ordering::SeqCst);
    env.backend.fail_cleanup.store(true, Ordering::SeqCst);
    env.backend.fail_rollback_move.store(true, Ordering::SeqCst);
    assert!(env.manager.uninstall_with_backup(&face, false).is_err());
    let failed = env
        .manager
        .history()
        .unwrap()
        .into_iter()
        .find(|r| r.kind == OperationKind::Uninstall)
        .unwrap();
    assert_eq!(failed.status, OperationStatus::RecoveryRequired);
    assert!(failed.backup_path.is_none());
    let quarantine = failed.quarantine_path.as_ref().unwrap();
    assert_eq!(fs::read(quarantine).unwrap(), font_fixture());
    assert!(failed.message.contains("回滚"));
    env.backend.fail_cleanup.store(false, Ordering::SeqCst);
    env.backend
        .fail_rollback_move
        .store(false, Ordering::SeqCst);
    let restored = env.manager.restore(&failed.id).unwrap();
    assert_eq!(restored.status, OperationStatus::Completed);
    assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
    assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 3);
    assert!(!quarantine.exists());
}

#[test]
fn install_uninstall_restore_round_trip_is_isolated() {
    let env = Sandbox::new();
    let installed = env.install();
    assert_eq!(installed.status, OperationStatus::Completed);
    assert_eq!(
        fs::read(installed.backup_path.as_ref().unwrap()).unwrap(),
        font_fixture()
    );
    let manifest: OperationRecord = read_json(
        &env.manager
            .paths
            .backups
            .join(&installed.id)
            .join("manifest.json"),
    )
    .unwrap();
    assert_eq!(manifest.status, OperationStatus::Prepared);
    assert_eq!(manifest.registry_entries, installed.registry_entries);
    let removed = env
        .manager
        .uninstall_checked(&installed.path, &installed.sha256)
        .unwrap();
    assert!(!installed.path.exists());
    assert!(env.backend.entries(InstallScope::User).unwrap().is_empty());
    let restored = env.manager.restore(&removed.id).unwrap();
    assert_eq!(restored.status, OperationStatus::Completed);
    assert_eq!(digest(&fs::read(&restored.path).unwrap()), installed.sha256);
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
    assert_eq!(env.manager.history().unwrap().len(), 3);
}
#[test]
fn installation_and_restore_never_overwrite_conflicting_files() {
    let env = Sandbox::new();
    let installed = env.install();
    assert!(
        env.manager
            .install(&env.source, InstallScope::User)
            .is_err()
    );
    let removed = env
        .manager
        .uninstall_checked(&installed.path, &installed.sha256)
        .unwrap();
    fs::write(&installed.path, b"an existing unrelated file").unwrap();
    assert!(env.manager.restore(&removed.id).is_err());
    assert_eq!(
        fs::read(&installed.path).unwrap(),
        b"an existing unrelated file"
    );
    assert!(env.backend.entries(InstallScope::User).unwrap().is_empty());
}
#[test]
fn registry_name_conflict_prevents_file_creation() {
    let env = Sandbox::new();
    let installed = env.install();
    let second = env.source.with_file_name("second.ttf");
    fs::write(&second, font_fixture()).unwrap();
    assert!(env.manager.install(&second, InstallScope::User).is_err());
    assert!(!env.backend.user.join("second.ttf").exists());
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
}
#[test]
fn protection_and_changed_hash_fail_without_mutations() {
    let env = Sandbox::new();
    let installed = env.install();
    assert!(
        env.manager
            .uninstall_checked(&installed.path, "wrong digest")
            .is_err()
    );
    env.backend.deny_protection.store(true, Ordering::SeqCst);
    assert!(
        env.manager
            .uninstall_checked(&installed.path, &installed.sha256)
            .is_err()
    );
    assert!(installed.path.exists());
    assert_eq!(env.manager.history().unwrap().len(), 1);
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
}
#[test]
fn registry_failure_restores_font_and_keeps_raw_registration() {
    let env = Sandbox::new();
    let installed = env.install();
    env.backend.gdi_references.store(4, Ordering::SeqCst);
    env.backend.fail_delete.store(true, Ordering::SeqCst);
    assert!(
        env.manager
            .uninstall_checked(&installed.path, &installed.sha256)
            .is_err()
    );
    assert_eq!(
        digest(&fs::read(&installed.path).unwrap()),
        installed.sha256
    );
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
    assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 4);
    assert!(
        env.manager
            .history()
            .unwrap()
            .iter()
            .any(|r| r.kind == OperationKind::Uninstall && r.status == OperationStatus::Failed)
    );
}
#[cfg(windows)]
#[test]
fn busy_font_never_loses_registry_state() {
    use std::os::windows::fs::OpenOptionsExt;
    for original_count in [0, 1, 4] {
        let env = Sandbox::new();
        let installed = env.install();
        env.backend
            .gdi_references
            .store(original_count, Ordering::SeqCst);
        let _busy = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&installed.path)
            .unwrap();
        assert!(
            env.manager
                .uninstall_checked(&installed.path, &installed.sha256)
                .is_err()
        );
        assert_eq!(
            env.backend.entries(InstallScope::User).unwrap(),
            installed.registry_entries
        );
        assert!(installed.path.exists());
        assert_eq!(
            env.backend.gdi_references.load(Ordering::SeqCst),
            original_count
        );
    }
}
#[test]
fn failed_gdi_rollback_is_marked_for_recovery() {
    let env = Sandbox::new();
    let installed = env.install();
    env.backend.gdi_references.store(3, Ordering::SeqCst);
    env.backend.fail_delete.store(true, Ordering::SeqCst);
    env.backend.fail_add.store(true, Ordering::SeqCst);
    assert!(
        env.manager
            .uninstall_checked(&installed.path, &installed.sha256)
            .is_err()
    );
    assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 0);
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
    assert_eq!(
        digest(&fs::read(&installed.path).unwrap()),
        installed.sha256
    );
    let failed = env
        .manager
        .history()
        .unwrap()
        .into_iter()
        .find(|r| r.kind == OperationKind::Uninstall)
        .unwrap();
    assert_eq!(failed.status, OperationStatus::RecoveryRequired);
    assert!(failed.message.contains("原移除 3 次"));
}
#[test]
fn a_completed_uninstall_removes_all_gdi_references() {
    let env = Sandbox::new();
    let installed = env.install();
    env.backend.gdi_references.store(4, Ordering::SeqCst);
    env.manager
        .uninstall_checked(&installed.path, &installed.sha256)
        .unwrap();
    assert_eq!(env.backend.gdi_references.load(Ordering::SeqCst), 0);
    assert!(!installed.path.exists());
}
#[test]
fn tampered_journal_cannot_target_an_arbitrary_file() {
    let env = Sandbox::new();
    let mut installed = env.install();
    installed.path = env.source.clone();
    atomic_json(&env.manager.journal_path(&installed.id), &installed).unwrap();
    assert!(env.manager.restore(&installed.id).is_err());
    assert_eq!(fs::read(&env.source).unwrap(), font_fixture());
}
#[test]
fn corrupted_backup_is_not_restored() {
    let env = Sandbox::new();
    let installed = env.install();
    let removed = env
        .manager
        .uninstall_checked(&installed.path, &installed.sha256)
        .unwrap();
    fs::write(removed.backup_path.as_ref().unwrap(), b"corrupt backup").unwrap();
    assert!(env.manager.restore(&removed.id).is_err());
    assert!(!installed.path.exists());
    assert!(env.backend.entries(InstallScope::User).unwrap().is_empty());
}

#[test]
fn partial_install_can_be_undone_even_without_registry_values() {
    let env = Sandbox::new();
    env.backend.fail_add.store(true, Ordering::SeqCst);
    assert!(
        env.manager
            .install(&env.source, InstallScope::User)
            .is_err()
    );
    let interrupted = env.manager.history().unwrap().remove(0);
    assert_eq!(interrupted.status, OperationStatus::RecoveryRequired);
    env.backend.entries.lock().unwrap().clear();
    env.backend.fail_add.store(false, Ordering::SeqCst);
    let undone = env.manager.restore(&interrupted.id).unwrap();
    assert_eq!(undone.kind, OperationKind::Uninstall);
    assert!(!interrupted.path.exists());
    assert!(undone.backup_path.unwrap().exists());
}
#[test]
fn interrupted_uninstall_restores_registration_without_overwriting_font() {
    let env = Sandbox::new();
    let installed = env.install();
    let mut pending = env.manager.record(
        OperationKind::Uninstall,
        installed.scope,
        installed.path.clone(),
        installed.sha256.clone(),
        installed.registry_entries.clone(),
    );
    env.manager.backup(&mut pending, &font_fixture()).unwrap();
    env.manager.persist(&pending).unwrap();
    env.backend.entries.lock().unwrap().clear();
    let restored = env.manager.restore(&pending.id).unwrap();
    assert_eq!(restored.status, OperationStatus::Completed);
    assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
}
#[test]
fn interrupted_uninstall_can_restore_missing_file_with_existing_registry() {
    let env = Sandbox::new();
    let installed = env.install();
    let mut pending = env.manager.record(
        OperationKind::Uninstall,
        installed.scope,
        installed.path.clone(),
        installed.sha256.clone(),
        installed.registry_entries.clone(),
    );
    env.manager.backup(&mut pending, &font_fixture()).unwrap();
    env.manager.persist(&pending).unwrap();
    fs::remove_file(&installed.path).unwrap();
    let restored = env.manager.restore(&pending.id).unwrap();
    assert_eq!(restored.status, OperationStatus::Completed);
    assert_eq!(fs::read(&installed.path).unwrap(), font_fixture());
    assert_eq!(
        env.backend.entries(InstallScope::User).unwrap(),
        installed.registry_entries
    );
}
#[test]
fn a_successful_restore_can_itself_be_undone() {
    let env = Sandbox::new();
    let installed = env.install();
    let removed = env
        .manager
        .uninstall_checked(&installed.path, &installed.sha256)
        .unwrap();
    let restored = env.manager.restore(&removed.id).unwrap();
    let undone = env.manager.restore(&restored.id).unwrap();
    assert_eq!(undone.kind, OperationKind::Uninstall);
    assert!(!installed.path.exists());
}

#[test]
fn partial_font_write_never_commits_and_retry_undo_converges() {
    let env = Sandbox::new();
    let unrelated_temp = env.backend.user.join(".unrelated-install.tmp");
    fs::write(&unrelated_temp, b"must be preserved").unwrap();
    env.backend.fail_partial_write.store(true, Ordering::SeqCst);
    assert!(
        env.manager
            .install(&env.source, InstallScope::User)
            .is_err()
    );
    let failed = env.manager.history().unwrap().remove(0);
    assert_eq!(failed.status, OperationStatus::Failed);
    assert!(
        !failed.path.exists(),
        "a truncated final font must never be visible"
    );
    assert!(
        !env.backend
            .user
            .join(format!(".fontmanager-{}-install.tmp", failed.id))
            .exists()
    );
    assert_eq!(fs::read(&unrelated_temp).unwrap(), b"must be preserved");
    assert!(env.backend.entries(InstallScope::User).unwrap().is_empty());
    assert_eq!(
        fs::read(failed.backup_path.as_ref().unwrap()).unwrap(),
        font_fixture()
    );
    let manifest: OperationRecord = read_json(
        &env.manager
            .paths
            .backups
            .join(&failed.id)
            .join("manifest.json"),
    )
    .unwrap();
    assert_eq!(manifest.sha256, digest(&font_fixture()));
    assert_eq!(manifest.registry_entries, failed.registry_entries);
    // Failed means this transaction already rolled back; retry remains safe.
    assert!(env.manager.restore(&failed.id).is_err());
    env.backend
        .fail_partial_write
        .store(false, Ordering::SeqCst);
    let retried = env.install();
    assert_eq!(retried.status, OperationStatus::Completed);
    let undone = env.manager.restore(&retried.id).unwrap();
    assert_eq!(undone.status, OperationStatus::Completed);
    assert!(!retried.path.exists());
    assert!(env.backend.entries(InstallScope::User).unwrap().is_empty());
}
#[test]
fn atomic_font_commit_keeps_a_conflicting_final_file() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("conflict.ttf");
    fs::write(&path, b"existing target").unwrap();
    let id = Uuid::new_v4().to_string();
    assert!(commit_font_with(&path, &font_fixture(), &id, |f, b| f.write_all(b)).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"existing target");
    assert!(
        !temp
            .path()
            .join(format!(".fontmanager-{id}-install.tmp"))
            .exists()
    );
}
#[test]
fn atomic_font_commit_does_not_remove_a_preexisting_transaction_temp() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("destination.ttf");
    let id = Uuid::new_v4().to_string();
    let occupied_temp = temp.path().join(format!(".fontmanager-{id}-install.tmp"));
    fs::write(&occupied_temp, b"preexisting transaction temp").unwrap();
    assert!(commit_font_with(&path, &font_fixture(), &id, |f, b| f.write_all(b)).is_err());
    assert_eq!(
        fs::read(&occupied_temp).unwrap(),
        b"preexisting transaction temp"
    );
    assert!(!path.exists());
}

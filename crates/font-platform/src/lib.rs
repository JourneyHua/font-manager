//! Windows font operations. Every mutation is restricted to a standard font root.
//! Backups and a durable journal are written before touching an installed font.
use anyhow::{Context, Result, bail, ensure};
use chrono::Utc;
use font_core::{AppPaths, FontFace, FontOrigin};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

#[cfg(windows)]
mod windows;

const MAX_FONT: u64 = 128 * 1024 * 1024;
const MAX_JSON: u64 = 1024 * 1024;
const HELPER_REQUEST_VERSION: u32 = 3;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum InstallScope {
    User,
    Global,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum OperationKind {
    Install,
    Uninstall,
    Replace,
    Restore,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum OperationStatus {
    Prepared,
    Completed,
    Failed,
    RecoveryRequired,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryEntry {
    pub name: String,
    pub value: Vec<u8>,
    pub value_type: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperationRecord {
    pub id: String,
    pub created_at: String,
    pub kind: OperationKind,
    pub scope: InstallScope,
    pub status: OperationStatus,
    pub path: PathBuf,
    pub sha256: String,
    pub backup_path: Option<PathBuf>,
    pub registry_entries: Vec<RegistryEntry>,
    /// Replacement state; absent in journals written by older versions.
    #[serde(default)]
    pub replacement_sha256: Option<String>,
    #[serde(default)]
    pub replacement_registry_entries: Vec<RegistryEntry>,
    /// Temporary original file retained only while rollback is still required.
    #[serde(default)]
    pub quarantine_path: Option<PathBuf>,
    #[serde(default)]
    pub removed_resource_count: u32,
    pub related_record_id: Option<String>,
    pub message: String,
}

trait Backend: Send + Sync {
    fn root(&self, scope: InstallScope) -> Result<PathBuf>;
    fn entries(&self, scope: InstallScope) -> Result<Vec<RegistryEntry>>;
    fn put(&self, scope: InstallScope, value: &RegistryEntry) -> Result<()>;
    fn delete(&self, scope: InstallScope, entry: &RegistryEntry) -> Result<()>;
    fn protect(&self, path: &Path) -> Result<()>;
    fn load(&self, path: &Path) -> Result<()>;
    fn unload(&self, path: &Path) -> Result<u32>;
    fn elevated(&self) -> bool;
    fn persist_record(&self, path: &Path, record: &OperationRecord) -> Result<()> {
        atomic_json(path, record)
    }
    fn elevate(
        &self,
        manager: &FontManager,
        operation: HelperOperation,
        registry_plan: HelperRegistryPlan,
    ) -> Result<OperationRecord> {
        #[cfg(windows)]
        {
            windows::elevate(&manager.paths, operation, registry_plan)
        }
        #[cfg(not(windows))]
        {
            let _ = (manager, operation, registry_plan);
            bail!("提权仅支持 Windows")
        }
    }
    fn move_font(&self, source: &Path, target: &Path) -> Result<()> {
        rename_new(source, target)
    }
    fn remove_font(&self, path: &Path) -> Result<()> {
        ensure_no_reparse(path)?;
        Ok(fs::remove_file(path)?)
    }
    fn validate_install_name(&self, _name: &str, _scope: InstallScope) -> Result<()> {
        Ok(())
    }
    fn commit_font(&self, path: &Path, bytes: &[u8], operation_id: &str) -> Result<()> {
        commit_font_with(path, bytes, operation_id, |file, bytes| {
            file.write_all(bytes)
        })
    }
}

pub struct FontManager {
    paths: AppPaths,
    backend: Arc<dyn Backend>,
    _directories: DirectoryPins,
}

impl FontManager {
    pub fn new(paths: AppPaths) -> Result<Self> {
        ensure_no_reparse(&paths.root)?;
        ensure_no_reparse(&paths.backups)?;
        ensure_no_reparse(&paths.downloads)?;
        let _parents = DirectoryPins::new(&[&paths.root, &paths.backups, &paths.downloads])?;
        paths.ensure()?;
        ensure_no_reparse(&paths.root)?;
        ensure_no_reparse(&paths.backups)?;
        fs::create_dir_all(paths.root.join("operations"))?;
        fs::create_dir_all(paths.root.join("requests"))?;
        let directories = DirectoryPins::new(&[
            &paths.root,
            &paths.backups,
            &paths.root.join("operations"),
            &paths.root.join("requests"),
        ])?;
        #[cfg(windows)]
        {
            Ok(Self {
                paths,
                backend: Arc::new(windows::Native),
                _directories: directories,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = paths;
            bail!("字体安装操作仅支持 Windows 10/11");
        }
    }

    pub fn install(&self, path: &Path, scope: InstallScope) -> Result<OperationRecord> {
        self.install_source(path, None, scope)
    }

    /// Install only the physical bytes shown in an application's confirmed plan.
    /// The checked bytes, rather than a later read of the source, enter the transaction.
    pub fn install_checked(&self, face: &FontFace, scope: InstallScope) -> Result<OperationRecord> {
        validate_scanned_face(face)?;
        self.install_source(&face.path, Some(&face.sha256), scope)
    }

    fn install_source(
        &self,
        path: &Path,
        expected_hash: Option<&str>,
        scope: InstallScope,
    ) -> Result<OperationRecord> {
        let bytes = font_bytes(path)?;
        ensure!(
            expected_hash.is_none_or(|expected| expected.eq_ignore_ascii_case(&digest(&bytes))),
            "安装字体已变化，请重新生成确认清单"
        );
        let name = filename(path)?;
        self.backend.validate_install_name(&name, scope)?;
        if scope == InstallScope::Global && !self.backend.elevated() {
            return self.elevate(HelperOperation::Install {
                source: path.to_path_buf(),
                sha256: digest(&bytes),
            });
        }
        self.install_bytes(&name, &bytes, scope)
    }

    fn install_bytes(
        &self,
        name: &str,
        bytes: &[u8],
        scope: InstallScope,
    ) -> Result<OperationRecord> {
        filename(Path::new(name))?;
        validate_font(bytes)?;
        self.backend.validate_install_name(name, scope)?;
        let _operation = OperationLock::acquire()?;
        let root = self.backend.root(scope)?;
        ensure_no_reparse(&root)?;
        let _parents = DirectoryPins::new(&[&root])?;
        fs::create_dir_all(&root)?;
        let _font_root = DirectoryPins::new(&[&root])?;
        ensure_no_reparse(&root)?;
        let target = root.join(name);
        ensure!(
            !target.exists(),
            "存在同名字体，未覆盖：{}",
            target.display()
        );
        let entries = font_registry_entries(bytes, name, &target, scope)?;
        self.ensure_registry_free(scope, &entries)?;
        let mut record = self.record(
            OperationKind::Install,
            scope,
            target,
            digest(bytes),
            entries,
        );
        self.backup(&mut record, bytes)?;
        self.persist(&record)?;
        self.write_install(record, bytes)
    }

    /// Replace an installed physical font, retaining its path and original scope.
    /// The application must obtain explicit user confirmation before calling.
    pub fn replace(&self, installed: &FontFace, replacement: &FontFace) -> Result<OperationRecord> {
        validate_scanned_face(installed)?;
        validate_scanned_face(replacement)?;
        let bytes = font_bytes(&replacement.path)?;
        ensure!(
            digest(&bytes) == replacement.sha256,
            "替换字体已变化，请重新扫描"
        );
        let (target, scope) = self.installed_file(&installed.path)?;
        self.backend.protect(&target)?;
        self.backend
            .validate_install_name(&filename(&target)?, scope)?;
        if scope == InstallScope::Global && !self.backend.elevated() {
            return self.elevate(HelperOperation::Replace {
                name: filename(&target)?,
                sha256: installed.sha256.clone(),
                source: replacement.path.clone(),
                replacement_sha256: digest(&bytes),
            });
        }
        self.replace_checked(&target, &installed.sha256, &bytes)
    }

    fn replace_checked(
        &self,
        path: &Path,
        expected_hash: &str,
        bytes: &[u8],
    ) -> Result<OperationRecord> {
        self.replace_bytes(path, expected_hash, bytes, None)
    }

    fn replace_bytes(
        &self,
        path: &Path,
        expected_hash: &str,
        bytes: &[u8],
        wanted_entries: Option<Vec<RegistryEntry>>,
    ) -> Result<OperationRecord> {
        validate_font(bytes)?;
        let (path, scope) = self.installed_file(path)?;
        let old = font_bytes(&path)?;
        ensure!(
            digest(&old) == expected_hash,
            "已安装字体已变化，请重新扫描"
        );
        ensure!(
            digest(bytes) != expected_hash,
            "替换字体与已安装字体内容相同"
        );
        self.backend.protect(&path)?;
        let name = filename(&path)?;
        self.backend.validate_install_name(&name, scope)?;
        // Elevation is added below through the same bounded replacement engine.
        ensure!(
            scope != InstallScope::Global || self.backend.elevated(),
            "全局替换需要本次管理员授权"
        );
        let _operation = OperationLock::acquire()?;
        let _font_root = DirectoryPins::new(&[path.parent().context("无字体目录")?])?;
        ensure!(
            digest(&font_bytes(&path)?) == expected_hash,
            "已安装字体在操作前变化"
        );
        self.backend.protect(&path)?;
        let existing = self.backend.entries(scope)?;
        let old_entries: Vec<_> = existing
            .iter()
            .filter(|e| registry_targets(e, &path, scope))
            .cloned()
            .collect();
        ensure!(
            wanted_entries.is_some() || !old_entries.is_empty(),
            "字体没有可验证的注册表记录，拒绝替换"
        );
        let new_entries = match wanted_entries {
            Some(entries) => entries,
            None => font_registry_entries(bytes, &name, &path, scope)?,
        };
        ensure!(
            !new_entries.is_empty()
                && new_entries
                    .iter()
                    .all(|e| registry_targets(e, &path, scope)),
            "替换注册表内容无效"
        );
        for entry in &new_entries {
            ensure!(
                !existing
                    .iter()
                    .any(|e| e.name.eq_ignore_ascii_case(&entry.name) && !old_entries.contains(e)),
                "替换字体注册表名称被其他字体占用，未覆盖：{}",
                entry.name
            );
        }
        let mut record = self.record(
            OperationKind::Replace,
            scope,
            path.clone(),
            expected_hash.into(),
            old_entries,
        );
        record.replacement_sha256 = Some(digest(bytes));
        record.replacement_registry_entries = new_entries;
        self.backup(&mut record, &old)?;
        let quarantine = path
            .parent()
            .context("无字体目录")?
            .join(format!(".fontmanager-{}.tmp", record.id));
        record.quarantine_path = Some(quarantine.clone());
        self.persist(&record)?;
        let mut moved = false;
        let mut committed = false;
        let mut new_loaded = false;
        let result = (|| -> Result<()> {
            record.removed_resource_count = self.backend.unload(&path)?;
            self.persist(&record)?;
            self.backend.move_font(&path, &quarantine)?;
            moved = true;
            ensure!(
                digest(&read_bounded(&quarantine, MAX_FONT)?) == record.sha256,
                "字体在替换期间变化"
            );
            self.backend.commit_font(&path, bytes, &record.id)?;
            committed = true;
            for entry in &record.registry_entries {
                self.backend.delete(scope, entry)?;
            }
            for entry in &record.replacement_registry_entries {
                self.backend.put(scope, entry)?;
            }
            self.backend.load(&path)?;
            new_loaded = true;
            // Quarantine cleanup is part of the transaction, never a false success.
            self.backend.remove_font(&quarantine)?;
            moved = false;
            record.quarantine_path = None;
            record.status = OperationStatus::Completed;
            record.message = "已替换；原字体已按原作用域备份，可从历史恢复".into();
            self.persist(&record)
        })();
        if let Err(error) = result {
            let removed_count = record.removed_resource_count;
            let rollback =
                self.rollback_replacement(&mut record, moved, committed, new_loaded, &old);
            record.status = if rollback.is_empty() {
                OperationStatus::Failed
            } else {
                OperationStatus::RecoveryRequired
            };
            record.message = format!(
                "替换失败，原字体回滚{}；原移除 {} 次：{error:#}{}",
                if rollback.is_empty() {
                    "完成"
                } else {
                    "未完成，备份可恢复"
                },
                removed_count,
                if rollback.is_empty() {
                    String::new()
                } else {
                    format!("；回滚错误：{}", rollback.join("；"))
                }
            );
            if !quarantine.exists() {
                record.quarantine_path = None;
            }
            self.persist(&record)?;
            bail!("{}", record.message);
        }
        Ok(record)
    }

    fn rollback_replacement(
        &self,
        record: &mut OperationRecord,
        moved: bool,
        committed: bool,
        new_loaded: bool,
        original_bytes: &[u8],
    ) -> Vec<String> {
        let mut errors = Vec::new();
        if new_loaded && let Err(e) = self.backend.unload(&record.path) {
            errors.push(format!("移除新字体资源：{e:#}"));
        }
        // Remove only values owned by this transaction, preserving unrelated state.
        if committed {
            match self.backend.entries(record.scope) {
                Ok(existing) => {
                    for entry in &record.replacement_registry_entries {
                        if existing.contains(entry)
                            && !record.registry_entries.contains(entry)
                            && let Err(e) = self.backend.delete(record.scope, entry)
                        {
                            errors.push(format!("撤回新注册表：{e:#}"));
                        }
                    }
                }
                Err(e) => errors.push(format!("读取回滚注册表：{e:#}")),
            }
            match read_bounded(&record.path, MAX_FONT) {
                Ok(bytes)
                    if record.replacement_sha256.as_deref() == Some(digest(&bytes).as_str()) =>
                {
                    if let Err(e) = self.backend.remove_font(&record.path) {
                        errors.push(format!("移除新字体文件：{e:#}"));
                    }
                }
                Ok(_) => errors.push("目标文件变化，拒绝覆盖".into()),
                Err(e) => errors.push(format!("检查新字体文件：{e:#}")),
            }
        }
        if moved
            && let Some(quarantine) = &record.quarantine_path
            && let Err(e) = self.backend.move_font(quarantine, &record.path)
        {
            errors.push(format!("恢复原字体文件：{e:#}"));
        }
        if !moved && !record.path.exists() {
            if digest(original_bytes) == record.sha256 {
                if let Err(e) = self
                    .backend
                    .commit_font(&record.path, original_bytes, &record.id)
                {
                    errors.push(format!("重建原字体文件：{e:#}"));
                    // No-backup uninstall still needs a durable recovery source
                    // when an in-memory rollback cannot commit the original.
                    if let Some(parent) = record.path.parent() {
                        let emergency = parent.join(format!(".fontmanager-{}.tmp", record.id));
                        match write_new(&emergency, original_bytes) {
                            Ok(()) => record.quarantine_path = Some(emergency),
                            Err(e) => errors.push(format!("保存紧急隔离副本：{e:#}")),
                        }
                    }
                }
            } else {
                errors.push("原字体回滚字节摘要不符".into());
            }
        }
        for entry in &record.registry_entries {
            if let Err(e) = self.backend.put(record.scope, entry) {
                errors.push(format!("恢复原注册表：{e:#}"));
            }
        }
        if let Err(e) = self.restore_resources(record) {
            errors.push(format!("恢复原字体资源：{e:#}"));
        }
        if !errors.is_empty()
            && record.backup_path.is_none()
            && let Some(parent) = record.path.parent()
        {
            let quarantine = parent.join(format!(".fontmanager-{}.tmp", record.id));
            if !quarantine.exists()
                && let Err(e) = write_new(&quarantine, original_bytes)
            {
                errors.push(format!("保留回滚隔离文件：{e:#}"));
            }
            if quarantine.exists() {
                record.quarantine_path = Some(quarantine);
            }
        }
        errors
    }

    /// A conservative read-only check for UI affordances; errors are reasons.
    pub fn protection(&self, face: &FontFace) -> Result<Option<String>> {
        let result = (|| -> Result<()> {
            let (path, _) = self.installed_file(&face.path)?;
            self.backend.protect(&path)
        })();
        Ok(result.err().map(|e| format!("{e:#}")))
    }

    /// Resolve the actual standard-directory scope without modifying fonts.
    pub fn installed_scope(&self, face: &FontFace) -> Result<InstallScope> {
        self.installed_file(&face.path).map(|(_, scope)| scope)
    }

    /// Read-only batch preflight. The transaction repeats all of these checks.
    pub fn preflight_uninstall(&self, face: &FontFace) -> Result<InstallScope> {
        let (path, scope) = self.installed_file(&face.path)?;
        ensure!(
            digest(&font_bytes(&path)?).eq_ignore_ascii_case(&face.sha256),
            "字体已发生变化，请重新扫描后操作"
        );
        self.backend.protect(&path)?;
        ensure!(
            self.backend
                .entries(scope)?
                .iter()
                .any(|entry| registry_targets(entry, &path, scope)),
            "字体没有可验证的注册表记录，拒绝删除"
        );
        Ok(scope)
    }

    /// Report target-file and registry collisions before a confirmation is shown.
    pub fn preflight_install(&self, face: &FontFace, scope: InstallScope) -> Result<()> {
        let bytes = font_bytes(&face.path)?;
        ensure!(
            digest(&bytes).eq_ignore_ascii_case(&face.sha256),
            "安装字体已变化，请重新生成确认清单"
        );
        let name = filename(&face.path)?;
        self.backend.validate_install_name(&name, scope)?;
        let root = self.backend.root(scope)?;
        ensure_no_reparse(&root)?;
        let target = root.join(&name);
        ensure!(
            !target.exists(),
            "存在同名字体，未覆盖：{}",
            target.display()
        );
        self.ensure_registry_free(
            scope,
            &font_registry_entries(&bytes, &name, &target, scope)?,
        )
    }

    pub fn uninstall(&self, face: &FontFace) -> Result<OperationRecord> {
        self.uninstall_with_backup(face, true)
    }

    /// Remove one physical font file. Disabling backup applies only to this call.
    pub fn uninstall_with_backup(
        &self,
        face: &FontFace,
        keep_backup: bool,
    ) -> Result<OperationRecord> {
        self.uninstall_inner(&face.path, &face.sha256, false, keep_backup)
    }

    #[cfg(test)]
    fn uninstall_checked(&self, path: &Path, expected_hash: &str) -> Result<OperationRecord> {
        self.uninstall_inner(path, expected_hash, false, true)
    }

    fn uninstall_inner(
        &self,
        path: &Path,
        expected_hash: &str,
        allow_unregistered: bool,
        keep_backup: bool,
    ) -> Result<OperationRecord> {
        let (path, scope) = self.installed_file(path)?;
        let bytes = font_bytes(&path)?;
        ensure!(
            digest(&bytes).eq_ignore_ascii_case(expected_hash),
            "字体已发生变化，请重新扫描后操作"
        );
        self.backend.protect(&path)?;
        if scope == InstallScope::Global && !self.backend.elevated() {
            return self.elevate(HelperOperation::Uninstall {
                name: filename(&path)?,
                sha256: digest(&bytes),
                keep_backup,
            });
        }
        let _operation = OperationLock::acquire()?;
        let _font_root = DirectoryPins::new(&[path.parent().context("无字体目录")?])?;
        ensure!(
            digest(&font_bytes(&path)?) == digest(&bytes),
            "字体已发生变化"
        );
        self.backend.protect(&path)?;
        let entries: Vec<_> = self
            .backend
            .entries(scope)?
            .into_iter()
            .filter(|entry| registry_targets(entry, &path, scope))
            .collect();
        ensure!(
            allow_unregistered || !entries.is_empty(),
            "字体没有可验证的注册表记录，拒绝删除"
        );
        let mut record = self.record(
            OperationKind::Uninstall,
            scope,
            path.clone(),
            digest(&bytes),
            entries,
        );
        if keep_backup {
            self.backup(&mut record, &bytes)?;
        } else {
            record.message = "准备卸载；本次不保留备份".into();
        }
        let quarantine = path
            .parent()
            .context("无字体目录")?
            .join(format!(".fontmanager-{}.tmp", record.id));
        record.quarantine_path = Some(quarantine.clone());
        self.persist(&record)?;
        let mut moved = false;
        let result = (|| -> Result<()> {
            record.removed_resource_count = self.backend.unload(&path)?;
            self.persist(&record)?;
            self.backend.move_font(&path, &quarantine)?;
            moved = true;
            ensure!(
                digest(&read_bounded(&quarantine, MAX_FONT)?) == record.sha256,
                "字体在操作期间变化，已停止卸载"
            );
            for entry in &record.registry_entries {
                self.backend.delete(scope, entry)?;
            }
            self.backend.remove_font(&quarantine)?;
            moved = false;
            record.quarantine_path = None;
            record.status = OperationStatus::Completed;
            record.message = if keep_backup {
                "已卸载；可从历史恢复".into()
            } else {
                "已卸载；本次未保留备份，不可恢复".into()
            };
            self.persist(&record)
        })();
        if let Err(error) = result {
            let removed_count = record.removed_resource_count;
            let rollback = self.rollback_replacement(&mut record, moved, false, false, &bytes);
            record.status = if rollback.is_empty() {
                OperationStatus::Failed
            } else {
                OperationStatus::RecoveryRequired
            };
            record.message = format!(
                "卸载失败；原字体回滚{}（原移除 {} 次）：{error:#}{}",
                if rollback.is_empty() {
                    "完成"
                } else {
                    "未完成，需恢复"
                },
                removed_count,
                if rollback.is_empty() {
                    String::new()
                } else {
                    format!("；回滚错误：{}", rollback.join("；"))
                }
            );
            if !quarantine.exists() {
                record.quarantine_path = None;
            }
            self.persist(&record)?;
            bail!("{}", record.message);
        }
        Ok(record)
    }

    fn restore_resources(&self, record: &mut OperationRecord) -> Result<()> {
        let removed_count = record.removed_resource_count;
        ensure!(removed_count <= 65_536, "字体资源恢复次数超出安全限制");
        if removed_count == 0 {
            return Ok(());
        }
        ensure!(
            digest(&read_bounded(&record.path, MAX_FONT)?) == record.sha256,
            "字体已变化，拒绝向 GDI 重新加载不同文件"
        );
        let mut restored = 0;
        for _ in 0..removed_count {
            if self.backend.load(&record.path).is_ok() {
                restored += 1;
                record.removed_resource_count -= 1;
            }
        }
        ensure!(
            restored == removed_count,
            "字体资源恢复不完整：已恢复 {restored}/{removed_count} 次；完整备份保留"
        );
        Ok(())
    }

    pub fn restore(&self, record_id: &str) -> Result<OperationRecord> {
        valid_id(record_id)?;
        let original: OperationRecord = read_json(&self.journal_path(record_id))?;
        ensure!(original.id == record_id, "操作记录标识不符");
        self.restore_record(original)
    }

    /// Restore only the exact history snapshot that the user confirmed.
    pub fn restore_confirmed(&self, approved: &OperationRecord) -> Result<OperationRecord> {
        valid_id(&approved.id)?;
        let current: OperationRecord = read_json(&self.journal_path(&approved.id))?;
        ensure!(
            current.id == approved.id
                && operation_record_digest(&current)? == operation_record_digest(approved)?,
            "操作记录在确认后已变化，请重新核对"
        );
        self.restore_record(approved.clone())
    }

    fn restore_record(&self, mut original: OperationRecord) -> Result<OperationRecord> {
        valid_id(&original.id)?;
        ensure!(
            original.status != OperationStatus::Failed,
            "此操作已安全回滚，无需恢复"
        );
        ensure!(
            original.backup_path.is_some()
                || (original.status != OperationStatus::Completed
                    && original.kind == OperationKind::Uninstall
                    && original.quarantine_path.is_some()),
            "此操作未保留备份，不可恢复"
        );
        if original.scope == InstallScope::Global && !self.backend.elevated() {
            return self.elevate(HelperOperation::Restore {
                record: Box::new(original),
            });
        }
        let record_id = original.id.clone();
        let _operation = OperationLock::acquire()?;
        let current: OperationRecord = read_json(&self.journal_path(&record_id))?;
        ensure!(
            current.id == record_id
                && operation_record_digest(&current)? == operation_record_digest(&original)?,
            "操作记录在确认后已变化，请重新核对"
        );
        self.reconcile_recovery_progress(&mut original)?;
        ensure!(
            original.status != OperationStatus::Failed,
            "此操作已安全回滚，无需恢复"
        );
        let root = self.backend.root(original.scope)?;
        let target = root.join(filename(&original.path)?);
        ensure!(
            font_path_matches_target(&target, &original.path),
            "记录目标不在标准字体目录"
        );
        let _font_root = DirectoryPins::new(&[&root])?;
        self.backend
            .validate_install_name(&filename(&target)?, original.scope)?;
        if original.backup_path.is_none() {
            return self.recover_uninstall_quarantine(&original, &target);
        }
        let backup = self.paths.backups.join(record_id).join("font.bin");
        ensure!(
            original
                .backup_path
                .as_ref()
                .is_some_and(|p| same_path(p, &backup)),
            "备份路径不符"
        );
        let _backup_dir = DirectoryPins::new(&[backup.parent().context("备份目录无效")?])?;
        let bytes = read_bounded(&backup, MAX_FONT)?;
        validate_font(&bytes)?;
        ensure!(digest(&bytes) == original.sha256, "备份摘要不符，拒绝恢复");
        ensure!(
            original
                .registry_entries
                .iter()
                .all(|e| registry_targets(e, &target, original.scope)),
            "备份注册表内容不指向目标字体"
        );
        if original.kind == OperationKind::Replace {
            let replacement_hash = original
                .replacement_sha256
                .as_deref()
                .context("替换记录缺少新字体摘要")?;
            ensure!(
                !original.replacement_registry_entries.is_empty()
                    && original
                        .replacement_registry_entries
                        .iter()
                        .all(|e| registry_targets(e, &target, original.scope)),
                "替换记录的新注册表状态无效"
            );
            if original.status != OperationStatus::Completed {
                return self.recover_original(&original, &target, &bytes);
            }
            let existing: Vec<_> = self
                .backend
                .entries(original.scope)?
                .into_iter()
                .filter(|e| registry_targets(e, &target, original.scope))
                .collect();
            ensure!(
                existing.len() == original.replacement_registry_entries.len()
                    && existing
                        .iter()
                        .all(|e| original.replacement_registry_entries.contains(e)),
                "替换后的注册表已变化，拒绝覆盖"
            );
            let mut record = self.replace_bytes(
                &target,
                replacement_hash,
                &bytes,
                Some(original.registry_entries.clone()),
            )?;
            record.related_record_id = Some(original.id);
            record.message = "已恢复替换前字体；本次恢复可从历史撤回".into();
            self.persist(&record)?;
            return Ok(record);
        }
        if matches!(
            original.kind,
            OperationKind::Install | OperationKind::Restore
        ) {
            // The durable backup and exact digest authorize cleaning up even an
            // interrupted install which has not created a registry value yet.
            let mut record = self.uninstall_inner(&target, &original.sha256, true, true)?;
            record.related_record_id = Some(original.id);
            self.persist(&record)?;
            return Ok(record);
        }
        ensure!(
            !original.registry_entries.is_empty(),
            "备份未包含注册表状态"
        );
        let recovering = original.status != OperationStatus::Completed;
        if recovering {
            return self.recover_original(&original, &target, &bytes);
        }
        let existing_file = target.exists();
        if existing_file {
            ensure!(recovering, "恢复位置已有同名字体，未覆盖");
            self.backend.protect(&target)?;
            ensure!(
                digest(&font_bytes(&target)?) == original.sha256,
                "恢复位置已有不同内容的字体，未覆盖"
            );
        }
        let existing = self.backend.entries(original.scope)?;
        for wanted in &original.registry_entries {
            valid_registry_name(&wanted.name)?;
            if let Some(found) = existing
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(&wanted.name))
            {
                ensure!(
                    recovering && found == wanted,
                    "恢复注册表位置已占用，未覆盖"
                );
            }
        }
        let mut record = self.record(
            OperationKind::Restore,
            original.scope,
            target,
            original.sha256.clone(),
            original.registry_entries.clone(),
        );
        record.related_record_id = Some(original.id);
        self.backup(&mut record, &bytes)?;
        self.persist(&record)?;
        self.write_install_file(record, &bytes, existing_file)
    }

    fn recover_original(
        &self,
        original: &OperationRecord,
        target: &Path,
        bytes: &[u8],
    ) -> Result<OperationRecord> {
        let replacement_hash = original.replacement_sha256.as_deref();
        ensure!(
            original.kind != OperationKind::Replace || replacement_hash.is_some(),
            "替换记录缺少摘要"
        );
        let existing = self.backend.entries(original.scope)?;
        for entry in &existing {
            let has_name = original
                .registry_entries
                .iter()
                .chain(&original.replacement_registry_entries)
                .any(|e| e.name.eq_ignore_ascii_case(&entry.name));
            ensure!(
                !(has_name || registry_targets(entry, target, original.scope))
                    || original.registry_entries.contains(entry)
                    || original.replacement_registry_entries.contains(entry),
                "恢复注册表已被外部修改，未覆盖"
            );
        }
        let quarantine = target
            .parent()
            .context("无字体目录")?
            .join(format!(".fontmanager-{}.tmp", original.id));
        if let Some(saved) = &original.quarantine_path {
            ensure!(
                font_path_matches_target(saved, &quarantine),
                "隔离文件路径不符"
            );
            if saved.exists() {
                ensure!(
                    digest(&read_bounded(saved, MAX_FONT)?) == original.sha256,
                    "隔离字体摘要不符"
                );
            }
        }
        let mut replacement_present = false;
        if target.exists() {
            self.backend.protect(target)?;
            let current_hash = digest(&font_bytes(target)?);
            replacement_present = replacement_hash == Some(current_hash.as_str());
            ensure!(
                replacement_present || current_hash == original.sha256,
                "恢复位置已有不同字体，未覆盖"
            );
        }
        let mut record = self.record(
            OperationKind::Restore,
            original.scope,
            target.to_path_buf(),
            original.sha256.clone(),
            original.registry_entries.clone(),
        );
        record.related_record_id = Some(original.id.clone());
        record.removed_resource_count = original.removed_resource_count;
        self.backup(&mut record, bytes)?;
        self.persist(&record)?;
        let result = (|| -> Result<()> {
            if replacement_present {
                self.backend.unload(target)?;
                self.backend.remove_font(target)?;
            }
            if !target.exists() {
                self.backend.commit_font(target, bytes, &record.id)?;
            }
            self.backend.protect(target)?;
            for entry in &original.replacement_registry_entries {
                if existing.contains(entry) && !original.registry_entries.contains(entry) {
                    self.backend.delete(original.scope, entry)?;
                }
            }
            for entry in &record.registry_entries {
                self.backend.put(record.scope, entry)?;
            }
            self.restore_resources(&mut record)?;
            if original.quarantine_path.is_some() && quarantine.exists() {
                self.backend.remove_font(&quarantine)?;
            }
            Ok(())
        })();
        record.status = if result.is_ok() {
            OperationStatus::Completed
        } else {
            OperationStatus::RecoveryRequired
        };
        record.message = match &result {
            Ok(()) => "已修复未完成操作，恢复原字体与注册表".into(),
            Err(e) => format!("字体恢复未完成，完整备份保留：{e:#}"),
        };
        self.persist_repair(original, &record)?;
        result?;
        Ok(record)
    }

    fn recover_uninstall_quarantine(
        &self,
        original: &OperationRecord,
        target: &Path,
    ) -> Result<OperationRecord> {
        ensure!(
            original.kind == OperationKind::Uninstall
                && original.status != OperationStatus::Completed,
            "成功的免备份卸载不可恢复"
        );
        let quarantine = target
            .parent()
            .context("无字体目录")?
            .join(format!(".fontmanager-{}.tmp", original.id));
        ensure!(
            original
                .quarantine_path
                .as_ref()
                .is_some_and(|p| font_path_matches_target(p, &quarantine)),
            "隔离文件路径不符"
        );
        let bytes = read_bounded(&quarantine, MAX_FONT)?;
        validate_font(&bytes)?;
        ensure!(
            digest(&bytes) == original.sha256,
            "隔离字体摘要不符，拒绝恢复"
        );
        if target.exists() {
            self.backend.protect(target)?;
            ensure!(
                digest(&font_bytes(target)?) == original.sha256,
                "恢复位置已有不同字体，未覆盖"
            );
        }
        ensure!(
            !original.registry_entries.is_empty()
                && original.registry_entries.iter().all(|e| registry_targets(
                    e,
                    target,
                    original.scope
                )),
            "隔离记录注册表无效"
        );
        let existing = self.backend.entries(original.scope)?;
        for wanted in &original.registry_entries {
            ensure!(
                !existing
                    .iter()
                    .any(|e| e.name.eq_ignore_ascii_case(&wanted.name) && e != wanted),
                "恢复注册表位置已占用，未覆盖"
            );
        }
        let mut record = self.record(
            OperationKind::Restore,
            original.scope,
            target.to_path_buf(),
            original.sha256.clone(),
            original.registry_entries.clone(),
        );
        record.related_record_id = Some(original.id.clone());
        record.removed_resource_count = original.removed_resource_count;
        self.persist(&record)?;
        let result = (|| -> Result<()> {
            if !target.exists() {
                self.backend.commit_font(target, &bytes, &record.id)?;
            }
            self.backend.protect(target)?;
            for entry in &record.registry_entries {
                self.backend.put(record.scope, entry)?;
            }
            self.restore_resources(&mut record)?;
            self.backend.remove_font(&quarantine)?;
            Ok(())
        })();
        record.status = if result.is_ok() {
            OperationStatus::Completed
        } else {
            OperationStatus::RecoveryRequired
        };
        record.message = match &result {
            Ok(()) => "已从受校验隔离文件恢复未完成卸载".into(),
            Err(e) => format!("隔离恢复未完成：{e:#}"),
        };
        self.persist_repair(original, &record)?;
        result?;
        Ok(record)
    }

    fn reconcile_recovery_progress(&self, original: &mut OperationRecord) -> Result<()> {
        if original.status == OperationStatus::Completed
            || !matches!(
                original.kind,
                OperationKind::Replace | OperationKind::Uninstall
            )
        {
            return Ok(());
        }
        // A repair journal is saved before updating its source journal. If the
        // latter write failed, adopt only a matching repair's lower deficit.
        let repairs: Vec<_> = self
            .history()?
            .into_iter()
            .filter(|repair| {
                repair.kind == OperationKind::Restore
                    && repair.related_record_id.as_deref() == Some(original.id.as_str())
                    && repair.scope == original.scope
                    && font_path_matches_target(&repair.path, &original.path)
                    && repair.sha256 == original.sha256
                    && repair.registry_entries == original.registry_entries
                    && repair.backup_path.is_some() == original.backup_path.is_some()
                    && repair.removed_resource_count <= original.removed_resource_count
            })
            .collect();
        ensure!(
            !repairs
                .first()
                .is_some_and(|repair| repair.status == OperationStatus::Prepared),
            "恢复进度未确认，拒绝自动重复加载；备份或隔离文件已保留，请核查字体资源状态"
        );
        let repair = repairs
            .into_iter()
            .filter(|repair| {
                matches!(
                    repair.status,
                    OperationStatus::Completed | OperationStatus::RecoveryRequired
                )
            })
            .min_by_key(|repair| {
                (
                    repair.removed_resource_count,
                    repair.status != OperationStatus::Completed,
                )
            });
        if let Some(repair) = repair {
            self.persist_recovery_progress(original, &repair)?;
            *original = read_json(&self.journal_path(&original.id))?;
        }
        Ok(())
    }

    fn persist_repair(&self, original: &OperationRecord, repair: &OperationRecord) -> Result<()> {
        // Try both writes: either durable copy prevents replaying successful
        // resource loads when the other journal is temporarily unavailable.
        let repair_result = self.persist(repair);
        let original_result = self.persist_recovery_progress(original, repair);
        match (repair_result, original_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(repair_error), Err(original_error)) => bail!(
                "恢复进度未确认，两份日志均未提交，已停止自动重试：{repair_error:#}；{original_error:#}"
            ),
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }

    fn persist_recovery_progress(
        &self,
        original: &OperationRecord,
        repair: &OperationRecord,
    ) -> Result<()> {
        let mut original = original.clone();
        original.removed_resource_count = repair.removed_resource_count;
        if original
            .quarantine_path
            .as_ref()
            .is_some_and(|p| !p.exists())
        {
            original.quarantine_path = None;
        }
        original.status = if repair.status == OperationStatus::Completed {
            OperationStatus::Failed
        } else {
            OperationStatus::RecoveryRequired
        };
        original.message = format!("{}；恢复操作 {}", repair.message, repair.id);
        self.persist(&original)
    }

    pub fn history(&self) -> Result<Vec<OperationRecord>> {
        let dir = self.paths.root.join("operations");
        ensure_no_reparse(&dir)?;
        let mut records = Vec::new();
        for item in fs::read_dir(dir)? {
            let path = item?.path();
            if path.extension().and_then(|p| p.to_str()) == Some("json") {
                ensure_no_reparse(&path)?;
                let record: OperationRecord = read_json(&path)?;
                valid_id(&record.id)?;
                records.push(record);
            }
        }
        records.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(records)
    }

    fn write_install(&self, record: OperationRecord, bytes: &[u8]) -> Result<OperationRecord> {
        self.write_install_file(record, bytes, false)
    }
    fn write_install_file(
        &self,
        mut record: OperationRecord,
        bytes: &[u8],
        existing: bool,
    ) -> Result<OperationRecord> {
        let mut committed = existing;
        let result = (|| -> Result<()> {
            if existing {
                ensure!(
                    digest(&font_bytes(&record.path)?) == record.sha256,
                    "恢复目标已变化，未覆盖"
                );
            } else {
                self.backend.commit_font(&record.path, bytes, &record.id)?;
                committed = true;
            }
            // Do not delete registry entries on a failed install: a busy file must
            // retain every successful registration. The journal exposes repair.
            for entry in &record.registry_entries {
                self.backend.put(record.scope, entry)?;
            }
            self.backend.load(&record.path)?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                record.status = OperationStatus::Completed;
                record.message = "已安装；可从历史撤回".into();
                self.persist(&record)?;
                Ok(record)
            }
            Err(error) => {
                record.status = if committed {
                    OperationStatus::RecoveryRequired
                } else {
                    OperationStatus::Failed
                };
                record.message = if committed {
                    format!("操作未完整完成，已保留文件、注册表状态及备份：{error}")
                } else {
                    format!("字体写入未提交，最终文件和注册表均未改动，完整备份已保留：{error}")
                };
                self.persist(&record)?;
                bail!("{}", record.message)
            }
        }
    }

    fn ensure_registry_free(&self, scope: InstallScope, wanted: &[RegistryEntry]) -> Result<()> {
        let existing = self.backend.entries(scope)?;
        for value in wanted {
            valid_registry_name(&value.name)?;
            ensure!(
                !existing
                    .iter()
                    .any(|v| v.name.eq_ignore_ascii_case(&value.name)),
                "存在同名字体注册表项，未覆盖：{}",
                value.name
            );
        }
        Ok(())
    }
    fn installed_file(&self, path: &Path) -> Result<(PathBuf, InstallScope)> {
        ensure_no_reparse(path)?;
        let canonical = path.canonicalize()?;
        for scope in [InstallScope::User, InstallScope::Global] {
            let root = self.backend.root(scope)?;
            if root.exists()
                && canonical
                    .parent()
                    .is_some_and(|p| same_path(p, &root.canonicalize().unwrap_or(root.clone())))
            {
                filename(&canonical)?;
                return Ok((canonical, scope));
            }
        }
        bail!("只允许操作标准用户或 Windows 字体目录中的直接文件")
    }
    fn record(
        &self,
        kind: OperationKind,
        scope: InstallScope,
        path: PathBuf,
        sha256: String,
        registry_entries: Vec<RegistryEntry>,
    ) -> OperationRecord {
        OperationRecord {
            id: Uuid::new_v4().to_string(),
            created_at: Utc::now().to_rfc3339(),
            kind,
            scope,
            status: OperationStatus::Prepared,
            path,
            sha256,
            backup_path: None,
            registry_entries,
            replacement_sha256: None,
            replacement_registry_entries: Vec::new(),
            quarantine_path: None,
            removed_resource_count: 0,
            related_record_id: None,
            message: "已备份，准备操作".into(),
        }
    }
    fn backup(&self, record: &mut OperationRecord, bytes: &[u8]) -> Result<()> {
        ensure_no_reparse(&self.paths.backups)?;
        let dir = self.paths.backups.join(&record.id);
        fs::create_dir(&dir)?;
        let file = dir.join("font.bin");
        write_new(&file, bytes)?;
        ensure!(
            digest(&read_bounded(&file, MAX_FONT)?) == record.sha256,
            "备份校验失败"
        );
        record.backup_path = Some(file);
        atomic_json(&dir.join("manifest.json"), record)?;
        Ok(())
    }
    fn persist(&self, record: &OperationRecord) -> Result<()> {
        self.backend
            .persist_record(&self.journal_path(&record.id), record)
    }
    fn journal_path(&self, id: &str) -> PathBuf {
        self.paths
            .root
            .join("operations")
            .join(format!("{id}.json"))
    }
    fn elevate(&self, operation: HelperOperation) -> Result<OperationRecord> {
        let plan = helper_registry_plan(self, None, &operation)?;
        self.backend.elevate(self, operation, plan)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HelperRequest {
    version: u32,
    id: String,
    operation: HelperOperation,
    registry_plan: HelperRegistryPlan,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HelperRegistryPlan {
    target: PathBuf,
    target_sha256_after: Option<String>,
    before: Vec<RegistryEntry>,
    after: Vec<RegistryEntry>,
    record_entries: Vec<RegistryEntry>,
    record_replacement_entries: Vec<RegistryEntry>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum HelperOperation {
    Install {
        source: PathBuf,
        sha256: String,
    },
    Uninstall {
        name: String,
        sha256: String,
        #[serde(default = "default_keep_backup")]
        keep_backup: bool,
    },
    Replace {
        name: String,
        sha256: String,
        source: PathBuf,
        replacement_sha256: String,
    },
    Restore {
        record: Box<OperationRecord>,
    },
}
fn default_keep_backup() -> bool {
    true
}

fn stage_helper_operation(
    requests: &Path,
    id: &str,
    operation: HelperOperation,
) -> Result<HelperOperation> {
    valid_id(id)?;
    let _requests = DirectoryPins::new(&[requests])?;
    let stage_font = |source: &Path, sha256: &str| -> Result<PathBuf> {
        let bytes = font_bytes(source)?;
        ensure!(digest(&bytes) == sha256, "源字体已变化");
        let stage = requests.join(format!("{id}-{}", filename(source)?));
        write_new(&stage, &bytes)?;
        Ok(stage)
    };
    Ok(match operation {
        HelperOperation::Install { source, sha256 } => HelperOperation::Install {
            source: stage_font(&source, &sha256)?,
            sha256,
        },
        HelperOperation::Replace {
            name,
            sha256,
            source,
            replacement_sha256,
        } => HelperOperation::Replace {
            source: stage_font(&source, &replacement_sha256)?,
            name,
            sha256,
            replacement_sha256,
        },
        other => other,
    })
}

fn helper_registry_plan(
    manager: &FontManager,
    staged_id: Option<&str>,
    operation: &HelperOperation,
) -> Result<HelperRegistryPlan> {
    let root = manager.backend.root(InstallScope::Global)?;
    ensure_no_reparse(&root)?;
    let (target, target_sha256_after, before, after, record_entries, record_replacement_entries) =
        match operation {
            HelperOperation::Install { source, sha256 } => {
                let source_name = filename(source)?;
                let name = if let Some(id) = staged_id {
                    ensure!(
                        source.is_absolute()
                            && source.parent().is_some_and(|parent| {
                                same_path(parent, &manager.paths.root.join("requests"))
                            })
                            && source_name.starts_with(&format!("{id}-")),
                        "字体源不在本次安全请求目录"
                    );
                    source_name
                        .strip_prefix(&format!("{id}-"))
                        .context("暂存字体名无效")?
                } else {
                    source_name.as_str()
                };
                filename(Path::new(name))?;
                let target = root.join(name);
                let before: Vec<_> = manager
                    .backend
                    .entries(InstallScope::Global)?
                    .into_iter()
                    .filter(|entry| registry_targets(entry, &target, InstallScope::Global))
                    .collect();
                let bytes = font_bytes(source)?;
                ensure!(digest(&bytes) == *sha256, "待安装字体摘要不符");
                let entries = font_registry_entries(&bytes, name, &target, InstallScope::Global)?;
                ensure!(!entries.is_empty(), "字体没有可验证的注册表项");
                let mut after = before.clone();
                after.extend(entries.iter().cloned());
                (
                    target,
                    Some(sha256.clone()),
                    before,
                    after,
                    entries,
                    Vec::new(),
                )
            }
            HelperOperation::Uninstall { name, .. } => {
                let target = root.join(filename(Path::new(name))?);
                let before: Vec<_> = manager
                    .backend
                    .entries(InstallScope::Global)?
                    .into_iter()
                    .filter(|entry| registry_targets(entry, &target, InstallScope::Global))
                    .collect();
                ensure!(!before.is_empty(), "字体没有可验证的注册表记录，拒绝删除");
                (target, None, before.clone(), Vec::new(), before, Vec::new())
            }
            HelperOperation::Replace {
                name,
                source,
                replacement_sha256,
                ..
            } => {
                let target = root.join(filename(Path::new(name))?);
                let before: Vec<_> = manager
                    .backend
                    .entries(InstallScope::Global)?
                    .into_iter()
                    .filter(|entry| registry_targets(entry, &target, InstallScope::Global))
                    .collect();
                ensure!(!before.is_empty(), "字体没有可验证的注册表记录，拒绝替换");
                if let Some(id) = staged_id {
                    let source_name = filename(source)?;
                    ensure!(
                        source.is_absolute()
                            && source.parent().is_some_and(|parent| {
                                same_path(parent, &manager.paths.root.join("requests"))
                            })
                            && source_name.starts_with(&format!("{id}-")),
                        "字体源不在本次安全请求目录"
                    );
                }
                let bytes = font_bytes(source)?;
                ensure!(digest(&bytes) == *replacement_sha256, "暂存字体摘要不符");
                let after = font_registry_entries(&bytes, name, &target, InstallScope::Global)?;
                ensure!(!after.is_empty(), "替换字体没有可验证的注册表项");
                (
                    target,
                    Some(replacement_sha256.clone()),
                    before.clone(),
                    after.clone(),
                    before,
                    after,
                )
            }
            HelperOperation::Restore { record } => {
                ensure!(
                    record.scope == InstallScope::Global,
                    "全局 helper 不能操作用户字体"
                );
                let target = root.join(filename(&record.path)?);
                ensure!(
                    font_path_matches_target(&target, &record.path),
                    "恢复目标不在标准字体目录"
                );
                let before: Vec<_> = manager
                    .backend
                    .entries(InstallScope::Global)?
                    .into_iter()
                    .filter(|entry| registry_targets(entry, &target, InstallScope::Global))
                    .collect();
                let (hash, after, record_entries, record_replacement_entries) = match record.kind {
                    OperationKind::Install | OperationKind::Restore => {
                        (None, Vec::new(), before.clone(), Vec::new())
                    }
                    OperationKind::Uninstall => (
                        Some(record.sha256.clone()),
                        record.registry_entries.clone(),
                        record.registry_entries.clone(),
                        Vec::new(),
                    ),
                    OperationKind::Replace if record.status == OperationStatus::Completed => (
                        Some(record.sha256.clone()),
                        record.registry_entries.clone(),
                        record.replacement_registry_entries.clone(),
                        record.registry_entries.clone(),
                    ),
                    OperationKind::Replace => (
                        Some(record.sha256.clone()),
                        record.registry_entries.clone(),
                        record.registry_entries.clone(),
                        Vec::new(),
                    ),
                };
                (
                    target,
                    hash,
                    before,
                    after,
                    record_entries,
                    record_replacement_entries,
                )
            }
        };
    let plan = HelperRegistryPlan {
        target,
        target_sha256_after,
        before,
        after,
        record_entries,
        record_replacement_entries,
    };
    ensure!(
        plan.before
            .iter()
            .chain(&plan.after)
            .chain(&plan.record_entries)
            .chain(&plan.record_replacement_entries)
            .all(|entry| registry_targets(entry, &plan.target, InstallScope::Global)),
        "helper 注册表计划与字体目标不符"
    );
    Ok(plan)
}
fn same_helper_registry_plan(left: &HelperRegistryPlan, right: &HelperRegistryPlan) -> bool {
    same_path(&left.target, &right.target)
        && left.target_sha256_after == right.target_sha256_after
        && same_registry_entries(&left.before, &right.before)
        && same_registry_entries(&left.after, &right.after)
        && same_registry_entries(&left.record_entries, &right.record_entries)
        && same_registry_entries(
            &left.record_replacement_entries,
            &right.record_replacement_entries,
        )
}

fn same_registry_entries(left: &[RegistryEntry], right: &[RegistryEntry]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut unmatched = right.to_vec();
    for entry in left {
        let Some(index) = unmatched.iter().position(|other| other == entry) else {
            return false;
        };
        unmatched.swap_remove(index);
    }
    unmatched.is_empty()
}

fn decode_helper_request(
    bytes: &[u8],
    expected_sha256: &str,
    expected_id: &str,
) -> Result<HelperRequest> {
    ensure!(
        digest(bytes) == expected_sha256,
        "helper 请求在授权后已变化"
    );
    let request: HelperRequest = serde_json::from_slice(bytes)?;
    ensure!(
        request.version == HELPER_REQUEST_VERSION && request.id == expected_id,
        "helper 请求版本或标识不符"
    );
    Ok(request)
}

fn claim_helper_request(requests: &Path, id: &str, request_sha256: &str) -> Result<()> {
    valid_id(id)?;
    write_new(
        &requests.join(format!("{id}.claimed")),
        request_sha256.as_bytes(),
    )
    .context("helper 请求已执行或正在执行")?;
    Ok(())
}

fn execute_authorized_helper_request(
    manager: &FontManager,
    requests: &Path,
    bytes: &[u8],
    expected_sha256: &str,
    expected_id: &str,
) -> Result<OperationRecord> {
    ensure!(
        same_path(requests, &manager.paths.root.join("requests")),
        "helper 请求目录不符"
    );
    let request = decode_helper_request(bytes, expected_sha256, expected_id)?;
    let _requests = DirectoryPins::new(&[requests])?;
    claim_helper_request(requests, &request.id, expected_sha256)?;
    let _operation = OperationLock::acquire()?;
    let expected_plan = helper_registry_plan(manager, Some(&request.id), &request.operation)?;
    ensure!(
        same_helper_registry_plan(&request.registry_plan, &expected_plan),
        "helper 注册表计划或目标字体状态在授权后已变化"
    );
    execute_helper_operation(manager, requests, &request.id, request.operation)
}

fn operation_record_digest(record: &OperationRecord) -> Result<String> {
    Ok(digest(&serde_json::to_vec(record)?))
}

fn execute_helper_operation(
    manager: &FontManager,
    requests: &Path,
    id: &str,
    operation: HelperOperation,
) -> Result<OperationRecord> {
    valid_id(id)?;
    ensure!(manager.backend.elevated(), "字体 helper 需要管理员授权");
    ensure!(
        same_path(requests, &manager.paths.root.join("requests")),
        "helper 请求目录不符"
    );
    let _requests = DirectoryPins::new(&[requests])?;
    let read_stage = |source: &Path, sha256: &str| -> Result<(Vec<u8>, String)> {
        let safe = filename(source)?;
        ensure!(
            source.is_absolute()
                && source.parent().is_some_and(|p| same_path(p, requests))
                && safe.starts_with(&format!("{id}-")),
            "字体源不在本次安全请求目录"
        );
        let destination_name = safe
            .strip_prefix(&format!("{id}-"))
            .context("暂存文件名无效")?
            .to_string();
        filename(Path::new(&destination_name))?;
        let bytes = font_bytes(source)?;
        ensure!(digest(&bytes) == sha256, "暂存字体摘要不符");
        Ok((bytes, destination_name))
    };
    let global_target = |name: &str| -> Result<PathBuf> {
        ensure!(
            Path::new(name).components().count() == 1,
            "helper 目标必须是文件名"
        );
        filename(Path::new(name))?;
        Ok(manager.backend.root(InstallScope::Global)?.join(name))
    };
    match operation {
        HelperOperation::Install { source, sha256 } => {
            let (bytes, name) = read_stage(&source, &sha256)?;
            manager.install_bytes(&name, &bytes, InstallScope::Global)
        }
        HelperOperation::Uninstall {
            name,
            sha256,
            keep_backup,
        } => manager.uninstall_inner(&global_target(&name)?, &sha256, false, keep_backup),
        HelperOperation::Replace {
            name,
            sha256,
            source,
            replacement_sha256,
        } => {
            let (bytes, _) = read_stage(&source, &replacement_sha256)?;
            manager.replace_checked(&global_target(&name)?, &sha256, &bytes)
        }
        HelperOperation::Restore { record } => {
            valid_id(&record.id)?;
            let current: OperationRecord = read_json(&manager.journal_path(&record.id))?;
            ensure!(
                current.id == record.id
                    && operation_record_digest(&current)? == operation_record_digest(&record)?,
                "恢复记录在确认后已变化"
            );
            ensure!(
                record.scope == InstallScope::Global,
                "全局 helper 不能操作用户字体"
            );
            manager.restore_record(*record)
        }
    }
}

fn validate_helper_result(
    paths: &AppPaths,
    global_root: &Path,
    operation: &HelperOperation,
    registry_plan: &HelperRegistryPlan,
    record: &OperationRecord,
) -> Result<()> {
    valid_id(&record.id)?;
    ensure!(
        record.scope == InstallScope::Global
            && record.status == OperationStatus::Completed
            && record.quarantine_path.is_none(),
        "helper 返回的操作状态或范围不符"
    );
    let (name, kind, hash, backup_required) = match operation {
        HelperOperation::Install { source, sha256 } => (
            filename(source)?,
            OperationKind::Install,
            sha256.clone(),
            true,
        ),
        HelperOperation::Uninstall {
            name,
            sha256,
            keep_backup,
        } => (
            name.clone(),
            OperationKind::Uninstall,
            sha256.clone(),
            *keep_backup,
        ),
        HelperOperation::Replace {
            name,
            sha256,
            replacement_sha256,
            ..
        } => {
            ensure!(
                record.replacement_sha256.as_ref() == Some(replacement_sha256)
                    && !record.replacement_registry_entries.is_empty(),
                "helper 返回的替换摘要或注册表不符"
            );
            (name.clone(), OperationKind::Replace, sha256.clone(), true)
        }
        HelperOperation::Restore { record: approved } => {
            valid_id(&approved.id)?;
            ensure!(
                approved.scope == InstallScope::Global
                    && record.related_record_id.as_deref() == Some(approved.id.as_str()),
                "helper 返回的恢复关联不符"
            );
            let (kind, hash) = match approved.kind {
                OperationKind::Replace if record.kind == OperationKind::Replace => {
                    ensure!(
                        record.replacement_sha256.as_ref() == Some(&approved.sha256),
                        "helper 返回的恢复摘要不符"
                    );
                    (
                        OperationKind::Replace,
                        approved
                            .replacement_sha256
                            .clone()
                            .context("替换记录缺少摘要")?,
                    )
                }
                OperationKind::Replace => {
                    ensure!(
                        approved.status != OperationStatus::Completed,
                        "helper 恢复类型不符"
                    );
                    (OperationKind::Restore, approved.sha256.clone())
                }
                OperationKind::Uninstall => (OperationKind::Restore, approved.sha256.clone()),
                OperationKind::Install | OperationKind::Restore => {
                    (OperationKind::Uninstall, approved.sha256.clone())
                }
            };
            (
                filename(&approved.path)?,
                kind,
                hash,
                approved.backup_path.is_some(),
            )
        }
    };
    let target = global_root.join(name);
    ensure!(record.kind == kind, "helper 返回的字体类型不符");
    ensure!(record.sha256 == hash, "helper 返回的字体摘要不符");
    ensure!(
        font_path_matches_target(&record.path, &target),
        "helper 返回的字体目标不符"
    );
    ensure!(
        same_path(&registry_plan.target, &target)
            && same_registry_entries(&record.registry_entries, &registry_plan.record_entries)
            && same_registry_entries(
                &record.replacement_registry_entries,
                &registry_plan.record_replacement_entries,
            )
            && record
                .registry_entries
                .iter()
                .chain(&record.replacement_registry_entries)
                .all(|entry| registry_targets(entry, &target, InstallScope::Global)),
        "helper 返回的注册表与已授权计划不符"
    );
    let expected_backup = paths.backups.join(&record.id).join("font.bin");
    if backup_required {
        let backup = record
            .backup_path
            .as_ref()
            .context("helper 返回的备份路径缺失")?;
        ensure!(
            same_path(backup, &expected_backup),
            "helper 返回的备份路径不符"
        );
        ensure!(
            digest(&read_bounded(backup, MAX_FONT)?) == record.sha256,
            "helper 返回的备份摘要不符"
        );
    } else {
        ensure!(record.backup_path.is_none(), "helper 返回了未请求的备份");
    }
    Ok(())
}

fn validate_helper_postconditions(
    record: &OperationRecord,
    persisted: &OperationRecord,
    registry_plan: &HelperRegistryPlan,
    target_sha256: Option<&str>,
    registry_entries: &[RegistryEntry],
) -> Result<()> {
    ensure!(
        persisted.id == record.id
            && operation_record_digest(persisted)? == operation_record_digest(record)?,
        "helper 返回记录未持久化或与日志不符"
    );
    ensure!(
        target_sha256 == registry_plan.target_sha256_after.as_deref(),
        "helper 返回成功，但全局字体文件状态与已授权计划不符"
    );
    let actual_entries: Vec<_> = registry_entries
        .iter()
        .filter(|entry| registry_targets(entry, &registry_plan.target, InstallScope::Global))
        .cloned()
        .collect();
    ensure!(
        same_registry_entries(&actual_entries, &registry_plan.after),
        "helper 返回成功，但全局字体注册状态与已授权计划不符"
    );
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HelperResponse {
    request_sha256: String,
    record: Option<OperationRecord>,
    error: Option<String>,
}

/// Call at the beginning of main, before opening GPUI. Returns true in helper mode.
pub fn handle_helper_args() -> Result<bool> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_none_or(|a| a != "--font-operation") {
        return Ok(false);
    }
    ensure!(args.len() == 3, "helper 参数不符");
    #[cfg(windows)]
    {
        let expected_sha256 = args[2].to_str().context("helper 请求摘要参数无效")?;
        windows::handle_helper(Path::new(&args[1]), expected_sha256)?;
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        bail!("字体 helper 仅支持 Windows")
    }
}

/// Standard roots only; no filesystem or registry mutation.
pub fn installed_roots() -> Vec<(PathBuf, FontOrigin)> {
    #[cfg(windows)]
    {
        [
            (InstallScope::User, FontOrigin::UserInstalled),
            (InstallScope::Global, FontOrigin::SystemInstalled),
        ]
        .into_iter()
        .filter_map(|(s, o)| windows::Native.root(s).ok().map(|p| (p, o)))
        .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Directory handles deliberately deny FILE_SHARE_DELETE for the whole operation.
/// This prevents a non-elevated writer from swapping a checked directory for a junction.
struct DirectoryPins {
    _handles: Vec<File>,
}
impl DirectoryPins {
    fn new(paths: &[&Path]) -> Result<Self> {
        let mut handles = Vec::new();
        #[cfg(windows)]
        for path in paths {
            use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
            let absolute = std::path::absolute(path)?;
            for ancestor in absolute.ancestors().collect::<Vec<_>>().into_iter().rev() {
                ensure_no_reparse(ancestor)?;
                if !ancestor.exists() {
                    continue;
                }
                let file = OpenOptions::new()
                    .read(true)
                    .share_mode(3)
                    .custom_flags(0x02000000 | 0x00200000)
                    .open(ancestor)
                    .with_context(|| format!("无法固定安全目录：{}", ancestor.display()))?;
                let meta = file.metadata()?;
                ensure!(
                    meta.is_dir() && meta.file_attributes() & 0x400 == 0,
                    "目录安全检查失败"
                );
                handles.push(file);
            }
        }
        #[cfg(not(windows))]
        let _ = paths;
        Ok(Self { _handles: handles })
    }
}
#[cfg(windows)]
use windows::OperationLock;
#[cfg(not(windows))]
struct OperationLock;
#[cfg(not(windows))]
impl OperationLock {
    fn acquire() -> Result<Self> {
        Ok(Self)
    }
}

fn rename_new(source: &Path, target: &Path) -> Result<()> {
    ensure_no_reparse(source)?;
    ensure_no_reparse(target)?;
    #[cfg(windows)]
    {
        windows::rename_new(source, target)
    }
    #[cfg(not(windows))]
    {
        ensure!(!target.exists(), "移动位置已有文件，未覆盖");
        Ok(fs::rename(source, target)?)
    }
}

fn read_bounded(path: &Path, max: u64) -> Result<Vec<u8>> {
    ensure_no_reparse(path)?;
    let file = File::open(path)?;
    ensure!(file.metadata()?.is_file(), "不是常规文件");
    ensure!(file.metadata()?.len() <= max, "文件超过大小限制");
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= max, "文件超过大小限制");
    Ok(bytes)
}
fn validate_scanned_face(expected: &FontFace) -> Result<()> {
    let actual = font_core::scan::parse_file(&expected.path, FontOrigin::Folder)?;
    let actual = actual
        .iter()
        .find(|f| f.face_index == expected.face_index)
        .context("字体 face 已变化")?;
    ensure!(
        actual.sha256 == expected.sha256
            && actual.family == expected.family
            && actual.subfamily == expected.subfamily
            && actual.full_name == expected.full_name
            && actual.postscript_name == expected.postscript_name
            && actual.version == expected.version,
        "字体内容或元数据已变化，请重新扫描"
    );
    Ok(())
}
fn font_bytes(path: &Path) -> Result<Vec<u8>> {
    filename(path)?;
    let bytes = read_bounded(path, MAX_FONT)?;
    validate_font(&bytes)?;
    Ok(bytes)
}
fn validate_font(bytes: &[u8]) -> Result<()> {
    let count = ttf_parser::fonts_in_collection(bytes).unwrap_or(1);
    ensure!((1..=1024).contains(&count), "字体集合 face 数量无效");
    for index in 0..count {
        let face = ttf_parser::Face::parse(bytes, index)
            .map_err(|e| anyhow::anyhow!("无效字体 face {index}：{e:?}"))?;
        ensure!(face.number_of_glyphs() > 0, "字体没有字形");
    }
    Ok(())
}
fn filename(path: &Path) -> Result<String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("字体文件名无效")?;
    ensure!(
        !name.is_empty()
            && name.len() <= 200
            && !name.contains([':', '/', '\\', '\0', '"', '<', '>', '|', '?', '*'])
            && !name.ends_with(['.', ' ']),
        "字体文件名不安全"
    );
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    ensure!(
        ["ttf", "otf", "ttc"].contains(&ext.as_str()),
        "只支持 TTF、OTF 或 TTC 字体"
    );
    ensure!(
        ![
            "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
            "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9"
        ]
        .contains(
            &name
                .split('.')
                .next()
                .unwrap_or("")
                .to_ascii_uppercase()
                .as_str()
        ),
        "保留文件名"
    );
    Ok(name.to_string())
}
fn font_registry_entries(
    bytes: &[u8],
    name: &str,
    target: &Path,
    scope: InstallScope,
) -> Result<Vec<RegistryEntry>> {
    let count = ttf_parser::fonts_in_collection(bytes).unwrap_or(1);
    let mut entries = Vec::new();
    for i in 0..count {
        let face = ttf_parser::Face::parse(bytes, i).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        let title = face
            .names()
            .into_iter()
            .filter(|n| n.name_id == ttf_parser::name_id::FULL_NAME)
            .find_map(|n| n.to_string())
            .unwrap_or_else(|| format!("{} face {}", name, i));
        let title = format!("{title} (TrueType)");
        valid_registry_name(&title)?;
        if entries
            .iter()
            .any(|e: &RegistryEntry| e.name.eq_ignore_ascii_case(&title))
        {
            continue;
        }
        let value = if scope == InstallScope::Global {
            name.to_string()
        } else {
            target.to_str().context("字体路径必须是 Unicode")?.into()
        };
        let raw: Vec<u8> = value
            .encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        entries.push(RegistryEntry {
            name: title,
            value: raw,
            value_type: 1,
        });
    }
    Ok(entries)
}
fn registry_targets(entry: &RegistryEntry, path: &Path, scope: InstallScope) -> bool {
    if entry.value_type != 1
        || !entry.value.len().is_multiple_of(2)
        || valid_registry_name(&entry.name).is_err()
    {
        return false;
    }
    let units: Vec<_> = entry
        .value
        .as_chunks::<2>()
        .0
        .iter()
        .map(|x| u16::from_le_bytes([x[0], x[1]]))
        .collect();
    if units.last() != Some(&0) {
        return false;
    }
    let Ok(value) = String::from_utf16(&units[..units.len() - 1]) else {
        return false;
    };
    if value.contains('\0') {
        return false;
    }
    font_path_matches_target(Path::new(&value), path)
        || (scope == InstallScope::Global
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(&value)))
}

/// Compare a stored font path with a trusted target without changing the
/// identity semantics of `same_path` used by other safety boundaries. Windows
/// may return an 8.3 alias (for example, `RUNNER~1`) from a temporary directory
/// while `canonicalize` returns the long spelling. Only existing parents are
/// canonicalized, after rejecting reparse points; the target file itself may
/// already have been removed during recovery.
fn font_path_matches_target(value: &Path, target: &Path) -> bool {
    let Some(value_name) = value.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(target_name) = target.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !value.is_absolute()
        || !target.is_absolute()
        || !value_name.eq_ignore_ascii_case(target_name)
    {
        return false;
    }
    let Some(value_parent) = value
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return false;
    };
    let Some(target_parent) = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return false;
    };
    #[cfg(windows)]
    if windows_drive_letter(value_parent).is_none()
        || windows_drive_letter(value_parent) != windows_drive_letter(target_parent)
    {
        // Standard Windows font roots are drive-backed. Never resolve an
        // arbitrary registry-supplied UNC or device path over the network.
        return false;
    }
    if ensure_no_reparse(value_parent).is_err() || ensure_no_reparse(target_parent).is_err() {
        return false;
    }
    let Ok(value_parent) = value_parent.canonicalize() else {
        return false;
    };
    let Ok(target_parent) = target_parent.canonicalize() else {
        return false;
    };
    same_path(&value_parent, &target_parent)
}

#[cfg(windows)]
fn windows_drive_letter(path: &Path) -> Option<u8> {
    let path = path.to_string_lossy();
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    let bytes = path.as_bytes();
    (bytes.len() >= 3 && bytes[1] == b':' && (bytes[2] == 92 || bytes[2] == b'/'))
        .then(|| bytes[0].to_ascii_lowercase())
}

fn valid_registry_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && name.len() <= 512 && !name.contains(['\0', '\\', '/']),
        "注册表名称无效"
    );
    Ok(())
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy()
        .trim_start_matches(r"\\?\")
        .eq_ignore_ascii_case(b.to_string_lossy().trim_start_matches(r"\\?\"))
}
fn valid_id(id: &str) -> Result<()> {
    ensure!(
        Uuid::parse_str(id).is_ok() && id.len() == 36,
        "操作记录 ID 无效"
    );
    Ok(())
}
fn ensure_no_reparse(path: &Path) -> Result<()> {
    ensure!(
        !path.components().any(|c| matches!(c, Component::ParentDir)),
        "路径不能包含父目录跳转"
    );
    let mut cursor = PathBuf::new();
    for part in path.components() {
        cursor.push(part);
        // A verbatim drive prefix (\\?\C:) is not a usable filename until
        // its root separator has been appended. Never probe the bare prefix.
        if matches!(part, Component::Prefix(_)) {
            ensure!(path.has_root(), "拒绝驱动器相对路径");
            continue;
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                ensure!(
                    !meta.file_type().is_symlink(),
                    "拒绝符号链接：{}",
                    cursor.display()
                );
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    ensure!(
                        meta.file_attributes() & 0x400 == 0,
                        "拒绝重解析点：{}",
                        cursor.display()
                    );
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("无法安全检查路径"),
        }
    }
    Ok(())
}
/// Commit a fully written font with a no-overwrite rename in its target directory.
/// The writer seam allows a partial write failure to be tested without native fonts.
fn commit_font_with(
    path: &Path,
    bytes: &[u8],
    operation_id: &str,
    writer: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    valid_id(operation_id)?;
    ensure_no_reparse(path)?;
    let parent = path.parent().context("字体目标缺少父目录")?;
    let _directory = DirectoryPins::new(&[parent])?;
    let temporary = parent.join(format!(".fontmanager-{operation_id}-install.tmp"));
    ensure_no_reparse(&temporary)?;
    // If create_new fails, this transaction owns nothing and removes nothing.
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    let written = writer(&mut file, bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = (|| -> Result<()> {
        written.context("字体临时文件写入或同步失败")?;
        ensure!(
            digest(&read_bounded(&temporary, MAX_FONT)?) == digest(bytes),
            "字体临时文件摘要不符"
        );
        rename_new(&temporary, path)
    })();
    if result.is_err() {
        // This exact UUID temp was exclusively created by this transaction;
        // the final font path is never removed on a failed write or commit.
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    write_new_with(path, bytes, |file, bytes| {
        file.write_all(bytes)?;
        file.sync_all()
    })
}

fn write_new_with(
    path: &Path,
    bytes: &[u8],
    writer: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
) -> Result<()> {
    ensure_no_reparse(path)?;
    // create_new establishes ownership: on a failed write or sync we may safely
    // remove only this file, never a pre-existing request or staged font.
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    let result = writer(&mut file, bytes);
    drop(file);
    if let Err(error) = result {
        let _ = fs::remove_file(path);
        return Err(error).context("新文件写入或同步失败");
    }
    Ok(())
}
fn atomic_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    ensure_no_reparse(path)?;
    let temp = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let bytes = serde_json::to_vec_pretty(value)?;
    ensure!(bytes.len() as u64 <= MAX_JSON, "操作清单超过大小限制");
    write_new(&temp, &bytes)?;
    if let Err(e) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(e).context("持久化操作记录失败");
    }
    Ok(())
}
fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_slice(&read_bounded(path, MAX_JSON)?)?)
}

#[cfg(test)]
mod sandbox_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_path_injection() {
        assert!(valid_id("../../victim").is_err());
        assert!(filename(Path::new("evil.ttf:stream")).is_err());
        assert!(filename(Path::new("NUL.ttf")).is_err());
        assert!(filename(Path::new("font.woff2")).is_err());
        assert!(ensure_no_reparse(Path::new("../font.ttf")).is_err());
    }
    #[test]
    fn invalid_font_is_rejected() {
        for data in [
            b"OTTO".as_slice(),
            b"ttcf".as_slice(),
            b"not a font".as_slice(),
        ] {
            assert!(validate_font(data).is_err());
        }
    }
    #[test]
    fn bounded_and_atomic_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record.json");
        atomic_json(&path, &vec![1, 2]).unwrap();
        atomic_json(&path, &vec![3]).unwrap();
        assert_eq!(read_json::<Vec<u32>>(&path).unwrap(), vec![3]);
        assert!(read_bounded(&path, 1).is_err());
        assert!(write_new(&path, b"overwrite").is_err());
        assert_eq!(
            read_bounded(&path, 128).unwrap(),
            serde_json::to_vec_pretty(&vec![3]).unwrap()
        );
    }
    #[test]
    fn failed_new_file_write_removes_only_its_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let partial = dir.path().join("partial.request");
        let error = write_new_with(&partial, b"payload", |file, bytes| {
            file.write_all(&bytes[..3])?;
            Err(std::io::Error::other("injected partial write"))
        });
        assert!(error.is_err());
        assert!(!partial.exists());

        let existing = dir.path().join("existing.request");
        fs::write(&existing, b"owned elsewhere").unwrap();
        assert!(write_new_with(&existing, b"payload", |_, _| Ok(())).is_err());
        assert_eq!(fs::read(existing).unwrap(), b"owned elsewhere");
    }
    #[test]
    fn registry_only_matches_exact_font() {
        let path = Path::new(r"C:\Windows\Fonts\sample.ttf");
        let mk = |value: &str| RegistryEntry {
            name: "Sample (TrueType)".into(),
            value: value
                .encode_utf16()
                .chain(Some(0))
                .flat_map(u16::to_le_bytes)
                .collect(),
            value_type: 1,
        };
        assert!(registry_targets(
            &mk("sample.ttf"),
            path,
            InstallScope::Global
        ));
        assert!(!registry_targets(
            &mk(r"..\sample.ttf"),
            path,
            InstallScope::Global
        ));
        assert!(!registry_targets(
            &mk("other.ttf"),
            path,
            InstallScope::Global
        ));
        assert!(!registry_targets(
            &mk("sample.ttf"),
            path,
            InstallScope::User
        ));
    }

    #[test]
    fn font_path_matches_target_same_directory_but_rejects_traversal_and_other_roots() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let trusted = root.join("trusted");
        let other = root.join("other");
        fs::create_dir(&trusted).unwrap();
        fs::create_dir(&other).unwrap();
        let target = trusted.join("font.ttf");
        assert!(font_path_matches_target(&trusted.join("font.ttf"), &target));
        assert!(!font_path_matches_target(&other.join("font.ttf"), &target));
        assert!(!font_path_matches_target(
            &trusted.join("..").join("trusted").join("font.ttf"),
            &target,
        ));
        assert!(!font_path_matches_target(
            &trusted.join("other.ttf"),
            &target
        ));
    }
}

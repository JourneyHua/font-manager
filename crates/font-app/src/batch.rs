//! Read-only batch preparation and separately confirmed, serial font transactions.
//! Native font writes are confined to SystemBatchBackend's FontManager calls.
use anyhow::{Context, Result, ensure};
use font_core::{CatalogFamily, FontFace, FontOrigin, LicenseEvidence};
use font_platform::{FontManager, InstallScope, OperationRecord, OperationStatus};
use font_sources::{DownloadProgress, Sources};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Debug, Serialize)]
pub enum BatchSelection {
    InstallLocal(FontFace),
    UninstallLocal(FontFace),
    InstallCatalog(CatalogFamily),
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct BatchOptions {
    pub install_scope: InstallScope,
    /// Applies to uninstall operations. Install transactions always retain their backup.
    pub keep_backup: bool,
}
impl Default for BatchOptions {
    fn default() -> Self {
        Self {
            install_scope: InstallScope::User,
            keep_backup: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum BatchAction {
    Install,
    Uninstall,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum BatchDisposition {
    Ready,
    Skip,
    Blocked,
}

#[derive(Clone, Debug, Serialize)]
pub struct BatchItem {
    pub id: String,
    pub action: BatchAction,
    pub path: PathBuf,
    /// Every face in this physical file, including unselected faces in a TTC.
    pub faces: Vec<FontFace>,
    pub scope: InstallScope,
    pub keep_backup: bool,
    pub disposition: BatchDisposition,
    pub reasons: Vec<String>,
    pub selection_labels: Vec<String>,
    pub catalog: Option<CatalogFamily>,
    pub evidence: Option<LicenseEvidence>,
    #[serde(skip)]
    preparation_blockers: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BatchPlan {
    pub items: Vec<BatchItem>,
    pub cancelled: bool,
    #[serde(skip)]
    #[allow(
        dead_code,
        reason = "retained for merging independently prepared selections before confirmation"
    )]
    installed: Vec<FontFace>,
    #[serde(skip)]
    seal: String,
}
impl BatchPlan {
    /// Merge prepared plans before showing a new confirmation. Physical duplicates
    /// retain their selection labels; contradictory operations stay visible and blocked.
    #[allow(
        dead_code,
        reason = "supports merging independently prepared selections before confirmation"
    )]
    pub fn merge(&mut self, other: BatchPlan) {
        let valid = self.is_intact() && other.is_intact();
        self.cancelled |= other.cancelled;
        self.installed.extend(other.installed);
        for item in other.items {
            insert_item(&mut self.items, item);
        }
        if !valid {
            for item in &mut self.items {
                item.preparation_blockers
                    .push("清单内容已变化，请重新生成确认清单".into());
            }
        }
        classify(&mut self.items, &self.installed);
        self.reseal();
    }
    pub fn ready_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.disposition == BatchDisposition::Ready)
            .count()
    }
    fn reseal(&mut self) {
        self.seal = plan_seal(&self.items, self.cancelled);
    }
    fn is_intact(&self) -> bool {
        self.seal == plan_seal(&self.items, self.cancelled)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct BatchProgress {
    pub message: String,
    pub completed: usize,
    pub total: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum BatchResultStatus {
    Succeeded,
    Skipped,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug, Serialize)]
pub struct BatchItemResult {
    pub item_id: String,
    /// Zero-based index in the confirmation list.
    pub index: usize,
    pub status: BatchResultStatus,
    pub message: String,
    pub operation: Option<OperationRecord>,
}
#[derive(Clone, Debug, Default, Serialize)]
pub struct BatchReport {
    pub results: Vec<BatchItemResult>,
    pub cancelled: bool,
}

/// A testable boundary. Implementations must return a complete installed inventory,
/// scan all faces, and bind install/uninstall to the supplied physical hash. No
/// operation method receives the cancellation flag: an in-flight transaction finishes.
pub trait BatchBackend {
    fn installed_faces(&mut self, cancel: &AtomicBool) -> Result<Vec<FontFace>>;
    fn scan_file(
        &mut self,
        path: &Path,
        origin: FontOrigin,
        cancel: &AtomicBool,
    ) -> Result<Vec<FontFace>> {
        scan_complete_file(path, origin, cancel)
    }
    fn download_family(
        &mut self,
        family: &CatalogFamily,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(DownloadProgress),
    ) -> Result<Vec<LicenseEvidence>>;
    fn preflight_install(&mut self, face: &FontFace, scope: InstallScope) -> Result<()>;
    fn preflight_uninstall(&mut self, face: &FontFace) -> Result<InstallScope>;
    fn install(&mut self, face: &FontFace, scope: InstallScope) -> Result<OperationRecord>;
    fn uninstall(&mut self, face: &FontFace, keep_backup: bool) -> Result<OperationRecord>;
}

pub struct SystemBatchBackend<'a> {
    pub manager: &'a FontManager,
    pub sources: &'a Sources,
}
impl BatchBackend for SystemBatchBackend<'_> {
    fn installed_faces(&mut self, cancel: &AtomicBool) -> Result<Vec<FontFace>> {
        check_cancel(cancel)?;
        let roots = font_platform::installed_roots();
        ensure!(roots.len() == 2, "无法取得完整的用户及全局字体目录");
        let report = font_core::scan::scan_paths(&roots, cancel);
        check_cancel(cancel)?;
        ensure!(
            report.completed && report.issues.is_empty(),
            "无法完整核验已安装字体：{}",
            report.issues.join("；")
        );
        Ok(report.faces)
    }
    fn download_family(
        &mut self,
        family: &CatalogFamily,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(DownloadProgress),
    ) -> Result<Vec<LicenseEvidence>> {
        let progress = RefCell::new(progress);
        self.sources
            .download(family, cancel, |value| (progress.borrow_mut())(value))
    }
    fn preflight_install(&mut self, face: &FontFace, scope: InstallScope) -> Result<()> {
        self.manager.preflight_install(face, scope)
    }
    fn preflight_uninstall(&mut self, face: &FontFace) -> Result<InstallScope> {
        self.manager.preflight_uninstall(face)
    }
    fn install(&mut self, face: &FontFace, scope: InstallScope) -> Result<OperationRecord> {
        self.manager.install_checked(face, scope)
    }
    fn uninstall(&mut self, face: &FontFace, keep_backup: bool) -> Result<OperationRecord> {
        self.manager.uninstall_with_backup(face, keep_backup)
    }
}

/// Downloads official selections into app-owned storage and reads every physical
/// file. Does not install, uninstall, replace, or write the application's database.
/// inventory supplies display context on read failures; fresh backend inventory is
/// the only authority for exact-installed skips and installed-name conflicts.
pub fn prepare_batch(
    backend: &mut impl BatchBackend,
    selections: &[BatchSelection],
    inventory: &[FontFace],
    options: BatchOptions,
    cancel: &AtomicBool,
    mut progress: impl FnMut(BatchProgress),
) -> Result<BatchPlan> {
    let (installed, inventory_error) = match backend.installed_faces(cancel) {
        Ok(faces) => (faces, None),
        Err(error) => (Vec::new(), Some(format!("无法核验完整安装清单：{error:#}"))),
    };
    let mut items = Vec::new();
    let mut catalog_seen = BTreeSet::new();
    for (index, selection) in selections.iter().enumerate() {
        let label = selection_label(selection);
        progress(BatchProgress {
            message: format!("准备 {label}"),
            completed: index,
            total: selections.len(),
        });
        match selection {
            BatchSelection::InstallLocal(face) | BatchSelection::UninstallLocal(face) => {
                let action = if matches!(selection, BatchSelection::InstallLocal(_)) {
                    BatchAction::Install
                } else {
                    BatchAction::Uninstall
                };
                let mut item = new_item(action, face.path.clone(), options, label);
                item.faces = inventory
                    .iter()
                    .filter(|known| path_key(&known.path) == path_key(&face.path))
                    .cloned()
                    .collect();
                if !item.faces.iter().any(|known| known.id == face.id) {
                    item.faces.push(face.clone());
                }
                match backend.scan_file(&face.path, face.origin, cancel) {
                    Ok(current) => {
                        if !current
                            .iter()
                            .any(|actual| face_identity(actual) == face_identity(face))
                        {
                            item.preparation_blockers
                                .push("选中的字体内容或元数据已变化，请重新扫描".into());
                        }
                        item.faces = current;
                    }
                    Err(error) => item
                        .preparation_blockers
                        .push(format!("无法完整扫描物理文件：{error:#}")),
                }
                if action == BatchAction::Uninstall {
                    item.scope = match face.origin {
                        FontOrigin::SystemInstalled => InstallScope::Global,
                        _ => InstallScope::User,
                    };
                    if item.preparation_blockers.is_empty()
                        && installed
                            .iter()
                            .any(|known| path_key(&known.path) == path_key(&item.path))
                    {
                        match backend.preflight_uninstall(&item.faces[0]) {
                            Ok(scope) => item.scope = scope,
                            Err(error) => item
                                .preparation_blockers
                                .push(format!("不能卸载：{error:#}")),
                        }
                    }
                }
                insert_item(&mut items, item);
            }
            BatchSelection::InstallCatalog(family) => {
                let key = serde_json::to_string(family)?;
                if !catalog_seen.insert(key) {
                    continue;
                }
                let mut download_progress = |value: DownloadProgress| {
                    progress(BatchProgress {
                        message: value.message,
                        completed: index,
                        total: selections.len(),
                    })
                };
                let prepared =
                    prepare_catalog(backend, family, options, cancel, &mut download_progress);
                match prepared {
                    Ok(prepared) => {
                        for item in prepared {
                            insert_item(&mut items, item);
                        }
                    }
                    Err(error) => {
                        // Retain a visible row for failed families, including ones with no files.
                        let mut item =
                            new_item(BatchAction::Install, PathBuf::new(), options, label);
                        item.catalog = Some(family.clone());
                        item.preparation_blockers
                            .push(format!("官方家族准备失败，未安装：{error:#}"));
                        insert_item(&mut items, item);
                    }
                }
            }
        }
    }
    let cancelled = cancel.load(Ordering::Relaxed);
    if let Some(error) = inventory_error {
        for item in &mut items {
            item.preparation_blockers.push(error.clone());
        }
    }
    classify(&mut items, &installed);
    // Preflight only actionable installs: exact-installed items must remain Skip,
    // even though their target path/registry already exists.
    for item in &mut items {
        if item.action == BatchAction::Install
            && item.disposition == BatchDisposition::Ready
            && let Err(error) = backend.preflight_install(&item.faces[0], item.scope)
        {
            let reason = format!("不能安装：{error:#}");
            item.preparation_blockers.push(reason.clone());
            block(item, reason);
        }
    }
    progress(BatchProgress {
        message: if cancelled {
            "准备已取消"
        } else {
            "合并清单已准备，请确认全部物理文件及关联面"
        }
        .into(),
        completed: selections.len(),
        total: selections.len(),
    });
    let mut plan = BatchPlan {
        items,
        cancelled: cancelled || cancel.load(Ordering::Relaxed),
        installed,
        seal: String::new(),
    };
    plan.reseal();
    Ok(plan)
}

fn prepare_catalog(
    backend: &mut impl BatchBackend,
    family: &CatalogFamily,
    options: BatchOptions,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(DownloadProgress),
) -> Result<Vec<BatchItem>> {
    check_cancel(cancel)?;
    ensure!(!family.files.is_empty(), "官方家族没有可下载字体文件");
    let evidence = backend.download_family(family, cancel, progress)?;
    check_cancel(cancel)?;
    ensure!(
        evidence.len() == family.files.len(),
        "官方下载文件清单已变化，请重新选择家族"
    );
    let mut consumed = BTreeSet::new();
    let mut items = Vec::new();
    for file in &family.files {
        let (index, record) = evidence
            .iter()
            .enumerate()
            .find(|(i, record)| !consumed.contains(i) && record.download_url == file.download_url)
            .context("官方下载缺少确认清单中的文件")?;
        consumed.insert(index);
        ensure!(
            record.source_url == family.source_url
                && family.commit.as_deref() == Some(record.revision.as_str())
                && record.license_kind == family.license_kind
                && file
                    .sha256
                    .as_ref()
                    .is_none_or(|hash| hash.eq_ignore_ascii_case(&record.sha256)),
            "官方来源、版本或文件哈希与所选家族不一致"
        );
        let faces = backend.scan_file(&record.file_path, FontOrigin::Downloaded, cancel)?;
        ensure!(
            !faces.is_empty()
                && faces
                    .iter()
                    .all(|face| face.sha256.eq_ignore_ascii_case(&record.sha256)),
            "官方下载的物理文件发生变化"
        );
        for face in &faces {
            let assessment = font_core::license::assess(
                face,
                std::slice::from_ref(record),
                std::slice::from_ref(family),
            );
            ensure!(
                assessment.status == font_core::LicenseStatus::VerifiedOpen,
                "官方文件关联面 {} 的完整许可尚未核实：{}",
                face.face_index,
                assessment.reasons.join("；")
            );
        }
        let mut item = new_item(
            BatchAction::Install,
            record.file_path.clone(),
            options,
            format!("官方家族 {} / {}", family.name, file.path),
        );
        item.faces = faces;
        item.catalog = Some(family.clone());
        item.evidence = Some(record.clone());
        items.push(item);
    }
    Ok(items)
}

/// Call only after the user confirms this exact complete plan. Each callback is
/// emitted after a transaction finishes, including failures and skipped rows.
/// Cancellation prevents later transactions and never rolls back completed work.
pub fn execute_batch(
    backend: &mut impl BatchBackend,
    plan: &BatchPlan,
    cancel: &AtomicBool,
    mut callback: impl FnMut(BatchItemResult),
) -> BatchReport {
    let intact = plan.is_intact();
    let mut report = BatchReport::default();
    for (index, item) in plan.items.iter().enumerate() {
        let mut result = BatchItemResult {
            item_id: item.id.clone(),
            index,
            status: BatchResultStatus::Failed,
            message: String::new(),
            operation: None,
        };
        if !intact {
            result.message = "确认清单已变化，请重新准备并确认".into();
        } else if item.disposition != BatchDisposition::Ready {
            result.status = BatchResultStatus::Skipped;
            result.message = item.reasons.join("；");
        } else if plan.cancelled || cancel.load(Ordering::Relaxed) {
            result.status = BatchResultStatus::Cancelled;
            result.message = "已取消，未开始该文件；已完成项保留".into();
            report.cancelled = true;
        } else {
            match execute_item(backend, item, cancel) {
                Ok(Some(operation)) => {
                    result.status = if operation.status == OperationStatus::Completed {
                        BatchResultStatus::Succeeded
                    } else {
                        BatchResultStatus::Failed
                    };
                    result.message = operation.message.clone();
                    result.operation = Some(operation);
                }
                Ok(None) => {
                    result.status = BatchResultStatus::Skipped;
                    result.message = "执行前已核实相同物理文件处于目标状态，跳过".into();
                }
                Err(error) => {
                    if error.is::<BatchCancelled>() {
                        result.status = BatchResultStatus::Cancelled;
                        report.cancelled = true;
                    }
                    result.message = format!("{error:#}");
                }
            }
        }
        callback(result.clone());
        report.results.push(result);
    }
    report.cancelled |= plan.cancelled || cancel.load(Ordering::Relaxed);
    report
}

fn execute_item(
    backend: &mut impl BatchBackend,
    item: &BatchItem,
    cancel: &AtomicBool,
) -> Result<Option<OperationRecord>> {
    check_cancel(cancel)?;
    let first = item.faces.first().context("确认清单没有关联字体面")?;
    let installed = backend.installed_faces(cancel)?;
    check_cancel(cancel)?;
    if item.action == BatchAction::Uninstall
        && !installed
            .iter()
            .any(|face| path_key(&face.path) == path_key(&item.path))
    {
        return Ok(None);
    }
    let current = backend.scan_file(&item.path, first.origin, cancel)?;
    ensure!(
        same_faces(&current, &item.faces),
        "物理文件的哈希、版本、样式或关联面已变化，请重新确认"
    );
    match item.action {
        BatchAction::Install => {
            if exact_installed(item, &installed) {
                return Ok(None);
            }
            ensure!(
                installed_conflicts(item, &installed).is_empty(),
                "安装前出现同名、版本、样式或静态/可变冲突，请重新确认"
            );
            backend.preflight_install(first, item.scope)?;
            check_cancel(cancel)?;
            // No cancellation check inside the durable transaction.
            Ok(Some(backend.install(first, item.scope)?))
        }
        BatchAction::Uninstall => {
            let present: Vec<_> = installed
                .iter()
                .filter(|face| path_key(&face.path) == path_key(&item.path))
                .cloned()
                .collect();
            if present.is_empty() {
                return Ok(None);
            }
            ensure!(
                same_faces(&present, &item.faces),
                "已安装物理文件清单发生变化，请重新确认"
            );
            let actual_scope = backend.preflight_uninstall(first)?;
            ensure!(actual_scope == item.scope, "安装范围已变化，请重新确认");
            check_cancel(cancel)?;
            Ok(Some(backend.uninstall(first, item.keep_backup)?))
        }
    }
}

fn new_item(action: BatchAction, path: PathBuf, options: BatchOptions, label: String) -> BatchItem {
    BatchItem {
        id: String::new(),
        action,
        path,
        faces: Vec::new(),
        scope: options.install_scope,
        keep_backup: action == BatchAction::Install || options.keep_backup,
        disposition: BatchDisposition::Ready,
        reasons: Vec::new(),
        selection_labels: vec![label],
        catalog: None,
        evidence: None,
        preparation_blockers: Vec::new(),
    }
}
fn insert_item(items: &mut Vec<BatchItem>, mut item: BatchItem) {
    item.id = format!(
        "{:x}",
        Sha256::digest(
            format!(
                "{:?}:{:?}:{}:{}",
                item.action,
                item.scope,
                path_key(&item.path),
                if item.path.as_os_str().is_empty() {
                    item.catalog
                        .as_ref()
                        .map(|family| family.id.as_str())
                        .unwrap_or("")
                } else {
                    ""
                }
            )
            .as_bytes()
        )
    );
    if let Some(old) = items.iter_mut().find(|old| old.id == item.id) {
        if !same_faces(&old.faces, &item.faces) || old.keep_backup != item.keep_backup {
            old.preparation_blockers
                .push("重复选择的物理文件内容或备份选项不同，请重新确认".into());
        }
        old.preparation_blockers.extend(item.preparation_blockers);
        for label in item.selection_labels {
            if !old.selection_labels.contains(&label) {
                old.selection_labels.push(label);
            }
        }
    } else {
        items.push(item);
    }
}
fn classify(items: &mut [BatchItem], installed: &[FontFace]) {
    for item in items.iter_mut() {
        item.reasons = item.preparation_blockers.clone();
        item.disposition = if item.reasons.is_empty() {
            BatchDisposition::Ready
        } else {
            BatchDisposition::Blocked
        };
        if item.faces.is_empty() {
            block(item, "没有可核验的完整字体文件".into());
        }
        if item.disposition == BatchDisposition::Blocked {
            continue;
        }
        if item.action == BatchAction::Install {
            if exact_installed(item, installed) {
                item.disposition = BatchDisposition::Skip;
                item.reasons
                    .push("已安装 SHA-256 完全相同的物理文件，跳过".into());
            } else {
                for reason in installed_conflicts(item, installed) {
                    block(item, reason);
                }
            }
        } else if !installed
            .iter()
            .any(|face| path_key(&face.path) == path_key(&item.path))
        {
            item.disposition = BatchDisposition::Skip;
            item.reasons.push("该物理文件未安装，无需卸载".into());
        }
    }
    for left in 0..items.len() {
        for right in left + 1..items.len() {
            let a = &items[left];
            let b = &items[right];
            if a.path.as_os_str().is_empty() || b.path.as_os_str().is_empty() {
                continue;
            }
            let same_file = path_key(&a.path) == path_key(&b.path);
            let opposed = a.action != b.action && (same_file || same_hash(a, b));
            let scope_conflict = same_file && a.action == b.action && a.scope != b.scope;
            let name_conflict = a.action == BatchAction::Install
                && b.action == BatchAction::Install
                && !same_hash(a, b)
                && (destination_collision(a, b)
                    || a.faces
                        .iter()
                        .any(|x| b.faces.iter().any(|y| face_conflict(x, y).is_some())));
            if opposed || scope_conflict || name_conflict {
                let reason = if opposed {
                    "同一物理字体同时请求安装和卸载，禁止隐式替换"
                } else if scope_conflict {
                    "同一物理文件选择了不同安装范围，请分开确认"
                } else {
                    "本批存在同名不同版本、样式、静态/可变或目标文件名冲突，未自动替换"
                };
                block(&mut items[left], reason.into());
                block(&mut items[right], reason.into());
            } else if a.action == BatchAction::Install
                && b.action == BatchAction::Install
                && a.scope == b.scope
                && same_hash(a, b)
                && items[right].disposition == BatchDisposition::Ready
                && items[left].disposition == BatchDisposition::Ready
            {
                items[right].disposition = BatchDisposition::Skip;
                items[right]
                    .reasons
                    .push("与本批前项 SHA-256 完全相同，仅安装一次".into());
            }
        }
    }
    for item in items
        .iter_mut()
        .filter(|item| item.disposition == BatchDisposition::Ready)
    {
        item.reasons.push(
            match item.action {
                BatchAction::Install => "将安装完整物理文件及以上全部关联面；不覆盖或替换现有字体",
                BatchAction::Uninstall if item.keep_backup => {
                    "将卸载完整物理文件及以上全部关联面，保留恢复备份"
                }
                BatchAction::Uninstall => "将卸载完整物理文件及以上全部关联面；本次不保留恢复备份",
            }
            .into(),
        );
    }
}
fn exact_installed(item: &BatchItem, installed: &[FontFace]) -> bool {
    item.faces.first().is_some_and(|first| {
        valid_hash(&first.sha256)
            && installed
                .iter()
                .any(|known| known.sha256.eq_ignore_ascii_case(&first.sha256))
    })
}
fn installed_conflicts(item: &BatchItem, installed: &[FontFace]) -> Vec<String> {
    let mut reasons = BTreeSet::new();
    for face in &item.faces {
        for known in installed {
            if let Some(difference) = face_conflict(face, known) {
                reasons.insert(format!(
                    "{} 与已安装 {}（{}，{}）冲突：{}；不自动替换",
                    face.full_name,
                    known.full_name,
                    known.path.display(),
                    known.origin.label(),
                    difference
                ));
            }
        }
    }
    reasons.into_iter().collect()
}
fn face_conflict(a: &FontFace, b: &FontFace) -> Option<String> {
    if valid_hash(&a.sha256) && a.sha256.eq_ignore_ascii_case(&b.sha256) {
        return None;
    }
    let equal = |x: &str, y: &str| {
        let key = name_key(x);
        !key.is_empty() && key == name_key(y)
    };
    let same_family = equal(&a.family, &b.family);
    let named = equal(&a.full_name, &b.full_name)
        || equal(&a.postscript_name, &b.postscript_name)
        || (same_family && equal(&a.subfamily, &b.subfamily));
    if !(named || same_family && (a.is_variable != b.is_variable || a.version != b.version)) {
        return None;
    }
    let mut differences = Vec::new();
    if a.version != b.version {
        differences.push(format!("版本 {} / {}", a.version, b.version));
    }
    if a.subfamily != b.subfamily {
        differences.push(format!("样式 {} / {}", a.subfamily, b.subfamily));
    }
    if a.is_variable != b.is_variable {
        differences.push("静态与可变形态不同".into());
    }
    if differences.is_empty() {
        differences.push("名称相同但物理 SHA-256 不同".into());
    }
    Some(differences.join("、"))
}
fn destination_collision(a: &BatchItem, b: &BatchItem) -> bool {
    a.scope == b.scope
        && a.path
            .file_name()
            .zip(b.path.file_name())
            .is_some_and(|(x, y)| {
                x.to_string_lossy()
                    .eq_ignore_ascii_case(&y.to_string_lossy())
            })
}
fn same_hash(a: &BatchItem, b: &BatchItem) -> bool {
    a.faces
        .first()
        .zip(b.faces.first())
        .is_some_and(|(x, y)| valid_hash(&x.sha256) && x.sha256.eq_ignore_ascii_case(&y.sha256))
}
fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
fn block(item: &mut BatchItem, reason: String) {
    item.disposition = BatchDisposition::Blocked;
    if !item.reasons.contains(&reason) {
        item.reasons.push(reason);
    }
}
fn name_key(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn path_key(path: &Path) -> String {
    let absolute = std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    absolute
        .to_string_lossy()
        .replace(char::from(92), "/")
        .trim_start_matches("//?/")
        .to_lowercase()
}
fn selection_label(selection: &BatchSelection) -> String {
    match selection {
        BatchSelection::InstallLocal(face) | BatchSelection::UninstallLocal(face) => {
            format!("{} / {}", face.family, face.subfamily)
        }
        BatchSelection::InstallCatalog(family) => format!("官方家族 {}", family.name),
    }
}
fn face_identity(face: &FontFace) -> String {
    // Origins and database ids can change after installation. Physical path, all
    // metadata, hash and face index must still match the displayed confirmation.
    let mut face = face.clone();
    face.id.clear();
    face.origin = FontOrigin::Folder;
    face.path = PathBuf::from(path_key(&face.path));
    serde_json::to_string(&face).expect("FontFace serialization is infallible")
}
fn same_faces(a: &[FontFace], b: &[FontFace]) -> bool {
    let keys = |faces: &[FontFace]| faces.iter().map(face_identity).collect::<BTreeSet<_>>();
    !a.is_empty() && a.len() == b.len() && keys(a) == keys(b)
}
fn plan_seal(items: &[BatchItem], cancelled: bool) -> String {
    format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(items, cancelled)).expect("plan serialization is infallible")
        )
    )
}
#[derive(Debug)]
struct BatchCancelled;
impl std::fmt::Display for BatchCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("批量操作已取消，已完成项保留")
    }
}
impl std::error::Error for BatchCancelled {}
fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(BatchCancelled.into());
    }
    Ok(())
}
fn scan_complete_file(
    path: &Path,
    origin: FontOrigin,
    cancel: &AtomicBool,
) -> Result<Vec<FontFace>> {
    check_cancel(cancel)?;
    ensure!(
        std::fs::symlink_metadata(path)?.is_file(),
        "字体必须是常规物理文件"
    );
    let report = font_core::scan::scan_paths(&[(path.to_path_buf(), origin)], cancel);
    check_cancel(cancel)?;
    ensure!(
        report.completed && report.issues.is_empty() && !report.faces.is_empty(),
        "无法完整读取字体集合：{}",
        report.issues.join("；")
    );
    let first = &report.faces[0];
    ensure!(
        valid_hash(&first.sha256)
            && report
                .faces
                .iter()
                .all(|face| path_key(&face.path) == path_key(path) && face.sha256 == first.sha256),
        "物理字体扫描结果不一致"
    );
    Ok(report.faces)
}

#[cfg(test)]
mod tests {
    use super::*;
    use font_core::AppPaths;
    use font_platform::OperationKind;
    use font_sources::OfficialFontTransport;
    use std::{
        collections::BTreeMap,
        fs,
        sync::{Arc, atomic::AtomicU64},
        time::{SystemTime, UNIX_EPOCH},
    };

    // This adapter never calls FontManager, GDI, the registry, or standard font roots.
    struct MockBatch {
        root: PathBuf,
        installed: Vec<FontFace>,
        sources: Option<Sources>,
        download_override: Option<Vec<LicenseEvidence>>,
        mutations: Vec<(BatchAction, PathBuf, InstallScope, bool)>,
        fail_names: BTreeSet<String>,
        unreadable_inventory: bool,
        cancel_during_transaction: Option<Arc<AtomicBool>>,
    }
    impl BatchBackend for MockBatch {
        fn installed_faces(&mut self, cancel: &AtomicBool) -> Result<Vec<FontFace>> {
            check_cancel(cancel)?;
            ensure!(!self.unreadable_inventory, "injected incomplete inventory");
            Ok(self.installed.clone())
        }
        fn download_family(
            &mut self,
            family: &CatalogFamily,
            cancel: &AtomicBool,
            progress: &mut dyn FnMut(DownloadProgress),
        ) -> Result<Vec<LicenseEvidence>> {
            if let Some(records) = &self.download_override {
                return Ok(records.clone());
            }
            let progress = RefCell::new(progress);
            self.sources
                .as_ref()
                .context("injected download failure")?
                .download(family, cancel, |p| (progress.borrow_mut())(p))
        }
        fn preflight_install(&mut self, face: &FontFace, scope: InstallScope) -> Result<()> {
            ensure!(
                !self
                    .root
                    .join(scope_name(scope))
                    .join(face.path.file_name().unwrap())
                    .exists(),
                "injected target collision"
            );
            Ok(())
        }
        fn preflight_uninstall(&mut self, face: &FontFace) -> Result<InstallScope> {
            for scope in [InstallScope::User, InstallScope::Global] {
                if path_key(face.path.parent().unwrap())
                    == path_key(&self.root.join(scope_name(scope)))
                {
                    return Ok(scope);
                }
            }
            anyhow::bail!("not installed in temporary roots")
        }
        fn install(&mut self, face: &FontFace, scope: InstallScope) -> Result<OperationRecord> {
            self.mutations
                .push((BatchAction::Install, face.path.clone(), scope, true));
            if let Some(cancel) = &self.cancel_during_transaction {
                cancel.store(true, Ordering::Relaxed);
            }
            ensure!(
                !self
                    .fail_names
                    .contains(face.path.file_name().unwrap().to_str().unwrap()),
                "injected transaction failure"
            );
            let actual = scan_complete_file(&face.path, face.origin, &AtomicBool::new(false))?;
            ensure!(actual[0].sha256 == face.sha256, "changed transaction input");
            let target = self
                .root
                .join(scope_name(scope))
                .join(face.path.file_name().unwrap());
            fs::copy(&face.path, &target)?;
            let origin = if scope == InstallScope::User {
                FontOrigin::UserInstalled
            } else {
                FontOrigin::SystemInstalled
            };
            self.installed.extend(scan_complete_file(
                &target,
                origin,
                &AtomicBool::new(false),
            )?);
            Ok(record(
                OperationKind::Install,
                scope,
                target,
                face.sha256.clone(),
                true,
            ))
        }
        fn uninstall(&mut self, face: &FontFace, keep_backup: bool) -> Result<OperationRecord> {
            let scope = self.preflight_uninstall(face)?;
            self.mutations.push((
                BatchAction::Uninstall,
                face.path.clone(),
                scope,
                keep_backup,
            ));
            let current = scan_complete_file(&face.path, face.origin, &AtomicBool::new(false))?;
            ensure!(
                current[0].sha256 == face.sha256,
                "changed transaction input"
            );
            fs::remove_file(&face.path)?;
            self.installed
                .retain(|known| path_key(&known.path) != path_key(&face.path));
            Ok(record(
                OperationKind::Uninstall,
                scope,
                face.path.clone(),
                face.sha256.clone(),
                keep_backup,
            ))
        }
    }
    fn scope_name(scope: InstallScope) -> &'static str {
        if scope == InstallScope::User {
            "user"
        } else {
            "global"
        }
    }
    fn record(
        kind: OperationKind,
        scope: InstallScope,
        path: PathBuf,
        sha256: String,
        backup: bool,
    ) -> OperationRecord {
        OperationRecord {
            id: "mock-operation".into(),
            created_at: "2026-12-08T00:00:00Z".into(),
            kind,
            scope,
            status: OperationStatus::Completed,
            path,
            sha256,
            backup_path: backup.then(|| PathBuf::from("mock-backup")),
            registry_entries: Vec::new(),
            replacement_sha256: None,
            replacement_registry_entries: Vec::new(),
            quarantine_path: None,
            removed_resource_count: 0,
            related_record_id: None,
            message: "mock completed".into(),
        }
    }
    struct Fixture {
        root: PathBuf,
        backend: MockBatch,
    }
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "font-manager-batch-{}-{nonce}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(root.join("user")).unwrap();
            fs::create_dir(root.join("global")).unwrap();
            let backend = MockBatch {
                root: root.clone(),
                installed: Vec::new(),
                sources: None,
                download_override: None,
                mutations: Vec::new(),
                fail_names: BTreeSet::new(),
                unreadable_inventory: false,
                cancel_during_transaction: None,
            };
            Self { root, backend }
        }
        fn face(
            &self,
            name: &str,
            family: &str,
            style: &str,
            version: &str,
            variable: bool,
        ) -> FontFace {
            let path = self.root.join(name);
            fs::write(&path, font_bytes(family, style, version, variable)).unwrap();
            scan_complete_file(&path, FontOrigin::Folder, &AtomicBool::new(false))
                .unwrap()
                .remove(0)
        }
        fn install_fixture(&mut self, source: &FontFace, scope: InstallScope) -> Vec<FontFace> {
            let target = self
                .root
                .join(scope_name(scope))
                .join(source.path.file_name().unwrap());
            fs::copy(&source.path, &target).unwrap();
            let faces = scan_complete_file(
                &target,
                if scope == InstallScope::User {
                    FontOrigin::UserInstalled
                } else {
                    FontOrigin::SystemInstalled
                },
                &AtomicBool::new(false),
            )
            .unwrap();
            self.backend.installed.extend(faces.clone());
            faces
        }
        fn plan(&mut self, selections: &[BatchSelection]) -> BatchPlan {
            let inventory = self.backend.installed.clone();
            prepare_batch(
                &mut self.backend,
                selections,
                &inventory,
                BatchOptions::default(),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap()
        }
        fn official(&mut self, bytes: Vec<u8>) -> CatalogFamily {
            let paths = AppPaths::new(self.root.join("download-cache"));
            let sources = Sources::new(paths.clone()).unwrap();
            let family = sources
                .load_catalog()
                .unwrap()
                .into_iter()
                .find(|f| f.name == "ZCOOL KuaiLe")
                .unwrap();
            let transport = OfficialAssets(BTreeMap::from([
                (
                    family.license_url.clone(),
                    include_bytes!("../../font-core/tests/fixtures/zcool-kuaile-OFL.txt").to_vec(),
                ),
                (family.files[0].download_url.clone(), bytes),
            ]));
            self.backend.sources =
                Some(Sources::with_transport(paths, Arc::new(transport)).unwrap());
            family
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    struct OfficialAssets(BTreeMap<String, Vec<u8>>);
    impl OfficialFontTransport for OfficialAssets {
        fn fetch(&self, url: &str, _: &AtomicBool, _: u64) -> Result<Vec<u8>> {
            self.0.get(url).cloned().context("unexpected offline asset")
        }
    }
    fn font_bytes(family: &str, style: &str, version: &str, variable: bool) -> Vec<u8> {
        let full = format!("{family} {style}");
        let ps = full.replace(' ', "");
        let entries = [
            (1u16, family),
            (2, style),
            (4, full.as_str()),
            (5, version),
            (6, ps.as_str()),
        ];
        let mut names = vec![0; 6 + entries.len() * 12];
        names[2..4].copy_from_slice(&(entries.len() as u16).to_be_bytes());
        names[4..6].copy_from_slice(&((6 + entries.len() * 12) as u16).to_be_bytes());
        let mut strings = Vec::new();
        for (i, (id, text)) in entries.iter().enumerate() {
            let encoded: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
            for (j, value) in [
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
                let pos = 6 + i * 12 + j * 2;
                names[pos..pos + 2].copy_from_slice(&value.to_be_bytes());
            }
            strings.extend(encoded);
        }
        names.extend(strings);
        let mut head = vec![0; 54];
        head[12..16].copy_from_slice(&0x5f0f3cf5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut hhea = vec![0; 36];
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes());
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
    fn collection(fonts: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = vec![0; 12 + fonts.len() * 4];
        bytes[..4].copy_from_slice(b"ttcf");
        bytes[4..8].copy_from_slice(&0x00010000u32.to_be_bytes());
        bytes[8..12].copy_from_slice(&(fonts.len() as u32).to_be_bytes());
        for (i, font) in fonts.iter().enumerate() {
            let base = bytes.len() as u32;
            bytes[12 + i * 4..16 + i * 4].copy_from_slice(&base.to_be_bytes());
            let mut font = font.clone();
            let count = u16::from_be_bytes([font[4], font[5]]) as usize;
            for table in 0..count {
                let at = 12 + table * 16 + 8;
                let offset = u32::from_be_bytes(font[at..at + 4].try_into().unwrap());
                font[at..at + 4].copy_from_slice(&(offset + base).to_be_bytes());
            }
            bytes.extend(font);
        }
        bytes
    }
    #[test]
    fn collection_selection_merges_all_faces_and_preserves_real_global_scope() {
        let mut f = Fixture::new();
        let path = f.root.join("family.ttc");
        fs::write(
            &path,
            collection(&[
                font_bytes("Batch Family", "Regular", "1", false),
                font_bytes("Batch Family", "Bold", "1", false),
            ]),
        )
        .unwrap();
        let face = scan_complete_file(&path, FontOrigin::Folder, &AtomicBool::new(false))
            .unwrap()
            .remove(0);
        let installed = f.install_fixture(&face, InstallScope::Global);
        let plan = f.plan(&[
            BatchSelection::UninstallLocal(installed[0].clone()),
            BatchSelection::UninstallLocal(installed[1].clone()),
        ]);
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].faces.len(), 2);
        assert_eq!(plan.items[0].selection_labels.len(), 2);
        assert_eq!(plan.items[0].scope, InstallScope::Global);
        assert!(plan.items[0].keep_backup);
        assert!(f.backend.mutations.is_empty());
        let report = execute_batch(&mut f.backend, &plan, &AtomicBool::new(false), |_| {});
        assert_eq!(report.results[0].status, BatchResultStatus::Succeeded);
        assert_eq!(f.backend.mutations.len(), 1);
        assert!(f.backend.installed.is_empty());
    }
    #[test]
    fn exact_hash_skips_but_family_name_alone_does_not() {
        let mut f = Fixture::new();
        let exact = f.face("exact.ttf", "Batch Family", "Regular", "1", false);
        f.install_fixture(&exact, InstallScope::User);
        let another_style = f.face("bold.ttf", "Batch Family", "Bold", "1", false);
        let plan = f.plan(&[
            BatchSelection::InstallLocal(exact),
            BatchSelection::InstallLocal(another_style),
        ]);
        assert_eq!(plan.items[0].disposition, BatchDisposition::Skip);
        assert_eq!(plan.items[1].disposition, BatchDisposition::Ready);
    }
    #[test]
    fn installed_version_style_and_variable_collisions_are_explicitly_blocked() {
        for (style, version, variable, reason) in [
            ("Regular", "2", false, "版本"),
            ("Bold", "1", false, "样式"),
            ("Regular", "1", true, "静态"),
        ] {
            let mut f = Fixture::new();
            let old = f.face("old.ttf", "Batch Family", "Regular", "1", false);
            f.install_fixture(&old, InstallScope::Global);
            let mut new = f.face("new.ttf", "Batch Family", style, version, variable);
            // Same registry/full name with differing style metadata is also a conflict.
            if reason == "样式" {
                new.full_name = "Batch Family Regular".into();
            }
            if reason == "样式" {
                let installed = &f.backend.installed[0];
                assert!(face_conflict(&new, installed).unwrap().contains(reason));
                continue;
            }
            let plan = f.plan(&[BatchSelection::InstallLocal(new)]);
            assert_eq!(plan.items[0].disposition, BatchDisposition::Blocked);
            assert!(plan.items[0].reasons.join(";").contains(reason));
            assert!(f.backend.mutations.is_empty());
        }
    }
    #[test]
    fn merge_deduplicates_physical_paths_and_blocks_incompatible_versions() {
        let mut f = Fixture::new();
        let one = f.face("one.ttf", "Batch Family", "Regular", "1", false);
        let mut plan = f.plan(&[BatchSelection::InstallLocal(one.clone())]);
        let duplicate = f.plan(&[BatchSelection::InstallLocal(one)]);
        plan.merge(duplicate);
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.ready_count(), 1);
        let two = f.face("two.ttf", "Batch Family", "Regular", "2", false);
        plan.merge(f.plan(&[BatchSelection::InstallLocal(two)]));
        assert_eq!(plan.items.len(), 2);
        assert!(
            plan.items
                .iter()
                .all(|i| i.disposition == BatchDisposition::Blocked)
        );
    }
    #[test]
    fn opposing_operations_never_become_an_implicit_replacement() {
        let mut f = Fixture::new();
        let face = f.face("one.ttf", "Batch Family", "Regular", "1", false);
        let installed = f.install_fixture(&face, InstallScope::User).remove(0);
        let plan = f.plan(&[
            BatchSelection::InstallLocal(face),
            BatchSelection::UninstallLocal(installed),
        ]);
        assert!(
            plan.items
                .iter()
                .all(|i| i.disposition == BatchDisposition::Blocked)
        );
        let report = execute_batch(&mut f.backend, &plan, &AtomicBool::new(false), |_| {});
        assert!(
            report
                .results
                .iter()
                .all(|r| r.status == BatchResultStatus::Skipped)
        );
        assert!(f.backend.mutations.is_empty());
    }
    #[test]
    fn cancelled_callback_keeps_completed_item_and_emits_each_remaining_result() {
        let mut f = Fixture::new();
        let a = f.face("a.ttf", "Family A", "Regular", "1", false);
        let b = f.face("b.ttf", "Family B", "Regular", "1", false);
        let plan = f.plan(&[
            BatchSelection::InstallLocal(a),
            BatchSelection::InstallLocal(b),
        ]);
        let cancel = AtomicBool::new(false);
        let mut callbacks = Vec::new();
        let report = execute_batch(&mut f.backend, &plan, &cancel, |r| {
            callbacks.push(r.status);
            cancel.store(true, Ordering::Relaxed);
        });
        assert_eq!(
            callbacks,
            vec![BatchResultStatus::Succeeded, BatchResultStatus::Cancelled]
        );
        assert!(report.cancelled);
        assert_eq!(f.backend.mutations.len(), 1);
        assert_eq!(f.backend.installed.len(), 1);
    }
    #[test]
    fn in_flight_transaction_finishes_even_when_it_requests_cancel() {
        let mut f = Fixture::new();
        let a = f.face("a.ttf", "Family A", "Regular", "1", false);
        let b = f.face("b.ttf", "Family B", "Regular", "1", false);
        let plan = f.plan(&[
            BatchSelection::InstallLocal(a),
            BatchSelection::InstallLocal(b),
        ]);
        let cancel = Arc::new(AtomicBool::new(false));
        f.backend.cancel_during_transaction = Some(cancel.clone());
        let report = execute_batch(&mut f.backend, &plan, &cancel, |_| {});
        assert_eq!(report.results[0].status, BatchResultStatus::Succeeded);
        assert_eq!(report.results[1].status, BatchResultStatus::Cancelled);
        assert_eq!(f.backend.installed.len(), 1);
    }
    #[test]
    fn in_flight_failure_is_not_hidden_as_cancellation() {
        let mut f = Fixture::new();
        let a = f.face("a.ttf", "Family A", "Regular", "1", false);
        let b = f.face("b.ttf", "Family B", "Regular", "1", false);
        let plan = f.plan(&[
            BatchSelection::InstallLocal(a),
            BatchSelection::InstallLocal(b),
        ]);
        let cancel = Arc::new(AtomicBool::new(false));
        f.backend.cancel_during_transaction = Some(cancel.clone());
        f.backend.fail_names.insert("a.ttf".into());
        let report = execute_batch(&mut f.backend, &plan, &cancel, |_| {});
        assert_eq!(report.results[0].status, BatchResultStatus::Failed);
        assert_eq!(report.results[1].status, BatchResultStatus::Cancelled);
    }
    #[test]
    fn item_failure_does_not_stop_independent_confirmed_items() {
        let mut f = Fixture::new();
        let a = f.face("a.ttf", "Family A", "Regular", "1", false);
        let b = f.face("b.ttf", "Family B", "Regular", "1", false);
        let plan = f.plan(&[
            BatchSelection::InstallLocal(a),
            BatchSelection::InstallLocal(b),
        ]);
        f.backend.fail_names.insert("a.ttf".into());
        let report = execute_batch(&mut f.backend, &plan, &AtomicBool::new(false), |_| {});
        assert_eq!(report.results[0].status, BatchResultStatus::Failed);
        assert_eq!(report.results[1].status, BatchResultStatus::Succeeded);
    }
    #[test]
    fn changed_collection_or_confirmed_plan_cannot_add_unconfirmed_faces() {
        let mut f = Fixture::new();
        let a = f.face("a.ttf", "Family A", "Regular", "1", false);
        let mut plan = f.plan(&[BatchSelection::InstallLocal(a.clone())]);
        fs::write(
            &a.path,
            collection(&[
                font_bytes("Family A", "Regular", "1", false),
                font_bytes("Unconfirmed Family", "Regular", "1", false),
            ]),
        )
        .unwrap();
        let report = execute_batch(&mut f.backend, &plan, &AtomicBool::new(false), |_| {});
        assert_eq!(report.results[0].status, BatchResultStatus::Failed);
        assert!(f.backend.mutations.is_empty());
        plan.items[0].faces.push(a);
        let report = execute_batch(&mut f.backend, &plan, &AtomicBool::new(false), |_| {});
        assert!(report.results[0].message.contains("清单已变化"));
        assert!(f.backend.mutations.is_empty());
    }
    #[test]
    fn fresh_installed_conflict_after_confirmation_blocks_the_operation() {
        let mut f = Fixture::new();
        let a = f.face("a.ttf", "Family A", "Regular", "1", false);
        let plan = f.plan(&[BatchSelection::InstallLocal(a)]);
        let conflict = f.face("conflict.ttf", "Family A", "Regular", "2", false);
        f.install_fixture(&conflict, InstallScope::User);
        let report = execute_batch(&mut f.backend, &plan, &AtomicBool::new(false), |_| {});
        assert_eq!(report.results[0].status, BatchResultStatus::Failed);
        assert!(f.backend.mutations.is_empty());
    }
    #[test]
    fn uninstall_without_backup_is_per_item_and_never_changes_default() {
        let mut f = Fixture::new();
        let a = f.face("a.ttf", "Family A", "Regular", "1", false);
        let a = f.install_fixture(&a, InstallScope::User).remove(0);
        let plan = prepare_batch(
            &mut f.backend,
            &[BatchSelection::UninstallLocal(a)],
            &[],
            BatchOptions {
                keep_backup: false,
                ..BatchOptions::default()
            },
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
        let report = execute_batch(&mut f.backend, &plan, &AtomicBool::new(false), |_| {});
        assert_eq!(report.results[0].status, BatchResultStatus::Succeeded);
        assert!(!f.backend.mutations[0].3);
        assert!(BatchOptions::default().keep_backup);
    }
    #[test]
    fn incomplete_inventory_and_failed_download_remain_visible_blocked_rows() {
        let mut f = Fixture::new();
        let a = f.face("a.ttf", "Family A", "Regular", "1", false);
        f.backend.unreadable_inventory = true;
        let family = f.official(font_bytes("ZCOOL KuaiLe", "Regular", "1", false));
        f.backend.sources = None;
        let plan = f.plan(&[
            BatchSelection::InstallLocal(a),
            BatchSelection::InstallCatalog(family),
        ]);
        assert_eq!(plan.items.len(), 2);
        assert!(
            plan.items
                .iter()
                .all(|i| i.disposition == BatchDisposition::Blocked)
        );
        assert!(plan.items[1].reasons.join(";").contains("download failure"));
    }
    #[test]
    fn official_family_download_is_read_only_and_lists_every_collection_face() {
        let mut f = Fixture::new();
        let family = f.official(collection(&[
            font_bytes("ZCOOL KuaiLe", "Regular", "1", false),
            font_bytes("ZCOOL KuaiLe", "Bold", "1", false),
        ]));
        let mut plan = f.plan(&[BatchSelection::InstallCatalog(family.clone())]);
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].faces.len(), 2);
        assert_eq!(plan.ready_count(), 1);
        assert!(f.backend.mutations.is_empty());
        assert_eq!(plan.items[0].scope, InstallScope::User);
        let local = plan.items[0].faces[1].clone();
        plan.merge(f.plan(&[BatchSelection::InstallLocal(local)]));
        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].selection_labels.len(), 2);
        let report = execute_batch(&mut f.backend, &plan, &AtomicBool::new(false), |_| {});
        assert_eq!(report.results[0].status, BatchResultStatus::Succeeded);
        assert_eq!(f.backend.mutations.len(), 1);
        assert_eq!(f.backend.installed.len(), 2);
    }
    #[test]
    fn changed_official_manifest_or_prepared_bytes_never_expands_execution() {
        let mut f = Fixture::new();
        let family = f.official(font_bytes("ZCOOL KuaiLe", "Regular", "1", false));
        let plan = f.plan(&[BatchSelection::InstallCatalog(family.clone())]);
        let evidence = plan.items[0].evidence.clone().unwrap();
        f.backend.download_override = Some(vec![evidence.clone(), evidence]);
        let changed = f.plan(&[BatchSelection::InstallCatalog(family)]);
        assert_eq!(changed.items[0].disposition, BatchDisposition::Blocked);
        assert!(changed.items[0].reasons.join(";").contains("清单已变化"));
        fs::write(
            &plan.items[0].path,
            font_bytes("ZCOOL KuaiLe", "Regular", "2", false),
        )
        .unwrap();
        let report = execute_batch(&mut f.backend, &plan, &AtomicBool::new(false), |_| {});
        assert_eq!(report.results[0].status, BatchResultStatus::Failed);
        assert!(f.backend.mutations.is_empty());
    }
    #[test]
    fn cancelled_preparation_cannot_execute_its_partial_plan() {
        let mut f = Fixture::new();
        let a = f.face("a.ttf", "Family A", "Regular", "1", false);
        let cancel = AtomicBool::new(false);
        let plan = prepare_batch(
            &mut f.backend,
            &[BatchSelection::InstallLocal(a)],
            &[],
            BatchOptions::default(),
            &cancel,
            |p| {
                if p.completed == p.total {
                    cancel.store(true, Ordering::Relaxed)
                }
            },
        )
        .unwrap();
        cancel.store(false, Ordering::Relaxed);
        // A progress callback can cancel at the final boundary too; a cancelled
        // operation must not be rearmed simply by clearing the worker flag.
        assert!(plan.cancelled);
        let report = execute_batch(&mut f.backend, &plan, &cancel, |_| {});
        assert!(report.cancelled);
        assert!(f.backend.mutations.is_empty());
    }
    #[test]
    fn merged_plan_never_upgrades_a_preparation_blocker() {
        let mut f = Fixture::new();
        let a = f.face("a.ttf", "Family A", "Regular", "1", false);
        let mut stale = a.clone();
        stale.version = "old".into();
        let mut plan = f.plan(&[BatchSelection::InstallLocal(stale)]);
        let valid = f.plan(&[BatchSelection::InstallLocal(a)]);
        plan.merge(valid);
        assert_eq!(plan.items[0].disposition, BatchDisposition::Blocked);
        assert!(plan.items[0].reasons.join(";").contains("已变化"));
    }
}

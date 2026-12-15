//! File-scoped permanent operations. The unelevated process owns the history and
//! backups. The Windows worker derives every destination from a known folder.
use crate::{Resources, Windows, permanent};
use anyhow::{Context, Result, bail, ensure};
use fm_core::{AppPaths, FontFace, FontOrigin, Library, OperationEntry, project, scan};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum InstallScope {
    User,
    Global,
}
impl InstallScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "当前用户",
            Self::Global => "所有用户 · 管理员",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Global => "global",
        }
    }
    pub fn from_origin(origin: FontOrigin) -> Option<Self> {
        match origin {
            FontOrigin::UserInstalled => Some(Self::User),
            FontOrigin::SystemInstalled => Some(Self::Global),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FontFile {
    pub path: PathBuf,
    pub sha: String,
}
impl FontFile {
    fn read(&self) -> Result<Vec<u8>> {
        let bytes = scan::read_regular(&self.path)?;
        ensure!(scan::digest(&bytes) == self.sha, "文件已变化，请刷新后重试");
        Ok(bytes)
    }
    fn faces(&self, bytes: &[u8]) -> Result<Vec<FontFace>> {
        scan::parse_bytes(
            &self.path,
            &scan::font_extension(&self.path).context("无效字体格式")?,
            FontOrigin::Folder,
            bytes,
        )
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub scope: InstallScope,
    pub old: Option<FontFile>,
    pub new: Option<FontFile>,
    name: String,
    restore: bool,
}
pub fn same_style(a: &FontFace, b: &FontFace) -> bool {
    a.subfamily.to_lowercase() == b.subfamily.to_lowercase()
        && a.weight == b.weight
        && std::iter::once(&a.family).chain(&a.aliases).any(|n| {
            !n.trim().is_empty()
                && std::iter::once(&b.family)
                    .chain(&b.aliases)
                    .any(|m| m.to_lowercase() == n.to_lowercase())
        })
}
fn filename(p: &Path) -> Result<String> {
    Ok(p.file_name()
        .and_then(|n| n.to_str())
        .context("文件名无效")?
        .to_owned())
}
impl Plan {
    pub fn kind(&self) -> &'static str {
        if self.restore {
            "恢复"
        } else if self.new.is_none() {
            "卸载"
        } else if self.old.is_some() {
            "替换"
        } else {
            "安装"
        }
    }
    pub fn prepare(
        lib: &Library,
        id: &str,
        scope: InstallScope,
        remove: bool,
    ) -> Result<Option<Self>> {
        let f = lib.faces.get(id).context("未找到字面")?;
        let source = FontFile {
            path: f.path.clone(),
            sha: f.sha256.clone(),
        };
        let mut targets = Vec::new();
        let incoming: Vec<_> = lib
            .faces
            .values()
            .filter(|face| face.sha256 == f.sha256)
            .collect();
        let matching: std::collections::HashSet<_> = lib
            .faces
            .values()
            .filter(|face| {
                lib.installed(&face.sha256) && incoming.iter().any(|n| same_style(n, face))
            })
            .map(|face| &face.sha256)
            .collect();
        for (hash, locations) in &lib.locations {
            for (path, origin) in locations {
                let Some(installed) = InstallScope::from_origin(*origin) else {
                    continue;
                };
                if remove {
                    if installed != scope || hash != &f.sha256 {
                        continue;
                    }
                } else {
                    if hash == &f.sha256 {
                        return Ok(None);
                    }
                    if !matching.contains(hash) {
                        continue;
                    }
                }
                targets.push((
                    installed,
                    FontFile {
                        path: path.clone(),
                        sha: hash.clone(),
                    },
                ));
            }
        }
        ensure!(targets.len() <= 1, "涉及多份已安装文件，请先分别处理冲突");
        ensure!(!remove || !targets.is_empty(), "对应范围内没有已安装文件");
        let (scope, old) = targets.pop().map_or((scope, None), |(s, v)| (s, Some(v)));
        let mut name = filename(&source.path)?;
        if let Some(prev) = &old
            && scan::font_extension(&prev.path) == scan::font_extension(&source.path)
        {
            name = filename(&prev.path)?;
        }
        if let Some(prev) = &old {
            ensure!(
                !permanent::protected(&prev.path),
                "系统保护字体或无法核对所有者，请使用 Windows 维护"
            );
        }
        Ok(Some(Self {
            scope,
            old,
            new: (!remove).then_some(source),
            name,
            restore: false,
        }))
    }
    pub fn target(&self) -> Result<PathBuf> {
        Ok(permanent::font_root(self.scope)?.join(&self.name))
    }
    pub fn restore(entry: &Record) -> Result<Self> {
        Self::restore_in(entry, permanent::font_root)
    }
    fn restore_in(
        entry: &Record,
        root: impl FnOnce(InstallScope) -> Result<PathBuf>,
    ) -> Result<Self> {
        let op = &entry.operation;
        let path = op.backup_path.clone().context("无备份")?;
        let sha = scan::digest(&project::backup_bytes(op)?);
        let scope = match op.scope.as_str() {
            "user" | "User" => InstallScope::User,
            "global" | "Global" => InstallScope::Global,
            _ => bail!("旧备份范围不明，请导出后手动选择安装范围"),
        };
        let name = filename(&path)?;
        let old = match &entry.installed {
            Some(installed) if installed.path.try_exists()? => {
                ensure!(
                    installed.path.parent() == Some(root(scope)?.as_path()),
                    "历史文件不在原安装位置"
                );
                installed.read()?;
                Some(installed.clone())
            }
            _ => None,
        };
        Ok(Self {
            scope,
            old,
            new: Some(FontFile { path, sha }),
            name,
            restore: true,
        })
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub operation: OperationEntry,
    pub installed: Option<FontFile>,
    pub summary: String,
}
fn changes(p: &AppPaths) -> PathBuf {
    p.root.join("v3/changes")
}
pub fn history(p: &AppPaths) -> Result<Vec<Record>> {
    let dir = changes(p);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut rows = vec![];
    for file in fs::read_dir(dir)? {
        let file = file?;
        if !file.file_type()?.is_dir()
            || scan::is_reparse_or_symlink(&fs::symlink_metadata(file.path())?)
        {
            continue;
        }
        let path = file.path().join("entry.json");
        if !path.is_file() {
            continue;
        }
        let record: Record = serde_json::from_slice(&fs::read(&path)?)?;
        ensure!(
            file.file_name() == std::ffi::OsStr::new(&record.operation.id),
            "操作记录与目录不一致"
        );
        rows.push(record);
    }
    rows.sort_by(|a, b| b.operation.created_at.cmp(&a.operation.created_at));
    Ok(rows)
}
fn save_record(dir: &Path, record: &Record) -> Result<()> {
    let tmp = dir.join(format!("{}.tmp", Uuid::new_v4()));
    project::write_new(&tmp, &serde_json::to_vec_pretty(record)?)?;
    Ok(fs::rename(tmp, dir.join("entry.json"))?)
}
pub fn clear_backup(paths: &AppPaths, record: &Record) -> Result<()> {
    let mut row = record.clone();
    let dir = changes(paths).join(Uuid::parse_str(&row.operation.id)?.to_string());
    ensure!(
        !scan::is_reparse_or_symlink(&fs::symlink_metadata(changes(paths))?),
        "备份根目录已改变"
    );
    let file = row.operation.backup_path.take().context("没有备份")?;
    ensure!(
        file.parent() == Some(dir.as_path())
            && scan::font_extension(&file).is_some()
            && !scan::is_reparse_or_symlink(&fs::symlink_metadata(&dir)?),
        "仅可清理本应用的备份"
    );
    project::backup_bytes(&record.operation)?;
    fs::remove_file(file)?;
    save_record(&dir, &row)
}
pub fn execute(paths: &AppPaths, plan: &Plan, summary: String) -> Result<()> {
    ensure!(
        std::env::var_os("FONTMANAGER_DATA_DIR").is_none(),
        "隔离资料模式禁用永久装卸"
    );
    let id = Uuid::new_v4().to_string();
    let dir = changes(paths).join(&id);
    fs::create_dir_all(&dir)?;
    let target = plan.target()?;
    let mut row = Record {
        operation: OperationEntry {
            id,
            created_at: project::now(),
            kind: plan.kind().into(),
            scope: plan.scope.key().into(),
            status: "处理中，需核对".into(),
            path: plan
                .old
                .as_ref()
                .map_or_else(|| target.clone(), |v| v.path.clone()),
            ..Default::default()
        },
        installed: plan.new.as_ref().map(|f| FontFile {
            path: target,
            sha: f.sha.clone(),
        }),
        summary,
    };
    save_record(&dir, &row)?;
    let result = (|| -> Result<()> {
        if let Some(old) = &plan.old {
            let backup = dir.join(filename(&old.path)?);
            let bytes = old.read()?;
            old.faces(&bytes)?;
            project::write_new(&backup, &bytes)?;
            row.operation.sha256 = old.sha.clone();
            row.operation.backup_path = Some(backup);
            project::backup_bytes(&row.operation)?;
            save_record(&dir, &row)?;
        }
        if plan.scope == InstallScope::Global && !permanent::is_elevated() {
            let request = dir.join("request.json");
            let data = serde_json::to_vec(plan)?;
            project::write_new(&request, &data)?;
            let status = permanent::launch_elevated_self(&request, &scan::digest(&data));
            let _ = fs::remove_file(request);
            status
        } else {
            apply_windows(plan)
        }
    })();
    match &result {
        Ok(()) => row.operation.status = "完成".into(),
        Err(e) => {
            row.operation.status = "失败".into();
            row.operation.message = format!("{e:#}");
            row.installed = None;
        }
    }
    save_record(&dir, &row)?;
    result
}
pub fn elevated(digest: &str, path: &Path) -> Result<()> {
    ensure!(
        std::env::var_os("FONTMANAGER_DATA_DIR").is_none() && permanent::is_elevated(),
        "需要管理员权限"
    );
    let data = scan::read_regular(path)?;
    ensure!(
        data.len() < 65536 && scan::digest(&data) == digest,
        "请求已改变"
    );
    let plan: Plan = serde_json::from_slice(&data)?;
    ensure!(
        plan.scope == InstallScope::Global,
        "辅助进程仅处理所有用户范围"
    );
    apply_windows(&plan)
}
fn apply_windows(plan: &Plan) -> Result<()> {
    let _lock = permanent::OperationLock::acquire()?;
    let dir = permanent::font_root(plan.scope)?;
    if plan.scope == InstallScope::User {
        fs::create_dir_all(&dir)?;
    }
    let mut backend = permanent::Registry::open(plan.scope)?;
    let result = apply(&mut backend, &dir, plan);
    Windows.notify();
    result
}

pub(crate) trait Backend: Resources {
    fn protected(&self, path: &Path) -> bool;
    fn values(&self) -> Result<Vec<(String, String)>>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
    fn delete(&self, key: &str) -> Result<()>;
}
fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && !name.contains(['/', '\\', ':', '\0'])
            && scan::font_extension(Path::new(name)).is_some()
            && Path::new(name).file_name() == Some(std::ffi::OsStr::new(name)),
        "目标必须是标准字体文件名"
    );
    Ok(())
}

fn apply(backend: &mut impl Backend, root: &Path, plan: &Plan) -> Result<()> {
    validate_name(&plan.name)?;
    ensure!(
        !scan::is_reparse_or_symlink(&fs::symlink_metadata(root)?),
        "字体目录已重定向"
    );
    ensure!(plan.old.is_some() || plan.new.is_some(), "空操作");
    let dest = root.join(&plan.name);
    let old = plan.old.as_ref();
    let mut prior = vec![];
    let regs = backend.values()?;
    let old_data = if let Some(o) = old {
        validate_name(&filename(&o.path)?)?;
        ensure!(
            o.path.parent() == Some(root) && !backend.protected(&o.path),
            "系统保护字体或非标准位置，请使用 Windows 维护"
        );
        let data = o.read()?;
        o.faces(&data)?;
        for (key, value) in &regs {
            if root.join(value).to_string_lossy().to_lowercase()
                == o.path.to_string_lossy().to_lowercase()
            {
                prior.push((key.clone(), value.clone()));
            }
        }
        ensure!(!prior.is_empty(), "找不到对应的 Windows 注册项，保留文件");
        Some(data)
    } else {
        None
    };
    let mut display = String::new();
    let new_data = if let Some(n) = &plan.new {
        ensure!(
            scan::font_extension(&dest) == scan::font_extension(&n.path),
            "目标格式不一致"
        );
        ensure!(
            old.is_some_and(|o| o.path == dest) || !dest.try_exists()?,
            "目标已有文件，请刷新并选择替换"
        );
        let data = n.read()?;
        let faces = n.faces(&data)?;
        if let (Some(o), Some(old_bytes)) = (old, old_data.as_ref()) {
            let before = o.faces(old_bytes)?;
            ensure!(
                o.sha != n.sha
                    && before
                        .iter()
                        .any(|a| faces.iter().any(|b| same_style(a, b))),
                "替换要求同家族、同样式的不同文件"
            );
        }
        let suffix = if matches!(scan::font_extension(&dest).as_deref(), Some("otf" | "otc")) {
            "OpenType"
        } else {
            "TrueType"
        };
        display = format!(
            "{} ({suffix})",
            faces
                .iter()
                .map(|f| f.full_name.as_str())
                .collect::<Vec<_>>()
                .join(" & ")
        );
        ensure!(
            !display.contains('\0')
                && !regs.iter().any(|r| !prior.contains(r)
                    && (r.0.to_lowercase() == display.to_lowercase()
                        || root.join(&r.1).to_string_lossy().to_lowercase()
                            == dest.to_string_lossy().to_lowercase())),
            "注册名称或位置已被其他字体占用"
        );
        Some(data)
    } else {
        None
    };
    let mut released = false;
    let mut removed = false;
    let mut created = false;
    let mut registered = false;
    let mut deleted = 0;
    let result = (|| -> Result<()> {
        if let Some(o) = old {
            released = backend.release(&o.path).is_ok();
            fs::remove_file(&o.path).context("原文件可能正在使用，请关闭占用软件后重试")?;
            removed = true;
            for (key, _) in &prior {
                backend.delete(key)?;
                deleted += 1;
            }
        }
        if let Some(bytes) = &new_data {
            project::write_new(&dest, bytes)?;
            created = true;
            let value = match plan.scope {
                InstallScope::User => dest.to_string_lossy().into_owned(),
                InstallScope::Global => plan.name.clone(),
            };
            backend.set(&display, &value)?;
            registered = true;
            backend.load(&dest)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        let mut errors = vec![];
        let mut undo = |result: Result<()>| {
            if let Err(e) = result {
                errors.push(e.to_string())
            }
        };
        if registered {
            undo(backend.delete(&display));
        }
        if created {
            undo(fs::remove_file(&dest).map_err(Into::into));
        }
        if let (Some(o), Some(bytes)) = (old, old_data) {
            if removed {
                undo(project::write_new(&o.path, &bytes));
            }
            for (key, value) in prior.iter().take(deleted) {
                undo(backend.set(key, value));
            }
            if released {
                undo(backend.load(&o.path));
            }
        }
        ensure!(
            errors.is_empty(),
            "{e:#}，回滚未完成，请核查备份及注册项 · {}",
            errors.join(" / ")
        );
        bail!("{e:#}，已回滚本次改动");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::BTreeMap};
    #[derive(Default)]
    struct Mock {
        entries: RefCell<BTreeMap<String, String>>,
        reject_load: bool,
        protected: bool,
        held: bool,
    }
    impl Resources for Mock {
        fn load(&mut self, _: &Path) -> Result<()> {
            ensure!(!std::mem::take(&mut self.reject_load), "模拟 Windows 拒绝");
            self.held = true;
            Ok(())
        }
        fn release(&mut self, _: &Path) -> Result<()> {
            self.held = false;
            Ok(())
        }
        fn notify(&self) {}
    }
    impl Backend for Mock {
        fn protected(&self, _: &Path) -> bool {
            self.protected
        }
        fn values(&self) -> Result<Vec<(String, String)>> {
            Ok(self.entries.borrow().clone().into_iter().collect())
        }
        fn set(&self, key: &str, value: &str) -> Result<()> {
            self.entries.borrow_mut().insert(key.into(), value.into());
            Ok(())
        }
        fn delete(&self, key: &str) -> Result<()> {
            self.entries.borrow_mut().remove(key);
            Ok(())
        }
    }
    fn fixture(dir: &Path) -> (PathBuf, Plan, Vec<u8>) {
        let old = fs::read(r"C:\Windows\Fonts\segoeui.ttf").unwrap();
        let root = dir.join("sandbox");
        fs::create_dir(&root).unwrap();
        let path = dir.join("Example.ttf");
        fs::write(&path, &old).unwrap();
        (
            root,
            Plan {
                scope: InstallScope::User,
                name: "Example.ttf".into(),
                old: None,
                new: Some(FontFile {
                    path,
                    sha: scan::digest(&old),
                }),
                restore: false,
            },
            old,
        )
    }
    #[test]
    fn install_replace_failure_restores_file_values_and_resource_then_restore_and_uninstall() {
        let temp = tempfile::tempdir().unwrap();
        let (root, mut plan, bytes) = fixture(temp.path());
        let mut backend = Mock::default();
        apply(&mut backend, &root, &plan).unwrap();
        let target = root.join(&plan.name);
        let original = plan.new.take().unwrap();
        let old = FontFile {
            path: target.clone(),
            sha: original.sha.clone(),
        };
        plan.old = Some(old.clone());
        let other = temp.path().join("new.ttf");
        let mut revised = bytes.clone();
        revised.extend_from_slice(b"new version");
        fs::write(&other, &revised).unwrap();
        plan.new = Some(FontFile {
            path: other,
            sha: scan::digest(&revised),
        });
        backend.set("extra alias", &plan.name).unwrap();
        let previous = backend.values().unwrap();
        backend.reject_load = true;
        assert!(apply(&mut backend, &root, &plan).is_err());
        assert_eq!(fs::read(&target).unwrap(), bytes);
        assert_eq!(previous, backend.values().unwrap());
        assert!(backend.held);
        apply(&mut backend, &root, &plan).unwrap();
        assert_eq!(fs::read(&target).unwrap(), revised);
        assert!(apply(&mut backend, &root, &plan).is_err());
        let record = Record {
            summary: String::new(),
            installed: Some(FontFile {
                path: target.clone(),
                sha: scan::digest(&revised),
            }),
            operation: OperationEntry {
                scope: "user".into(),
                backup_path: Some(original.path),
                sha256: original.sha,
                ..Default::default()
            },
        };
        let restore = Plan::restore_in(&record, |_| Ok(root.clone())).unwrap();
        apply(&mut backend, &root, &restore).unwrap();
        assert_eq!(fs::read(&target).unwrap(), bytes);
        plan.new = None;
        apply(&mut backend, &root, &plan).unwrap();
        assert!(!target.exists());
        assert!(backend.values().unwrap().is_empty());
        assert!(!backend.held);
    }
    #[test]
    fn refuses_protected_target_wrong_digest_and_path_escape_before_mutating() {
        let temp = tempfile::tempdir().unwrap();
        let (root, mut plan, bytes) = fixture(temp.path());
        let mut backend = Mock::default();
        plan.name = "../invalid.ttf".into();
        assert!(apply(&mut backend, &root, &plan).is_err());
        plan.name = "ok.ttf".into();
        apply(&mut backend, &root, &plan).unwrap();
        let path = root.join("ok.ttf");
        plan.old = Some(FontFile {
            path: path.clone(),
            sha: scan::digest(&bytes),
        });
        plan.new = None;
        backend.protected = true;
        assert!(apply(&mut backend, &root, &plan).is_err());
        backend.protected = false;
        plan.old.as_mut().unwrap().sha = "0".repeat(64);
        assert!(apply(&mut backend, &root, &plan).is_err());
        assert_eq!(fs::read(path).unwrap(), bytes);
        assert!(backend.held);
        assert_eq!(backend.values().unwrap().len(), 1);
    }
}

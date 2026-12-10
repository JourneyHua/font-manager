//! Windows font platform layer:
//! 1. Zero-pollution dynamic Activation/Deactivation (AddFontResourceW / RemoveFontResourceW)
//! 2. Per-User installation (%LOCALAPPDATA%\Microsoft\Windows\Fonts + HKCU)
//! 3. Global installation (%WINDIR%\Fonts + HKLM via elevated UAC helper)
//! 4. Unified atomic Transaction (Install / Uninstall / Replace with backup rollback)

use anyhow::{Context, Result, bail, ensure};
use chrono::Utc;
use fm_core::{AppPaths, FontOrigin};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[cfg(windows)]
mod windows;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum InstallScope {
    User,
    Global,
}

impl InstallScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Global => "global",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::User => "当前用户",
            Self::Global => "全局（需 UAC）",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PlatformOp {
    Install {
        source: PathBuf,
        scope: InstallScope,
    },
    Uninstall {
        target: PathBuf,
        scope: InstallScope,
        keep_backup: bool,
    },
    /// Unified atomic replacement: uninstall old (with backup) + install new.
    Replace {
        old_target: PathBuf,
        new_source: PathBuf,
        scope: InstallScope,
    },
    /// Restores a previously backed-up font file back into its original scope.
    Restore {
        backup_source: PathBuf,
        original_target: PathBuf,
        scope: InstallScope,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperationResult {
    pub id: String,
    pub created_at: String,
    pub kind: String,
    pub scope: String,
    pub status: String,
    pub path: PathBuf,
    pub backup_path: Option<PathBuf>,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct HelperRequest {
    version: u32,
    op: PlatformOp,
    result_path: PathBuf,
}

/// Returns standard Windows font directories for read-only scanning.
pub fn standard_scan_roots() -> Vec<(PathBuf, FontOrigin)> {
    #[cfg(windows)]
    {
        windows::standard_scan_roots()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Dynamically activates a font file for the current Windows session without copying
/// files or writing to the registry. Broadcasts WM_FONTCHANGE so running apps pick it up.
pub fn activate_font(path: &Path) -> Result<()> {
    ensure!(path.is_file(), "字体文件不存在：{}", path.display());
    #[cfg(windows)]
    {
        windows::activate_font(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        bail!("动态激活仅支持 Windows")
    }
}

/// Deactivates a previously activated font file and broadcasts WM_FONTCHANGE.
pub fn deactivate_font(path: &Path) -> Result<u32> {
    #[cfg(windows)]
    {
        windows::deactivate_font(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        bail!("动态停用仅支持 Windows")
    }
}

/// Executes a font install / uninstall / replace transaction.
/// Automatically delegates Global operations to an elevated UAC helper when needed.
pub fn execute_op(paths: &AppPaths, op: PlatformOp) -> Result<OperationResult> {
    paths.ensure()?;
    let needs_uac = match &op {
        PlatformOp::Install { scope, .. }
        | PlatformOp::Uninstall { scope, .. }
        | PlatformOp::Replace { scope, .. }
        | PlatformOp::Restore { scope, .. } => *scope == InstallScope::Global,
    };

    #[cfg(windows)]
    {
        if needs_uac && !windows::is_elevated() {
            return run_via_uac_helper(paths, op);
        }
        execute_local(paths, op)
    }
    #[cfg(not(windows))]
    {
        let _ = (paths, op, needs_uac);
        bail!("字体安装操作仅支持 Windows")
    }
}

/// Entry point for the elevated UAC helper process (`FontManager2.exe --elevated-op <req.json>`).
pub fn run_elevated_helper(request_path: &Path) -> Result<()> {
    let raw = fs::read_to_string(request_path).context("read helper request")?;
    let req: HelperRequest = serde_json::from_str(&raw).context("parse helper request")?;
    ensure!(req.version == 2, "unsupported helper request version");
    let paths = AppPaths::discover();
    let result = execute_local(&paths, req.op);
    let payload = match result {
        Ok(res) => serde_json::json!({ "ok": res }),
        Err(err) => serde_json::json!({ "err": format!("{err:#}") }),
    };
    fs::write(&req.result_path, serde_json::to_vec_pretty(&payload)?)?;
    Ok(())
}

#[cfg(windows)]
fn run_via_uac_helper(paths: &AppPaths, op: PlatformOp) -> Result<OperationResult> {
    let id = Uuid::new_v4().to_string();
    let req_path = paths.requests.join(format!("req-{id}.json"));
    let res_path = paths.requests.join(format!("res-{id}.json"));
    let req = HelperRequest {
        version: 2,
        op,
        result_path: res_path.clone(),
    };
    fs::write(&req_path, serde_json::to_vec_pretty(&req)?)?;
    let elevate_res = windows::launch_elevated_self(&req_path);
    let _ = fs::remove_file(&req_path);
    elevate_res?;

    let raw = fs::read_to_string(&res_path).context("读取提权辅助进程结果失败")?;
    let _ = fs::remove_file(&res_path);
    let val: serde_json::Value = serde_json::from_str(&raw)?;
    if let Some(ok) = val.get("ok") {
        Ok(serde_json::from_value(ok.clone())?)
    } else {
        let msg = val
            .get("err")
            .and_then(|v| v.as_str())
            .unwrap_or("提权操作失败");
        bail!("{msg}")
    }
}

#[cfg(windows)]
fn execute_local(paths: &AppPaths, op: PlatformOp) -> Result<OperationResult> {
    let _lock = windows::OperationLock::acquire()?;
    let id = Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339();

    match op {
        PlatformOp::Install { source, scope } => {
            ensure!(source.is_file(), "源字体文件不存在：{}", source.display());
            let file_name = source
                .file_name()
                .and_then(|s| s.to_str())
                .context("无效字体文件名")?;
            let root = windows::font_root(scope)?;
            fs::create_dir_all(&root)?;
            let target = root.join(file_name);
            ensure!(
                !target.exists(),
                "目标位置已存在同名字体：{}",
                target.display()
            );

            let bytes = fs::read(&source)?;
            let reg_name = derive_registry_display_name(&bytes, file_name);
            fs::write(&target, &bytes)?;
            if let Err(err) = windows::register_font(scope, &reg_name, &target) {
                let _ = fs::remove_file(&target);
                return Err(err);
            }
            let _ = windows::activate_font(&target);

            Ok(OperationResult {
                id,
                created_at,
                kind: "install".into(),
                scope: scope.as_str().into(),
                status: "completed".into(),
                path: target.clone(),
                backup_path: None,
                message: format!("已安装到{}：{}", scope.label(), target.display()),
            })
        }
        PlatformOp::Uninstall {
            target,
            scope,
            keep_backup,
        } => {
            ensure!(target.is_file(), "目标字体不存在：{}", target.display());
            windows::ensure_safe_to_modify(&target, scope)?;

            let backup_path = if keep_backup {
                let backup_dir = paths.backups.join(&id);
                fs::create_dir_all(&backup_dir)?;
                let dst = backup_dir.join(
                    target
                        .file_name()
                        .unwrap_or_else(|| std::ffi::OsStr::new("font.bin")),
                );
                fs::copy(&target, &dst)?;
                Some(dst)
            } else {
                None
            };

            let _ = windows::deactivate_font(&target);
            windows::unregister_font_by_path(scope, &target)?;
            fs::remove_file(&target).context("删除字体文件失败（可能正被其他程序占用）")?;

            Ok(OperationResult {
                id,
                created_at,
                kind: "uninstall".into(),
                scope: scope.as_str().into(),
                status: "completed".into(),
                path: target.clone(),
                backup_path,
                message: format!("已从{}卸载：{}", scope.label(), target.display()),
            })
        }
        PlatformOp::Replace {
            old_target,
            new_source,
            scope,
        } => {
            ensure!(
                old_target.is_file(),
                "旧字体不存在：{}",
                old_target.display()
            );
            ensure!(
                new_source.is_file(),
                "新字体不存在：{}",
                new_source.display()
            );
            windows::ensure_safe_to_modify(&old_target, scope)?;

            let backup_dir = paths.backups.join(&id);
            fs::create_dir_all(&backup_dir)?;
            let backup_file = backup_dir.join(
                old_target
                    .file_name()
                    .unwrap_or_else(|| std::ffi::OsStr::new("old.bin")),
            );
            fs::copy(&old_target, &backup_file)?;

            let old_bytes = fs::read(&old_target)?;
            let old_hash = format!("{:x}", Sha256::digest(&old_bytes));
            let new_bytes = fs::read(&new_source)?;
            let new_name = new_source
                .file_name()
                .and_then(|s| s.to_str())
                .context("无效新字体名")?;
            let reg_name = derive_registry_display_name(&new_bytes, new_name);
            let target = windows::font_root(scope)?.join(new_name);

            let _ = windows::deactivate_font(&old_target);
            windows::unregister_font_by_path(scope, &old_target)?;
            if let Err(err) = fs::remove_file(&old_target) {
                let _ = windows::activate_font(&old_target);
                return Err(err).context("替换时移除旧字体失败");
            }
            if let Err(err) = fs::write(&target, &new_bytes).and_then(|_| {
                windows::register_font(scope, &reg_name, &target).map_err(std::io::Error::other)
            }) {
                let _ = fs::copy(&backup_file, &old_target);
                let _ = windows::activate_font(&old_target);
                return Err(err).context("写入新字体失败，已回滚旧版本");
            }
            let _ = windows::activate_font(&target);

            Ok(OperationResult {
                id,
                created_at,
                kind: "replace".into(),
                scope: scope.as_str().into(),
                status: "completed".into(),
                path: target.clone(),
                backup_path: Some(backup_file),
                message: format!(
                    "已原子替换（旧 SHA256: {}…）→ {}",
                    &old_hash[..8],
                    target.display()
                ),
            })
        }
        PlatformOp::Restore {
            backup_source,
            original_target,
            scope,
        } => {
            ensure!(
                backup_source.is_file(),
                "备份文件不存在，无法恢复：{}",
                backup_source.display()
            );
            let root = windows::font_root(scope)?;
            fs::create_dir_all(&root)?;
            let file_name = original_target
                .file_name()
                .and_then(|s| s.to_str())
                .context("无效恢复文件名")?;
            let target = root.join(file_name);
            ensure!(
                !target.exists(),
                "目标位置已存在同名文件，已停止恢复以避免覆盖：{}",
                target.display()
            );
            let bytes = fs::read(&backup_source)?;
            let reg_name = derive_registry_display_name(&bytes, file_name);
            fs::write(&target, &bytes)?;
            if let Err(err) = windows::register_font(scope, &reg_name, &target) {
                let _ = fs::remove_file(&target);
                return Err(err);
            }
            let _ = windows::activate_font(&target);

            Ok(OperationResult {
                id,
                created_at,
                kind: "restore".into(),
                scope: scope.as_str().into(),
                status: "completed".into(),
                path: target.clone(),
                backup_path: Some(backup_source),
                message: format!("已从备份恢复到{}：{}", scope.label(), target.display()),
            })
        }
    }
}

fn derive_registry_display_name(bytes: &[u8], file_name: &str) -> String {
    let suffix = if file_name.to_ascii_lowercase().ends_with(".otf") {
        "(OpenType)"
    } else {
        "(TrueType)"
    };
    if let Ok(face) = ttf_parser::Face::parse(bytes, 0) {
        for name in face.names() {
            if name.name_id == 4
                && let Some(text) = name.to_string()
                && !text.trim().is_empty()
            {
                return format!("{} {suffix}", text.trim());
            }
        }
    }
    format!("{file_name} {suffix}")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn dynamic_activation_and_deactivation_roundtrip_without_system_writes() {
        let src = Path::new(r"C:\Windows\Fonts\bahnschrift.ttf");
        if !src.is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("temp_activation_test.ttf");
        fs::copy(src, &copy).unwrap();

        activate_font(&copy).expect("activate temporary font copy");
        let removed = deactivate_font(&copy).expect("deactivate temporary font copy");
        assert!(removed >= 1, "expected at least one GDI resource removed");
    }
}

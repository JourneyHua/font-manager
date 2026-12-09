//! Explicit, guarded real Windows test. Never runs with ordinary cargo test.
use anyhow::{Context, Result, ensure};
use font_core::{AppPaths, FontOrigin};
use font_platform::{FontManager, InstallScope, OperationStatus};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, sync::atomic::AtomicBool};

const ABEL: &str = "8809dcad25318225052f88333e208c5aad4adcb7b2c934c135735ec19aa410b4";
fn hash(path: &std::path::Path) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(fs::read(path)?)))
}

#[cfg(windows)]
fn add_extra_gdi_references(path: &std::path::Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    for _ in 0..2 {
        ensure!(
            unsafe { windows_sys::Win32::Graphics::Gdi::AddFontResourceW(wide.as_ptr()) } > 0,
            "could not add a dedicated test-font GDI reference"
        );
    }
    Ok(())
}
#[cfg(windows)]
fn count_and_restore_gdi_references(path: &std::path::Path) -> Result<usize> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut count = 0;
    while unsafe { windows_sys::Win32::Graphics::Gdi::RemoveFontResourceW(wide.as_ptr()) } != 0 {
        count += 1;
        ensure!(
            count < 128,
            "unexpected number of dedicated test-font references"
        );
    }
    for _ in 0..count {
        ensure!(
            unsafe { windows_sys::Win32::Graphics::Gdi::AddFontResourceW(wide.as_ptr()) } > 0,
            "could not restore dedicated test-font reference"
        );
    }
    Ok(count)
}

#[cfg(windows)]
fn no_gdi_reference_remains(path: &std::path::Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe { windows_sys::Win32::Graphics::Gdi::RemoveFontResourceW(wide.as_ptr()) == 0 }
}

fn main() -> Result<()> {
    ensure!(
        std::env::var("FONTMANAGER_RUN_REAL_FONT_TEST").as_deref() == Ok("1"),
        "This test requires the explicit FONTMANAGER_RUN_REAL_FONT_TEST=1 guard"
    );
    let mut args = std::env::args_os().skip(1);
    let official = PathBuf::from(
        args.next()
            .context("pass the original official Abel font path")?,
    );
    let data = PathBuf::from(
        args.next()
            .context("pass an isolated application-data directory")?,
    );
    ensure!(
        hash(&official)? == ABEL,
        "Only the exact pinned official Abel test binary is permitted"
    );
    let paths = AppPaths::new(data);
    paths.ensure()?;
    let source = paths.root.join("FontManager-Integration-Abel.ttf");
    if source.exists() {
        ensure!(hash(&source)? == ABEL, "test source collision");
    } else {
        fs::copy(&official, &source)?;
    }
    let target = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA missing")?)
        .join("Microsoft/Windows/Fonts/FontManager-Integration-Abel.ttf");
    ensure!(
        !target.exists(),
        "The dedicated target already exists; nothing was changed"
    );
    #[cfg(windows)]
    for hive in [
        winreg::enums::HKEY_CURRENT_USER,
        winreg::enums::HKEY_LOCAL_MACHINE,
    ] {
        if let Ok(key) = winreg::RegKey::predef(hive)
            .open_subkey("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Fonts")
        {
            for entry in key.enum_values() {
                let (name, _) = entry?;
                ensure!(
                    !name.to_ascii_lowercase().contains("abel"),
                    "An Abel registration already exists; nothing was changed"
                );
            }
        }
    }
    let manager = FontManager::new(paths.clone())?;
    let install = manager.install(&source, InstallScope::User)?;
    ensure!(
        install.path == target || fs::canonicalize(&install.path)? == fs::canonicalize(&target)?,
        "unexpected install target"
    );
    let result = (|| -> Result<serde_json::Value> {
        ensure!(
            install.status == OperationStatus::Completed && hash(&target)? == ABEL,
            "installation did not complete"
        );
        let report = font_core::scan::scan_paths(
            &[(target.clone(), FontOrigin::UserInstalled)],
            &AtomicBool::new(false),
        );
        let face = report
            .faces
            .first()
            .context("installed test font was not readable")?;
        ensure!(face.family == "Abel", "unexpected test font family");
        ensure!(
            manager.protection(face)?.is_none(),
            "dedicated test font was incorrectly protected"
        );
        #[cfg(windows)]
        add_extra_gdi_references(&target)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let before = count_and_restore_gdi_references(&target)?;
            ensure!(
                before >= 3,
                "install and two extra GDI references were not all present"
            );
            let busy = fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(&target)?;
            ensure!(
                manager.uninstall(face).is_err(),
                "a deny-delete handle must safely stop uninstall"
            );
            ensure!(hash(&target)? == ABEL, "busy rollback changed font bytes");
            let after = count_and_restore_gdi_references(&target)?;
            ensure!(
                after == before,
                "busy rollback changed GDI reference count: {before} -> {after}"
            );
            drop(busy);
        }
        let uninstall = manager.uninstall(face)?;
        #[cfg(windows)]
        ensure!(
            no_gdi_reference_remains(&target),
            "uninstall leaked one or more GDI references"
        );
        ensure!(
            uninstall.status == OperationStatus::Completed && !target.exists(),
            "uninstall did not complete"
        );
        let reopened = FontManager::new(paths.clone())?;
        let restored = reopened.restore(&uninstall.id)?;
        ensure!(
            restored.status == OperationStatus::Completed && hash(&target)? == ABEL,
            "restore did not preserve exact bytes"
        );
        let undo_restore = manager.restore(&restored.id)?;
        ensure!(
            undo_restore.status == OperationStatus::Completed && !target.exists(),
            "undo restore did not clean the test font"
        );
        #[cfg(windows)]
        if let Ok(key) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Fonts")
        {
            for entry in &install.registry_entries {
                ensure!(
                    key.get_raw_value(&entry.name).is_err(),
                    "test registration was not removed"
                );
            }
        }
        Ok(
            serde_json::json!({"scope":"current user only","official_sha256":ABEL,"installed":install.id,"uninstalled":uninstall.id,"restored":restored.id,"undo_restore":undo_restore.id,"original_bytes_preserved":true,"two_extra_gdi_references_removed":true,"busy_uninstall_preserves_bytes_and_reference_count":true,"reopened_manager_restored":true,"dedicated_target_removed":true,"daily_fonts_modified":false,"history_records":manager.history()?.len()}),
        )
    })();
    if result.is_err() && target.exists() && hash(&target).is_ok_and(|value| value == ABEL) {
        let report = font_core::scan::scan_paths(
            &[(target.clone(), FontOrigin::UserInstalled)],
            &AtomicBool::new(false),
        );
        if let Some(face) = report.faces.first()
            && let Err(error) = manager.uninstall(face)
        {
            eprintln!("Dedicated-test cleanup requires attention: {error:#}");
        }
    }
    let value = result?;
    fs::write(
        paths.root.join("real-roundtrip-result.json"),
        serde_json::to_vec_pretty(&value)?,
    )?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

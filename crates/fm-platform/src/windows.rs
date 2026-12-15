use super::*;
use std::{ffi::OsStr, os::windows::ffi::OsStrExt, ptr};
use windows_sys::Win32::{
    Graphics::Gdi::{AddFontResourceW, RemoveFontResourceW},
    UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_FONTCHANGE,
    },
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
};

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}
pub struct Windows;
impl Resources for Windows {
    fn load(&mut self, path: &Path) -> Result<()> {
        ensure!(
            unsafe { AddFontResourceW(wide(path.as_os_str()).as_ptr()) } > 0,
            "Windows 拒绝加载字体"
        );
        Ok(())
    }
    fn release(&mut self, path: &Path) -> Result<()> {
        ensure!(
            unsafe { RemoveFontResourceW(wide(path.as_os_str()).as_ptr()) } != 0,
            "Windows 未释放字体"
        );
        Ok(())
    }
    fn notify(&self) {
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_FONTCHANGE,
                0,
                0,
                SMTO_ABORTIFHUNG,
                250,
                ptr::null_mut(),
            );
        }
    }
}
pub fn standard_scan_roots() -> Vec<(PathBuf, FontOrigin)> {
    use crate::install::InstallScope;
    let mut roots = vec![];
    if let Ok(path) = permanent::font_root(InstallScope::User)
        && path.is_dir()
    {
        roots.push((path, FontOrigin::UserInstalled));
    }
    if let Ok(path) = permanent::font_root(InstallScope::Global) {
        roots.push((path, FontOrigin::SystemInstalled));
    }
    roots
}
pub fn registered_paths() -> BTreeSet<String> {
    let mut result = BTreeSet::new();
    for (root, origin) in standard_scan_roots() {
        let hive = if origin == FontOrigin::UserInstalled {
            HKEY_CURRENT_USER
        } else {
            HKEY_LOCAL_MACHINE
        };
        if let Ok(key) =
            RegKey::predef(hive).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts")
        {
            for (name, _) in key.enum_values().flatten() {
                if let Ok(value) = key.get_value::<String, _>(name) {
                    result.insert(root.join(value).to_string_lossy().to_lowercase());
                }
            }
        }
    }
    result
}

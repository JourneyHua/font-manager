use crate::InstallScope;
use anyhow::{Context, Result, bail, ensure};
use fm_core::FontOrigin;
use std::{
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree},
    Graphics::Gdi::{AddFontResourceW, RemoveFontResourceW},
    Security::{
        Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT},
        GetTokenInformation, OWNER_SECURITY_INFORMATION, TOKEN_ELEVATION, TOKEN_QUERY,
        TokenElevation,
    },
    System::{
        Com::CoTaskMemFree,
        SystemInformation::GetWindowsDirectoryW,
        Threading::{
            CreateMutexW, GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken,
            ReleaseMutex, WaitForSingleObject,
        },
    },
    UI::{
        Shell::{
            FOLDERID_LocalAppData, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
            SHGetKnownFolderPath, ShellExecuteExW,
        },
        WindowsAndMessaging::{
            HWND_BROADCAST, SMTO_ABORTIFHUNG, SW_HIDE, SendMessageTimeoutW, WM_FONTCHANGE,
        },
    },
};
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY},
};

const FONTS_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts";
const TRUSTED_INSTALLER_SID: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1831038044-2271478464";
const TRUSTED_INSTALLER_SID_REAL: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

pub(crate) struct OperationLock(windows_sys::Win32::Foundation::HANDLE);

impl OperationLock {
    pub(crate) fn acquire() -> Result<Self> {
        let name = wide(r"Local\FontManager2.FontOperations.v1");
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        ensure!(!handle.is_null(), "无法取得字体操作互斥锁");
        let wait = unsafe { WaitForSingleObject(handle, 10_000) };
        if wait != 0 && wait != 0x80 {
            unsafe { CloseHandle(handle) };
            bail!("另一个字体操作正在执行，请稍后重试");
        }
        Ok(Self(handle))
    }
}

impl Drop for OperationLock {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

fn broadcast_font_change() {
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_FONTCHANGE,
            0,
            0,
            SMTO_ABORTIFHUNG,
            1000,
            ptr::null_mut(),
        );
    }
}

pub(crate) fn activate_font(path: &Path) -> Result<()> {
    let added = unsafe { AddFontResourceW(wide(path).as_ptr()) };
    ensure!(added > 0, "AddFontResourceW 激活失败：{}", path.display());
    broadcast_font_change();
    Ok(())
}

pub(crate) fn deactivate_font(path: &Path) -> Result<u32> {
    let w = wide(path);
    let mut removed = 0u32;
    while unsafe { RemoveFontResourceW(w.as_ptr()) } != 0 {
        removed += 1;
        if removed >= 64 {
            break;
        }
    }
    if removed > 0 {
        broadcast_font_change();
    }
    Ok(removed)
}

pub(crate) fn standard_scan_roots() -> Vec<(PathBuf, FontOrigin)> {
    let mut roots = Vec::new();
    if let Ok(user_dir) = font_root(InstallScope::User) {
        roots.push((user_dir, FontOrigin::UserInstalled));
    }
    if let Ok(sys_dir) = font_root(InstallScope::Global) {
        roots.push((sys_dir, FontOrigin::SystemInstalled));
    }
    roots
}

pub(crate) fn font_root(scope: InstallScope) -> Result<PathBuf> {
    match scope {
        InstallScope::User => Ok(local_appdata()?.join(r"Microsoft\Windows\Fonts")),
        InstallScope::Global => Ok(windows_dir()?.join("Fonts")),
    }
}

fn local_appdata() -> Result<PathBuf> {
    let mut ptr_out = ptr::null_mut();
    let hr = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, ptr::null_mut(), &mut ptr_out) };
    ensure!(hr >= 0 && !ptr_out.is_null(), "无法获取 LocalAppData 路径");
    let mut len = 0;
    unsafe {
        while *ptr_out.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16(std::slice::from_raw_parts(ptr_out, len));
        CoTaskMemFree(ptr_out.cast());
        Ok(PathBuf::from(s?))
    }
}

fn windows_dir() -> Result<PathBuf> {
    let mut buf = [0u16; 260];
    let len = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    ensure!(len > 0 && len < buf.len(), "无法获取 Windows 目录");
    Ok(PathBuf::from(String::from_utf16(&buf[..len])?))
}

pub(crate) fn is_elevated() -> bool {
    let mut token = ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut size = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&mut elev as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    };
    unsafe { CloseHandle(token) };
    ok != 0 && elev.TokenIsElevated != 0
}

pub(crate) fn ensure_safe_to_modify(path: &Path, scope: InstallScope) -> Result<()> {
    let root = font_root(scope)?;
    let canon_root = std::fs::canonicalize(&root).unwrap_or(root);
    let canon_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    ensure!(
        canon_path.starts_with(&canon_root),
        "仅允许操作标准字体目录中的文件"
    );
    if is_owned_by_system_or_trusted_installer(path) {
        bail!("系统受保护字体（TrustedInstaller/SYSTEM 拥有），禁止修改或卸载");
    }
    Ok(())
}

fn is_owned_by_system_or_trusted_installer(path: &Path) -> bool {
    let mut owner_sid = ptr::null_mut();
    let mut sd = ptr::null_mut();
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner_sid,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut sd,
        )
    };
    if status != 0 || owner_sid.is_null() {
        return false;
    }
    let mut sid_str = ptr::null_mut();
    let converted = unsafe { ConvertSidToStringSidW(owner_sid, &mut sid_str) };
    let protected = if converted != 0 && !sid_str.is_null() {
        let mut len = 0;
        unsafe {
            while *sid_str.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(sid_str, len));
            LocalFree(sid_str.cast());
            s == "S-1-5-18" || s == TRUSTED_INSTALLER_SID_REAL || s == TRUSTED_INSTALLER_SID
        }
    } else {
        false
    };
    if !sd.is_null() {
        unsafe { LocalFree(sd.cast()) };
    }
    protected
}

fn open_fonts_reg(scope: InstallScope, write: bool) -> Result<RegKey> {
    let hive = match scope {
        InstallScope::User => RegKey::predef(HKEY_CURRENT_USER),
        InstallScope::Global => RegKey::predef(HKEY_LOCAL_MACHINE),
    };
    let flags = if write {
        KEY_READ | KEY_SET_VALUE | KEY_WOW64_64KEY
    } else {
        KEY_READ | KEY_WOW64_64KEY
    };
    hive.open_subkey_with_flags(FONTS_KEY, flags)
        .context("打开 Windows 字体注册表项失败")
}

pub(crate) fn register_font(scope: InstallScope, display_name: &str, target: &Path) -> Result<()> {
    let key = open_fonts_reg(scope, true)?;
    let value = match scope {
        InstallScope::User => target.to_string_lossy().into_owned(),
        InstallScope::Global => target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string(),
    };
    key.set_value(display_name, &value)
        .context("写入字体注册表项失败")
}

pub(crate) fn unregister_font_by_path(scope: InstallScope, target: &Path) -> Result<()> {
    let key = open_fonts_reg(scope, true)?;
    let target_full = target.to_string_lossy().to_lowercase();
    let target_name = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_lowercase();

    let mut to_delete = Vec::new();
    for item in key.enum_values().flatten() {
        let (name, val) = item;
        let val_str = val.to_string().to_lowercase();
        if val_str == target_full || val_str == target_name {
            to_delete.push(name);
        }
    }
    for name in to_delete {
        let _ = key.delete_value(&name);
    }
    Ok(())
}

pub(crate) fn launch_elevated_self(request_path: &Path) -> Result<()> {
    let exe = std::env::current_exe().context("获取当前可执行文件路径失败")?;
    let params = format!("--elevated-op \"{}\"", request_path.display());
    let verb = wide("runas");
    let file = wide(&exe);
    let parameters = wide(&params);

    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = parameters.as_ptr();
    info.nShow = SW_HIDE;

    let ok = unsafe { ShellExecuteExW(&mut info) };
    ensure!(ok != 0, "UAC 提权已取消或启动失败");
    if !info.hProcess.is_null() {
        unsafe {
            WaitForSingleObject(info.hProcess, INFINITE);
            let mut code = 0u32;
            GetExitCodeProcess(info.hProcess, &mut code);
            CloseHandle(info.hProcess);
            ensure!(code == 0, "提权辅助进程返回错误码 {code}");
        }
    }
    Ok(())
}

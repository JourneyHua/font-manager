use super::*;
use std::{ffi::OsStr, os::windows::ffi::OsStrExt, ptr};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError, LocalFree},
    Graphics::Gdi::{AddFontResourceW, RemoveFontResourceW},
    Security::{
        Authorization::{ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT},
        GetTokenInformation, OWNER_SECURITY_INFORMATION, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE,
        TOKEN_QUERY, TokenElevation, TokenElevationType, TokenElevationTypeLimited,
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
            FOLDERID_LocalAppData, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
            SHGetKnownFolderPath, ShellExecuteExW,
        },
        WindowsAndMessaging::{
            HWND_BROADCAST, SMTO_ABORTIFHUNG, SW_HIDE, SendMessageTimeoutW, WM_FONTCHANGE,
        },
    },
};
use winreg::{
    RegKey, RegValue,
    enums::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY, RegType,
    },
};
const FONTS_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts";
const TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
pub(super) struct Native;

pub(super) struct OperationLock(windows_sys::Win32::Foundation::HANDLE);
impl OperationLock {
    pub(super) fn acquire() -> Result<Self> {
        // Kernel Global namespace serializes all interactive/RDP sessions.
        // Keep the default DACL: an inaccessible lock fails closed.
        let name = wide(r"Global\FontManager.FontOperations.v1");
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        ensure!(!handle.is_null(), "无法取得字体操作互斥锁");
        // Windows mutexes are recursive for restore -> uninstall on the same thread.
        let wait = unsafe { WaitForSingleObject(handle, 10_000) };
        if wait != 0 && wait != 0x80 {
            unsafe {
                CloseHandle(handle);
            }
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
pub(super) fn rename_new(source: &Path, target: &Path) -> Result<()> {
    let result = unsafe {
        windows_sys::Win32::Storage::FileSystem::MoveFileExW(
            wide(source).as_ptr(),
            wide(target).as_ptr(),
            0,
        )
    };
    ensure!(
        result != 0,
        "字体移动失败（未覆盖目标）：{}",
        std::io::Error::last_os_error()
    );
    Ok(())
}
fn remove_until_unloaded(mut remove: impl FnMut() -> bool) -> u32 {
    let mut removed = 0;
    while remove() {
        removed += 1;
    }
    removed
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
fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}
fn local_appdata() -> Result<PathBuf> {
    let mut result = ptr::null_mut();
    let hr =
        unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, ptr::null_mut(), &mut result) };
    ensure!(hr >= 0 && !result.is_null(), "无法取得用户数据目录：{hr}");
    let mut count = 0;
    unsafe {
        while *result.add(count) != 0 {
            count += 1;
        }
    }
    let value = String::from_utf16(unsafe { std::slice::from_raw_parts(result, count) });
    unsafe {
        CoTaskMemFree(result.cast());
    }
    Ok(PathBuf::from(value?))
}
fn default_paths() -> Result<AppPaths> {
    Ok(AppPaths::new(local_appdata()?.join("FontManager")))
}
fn font_key(scope: InstallScope, write: bool) -> Result<RegKey> {
    let base = RegKey::predef(if scope == InstallScope::User {
        HKEY_CURRENT_USER
    } else {
        HKEY_LOCAL_MACHINE
    });
    let flags = KEY_READ | KEY_WOW64_64KEY | if write { KEY_SET_VALUE } else { 0 };
    match base.open_subkey_with_flags(FONTS_KEY, flags) {
        Ok(key) => Ok(key),
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound && scope == InstallScope::User && write =>
        {
            Ok(base.create_subkey_with_flags(FONTS_KEY, flags)?.0)
        }
        Err(e) => Err(e).context("无法打开字体注册表项"),
    }
}
// Exact filenames identify protected Windows fonts only inside the actual
// system font directory. The owner check below still applies to every scope.
fn system_filename_protected(path: &Path, system_root: &Path) -> Result<bool> {
    let name = filename(path)?.to_ascii_lowercase();
    if !path
        .parent()
        .is_some_and(|parent| same_path(parent, system_root))
    {
        return Ok(false);
    }
    // Exact Windows filenames, including extensions. A family-name prefix
    // must never protect unrelated third-party fonts such as ComicNeue or Yuji.
    const SYSTEM_FILENAMES: &[&str] = &[
        "arial.ttf",
        "arialbd.ttf",
        "arialbi.ttf",
        "ariali.ttf",
        "ariblk.ttf",
        "bahnschrift.ttf",
        "calibri.ttf",
        "calibrib.ttf",
        "calibrii.ttf",
        "calibriz.ttf",
        "calibril.ttf",
        "calibrili.ttf",
        "cambria.ttc",
        "cambriab.ttf",
        "cambriai.ttf",
        "cambriaz.ttf",
        "candara.ttf",
        "candarab.ttf",
        "candarai.ttf",
        "candaraz.ttf",
        "candaral.ttf",
        "candarali.ttf",
        "comic.ttf",
        "comicbd.ttf",
        "comici.ttf",
        "comicz.ttf",
        "consola.ttf",
        "consolab.ttf",
        "consolai.ttf",
        "consolaz.ttf",
        "constan.ttf",
        "constanb.ttf",
        "constani.ttf",
        "constanz.ttf",
        "corbel.ttf",
        "corbelb.ttf",
        "corbeli.ttf",
        "corbelz.ttf",
        "corbell.ttf",
        "corbelli.ttf",
        "cour.ttf",
        "courbd.ttf",
        "courbi.ttf",
        "couri.ttf",
        "ebrima.ttf",
        "ebrimabd.ttf",
        "framd.ttf",
        "framdit.ttf",
        "gadugi.ttf",
        "gadugib.ttf",
        "georgia.ttf",
        "georgiab.ttf",
        "georgiai.ttf",
        "georgiaz.ttf",
        "impact.ttf",
        "javatext.ttf",
        "leelawad.ttf",
        "leelawdb.ttf",
        "leeluisl.ttf",
        "leelawui.ttf",
        "leelauib.ttf",
        "lucon.ttf",
        "malgun.ttf",
        "malgunbd.ttf",
        "malgunsl.ttf",
        "marlett.ttf",
        "meiryo.ttc",
        "meiryob.ttc",
        "micross.ttf",
        "mingliu.ttc",
        "mingliub.ttc",
        "monbaiti.ttf",
        "msgothic.ttc",
        "msjh.ttc",
        "msjhbd.ttc",
        "msjhl.ttc",
        "msyh.ttc",
        "msyhbd.ttc",
        "msyhl.ttc",
        "msyi.ttf",
        "mvboli.ttf",
        "nirmala.ttf",
        "nirmalab.ttf",
        "nirmalas.ttf",
        "pala.ttf",
        "palab.ttf",
        "palabi.ttf",
        "palai.ttf",
        "segoeui.ttf",
        "segoeuib.ttf",
        "segoeuii.ttf",
        "segoeuiz.ttf",
        "segoeuil.ttf",
        "segoeuisl.ttf",
        "segoeicons.ttf",
        "segoesc.ttf",
        "segoescb.ttf",
        "segoepr.ttf",
        "segoeprb.ttf",
        "segmdl2.ttf",
        "seguibl.ttf",
        "seguibli.ttf",
        "seguiemj.ttf",
        "seguihis.ttf",
        "seguili.ttf",
        "seguisb.ttf",
        "seguisbi.ttf",
        "seguisli.ttf",
        "seguisym.ttf",
        "seguivar.ttf",
        "simfang.ttf",
        "simhei.ttf",
        "simkai.ttf",
        "simsun.ttc",
        "simsunb.ttf",
        "sitka.ttc",
        "sitkab.ttc",
        "sitkai.ttc",
        "sitkaz.ttc",
        "sitkavf.ttf",
        "sitkavf-italic.ttf",
        "sylfaen.ttf",
        "symbol.ttf",
        "tahoma.ttf",
        "tahomabd.ttf",
        "times.ttf",
        "timesbd.ttf",
        "timesbi.ttf",
        "timesi.ttf",
        "trebuc.ttf",
        "trebucbd.ttf",
        "trebucbi.ttf",
        "trebucit.ttf",
        "verdana.ttf",
        "verdanab.ttf",
        "verdanai.ttf",
        "verdanaz.ttf",
        "webdings.ttf",
        "wingding.ttf",
        "wingdng2.ttf",
        "wingdng3.ttf",
        "yugothb.ttc",
        "yugothl.ttc",
        "yugothm.ttc",
        "yugothr.ttc",
    ];
    Ok(SYSTEM_FILENAMES.contains(&name.as_str()))
}

fn validate_install_filename(name: &str, scope: InstallScope, system_root: &Path) -> Result<()> {
    filename(Path::new(name))?;
    ensure!(
        scope != InstallScope::Global
            || !system_filename_protected(&system_root.join(name), system_root)?,
        "此文件名与系统保护字体规则重合；请改用当前用户安装，以确保可安全撤回"
    );
    Ok(())
}

impl Backend for Native {
    fn validate_install_name(&self, name: &str, scope: InstallScope) -> Result<()> {
        validate_install_filename(name, scope, &self.root(InstallScope::Global)?)
    }
    fn root(&self, scope: InstallScope) -> Result<PathBuf> {
        if scope == InstallScope::User {
            return Ok(local_appdata()?
                .join("Microsoft")
                .join("Windows")
                .join("Fonts"));
        }
        let mut buffer = vec![0u16; 32768];
        let count = unsafe { GetWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
        ensure!(
            count > 0 && (count as usize) < buffer.len(),
            "无法取得 Windows 目录"
        );
        Ok(PathBuf::from(String::from_utf16(&buffer[..count as usize])?).join("Fonts"))
    }
    fn entries(&self, scope: InstallScope) -> Result<Vec<RegistryEntry>> {
        let key = match font_key(scope, false) {
            Ok(k) => k,
            Err(e)
                if scope == InstallScope::User
                    && e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(Vec::new());
            }
            Err(e) => return Err(e),
        };
        key.enum_values()
            .map(|r| {
                let (name, value) = r?;
                Ok(RegistryEntry {
                    name,
                    value: value.bytes,
                    value_type: value.vtype as u32,
                })
            })
            .collect()
    }
    fn put(&self, scope: InstallScope, entry: &RegistryEntry) -> Result<()> {
        valid_registry_name(&entry.name)?;
        ensure!(entry.value_type == 1, "只允许 REG_SZ 字体注册项");
        let key = font_key(scope, true)?;
        match key.get_raw_value(&entry.name) {
            Ok(existing) => {
                ensure!(
                    existing.vtype == RegType::REG_SZ && existing.bytes == entry.value,
                    "注册表项已被其他字体占用，未覆盖"
                );
                return Ok(());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("无法校验字体注册表冲突"),
        }
        key.set_raw_value(
            &entry.name,
            &RegValue {
                bytes: entry.value.clone(),
                vtype: RegType::REG_SZ,
            },
        )?;
        Ok(())
    }
    fn delete(&self, scope: InstallScope, entry: &RegistryEntry) -> Result<()> {
        valid_registry_name(&entry.name)?;
        let key = font_key(scope, true)?;
        let existing = key.get_raw_value(&entry.name)?;
        ensure!(
            existing.vtype as u32 == entry.value_type && existing.bytes == entry.value,
            "字体注册表项已变化，拒绝删除"
        );
        key.delete_value(&entry.name)?;
        Ok(())
    }
    fn protect(&self, path: &Path) -> Result<()> {
        ensure_no_reparse(path)?;
        let name = filename(path)?.to_ascii_lowercase();
        ensure!(
            !system_filename_protected(path, &self.root(InstallScope::Global)?)?,
            "系统常用字体只读，拒绝卸载：{name}"
        );
        let mut owner = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        let status = unsafe {
            GetNamedSecurityInfoW(
                wide(path).as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 || owner.is_null() {
            if !descriptor.is_null() {
                unsafe {
                    LocalFree(descriptor.cast());
                }
            }
            bail!("无法核实字体所有者，拒绝操作（Windows {status}）");
        }
        let mut sid = ptr::null_mut();
        let converted = unsafe { ConvertSidToStringSidW(owner, &mut sid) };
        let owner_text = if converted != 0 && !sid.is_null() {
            let mut count = 0;
            unsafe {
                while *sid.add(count) != 0 {
                    count += 1;
                }
            }
            let text = String::from_utf16(unsafe { std::slice::from_raw_parts(sid, count) });
            unsafe {
                LocalFree(sid.cast());
            }
            text.ok()
        } else {
            None
        };
        unsafe {
            LocalFree(descriptor.cast());
        }
        let owner_text = owner_text.context("无法核实字体所有者，拒绝操作")?;
        ensure!(
            owner_text != TRUSTED_INSTALLER
                && !["S-1-5-18", "S-1-5-19", "S-1-5-20"].contains(&owner_text.as_str()),
            "TrustedInstaller 或系统账户保护的字体只读"
        );
        Ok(())
    }
    fn load(&self, path: &Path) -> Result<()> {
        ensure!(
            unsafe { AddFontResourceW(wide(path).as_ptr()) } > 0,
            "字体已写入但 GDI 暂未载入；请重启使用字体的应用"
        );
        broadcast_font_change();
        Ok(())
    }
    fn unload(&self, path: &Path) -> Result<u32> {
        let value = wide(path);
        // RemoveFontResource must run until FALSE: every successful removal
        // releases one registration reference and is counted for rollback.
        let removed = remove_until_unloaded(|| unsafe { RemoveFontResourceW(value.as_ptr()) != 0 });
        broadcast_font_change();
        Ok(removed)
    }
    fn elevated(&self) -> bool {
        let mut token = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut needed = 0;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                (&mut elevation as *mut TOKEN_ELEVATION).cast(),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut needed,
            )
        };
        unsafe {
            CloseHandle(token);
        }
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

fn require_same_account_uac() -> Result<()> {
    let mut token = ptr::null_mut();
    ensure!(
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } != 0,
        "无法核实当前账户的管理员资格；可改用当前用户安装"
    );
    let mut elevation_type: TOKEN_ELEVATION_TYPE = 0;
    let mut needed = 0;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevationType,
            (&mut elevation_type as *mut TOKEN_ELEVATION_TYPE).cast(),
            std::mem::size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut needed,
        )
    };
    unsafe {
        CloseHandle(token);
    }
    ensure!(ok != 0, "无法核实当前账户的管理员资格；可改用当前用户安装");
    check_elevation_type(elevation_type)
}
fn check_elevation_type(elevation_type: TOKEN_ELEVATION_TYPE) -> Result<()> {
    ensure!(
        elevation_type == TokenElevationTypeLimited,
        "全局字体操作目前仅支持当前管理员账户的同账户 UAC 授权；标准账户暂不支持切换管理员凭据，请改用当前用户安装"
    );
    Ok(())
}

struct RequestArtifacts {
    paths: Vec<PathBuf>,
    cleanup_on_drop: bool,
}
impl RequestArtifacts {
    fn new(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            cleanup_on_drop: true,
        }
    }
    fn defer_cleanup(&mut self) {
        self.cleanup_on_drop = false;
    }
    fn push(&mut self, path: PathBuf) {
        self.paths.push(path);
    }
    fn cleanup_now(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
        self.paths.clear();
        self.cleanup_on_drop = false;
    }
}
impl Drop for RequestArtifacts {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            self.cleanup_now();
        }
    }
}

pub(super) fn elevate(
    paths: &AppPaths,
    operation: HelperOperation,
    registry_plan: HelperRegistryPlan,
) -> Result<OperationRecord> {
    // Reject credential-switching UAC before staging any privileged request.
    require_same_account_uac()?;
    let canonical = default_paths()?;
    ensure!(
        same_path(&paths.root, &canonical.root) && same_path(&paths.backups, &canonical.backups),
        "全局操作要求默认安全数据目录；请关闭自定义数据目录后重试"
    );
    ensure_no_reparse(&paths.root)?;
    let dir = paths.root.join("requests");
    ensure_no_reparse(&dir)?;
    let id = Uuid::new_v4().to_string();
    // Stage a font copy for the privileged reader. Its bytes are hash-checked
    // before use; the helper never receives an arbitrary source path to mutate.
    let expected_operation = operation.clone();
    let operation = stage_helper_operation(&dir, &id, operation)?;
    let request = dir.join(format!("{id}.json"));
    let response = dir.join(format!("{id}.result.json"));
    let mut artifact_paths = Vec::new();
    match &operation {
        HelperOperation::Install { source, .. } | HelperOperation::Replace { source, .. } => {
            artifact_paths.push(source.clone());
        }
        HelperOperation::Uninstall { .. } | HelperOperation::Restore { .. } => {}
    }
    let mut artifacts = RequestArtifacts::new(artifact_paths);
    let request_bytes = serde_json::to_vec(&HelperRequest {
        version: HELPER_REQUEST_VERSION,
        id: id.clone(),
        operation,
        registry_plan: registry_plan.clone(),
    })?;
    // The process argument is not a secret; it binds this writable file to the
    // exact operation the unelevated parent launched for this UAC request.
    let request_sha256 = digest(&request_bytes);
    write_new(&request, &request_bytes)?;
    artifacts.push(request.clone());
    let exe = std::env::current_exe()?;
    ensure_no_reparse(&exe)?;
    let exe_w = wide(&exe);
    let verb = wide("runas");
    // Embedded quotes cannot occur in a Windows filename; no shell is used.
    let parameters = wide(format!(
        r#"--font-operation "{}" {}"#,
        request.display(),
        request_sha256
    ));
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.lpVerb = verb.as_ptr();
    info.lpFile = exe_w.as_ptr();
    info.lpParameters = parameters.as_ptr();
    info.nShow = SW_HIDE;
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let error = unsafe { GetLastError() };
        if error == ERROR_CANCELLED {
            bail!("已取消管理员授权，未执行全局字体操作");
        }
        bail!("无法启动字体操作 helper（Windows {error}）");
    }
    // A launched helper may still be reading these files if waiting fails.
    // Preserve them for recovery unless its process is known to have exited.
    artifacts.defer_cleanup();
    ensure!(!info.hProcess.is_null(), "未取得 helper 进程");
    let wait = unsafe { WaitForSingleObject(info.hProcess, INFINITE) };
    let mut code = 1;
    let exit_ok = unsafe { GetExitCodeProcess(info.hProcess, &mut code) };
    unsafe {
        CloseHandle(info.hProcess);
    }
    ensure!(wait == 0, "无法等待字体操作 helper");
    let result = (|| -> Result<OperationRecord> {
        ensure!(exit_ok != 0, "无法读取字体操作 helper 退出码");
        ensure!(code == 0, "字体操作 helper 退出码不为零：{code}");
        let outcome: HelperResponse = read_json(&response)
            .with_context(|| format!("helper 未返回可验证结果（退出码 {code}）"))?;
        ensure!(
            outcome.request_sha256 == request_sha256,
            "helper 返回结果对应的请求摘要不符"
        );
        if let Some(error) = outcome.error {
            bail!("{error}");
        }
        let record = outcome.record.context("helper 缺少操作记录")?;
        let global_root = Native.root(InstallScope::Global)?;
        validate_helper_result(
            paths,
            &global_root,
            &expected_operation,
            &registry_plan,
            &record,
        )?;
        let journal = paths
            .root
            .join("operations")
            .join(format!("{}.json", record.id));
        let persisted: OperationRecord = read_json(&journal)?;
        let target_sha256 = if record.path.exists() {
            Some(digest(&font_bytes(&record.path)?))
        } else {
            None
        };
        let registry_entries = Native.entries(InstallScope::Global)?;
        validate_helper_postconditions(
            &record,
            &persisted,
            &registry_plan,
            target_sha256.as_deref(),
            &registry_entries,
        )?;
        Ok(record)
    })();
    artifacts.cleanup_now();
    if code == 0 {
        // A zero exit means this helper invocation successfully created the
        // response with create_new; on failure it could be pre-existing data.
        let _ = fs::remove_file(&response);
    }
    result
}

pub(super) fn handle_helper(path: &Path, expected_sha256: &str) -> Result<()> {
    ensure!(Native.elevated(), "字体 helper 需要本次操作的管理员授权");
    let paths = default_paths()?;
    if let Some(override_dir) = std::env::var_os("FONTMANAGER_DATA_DIR") {
        ensure!(
            same_path(Path::new(&override_dir), &paths.root),
            "全局 helper 拒绝自定义 FONTMANAGER_DATA_DIR；请使用默认数据目录"
        );
    }
    let requests = paths.root.join("requests");
    let _requests = DirectoryPins::new(&[&requests])?;
    ensure_no_reparse(&requests)?;
    ensure_no_reparse(path)?;
    ensure!(path.is_absolute(), "helper 请求必须是绝对路径");
    ensure!(
        path.parent().is_some_and(|p| same_path(p, &requests)),
        "helper 请求不在安全请求目录"
    );
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .context("请求文件名无效")?;
    valid_id(name)?;
    ensure!(
        path.extension().and_then(|s| s.to_str()) == Some("json"),
        "请求类型无效"
    );
    let request_bytes = read_bounded(path, MAX_JSON)?;
    let result = (|| -> Result<OperationRecord> {
        let manager = FontManager::new(paths.clone())?;
        execute_authorized_helper_request(
            &manager,
            &requests,
            &request_bytes,
            expected_sha256,
            name,
        )
    })();
    let response = match result {
        Ok(record) => HelperResponse {
            request_sha256: expected_sha256.to_owned(),
            record: Some(record),
            error: None,
        },
        Err(error) => HelperResponse {
            request_sha256: expected_sha256.to_owned(),
            record: None,
            error: Some(format!("{error:#}")),
        },
    };
    // A response never accepts an output path from the request. create_new
    // also prevents overwriting an existing file/hard link.
    write_new(
        &requests.join(format!("{name}.result.json")),
        &serde_json::to_vec_pretty(&response)?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_system_names_are_refused_for_global_install() {
        let system_root = Path::new(r"C:\Windows\Fonts");
        for name in [
            "arial-audit.ttf",
            "ComicNeue.ttf",
            "Yuji.ttf",
            "YuseiMagic.ttf",
            "arial.otf",
            "Abel-Regular.ttf",
        ] {
            assert!(validate_install_filename(name, InstallScope::Global, system_root).is_ok());
            assert!(validate_install_filename(name, InstallScope::User, system_root).is_ok());
        }
        for name in ["arial.ttf", "ARIALBD.TTF", "msyh.ttc", "seguiemj.ttf"] {
            assert!(validate_install_filename(name, InstallScope::Global, system_root).is_err());
            assert!(validate_install_filename(name, InstallScope::User, system_root).is_ok());
        }
    }
    #[test]
    fn gdi_unload_counts_every_success_and_stops_at_first_false() {
        for initial in [0, 1, 4] {
            let mut references = initial;
            let mut calls = 0;
            let removed = remove_until_unloaded(|| {
                calls += 1;
                if references == 0 {
                    false
                } else {
                    references -= 1;
                    true
                }
            });
            assert_eq!(removed, initial);
            assert_eq!(references, 0);
            assert_eq!(calls, initial + 1);
        }
    }
    #[test]
    fn only_a_limited_admin_token_can_start_same_account_uac() {
        use windows_sys::Win32::Security::{TokenElevationTypeDefault, TokenElevationTypeFull};
        assert!(check_elevation_type(TokenElevationTypeLimited).is_ok());
        for value in [TokenElevationTypeDefault, TokenElevationTypeFull, 0, -1] {
            let error = check_elevation_type(value).unwrap_err().to_string();
            assert!(error.contains("同账户 UAC"));
            assert!(error.contains("当前用户安装"));
        }
    }
    #[test]
    fn exact_system_font_names_apply_only_inside_windows_fonts() {
        let system_root = Path::new(r"C:\Windows\Fonts");
        let user_root = Path::new(r"C:\FontManagerFixtures\UserFonts");
        for name in ["arial.ttf", "ARIALBD.TTF", "msyh.ttc", "seguiemj.ttf"] {
            assert!(system_filename_protected(&system_root.join(name), system_root).unwrap());
            assert!(!system_filename_protected(&user_root.join(name), system_root).unwrap());
            assert!(
                !system_filename_protected(
                    &Path::new(r"C:\Windows\Fonts-user").join(name),
                    system_root
                )
                .unwrap()
            );
            assert!(
                system_filename_protected(
                    &Path::new(r"\\?\C:\Windows\Fonts").join(name),
                    system_root
                )
                .unwrap()
            );
        }
        for name in [
            "arial-audit.ttf",
            "ComicNeue.ttf",
            "Yuji.ttf",
            "YuseiMagic.ttf",
            "arial.otf",
        ] {
            assert!(!system_filename_protected(&system_root.join(name), system_root).unwrap());
        }
    }
    #[test]
    fn user_fonts_with_system_prefixes_still_receive_native_owner_checks() {
        let temp = tempfile::tempdir().unwrap();
        for name in [
            "arial-audit.ttf",
            "ComicNeue.ttf",
            "Yuji.ttf",
            "YuseiMagic.ttf",
        ] {
            let path = temp.path().join(name);
            // Protection checks do not load or register this temporary file.
            fs::write(&path, b"isolated owner-check fixture").unwrap();
            Native.protect(&path).unwrap();
        }
        assert!(
            Native
                .protect(&temp.path().join("unknown-owner.ttf"))
                .is_err()
        );
    }
    #[test]
    fn roots_are_standard_and_helper_is_not_run() {
        let roots = installed_roots();
        assert_eq!(roots.len(), 2);
        assert!(roots[0].0.ends_with("Microsoft/Windows/Fonts"));
        assert!(roots[1].0.ends_with("Fonts"));
    }
}

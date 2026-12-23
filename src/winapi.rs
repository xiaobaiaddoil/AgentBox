use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{
    BOOL, CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION,
    ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, GetLastError, HANDLE,
    HWND, INVALID_HANDLE_VALUE, LPARAM, RECT, SYSTEMTIME, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_READONLY, FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_INFO,
    FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_STANDARD_INFO, FILE_WRITE_ATTRIBUTES, FileAttributeTagInfo, FileBasicInfo,
    FileDispositionInfo, FileDispositionInfoEx, FileStandardInfo, GetFileInformationByHandleEx,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, OPEN_EXISTING,
    SetFileInformationByHandle,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
#[cfg(not(test))]
use windows_sys::Win32::System::Registry::REG_BINARY;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_ENUMERATE_SUB_KEYS,
    KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW,
    RegQueryInfoKeyW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcessId, GetExitCodeProcess, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    IsUserAnAdmin, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, MB_ICONERROR,
    MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW, SW_HIDE,
    SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW,
};

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Generates a process-wide unique temporary sibling path with timestamp/PID/counter entropy.
pub fn unique_temp_path(path: &Path) -> PathBuf {
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    // Mix timestamp, PID, and atomic sequence to make temporary names unpredictable
    let entropy = (nanos as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ ((std::process::id() as u64) << 32)
        ^ seq.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    PathBuf::from(format!(
        "{}.tmp.{}.{}.{:016x}",
        path.display(),
        std::process::id(),
        seq,
        entropy
    ))
}

/// Atomically creates a brand-new temporary sibling file using `CREATE_NEW`,
/// preventing symlink/hardlink pre-planting overwrites.
pub fn create_unique_temp_file(path: &Path) -> Result<(PathBuf, fs::File), String> {
    for _ in 0..32 {
        let tmp_path = unique_temp_path(path);
        match OpenOptions::new().write(true).create_new(true).open(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "创建临时文件失败 ({}): {e}",
                    tmp_path.display()
                ));
            }
        }
    }
    Err(format!(
        "创建唯一临时文件失败（多次冲突）: {}",
        path.display()
    ))
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        dw_flags: u32,
        lp_multi_byte_str: *const u8,
        cb_multi_byte: i32,
        lp_wide_char_str: *mut u16,
        cch_wide_char: i32,
    ) -> i32;
}

pub fn decode_ansi_acp(bytes: &[u8]) -> Result<String, String> {
    const CP_ACP: u32 = 0;
    const MB_ERR_INVALID_CHARS: u32 = 0x0000_0008;
    if bytes.is_empty() {
        return Ok(String::new());
    }
    let len = i32::try_from(bytes.len()).map_err(|_| "文件过大，无法按 ANSI 解码".to_string())?;
    unsafe {
        let needed = MultiByteToWideChar(
            CP_ACP,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            ptr::null_mut(),
            0,
        );
        if needed <= 0 {
            let err = GetLastError();
            return Err(format!("ANSI 解码失败 (Win32 错误码: {err})"));
        }
        let mut buf: Vec<u16> = vec![0u16; needed as usize];
        let written = MultiByteToWideChar(
            CP_ACP,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            buf.as_mut_ptr(),
            needed,
        );
        if written <= 0 {
            let err = GetLastError();
            return Err(format!("ANSI 解码失败 (Win32 错误码: {err})"));
        }
        buf.truncate(written as usize);
        Ok(String::from_utf16_lossy(&buf))
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn local_timestamp_compact() -> String {
    unsafe {
        let mut st: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut st);
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    }
}

pub fn atomic_replace_file(src: &Path, dst: &Path) -> Result<(), String> {
    let wsrc = to_wide(&src.to_string_lossy());
    let wdst = to_wide(&dst.to_string_lossy());
    unsafe {
        let ok = MoveFileExW(
            wsrc.as_ptr(),
            wdst.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        );
        if ok == 0 {
            let err = GetLastError();
            return Err(format!(
                "原子替换文件失败 ({} -> {}): Win32 错误码 {err}",
                src.display(),
                dst.display()
            ));
        }
    }
    Ok(())
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

pub fn is_in_sandbox() -> bool {
    let dll = to_wide("SbieDll.dll");
    unsafe { !GetModuleHandleW(dll.as_ptr()).is_null() }
}

/// Returns the current Sandboxie box name when executing inside a sandbox.
/// Uses `GetModuleHandleW` only (never `LoadLibraryW`) so host processes stay unpolluted.
pub fn current_sandbox_name() -> Option<String> {
    type SbieApiQueryProcessFn = unsafe extern "system" fn(
        process_id: *mut core::ffi::c_void,
        box_name: *mut u16,
        image_name: *mut u16,
        sid: *mut u16,
        session_id: *mut u32,
    ) -> i32;
    let dll = to_wide("SbieDll.dll");
    unsafe {
        let hmod = GetModuleHandleW(dll.as_ptr());
        if hmod.is_null() {
            return None;
        }
        let proc_ptr = GetProcAddress(hmod, c"SbieApi_QueryProcess".as_ptr().cast())?;
        let query_fn: SbieApiQueryProcessFn = std::mem::transmute(proc_ptr);
        let mut box_buf = [0u16; 256];
        let pid = GetCurrentProcessId() as usize as *mut core::ffi::c_void;
        let status = query_fn(
            pid,
            box_buf.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        if status != 0 {
            return None;
        }
        let len = box_buf.iter().position(|&c| c == 0).unwrap_or(box_buf.len());
        if len == 0 {
            return None;
        }
        let name = String::from_utf16_lossy(&box_buf[..len]).trim().to_string();
        if name.is_empty() { None } else { Some(name) }
    }
}

/// Returns the executable basename (e.g. `Antigravity.exe`) for a given Windows PID
/// using `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `QueryFullProcessImageNameW`.
pub fn get_process_exe_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf: Vec<u16> = vec![0; 1024];
        let mut size: u32 = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(handle);
        if ok == 0 || size == 0 {
            return None;
        }
        buf.truncate(size as usize);
        let full = std::ffi::OsString::from_wide(&buf);
        Path::new(&full)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    }
}

struct WindowSearchCtx {
    pids: std::collections::HashSet<u32>,
    visible_hwnd: HWND,
    hidden_hwnd: HWND,
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam as *mut WindowSearchCtx) };
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if !ctx.pids.contains(&pid) {
        return 1;
    }
    let owner = unsafe { GetWindow(hwnd, GW_OWNER) };
    if !owner.is_null() {
        return 1;
    }
    let title_len = unsafe { GetWindowTextLengthW(hwnd) };
    if title_len <= 0 {
        return 1;
    }
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    if (ex_style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)) != 0 {
        return 1;
    }
    let visible = unsafe { IsWindowVisible(hwnd) != 0 };
    if visible {
        if ctx.visible_hwnd.is_null() {
            ctx.visible_hwnd = hwnd;
        }
    } else if ctx.hidden_hwnd.is_null() {
        let iconic = unsafe { IsIconic(hwnd) != 0 };
        if !iconic {
            let mut rect: RECT = unsafe { std::mem::zeroed() };
            if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
                let w = rect.right.saturating_sub(rect.left);
                let h = rect.bottom.saturating_sub(rect.top);
                if w < 100 || h < 100 {
                    return 1;
                }
            }
        }
        ctx.hidden_hwnd = hwnd;
    }
    1
}

/// Checks whether any of the given PIDs owns a visible top-level titled application window.
pub fn has_visible_main_window(pids: &[u32]) -> bool {
    if pids.is_empty() {
        return false;
    }
    let mut ctx = WindowSearchCtx {
        pids: pids.iter().copied().collect(),
        visible_hwnd: ptr::null_mut(),
        hidden_hwnd: ptr::null_mut(),
    };
    unsafe {
        EnumWindows(Some(enum_windows_proc), &mut ctx as *mut WindowSearchCtx as LPARAM);
    }
    !ctx.visible_hwnd.is_null()
}

/// Attempts to show/restore and foreground a top-level titled window belonging to `pids`.
/// Returns `true` if a window was found and activated.
pub fn restore_and_focus_window_for_pids(pids: &[u32]) -> bool {
    if pids.is_empty() {
        return false;
    }
    let mut ctx = WindowSearchCtx {
        pids: pids.iter().copied().collect(),
        visible_hwnd: ptr::null_mut(),
        hidden_hwnd: ptr::null_mut(),
    };
    unsafe {
        EnumWindows(Some(enum_windows_proc), &mut ctx as *mut WindowSearchCtx as LPARAM);
        let target = if !ctx.visible_hwnd.is_null() {
            ctx.visible_hwnd
        } else {
            ctx.hidden_hwnd
        };
        if target.is_null() {
            return false;
        }
        if IsWindowVisible(target) == 0 {
            ShowWindow(target, SW_SHOW);
        }
        if IsIconic(target) != 0 {
            ShowWindow(target, SW_RESTORE);
        } else {
            ShowWindow(target, SW_SHOW);
        }
        SetForegroundWindow(target);
        true
    }
}

pub fn is_sbie_service_running() -> bool {
    unsafe {
        let scm = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return false;
        }
        let svc_name = to_wide("SbieSvc");
        let svc = OpenServiceW(scm, svc_name.as_ptr(), SERVICE_QUERY_STATUS);
        if svc.is_null() {
            CloseServiceHandle(scm);
            return false;
        }
        let mut status: SERVICE_STATUS = std::mem::zeroed();
        let ok = QueryServiceStatus(svc, &mut status) != 0;
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
        ok && status.dwCurrentState == SERVICE_RUNNING
    }
}

pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    pub fn try_acquire(name: &str) -> Option<Self> {
        let wname = to_wide(name);
        unsafe {
            let h = CreateMutexW(ptr::null(), 1, wname.as_ptr());
            if h.is_null() {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(h);
                return None;
            }
            Some(Self { handle: h })
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_null() {
                CloseHandle(self.handle);
            }
        }
    }
}

pub fn show_message_box(title: &str, text: &str, level: &str) {
    let flags = match level {
        "error" => MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
        "warning" => MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST,
        _ => MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
    };
    let wtitle = to_wide(title);
    let wtext = to_wide(text);
    unsafe {
        MessageBoxW(ptr::null_mut(), wtext.as_ptr(), wtitle.as_ptr(), flags);
    }
}

pub fn quote_win_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            out.push_str(&"\\".repeat(backslashes * 2 + 1));
            out.push('"');
            backslashes = 0;
        } else {
            out.push_str(&"\\".repeat(backslashes));
            out.push(ch);
            backslashes = 0;
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

/// Launches the current executable with UAC elevation (`runas`), waits for completion,
/// and returns its exit code. Returns `Err` if user cancelled UAC or launch failed.
pub fn run_elevated_self(args: &[String]) -> Result<u32, String> {
    if args.iter().any(|a| a.contains('\0')) {
        return Err("拒绝执行包含空字符 (NUL) 的提权参数。".to_string());
    }
    let exe = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;
    let exe_str = exe.to_string_lossy().to_string();
    let params = args
        .iter()
        .map(|a| quote_win_arg(a))
        .collect::<Vec<_>>()
        .join(" ");

    let verb = to_wide("runas");
    let file = to_wide(&exe_str);
    let wparams = to_wide(&params);

    unsafe {
        let mut sei: SHELLEXECUTEINFOW = std::mem::zeroed();
        sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOCLOSEPROCESS;
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = file.as_ptr();
        sei.lpParameters = wparams.as_ptr();
        sei.nShow = SW_HIDE;

        if ShellExecuteExW(&mut sei) == 0 {
            let err = GetLastError();
            if err == 1223 {
                return Err("已取消管理员授权，配置未修改。".to_string());
            }
            return Err(format!("请求管理员权限失败 (Win32 错误码: {err})"));
        }

        if sei.hProcess.is_null() {
            return Err("提权进程句柄为空，无法确认配置是否修改成功。".to_string());
        }

        const ELEVATED_WAIT_TIMEOUT_MS: u32 = 120_000;
        const WAIT_OBJECT_0: u32 = 0;
        let wait_rc = WaitForSingleObject(sei.hProcess, ELEVATED_WAIT_TIMEOUT_MS);
        if wait_rc == WAIT_TIMEOUT {
            CloseHandle(sei.hProcess);
            return Err(
                "等待管理员操作进程超时（超过 120 秒未返回），请检查后台状态后手动刷新。"
                    .to_string(),
            );
        }
        if wait_rc != WAIT_OBJECT_0 {
            let err = GetLastError();
            CloseHandle(sei.hProcess);
            return Err(format!(
                "等待管理员操作进程失败 (wait_rc={wait_rc}, Win32 错误码: {err})，请手动刷新确认配置状态。"
            ));
        }
        let mut exit_code: u32 = 0;
        let got_code = GetExitCodeProcess(sei.hProcess, &mut exit_code) != 0;
        CloseHandle(sei.hProcess);
        if !got_code {
            return Err("获取提权进程退出码失败，请手动刷新确认配置状态。".to_string());
        }
        Ok(exit_code)
    }
}

/// Opens an `http://` or `https://` URL directly via Win32 `ShellExecuteExW` (`open` verb)
/// without invoking `cmd.exe`. Enforces `http://`/`https://` scheme and `SEE_MASK_NOASYNC`.
pub fn open_http_url_via_shell(url: &str) -> Result<(), String> {
    const SEE_MASK_NOASYNC: u32 = 0x0000_0100;
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let valid_scheme = lower.starts_with("http://") || lower.starts_with("https://");
    if !valid_scheme
        || trimmed.len() > 4096
        || trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '"' || c == '\\')
    {
        return Err("无效或不安全的 HTTP/HTTPS URL".to_string());
    }
    let verb = to_wide("open");
    let file = to_wide(trimmed);
    unsafe {
        let mut sei: SHELLEXECUTEINFOW = std::mem::zeroed();
        sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        sei.fMask = SEE_MASK_NOASYNC;
        sei.lpVerb = verb.as_ptr();
        sei.lpFile = file.as_ptr();
        sei.nShow = SW_SHOWNORMAL;
        if ShellExecuteExW(&mut sei) == 0 {
            let err = GetLastError();
            return Err(format!("通过 ShellExecuteExW 打开链接失败 (Win32 错误码: {err})"));
        }
    }
    Ok(())
}

pub(crate) fn path_has_reparse_point_from_root_ex(path: &Path, require_exists: bool) -> bool {
    if !path.is_absolute() {
        return true;
    }
    let mut acc = PathBuf::new();
    for comp in path.components() {
        if matches!(
            comp,
            std::path::Component::CurDir | std::path::Component::ParentDir
        ) {
            return true;
        }
        acc.push(comp);
        if matches!(
            comp,
            std::path::Component::Prefix(_) | std::path::Component::RootDir
        ) {
            continue;
        }
        match fs::symlink_metadata(&acc) {
            Ok(meta) => {
                if meta.file_type().is_symlink()
                    || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                {
                    return true;
                }
            }
            Err(e) if !require_exists && e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return true,
        }
    }
    false
}

fn path_has_reparse_point_from_root(path: &Path) -> bool {
    path_has_reparse_point_from_root_ex(path, true)
}

#[derive(Debug)]
pub enum SafeDeleteError {
    NotFound,
    Security(String),
    Io(std::io::Error),
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn open_for_safe_delete(path: &Path, desired_access: u32) -> Result<OwnedHandle, SafeDeleteError> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            desired_access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let err = unsafe { GetLastError() };
        if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
            return Err(SafeDeleteError::NotFound);
        }
        return Err(SafeDeleteError::Io(std::io::Error::from_raw_os_error(
            err as i32,
        )));
    }
    Ok(OwnedHandle(handle))
}

fn verify_handle_no_reparse_and_type(
    handle: HANDLE,
    path: &Path,
    expect_dir: bool,
) -> Result<u32, SafeDeleteError> {
    let mut tag_info: windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TAG_INFO =
        unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileAttributeTagInfo,
            (&mut tag_info as *mut windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TAG_INFO)
                .cast(),
            std::mem::size_of_val(&tag_info) as u32,
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(SafeDeleteError::Io(std::io::Error::from_raw_os_error(
            err as i32,
        )));
    }
    if (tag_info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(SafeDeleteError::Security(format!(
            "安全拦截：路径包含符号链接或重解析点 ({})",
            path.display()
        )));
    }
    let is_dir = (tag_info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
    if is_dir != expect_dir {
        return Err(SafeDeleteError::Security(format!(
            "安全拦截：目标对象类型已变化 ({})",
            path.display()
        )));
    }
    Ok(tag_info.FileAttributes)
}

fn check_single_link_if_file(handle: HANDLE, path: &Path, expect_dir: bool) -> Result<(), SafeDeleteError> {
    if expect_dir {
        return Ok(());
    }
    let mut std_info: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileStandardInfo,
            (&mut std_info as *mut FILE_STANDARD_INFO).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(SafeDeleteError::Io(std::io::Error::from_raw_os_error(
            err as i32,
        )));
    }
    if std_info.NumberOfLinks > 1 {
        return Err(SafeDeleteError::Security(format!(
            "安全拦截：目标文件存在多个硬链接，拒绝修改共享只读属性 ({})",
            path.display()
        )));
    }
    Ok(())
}

/// Safely deletes a single regular file or empty directory via an opened non-reparse handle.
/// Prefers `FileDispositionInfoEx` with `FILE_DISPOSITION_FLAG_DELETE |
/// FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE` (no `POSIX_SEMANTICS`) so read-only
/// attributes (such as Sandboxie sandbox root directories) never need to be cleared on disk
/// and shared hard-link attributes are never altered.
pub fn delete_file_or_empty_dir_no_follow(
    path: &Path,
    expect_dir: bool,
) -> Result<(), SafeDeleteError> {
    let handle = open_for_safe_delete(path, DELETE | FILE_READ_ATTRIBUTES)?;
    let attrs = verify_handle_no_reparse_and_type(handle.0, path, expect_dir)?;

    let disp_ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            handle.0,
            FileDispositionInfoEx,
            (&disp_ex as *const FILE_DISPOSITION_INFO_EX).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let ex_err = unsafe { GetLastError() };
    if !matches!(
        ex_err,
        ERROR_INVALID_PARAMETER | ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED
    ) {
        return Err(SafeDeleteError::Io(std::io::Error::from_raw_os_error(
            ex_err as i32,
        )));
    }

    // Compatibility fallback for older Windows/filesystems that do not support FileDispositionInfoEx.
    if (attrs & FILE_ATTRIBUTE_READONLY) == 0 {
        let disp = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        let ok = unsafe {
            SetFileInformationByHandle(
                handle.0,
                FileDispositionInfo,
                (&disp as *const FILE_DISPOSITION_INFO).cast(),
                std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = unsafe { GetLastError() };
        return Err(SafeDeleteError::Io(std::io::Error::from_raw_os_error(
            err as i32,
        )));
    }

    check_single_link_if_file(handle.0, path, expect_dir)?;
    drop(handle);

    let rw_handle =
        open_for_safe_delete(path, DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)?;
    verify_handle_no_reparse_and_type(rw_handle.0, path, expect_dir)?;
    check_single_link_if_file(rw_handle.0, path, expect_dir)?;

    let mut orig_basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            rw_handle.0,
            FileBasicInfo,
            (&mut orig_basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(SafeDeleteError::Io(std::io::Error::from_raw_os_error(
            err as i32,
        )));
    }

    let cleared = orig_basic.FileAttributes & !FILE_ATTRIBUTE_READONLY;
    let updated_basic = FILE_BASIC_INFO {
        FileAttributes: if cleared == 0 {
            FILE_ATTRIBUTE_NORMAL
        } else {
            cleared
        },
        ..orig_basic
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            rw_handle.0,
            FileBasicInfo,
            (&updated_basic as *const FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(SafeDeleteError::Io(std::io::Error::from_raw_os_error(
            err as i32,
        )));
    }

    let disp = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    let ok = unsafe {
        SetFileInformationByHandle(
            rw_handle.0,
            FileDispositionInfo,
            (&disp as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if ok == 0 {
        let del_err = unsafe { GetLastError() };
        unsafe {
            SetFileInformationByHandle(
                rw_handle.0,
                FileBasicInfo,
                (&orig_basic as *const FILE_BASIC_INFO).cast(),
                std::mem::size_of::<FILE_BASIC_INFO>() as u32,
            );
        }
        return Err(SafeDeleteError::Io(std::io::Error::from_raw_os_error(
            del_err as i32,
        )));
    }
    Ok(())
}

/// Parses a Windows service `ImagePath` string into the executable path.
pub fn parse_service_image_exe_path(raw: &str) -> Option<PathBuf> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix(r"\??\") {
        s = rest;
    }
    let mut exe_part = if let Some(after_quote) = s.strip_prefix('"') {
        let end = after_quote.find('"')?;
        &after_quote[..end]
    } else {
        let lower = s.to_ascii_lowercase();
        let mut matched_end = None;
        let mut offset = 0usize;
        while let Some(rel) = lower[offset..].find(".exe") {
            let end_idx = offset + rel + 4;
            let next_ok = lower[end_idx..]
                .chars()
                .next()
                .map(|c| c.is_ascii_whitespace())
                .unwrap_or(true);
            if next_ok {
                matched_end = Some(end_idx);
                break;
            }
            offset = end_idx;
        }
        if let Some(end_idx) = matched_end {
            &s[..end_idx]
        } else {
            s.split_whitespace().next()?
        }
    };
    exe_part = exe_part.trim();
    if let Some(rest) = exe_part.strip_prefix(r"\??\") {
        exe_part = rest.trim();
    }
    let mut expanded = exe_part.to_string();
    for (prefix, env_key) in [
        ("%systemroot%", "SystemRoot"),
        ("%programfiles%", "ProgramFiles"),
        ("%programfiles(x86)%", "ProgramFiles(x86)"),
        ("%programw6432%", "ProgramW6432"),
        ("%systemdrive%", "SystemDrive"),
    ] {
        if expanded.to_ascii_lowercase().starts_with(prefix) {
            if let Ok(val) = std::env::var(env_key) {
                let val_trimmed = val.trim_end_matches('\\');
                expanded = format!("{val_trimmed}{}", &expanded[prefix.len()..]);
            }
            break;
        }
    }
    if expanded.is_empty() {
        None
    } else {
        Some(PathBuf::from(expanded))
    }
}

/// Detects the trusted Sandboxie-Plus installation directory from the HKLM `SbieSvc` service registration.
pub fn detect_trusted_sandboxie_dir() -> Option<PathBuf> {
    let subkey = r"SYSTEM\CurrentControlSet\Services\SbieSvc";
    let (raw, _) = read_reg_named_str_with_type(HKEY_LOCAL_MACHINE, subkey, Some("ImagePath"))?;
    let exe = parse_service_image_exe_path(&raw)?;
    let dir = exe.parent()?.to_path_buf();
    if dir.is_dir() { Some(dir) } else { None }
}

fn normalize_path_for_trust_cmp(p: &Path) -> Option<String> {
    let resolved = fs::canonicalize(p).ok()?;
    let s = resolved.to_string_lossy().replace('/', "\\");
    let stripped = s
        .trim()
        .trim_start_matches(r"\\?\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    if stripped.is_empty() {
        None
    } else {
        Some(stripped)
    }
}

fn is_system_drive_program_files_path(cand_norm: &str, system_drive: &str) -> bool {
    let drv = system_drive.trim().trim_end_matches('\\').to_ascii_lowercase();
    let drv_prefix = if drv.len() == 2 && drv.ends_with(':') {
        drv
    } else {
        "c:".to_string()
    };
    let pf = format!(r"{drv_prefix}\program files\");
    let pf86 = format!(r"{drv_prefix}\program files (x86)\");
    (cand_norm.starts_with(&pf) && cand_norm.len() > pf.len())
        || (cand_norm.starts_with(&pf86) && cand_norm.len() > pf86.len())
}

/// Verifies whether `dir` is a trusted Sandboxie-Plus directory safe to use under UAC elevation.
pub fn is_trusted_elevated_sandboxie_dir(dir: &Path) -> bool {
    if !dir.is_absolute() || !dir.is_dir() || path_has_reparse_point_from_root(dir) {
        return false;
    }
    let start_exe = dir.join("Start.exe");
    if start_exe.exists() && path_has_reparse_point_from_root(&start_exe) {
        return false;
    }
    let sandman_exe = dir.join("SandMan.exe");
    if sandman_exe.exists() && path_has_reparse_point_from_root(&sandman_exe) {
        return false;
    }
    let Some(cand_norm) = normalize_path_for_trust_cmp(dir) else {
        return false;
    };
    if let Some(svc_dir) = detect_trusted_sandboxie_dir() {
        if path_has_reparse_point_from_root(&svc_dir) {
            return false;
        }
        return normalize_path_for_trust_cmp(&svc_dir)
            .map(|svc_norm| svc_norm == cand_norm)
            .unwrap_or(false);
    }
    // Fallback when SbieSvc registry entry is unreadable: require an admin-protected SystemDrive Program Files location
    let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    is_system_drive_program_files_path(&cand_norm, &sys_drive) && start_exe.is_file()
}

fn expand_reg_env_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var_name = &after[..end];
            if !var_name.is_empty()
                && !var_name.contains(['\\', '/', ' '])
                && let Ok(val) = std::env::var(var_name)
            {
                out.push_str(&val);
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('%');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn read_reg_named_str_with_type_sam(
    root: HKEY,
    subkey: &str,
    value_name: Option<&str>,
    sam_extra: u32,
) -> Option<(String, u32)> {
    let wsub = to_wide(subkey);
    let wval_name = value_name.map(to_wide);
    let val_ptr = wval_name
        .as_ref()
        .map(|v| v.as_ptr())
        .unwrap_or(ptr::null());
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        if RegOpenKeyExW(root, wsub.as_ptr(), 0, KEY_READ | sam_extra, &mut hkey) != 0 {
            return None;
        }
        let mut data_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let rc = RegQueryValueExW(
            hkey,
            val_ptr,
            ptr::null_mut(),
            &mut data_type,
            ptr::null_mut(),
            &mut byte_len,
        );
        if rc != 0
            || (data_type != REG_SZ && data_type != REG_EXPAND_SZ)
            || !byte_len.is_multiple_of(2)
        {
            RegCloseKey(hkey);
            return None;
        }
        if byte_len == 0 {
            RegCloseKey(hkey);
            return Some((String::new(), data_type));
        }
        let u16_len = (byte_len as usize) / 2;
        let mut buf: Vec<u16> = vec![0; u16_len];
        let mut actual_len = byte_len;
        let rc2 = RegQueryValueExW(
            hkey,
            val_ptr,
            ptr::null_mut(),
            &mut data_type,
            buf.as_mut_ptr() as *mut u8,
            &mut actual_len,
        );
        RegCloseKey(hkey);
        if rc2 != 0
            || (data_type != REG_SZ && data_type != REG_EXPAND_SZ)
            || !actual_len.is_multiple_of(2)
        {
            return None;
        }
        buf.truncate((actual_len as usize) / 2);
        while buf.last() == Some(&0) {
            buf.pop();
        }
        let s = String::from_utf16(&buf).ok()?;
        Some((s, data_type))
    }
}

fn read_reg_named_str_with_type(
    root: HKEY,
    subkey: &str,
    value_name: Option<&str>,
) -> Option<(String, u32)> {
    read_reg_named_str_with_type_sam(root, subkey, value_name, 0)
}

fn read_reg_named_str_expanded_sam(
    root: HKEY,
    subkey: &str,
    value_name: Option<&str>,
    sam_extra: u32,
) -> Option<String> {
    let (raw, dtype) = read_reg_named_str_with_type_sam(root, subkey, value_name, sam_extra)?;
    let expanded = if dtype == REG_EXPAND_SZ {
        expand_reg_env_vars(&raw)
    } else {
        raw
    };
    let s = expanded.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn read_reg_named_str_raw(root: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    read_reg_named_str_expanded_sam(root, subkey, value_name, 0)
}

fn hkcu_key_exists(subkey: &str) -> bool {
    let wsub = to_wide(subkey);
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, wsub.as_ptr(), 0, KEY_READ, &mut hkey) == 0 {
            RegCloseKey(hkey);
            true
        } else {
            false
        }
    }
}

fn delete_hkcu_key_if_empty(subkey: &str) -> Result<bool, String> {
    let wsub = to_wide(subkey);
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        let rc = RegOpenKeyExW(HKEY_CURRENT_USER, wsub.as_ptr(), 0, KEY_READ, &mut hkey);
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        if rc != 0 {
            return Err(format!("打开注册表项失败 ({subkey}): code={rc}"));
        }
        let mut subkeys: u32 = 0;
        let mut values: u32 = 0;
        let qrc = RegQueryInfoKeyW(
            hkey,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut subkeys,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut values,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        RegCloseKey(hkey);
        if qrc != 0 {
            return Err(format!("查询注册表项信息失败 ({subkey}): code={qrc}"));
        }
        if subkeys > 0 || values > 0 {
            return Ok(false);
        }
        let drc = RegDeleteKeyW(HKEY_CURRENT_USER, wsub.as_ptr());
        if drc != 0 && drc != ERROR_FILE_NOT_FOUND {
            return Err(format!("删除空注册表项失败 ({subkey}): code={drc}"));
        }
        Ok(drc == 0)
    }
}

fn delete_hkcu_default_value(subkey: &str) -> Result<(), String> {
    let wsub = to_wide(subkey);
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        let rc = RegOpenKeyExW(HKEY_CURRENT_USER, wsub.as_ptr(), 0, KEY_SET_VALUE, &mut hkey);
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if rc != 0 {
            return Err(format!("打开注册表项失败 ({subkey}): code={rc}"));
        }
        let rc2 = RegDeleteValueW(hkey, ptr::null());
        RegCloseKey(hkey);
        if rc2 != 0 && rc2 != ERROR_FILE_NOT_FOUND {
            return Err(format!("删除注册表默认值失败 ({subkey}): code={rc2}"));
        }
    }
    Ok(())
}

fn read_reg_named_str(root: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    let s = read_reg_named_str_raw(root, subkey, value_name)?
        .trim_matches('"')
        .to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn read_reg_default_str(root: HKEY, subkey: &str) -> Option<String> {
    read_reg_named_str(root, subkey, None)
}

/// Detects the current Windows 10/11 URL association ProgIds (e.g. `MSEdgeHTM`, `ChromeHTML`)
/// from `UserChoice` and `UserChoiceLatest\ProgId` for http/https.
pub fn detect_url_progids() -> Vec<String> {
    let subkeys = [
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\http\UserChoice",
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\http\UserChoiceLatest\ProgId",
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoiceLatest\ProgId",
    ];
    let mut out = Vec::new();
    for sk in subkeys {
        if let Some(pid) = read_reg_named_str(HKEY_CURRENT_USER, sk, Some("ProgId")) {
            if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&pid)) {
                out.push(pid);
            }
        }
    }
    out
}

pub fn detect_chrome_exe() -> Option<String> {
    let subkey = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\chrome.exe";
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        if let Some(p) = read_reg_default_str(root, subkey) {
            if Path::new(&p).exists() {
                return Some(p);
            }
        }
    }
    let mut fallbacks = vec![
        r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_string(),
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe".to_string(),
    ];
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        fallbacks.push(format!(r"{local}\Google\Chrome\Application\chrome.exe"));
    }
    for cand in fallbacks {
        if Path::new(&cand).exists() {
            return Some(cand);
        }
    }
    None
}

/// Detects the installed OpenAI ChatGPT / Codex MSIX desktop executable via Windows AppModel registry.
/// Returns the physical `ChatGPT.exe` / `Codex.exe` inside the package root if readable.
pub fn detect_openai_desktop_exe() -> Option<PathBuf> {
    let repo_subkey =
        r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
    let wsub = to_wide(repo_subkey);
    let mut matching_pkg_names: Vec<String> = Vec::new();
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            wsub.as_ptr(),
            0,
            KEY_READ | KEY_ENUMERATE_SUB_KEYS,
            &mut hkey,
        ) == 0
        {
            let mut idx: u32 = 0;
            loop {
                let mut name_buf: [u16; 260] = [0; 260];
                let mut name_len: u32 = name_buf.len() as u32;
                let rc = RegEnumKeyExW(
                    hkey,
                    idx,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                if rc != 0 {
                    break;
                }
                idx += 1;
                let name = std::ffi::OsString::from_wide(&name_buf[..name_len as usize])
                    .to_string_lossy()
                    .into_owned();
                let lower = name.to_ascii_lowercase();
                if lower.starts_with("openai.codex_") || lower.starts_with("openai.chatgpt_") {
                    matching_pkg_names.push(name);
                }
            }
            RegCloseKey(hkey);
        }
    }
    // Prefer newest version when multiple package registrations exist
    matching_pkg_names.sort();
    for pkg in matching_pkg_names.into_iter().rev() {
        let pkg_key = format!(r"{repo_subkey}\{pkg}");
        if let Some(root) = read_reg_named_str(HKEY_CURRENT_USER, &pkg_key, Some("PackageRootFolder"))
        {
            let root_path = PathBuf::from(&root);
            for rel in [
                r"app\ChatGPT.exe",
                r"app\Codex.exe",
                "ChatGPT.exe",
                "Codex.exe",
            ] {
                let cand = root_path.join(rel);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn set_reg_default_str_with_type(
    root: HKEY,
    subkey: &str,
    value: &str,
    reg_type: u32,
) -> Result<(), String> {
    let safe_type = if reg_type == REG_EXPAND_SZ {
        REG_EXPAND_SZ
    } else {
        REG_SZ
    };
    let wsub = to_wide(subkey);
    let wval = to_wide(value);
    let byte_len = (wval.len() * std::mem::size_of::<u16>()) as u32;
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        let rc = RegCreateKeyExW(
            root,
            wsub.as_ptr(),
            0,
            ptr::null_mut(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            ptr::null(),
            &mut hkey,
            ptr::null_mut(),
        );
        if rc != 0 {
            return Err(format!("创建注册表项失败 ({subkey}): code={rc}"));
        }
        let rc2 = RegSetValueExW(
            hkey,
            ptr::null(),
            0,
            safe_type,
            wval.as_ptr() as *const u8,
            byte_len,
        );
        RegCloseKey(hkey);
        if rc2 != 0 {
            return Err(format!("写入注册表值失败 ({subkey}): code={rc2}"));
        }
    }
    Ok(())
}

fn set_reg_default_str(root: HKEY, subkey: &str, value: &str) -> Result<(), String> {
    set_reg_default_str_with_type(root, subkey, value, REG_SZ)
}

/// Writes a classes registry `(default)` string inside a Sandboxie sandbox.
/// On Sandboxie-Plus 5.74+, direct writes to `HKCU\Software\Classes` return `ERROR_ACCESS_DENIED` / `ERROR_FILE_NOT_FOUND`,
/// whereas `HKEY_CLASSES_ROOT\<subkey>` lands cleanly inside the sandbox's virtual `RegHive` (never touching host HKLM).
/// Guarded by `is_in_sandbox()` so it can never mutate host `HKCR`.
pub fn set_sandbox_classes_default_str(subkey: &str, value: &str) -> Result<(), String> {
    if !is_in_sandbox() {
        return Err(
            "安全保护：拒绝在宿主机进程写入 HKEY_CLASSES_ROOT 注册表。".to_string(),
        );
    }
    match set_reg_default_str(HKEY_CLASSES_ROOT, subkey, value) {
        Ok(()) => Ok(()),
        Err(hkcr_err) => {
            let full = format!(r"Software\Classes\{subkey}");
            set_reg_default_str(HKEY_CURRENT_USER, &full, value)
                .map_err(|hkcu_err| format!("{hkcr_err}；回退 HKCU 失败: {hkcu_err}"))
        }
    }
}

pub fn read_hkcu_named_str(subkey: &str, name: &str) -> Option<String> {
    read_reg_named_str(HKEY_CURRENT_USER, subkey, Some(name))
}

pub fn read_hkcu_named_dword(subkey: &str, name: &str) -> Option<u32> {
    let wsub = to_wide(subkey);
    let wname = to_wide(name);
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, wsub.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let mut data_type: u32 = 0;
        let mut val: u32 = 0;
        let mut byte_len: u32 = std::mem::size_of::<u32>() as u32;
        let rc = RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            ptr::null_mut(),
            &mut data_type,
            &mut val as *mut u32 as *mut u8,
            &mut byte_len,
        );
        RegCloseKey(hkey);
        if rc == 0 && data_type == REG_DWORD && byte_len == 4 {
            Some(val)
        } else {
            None
        }
    }
}

pub fn set_hkcu_named_str(subkey: &str, name: &str, value: &str) -> Result<(), String> {
    let wsub = to_wide(subkey);
    let wname = to_wide(name);
    let wval = to_wide(value);
    let byte_len = (wval.len() * std::mem::size_of::<u16>()) as u32;
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        let rc = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wsub.as_ptr(),
            0,
            ptr::null_mut(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            ptr::null(),
            &mut hkey,
            ptr::null_mut(),
        );
        if rc != 0 {
            return Err(format!("创建注册表项失败 ({subkey}): code={rc}"));
        }
        let rc2 = RegSetValueExW(
            hkey,
            wname.as_ptr(),
            0,
            REG_SZ,
            wval.as_ptr() as *const u8,
            byte_len,
        );
        RegCloseKey(hkey);
        if rc2 != 0 {
            return Err(format!("写入注册表值失败 ({subkey}\\{name}): code={rc2}"));
        }
    }
    Ok(())
}

pub fn set_hkcu_named_dword(subkey: &str, name: &str, value: u32) -> Result<(), String> {
    let wsub = to_wide(subkey);
    let wname = to_wide(name);
    let bytes = value.to_le_bytes();
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        let rc = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wsub.as_ptr(),
            0,
            ptr::null_mut(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            ptr::null(),
            &mut hkey,
            ptr::null_mut(),
        );
        if rc != 0 {
            return Err(format!("创建注册表项失败 ({subkey}): code={rc}"));
        }
        let rc2 = RegSetValueExW(
            hkey,
            wname.as_ptr(),
            0,
            REG_DWORD,
            bytes.as_ptr(),
            bytes.len() as u32,
        );
        RegCloseKey(hkey);
        if rc2 != 0 {
            return Err(format!("写入注册表 DWORD 失败 ({subkey}\\{name}): code={rc2}"));
        }
    }
    Ok(())
}

pub fn delete_hkcu_value(subkey: &str, name: &str) -> Result<(), String> {
    let wsub = to_wide(subkey);
    let wname = to_wide(name);
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        let rc = RegOpenKeyExW(HKEY_CURRENT_USER, wsub.as_ptr(), 0, KEY_SET_VALUE, &mut hkey);
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if rc != 0 {
            return Err(format!("打开注册表项失败 ({subkey}): code={rc}"));
        }
        let rc2 = RegDeleteValueW(hkey, wname.as_ptr());
        RegCloseKey(hkey);
        if rc2 != 0 && rc2 != ERROR_FILE_NOT_FOUND {
            return Err(format!("删除注册表值失败 ({subkey}\\{name}): code={rc2}"));
        }
    }
    Ok(())
}

const ANTIGRAVITY_PROTOCOL_ROOT_SUBKEY: &str = r"Software\Classes\antigravity";
const ANTIGRAVITY_PROTOCOL_SHELL_SUBKEY: &str = r"Software\Classes\antigravity\shell";
const ANTIGRAVITY_PROTOCOL_OPEN_SUBKEY: &str = r"Software\Classes\antigravity\shell\open";
const ANTIGRAVITY_PROTOCOL_CMD_SUBKEY: &str = r"Software\Classes\antigravity\shell\open\command";
const ANTIGRAVITY_PROTOCOL_BACKUP_VAL: &str = "AgentBoxBackupCommand";
const ANTIGRAVITY_PROTOCOL_BACKUP_TYPE_VAL: &str = "AgentBoxBackupCommandType";
const ANTIGRAVITY_PROTOCOL_BACKUP_EXISTED_VAL: &str = "AgentBoxBackupExisted";
const ANTIGRAVITY_PROTOCOL_BACKUP_ROOT_EXISTED_VAL: &str = "AgentBoxBackupRootExisted";
const ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_EXISTED_VAL: &str = "AgentBoxBackupUrlProtocolExisted";
const ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_VAL: &str = "AgentBoxBackupUrlProtocolVal";
const ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_TYPE_VAL: &str = "AgentBoxBackupUrlProtocolType";
pub const ANTIGRAVITY_PROTOCOL_ACTION_MARKER: &str = "handle-antigravity-protocol";

fn set_hkcu_named_str_with_type(
    subkey: &str,
    name: &str,
    value: &str,
    reg_type: u32,
) -> Result<(), String> {
    let safe_type = if reg_type == REG_EXPAND_SZ {
        REG_EXPAND_SZ
    } else {
        REG_SZ
    };
    let wsub = to_wide(subkey);
    let wname = to_wide(name);
    let wval = to_wide(value);
    let byte_len = (wval.len() * std::mem::size_of::<u16>()) as u32;
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        let rc = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wsub.as_ptr(),
            0,
            ptr::null_mut(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            ptr::null(),
            &mut hkey,
            ptr::null_mut(),
        );
        if rc != 0 {
            return Err(format!("创建注册表项失败 ({subkey}): code={rc}"));
        }
        let rc2 = RegSetValueExW(
            hkey,
            wname.as_ptr(),
            0,
            safe_type,
            wval.as_ptr() as *const u8,
            byte_len,
        );
        RegCloseKey(hkey);
        if rc2 != 0 {
            return Err(format!("写入注册表值失败 ({subkey}\\{name}): code={rc2}"));
        }
    }
    Ok(())
}

pub fn is_antigravity_protocol_blocked() -> bool {
    read_reg_named_str_raw(HKEY_CURRENT_USER, ANTIGRAVITY_PROTOCOL_CMD_SUBKEY, None)
        .map(|cmd| {
            cmd.to_ascii_lowercase()
                .contains(ANTIGRAVITY_PROTOCOL_ACTION_MARKER)
        })
        .unwrap_or(false)
}

fn cleanup_protocol_backup_metadata() {
    for val in [
        ANTIGRAVITY_PROTOCOL_BACKUP_VAL,
        ANTIGRAVITY_PROTOCOL_BACKUP_TYPE_VAL,
        ANTIGRAVITY_PROTOCOL_BACKUP_EXISTED_VAL,
        ANTIGRAVITY_PROTOCOL_BACKUP_ROOT_EXISTED_VAL,
        ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_EXISTED_VAL,
        ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_VAL,
        ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_TYPE_VAL,
    ] {
        let _ = delete_hkcu_value(ANTIGRAVITY_PROTOCOL_CMD_SUBKEY, val);
    }
}

fn restore_url_protocol_value_if_backed_up() {
    match read_hkcu_named_dword(
        ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
        ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_EXISTED_VAL,
    ) {
        Some(0) => {
            let _ = delete_hkcu_value(ANTIGRAVITY_PROTOCOL_ROOT_SUBKEY, "URL Protocol");
        }
        Some(1) => {
            if let Some((orig, _)) = read_reg_named_str_with_type(
                HKEY_CURRENT_USER,
                ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                Some(ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_VAL),
            ) {
                let orig_type = read_hkcu_named_dword(
                    ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                    ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_TYPE_VAL,
                )
                .unwrap_or(REG_SZ);
                let _ = set_hkcu_named_str_with_type(
                    ANTIGRAVITY_PROTOCOL_ROOT_SUBKEY,
                    "URL Protocol",
                    &orig,
                    orig_type,
                );
            }
        }
        _ => {}
    }
}

fn prune_empty_antigravity_protocol_keys(allow_delete_root: bool) {
    let _ = delete_hkcu_key_if_empty(ANTIGRAVITY_PROTOCOL_CMD_SUBKEY);
    let _ = delete_hkcu_key_if_empty(ANTIGRAVITY_PROTOCOL_OPEN_SUBKEY);
    let _ = delete_hkcu_key_if_empty(ANTIGRAVITY_PROTOCOL_SHELL_SUBKEY);
    if allow_delete_root {
        let _ = delete_hkcu_key_if_empty(ANTIGRAVITY_PROTOCOL_ROOT_SUBKEY);
    }
}

pub fn block_host_antigravity_protocol(self_exe: &Path) -> Result<String, String> {
    if is_in_sandbox() {
        return Err(
            "安全保护：当前运行在沙盒内，拒绝修改宿主机协议注册表。请从宿主机运行 AgentBox.exe。"
                .to_string(),
        );
    }
    let already_recorded = read_hkcu_named_dword(
        ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
        ANTIGRAVITY_PROTOCOL_BACKUP_EXISTED_VAL,
    )
    .is_some();

    if !already_recorded {
        let root_existed = hkcu_key_exists(ANTIGRAVITY_PROTOCOL_ROOT_SUBKEY);
        let url_proto_existing = read_reg_named_str_with_type(
            HKEY_CURRENT_USER,
            ANTIGRAVITY_PROTOCOL_ROOT_SUBKEY,
            Some("URL Protocol"),
        );
        let cur_cmd = read_reg_named_str_with_type(
            HKEY_CURRENT_USER,
            ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
            None,
        );

        set_hkcu_named_dword(
            ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
            ANTIGRAVITY_PROTOCOL_BACKUP_ROOT_EXISTED_VAL,
            if root_existed { 1 } else { 0 },
        )?;
        match url_proto_existing {
            Some((val, ty)) => {
                set_hkcu_named_dword(
                    ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                    ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_EXISTED_VAL,
                    1,
                )?;
                set_hkcu_named_str(
                    ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                    ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_VAL,
                    &val,
                )?;
                set_hkcu_named_dword(
                    ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                    ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_TYPE_VAL,
                    ty,
                )?;
            }
            None => {
                set_hkcu_named_dword(
                    ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                    ANTIGRAVITY_PROTOCOL_BACKUP_URLPROTO_EXISTED_VAL,
                    0,
                )?;
            }
        }

        if let Some((cur, cur_type)) = cur_cmd {
            if !cur.trim().is_empty()
                && !cur
                    .to_ascii_lowercase()
                    .contains(ANTIGRAVITY_PROTOCOL_ACTION_MARKER)
            {
                set_hkcu_named_str(
                    ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                    ANTIGRAVITY_PROTOCOL_BACKUP_VAL,
                    &cur,
                )?;
                set_hkcu_named_dword(
                    ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                    ANTIGRAVITY_PROTOCOL_BACKUP_TYPE_VAL,
                    cur_type,
                )?;
                set_hkcu_named_dword(
                    ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                    ANTIGRAVITY_PROTOCOL_BACKUP_EXISTED_VAL,
                    1,
                )?;
            } else {
                set_hkcu_named_dword(
                    ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                    ANTIGRAVITY_PROTOCOL_BACKUP_EXISTED_VAL,
                    0,
                )?;
            }
        } else {
            set_hkcu_named_dword(
                ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                ANTIGRAVITY_PROTOCOL_BACKUP_EXISTED_VAL,
                0,
            )?;
        }
    }

    set_hkcu_named_str(ANTIGRAVITY_PROTOCOL_ROOT_SUBKEY, "URL Protocol", "")?;
    let blocked_cmd = format!(
        "\"{}\" --action {ANTIGRAVITY_PROTOCOL_ACTION_MARKER} --",
        self_exe.display()
    );
    set_reg_default_str(
        HKEY_CURRENT_USER,
        ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
        &blocked_cmd,
    )?;
    Ok(
        "已屏蔽宿主机 antigravity:// 协议自动唤起（原命令、值类型及键状态已完整备份，可随时无损恢复）。"
            .to_string(),
    )
}

pub fn restore_host_antigravity_protocol(
    fallback_antigravity_exe: Option<&Path>,
) -> Result<String, String> {
    if is_in_sandbox() {
        return Err(
            "安全保护：当前运行在沙盒内，拒绝修改宿主机协议注册表。请从宿主机运行 AgentBox.exe。"
                .to_string(),
        );
    }
    if let Some((backup, _)) = read_reg_named_str_with_type(
        HKEY_CURRENT_USER,
        ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
        Some(ANTIGRAVITY_PROTOCOL_BACKUP_VAL),
    ) {
        if !backup.trim().is_empty()
            && !backup
                .to_ascii_lowercase()
                .contains(ANTIGRAVITY_PROTOCOL_ACTION_MARKER)
        {
            let orig_type = read_hkcu_named_dword(
                ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                ANTIGRAVITY_PROTOCOL_BACKUP_TYPE_VAL,
            )
            .unwrap_or(REG_SZ);
            set_reg_default_str_with_type(
                HKEY_CURRENT_USER,
                ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                &backup,
                orig_type,
            )?;
            restore_url_protocol_value_if_backed_up();
            cleanup_protocol_backup_metadata();
            return Ok("已按原值类型从备份无损恢复宿主机 antigravity:// 协议处理器。".to_string());
        }
    }
    if read_hkcu_named_dword(
        ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
        ANTIGRAVITY_PROTOCOL_BACKUP_EXISTED_VAL,
    ) == Some(0)
    {
        let allow_delete_root = read_hkcu_named_dword(
            ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
            ANTIGRAVITY_PROTOCOL_BACKUP_ROOT_EXISTED_VAL,
        ) == Some(0);
        delete_hkcu_default_value(ANTIGRAVITY_PROTOCOL_CMD_SUBKEY)?;
        restore_url_protocol_value_if_backed_up();
        cleanup_protocol_backup_metadata();
        prune_empty_antigravity_protocol_keys(allow_delete_root);
        return Ok(
            "已撤销 AgentBox 写入的 HKCU 协议拦截项，并完整保留了原有其他注册表配置。".to_string(),
        );
    }
    if let Some(exe) = fallback_antigravity_exe {
        if exe.is_file() {
            let restored = format!("\"{}\" \"%1\"", exe.display());
            set_reg_default_str(
                HKEY_CURRENT_USER,
                ANTIGRAVITY_PROTOCOL_CMD_SUBKEY,
                &restored,
            )?;
            restore_url_protocol_value_if_backed_up();
            cleanup_protocol_backup_metadata();
            return Ok(format!(
                "已将宿主机 antigravity:// 协议处理器恢复为 {}。",
                exe.display()
            ));
        }
    }
    if is_antigravity_protocol_blocked() {
        delete_hkcu_default_value(ANTIGRAVITY_PROTOCOL_CMD_SUBKEY)?;
        restore_url_protocol_value_if_backed_up();
        cleanup_protocol_backup_metadata();
        prune_empty_antigravity_protocol_keys(false);
        return Ok(
            "未找到原命令备份，已仅移除 AgentBox 写入的命令值及空子键（保留原有协议根键配置）。"
                .to_string(),
        );
    }
    Err("未找到原始 antigravity:// 协议备份，且未检测到 Antigravity.exe 路径，无法自动恢复。".to_string())
}

const CRED_TYPE_GENERIC: u32 = 1;

#[repr(C)]
struct CredentialW {
    flags: u32,
    cred_type: u32,
    target_name: *mut u16,
    comment: *mut u16,
    last_written_low: u32,
    last_written_high: u32,
    credential_blob_size: u32,
    credential_blob: *mut u8,
    persist: u32,
    attribute_count: u32,
    attributes: *mut std::ffi::c_void,
    target_alias: *mut u16,
    user_name: *mut u16,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn CredEnumerateW(
        filter: *const u16,
        flags: u32,
        count: *mut u32,
        credentials: *mut *mut *mut CredentialW,
    ) -> BOOL;
    fn CredDeleteW(target_name: *const u16, cred_type: u32, flags: u32) -> BOOL;
    fn CredFree(buffer: *mut std::ffi::c_void);
}

unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe {
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        std::ffi::OsString::from_wide(slice)
            .to_string_lossy()
            .into_owned()
    }
}

pub fn is_antigravity_wincred_target(target: &str) -> bool {
    let lower = target.trim().to_ascii_lowercase();
    !lower.is_empty()
        && (lower == "antigravity"
            || lower.contains("antigravity")
            || lower.starts_with("gemini:")
            || lower.contains("jetski"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AntigravityIsolation {
    Full,
    UnifiedOnly,
}

impl AntigravityIsolation {
    fn targets(self) -> &'static [&'static str] {
        const UNIFIED: &str = "gemini:antigravity-unified";
        match self {
            Self::Full => &[
                "gemini:antigravity",
                UNIFIED,
                "gemini:antigravity-cli",
                "gemini:antigravity-ide",
                "antigravity",
            ],
            Self::UnifiedOnly => &[UNIFIED],
        }
    }
}

pub fn tombstone_antigravity_wincred_with_guard(
    in_sandbox: bool,
    scope: AntigravityIsolation,
) -> Result<Vec<String>, String> {
    if !in_sandbox {
        return Err(
            "安全保护：clear-antigravity-wincred-in-box 仅允许在沙盒内部执行，已拒绝修改宿主机凭据管理器。"
                .to_string(),
        );
    }

    const ERROR_NOT_FOUND: u32 = 1168;
    let mut candidates: Vec<String> = Vec::new();
    let mut errors = Vec::new();
    if scope == AntigravityIsolation::Full {
        unsafe {
            let mut count: u32 = 0;
            let mut creds_ptr: *mut *mut CredentialW = ptr::null_mut();
            if CredEnumerateW(ptr::null(), 0, &mut count, &mut creds_ptr) != 0
                && !creds_ptr.is_null()
            {
                for i in 0..count as usize {
                    let cred = *creds_ptr.add(i);
                    if !cred.is_null()
                        && (*cred).cred_type == CRED_TYPE_GENERIC
                        && !(*cred).target_name.is_null()
                    {
                        let name = wide_ptr_to_string((*cred).target_name);
                        if is_antigravity_wincred_target(&name) {
                            candidates.push(name);
                        }
                    }
                }
                CredFree(creds_ptr as *mut std::ffi::c_void);
            } else {
                let err = GetLastError();
                if err != ERROR_NOT_FOUND {
                    errors.push(format!("CredEnumerateW (code={err})"));
                }
            }
        }
    }

    candidates.extend(scope.targets().iter().map(|s| s.to_string()));

    let mut seen = std::collections::HashSet::new();
    let mut deleted = Vec::new();
    for target in candidates {
        let key = target.to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let wtarget = to_wide(&target);
        unsafe {
            if CredDeleteW(wtarget.as_ptr(), CRED_TYPE_GENERIC, 0) != 0 {
                deleted.push(target);
            } else {
                let err = GetLastError();
                if err != ERROR_NOT_FOUND {
                    errors.push(format!("{target} (code={err})"));
                }
            }
        }
    }
    if !errors.is_empty() {
        return Err(format!("清理沙盒 WinCred 凭据失败: {}", errors.join(", ")));
    }
    Ok(deleted)
}

pub fn tombstone_antigravity_wincred_in_sandbox(scope: AntigravityIsolation) -> Result<Vec<String>, String> {
    tombstone_antigravity_wincred_with_guard(is_in_sandbox(), scope)
}

pub fn is_openai_wincred_target(target: &str) -> bool {
    let lower = target.trim().to_ascii_lowercase();
    !lower.is_empty()
        && (lower == "openai"
            || lower == "chatgpt"
            || lower == "codex"
            || lower.contains("openai")
            || lower.contains("chatgpt")
            || lower.starts_with("codex:")
            || lower.starts_with("codex ")
            || lower.contains("codex auth")
            || lower.contains("codex_auth")
            || lower.contains("codex-auth")
            || lower.contains("codex_cli")
            || lower.contains("openai.codex"))
}

pub fn tombstone_openai_wincred_with_guard(in_sandbox: bool) -> Result<Vec<String>, String> {
    if !in_sandbox {
        return Err(
            "安全保护：clear-openai-wincred-in-box 仅允许在沙盒内部执行，已拒绝修改宿主机凭据管理器。"
                .to_string(),
        );
    }

    const ERROR_NOT_FOUND: u32 = 1168;
    let mut candidates: Vec<String> = Vec::new();
    let mut errors = Vec::new();
    unsafe {
        let mut count: u32 = 0;
        let mut creds_ptr: *mut *mut CredentialW = ptr::null_mut();
        if CredEnumerateW(ptr::null(), 0, &mut count, &mut creds_ptr) != 0 && !creds_ptr.is_null() {
            for i in 0..count as usize {
                let cred = *creds_ptr.add(i);
                if !cred.is_null()
                    && (*cred).cred_type == CRED_TYPE_GENERIC
                    && !(*cred).target_name.is_null()
                {
                    let name = wide_ptr_to_string((*cred).target_name);
                    if is_openai_wincred_target(&name) {
                        candidates.push(name);
                    }
                }
            }
            CredFree(creds_ptr as *mut std::ffi::c_void);
        } else {
            let err = GetLastError();
            if err != ERROR_NOT_FOUND {
                errors.push(format!("CredEnumerateW (code={err})"));
            }
        }
    }

    for canonical in [
        "codex",
        "Codex Auth",
        "openai",
        "chatgpt",
        "OpenAI Codex",
        "ChatGPT",
    ] {
        candidates.push(canonical.to_string());
    }

    let mut seen = std::collections::HashSet::new();
    let mut deleted = Vec::new();
    for target in candidates {
        let key = target.to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let wtarget = to_wide(&target);
        unsafe {
            if CredDeleteW(wtarget.as_ptr(), CRED_TYPE_GENERIC, 0) != 0 {
                deleted.push(target);
            } else {
                let err = GetLastError();
                if err != ERROR_NOT_FOUND {
                    errors.push(format!("{target} (code={err})"));
                }
            }
        }
    }
    if !errors.is_empty() {
        return Err(format!(
            "清理沙盒 OpenAI/GPT WinCred 凭据失败: {}",
            errors.join(", ")
        ));
    }
    Ok(deleted)
}

pub fn tombstone_openai_wincred_in_sandbox() -> Result<Vec<String>, String> {
    tombstone_openai_wincred_with_guard(is_in_sandbox())
}

const CHROME_EXTERNAL_EXT_HKCU_SUBKEY: &str = r"Software\Google\Chrome\Extensions";
pub const CHROME_WEBSTORE_UPDATE_URL: &str = "https://clients2.google.com/service/update2/crx";

/// Validates and deduplicates Chrome Web Store extension IDs (`32` lowercase chars `a..=p`).
pub fn normalize_chrome_extension_ids(ids: &[String]) -> Result<Vec<String>, String> {
    let mut clean = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in ids {
        let id = raw.trim().to_ascii_lowercase();
        if id.is_empty() {
            continue;
        }
        if !crate::config::is_valid_chrome_extension_id(&id) {
            return Err(format!("非法 Chrome 扩展 ID: {raw}"));
        }
        if seen.insert(id.clone()) {
            clean.push(id);
        }
    }
    Ok(clean)
}

pub fn read_chrome_external_extension_ids() -> Vec<String> {
    let wsub = to_wide(CHROME_EXTERNAL_EXT_HKCU_SUBKEY);
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            wsub.as_ptr(),
            0,
            KEY_READ | KEY_ENUMERATE_SUB_KEYS,
            &mut hkey,
        ) != 0
        {
            return out;
        }
        const ERROR_MORE_DATA: u32 = 234;
        let mut idx: u32 = 0;
        loop {
            let mut name_buf: [u16; 256] = [0; 256];
            let mut name_len: u32 = name_buf.len() as u32;
            let rc = RegEnumKeyExW(
                hkey,
                idx,
                name_buf.as_mut_ptr(),
                &mut name_len,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            if rc == ERROR_MORE_DATA {
                idx += 1;
                continue;
            }
            if rc != 0 {
                break;
            }
            idx += 1;
            let name = String::from_utf16_lossy(&name_buf[..name_len as usize])
                .trim()
                .to_ascii_lowercase();
            if !crate::config::is_valid_chrome_extension_id(&name) {
                continue;
            }
            let item_key = format!(r"{CHROME_EXTERNAL_EXT_HKCU_SUBKEY}\{name}");
            let has_update_url = read_hkcu_named_str(&item_key, "update_url")
                .is_some_and(|u| !u.trim().is_empty());
            if has_update_url && seen.insert(name.clone()) {
                out.push(name);
            }
        }
        RegCloseKey(hkey);
    }
    out.sort();
    out
}

/// Strictly additive-only registration of Chrome External Extensions under
/// `HKCU\Software\Google\Chrome\Extensions\<id>` (`update_url = Chrome Web Store`).
/// NEVER deletes existing registry keys so Chrome can never interpret a sync as an uninstall
/// or wipe host `Default` extension data.
pub fn register_chrome_external_extensions_additive(ids: &[String]) -> Result<usize, String> {
    if is_in_sandbox() {
        return Err(
            "安全保护：当前运行在沙盒内，拒绝修改宿主机 Chrome 外部扩展注册表。请从宿主机运行 AgentBox.exe。"
                .to_string(),
        );
    }
    let clean = normalize_chrome_extension_ids(ids)?;
    for id in &clean {
        let subkey = format!(r"{CHROME_EXTERNAL_EXT_HKCU_SUBKEY}\{id}");
        set_hkcu_named_str_with_type(&subkey, "update_url", CHROME_WEBSTORE_UPDATE_URL, REG_SZ)?;
    }
    Ok(clean.len())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub creation_time: u64,
    pub image_path: PathBuf,
}

pub struct ProcessSnapshot {
    pub processes: Vec<ProcessIdentity>,
    pub inaccessible: Vec<String>,
}

fn process_identity(handle: HANDLE, pid: u32) -> Option<ProcessIdentity> {
    use windows_sys::Win32::System::Threading::GetProcessTimes;
    unsafe {
        let [mut start, mut end, mut kernel, mut user] = std::mem::zeroed();
        let mut path = vec![0u16; 32768];
        let mut len = path.len() as u32;
        if GetProcessTimes(handle, &mut start, &mut end, &mut kernel, &mut user) == 0
            || QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut len) == 0
        {
            return None;
        }
        Some(ProcessIdentity {
            pid,
            creation_time: (u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime),
            image_path: std::ffi::OsString::from_wide(&path[..len as usize]).into(),
        })
    }
}

pub fn process_snapshot() -> Result<ProcessSnapshot, String> {
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    let mut result = ProcessSnapshot { processes: Vec::new(), inaccessible: Vec::new() };
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snap, &mut entry);
        while more != 0 {
            let pid = entry.th32ProcessID;
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            let identity = if h.is_null() { None } else {
                let identity = process_identity(h, pid);
                CloseHandle(h);
                identity
            };
            if let Some(identity) = identity {
                result.processes.push(identity);
            } else {
                let end = entry.szExeFile.iter().position(|&x| x == 0).unwrap_or(entry.szExeFile.len());
                result.inaccessible.push(String::from_utf16_lossy(&entry.szExeFile[..end]));
            }
            more = Process32NextW(snap, &mut entry);
        }
        let error = GetLastError();
        CloseHandle(snap);
        if error != ERROR_NO_MORE_FILES || result.processes.is_empty() {
            return Err(format!("进程快照不完整 ({error})"));
        }
    }
    Ok(result)
}

pub(crate) fn extract_node_entry_script_from_argv(args: &[std::ffi::OsString]) -> PathBuf {
    let mut i = 1usize;
    while i < args.len() {
        let Some(tok) = args[i].to_str() else {
            return PathBuf::from(&args[i]);
        };
        if tok == "--" {
            return args.get(i + 1).map(PathBuf::from).unwrap_or_default();
        }
        if matches!(tok, "-e" | "--eval" | "-p" | "--print")
            || tok.starts_with("--eval=")
            || tok.starts_with("--print=")
        {
            return PathBuf::new();
        }
        if matches!(
            tok,
            "-r" | "--require"
                | "--import"
                | "--loader"
                | "--experimental-loader"
                | "-C"
                | "--conditions"
                | "--env-file"
                | "--env-file-if-exists"
                | "--input-type"
                | "--redirect-warnings"
                | "--diagnostic-dir"
                | "--heapsnapshot-signal"
                | "--title"
                | "--icu-data-dir"
                | "--openssl-config"
                | "--max-http-header-size"
                | "--cpu-prof-dir"
                | "--cpu-prof-name"
                | "--cpu-prof-interval"
                | "--heap-prof-dir"
                | "--heap-prof-name"
                | "--heap-prof-interval"
                | "--v8-pool-size"
        ) {
            i += 2;
            continue;
        }
        if tok.starts_with('-') {
            i += 1;
            continue;
        }
        return PathBuf::from(&args[i]);
    }
    PathBuf::new()
}

/// Inspect the entry script argument of a previously identified Node process (skipping leading
/// Node runtime flags). Returns `Some(PathBuf::new())` for eval/REPL invocations without a script,
/// and `None` only when process inspection itself fails. Never retains or exposes full argv.
pub fn node_entry_script(expected: &ProcessIdentity) -> Option<PathBuf> {
    use windows_sys::Win32::Foundation::{LocalFree, UNICODE_STRING};
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(h: HANDLE, class: i32, data: *mut std::ffi::c_void,
            size: u32, used: *mut u32) -> i32;
    }
    const PROCESS_COMMAND_LINE_INFORMATION: i32 = 60;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, expected.pid);
        if h.is_null() {
            return None;
        }
        let mut buffer = vec![0u64; 8196];
        let mut used = 0;
        let ok = process_identity(h, expected.pid).as_ref() == Some(expected)
            && NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION,
                buffer.as_mut_ptr().cast(), (buffer.len() * 8) as u32, &mut used) == 0;
        CloseHandle(h);
        if !ok || (used as usize) < size_of::<UNICODE_STRING>() {
            return None;
        }
        let line = &*buffer.as_ptr().cast::<UNICODE_STRING>();
        let offset = (line.Buffer as usize).checked_sub(buffer.as_ptr() as usize)?;
        let end = offset.checked_add(line.Length as usize)?;
        if end > used as usize || end > buffer.len() * 8 || offset % 2 != 0 || line.Length % 2 != 0 {
            return None;
        }
        let mut text = std::slice::from_raw_parts(line.Buffer, line.Length as usize / 2).to_vec();
        text.push(0);
        let mut argc = 0;
        let argv = CommandLineToArgvW(text.as_ptr(), &mut argc);
        if argv.is_null() {
            return None;
        }
        let mut parsed_args = Vec::with_capacity(argc.max(0) as usize);
        for idx in 0..argc.max(0) as usize {
            let arg = *argv.add(idx);
            let mut len = 0;
            while *arg.add(len) != 0 {
                len += 1;
            }
            parsed_args.push(std::ffi::OsString::from_wide(std::slice::from_raw_parts(arg, len)));
        }
        LocalFree(argv.cast());
        Some(extract_node_entry_script_from_argv(&parsed_args))
    }
}

unsafe extern "system" fn close_target_window(hwnd: HWND, param: LPARAM) -> BOOL {
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == param as u32 {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
    1
}

/// Closes a batch of verified conflicting processes: requests close (`WM_CLOSE` or `TerminateProcess`)
/// across all live targets first, then waits once up to 5 seconds total so multi-process Electron
/// apps exit cleanly together without sequential timeout stalls or cascading PID-gone errors.
/// Returns indices of processes that are still running after the deadline.
pub fn close_update_processes_batch(
    expected: &[ProcessIdentity],
    force_confirmed: bool,
) -> Result<Vec<usize>, String> {
    use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
    use windows_sys::Win32::System::Threading::{
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess,
    };
    let access = PROCESS_QUERY_LIMITED_INFORMATION
        | PROCESS_SYNCHRONIZE
        | if force_confirmed { PROCESS_TERMINATE } else { 0 };
    let mut handles: Vec<(usize, u32, HANDLE)> = Vec::new();
    let cleanup = |hs: &mut Vec<(usize, u32, HANDLE)>| unsafe {
        for (_, _, h) in hs.drain(..) {
            CloseHandle(h);
        }
    };

    unsafe {
        for (idx, target) in expected.iter().enumerate() {
            let h = OpenProcess(access, 0, target.pid);
            if h.is_null() {
                let err = GetLastError();
                if err == ERROR_INVALID_PARAMETER {
                    // Process ID no longer exists (already exited).
                    continue;
                }
                cleanup(&mut handles);
                return Err(std::io::Error::from_raw_os_error(err as i32).to_string());
            }
            if process_identity(h, target.pid).as_ref() != Some(target) {
                CloseHandle(h);
                cleanup(&mut handles);
                return Err("进程身份已改变".into());
            }
            if WaitForSingleObject(h, 0) == 0 {
                // Already exited before we even requested close.
                CloseHandle(h);
                continue;
            }
            handles.push((idx, target.pid, h));
        }

        let mut live: Vec<(usize, HANDLE)> = Vec::with_capacity(handles.len());
        let mut iter = handles.into_iter();
        while let Some((idx, pid, h)) = iter.next() {
            let requested = if force_confirmed {
                TerminateProcess(h, 1)
            } else {
                EnumWindows(Some(close_target_window), pid as LPARAM)
            };
            if requested == 0 {
                let err = GetLastError();
                if WaitForSingleObject(h, 0) == 0 {
                    // Process exited concurrently while requesting close.
                    CloseHandle(h);
                    continue;
                }
                CloseHandle(h);
                for (_, lh) in live.drain(..) {
                    CloseHandle(lh);
                }
                for (_, _, rh) in iter {
                    CloseHandle(rh);
                }
                return Err(std::io::Error::from_raw_os_error(err as i32).to_string());
            }
            live.push((idx, h));
        }

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(5000);
        while !live.is_empty() {
            let mut next = Vec::with_capacity(live.len());
            for (idx, h) in live {
                if WaitForSingleObject(h, 0) == 0 {
                    CloseHandle(h);
                } else {
                    next.push((idx, h));
                }
            }
            live = next;
            if live.is_empty() || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        let remaining: Vec<usize> = live
            .into_iter()
            .map(|(idx, h)| {
                CloseHandle(h);
                idx
            })
            .collect();
        Ok(remaining)
    }
}

pub fn pe_version(path: &Path) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    let path = to_wide(path.to_str()?);
    unsafe {
        let mut dummy: u32 = 0;
        let size = GetFileVersionInfoSizeW(path.as_ptr(), &mut dummy);
        if size == 0 || size > 4 * 1024 * 1024 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        let mut info = ptr::null_mut();
        let mut len = 0;
        if GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) == 0
            || VerQueryValueW(data.as_ptr().cast(), windows_sys::core::w!("\\"), &mut info, &mut len) == 0
            || len < size_of::<VS_FIXEDFILEINFO>() as u32 || info.is_null()
        {
            return None;
        }
        let v = info.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        let (ms, ls) = (v.dwFileVersionMS, v.dwFileVersionLS);
        (v.dwSignature == 0xfeef04bd).then(|| format!("{}.{}.{}.{}", ms >> 16, ms & 65535, ls >> 16, ls & 65535))
    }
}

/// Match the registered installation directory, never a display-name substring.
pub fn winget_identity(dir: &Path) -> Option<String> {
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS};
    use windows_sys::Win32::System::Registry::KEY_WOW64_32KEY;
    let base = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    let wide = to_wide(base);
    let target = dir.to_string_lossy();
    let target = target.trim().trim_end_matches('\\');
    for (root, sam_extra) in [
        (HKEY_CURRENT_USER, 0u32),
        (HKEY_LOCAL_MACHINE, 0u32),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
    ] {
        unsafe {
            let mut key = ptr::null_mut();
            if RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ | sam_extra, &mut key) != 0 {
                continue;
            }
            let mut result = None;
            for i in 0.. {
                let mut buf = [0u16; 512];
                let mut len = buf.len() as u32;
                let rc = RegEnumKeyExW(
                    key,
                    i,
                    buf.as_mut_ptr(),
                    &mut len,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                if rc == ERROR_NO_MORE_ITEMS {
                    break;
                }
                if rc == ERROR_MORE_DATA {
                    continue;
                }
                if rc != 0 {
                    break;
                }
                let Ok(sub_name) = String::from_utf16(&buf[..len as usize]) else {
                    continue;
                };
                let sub = format!(r"{base}\{sub_name}");
                if let Some(id) = read_reg_named_str_expanded_sam(
                    root,
                    &sub,
                    Some("WinGetPackageIdentifier"),
                    sam_extra,
                ) {
                    let id = id.trim_matches('"').to_string();
                    if !id.is_empty()
                        && read_reg_named_str_expanded_sam(
                            root,
                            &sub,
                            Some("InstallLocation"),
                            sam_extra,
                        )
                        .is_some_and(|s| {
                            s.trim_matches('"')
                                .trim_end_matches('\\')
                                .eq_ignore_ascii_case(target)
                        })
                    {
                        result = Some(id);
                        break;
                    }
                }
            }
            RegCloseKey(key);
            if result.is_some() {
                return result;
            }
        }
    }
    None
}

// --- Windows current-user autostart (HKCU Run + read-only StartupApproved) ---

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutostartState {
    Disabled,
    Enabled,
    DisabledByWindows,
    DifferentExecutable {
        command: String,
    },
    UnknownApproval,
}

#[cfg(not(test))]
const AUTOSTART_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(not(test))]
const AUTOSTART_APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
#[cfg(not(test))]
const AUTOSTART_VALUE_NAME: &str = "AgentBox";
const AUTOSTART_ARG: &str = "--minimized";
const AUTOSTART_SANDBOX_ERR: &str = "沙盒内禁止访问宿主机开机自启设置。";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApprovalStatus {
    Missing,
    Enabled,
    Disabled,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RegReadValue {
    Missing,
    RegSz(String),
    RegExpandSz(String),
    Binary(Vec<u8>),
    WrongType(u32),
}

trait AutostartStore {
    fn current_exe(&self) -> Result<PathBuf, String>;
    fn read_run_value(&self) -> Result<RegReadValue, String>;
    fn read_approved_value(&self) -> Result<RegReadValue, String>;
    fn write_run_value(&mut self, command: &str) -> Result<(), String>;
    fn delete_run_value(&mut self) -> Result<(), String>;
}

fn autostart_command(exe: &Path) -> Result<String, String> {
    let path = exe
        .to_str()
        .ok_or_else(|| "程序路径无法无损转换为 Unicode。".to_string())?;

    if !exe.is_absolute()
        || path.contains('"')
        || path.contains('\0')
        || path.chars().any(|c| c.is_control())
    {
        return Err("程序路径无效，无法注册开机自启。".into());
    }

    let command = format!("\"{path}\" {AUTOSTART_ARG}");

    if command.encode_utf16().count() > 260 {
        return Err("启动命令超过 Windows Run 项长度限制。".into());
    }

    Ok(command)
}

pub(crate) fn normalize_windows_exe_path(raw: &str) -> Option<String> {
    if raw.is_empty()
        || raw.contains('\0')
        || raw.contains('"')
        || raw.chars().any(|c| c.is_control())
        // Reject trailing path separators before splitting/filtering so `"app.exe\"` never matches.
        || raw.ends_with('\\')
        || raw.ends_with('/')
    {
        return None;
    }
    let replaced = raw.replace('/', "\\");
    let lower_replaced = replaced.to_ascii_lowercase();

    let (is_unc, rest) = if lower_replaced.starts_with(r"\\?\unc\") {
        (true, &replaced[8..])
    } else if lower_replaced.starts_with(r"\\?\") {
        (false, &replaced[4..])
    } else if let Some(unc_rest) = replaced.strip_prefix(r"\\") {
        (true, unc_rest)
    } else {
        (false, replaced.as_str())
    };

    if is_unc {
        let parts: Vec<&str> = rest.split('\\').filter(|s| !s.is_empty()).collect();
        if parts.len() < 3 || parts.iter().any(|&p| p == "." || p == "..") {
            return None;
        }
        return Some(format!(r"\\{}", parts.join(r"\")).to_lowercase());
    }

    let bytes = rest.as_bytes();
    if bytes.len() < 4 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return None;
    }
    let drive = (bytes[0] as char).to_ascii_lowercase();
    let tail = &rest[3..];
    let parts: Vec<&str> = tail.split('\\').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() || parts.iter().any(|&p| p == "." || p == "..") {
        return None;
    }
    Some(format!(r"{drive}:\{}", parts.join(r"\")).to_lowercase())
}

fn is_ascii_cmd_sep(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn parse_autostart_command(command: &str) -> Option<(&str, &str)> {
    // Reject NUL and control characters (allowing only ASCII tab as Windows arg separator) before trimming.
    if command.contains('\0') || command.chars().any(|c| c != '\t' && c.is_control()) {
        return None;
    }
    let trimmed = command.trim_matches(is_ascii_cmd_sep);
    if trimmed.is_empty() {
        return None;
    }
    if let Some(after_open) = trimmed.strip_prefix('"') {
        let close_idx = after_open.find('"')?;
        let exe_part = &after_open[..close_idx];
        let after_close = &after_open[close_idx + 1..];
        if !after_close.starts_with(is_ascii_cmd_sep) {
            return None;
        }
        let arg_part = after_close.trim_matches(is_ascii_cmd_sep);
        if exe_part.is_empty() || arg_part.is_empty() {
            return None;
        }
        Some((exe_part, arg_part))
    } else {
        let split_idx = trimmed.find(is_ascii_cmd_sep)?;
        let exe_part = &trimmed[..split_idx];
        let arg_part = trimmed[split_idx..].trim_matches(is_ascii_cmd_sep);
        if exe_part.is_empty() || exe_part.contains('"') || arg_part.is_empty() {
            return None;
        }
        Some((exe_part, arg_part))
    }
}

fn autostart_command_matches(command: &str, current_exe: &Path) -> bool {
    let Some(current_str) = current_exe.to_str() else {
        return false;
    };
    let Some(norm_current) = normalize_windows_exe_path(current_str) else {
        return false;
    };
    let Some((exe_part, arg_part)) = parse_autostart_command(command) else {
        return false;
    };
    if arg_part != AUTOSTART_ARG {
        return false;
    }
    let Some(norm_cmd) = normalize_windows_exe_path(exe_part) else {
        return false;
    };
    norm_cmd == norm_current
}

fn parse_startup_approved(bytes: &[u8]) -> ApprovalStatus {
    if bytes.len() != 12 {
        return ApprovalStatus::Unknown;
    }
    let status = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    match status {
        0x0000_0002 | 0x0000_0006 => ApprovalStatus::Enabled,
        0x0000_0003 | 0x0000_0007 => ApprovalStatus::Disabled,
        _ => ApprovalStatus::Unknown,
    }
}

fn parse_approval_value(val: RegReadValue) -> ApprovalStatus {
    match val {
        RegReadValue::Missing => ApprovalStatus::Missing,
        RegReadValue::Binary(bytes) => parse_startup_approved(&bytes),
        RegReadValue::RegSz(_) | RegReadValue::RegExpandSz(_) | RegReadValue::WrongType(_) => {
            ApprovalStatus::Unknown
        }
    }
}

fn needs_reg_requery(rc: u32, actual_len: u32, buf_len: usize) -> bool {
    const ERROR_MORE_DATA: u32 = 234;
    rc == ERROR_MORE_DATA || (actual_len as usize) > buf_len
}

fn query_autostart_with_snapshot(
    in_sandbox: bool,
    store: &impl AutostartStore,
) -> Result<(AutostartState, RegReadValue), String> {
    if in_sandbox {
        return Err(AUTOSTART_SANDBOX_ERR.into());
    }
    let run_val = store.read_run_value()?;
    let command = match &run_val {
        RegReadValue::Missing => return Ok((AutostartState::Disabled, run_val)),
        RegReadValue::RegSz(cmd) => cmd.clone(),
        // Conservatively treat REG_EXPAND_SZ as foreign so env-expanded commands are never overwritten or deleted.
        RegReadValue::RegExpandSz(cmd) => {
            return Ok((
                AutostartState::DifferentExecutable {
                    command: cmd.clone(),
                },
                run_val,
            ));
        }
        RegReadValue::Binary(_) => {
            return Ok((
                AutostartState::DifferentExecutable {
                    command: "<二进制注册表值>".into(),
                },
                run_val,
            ));
        }
        RegReadValue::WrongType(ty) => {
            return Ok((
                AutostartState::DifferentExecutable {
                    command: format!("<非字符串注册表值，类型={ty}>"),
                },
                run_val,
            ));
        }
    };
    let current_exe = store.current_exe()?;
    if !autostart_command_matches(&command, &current_exe) {
        return Ok((AutostartState::DifferentExecutable { command }, run_val));
    }
    let approval = parse_approval_value(store.read_approved_value()?);
    let state = match approval {
        ApprovalStatus::Missing | ApprovalStatus::Enabled => AutostartState::Enabled,
        ApprovalStatus::Disabled => AutostartState::DisabledByWindows,
        ApprovalStatus::Unknown => AutostartState::UnknownApproval,
    };
    Ok((state, run_val))
}

fn query_autostart_with(in_sandbox: bool, store: &impl AutostartStore) -> Result<AutostartState, String> {
    query_autostart_with_snapshot(in_sandbox, store).map(|(state, _)| state)
}

fn set_autostart_with(
    in_sandbox: bool,
    enabled: bool,
    store: &mut impl AutostartStore,
) -> Result<AutostartState, String> {
    if in_sandbox {
        return Err(AUTOSTART_SANDBOX_ERR.into());
    }
    let (current, expected_run) = query_autostart_with_snapshot(false, store)?;
    match (enabled, current) {
        (true, AutostartState::Disabled) => {
            let exe = store.current_exe()?;
            let command = autostart_command(&exe)?;
            // Re-verify immediately before writing to narrow the concurrent-modification window
            // (not an atomic compare-and-swap under Win32 registry semantics).
            let latest_run = store.read_run_value()?;
            if latest_run != RegReadValue::Missing {
                return Err("检测到开机自启注册表项在操作期间发生变化，已取消写入。".into());
            }
            store.write_run_value(&command)?;
            query_autostart_with(false, store)
                .map_err(|e| format!("注册表已修改，但无法确认最终状态：{e}"))
        }
        (
            true,
            state @ (AutostartState::Enabled
            | AutostartState::DisabledByWindows
            | AutostartState::UnknownApproval),
        ) => Ok(state),
        (true, AutostartState::DifferentExecutable { command }) => {
            Err(format!("检测到其他 AgentBox 启动命令，已拒绝覆盖：{command}"))
        }
        (false, AutostartState::Disabled) => Ok(AutostartState::Disabled),
        (
            false,
            AutostartState::Enabled
            | AutostartState::DisabledByWindows
            | AutostartState::UnknownApproval,
        ) => {
            // Re-verify exact value and type immediately before deleting to narrow the race window.
            let latest_run = store.read_run_value()?;
            if latest_run != expected_run {
                return Err("检测到开机自启注册表项在操作期间发生变化，已取消删除。".into());
            }
            store.delete_run_value()?;
            query_autostart_with(false, store)
                .map_err(|e| format!("注册表已修改，但无法确认最终状态：{e}"))
        }
        (false, AutostartState::DifferentExecutable { command }) => {
            Err(format!("检测到其他 AgentBox 启动命令，已拒绝删除：{command}"))
        }
    }
}

#[cfg(not(test))]
mod autostart_native {
    use super::*;

    struct Win32AutostartStore;

    fn read_hkcu_value_exact(subkey: &str, name: &str) -> Result<RegReadValue, String> {
        let wsub = to_wide(subkey);
        let wname = to_wide(name);
        unsafe {
            let mut hkey: HKEY = ptr::null_mut();
            let open_rc = RegOpenKeyExW(HKEY_CURRENT_USER, wsub.as_ptr(), 0, KEY_READ, &mut hkey);
            if open_rc == ERROR_FILE_NOT_FOUND {
                return Ok(RegReadValue::Missing);
            }
            if open_rc != 0 {
                return Err(format!("打开注册表项失败 ({subkey}): Win32 错误码 {open_rc}"));
            }

            let mut result: Option<Result<RegReadValue, String>> = None;
            for _ in 0..4 {
                let mut data_type: u32 = 0;
                let mut byte_len: u32 = 0;
                let rc = RegQueryValueExW(
                    hkey,
                    wname.as_ptr(),
                    ptr::null_mut(),
                    &mut data_type,
                    ptr::null_mut(),
                    &mut byte_len,
                );
                if rc == ERROR_FILE_NOT_FOUND {
                    result = Some(Ok(RegReadValue::Missing));
                    break;
                }
                if rc != 0 {
                    result = Some(Err(format!(
                        "读取注册表值失败 ({subkey}\\{name}): Win32 错误码 {rc}"
                    )));
                    break;
                }
                let mut buf = vec![0u8; byte_len as usize];
                let mut actual_len = byte_len;
                let rc2 = RegQueryValueExW(
                    hkey,
                    wname.as_ptr(),
                    ptr::null_mut(),
                    &mut data_type,
                    if buf.is_empty() {
                        ptr::null_mut()
                    } else {
                        buf.as_mut_ptr()
                    },
                    &mut actual_len,
                );
                if needs_reg_requery(rc2, actual_len, buf.len()) {
                    continue;
                }
                if rc2 == ERROR_FILE_NOT_FOUND {
                    result = Some(Ok(RegReadValue::Missing));
                    break;
                }
                if rc2 != 0 {
                    result = Some(Err(format!(
                        "读取注册表值失败 ({subkey}\\{name}): Win32 错误码 {rc2}"
                    )));
                    break;
                }
                buf.truncate(actual_len as usize);
                result = Some(match data_type {
                    REG_SZ | REG_EXPAND_SZ => {
                        if !buf.len().is_multiple_of(2) {
                            Err(format!("注册表字符串字节长度无效 ({subkey}\\{name})"))
                        } else {
                            let mut u16_buf: Vec<u16> = buf
                                .chunks_exact(2)
                                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                                .collect();
                            while u16_buf.last() == Some(&0) {
                                u16_buf.pop();
                            }
                            String::from_utf16(&u16_buf)
                                .map(|s| {
                                    if data_type == REG_EXPAND_SZ {
                                        RegReadValue::RegExpandSz(s)
                                    } else {
                                        RegReadValue::RegSz(s)
                                    }
                                })
                                .map_err(|_| {
                                    format!("注册表字符串包含无效 UTF-16 ({subkey}\\{name})")
                                })
                        }
                    }
                    REG_BINARY => Ok(RegReadValue::Binary(buf)),
                    other => Ok(RegReadValue::WrongType(other)),
                });
                break;
            }
            RegCloseKey(hkey);
            result.unwrap_or_else(|| Err(format!("读取注册表值并发变化过多 ({subkey}\\{name})")))
        }
    }

    impl AutostartStore for Win32AutostartStore {
        fn current_exe(&self) -> Result<PathBuf, String> {
            std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))
        }

        fn read_run_value(&self) -> Result<RegReadValue, String> {
            read_hkcu_value_exact(AUTOSTART_RUN_KEY, AUTOSTART_VALUE_NAME)
        }

        fn read_approved_value(&self) -> Result<RegReadValue, String> {
            read_hkcu_value_exact(AUTOSTART_APPROVED_KEY, AUTOSTART_VALUE_NAME)
        }

        fn write_run_value(&mut self, command: &str) -> Result<(), String> {
            set_hkcu_named_str(AUTOSTART_RUN_KEY, AUTOSTART_VALUE_NAME, command)
        }

        fn delete_run_value(&mut self) -> Result<(), String> {
            delete_hkcu_value(AUTOSTART_RUN_KEY, AUTOSTART_VALUE_NAME)
        }
    }

    pub fn query_autostart() -> Result<AutostartState, String> {
        query_autostart_with(is_in_sandbox(), &Win32AutostartStore)
    }

    pub fn set_autostart(enabled: bool) -> Result<AutostartState, String> {
        let mut store = Win32AutostartStore;
        set_autostart_with(is_in_sandbox(), enabled, &mut store)
    }
}

#[cfg(test)]
mod autostart_native {
    use super::*;

    struct IsolatedTestStore;

    impl AutostartStore for IsolatedTestStore {
        fn current_exe(&self) -> Result<PathBuf, String> {
            Err("测试环境已隔离，禁止访问宿主机开机自启注册表。".into())
        }

        fn read_run_value(&self) -> Result<RegReadValue, String> {
            Err("测试环境已隔离，禁止访问宿主机开机自启注册表。".into())
        }

        fn read_approved_value(&self) -> Result<RegReadValue, String> {
            Err("测试环境已隔离，禁止访问宿主机开机自启注册表。".into())
        }

        fn write_run_value(&mut self, _command: &str) -> Result<(), String> {
            Err("测试环境已隔离，禁止访问宿主机开机自启注册表。".into())
        }

        fn delete_run_value(&mut self) -> Result<(), String> {
            Err("测试环境已隔离，禁止访问宿主机开机自启注册表。".into())
        }
    }

    pub fn query_autostart() -> Result<AutostartState, String> {
        query_autostart_with(is_in_sandbox(), &IsolatedTestStore)
    }

    pub fn set_autostart(enabled: bool) -> Result<AutostartState, String> {
        let mut store = IsolatedTestStore;
        set_autostart_with(is_in_sandbox(), enabled, &mut store)
    }
}

pub fn query_autostart() -> Result<AutostartState, String> {
    autostart_native::query_autostart()
}

pub fn set_autostart(enabled: bool) -> Result<AutostartState, String> {
    autostart_native::set_autostart(enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_legacy_upgrade_only_targets_unified() {
        let full = AntigravityIsolation::Full.targets();
        assert_eq!(full, &["gemini:antigravity", "gemini:antigravity-unified",
            "gemini:antigravity-cli", "gemini:antigravity-ide", "antigravity"]);
        assert!(full.iter().all(|s| is_antigravity_wincred_target(s)));
        assert_eq!(AntigravityIsolation::UnifiedOnly.targets(), &["gemini:antigravity-unified"]);
        assert!(tombstone_antigravity_wincred_with_guard(false, AntigravityIsolation::UnifiedOnly).is_err());
    }

    #[test]
    fn updater_process_identity_includes_creation_time_and_full_path() {
        let original = ProcessIdentity { pid: 42, creation_time: 5, image_path: r"C:\one\a.exe".into() };
        assert_ne!(original, ProcessIdentity { creation_time: 6, ..original.clone() });
        assert_ne!(original, ProcessIdentity { image_path: r"D:\two\a.exe".into(), ..original.clone() });
        assert_ne!(original, ProcessIdentity { pid: 43, ..original.clone() });
    }

    #[test]
    fn test_parse_service_image_exe_path_handles_quotes_nt_prefix_and_dir_dots() {
        assert_eq!(
            parse_service_image_exe_path(r#""\??\D:\Program Files\Sandboxie-Plus\SbieSvc.exe" /svc"#),
            Some(PathBuf::from(r"D:\Program Files\Sandboxie-Plus\SbieSvc.exe"))
        );
        assert_eq!(
            parse_service_image_exe_path(r"C:\my.exe.dir\SbieSvc.exe /run"),
            Some(PathBuf::from(r"C:\my.exe.dir\SbieSvc.exe"))
        );
        if let Ok(pf) = std::env::var("ProgramFiles") {
            assert_eq!(
                parse_service_image_exe_path(r"%ProgramFiles%\Sandboxie-Plus\SbieSvc.exe"),
                Some(PathBuf::from(format!(
                    "{}\\Sandboxie-Plus\\SbieSvc.exe",
                    pf.trim_end_matches('\\')
                )))
            );
        }
    }

    #[test]
    fn test_trust_path_guards_reject_relative_traversal_and_non_system_drive_fallback() {
        assert!(path_has_reparse_point_from_root(Path::new(r".\Sandboxie-Plus")));
        assert!(path_has_reparse_point_from_root(Path::new(r"C:\Program Files\..\Windows")));
        assert!(path_has_reparse_point_from_root(Path::new(r"C:\NonExistent_AgentBox_Dir_999999")));
        assert!(!is_trusted_elevated_sandboxie_dir(Path::new(r".\Sandboxie-Plus")));

        assert!(is_system_drive_program_files_path(
            r"c:\program files\sandboxie-plus",
            "C:"
        ));
        assert!(is_system_drive_program_files_path(
            r"c:\program files (x86)\sandboxie-plus",
            "C:"
        ));
        assert!(!is_system_drive_program_files_path(
            r"d:\program files\evil",
            "C:"
        ));
        assert!(!is_system_drive_program_files_path(r"c:\program files\", "C:"));
    }

    #[test]
    fn test_open_http_url_via_shell_rejects_non_http_and_injection_chars() {
        assert!(open_http_url_via_shell("file:///C:/Windows/win.ini").is_err());
        assert!(open_http_url_via_shell("ms-msdt:/id").is_err());
        assert!(open_http_url_via_shell("https://example.com/a b").is_err());
        assert!(open_http_url_via_shell("https://example.com/\"evil").is_err());
        assert!(open_http_url_via_shell("").is_err());
    }

    #[test]
    fn test_quote_win_arg_and_run_elevated_nul_guard() {
        assert_eq!(quote_win_arg(""), "\"\"");
        assert_eq!(quote_win_arg("simple"), "simple");
        assert_eq!(quote_win_arg("Profile 16"), "\"Profile 16\"");
        assert_eq!(quote_win_arg(r#"a"b\"#), r#""a\"b\\""#);
        assert!(run_elevated_self(&["bad\0arg".to_string()]).is_err());
    }

    #[test]
    fn test_extract_node_entry_script_skips_flags_and_handles_eval() {
        let os = |items: &[&str]| -> Vec<std::ffi::OsString> {
            items.iter().map(std::ffi::OsString::from).collect()
        };
        assert_eq!(
            extract_node_entry_script_from_argv(&os(&[
                "node.exe",
                "--max-old-space-size=4096",
                "-r",
                "preload.js",
                "--import",
                "loader.mjs",
                r"E:\Env\nodejs\node_modules\@openai\codex\bin\codex.js",
                "--help",
            ])),
            PathBuf::from(r"E:\Env\nodejs\node_modules\@openai\codex\bin\codex.js")
        );
        assert_eq!(
            extract_node_entry_script_from_argv(&os(&[
                "node.exe",
                "--",
                r"E:\Env\nodejs\node_modules\@openai\codex\bin\codex.js",
            ])),
            PathBuf::from(r"E:\Env\nodejs\node_modules\@openai\codex\bin\codex.js")
        );
        assert_eq!(
            extract_node_entry_script_from_argv(&os(&["node.exe", "-e", "console.log(1)"])),
            PathBuf::new()
        );
        assert_eq!(
            extract_node_entry_script_from_argv(&os(&["node.exe", "--print=1+1"])),
            PathBuf::new()
        );
        if let Ok(sr) = std::env::var("SystemRoot") {
            assert_eq!(
                expand_reg_env_vars(r"%SystemRoot%\System32"),
                format!(r"{sr}\System32")
            );
        }
    }

    struct MockAutostartStore {
        exe: PathBuf,
        run: Result<RegReadValue, String>,
        run_sequence: std::cell::RefCell<std::collections::VecDeque<Result<RegReadValue, String>>>,
        approved: Result<RegReadValue, String>,
        fail_after_write: Option<String>,
        write_calls: Vec<String>,
        delete_calls: usize,
    }

    impl MockAutostartStore {
        fn new(exe: &str) -> Self {
            Self {
                exe: PathBuf::from(exe),
                run: Ok(RegReadValue::Missing),
                run_sequence: std::cell::RefCell::new(std::collections::VecDeque::new()),
                approved: Ok(RegReadValue::Missing),
                fail_after_write: None,
                write_calls: Vec::new(),
                delete_calls: 0,
            }
        }

        fn with_run(mut self, cmd: &str) -> Self {
            self.run = Ok(RegReadValue::RegSz(cmd.to_string()));
            self
        }

        fn with_run_value(mut self, val: RegReadValue) -> Self {
            self.run = Ok(val);
            self
        }

        fn with_run_sequence(mut self, seq: impl IntoIterator<Item = Result<RegReadValue, String>>) -> Self {
            self.run_sequence = std::cell::RefCell::new(seq.into_iter().collect());
            self
        }

        fn with_approved(mut self, val: RegReadValue) -> Self {
            self.approved = Ok(val);
            self
        }

        fn approval_bytes(status: u32) -> RegReadValue {
            let mut bytes = [0u8; 12];
            bytes[..4].copy_from_slice(&status.to_le_bytes());
            RegReadValue::Binary(bytes.to_vec())
        }
    }

    impl AutostartStore for MockAutostartStore {
        fn current_exe(&self) -> Result<PathBuf, String> {
            Ok(self.exe.clone())
        }

        fn read_run_value(&self) -> Result<RegReadValue, String> {
            if let Some(next) = self.run_sequence.borrow_mut().pop_front() {
                return next;
            }
            self.run.clone()
        }

        fn read_approved_value(&self) -> Result<RegReadValue, String> {
            self.approved.clone()
        }

        fn write_run_value(&mut self, command: &str) -> Result<(), String> {
            self.write_calls.push(command.to_string());
            if let Some(err) = self.fail_after_write.take() {
                self.run = Err(err);
            } else {
                self.run = Ok(RegReadValue::RegSz(command.to_string()));
            }
            Ok(())
        }

        fn delete_run_value(&mut self) -> Result<(), String> {
            self.delete_calls += 1;
            if let Some(err) = self.fail_after_write.take() {
                self.run = Err(err);
            } else {
                self.run = Ok(RegReadValue::Missing);
            }
            Ok(())
        }
    }

    struct PanicOnIoStore;

    impl AutostartStore for PanicOnIoStore {
        fn current_exe(&self) -> Result<PathBuf, String> {
            panic!("sandbox guard must precede current_exe");
        }
        fn read_run_value(&self) -> Result<RegReadValue, String> {
            panic!("sandbox guard must precede read_run_value");
        }
        fn read_approved_value(&self) -> Result<RegReadValue, String> {
            panic!("sandbox guard must precede read_approved_value");
        }
        fn write_run_value(&mut self, _command: &str) -> Result<(), String> {
            panic!("sandbox guard must precede write_run_value");
        }
        fn delete_run_value(&mut self) -> Result<(), String> {
            panic!("sandbox guard must precede delete_run_value");
        }
    }

    #[test]
    fn autostart_command_quotes_exe_with_spaces() {
        let exe = Path::new(r"E:\Program Files\AgentBox\AgentBox.exe");
        assert_eq!(
            autostart_command(exe).unwrap(),
            r#""E:\Program Files\AgentBox\AgentBox.exe" --minimized"#
        );
    }

    #[test]
    fn autostart_command_preserves_unicode_path() {
        let exe = Path::new(r"E:\工具目录\沙盒管理器\AgentBox.exe");
        assert_eq!(
            autostart_command(exe).unwrap(),
            r#""E:\工具目录\沙盒管理器\AgentBox.exe" --minimized"#
        );
    }

    #[test]
    fn autostart_command_rejects_invalid_or_overlong_path() {
        assert!(autostart_command(Path::new(r"AgentBox.exe")).is_err());
        assert!(autostart_command(Path::new("C:\\Bad\"Dir\\AgentBox.exe")).is_err());
        assert!(autostart_command(Path::new("C:\\Bad\0Dir\\AgentBox.exe")).is_err());
        assert!(autostart_command(Path::new("C:\\Bad\nDir\\AgentBox.exe")).is_err());
        let long_dir = "a".repeat(250);
        let long_exe = format!(r"C:\{long_dir}\AgentBox.exe");
        assert!(autostart_command(Path::new(&long_exe)).is_err());
    }

    #[test]
    fn autostart_matches_same_path_case_insensitively() {
        let exe = Path::new(r"E:\Program Files\AgentBox\AgentBox.exe");
        assert!(autostart_command_matches(
            r#""e:\program files\agentbox\AGENTBOX.EXE" --minimized"#,
            exe
        ));
        assert!(autostart_command_matches(
            r"c:\tools\agentbox.exe --minimized",
            Path::new(r"C:\Tools\AgentBox.exe")
        ));
    }

    #[test]
    fn autostart_matches_equivalent_path_separators() {
        let exe = Path::new(r"E:\Program Files\AgentBox\AgentBox.exe");
        assert!(autostart_command_matches(
            r#""E:/Program Files/AgentBox/AgentBox.exe" --minimized"#,
            exe
        ));
        assert!(autostart_command_matches(
            r#""\\?\E:\Program Files\AgentBox\AgentBox.exe" --minimized"#,
            exe
        ));
        assert!(autostart_command_matches(
            r#""E:\\Program Files\\AgentBox\\AgentBox.exe" --minimized"#,
            exe
        ));
        assert!(autostart_command_matches(
            r#""\\?\UNC\server\share\AgentBox.exe" --minimized"#,
            Path::new(r"\\server\share\AgentBox.exe")
        ));
    }

    #[test]
    fn autostart_rejects_same_filename_in_other_directory() {
        let exe = Path::new(r"C:\AgentBox\AgentBox.exe");
        assert!(!autostart_command_matches(
            r#""C:\Other\AgentBox.exe" --minimized"#,
            exe
        ));
        assert!(!autostart_command_matches(
            r#""C:\AgentBox\AgentBox.exe.bak" --minimized"#,
            exe
        ));
    }

    #[test]
    fn autostart_rejects_unexpected_arguments() {
        let exe = Path::new(r"C:\AgentBox\AgentBox.exe");
        assert!(!autostart_command_matches(
            r#""C:\AgentBox\AgentBox.exe" --action delete-box"#,
            exe
        ));
        assert!(!autostart_command_matches(
            r#""C:\AgentBox\AgentBox.exe" --minimized --config other.json"#,
            exe
        ));
        assert!(!autostart_command_matches(r#""C:\AgentBox\AgentBox.exe""#, exe));
        assert!(!autostart_command_matches(
            r#""C:\AgentBox\AgentBox.exe" --MINIMIZED"#,
            exe
        ));
        assert!(!autostart_command_matches(
            r#""C:\AgentBox\AgentBox.exe" "--minimized""#,
            exe
        ));
    }

    #[test]
    fn autostart_rejects_malformed_command() {
        let exe = Path::new(r"C:\Program Files\AgentBox\AgentBox.exe");
        assert!(!autostart_command_matches("", exe));
        assert!(!autostart_command_matches(
            r#""C:\Program Files\AgentBox\AgentBox.exe --minimized"#,
            exe
        ));
        assert!(!autostart_command_matches(
            r#""C:\Program Files\AgentBox\AgentBox.exe"--minimized"#,
            exe
        ));
        assert!(!autostart_command_matches(
            r"C:\Program Files\AgentBox\AgentBox.exe --minimized",
            exe
        ));
        assert!(!autostart_command_matches(
            "\"C:\\Program Files\\AgentBox\\AgentBox.exe\" --minimized\r\n",
            exe
        ));
        assert!(!autostart_command_matches(
            r#""C:\Program Files\..\Program Files\AgentBox\AgentBox.exe" --minimized"#,
            exe
        ));
    }

    #[test]
    fn autostart_missing_run_is_disabled() {
        let store = MockAutostartStore::new(r"E:\AgentBox\AgentBox.exe")
            .with_approved(MockAutostartStore::approval_bytes(0x03));
        assert_eq!(
            query_autostart_with(false, &store).unwrap(),
            AutostartState::Disabled
        );
    }

    #[test]
    fn autostart_missing_approval_is_enabled() {
        let cmd = r#""E:\AgentBox\AgentBox.exe" --minimized"#;
        let store = MockAutostartStore::new(r"E:\AgentBox\AgentBox.exe").with_run(cmd);
        assert_eq!(
            query_autostart_with(false, &store).unwrap(),
            AutostartState::Enabled
        );
    }

    #[test]
    fn autostart_recognizes_approved_binary_states() {
        let cmd = r#""E:\AgentBox\AgentBox.exe" --minimized"#;
        for code in [0x0000_0002u32, 0x0000_0006u32] {
            let store = MockAutostartStore::new(r"E:\AgentBox\AgentBox.exe")
                .with_run(cmd)
                .with_approved(MockAutostartStore::approval_bytes(code));
            assert_eq!(
                query_autostart_with(false, &store).unwrap(),
                AutostartState::Enabled
            );
        }
    }

    #[test]
    fn autostart_recognizes_disabled_binary_states() {
        let cmd = r#""E:\AgentBox\AgentBox.exe" --minimized"#;
        for code in [0x0000_0003u32, 0x0000_0007u32] {
            let mut store = MockAutostartStore::new(r"E:\AgentBox\AgentBox.exe")
                .with_run(cmd)
                .with_approved(MockAutostartStore::approval_bytes(code));
            assert_eq!(
                query_autostart_with(false, &store).unwrap(),
                AutostartState::DisabledByWindows
            );
            // Re-enabling must never bypass Windows StartupApproved.
            assert_eq!(
                set_autostart_with(false, true, &mut store).unwrap(),
                AutostartState::DisabledByWindows
            );
            assert!(store.write_calls.is_empty());
        }
    }

    #[test]
    fn autostart_unknown_approval_is_not_enabled() {
        let cmd = r#""E:\AgentBox\AgentBox.exe" --minimized"#;
        for bad in [
            MockAutostartStore::approval_bytes(0x0000_0001),
            MockAutostartStore::approval_bytes(0x0000_0099),
            RegReadValue::Binary(vec![0x02, 0x00]),
            RegReadValue::Binary(vec![0x02; 16]),
            RegReadValue::RegSz("enabled".into()),
            RegReadValue::RegExpandSz("enabled".into()),
            RegReadValue::WrongType(REG_DWORD),
        ] {
            let store = MockAutostartStore::new(r"E:\AgentBox\AgentBox.exe")
                .with_run(cmd)
                .with_approved(bad);
            assert_eq!(
                query_autostart_with(false, &store).unwrap(),
                AutostartState::UnknownApproval
            );
        }
    }

    #[test]
    fn autostart_read_error_is_not_missing() {
        let mut store = MockAutostartStore::new(r"E:\AgentBox\AgentBox.exe");
        store.run = Err("access denied".into());
        assert!(query_autostart_with(false, &store).is_err());

        let cmd = r#""E:\AgentBox\AgentBox.exe" --minimized"#;
        let mut store2 = MockAutostartStore::new(r"E:\AgentBox\AgentBox.exe").with_run(cmd);
        store2.approved = Err("approved access denied".into());
        assert!(query_autostart_with(false, &store2).is_err());
    }

    #[test]
    fn autostart_refuses_overwriting_foreign_command() {
        let foreign = r#""D:\Other\AgentBox.exe" --minimized"#;
        let mut store = MockAutostartStore::new(r"E:\AgentBox\AgentBox.exe").with_run(foreign);
        assert_eq!(
            query_autostart_with(false, &store).unwrap(),
            AutostartState::DifferentExecutable {
                command: foreign.into(),
            }
        );
        let err = set_autostart_with(false, true, &mut store).unwrap_err();
        assert!(err.contains(foreign));
        assert!(store.write_calls.is_empty());
    }

    #[test]
    fn autostart_refuses_deleting_foreign_command() {
        let foreign = r#""D:\Other\AgentBox.exe" --minimized"#;
        let mut store = MockAutostartStore::new(r"E:\AgentBox\AgentBox.exe").with_run(foreign);
        let err = set_autostart_with(false, false, &mut store).unwrap_err();
        assert!(err.contains(foreign));
        assert_eq!(store.delete_calls, 0);
    }

    #[test]
    fn autostart_disable_missing_entry_is_idempotent() {
        let mut store = MockAutostartStore::new(r"E:\AgentBox\AgentBox.exe");
        assert_eq!(
            set_autostart_with(false, false, &mut store).unwrap(),
            AutostartState::Disabled
        );
        assert_eq!(store.delete_calls, 0);

        // Enable then re-check failure reports uncertain state without claiming rollback.
        store.fail_after_write = Some("re-query failed".into());
        let err = set_autostart_with(false, true, &mut store).unwrap_err();
        assert!(err.contains("注册表已修改，但无法确认最终状态"));
        assert_eq!(store.write_calls.len(), 1);
    }

    #[test]
    fn autostart_sandbox_guard_precedes_registry_io() {
        let mut store = PanicOnIoStore;
        assert!(query_autostart_with(true, &store).is_err());
        assert!(set_autostart_with(true, true, &mut store).is_err());
        assert!(set_autostart_with(true, false, &mut store).is_err());
        // Public entry points under cfg(test) never touch real HKCU.
        assert!(query_autostart().is_err());
        assert!(set_autostart(true).is_err());
        assert!(set_autostart(false).is_err());
    }

    #[test]
    fn autostart_rejects_trailing_separator_unicode_ws_and_expand_sz() {
        let exe_str = r"C:\AgentBox\AgentBox.exe";
        let exe = Path::new(exe_str);
        for bad in [
            r#""C:\AgentBox\AgentBox.exe\" --minimized"#,
            r#""C:\AgentBox\AgentBox.exe/" --minimized"#,
            "\"C:\\AgentBox\\AgentBox.exe\"\u{00A0}--minimized",
            "\"C:\\AgentBox\\AgentBox.exe\"\u{3000}--minimized",
        ] {
            assert!(!autostart_command_matches(bad, exe), "should reject: {bad:?}");
            let mut store = MockAutostartStore::new(exe_str).with_run(bad);
            assert_eq!(
                query_autostart_with(false, &store).unwrap(),
                AutostartState::DifferentExecutable {
                    command: bad.to_string(),
                }
            );
            assert!(set_autostart_with(false, true, &mut store).is_err());
            assert!(store.write_calls.is_empty());
            assert!(set_autostart_with(false, false, &mut store).is_err());
            assert_eq!(store.delete_calls, 0);
        }

        // ASCII tab separator is still accepted for canonical REG_SZ commands.
        assert!(autostart_command_matches(
            "\"C:\\AgentBox\\AgentBox.exe\"\t--minimized",
            exe
        ));

        // REG_EXPAND_SZ must be treated conservatively as DifferentExecutable.
        let cmd = r#""C:\AgentBox\AgentBox.exe" --minimized"#;
        let mut store =
            MockAutostartStore::new(exe_str).with_run_value(RegReadValue::RegExpandSz(cmd.into()));
        assert_eq!(
            query_autostart_with(false, &store).unwrap(),
            AutostartState::DifferentExecutable {
                command: cmd.into(),
            }
        );
        assert!(set_autostart_with(false, true, &mut store).is_err());
        assert!(store.write_calls.is_empty());
        assert!(set_autostart_with(false, false, &mut store).is_err());
        assert_eq!(store.delete_calls, 0);
    }

    #[test]
    fn autostart_requery_detects_more_data_and_zero_to_nonzero_growth() {
        assert!(needs_reg_requery(234, 0, 0));
        assert!(needs_reg_requery(234, 16, 8));
        assert!(needs_reg_requery(0, 24, 0));
        assert!(needs_reg_requery(0, 32, 16));
        assert!(!needs_reg_requery(0, 16, 16));
        assert!(!needs_reg_requery(0, 0, 0));
    }

    #[test]
    fn autostart_aborts_write_or_delete_when_value_changes_concurrently() {
        let exe = r"E:\AgentBox\AgentBox.exe";
        let own_cmd = r#""E:\AgentBox\AgentBox.exe" --minimized"#;
        let foreign_cmd = r#""D:\Other\AgentBox.exe" --minimized"#;

        // First read sees Missing, pre-write re-check sees foreign value -> abort write.
        let mut write_store = MockAutostartStore::new(exe).with_run_sequence([
            Ok(RegReadValue::Missing),
            Ok(RegReadValue::RegSz(foreign_cmd.into())),
        ]);
        assert!(set_autostart_with(false, true, &mut write_store).is_err());
        assert!(write_store.write_calls.is_empty());

        // First read sees own REG_SZ, pre-delete re-check sees foreign value -> abort delete.
        let mut del_val_store = MockAutostartStore::new(exe).with_run_sequence([
            Ok(RegReadValue::RegSz(own_cmd.into())),
            Ok(RegReadValue::RegSz(foreign_cmd.into())),
        ]);
        assert!(set_autostart_with(false, false, &mut del_val_store).is_err());
        assert_eq!(del_val_store.delete_calls, 0);

        // First read sees own REG_SZ, pre-delete re-check sees type changed to REG_EXPAND_SZ -> abort delete.
        let mut del_type_store = MockAutostartStore::new(exe).with_run_sequence([
            Ok(RegReadValue::RegSz(own_cmd.into())),
            Ok(RegReadValue::RegExpandSz(own_cmd.into())),
        ]);
        assert!(set_autostart_with(false, false, &mut del_type_store).is_err());
        assert_eq!(del_type_store.delete_calls, 0);
    }
}

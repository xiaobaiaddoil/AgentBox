use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{
    BOOL, CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, SYSTEMTIME,
};
use windows_sys::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE,
    REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetExitCodeProcess, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    IsUserAnAdmin, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MessageBoxW,
    SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
};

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
    let visible = unsafe { IsWindowVisible(hwnd) != 0 };
    if visible {
        if ctx.visible_hwnd.is_null() {
            ctx.visible_hwnd = hwnd;
        }
    } else if ctx.hidden_hwnd.is_null() {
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
        "error" => MB_OK | MB_ICONERROR,
        "warning" => MB_OK | MB_ICONWARNING,
        _ => MB_OK | MB_ICONINFORMATION,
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
            return Ok(0);
        }

        WaitForSingleObject(sei.hProcess, INFINITE);
        let mut exit_code: u32 = 0;
        GetExitCodeProcess(sei.hProcess, &mut exit_code);
        CloseHandle(sei.hProcess);
        Ok(exit_code)
    }
}

fn read_reg_named_str(root: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    let wsub = to_wide(subkey);
    let wval_name = value_name.map(to_wide);
    let val_ptr = wval_name
        .as_ref()
        .map(|v| v.as_ptr())
        .unwrap_or(ptr::null());
    unsafe {
        let mut hkey: HKEY = ptr::null_mut();
        if RegOpenKeyExW(root, wsub.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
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
        if rc != 0 || byte_len == 0 || data_type != REG_SZ {
            RegCloseKey(hkey);
            return None;
        }
        let u16_len = (byte_len as usize).div_ceil(2);
        let mut buf: Vec<u16> = vec![0; u16_len];
        let mut actual_len = (u16_len * 2) as u32;
        let rc2 = RegQueryValueExW(
            hkey,
            val_ptr,
            ptr::null_mut(),
            &mut data_type,
            buf.as_mut_ptr() as *mut u8,
            &mut actual_len,
        );
        RegCloseKey(hkey);
        if rc2 != 0 {
            return None;
        }
        while buf.last() == Some(&0) {
            buf.pop();
        }
        let s = std::ffi::OsString::from_wide(&buf)
            .to_string_lossy()
            .trim()
            .trim_matches('"')
            .to_string();
        if s.is_empty() { None } else { Some(s) }
    }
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

fn set_reg_default_str(root: HKEY, subkey: &str, value: &str) -> Result<(), String> {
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
            REG_SZ,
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

/// Writes `HKEY_CLASSES_ROOT\<subkey>` default string value.
/// Used exclusively inside a sandboxed process to override URL ProgIds in the sandbox's virtual `RegHive`.
pub fn set_hkcr_default_str(subkey: &str, value: &str) -> Result<(), String> {
    set_reg_default_str(HKEY_CLASSES_ROOT, subkey, value)
}

/// Explicitly writes HKCU http/https open commands to Chrome.
/// Only invoked when the user clicks the manual repair button (never during sync or tests).
pub fn ensure_chrome_url_handlers(chrome_exe: &str) -> Result<(), String> {
    let chrome = chrome_exe.trim();
    if chrome.is_empty() || !Path::new(chrome).exists() {
        return Err(format!("找不到 Chrome 可执行文件: {chrome}"));
    }
    let cmd = format!("\"{chrome}\" -- \"%1\"");
    set_reg_default_str(
        HKEY_CURRENT_USER,
        r"Software\Classes\http\shell\open\command",
        &cmd,
    )?;
    set_reg_default_str(
        HKEY_CURRENT_USER,
        r"Software\Classes\https\shell\open\command",
        &cmd,
    )?;
    Ok(())
}

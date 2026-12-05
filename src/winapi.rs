use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegSetValueExW,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_MANAGER_CONNECT,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetExitCodeProcess, INFINITE, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    IsUserAnAdmin, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MessageBoxW, SW_HIDE,
};

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

pub fn is_in_sandbox() -> bool {
    let dll = to_wide("SbieDll.dll");
    unsafe { !GetModuleHandleW(dll.as_ptr()).is_null() }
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

fn set_hkcu_default_str(subkey: &str, value: &str) -> Result<(), String> {
    let wsub = to_wide(subkey);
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

pub fn ensure_chrome_url_handlers() {
    let chrome = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
    if Path::new(chrome).exists() {
        let cmd = format!("\"{chrome}\" -- \"%1\"");
        let _ = set_hkcu_default_str(r"Software\Classes\http\shell\open\command", &cmd);
        let _ = set_hkcu_default_str(r"Software\Classes\https\shell\open\command", &cmd);
    }
}

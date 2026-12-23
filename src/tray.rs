use std::collections::VecDeque;
#[cfg(not(test))]
use std::ffi::OsStr;
#[cfg(not(test))]
use std::os::windows::ffi::OsStrExt;
use std::sync::{Arc, Mutex};

use windows_sys::Win32::UI::WindowsAndMessaging::{
    WM_APP, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP,
};

pub const TRAY_WINDOW_CLASS: &str = "AgentBox_TrayWindow_v2";
pub const WM_AGENTBOX_ACTIVATE: u32 = WM_APP + 1;

#[cfg(not(test))]
const WM_TRAY_CALLBACK: u32 = WM_APP + 2;
#[cfg(not(test))]
const WM_TRAY_SHUTDOWN: u32 = WM_APP + 3;
#[cfg(not(test))]
const WM_MAIN_TRAY_WAKE: u32 = WM_APP + 4;

#[cfg(not(test))]
const TRAY_ICON_ID: u32 = 1;

const RECOVERY_WAKE_DELAYS_MS: &[u64] = &[0, 10, 25, 50, 100];

const MENU_SHOW: usize = 1001;
const MENU_HIDE: usize = 1002;
const MENU_QUIT: usize = 1003;

const MENU_LABEL_SHOW: &str = "显示主窗口";
const MENU_LABEL_HIDE: &str = "隐藏到托盘";
#[cfg(not(test))]
const MENU_LABEL_QUIT: &str = "退出 AgentBox";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayFrame {
    pub ready: bool,
    pub show_requested: bool,
    pub hide_requested: bool,
    pub allow_quit: bool,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayCommand {
    Show,
    Hide,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayCallbackAction {
    Show,
    OpenMenu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuAction {
    Show,
    Hide,
    Quit,
}

fn menu_shows_restore(is_visible: bool, is_iconic: bool) -> bool {
    !is_visible || is_iconic
}

fn menu_item_for_window_state(is_visible: bool, is_iconic: bool) -> (usize, &'static str) {
    if menu_shows_restore(is_visible, is_iconic) {
        (MENU_SHOW, MENU_LABEL_SHOW)
    } else {
        (MENU_HIDE, MENU_LABEL_HIDE)
    }
}

fn map_menu_selection(selected: usize) -> Option<MenuAction> {
    match selected {
        MENU_SHOW => Some(MenuAction::Show),
        MENU_HIDE => Some(MenuAction::Hide),
        MENU_QUIT => Some(MenuAction::Quit),
        _ => None,
    }
}

fn map_tray_callback_event(event: u32) -> Option<TrayCallbackAction> {
    match event {
        WM_LBUTTONUP | WM_LBUTTONDBLCLK => Some(TrayCallbackAction::Show),
        WM_RBUTTONUP => Some(TrayCallbackAction::OpenMenu),
        _ => None,
    }
}

#[derive(Debug, Default)]
struct TrayState {
    ready: bool,
    stopped: bool,
    abnormal_exit_reported: bool,
    show_requested: bool,
    hide_requested: bool,
    allow_quit: bool,
    error: Option<String>,
    pending_commands: VecDeque<TrayCommand>,
}

impl TrayState {
    #[cfg(not(test))]
    fn set_ready(&mut self, ready: bool) {
        if !self.stopped {
            self.ready = ready;
        }
    }

    fn request_show(&mut self) {
        if self.stopped {
            return;
        }
        self.show_requested = true;
        self.hide_requested = false;
        self.pending_commands.push_back(TrayCommand::Show);
    }

    fn request_hide(&mut self) {
        if self.stopped {
            return;
        }
        self.hide_requested = true;
        self.pending_commands.push_back(TrayCommand::Hide);
    }

    /// Enqueues a quit request without authorizing exit.
    /// `allow_quit` is only set on the GUI thread once `WM_CLOSE` is actually posted.
    fn enqueue_quit(&mut self) {
        if self.stopped {
            return;
        }
        self.pending_commands.push_back(TrayCommand::Quit);
    }

    fn authorize_quit(&mut self) {
        if !self.stopped {
            self.allow_quit = true;
        }
    }

    fn cancel_pending_quit(&mut self, msg: String) {
        self.pending_commands
            .retain(|cmd| !matches!(cmd, TrayCommand::Quit));
        self.allow_quit = false;
        if !self.stopped {
            self.error = Some(msg);
        }
    }

    #[cfg(not(test))]
    fn record_error(&mut self, msg: String) {
        if !self.stopped {
            self.error = Some(msg);
        }
    }

    fn record_taskbar_recreate_failure(&mut self, msg: String) {
        if self.stopped {
            return;
        }
        self.ready = false;
        self.error = Some(msg);
        self.show_requested = true;
        self.hide_requested = false;
        self.pending_commands.push_back(TrayCommand::Show);
    }

    #[cfg(not(test))]
    fn drain_commands(&mut self) -> Vec<TrayCommand> {
        self.pending_commands.drain(..).collect()
    }

    fn poll_frame(&mut self) -> TrayFrame {
        let frame = TrayFrame {
            ready: self.ready && !self.stopped,
            show_requested: self.show_requested,
            hide_requested: self.hide_requested,
            allow_quit: self.allow_quit,
            error: self.error.take(),
        };
        // Consume one-shot events; keep `allow_quit` persistent until exit or `reject_quit()`.
        self.show_requested = false;
        self.hide_requested = false;
        frame
    }

    fn reject_quit(&mut self) {
        self.allow_quit = false;
    }

    fn mark_stopped(&mut self) {
        self.stopped = true;
        self.ready = false;
        self.show_requested = false;
        self.hide_requested = false;
        self.allow_quit = false;
        self.pending_commands.clear();
    }
}

fn lock_state(state: &Mutex<TrayState>) -> std::sync::MutexGuard<'_, TrayState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

fn apply_callback_action(state: &Mutex<TrayState>, action: TrayCallbackAction) {
    if matches!(action, TrayCallbackAction::Show) {
        lock_state(state).request_show();
    }
}

fn apply_menu_selection(state: &Mutex<TrayState>, selected: usize) -> Option<MenuAction> {
    let action = map_menu_selection(selected)?;
    let mut guard = lock_state(state);
    match action {
        MenuAction::Show => guard.request_show(),
        MenuAction::Hide => guard.request_hide(),
        MenuAction::Quit => guard.enqueue_quit(),
    }
    Some(action)
}

fn apply_external_activation(state: &Mutex<TrayState>) {
    lock_state(state).request_show();
}

fn record_abnormal_tray_exit(state: &Mutex<TrayState>, shutting_down: bool, msg: &str) -> bool {
    if shutting_down {
        return false;
    }
    let mut guard = lock_state(state);
    if guard.stopped || guard.abnormal_exit_reported {
        return false;
    }
    guard.abnormal_exit_reported = true;
    guard.record_taskbar_recreate_failure(msg.to_string());
    true
}

fn retry_wake_with<F, S>(delays_ms: &[u64], mut attempt: F, mut sleep_ms: S) -> bool
where
    F: FnMut() -> bool,
    S: FnMut(u64),
{
    for &delay in delays_ms {
        if delay > 0 {
            sleep_ms(delay);
        }
        if attempt() {
            return true;
        }
    }
    false
}

#[cfg(not(test))]
fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub struct TrayController {
    inner: Option<native::Inner>,
}

impl TrayController {
    pub fn start(ctx: &egui::Context) -> Result<Self, String> {
        native::start(ctx).map(|inner| Self { inner: Some(inner) })
    }

    #[cfg(test)]
    pub(crate) fn new_mock(ready: bool) -> (Self, MockTrayHandle) {
        let (inner, handle) = native::new_mock(ready);
        (Self { inner: Some(inner) }, handle)
    }

    pub fn poll(&mut self) -> TrayFrame {
        match self.inner.as_ref() {
            Some(inner) => inner.poll(),
            None => TrayFrame::default(),
        }
    }

    pub fn prepare_start_minimized(&self) -> Result<(), String> {
        match self.inner.as_ref() {
            Some(inner) => inner.prepare_start_minimized(),
            None => Err("系统托盘未初始化。".into()),
        }
    }

    pub fn show_main_window(&self) -> Result<(), String> {
        match self.inner.as_ref() {
            Some(inner) => inner.show_main_window(),
            None => Err("系统托盘未初始化。".into()),
        }
    }

    pub fn reject_quit(&mut self) {
        if let Some(inner) = self.inner.as_ref() {
            inner.reject_quit();
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(mut inner) = self.inner.take() {
            inner.shutdown();
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn activate_existing_instance() -> bool {
    native::activate_existing_instance()
}

#[cfg(test)]
pub(crate) struct MockTrayHandle {
    data: Arc<Mutex<native::MockTrayData>>,
}

#[cfg(test)]
impl MockTrayHandle {
    pub(crate) fn set_ready(&self, ready: bool) {
        native::lock_mock(&self.data).ready = ready;
    }

    pub(crate) fn push_frame(&self, frame: TrayFrame) {
        let mut guard = native::lock_mock(&self.data);
        guard.ready = frame.ready;
        if frame.allow_quit {
            guard.allow_quit = true;
        }
        guard.pending_frames.push_back(frame);
    }

    pub(crate) fn set_allow_quit(&self, allow_quit: bool) {
        native::lock_mock(&self.data).allow_quit = allow_quit;
    }

    pub(crate) fn allow_quit(&self) -> bool {
        native::lock_mock(&self.data).allow_quit
    }

    pub(crate) fn set_prepare_start_minimized_result(&self, res: Result<(), String>) {
        native::lock_mock(&self.data).prepare_result = res;
    }

    pub(crate) fn set_show_main_window_result(&self, res: Result<(), String>) {
        native::lock_mock(&self.data).show_result = res;
    }

    pub(crate) fn prepare_start_minimized_calls(&self) -> usize {
        native::lock_mock(&self.data).prepare_calls
    }

    pub(crate) fn show_main_window_calls(&self) -> usize {
        native::lock_mock(&self.data).show_calls
    }

    pub(crate) fn reject_quit_calls(&self) -> usize {
        native::lock_mock(&self.data).reject_quit_calls
    }

    pub(crate) fn shutdown_calls(&self) -> usize {
        native::lock_mock(&self.data).shutdown_calls
    }
}

#[cfg(not(test))]
mod native {
    use core::ffi::c_void;
    use std::cell::Cell;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::Condvar;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        BOOL, CloseHandle, ERROR_INSUFFICIENT_BUFFER, GetLastError, HANDLE, HINSTANCE, HWND,
        LPARAM, LRESULT, POINT, SetLastError, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Shell::{
        DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW, RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CW_USEDEFAULT, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
        DestroyMenu, DestroyWindow, DispatchMessageW, EndMenu, EnumWindows, FindWindowW,
        GW_OWNER, GWLP_USERDATA, GetCursorPos, GetMessageW, GetSystemMetrics, GetWindow,
        GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
        HCURSOR, HICON, IDI_APPLICATION, IMAGE_ICON, IsIconic, IsWindow, IsWindowVisible,
        LoadIconW, LoadImageW, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage,
        RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SW_RESTORE, SW_SHOW, SW_SHOWMINNOACTIVE,
        SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        TrackPopupMenu, TranslateMessage, UnregisterClassW, WM_CANCELMODE, WM_CLOSE, WM_DESTROY,
        WM_NCDESTROY, WM_NULL, WM_QUIT, WNDPROC, WS_OVERLAPPED,
    };

    use super::*;

    const MAIN_SUBCLASS_ID: usize = 0xAB01;
    const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
    const INIT_TIMEOUT: Duration = Duration::from_secs(5);
    const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
    const SHUTDOWN_RETRY_INTERVAL: Duration = Duration::from_millis(200);
    const MAX_QUERY_PATH_CHARS: usize = 32_768;

    #[repr(C)]
    struct TrayWndClassW {
        style: u32,
        wnd_proc: WNDPROC,
        cls_extra: i32,
        wnd_extra: i32,
        instance: HINSTANCE,
        icon: HICON,
        cursor: HCURSOR,
        background: *mut c_void,
        menu_name: *const u16,
        class_name: *const u16,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        #[link_name = "RegisterClassW"]
        fn register_tray_class(window_class: *const TrayWndClassW) -> u16;
    }

    enum InitPhase {
        Pending,
        Ready(usize),
        Failed(String),
        Cancelled,
    }

    struct InitHandshake {
        phase: Mutex<InitPhase>,
        cvar: Condvar,
    }

    impl InitHandshake {
        fn new() -> Self {
            Self {
                phase: Mutex::new(InitPhase::Pending),
                cvar: Condvar::new(),
            }
        }

        fn complete_or_cancel(&self, tray_hwnd: usize) -> bool {
            let mut guard = self.phase.lock().unwrap_or_else(|e| e.into_inner());
            match *guard {
                InitPhase::Pending => {
                    *guard = InitPhase::Ready(tray_hwnd);
                    self.cvar.notify_all();
                    true
                }
                InitPhase::Cancelled => false,
                InitPhase::Ready(_) | InitPhase::Failed(_) => false,
            }
        }

        fn fail(&self, err: String) {
            let mut guard = self.phase.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*guard, InitPhase::Pending) {
                *guard = InitPhase::Failed(err);
                self.cvar.notify_all();
            }
        }

        fn wait_result(&self, timeout: Duration) -> Result<usize, (String, Option<usize>)> {
            let deadline = Instant::now() + timeout;
            let mut guard = self.phase.lock().unwrap_or_else(|e| e.into_inner());
            while matches!(*guard, InitPhase::Pending) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let (g, _) = self
                    .cvar
                    .wait_timeout(guard, remaining)
                    .unwrap_or_else(|e| e.into_inner());
                guard = g;
            }
            match std::mem::replace(&mut *guard, InitPhase::Cancelled) {
                InitPhase::Ready(hwnd) => Ok(hwnd),
                InitPhase::Failed(err) => Err((err, None)),
                InitPhase::Pending => Err(("等待系统托盘初始化超时。".into(), None)),
                InitPhase::Cancelled => Err(("系统托盘初始化已取消。".into(), None)),
            }
        }
    }

    struct MainSubclassState {
        shared: Arc<Mutex<TrayState>>,
        ctx: egui::Context,
        released: AtomicBool,
    }

    /// Thread-confined tray window context.
    /// All mutable flags use `Cell` so reentrant `tray_wnd_proc` calls during
    /// `TrackPopupMenu` or `DestroyWindow` only ever observe shared `&TrayWindowContext`
    /// references (zero `&mut` aliasing UB).
    struct TrayWindowContext {
        shared: Arc<Mutex<TrayState>>,
        egui_ctx: egui::Context,
        main_hwnd: usize,
        tray_hwnd: Cell<usize>,
        icon: Cell<usize>,
        icon_owned: Cell<bool>,
        icon_added: Cell<bool>,
        taskbar_created_msg: u32,
        shutting_down: Arc<AtomicBool>,
        in_menu: Cell<bool>,
        cleanup_requested: Cell<bool>,
        cleaned_up: Cell<bool>,
    }

    pub(super) struct Inner {
        shared: Arc<Mutex<TrayState>>,
        ctx: egui::Context,
        main_hwnd: usize,
        tray_hwnd: usize,
        gui_thread_id: u32,
        subclass_state: Arc<MainSubclassState>,
        subclass_raw: Option<usize>,
        shutting_down: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    fn post_shutdown_messages(tray_hwnd: HWND) -> bool {
        if tray_hwnd.is_null() || unsafe { IsWindow(tray_hwnd) == 0 } {
            return false;
        }
        unsafe {
            PostMessageW(tray_hwnd, WM_CANCELMODE, 0, 0);
            let posted = PostMessageW(tray_hwnd, WM_TRAY_SHUTDOWN, 0, 0) != 0;
            PostMessageW(tray_hwnd, WM_NULL, 0, 0);
            posted
        }
    }

    fn wait_and_join_worker(tray_hwnd: HWND, worker: &mut Option<JoinHandle<()>>, timeout: Duration) {
        const WAIT_OBJECT_0: u32 = 0;
        let Some(handle) = worker.take() else {
            return;
        };
        if handle.thread().id() == thread::current().id() {
            return;
        }
        let raw_thread = handle.as_raw_handle() as HANDLE;
        let deadline = Instant::now() + timeout;
        let exited = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let slice_ms = remaining
                .min(SHUTDOWN_RETRY_INTERVAL)
                .as_millis()
                .min(u32::MAX as u128) as u32;
            let wait_rc = unsafe { WaitForSingleObject(raw_thread, slice_ms) };
            if wait_rc == WAIT_OBJECT_0 {
                break true;
            }
            if remaining.is_zero() || Instant::now() >= deadline {
                break false;
            }
            post_shutdown_messages(tray_hwnd);
        };
        if exited {
            // OS thread has fully exited (including TLS destructors), so join() is strictly bounded.
            let _ = handle.join();
        }
    }

    impl Inner {
        pub(super) fn poll(&self) -> TrayFrame {
            lock_state(&self.shared).poll_frame()
        }

        pub(super) fn prepare_start_minimized(&self) -> Result<(), String> {
            let hwnd = self.main_hwnd as HWND;
            if !is_current_main_window(hwnd) {
                return Err("主窗口句柄已失效，无法执行启动最小化。".into());
            }
            unsafe {
                // Return value reports previous visibility, not success/failure.
                ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            }
            if !is_current_main_window(hwnd) || unsafe { IsIconic(hwnd) == 0 } {
                return Err("主窗口未能进入最小化状态，已取消首帧隐藏。".into());
            }
            Ok(())
        }

        pub(super) fn show_main_window(&self) -> Result<(), String> {
            let hwnd = self.main_hwnd as HWND;
            if !is_window_owned_by_current_process(hwnd) {
                return Err("主窗口句柄已失效，无法恢复显示。".into());
            }
            restore_window_native(hwnd);
            self.ctx.request_repaint();
            Ok(())
        }

        pub(super) fn reject_quit(&self) {
            lock_state(&self.shared).reject_quit();
        }

        pub(super) fn shutdown(&mut self) {
            // 1. Stop accepting new UI commands.
            lock_state(&self.shared).mark_stopped();
            self.shutting_down.store(true, Ordering::Release);

            // 2. Remove main window subclass on GUI thread and release its owning Arc exactly once.
            self.remove_main_subclass_if_owned();

            // 3. Notify tray thread to dismiss any open popup menu, delete icon, and exit.
            let tray_hwnd = self.tray_hwnd as HWND;
            post_shutdown_messages(tray_hwnd);

            // 4. Wait on OS thread handle with bounded timeout and retry wakes; join only after WAIT_OBJECT_0.
            wait_and_join_worker(tray_hwnd, &mut self.worker, SHUTDOWN_TIMEOUT);
            self.tray_hwnd = 0;
        }

        fn remove_main_subclass_if_owned(&mut self) {
            let Some(ref_data) = self.subclass_raw else {
                return;
            };
            if self.subclass_state.released.load(Ordering::Acquire) {
                self.subclass_raw = None;
                return;
            }
            let current_tid = unsafe { GetCurrentThreadId() };
            if current_tid != self.gui_thread_id {
                // Respect Win32 SetWindowSubclass thread affinity.
                return;
            }
            let hwnd = self.main_hwnd as HWND;
            let removed = if hwnd.is_null() || unsafe { IsWindow(hwnd) == 0 } {
                true
            } else {
                unsafe {
                    RemoveWindowSubclass(hwnd, Some(main_window_subclass_proc), MAIN_SUBCLASS_ID)
                        != 0
                }
            };
            if removed {
                self.subclass_raw = None;
                release_subclass_arc_once(&self.subclass_state, ref_data);
            }
        }
    }

    fn release_subclass_arc_once(state: &MainSubclassState, ref_data: usize) {
        if ref_data != 0 && !state.released.swap(true, Ordering::AcqRel) {
            unsafe {
                drop(Arc::from_raw(ref_data as *const MainSubclassState));
            }
        }
    }

    fn clone_subclass_arc(dwrefdata: usize) -> Option<Arc<MainSubclassState>> {
        if dwrefdata == 0 {
            return None;
        }
        let ptr = dwrefdata as *const MainSubclassState;
        // Safety: only the GUI thread installs, invokes, and releases the owning Arc ref,
        // and `clone_subclass_arc` runs before any nested `ShowWindow`/`PostMessageW` call.
        unsafe {
            Arc::increment_strong_count(ptr);
            Some(Arc::from_raw(ptr))
        }
    }

    fn window_title(hwnd: HWND) -> Option<String> {
        unsafe {
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return Some(String::new());
            }
            let mut buf = vec![0u16; len as usize + 1];
            let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if copied <= 0 {
                return Some(String::new());
            }
            buf.truncate(copied as usize);
            Some(String::from_utf16_lossy(&buf))
        }
    }

    fn is_window_owned_by_current_process(hwnd: HWND) -> bool {
        if hwnd.is_null() || unsafe { IsWindow(hwnd) == 0 } {
            return false;
        }
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        pid == unsafe { GetCurrentProcessId() }
    }

    fn is_current_main_window(hwnd: HWND) -> bool {
        if hwnd.is_null() || unsafe { IsWindow(hwnd) == 0 } {
            return false;
        }
        let mut pid: u32 = 0;
        let tid = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        let my_pid = unsafe { GetCurrentProcessId() };
        let my_tid = unsafe { GetCurrentThreadId() };
        if pid != my_pid || tid != my_tid {
            return false;
        }
        if !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null() {
            return false;
        }
        window_title(hwnd).as_deref() == Some(crate::APP_WINDOW_TITLE)
    }

    unsafe extern "system" fn find_main_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lparam as *mut usize) };
        let matched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            is_current_main_window(hwnd)
        }))
        .unwrap_or(false);
        if matched {
            *out = hwnd as usize;
            return 0;
        }
        1
    }

    fn find_main_window() -> Option<HWND> {
        let wtitle = to_wide(crate::APP_WINDOW_TITLE);
        let cand = unsafe { FindWindowW(ptr::null(), wtitle.as_ptr()) };
        if !cand.is_null() && is_current_main_window(cand) {
            return Some(cand);
        }
        let mut found: usize = 0;
        unsafe {
            EnumWindows(
                Some(find_main_window_proc),
                &mut found as *mut usize as LPARAM,
            );
        }
        if found == 0 {
            None
        } else {
            Some(found as HWND)
        }
    }

    fn restore_window_native(hwnd: HWND) {
        if !is_window_owned_by_current_process(hwnd) {
            return;
        }
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            } else {
                ShowWindow(hwnd, SW_SHOW);
            }
            SetForegroundWindow(hwnd);
        }
    }

    fn wake_main_window(main_hwnd: usize) -> bool {
        let hwnd = main_hwnd as HWND;
        if !is_window_owned_by_current_process(hwnd) {
            return false;
        }
        unsafe { PostMessageW(hwnd, WM_MAIN_TRAY_WAKE, 0, 0) != 0 }
    }

    fn wake_main_window_with_recovery(main_hwnd: usize, egui_ctx: &egui::Context) -> bool {
        let woke = retry_wake_with(
            RECOVERY_WAKE_DELAYS_MS,
            || wake_main_window(main_hwnd),
            |ms| thread::sleep(Duration::from_millis(ms)),
        );
        if !woke {
            // Last-resort fallback when PostMessageW repeatedly fails (e.g. queue saturated).
            let hwnd = main_hwnd as HWND;
            if is_window_owned_by_current_process(hwnd) {
                restore_window_native(hwnd);
            }
            egui_ctx.request_repaint();
        }
        woke
    }

    fn handle_main_wake(hwnd: HWND, state: &Arc<MainSubclassState>) {
        if !is_window_owned_by_current_process(hwnd) {
            return;
        }
        // Drain commands quickly and release lock before any Win32 operation.
        let commands = lock_state(&state.shared).drain_commands();
        if commands.is_empty() {
            return;
        }
        for cmd in commands {
            match cmd {
                TrayCommand::Show => {
                    restore_window_native(hwnd);
                    state.ctx.request_repaint();
                }
                TrayCommand::Hide => {
                    // Let App::update arbitrate whether hiding is safe (e.g. write locks).
                    state.ctx.request_repaint();
                }
                TrayCommand::Quit => {
                    let posted = unsafe {
                        if IsWindowVisible(hwnd) == 0 {
                            ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
                        }
                        PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0
                    };
                    if posted {
                        // Only authorize exit once the GUI thread has actually posted WM_CLOSE.
                        lock_state(&state.shared).authorize_quit();
                    } else {
                        let mut guard = lock_state(&state.shared);
                        guard.reject_quit();
                        guard.request_show();
                        guard.record_error(
                            "无法向主窗口投递退出消息，已恢复主窗口。".into(),
                        );
                        drop(guard);
                        restore_window_native(hwnd);
                    }
                    state.ctx.request_repaint();
                }
            }
        }
    }

    unsafe extern "system" fn main_window_subclass_proc(
        hwnd: HWND,
        umsg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        uidsubclass: usize,
        dwrefdata: usize,
    ) -> LRESULT {
        if umsg == WM_NCDESTROY {
            // Remove subclass and claim unique owning Arc release BEFORE forwarding WM_NCDESTROY.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let state = clone_subclass_arc(dwrefdata);
                unsafe {
                    RemoveWindowSubclass(hwnd, Some(main_window_subclass_proc), uidsubclass);
                }
                if let Some(state) = state {
                    release_subclass_arc_once(&state, dwrefdata);
                }
            }));
            return unsafe { DefSubclassProc(hwnd, umsg, wparam, lparam) };
        }

        if umsg == WM_MAIN_TRAY_WAKE && dwrefdata != 0 {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(state) = clone_subclass_arc(dwrefdata) {
                    handle_main_wake(hwnd, &state);
                }
            }));
            return 0;
        }

        // Always forward WM_CLOSE and every other message to winit / eframe.
        unsafe { DefSubclassProc(hwnd, umsg, wparam, lparam) }
    }

    fn build_notify_icon_data(tray_hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = tray_hwnd;
        data.uID = TRAY_ICON_ID;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY_CALLBACK;
        data.hIcon = icon;
        let tip: Vec<u16> = "AgentBox".encode_utf16().collect();
        let copy_len = tip.len().min(data.szTip.len().saturating_sub(1));
        data.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
        data
    }

    fn load_tray_icon(hinstance: HINSTANCE) -> Result<(HICON, bool), String> {
        let cx = unsafe { GetSystemMetrics(SM_CXSMICON) };
        let cy = unsafe { GetSystemMetrics(SM_CYSMICON) };
        let icon = unsafe {
            LoadImageW(
                hinstance,
                std::ptr::without_provenance::<u16>(1),
                IMAGE_ICON,
                cx,
                cy,
                0,
            )
        };
        if !icon.is_null() {
            return Ok((icon as HICON, true));
        }
        let fallback = unsafe { LoadIconW(ptr::null_mut(), IDI_APPLICATION) };
        if !fallback.is_null() {
            return Ok((fallback, false));
        }
        Err("加载系统托盘图标失败。".into())
    }

    fn cleanup_tray_resources(ctx: &TrayWindowContext, destroy_window: bool) {
        if ctx.cleaned_up.replace(true) {
            return;
        }
        let tray_hwnd = ctx.tray_hwnd.get() as HWND;
        let icon = ctx.icon.get() as HICON;
        let icon_owned = ctx.icon_owned.replace(false);
        let icon_added = ctx.icon_added.replace(false);
        ctx.icon.set(0);

        if icon_added && !tray_hwnd.is_null() {
            let nid = build_notify_icon_data(tray_hwnd, icon);
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
        if icon_owned && !icon.is_null() {
            unsafe {
                DestroyIcon(icon);
            }
        }
        if destroy_window && !tray_hwnd.is_null() && unsafe { IsWindow(tray_hwnd) != 0 } {
            unsafe {
                DestroyWindow(tray_hwnd);
            }
        }
        unsafe {
            PostQuitMessage(0);
        }
    }

    fn open_tray_menu(hwnd: HWND, ctx: &TrayWindowContext) {
        if ctx.shutting_down.load(Ordering::Acquire) || ctx.in_menu.get() || ctx.cleaned_up.get() {
            return;
        }
        let main_hwnd = ctx.main_hwnd as HWND;
        let (is_visible, is_iconic) = if is_window_owned_by_current_process(main_hwnd) {
            unsafe { (IsWindowVisible(main_hwnd) != 0, IsIconic(main_hwnd) != 0) }
        } else {
            (false, false)
        };
        let (toggle_id, toggle_label) = menu_item_for_window_state(is_visible, is_iconic);
        let w_toggle = to_wide(toggle_label);
        let w_quit = to_wide(MENU_LABEL_QUIT);

        let hmenu = unsafe { CreatePopupMenu() };
        if hmenu.is_null() {
            lock_state(&ctx.shared).record_error("创建系统托盘菜单失败。".into());
            if !wake_main_window(ctx.main_hwnd) {
                ctx.egui_ctx.request_repaint();
            }
            return;
        }

        let added = unsafe {
            AppendMenuW(hmenu, MF_STRING, toggle_id, w_toggle.as_ptr()) != 0
                && AppendMenuW(hmenu, MF_SEPARATOR, 0, ptr::null()) != 0
                && AppendMenuW(hmenu, MF_STRING, MENU_QUIT, w_quit.as_ptr()) != 0
        };
        if !added {
            unsafe {
                DestroyMenu(hmenu);
            }
            lock_state(&ctx.shared).record_error("构建系统托盘菜单失败。".into());
            if !wake_main_window(ctx.main_hwnd) {
                ctx.egui_ctx.request_repaint();
            }
            return;
        }

        let mut pt = POINT { x: 0, y: 0 };
        let got_pos = unsafe { GetCursorPos(&mut pt) != 0 };
        if !got_pos {
            unsafe {
                DestroyMenu(hmenu);
            }
            return;
        }

        ctx.in_menu.set(true);
        let selected = unsafe {
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                hmenu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                0,
                hwnd,
                ptr::null(),
            );
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(hmenu);
            cmd
        };
        ctx.in_menu.set(false);

        if ctx.cleanup_requested.get()
            || ctx.shutting_down.load(Ordering::Acquire)
            || ctx.cleaned_up.get()
        {
            cleanup_tray_resources(ctx, true);
            return;
        }

        if selected > 0
            && let Some(action) = apply_menu_selection(&ctx.shared, selected as usize)
            && !wake_main_window(ctx.main_hwnd)
        {
            if matches!(action, MenuAction::Quit) {
                lock_state(&ctx.shared)
                    .cancel_pending_quit("无法唤醒主窗口处理退出请求。".into());
            } else {
                ctx.egui_ctx.request_repaint();
            }
        }
    }

    fn handle_taskbar_created(ctx: &TrayWindowContext) {
        if ctx.shutting_down.load(Ordering::Acquire) || ctx.cleaned_up.get() {
            return;
        }
        let nid = build_notify_icon_data(ctx.tray_hwnd.get() as HWND, ctx.icon.get() as HICON);
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) != 0 };
        let recovered = added || unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) != 0 };
        if recovered {
            ctx.icon_added.set(true);
            lock_state(&ctx.shared).set_ready(true);
        } else {
            ctx.icon_added.set(false);
            lock_state(&ctx.shared).record_taskbar_recreate_failure(
                "Explorer 重启后恢复系统托盘图标失败，已恢复主窗口。".into(),
            );
            wake_main_window_with_recovery(ctx.main_hwnd, &ctx.egui_ctx);
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        umsg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let user_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
        if user_ptr == 0 {
            return unsafe { DefWindowProcW(hwnd, umsg, wparam, lparam) };
        }
        let ctx_ptr = user_ptr as *const TrayWindowContext;

        let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // Shared reference only: all interior state uses `Cell` / `Mutex` / `AtomicBool`,
            // eliminating `&mut` aliasing UB across reentrant Win32 calls.
            let ctx = unsafe { &*ctx_ptr };
            if umsg == WM_TRAY_SHUTDOWN {
                ctx.cleanup_requested.set(true);
                if ctx.in_menu.get() {
                    unsafe {
                        EndMenu();
                    }
                } else {
                    cleanup_tray_resources(ctx, true);
                }
                return Some(0);
            }
            if umsg == WM_CLOSE {
                if ctx.shutting_down.load(Ordering::Acquire) {
                    ctx.cleanup_requested.set(true);
                    if ctx.in_menu.get() {
                        unsafe {
                            EndMenu();
                        }
                    } else {
                        cleanup_tray_resources(ctx, true);
                    }
                }
                // Ignore external WM_CLOSE while active so the hidden tray window cannot be silently killed.
                return Some(0);
            }
            if umsg == WM_DESTROY {
                // Never call DestroyWindow on a window already inside WM_DESTROY.
                cleanup_tray_resources(ctx, false);
                let shutting_down = ctx.shutting_down.load(Ordering::Acquire);
                if record_abnormal_tray_exit(
                    &ctx.shared,
                    shutting_down,
                    "系统托盘窗口意外销毁，已自动恢复主窗口。",
                ) {
                    wake_main_window_with_recovery(ctx.main_hwnd, &ctx.egui_ctx);
                }
                return Some(0);
            }
            if umsg == WM_AGENTBOX_ACTIVATE {
                if !ctx.shutting_down.load(Ordering::Acquire) {
                    apply_external_activation(&ctx.shared);
                    if !wake_main_window(ctx.main_hwnd) {
                        ctx.egui_ctx.request_repaint();
                    }
                }
                return Some(0);
            }
            if ctx.taskbar_created_msg != 0 && umsg == ctx.taskbar_created_msg {
                handle_taskbar_created(ctx);
                return Some(0);
            }
            if umsg == WM_TRAY_CALLBACK {
                let event = (lparam as usize & 0xFFFF) as u32;
                if let Some(action) = map_tray_callback_event(event) {
                    match action {
                        TrayCallbackAction::Show => {
                            if !ctx.shutting_down.load(Ordering::Acquire) {
                                apply_callback_action(&ctx.shared, action);
                                if !wake_main_window(ctx.main_hwnd) {
                                    ctx.egui_ctx.request_repaint();
                                }
                            }
                        }
                        TrayCallbackAction::OpenMenu => {
                            open_tray_menu(hwnd, ctx);
                        }
                    }
                }
                return Some(0);
            }
            None
        }));

        match handled {
            Ok(Some(res)) => res,
            Ok(None) | Err(_) => unsafe { DefWindowProcW(hwnd, umsg, wparam, lparam) },
        }
    }

    fn run_tray_thread(
        main_hwnd: usize,
        egui_ctx: egui::Context,
        shared: Arc<Mutex<TrayState>>,
        shutting_down: Arc<AtomicBool>,
        handshake: Arc<InitHandshake>,
    ) {
        struct AbnormalExitGuard {
            shared: Arc<Mutex<TrayState>>,
            shutting_down: Arc<AtomicBool>,
            egui_ctx: egui::Context,
            main_hwnd: usize,
            armed: bool,
        }

        impl Drop for AbnormalExitGuard {
            fn drop(&mut self) {
                if self.armed
                    && record_abnormal_tray_exit(
                        &self.shared,
                        self.shutting_down.load(Ordering::Acquire),
                        "系统托盘意外中止，已自动恢复主窗口。",
                    )
                {
                    wake_main_window_with_recovery(self.main_hwnd, &self.egui_ctx);
                }
            }
        }

        let mut abnormal_guard = AbnormalExitGuard {
            shared: Arc::clone(&shared),
            shutting_down: Arc::clone(&shutting_down),
            egui_ctx: egui_ctx.clone(),
            main_hwnd,
            armed: false,
        };

        let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
        let class_name = to_wide(TRAY_WINDOW_CLASS);
        let wc = TrayWndClassW {
            style: 0,
            wnd_proc: Some(tray_wnd_proc),
            cls_extra: 0,
            wnd_extra: 0,
            instance: hinstance,
            icon: ptr::null_mut(),
            cursor: ptr::null_mut(),
            background: ptr::null_mut(),
            menu_name: ptr::null(),
            class_name: class_name.as_ptr(),
        };
        let atom = unsafe { register_tray_class(&wc) };
        let class_registered = atom != 0;
        if !class_registered {
            let err = unsafe { GetLastError() };
            if err != ERROR_CLASS_ALREADY_EXISTS {
                handshake.fail(format!("注册托盘窗口类失败 (Win32 错误码: {err})"));
                return;
            }
        }

        let empty_title = to_wide("");
        let tray_hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                empty_title.as_ptr(),
                WS_OVERLAPPED,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            )
        };
        if tray_hwnd.is_null() {
            let err = unsafe { GetLastError() };
            if class_registered {
                unsafe {
                    UnregisterClassW(class_name.as_ptr(), hinstance);
                }
            }
            handshake.fail(format!("创建托盘隐藏窗口失败 (Win32 错误码: {err})"));
            return;
        }

        let (icon, icon_owned) = match load_tray_icon(hinstance) {
            Ok(pair) => pair,
            Err(e) => {
                unsafe {
                    DestroyWindow(tray_hwnd);
                    if class_registered {
                        UnregisterClassW(class_name.as_ptr(), hinstance);
                    }
                }
                handshake.fail(e);
                return;
            }
        };

        let taskbar_created_msg =
            unsafe { RegisterWindowMessageW(to_wide("TaskbarCreated").as_ptr()) };
        if taskbar_created_msg == 0 {
            let err = unsafe { GetLastError() };
            unsafe {
                if icon_owned {
                    DestroyIcon(icon);
                }
                DestroyWindow(tray_hwnd);
                if class_registered {
                    UnregisterClassW(class_name.as_ptr(), hinstance);
                }
            }
            handshake.fail(format!(
                "注册 TaskbarCreated 消息失败 (Win32 错误码: {err})"
            ));
            return;
        }

        let ctx_box = Box::new(TrayWindowContext {
            shared: Arc::clone(&shared),
            egui_ctx: egui_ctx.clone(),
            main_hwnd,
            tray_hwnd: Cell::new(tray_hwnd as usize),
            icon: Cell::new(icon as usize),
            icon_owned: Cell::new(icon_owned),
            icon_added: Cell::new(false),
            taskbar_created_msg,
            shutting_down: Arc::clone(&shutting_down),
            in_menu: Cell::new(false),
            cleanup_requested: Cell::new(false),
            cleaned_up: Cell::new(false),
        });

        let bind_res = unsafe {
            SetLastError(0);
            let prev = SetWindowLongPtrW(
                tray_hwnd,
                GWLP_USERDATA,
                (&*ctx_box as *const TrayWindowContext) as isize,
            );
            let err = GetLastError();
            if prev != 0 || err == 0 {
                Ok(())
            } else {
                Err(err)
            }
        };
        if let Err(err) = bind_res {
            cleanup_tray_resources(&ctx_box, true);
            drop(ctx_box);
            if class_registered {
                unsafe {
                    UnregisterClassW(class_name.as_ptr(), hinstance);
                }
            }
            handshake.fail(format!("绑定托盘窗口上下文失败 (Win32 错误码: {err})"));
            return;
        }

        let nid = build_notify_icon_data(tray_hwnd, icon);
        if unsafe { Shell_NotifyIconW(NIM_ADD, &nid) == 0 } {
            cleanup_tray_resources(&ctx_box, true);
            unsafe {
                if IsWindow(tray_hwnd) != 0 {
                    SetWindowLongPtrW(tray_hwnd, GWLP_USERDATA, 0);
                }
            }
            drop(ctx_box);
            if class_registered {
                unsafe {
                    UnregisterClassW(class_name.as_ptr(), hinstance);
                }
            }
            handshake.fail("添加系统托盘图标失败。".into());
            return;
        }
        ctx_box.icon_added.set(true);

        // Publish ready=true BEFORE notifying GUI so frame 1 always observes ready=true
        // the instant `TrayController::start` returns `Ok`.
        lock_state(&shared).set_ready(true);
        if shutting_down.load(Ordering::Acquire) || !handshake.complete_or_cancel(tray_hwnd as usize)
        {
            // GUI already timed out or cancelled init; revoke ready and self-clean without entering GetMessageW.
            lock_state(&shared).set_ready(false);
            cleanup_tray_resources(&ctx_box, true);
            unsafe {
                if IsWindow(tray_hwnd) != 0 {
                    SetWindowLongPtrW(tray_hwnd, GWLP_USERDATA, 0);
                }
            }
            drop(ctx_box);
            if class_registered {
                unsafe {
                    UnregisterClassW(class_name.as_ptr(), hinstance);
                }
            }
            return;
        }
        abnormal_guard.armed = true;

        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            if shutting_down.load(Ordering::Acquire) {
                break;
            }
            let rc = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
            if rc > 0 {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            } else if rc == 0 {
                break;
            } else {
                // GetMessageW returned -1: mark not ready and request main window recovery.
                if record_abnormal_tray_exit(
                    &shared,
                    shutting_down.load(Ordering::Acquire),
                    "托盘消息循环异常终止，已恢复主窗口。",
                ) {
                    wake_main_window_with_recovery(main_hwnd, &egui_ctx);
                }
                break;
            }
            if msg.message == WM_QUIT {
                break;
            }
        }

        if record_abnormal_tray_exit(
            &shared,
            shutting_down.load(Ordering::Acquire),
            "系统托盘意外中止，已自动恢复主窗口。",
        ) {
            wake_main_window_with_recovery(main_hwnd, &egui_ctx);
        }
        abnormal_guard.armed = false;

        cleanup_tray_resources(&ctx_box, true);
        unsafe {
            if IsWindow(tray_hwnd) != 0 {
                SetWindowLongPtrW(tray_hwnd, GWLP_USERDATA, 0);
            }
        }
        drop(ctx_box);
        if class_registered {
            unsafe {
                UnregisterClassW(class_name.as_ptr(), hinstance);
            }
        }
    }

    pub(super) fn start(ctx: &egui::Context) -> Result<Inner, String> {
        if crate::winapi::is_in_sandbox() {
            return Err("沙盒内禁止创建宿主机系统托盘。".into());
        }
        let main_hwnd = find_main_window()
            .ok_or_else(|| "无法绑定 AgentBox 主窗口句柄，已跳过系统托盘初始化。".to_string())?;
        let gui_thread_id = unsafe { GetCurrentThreadId() };

        let shared = Arc::new(Mutex::new(TrayState::default()));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let handshake = Arc::new(InitHandshake::new());

        let subclass_state = Arc::new(MainSubclassState {
            shared: Arc::clone(&shared),
            ctx: ctx.clone(),
            released: AtomicBool::new(false),
        });
        let ref_data = Arc::into_raw(Arc::clone(&subclass_state)) as usize;
        let installed = unsafe {
            SetWindowSubclass(
                main_hwnd,
                Some(main_window_subclass_proc),
                MAIN_SUBCLASS_ID,
                ref_data,
            ) != 0
        };
        if !installed {
            release_subclass_arc_once(&subclass_state, ref_data);
            return Err("安装主窗口托盘消息接收失败。".into());
        }

        let main_hwnd_val = main_hwnd as usize;
        let worker_ctx = ctx.clone();
        let worker_shared = Arc::clone(&shared);
        let worker_shutdown = Arc::clone(&shutting_down);
        let worker_handshake = Arc::clone(&handshake);

        let mut worker = match thread::Builder::new()
            .name("agentbox-tray".into())
            .spawn(move || {
                run_tray_thread(
                    main_hwnd_val,
                    worker_ctx,
                    worker_shared,
                    worker_shutdown,
                    worker_handshake,
                );
            }) {
            Ok(h) => Some(h),
            Err(e) => {
                unsafe {
                    if RemoveWindowSubclass(
                        main_hwnd,
                        Some(main_window_subclass_proc),
                        MAIN_SUBCLASS_ID,
                    ) != 0
                    {
                        release_subclass_arc_once(&subclass_state, ref_data);
                    }
                }
                return Err(format!("启动托盘线程失败: {e}"));
            }
        };

        match handshake.wait_result(INIT_TIMEOUT) {
            Ok(tray_hwnd) => Ok(Inner {
                shared,
                ctx: ctx.clone(),
                main_hwnd: main_hwnd_val,
                tray_hwnd,
                gui_thread_id,
                subclass_state,
                subclass_raw: Some(ref_data),
                shutting_down,
                worker,
            }),
            Err((err, maybe_hwnd)) => {
                lock_state(&shared).mark_stopped();
                shutting_down.store(true, Ordering::Release);
                if let Some(hwnd) = maybe_hwnd {
                    post_shutdown_messages(hwnd as HWND);
                }
                wait_and_join_worker(
                    maybe_hwnd.unwrap_or(0) as HWND,
                    &mut worker,
                    SHUTDOWN_TIMEOUT,
                );
                if !subclass_state.released.load(Ordering::Acquire) {
                    unsafe {
                        if RemoveWindowSubclass(
                            main_hwnd,
                            Some(main_window_subclass_proc),
                            MAIN_SUBCLASS_ID,
                        ) != 0
                        {
                            release_subclass_arc_once(&subclass_state, ref_data);
                        }
                    }
                }
                Err(err)
            }
        }
    }

    fn query_process_image_path(pid: u32) -> Option<PathBuf> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let mut cap = 1024usize;
        let result = loop {
            let mut buf = vec![0u16; cap];
            let mut len = buf.len() as u32;
            let ok =
                unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) != 0 };
            if ok && len > 0 {
                break Some(PathBuf::from(std::ffi::OsString::from_wide(
                    &buf[..len as usize],
                )));
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_INSUFFICIENT_BUFFER && cap < MAX_QUERY_PATH_CHARS {
                cap = (cap * 2).min(MAX_QUERY_PATH_CHARS);
                continue;
            }
            break None;
        };
        unsafe {
            CloseHandle(handle);
        }
        result
    }

    fn process_image_matches_self(pid: u32) -> bool {
        let Ok(self_exe) = std::env::current_exe() else {
            return false;
        };
        let Some(self_str) = self_exe.to_str() else {
            return false;
        };
        let Some(self_norm) = crate::winapi::normalize_windows_exe_path(self_str) else {
            return false;
        };
        let Some(target_path) = query_process_image_path(pid) else {
            return false;
        };
        let Some(target_str) = target_path.to_str() else {
            return false;
        };
        crate::winapi::normalize_windows_exe_path(target_str).as_deref() == Some(self_norm.as_str())
    }

    pub(super) fn activate_existing_instance() -> bool {
        if crate::winapi::is_in_sandbox() {
            return false;
        }
        let class_name = to_wide(TRAY_WINDOW_CLASS);
        let hwnd = unsafe { FindWindowW(class_name.as_ptr(), ptr::null()) };
        if hwnd.is_null() || unsafe { IsWindow(hwnd) == 0 } {
            return false;
        }
        let mut pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
            return false;
        }
        if !process_image_matches_self(pid) {
            return false;
        }
        unsafe { PostMessageW(hwnd, WM_AGENTBOX_ACTIVATE, 0, 0) != 0 }
    }
}

#[cfg(test)]
mod native {
    use super::*;

    pub(super) struct MockTrayData {
        pub(super) ready: bool,
        pub(super) allow_quit: bool,
        pub(super) pending_frames: VecDeque<TrayFrame>,
        pub(super) prepare_result: Result<(), String>,
        pub(super) show_result: Result<(), String>,
        pub(super) prepare_calls: usize,
        pub(super) show_calls: usize,
        pub(super) reject_quit_calls: usize,
        pub(super) shutdown_calls: usize,
        pub(super) stopped: bool,
    }

    pub(super) fn lock_mock(data: &Mutex<MockTrayData>) -> std::sync::MutexGuard<'_, MockTrayData> {
        data.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) struct Inner {
        data: Arc<Mutex<MockTrayData>>,
    }

    pub(super) fn new_mock(ready: bool) -> (Inner, MockTrayHandle) {
        let data = Arc::new(Mutex::new(MockTrayData {
            ready,
            allow_quit: false,
            pending_frames: VecDeque::new(),
            prepare_result: Ok(()),
            show_result: Ok(()),
            prepare_calls: 0,
            show_calls: 0,
            reject_quit_calls: 0,
            shutdown_calls: 0,
            stopped: false,
        }));
        let handle = MockTrayHandle {
            data: Arc::clone(&data),
        };
        (Inner { data }, handle)
    }

    impl Inner {
        pub(super) fn poll(&self) -> TrayFrame {
            let mut guard = lock_mock(&self.data);
            if guard.stopped {
                return TrayFrame::default();
            }
            if let Some(mut frame) = guard.pending_frames.pop_front() {
                frame.allow_quit = guard.allow_quit;
                frame
            } else {
                TrayFrame {
                    ready: guard.ready,
                    show_requested: false,
                    hide_requested: false,
                    allow_quit: guard.allow_quit,
                    error: None,
                }
            }
        }

        pub(super) fn prepare_start_minimized(&self) -> Result<(), String> {
            let mut guard = lock_mock(&self.data);
            guard.prepare_calls += 1;
            guard.prepare_result.clone()
        }

        pub(super) fn show_main_window(&self) -> Result<(), String> {
            let mut guard = lock_mock(&self.data);
            guard.show_calls += 1;
            guard.show_result.clone()
        }

        pub(super) fn reject_quit(&self) {
            let mut guard = lock_mock(&self.data);
            guard.reject_quit_calls += 1;
            guard.allow_quit = false;
        }

        pub(super) fn shutdown(&mut self) {
            let mut guard = lock_mock(&self.data);
            if !guard.stopped {
                guard.stopped = true;
                guard.ready = false;
                guard.allow_quit = false;
                guard.pending_frames.clear();
                guard.shutdown_calls += 1;
            }
        }
    }

    pub(super) fn start(_ctx: &egui::Context) -> Result<Inner, String> {
        Err("测试环境已隔离，不创建系统托盘图标。".into())
    }

    pub(super) fn activate_existing_instance() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_left_click_always_requests_show() {
        let state = Mutex::new(TrayState {
            ready: true,
            ..Default::default()
        });
        let action = map_tray_callback_event(WM_LBUTTONUP).unwrap();
        assert_eq!(action, TrayCallbackAction::Show);
        apply_callback_action(&state, action);

        let frame = lock_state(&state).poll_frame();
        assert!(frame.ready);
        assert!(frame.show_requested);
        assert!(!frame.hide_requested);
        assert!(!frame.allow_quit);
    }

    #[test]
    fn tray_double_click_is_idempotent() {
        let state = Mutex::new(TrayState {
            ready: true,
            ..Default::default()
        });
        let first = map_tray_callback_event(WM_LBUTTONUP).unwrap();
        let second = map_tray_callback_event(WM_LBUTTONDBLCLK).unwrap();
        assert_eq!(first, TrayCallbackAction::Show);
        assert_eq!(second, TrayCallbackAction::Show);
        apply_callback_action(&state, first);
        apply_callback_action(&state, second);

        let frame = lock_state(&state).poll_frame();
        assert!(frame.show_requested);
        assert!(!frame.hide_requested);
        assert!(!frame.allow_quit);
    }

    #[test]
    fn tray_menu_visible_window_offers_hide() {
        assert_eq!(
            menu_item_for_window_state(true, false),
            (MENU_HIDE, MENU_LABEL_HIDE)
        );
        let state = Mutex::new(TrayState {
            ready: true,
            ..Default::default()
        });
        assert_eq!(
            apply_menu_selection(&state, MENU_HIDE),
            Some(MenuAction::Hide)
        );
        let frame = lock_state(&state).poll_frame();
        assert!(frame.hide_requested);
        assert!(!frame.show_requested);
    }

    #[test]
    fn tray_menu_hidden_or_minimized_window_offers_show() {
        assert_eq!(
            menu_item_for_window_state(false, false),
            (MENU_SHOW, MENU_LABEL_SHOW)
        );
        assert_eq!(
            menu_item_for_window_state(true, true),
            (MENU_SHOW, MENU_LABEL_SHOW)
        );
        assert_eq!(
            menu_item_for_window_state(false, true),
            (MENU_SHOW, MENU_LABEL_SHOW)
        );
    }

    #[test]
    fn tray_menu_cancel_does_nothing() {
        let state = Mutex::new(TrayState {
            ready: true,
            ..Default::default()
        });
        assert_eq!(apply_menu_selection(&state, 0), None);
        let frame = lock_state(&state).poll_frame();
        assert!(frame.ready);
        assert!(!frame.show_requested);
        assert!(!frame.hide_requested);
        assert!(!frame.allow_quit);
        assert!(frame.error.is_none());
    }

    #[test]
    fn tray_activation_only_requests_show() {
        assert_eq!(TRAY_WINDOW_CLASS, "AgentBox_TrayWindow_v2");
        assert_eq!(WM_AGENTBOX_ACTIVATE, WM_APP + 1);
        let state = Mutex::new(TrayState {
            ready: true,
            hide_requested: true,
            ..Default::default()
        });
        apply_external_activation(&state);
        let frame = lock_state(&state).poll_frame();
        assert!(frame.show_requested);
        assert!(!frame.hide_requested);
        assert!(!frame.allow_quit);
        assert!(lock_state(&state).pending_commands.contains(&TrayCommand::Show));
    }

    #[test]
    fn tray_quit_intent_survives_early_repaint() {
        let state = Mutex::new(TrayState {
            ready: true,
            ..Default::default()
        });
        assert_eq!(
            apply_menu_selection(&state, MENU_QUIT),
            Some(MenuAction::Quit)
        );
        // Selecting Quit on the tray thread must NOT authorize exit before the GUI thread posts WM_CLOSE.
        assert!(!lock_state(&state).poll_frame().allow_quit);
        assert!(lock_state(&state).pending_commands.contains(&TrayCommand::Quit));

        // Once GUI thread consumes Quit and posts WM_CLOSE, authorization persists across polls.
        lock_state(&state).authorize_quit();
        let first_poll = lock_state(&state).poll_frame();
        assert!(first_poll.allow_quit);
        let second_poll = lock_state(&state).poll_frame();
        assert!(second_poll.allow_quit);
    }

    #[test]
    fn tray_rejected_quit_clears_authorization() {
        let state = Mutex::new(TrayState {
            ready: true,
            ..Default::default()
        });
        apply_menu_selection(&state, MENU_QUIT);
        lock_state(&state).authorize_quit();
        assert!(lock_state(&state).poll_frame().allow_quit);

        lock_state(&state).reject_quit();
        assert!(!lock_state(&state).poll_frame().allow_quit);

        // Failed wake cancels pending Quit without leaving stale authorization.
        apply_menu_selection(&state, MENU_QUIT);
        lock_state(&state).cancel_pending_quit("wake failed".into());
        let frame = lock_state(&state).poll_frame();
        assert!(!frame.allow_quit);
        assert_eq!(frame.error.as_deref(), Some("wake failed"));
        assert!(!lock_state(&state).pending_commands.contains(&TrayCommand::Quit));
    }

    #[test]
    fn tray_taskbar_recreation_failure_requests_recovery() {
        let state = Mutex::new(TrayState {
            ready: true,
            hide_requested: true,
            ..Default::default()
        });
        lock_state(&state).record_taskbar_recreate_failure("recover failed".into());
        let frame = lock_state(&state).poll_frame();
        assert!(!frame.ready);
        assert!(frame.show_requested);
        assert!(!frame.hide_requested);
        assert_eq!(frame.error.as_deref(), Some("recover failed"));
    }

    #[test]
    fn tray_shutdown_is_idempotent() {
        let (mut controller, handle) = TrayController::new_mock(true);
        assert_eq!(handle.shutdown_calls(), 0);
        controller.shutdown();
        controller.shutdown();
        let frame = controller.poll();
        assert!(!frame.ready);
        assert!(!frame.allow_quit);
        drop(controller);
        assert_eq!(handle.shutdown_calls(), 1);

        let mut state = TrayState {
            ready: true,
            show_requested: true,
            allow_quit: true,
            ..Default::default()
        };
        state.mark_stopped();
        state.request_show();
        state.enqueue_quit();
        state.authorize_quit();
        state.mark_stopped();
        let stopped_frame = state.poll_frame();
        assert!(!stopped_frame.ready);
        assert!(!stopped_frame.show_requested);
        assert!(!stopped_frame.allow_quit);
    }

    #[test]
    fn tray_mock_handle_isolates_state_and_counts_calls() {
        let (mut controller, handle) = TrayController::new_mock(true);
        handle.set_ready(false);
        assert!(!controller.poll().ready);
        handle.set_ready(true);
        handle.set_allow_quit(true);
        assert!(handle.allow_quit());
        assert!(controller.poll().allow_quit);

        handle.set_prepare_start_minimized_result(Err("not minimized".into()));
        assert!(controller.prepare_start_minimized().is_err());
        assert_eq!(handle.prepare_start_minimized_calls(), 1);

        handle.set_show_main_window_result(Ok(()));
        assert!(controller.show_main_window().is_ok());
        assert_eq!(handle.show_main_window_calls(), 1);

        handle.push_frame(TrayFrame {
            ready: true,
            show_requested: true,
            hide_requested: false,
            allow_quit: true,
            error: Some("err".into()),
        });
        let f = controller.poll();
        assert!(f.show_requested);
        assert!(f.allow_quit);
        assert_eq!(f.error.as_deref(), Some("err"));

        controller.reject_quit();
        assert_eq!(handle.reject_quit_calls(), 1);
        assert!(!handle.allow_quit());
        assert!(!controller.poll().allow_quit);
    }

    #[test]
    fn tray_test_backend_never_creates_native_icon() {
        let ctx = egui::Context::default();
        assert!(TrayController::start(&ctx).is_err());
        assert!(!activate_existing_instance());
    }

    #[test]
    fn tray_abnormal_exit_clears_ready_records_error_and_requests_show() {
        // Unexpected exit while ready triggers recovery exactly once.
        let state = Mutex::new(TrayState {
            ready: true,
            hide_requested: true,
            ..Default::default()
        });
        assert!(record_abnormal_tray_exit(&state, false, "tray died"));
        assert!(!record_abnormal_tray_exit(&state, false, "tray died again"));
        let frame = lock_state(&state).poll_frame();
        assert!(!frame.ready);
        assert!(frame.show_requested);
        assert!(!frame.hide_requested);
        assert_eq!(frame.error.as_deref(), Some("tray died"));

        // Normal shutdown never records an error or requests show.
        let normal_state = Mutex::new(TrayState {
            ready: true,
            ..Default::default()
        });
        assert!(!record_abnormal_tray_exit(&normal_state, true, "ignored"));
        lock_state(&normal_state).mark_stopped();
        assert!(!record_abnormal_tray_exit(&normal_state, false, "ignored"));
        let normal_frame = lock_state(&normal_state).poll_frame();
        assert!(!normal_frame.ready);
        assert!(!normal_frame.show_requested);
        assert!(normal_frame.error.is_none());
    }

    #[test]
    fn tray_recovery_wake_retries_with_bounded_backoff() {
        let mut attempts = 0usize;
        let mut sleeps = Vec::new();
        let ok = retry_wake_with(
            RECOVERY_WAKE_DELAYS_MS,
            || {
                attempts += 1;
                attempts == 3
            },
            |ms| sleeps.push(ms),
        );
        assert!(ok);
        assert_eq!(attempts, 3);
        assert_eq!(sleeps, vec![10, 25]);

        let mut fail_attempts = 0usize;
        let mut fail_sleeps = Vec::new();
        let failed = retry_wake_with(
            RECOVERY_WAKE_DELAYS_MS,
            || {
                fail_attempts += 1;
                false
            },
            |ms| fail_sleeps.push(ms),
        );
        assert!(!failed);
        assert_eq!(fail_attempts, RECOVERY_WAKE_DELAYS_MS.len());
        assert_eq!(fail_sleeps, vec![10, 25, 50, 100]);
    }
}

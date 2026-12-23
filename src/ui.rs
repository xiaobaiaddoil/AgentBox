use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Margin, Stroke, vec2};

use crate::agents::{BUILTIN_PRESETS, TargetKind};
use crate::config::{
    AppConfig, ChromeExtensionInfo, ChromeProfileInfo, CodexAuthProfileInfo, is_absolute_windows_dir,
};
use crate::quota::{
    self, AccountTarget, Provider, QuotaBucket, QuotaErrorKind, QuotaItem, QuotaQueryContext,
    QuotaState,
};
use crate::sandboxie::{self, SandboxInfo, SandboxSnapshot};
use crate::updater::{
    self, Action, Batch, Confirmation, Detection, Progress, Release, Status, Target, Verification,
};
use crate::winapi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Launch,
    AuthCenter,
    Quotas,
    Updates,
    ManageBoxes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddAccountMode {
    Login,
    Host,
    File,
    Box,
}

struct SnapshotPayload {
    catalog: LocalCatalog,
    cfg: AppConfig,
    snapshot: SandboxSnapshot,
    temp_login_box_status: sandboxie::TempCodexLoginBoxStatus,
    chrome_profiles: Vec<ChromeProfileInfo>,
    chrome_extensions: Vec<ChromeExtensionInfo>,
    chrome_external_ext_ids: Vec<String>,
    codex_auth_profiles: Vec<CodexAuthProfileInfo>,
    quota_items: Vec<QuotaItem>,
    resolved_target_exes: HashMap<String, Option<PathBuf>>,
    antigravity_protocol_blocked: bool,
    sync_path_fields: bool,
}

struct PrivilegedActionReq<'a> {
    action: &'a str,
    box_name: Option<&'a str>,
    new_name: Option<&'a str>,
    border_color: Option<&'a str>,
    delete_files: bool,
    close_running: bool,
}

// Unified dark-theme design tokens
const BG_BASE: Color32 = Color32::from_rgb(13, 16, 22);
const BG_SURFACE: Color32 = Color32::from_rgb(19, 23, 32);
const BG_ELEVATED: Color32 = Color32::from_rgb(26, 32, 44);
const BG_RECESSED: Color32 = Color32::from_rgb(15, 19, 27);
const BG_HOVER: Color32 = Color32::from_rgb(35, 43, 59);
const BG_ACTIVE: Color32 = Color32::from_rgb(43, 53, 72);
const BG_ROW_SELECTED: Color32 = Color32::from_rgb(27, 39, 59);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(36, 44, 59);
const BORDER_CONTROL: Color32 = Color32::from_rgb(52, 63, 84);
const BORDER_HOVER: Color32 = Color32::from_rgb(84, 102, 134);
const BORDER_FOCUS: Color32 = Color32::from_rgb(59, 130, 246);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(241, 245, 249);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(186, 196, 212);
const TEXT_MUTED: Color32 = Color32::from_rgb(126, 139, 160);
const TEXT_DISABLED: Color32 = Color32::from_rgb(96, 106, 124);
const WARNING_TEXT: Color32 = Color32::from_rgb(252, 211, 124);
const ERROR_TEXT: Color32 = Color32::from_rgb(254, 180, 180);

#[derive(Clone, Copy)]
struct Tint {
    bg: Color32,
    border: Color32,
    text: Color32,
}

const NEUTRAL: Tint = Tint { bg: BG_RECESSED, border: BORDER_CONTROL, text: TEXT_SECONDARY };
const RUNNING: Tint = Tint {
    bg: Color32::from_rgb(17, 42, 36),
    border: Color32::from_rgb(27, 92, 74),
    text: Color32::from_rgb(52, 211, 153),
};
const WARNING: Tint = Tint {
    bg: Color32::from_rgb(46, 33, 17),
    border: Color32::from_rgb(146, 90, 24),
    text: WARNING_TEXT,
};
const ERROR: Tint = Tint {
    bg: Color32::from_rgb(54, 24, 30),
    border: Color32::from_rgb(142, 52, 64),
    text: ERROR_TEXT,
};

#[derive(Clone, Copy)]
enum BtnVariant {
    Primary,
    Secondary,
    Ghost,
    Teal,
    Warning,
    Danger,
    DangerSubtle,
}

#[derive(Debug, Clone)]
enum ModalState {
    None,
    ConfirmUpdateConflicts(Confirmation),
    ConfirmCloseRunningSync { running_names: Vec<String> },
    ConfirmDeleteBox { target: String },
    ConfirmResetBoxAuth { target: String },
    ConfirmResetBoxGptAuth { target: String },
    ConfirmDeleteCodexProfile { profile_id: String },
    ConfirmStartSbieSvc,
    ConfirmResetCorruptConfig,
    ConfirmToggleAntigravityProtocol { currently_blocked: bool },
    Alert { title: String, message: String },
}

fn retain_source_extensions(ids: &mut Vec<String>, extensions: &[ChromeExtensionInfo]) {
    ids.retain(|id| extensions.iter().any(|ext| ext.id.eq_ignore_ascii_case(id)));
}

fn validate_sync_target(selected: &mut String, available: &[String]) {
    if selected != "@all"
        && !available.iter().any(|p| p.eq_ignore_ascii_case(selected))
    {
        selected.clear();
    }
}

enum CodexImportSource {
    Host,
    File(PathBuf),
    Box(String),
}

fn login_session_matches_key(
    current: Option<&sandboxie::PendingCodexLogin>,
    key: Option<&str>,
) -> bool {
    match (current, key) {
        (Some(sess), Some(k)) => sess.session_key() == k,
        _ => false,
    }
}

#[test]
fn extension_selection_does_not_expand() {
    let mut ids = vec!["old".into(), "kept".into()];
    retain_source_extensions(&mut ids, &[ChromeExtensionInfo {
        id: "kept".into(),
        name: String::new(),
        version: String::new(),
        update_url: String::new(),
        has_local_settings: true,
        has_sync_settings: false,
        has_indexed_db: false,
    }]);
    assert_eq!(ids, ["kept"]);
    let mut single = "Profile 1".into();
    validate_sync_target(&mut single, &["Profile 2".into()]);
    assert!(single.is_empty());
    let mut case_match = "profile 2".into();
    validate_sync_target(&mut case_match, &["Profile 2".into()]);
    assert_eq!(case_match, "profile 2");
    let mut all = "@all".into();
    validate_sync_target(&mut all, &["Profile 2".into()]);
    assert_eq!(all, "@all");
}

enum BindingChange {
    CliWorkdir(String),
    Chrome(Option<String>),
    Codex(Option<String>),
    ResetGpt,
}

fn apply_and_save_binding(
    current: &AppConfig,
    path: &std::path::Path,
    name: &str,
    change: BindingChange,
) -> Result<(AppConfig, String), String> {
    if let Some(error) = &current.load_error {
        return Err(error.clone());
    }
    let mut next = current.clone();
    let message = match change {
        BindingChange::CliWorkdir(dir) => {
            let msg = if dir.is_empty() {
                format!("已重置沙盒 [{name}] 的 CLI 启动目录为默认用户主目录。")
            } else {
                if !is_absolute_windows_dir(&dir) {
                    return Err("CLI 启动目录必须是绝对路径。".into());
                }
                if !std::path::Path::new(&dir).is_dir() {
                    return Err(format!("CLI 启动目录不存在或不是目录：{dir}"));
                }
                format!("已设置沙盒 [{name}] 的 CLI 启动目录：{dir}")
            };
            next.set_box_cli_workdir(name, Some(&dir));
            next.save(path)?;
            return Ok((next, msg));
        }
        BindingChange::Chrome(profile) => {
            // The in-box writer reads its arguments from the candidate configuration.
            next.set_box_chrome_profile(name, profile.as_deref());
            sandboxie::apply_box_chrome_profile_smart(&next, name, profile.as_deref())?
        }
        BindingChange::Codex(binding) => {
            let msg = sandboxie::apply_codex_auth_profile_to_box(current, name, binding.as_deref())?;
            next.set_box_codex_auth_profile(name, binding.as_deref());
            msg
        }
        BindingChange::ResetGpt => {
            let msg = sandboxie::reset_box_gpt_auth_isolation(current, name)?;
            next.set_box_codex_auth_profile(name, None);
            msg
        }
    };
    next.save(path).map_err(|e| format!("磁盘已应用但配置保存失败：{e}。配置仍为原绑定，请重试。"))?;
    Ok((next, message))
}

#[test]
fn binding_failure_preserves_original_config() {
    let mut cfg = AppConfig::default();
    cfg.set_box_chrome_profile("box", Some("Default"));
    cfg.set_box_codex_auth_profile("box", Some("old"));
    let dir = std::env::temp_dir().join(format!("agentbox_binding_{}", std::process::id()));
    cfg.sandboxie_dir = dir.to_string_lossy().into_owned();
    cfg.sandbox_root_dir = cfg.sandboxie_dir.clone();
    cfg.user_home = cfg.sandboxie_dir.clone();
    cfg.chrome_exe.clear();
    let path = dir.join("config.json");
    cfg.save(&path).unwrap();
    let before = std::fs::read(&path).unwrap();
    for change in [
        BindingChange::Chrome(Some("Profile 2".into())),
        BindingChange::Codex(Some("missing".into())),
        BindingChange::ResetGpt,
    ] {
        assert!(apply_and_save_binding(&cfg, &path, "box", change).is_err());
        assert_eq!(cfg.get_box_chrome_profile("box"), Some("Default"));
        assert_eq!(cfg.get_box_codex_auth_profile("box"), Some("old"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    let err = apply_and_save_binding(&cfg, &dir, "box", BindingChange::Codex(None)).unwrap_err();
    assert!(err.contains("磁盘已应用但配置保存失败"));

    // Successful unbind commits to config.json cleanly
    let (saved_cfg, _) = apply_and_save_binding(&cfg, &path, "box", BindingChange::Codex(None)).unwrap();
    assert_eq!(saved_cfg.get_box_codex_auth_profile("box"), None);
    assert_eq!(AppConfig::load(&path, None).get_box_codex_auth_profile("box"), None);

    // Corrupt load_error must fail closed before touching disk
    let mut corrupt = cfg.clone();
    corrupt.load_error = Some("corrupt json".into());
    assert!(apply_and_save_binding(&corrupt, &path, "box", BindingChange::Codex(None)).is_err());

    // Login session poll key guard rejects stale session from previous login
    let s1 = sandboxie::PendingCodexLogin::Temporary(sandboxie::TempCodexLoginSession {
        version: 2,
        session_id: "sess-1000-001".into(),
        started_at: 100,
        phase: sandboxie::TempLoginPhase::Waiting,
        browser: sandboxie::CodexLoginBrowser::TemporaryChrome,
        imported_profile_id: None,
        status_note: String::new(),
    });
    assert!(login_session_matches_key(Some(&s1), Some("v2:sess-1000-001")));
    assert!(!login_session_matches_key(Some(&s1), Some("v2:sess-1000-002")));
    assert!(!login_session_matches_key(Some(&s1), Some("v1:boxA:100")));
    assert!(!login_session_matches_key(None, Some("v2:sess-1000-001")));

    std::fs::remove_dir_all(dir).unwrap();
}

enum LoginState {
    Waiting,
    Interrupted,
    RestoreFailed(String),
    Invalid(String),
}

const ISOLATION_ALERT: &str = "凭据或登录态隔断写入失败，账号隔离未确认。请暂停登录和使用该沙盒，检查隔离规则后重试。";

enum WorkerEvent {
    LoginStartFailed(String),
    ReloadFinished(Option<String>, bool),
    LoginFinished {
        message: String,
        restore_error: Option<String>,
        import_failed: bool,
        updated_pending: Option<Box<sandboxie::PendingCodexLogin>>,
    },
    SnapshotReady {
        epoch: u64,
        payload: Box<SnapshotPayload>,
    },
    RunningPollReady {
        epoch: u64,
        states: HashMap<String, sandboxie::BoxRunningState>,
        codex_accounts: HashMap<String, Option<String>>,
        ag_accounts: HashMap<String, Option<String>>,
        vault_login_ready: bool,
        vault_oauth_url: Option<String>,
        vault_login_key: Option<String>,
    },
    VaultCodexLoginStarted {
        session: Box<sandboxie::TempCodexLoginSession>,
    },
    RefreshAborted {
        error: String,
    },
    ActionFinished {
        status: String,
        alert: Option<(String, String)>,
        trigger_refresh: bool,
        require_config_reload: bool,
        updated_cfg: Option<Box<AppConfig>>,
        select_box: Option<String>,
        clear_create_name: bool,
        sync_path_fields: bool,
    },
}

struct WorkerPanicGuard {
    tx: Sender<WorkerEvent>,
    ctx: egui::Context,
    is_refresh: bool,
    task_label: &'static str,
    disarmed: bool,
}

impl WorkerPanicGuard {
    fn new(
        tx: Sender<WorkerEvent>,
        ctx: egui::Context,
        is_refresh: bool,
        task_label: &'static str,
    ) -> Self {
        Self {
            tx,
            ctx,
            is_refresh,
            task_label,
            disarmed: false,
        }
    }

    fn send(mut self, ev: WorkerEvent) {
        self.disarmed = true;
        let _ = self.tx.send(ev);
        self.ctx.request_repaint();
    }
}

impl Drop for WorkerPanicGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let msg = format!(
            "后台任务「{}」意外异常退出，已自动恢复界面状态。",
            self.task_label
        );
        let ev = if self.is_refresh {
            WorkerEvent::RefreshAborted { error: msg }
        } else {
            WorkerEvent::ActionFinished {
                status: msg.clone(),
                alert: Some(("后台任务异常中断".to_string(), msg)),
                trigger_refresh: false,
                require_config_reload: false,
                updated_cfg: None,
                select_box: None,
                clear_create_name: false,
                sync_path_fields: false,
            }
        };
        let _ = self.tx.send(ev);
        self.ctx.request_repaint();
    }
}

const COLOR_PRESETS: &[(&str, &str)] = &[
    ("#00cc66", "绿色"),
    ("#3399ff", "蓝色"),
    ("#ff9900", "橙色"),
    ("#ff00ff", "紫色"),
    ("#ef4444", "红色"),
    ("#eab308", "黄色"),
    ("#06b6d4", "青色"),
    ("#a855f7", "薰衣草紫"),
];

#[cfg(test)]
type AutostartSetter = Arc<dyn Fn(bool) -> Result<winapi::AutostartState, String> + Send + Sync>;

pub struct BoxManagerApp {
    cfg: AppConfig,
    cfg_path: PathBuf,
    in_sandbox: bool,
    is_admin: bool,

    active_tab: ActiveTab,
    host_accounts: HashMap<String, String>,
    sandboxes: Vec<SandboxInfo>,
    unmanaged_boxes: Vec<String>,
    temp_login_box_status: sandboxie::TempCodexLoginBoxStatus,
    chrome_profiles: Vec<ChromeProfileInfo>,
    chrome_extensions: Vec<ChromeExtensionInfo>,
    chrome_external_ext_ids: Vec<String>,
    chrome_ext_sync_target: String,
    codex_auth_profiles: Vec<CodexAuthProfileInfo>,
    resolved_target_exes: HashMap<String, Option<PathBuf>>,
    selected_box: Option<String>,
    pending_select_box: Option<String>,

    // Edit existing box state
    edit_target_box: String,
    edit_new_name: String,
    edit_color_hex: String,

    // Codex auth vault & host switcher state
    add_account_mode: Option<AddAccountMode>,
    new_codex_profile_id: String,
    edit_codex_profile_id: String,
    edit_codex_profile_name: String,
    import_codex_from_box: String,
    host_codex_profile_sel: String,
    vault_login_browser: sandboxie::CodexLoginBrowser,
    vault_login_chrome_prof_choice: String,
    pending_vault_codex_login: Option<sandboxie::PendingCodexLogin>,
    opened_oauth_session_id: Option<String>,
    active_oauth_url: Option<String>,
    login_state: LoginState,
    wait_since: u64,
    launch_chrome_profile_sel: String,
    launch_codex_profile_sel: String,
    launch_cli_workdir_buf: String,
    launch_synced_box: Option<String>,

    // Create new box state
    create_box_name: String,
    create_box_color: String,

    show_create: bool,
    show_adopt: bool,

    // Basic paths
    path_sbie_dir: String,
    path_root_dir: String,
    path_chrome_exe: String,
    antigravity_protocol_blocked: bool,

    quotas: Quotas,
    quota_tx: Sender<(u64, QuotaEvent)>,
    quota_rx: Receiver<(u64, QuotaEvent)>,
    quota_job_id: u64,
    quota_security_epoch: Arc<AtomicU64>,

    updates: Updates,
    update_tx: Sender<(u64, UpdateEvent)>,
    update_rx: Receiver<(u64, UpdateEvent)>,
    update_job_id: u64,

    // Async worker & polling state
    tx: Sender<WorkerEvent>,
    rx: Receiver<WorkerEvent>,
    config_epoch: u64,
    is_busy: bool,
    ini_read_error: Option<String>,
    last_reload_error: Option<String>,
    pending_config_reload: bool,
    busy_label: String,
    refresh_in_flight: bool,
    pending_refresh: Option<bool>,
    last_poll_at: Instant,

    status_text: String,
    modal: ModalState,

    // System tray & autostart lifecycle state
    tray: Option<crate::tray::TrayController>,
    start_minimized_pending: bool,
    autostart_state: Result<winapi::AutostartState, String>,
    tray_error: Option<String>,
    window_focused_prev: bool,
    #[cfg(test)]
    autostart_setter_override: Option<AutostartSetter>,
}

impl BoxManagerApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        cfg_path: PathBuf,
        start_minimized: bool,
    ) -> Self {
        setup_chinese_fonts(&cc.egui_ctx);
        setup_dark_style(&cc.egui_ctx);

        let in_sandbox = winapi::is_in_sandbox();
        let is_admin = winapi::is_admin();

        let mut cfg = AppConfig::load(&cfg_path, None);
        if !in_sandbox && cfg.managed_boxes.is_none() && cfg.load_error.is_none()
            && let Ok(lines) = sandboxie::read_ini_lines_auto(&cfg.ini_path())
        {
            sandboxie::ensure_managed_boxes_migrated(&mut cfg, &cfg_path, &lines);
        }

        let initial_modal = if let Some(ref err) = cfg.load_error {
            ModalState::Alert {
                title: "配置文件损坏保护".to_string(),
                message: err.clone(),
            }
        } else {
            ModalState::None
        };

        let (pending_vault_codex_login, login_state) = match sandboxie::load_pending_login(&cfg) {
            Ok(Some(session)) => (Some(session), LoginState::Interrupted),
            Ok(None) => (None, LoginState::Waiting),
            Err(e) => (None, LoginState::Invalid(e)),
        };
        let mut app = Self::initial(cfg, cfg_path, in_sandbox, is_admin);
        app.pending_vault_codex_login = pending_vault_codex_login;
        app.login_state = login_state;
        app.modal = initial_modal;
        app.antigravity_protocol_blocked = winapi::is_antigravity_protocol_blocked();
        if !in_sandbox {
            app.autostart_state = winapi::query_autostart();

            match crate::tray::TrayController::start(&cc.egui_ctx) {
                Ok(tray) => {
                    app.tray = Some(tray);
                    app.start_minimized_pending = start_minimized;
                }
                Err(e) => {
                    app.tray_error = Some(e);
                    app.start_minimized_pending = false;
                }
            }
        }
        app.spawn_refresh(&cc.egui_ctx, true);
        app
    }

    fn initial(cfg: AppConfig, cfg_path: PathBuf, in_sandbox: bool, is_admin: bool) -> Self {
        let (tx, rx) = mpsc::channel();
        let (update_tx, update_rx) = mpsc::channel();
        let (quota_tx, quota_rx) = mpsc::channel();
        Self {
            quotas: Quotas::default(),
            quota_tx,
            quota_rx,
            quota_job_id: 0,
            quota_security_epoch: Arc::new(AtomicU64::new(0)),
            updates: Updates::default(),
            update_tx,
            update_rx,
            update_job_id: 0,
            path_sbie_dir: cfg.sandboxie_dir.clone(),
            path_root_dir: cfg.sandbox_root_dir.clone(),
            path_chrome_exe: cfg.chrome_exe.clone(),
            antigravity_protocol_blocked: false,
            cfg,
            cfg_path,
            in_sandbox,
            is_admin,
            active_tab: ActiveTab::Launch,
            host_accounts: HashMap::new(),
            sandboxes: Vec::new(),
            unmanaged_boxes: Vec::new(),
            temp_login_box_status: sandboxie::TempCodexLoginBoxStatus::Missing,
            chrome_profiles: Vec::new(),
            chrome_extensions: Vec::new(),
            chrome_external_ext_ids: Vec::new(),
            chrome_ext_sync_target: "@all".to_string(),
            codex_auth_profiles: Vec::new(),
            resolved_target_exes: HashMap::new(),
            selected_box: None,
            pending_select_box: None,
            edit_target_box: String::new(),
            edit_new_name: String::new(),
            edit_color_hex: "#00cc66".to_string(),
            add_account_mode: None,
            new_codex_profile_id: String::new(),
            edit_codex_profile_id: String::new(),
            edit_codex_profile_name: String::new(),
            import_codex_from_box: String::new(),
            host_codex_profile_sel: String::new(),
            vault_login_browser: sandboxie::CodexLoginBrowser::TemporaryChrome,
            vault_login_chrome_prof_choice: String::new(),
            pending_vault_codex_login: None,
            opened_oauth_session_id: None,
            active_oauth_url: None,
            login_state: LoginState::Waiting,
            wait_since: 0,
            launch_chrome_profile_sel: String::new(),
            launch_codex_profile_sel: String::new(),
            launch_cli_workdir_buf: String::new(),
            launch_synced_box: None,
            create_box_name: String::new(),
            create_box_color: "#00cc66".to_string(),
            show_create: false,
            show_adopt: false,
            tx,
            rx,
            config_epoch: 0,
            is_busy: false,
            ini_read_error: None,
            last_reload_error: None,
            pending_config_reload: false,
            busy_label: String::new(),
            refresh_in_flight: false,
            pending_refresh: None,
            last_poll_at: Instant::now() - Duration::from_secs(10),
            status_text: "正在加载沙盒与 Agent 预设状态...".to_string(),
            modal: ModalState::None,
            tray: None,
            start_minimized_pending: false,
            autostart_state: Ok(winapi::AutostartState::Disabled),
            tray_error: None,
            window_focused_prev: true,
            #[cfg(test)]
            autostart_setter_override: None,
        }
    }

    fn bump_quota_security_epoch(&mut self, cancel_running: bool) {
        self.quota_security_epoch.fetch_add(1, Ordering::AcqRel);
        if cancel_running && self.quotas.running {
            self.cancel_quota_query();
        }
    }

    fn bump_config_epoch(&mut self) {
        self.config_epoch = self.config_epoch.wrapping_add(1);
    }

    fn login_occupies(&self, name: &str) -> bool {
        matches!(
            self.pending_vault_codex_login.as_ref(),
            Some(sandboxie::PendingCodexLogin::LegacyBorrowed(s))
                if s.runner_box.eq_ignore_ascii_case(name)
        )
    }

    fn is_config_locked(&self) -> bool {
        self.is_busy || self.pending_config_reload || self.updates.phase.locks_writes()
    }

    fn spawn_refresh(&mut self, ctx: &egui::Context, sync_path_fields: bool) {
        if self.refresh_in_flight {
            let prev = self.pending_refresh.unwrap_or(false);
            self.pending_refresh = Some(prev || sync_path_fields);
            return;
        }
        self.refresh_in_flight = true;
        self.last_poll_at = Instant::now();

        let epoch = self.config_epoch;
        let cfg_path = self.cfg_path.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, true, "刷新沙盒状态");
            let mut cfg = AppConfig::load_with_backup(&cfg_path, None, false);
            let mut ini_lines = sandboxie::read_ini_lines_auto(&cfg.ini_path()).ok();
            if !winapi::is_in_sandbox()
                && cfg.managed_boxes.is_none()
                && cfg.load_error.is_none()
                && let Some(ref lines) = ini_lines
            {
                sandboxie::ensure_managed_boxes_migrated(&mut cfg, &cfg_path, lines);
                ini_lines = sandboxie::read_ini_lines_auto(&cfg.ini_path()).ok();
            }
            let snapshot = sandboxie::get_sandbox_snapshot(&cfg);
            let temp_login_box_status =
                sandboxie::inspect_temp_codex_login_box(&cfg, ini_lines.as_deref());
            let chrome_profiles = crate::config::list_chrome_profiles(&cfg.user_home);
            let chrome_extensions = crate::config::list_chrome_extensions(
                &cfg.user_home,
                &cfg.chrome_ext_source_profile,
            );
            let chrome_external_ext_ids = winapi::read_chrome_external_extension_ids();
            let codex_auth_profiles = sandboxie::list_codex_auth_profiles(&cfg);
            let quota_items = quota::discover_targets(
                &cfg,
                &snapshot.managed,
                &codex_auth_profiles,
                &snapshot.host_accounts,
                ini_lines.as_deref(),
            );
            let resolved_target_exes = collect_resolved_target_exes(&cfg);
            let antigravity_protocol_blocked = winapi::is_antigravity_protocol_blocked();
            guard.send(WorkerEvent::SnapshotReady {
                epoch,
                payload: Box::new(SnapshotPayload {
                    catalog: updater::probe_catalog(&cfg),
                    cfg,
                    snapshot,
                    temp_login_box_status,
                    chrome_profiles,
                    chrome_extensions,
                    chrome_external_ext_ids,
                    codex_auth_profiles,
                    quota_items,
                    resolved_target_exes,
                    antigravity_protocol_blocked,
                    sync_path_fields,
                }),
            });
        });
    }

    fn poll_due(&self) -> bool {
        !self.is_busy
            && !self.refresh_in_flight
            && matches!(self.modal, ModalState::None)
            && (!self.sandboxes.is_empty() || self.pending_vault_codex_login.is_some())
            && self.last_poll_at.elapsed() >= Duration::from_millis(1500)
    }

    fn spawn_running_poll(&mut self, ctx: &egui::Context) {
        if self.refresh_in_flight {
            return;
        }
        self.refresh_in_flight = true;
        self.last_poll_at = Instant::now();

        let epoch = self.config_epoch;
        let cfg = self.cfg.clone();
        let box_names: Vec<String> = self.sandboxes.iter().map(|s| s.name.clone()).collect();
        let pending_session = if matches!(self.login_state, LoginState::Waiting) {
            self.pending_vault_codex_login.clone()
        } else {
            None
        };
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, true, "轮询运行状态");
            let mut states = HashMap::with_capacity(box_names.len());
            let mut codex_accounts = HashMap::with_capacity(box_names.len());
            let mut ag_accounts = HashMap::with_capacity(box_names.len());
            let probe_codex = cfg.is_agent_enabled("codex");
            let probe_ag = cfg.is_agent_enabled("antigravity");
            for bn in box_names {
                let st = sandboxie::get_box_running_state(&cfg, &bn);
                states.insert(bn.clone(), st);
                if probe_codex || probe_ag {
                    let box_user =
                        sandboxie::resolve_box_data_dir_best_effort(&cfg, &bn).join(r"user\current");
                    if probe_codex {
                        codex_accounts.insert(
                            bn.clone(),
                            crate::agents::probe_preset_account("codex", &box_user),
                        );
                    }
                    if probe_ag {
                        ag_accounts.insert(
                            bn.clone(),
                            crate::agents::probe_preset_account("antigravity", &box_user),
                        );
                    }
                }
            }
            let (vault_login_ready, vault_oauth_url) = match pending_session.as_ref() {
                Some(sandboxie::PendingCodexLogin::Temporary(s)) => (
                    sandboxie::is_temp_codex_login_auth_ready(&cfg, s),
                    sandboxie::read_temp_codex_login_oauth_url(&cfg, s)
                        .ok()
                        .flatten(),
                ),
                Some(sandboxie::PendingCodexLogin::LegacyBorrowed(s)) => {
                    (sandboxie::is_vault_codex_login_auth_ready(s), None)
                }
                None => (false, None),
            };
            let vault_login_key = pending_session
                .as_ref()
                .map(sandboxie::PendingCodexLogin::session_key);
            guard.send(WorkerEvent::RunningPollReady {
                epoch,
                states,
                codex_accounts,
                ag_accounts,
                vault_login_ready,
                vault_oauth_url,
                vault_login_key,
            });
        });
    }

    fn apply_snapshot(&mut self, mut payload: SnapshotPayload) {
        let sync_path_fields = payload.sync_path_fields;
        if self.cfg.load_error.is_some()
            && payload.cfg.load_error.is_some()
            && payload.cfg.load_backup_path.is_none()
        {
            payload.cfg.load_backup_path = self.cfg.load_backup_path.clone();
            if self.cfg.load_backup_path.is_some() {
                payload.cfg.load_error = self.cfg.load_error.clone();
            }
        }
        if self.updates.phase != UpdatePhase::Idle
            && serde_json::to_value(&self.cfg).ok() != serde_json::to_value(&payload.cfg).ok()
        {
            self.bump_config_epoch();
        }
        let security_changed = self.ini_read_error != payload.snapshot.ini_read_error
            || self.cfg.sandboxie_dir != payload.cfg.sandboxie_dir
            || self.cfg.sandbox_root_dir != payload.cfg.sandbox_root_dir
            || self.cfg.managed_boxes != payload.cfg.managed_boxes
            || self.cfg.enabled_agents != payload.cfg.enabled_agents;
        let ini_degraded = payload.snapshot.ini_read_error.is_some();
        if let Some(name) = &self.launch_synced_box {
            let old_dir = self.cfg.get_box_cli_workdir(name).unwrap_or_default();
            let new_dir = payload.cfg.get_box_cli_workdir(name).unwrap_or_default();
            if old_dir != new_dir {
                if self.launch_cli_workdir_buf.trim().eq_ignore_ascii_case(old_dir) {
                    self.launch_cli_workdir_buf = new_dir.into();
                } else {
                    self.status_text = format!(
                        "沙盒 [{name}] 的 CLI 目录已在后台更新，保存将覆盖最新值。"
                    );
                }
            }
        }
        self.cfg = payload.cfg;
        self.updates.merge_catalog(payload.catalog);
        self.ini_read_error = payload.snapshot.ini_read_error;
        self.host_accounts = payload.snapshot.host_accounts;
        self.sandboxes = payload.snapshot.managed;
        self.unmanaged_boxes = payload.snapshot.unmanaged_names;
        self.temp_login_box_status = payload.temp_login_box_status;
        self.chrome_profiles = payload.chrome_profiles;
        self.chrome_extensions = payload.chrome_extensions;
        self.chrome_external_ext_ids = payload.chrome_external_ext_ids;
        self.codex_auth_profiles = payload.codex_auth_profiles;
        self.resolved_target_exes = payload.resolved_target_exes;
        self.antigravity_protocol_blocked = payload.antigravity_protocol_blocked;
        if security_changed {
            self.bump_quota_security_epoch(ini_degraded);
        }
        self.quotas.sync_targets(payload.quota_items);

        if self.host_codex_profile_sel.is_empty()
            || sync_path_fields
            || !self
                .codex_auth_profiles
                .iter()
                .any(|p| p.id == self.host_codex_profile_sel)
        {
            self.host_codex_profile_sel = self
                .cfg
                .host_codex_auth_profile
                .clone()
                .filter(|id| self.codex_auth_profiles.iter().any(|p| &p.id == id))
                .unwrap_or_default();
        }
        if self.import_codex_from_box.is_empty()
            || !self
                .sandboxes
                .iter()
                .any(|s| s.name == self.import_codex_from_box)
        {
            self.import_codex_from_box = self
                .sandboxes
                .first()
                .map(|s| s.name.clone())
                .unwrap_or_default();
        }

        let want = self
            .pending_select_box
            .take()
            .or_else(|| self.selected_box.clone());

        if let Some(ref w) = want {
            if self.sandboxes.iter().any(|s| &s.name == w) {
                self.selected_box = Some(w.clone());
            } else {
                self.selected_box = self.sandboxes.first().map(|s| s.name.clone());
            }
        } else {
            self.selected_box = self.sandboxes.first().map(|s| s.name.clone());
        }

        if !self.edit_codex_profile_id.is_empty()
            && !self
                .codex_auth_profiles
                .iter()
                .any(|p| p.id.eq_ignore_ascii_case(&self.edit_codex_profile_id))
        {
            self.edit_codex_profile_id.clear();
            self.edit_codex_profile_name.clear();
        }

        if !self.sandboxes.iter().any(|s| s.name == self.edit_target_box) {
            self.edit_target_box.clear();
        } else if sync_path_fields {
            let cur = self.edit_target_box.clone();
            self.load_box_into_editor(&cur);
        }

        if sync_path_fields {
            self.path_sbie_dir = self.cfg.sandboxie_dir.clone();
            self.path_root_dir = self.cfg.sandbox_root_dir.clone();
            self.path_chrome_exe = self.cfg.chrome_exe.clone();
            self.sync_launch_bindings();
        }
    }

    fn sync_launch_bindings(&mut self) {
        if let Some(name) = &self.launch_synced_box {
            self.launch_chrome_profile_sel = self.cfg.get_box_chrome_profile(name)
                .unwrap_or_default().into();
            self.launch_codex_profile_sel = self.cfg.get_box_codex_auth_profile(name)
                .unwrap_or_default().into();
        }
    }

    fn load_box_into_editor(&mut self, name: &str) {
        if let Some(b) = self.sandboxes.iter().find(|s| s.name == name) {
            self.edit_target_box = b.name.clone();
            self.edit_new_name = b.name.clone();
            self.edit_color_hex = b.border_color.clone();
        }
    }

    fn format_codex_binding_label(&self, binding: &str) -> String {
        let trimmed = binding.trim();
        if trimmed.is_empty() {
            "沙盒独立".to_string()
        } else if trimmed == sandboxie::CODEX_AUTH_BIND_HOST {
            "宿主机快照 (@host)".to_string()
        } else {
            self.codex_auth_profiles
                .iter()
                .find(|p| p.id.eq_ignore_ascii_case(trimmed))
                .map(|p| p.label_with_cfg(&self.cfg))
                .unwrap_or_else(|| format!("{trimmed} (档案未找到)"))
        }
    }

    fn drain_worker_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                WorkerEvent::SnapshotReady { epoch, payload } => {
                    self.refresh_in_flight = false;
                    let sync_path_fields = payload.sync_path_fields;
                    if self.is_busy {
                        let merged_sync =
                            self.pending_refresh.take().unwrap_or(false) || sync_path_fields;
                        self.pending_refresh = Some(merged_sync);
                    } else if epoch == self.config_epoch {
                        self.pending_config_reload = false;
                        self.apply_snapshot(*payload);
                        if let Some(e) = &self.ini_read_error {
                            self.status_text = format!("Sandboxie.ini 读取失败：{e}");
                        } else if self.status_text == "正在加载沙盒与 Agent 预设状态..."
                            || self.status_text.starts_with("Sandboxie.ini 读取失败")
                        {
                            self.status_text = "就绪".into();
                        }
                        if let Some(pending_sync) = self.pending_refresh.take() {
                            self.spawn_refresh(ctx, pending_sync);
                        }
                    } else {
                        let merged_sync =
                            self.pending_refresh.take().unwrap_or(false) || sync_path_fields;
                        self.spawn_refresh(ctx, merged_sync);
                    }
                }
                WorkerEvent::RunningPollReady {
                    epoch,
                    mut states,
                    mut codex_accounts,
                    mut ag_accounts,
                    vault_login_ready,
                    vault_oauth_url,
                    vault_login_key,
                } => {
                    self.refresh_in_flight = false;
                    let mut accounts_changed = false;
                    let mut newly_logged_codex: Option<(String, String)> = None;
                    if epoch == self.config_epoch {
                        for info in &mut self.sandboxes {
                            if let Some(st) = states.remove(&info.name) {
                                info.running_pids = st.total_pids;
                                info.probe_error = st.probe_error;
                                info.target_states = st.targets;
                            }
                            if let Some(probed_codex) = codex_accounts.remove(&info.name) {
                                let prev = info.preset_accounts.get("codex").cloned();
                                if prev != probed_codex {
                                    accounts_changed = true;
                                    match probed_codex {
                                        Some(acc) => {
                                            if prev.is_none() {
                                                newly_logged_codex =
                                                    Some((info.name.clone(), acc.clone()));
                                            }
                                            info.preset_accounts.insert("codex".to_string(), acc);
                                        }
                                        None => {
                                            info.preset_accounts.remove("codex");
                                        }
                                    }
                                }
                            }
                            if let Some(probed_ag) = ag_accounts.remove(&info.name) {
                                let prev = info.preset_accounts.get("antigravity").cloned();
                                if prev != probed_ag {
                                    accounts_changed = true;
                                    match probed_ag {
                                        Some(acc) => {
                                            info.preset_accounts
                                                .insert("antigravity".to_string(), acc);
                                        }
                                        None => {
                                            info.preset_accounts.remove("antigravity");
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if epoch == self.config_epoch
                        && login_session_matches_key(
                            self.pending_vault_codex_login.as_ref(),
                            vault_login_key.as_deref(),
                        )
                        && matches!(self.login_state, LoginState::Waiting)
                        && let Some(oauth_url) = vault_oauth_url
                        && let Some(sandboxie::PendingCodexLogin::Temporary(s)) =
                            self.pending_vault_codex_login.clone()
                        && self.opened_oauth_session_id.as_deref() != Some(s.session_id.as_str())
                    {
                        self.opened_oauth_session_id = Some(s.session_id.clone());
                        self.active_oauth_url = Some(oauth_url.clone());
                        if let Err(e) = sandboxie::launch_temp_login_browser(
                            &self.cfg,
                            &s.session_id,
                            &s.browser,
                            &oauth_url,
                        ) {
                            self.status_text = format!(
                                "打开登录浏览器失败：{e}（可点击顶部「复制授权链接」手动打开）"
                            );
                        }
                    }
                    if vault_login_ready
                        && epoch == self.config_epoch
                        && login_session_matches_key(
                            self.pending_vault_codex_login.as_ref(),
                            vault_login_key.as_deref(),
                        )
                        && matches!(self.login_state, LoginState::Waiting)
                        && !self.is_config_locked()
                    {
                        self.finish_login(ctx, true);
                    } else {
                        if let Some((box_n, acc)) = newly_logged_codex
                            && self.pending_vault_codex_login.is_none()
                        {
                            self.status_text = format!(
                                "检测到沙盒 [{box_n}] 已完成 Codex 登录 ({acc})，可在「账号」页导入。"
                            );
                        }
                        if let Some(pending_sync) = self.pending_refresh.take() {
                            self.spawn_refresh(ctx, pending_sync);
                        } else if accounts_changed && self.pending_vault_codex_login.is_none() {
                            self.spawn_refresh(ctx, false);
                        }
                    }
                }
                WorkerEvent::LoginStartFailed(error) => {
                    self.is_busy = false;
                    self.busy_label.clear();
                    self.status_text = error.clone();
                    self.modal = ModalState::Alert {
                        title: "发起 Codex 登录失败".into(),
                        message: error,
                    };
                    match sandboxie::load_pending_login(&self.cfg) {
                        Ok(Some(session)) => {
                            self.pending_vault_codex_login = Some(session);
                            self.login_state = LoginState::Interrupted;
                            self.bump_quota_security_epoch(true);
                        }
                        Err(e) => self.login_state = LoginState::Invalid(e),
                        Ok(None) => {}
                    }
                }
                WorkerEvent::ReloadFinished(error, full_sync) => {
                    if full_sync && error.is_none() {
                        self.updates.sync_required = false;
                    }
                    let degraded = error.is_some();
                    if self.last_reload_error != error {
                        self.last_reload_error = error;
                        self.bump_quota_security_epoch(degraded);
                    }
                }
                WorkerEvent::VaultCodexLoginStarted { session } => {
                    self.is_busy = false;
                    self.busy_label.clear();
                    self.status_text = session.status_note.clone();
                    self.wait_since = session.started_at;
                    self.opened_oauth_session_id = None;
                    self.active_oauth_url = None;
                    self.login_state = LoginState::Waiting;
                    self.add_account_mode = None;
                    self.pending_vault_codex_login =
                        Some(sandboxie::PendingCodexLogin::Temporary(*session));
                    self.bump_quota_security_epoch(true);
                }
                WorkerEvent::LoginFinished {
                    message,
                    restore_error,
                    import_failed,
                    updated_pending,
                } => {
                    self.is_busy = false;
                    self.busy_label.clear();
                    if let Some(updated) = updated_pending {
                        self.pending_vault_codex_login = Some(*updated);
                    }
                    self.login_state = if let Some(e) = restore_error {
                        LoginState::RestoreFailed(format!("{message}，清理/还原失败：{e}"))
                    } else if import_failed {
                        LoginState::Interrupted
                    } else {
                        self.pending_vault_codex_login = None;
                        self.opened_oauth_session_id = None;
                        self.active_oauth_url = None;
                        self.bump_quota_security_epoch(false);
                        LoginState::Waiting
                    };
                    self.status_text = match &self.login_state {
                        LoginState::RestoreFailed(e) => e.clone(),
                        _ => message,
                    };
                    self.modal = ModalState::Alert {
                        title: "Codex 登录结果".into(),
                        message: self.status_text.clone(),
                    };
                    self.spawn_refresh(ctx, false);
                }
                WorkerEvent::RefreshAborted { error } => {
                    self.refresh_in_flight = false;
                    self.status_text = if self.pending_config_reload {
                        format!("{error}（请点击右上角「刷新」以完成最新配置同步后再修改配置）")
                    } else {
                        error
                    };
                    if let Some(pending_sync) = self.pending_refresh.take() {
                        self.spawn_refresh(ctx, pending_sync);
                    }
                }
                WorkerEvent::ActionFinished {
                    status,
                    alert,
                    trigger_refresh,
                    require_config_reload,
                    updated_cfg,
                    select_box,
                    clear_create_name,
                    sync_path_fields,
                } => {
                    self.is_busy = false;
                    self.busy_label.clear();
                    self.status_text = status;
                    let mut bumped_epoch = false;
                    if let Some(new_cfg) = updated_cfg {
                        if let Some(name) = &self.launch_synced_box {
                            if self.cfg.get_box_codex_auth_profile(name)
                                != new_cfg.get_box_codex_auth_profile(name)
                            {
                                self.launch_codex_profile_sel = new_cfg
                                    .get_box_codex_auth_profile(name)
                                    .unwrap_or_default()
                                    .to_string();
                            }
                            if self.cfg.get_box_cli_workdir(name)
                                != new_cfg.get_box_cli_workdir(name)
                            {
                                self.launch_cli_workdir_buf = new_cfg
                                    .get_box_cli_workdir(name)
                                    .unwrap_or_default()
                                    .to_string();
                            }
                        }
                        self.cfg = *new_cfg;
                        self.bump_config_epoch();
                        bumped_epoch = true;
                        if sync_path_fields {
                            self.sync_launch_bindings();
                        }
                    }
                    if let Some(target) = select_box {
                        self.pending_select_box = Some(target);
                        self.edit_target_box.clear();
                    }
                    if clear_create_name {
                        self.show_create = false;
                        self.create_box_name.clear();
                    }
                    if let Some((title, message)) = alert {
                        self.modal = ModalState::Alert { title, message };
                    }
                    if trigger_refresh {
                        if require_config_reload {
                            self.pending_config_reload = true;
                            if !bumped_epoch {
                                self.bump_config_epoch();
                            }
                        }
                        let merged_sync =
                            self.pending_refresh.take().unwrap_or(false) || sync_path_fields;
                        self.spawn_refresh(ctx, merged_sync);
                    } else if let Some(pending_sync) = self.pending_refresh.take() {
                        self.spawn_refresh(ctx, pending_sync);
                    }
                }
            }
        }
    }

    fn run_privileged_action(&mut self, ctx: &egui::Context, req: PrivilegedActionReq<'_>) {
        let action = req.action;
        let box_name = req.box_name;
        let new_name = req.new_name;
        let border_color = req.border_color;
        let delete_files = req.delete_files;
        let close_running = req.close_running;
        if self.is_config_locked() {
            return;
        }
        if self.in_sandbox {
            self.modal = ModalState::Alert {
                title: "无法在沙盒内修改配置".to_string(),
                message: "当前 AgentBox 正运行在沙盒内部，无法修改宿主机 Sandboxie.ini。\n请关闭本窗口，直接从宿主机双击 AgentBox.exe。".to_string(),
            };
            return;
        }
        if let Some(ref err) = self.cfg.load_error {
            self.modal = ModalState::Alert {
                title: "配置损坏保护".to_string(),
                message: err.clone(),
            };
            return;
        }
        if self.pending_vault_codex_login.is_some() {
            self.status_text = "当前有沙盒正被 Codex 登录占用，请先在顶部恢复栏完成或取消登录。".to_string();
            return;
        }

        if let Ok(home) = std::env::var("USERPROFILE")
            && !home.trim().is_empty() && self.cfg.user_home != home
        {
            self.bump_config_epoch();
            self.cfg.user_home = home;
        }
        if let Err(e) = self.cfg.save(&self.cfg_path) {
            self.status_text = e;
            return;
        }

        self.is_busy = true;
        self.busy_label = match action {
            "sync-all" => "正在同步托管沙盒规则并重载 Sandboxie-Plus...".to_string(),
            "ensure-codex-login-box" => "正在初始化独立临时登录沙盒并重载 Sandboxie-Plus...".to_string(),
            "create-box" => "正在创建新沙盒并同步规则...".to_string(),
            "edit-box" => "正在更新沙盒配置...".to_string(),
            "delete-box" => "正在删除沙盒...".to_string(),
            _ => "正在执行...".to_string(),
        };

        let is_admin = self.is_admin;
        let mut cfg = self.cfg.clone();
        let cfg_path = self.cfg_path.clone();
        let action_owned = action.to_string();
        let bn_owned = box_name.map(|s| s.to_string());
        let nn_owned = new_name.map(|s| s.to_string());
        let col_owned = border_color.map(|s| s.to_string());
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx.clone(), ctx_clone, false, "沙盒管理操作");
            let full_sync = action_owned == "sync-all";
            let report_reload = |error| {
                let _ = tx.send(WorkerEvent::ReloadFinished(error, full_sync));
            };
            let feedback = |r: &sandboxie::SyncResult, action: &str| {
                report_reload(r.reload_error.clone());
                format_sync_feedback(r, action)
            };
            let success_select_box = match action_owned.as_str() {
                "create-box" => bn_owned.clone(),
                "edit-box" => nn_owned
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .or_else(|| bn_owned.clone()),
                _ => None,
            };
            let success_clear_create = action_owned == "create-box";

            let ev = if is_admin {
                let res: Result<(String, Option<(String, String)>), String> =
                    if !winapi::is_trusted_elevated_sandboxie_dir(std::path::Path::new(
                        &cfg.sandboxie_dir,
                    )) {
                        Err(format!(
                            "提权安全校验未通过：配置的 Sandboxie-Plus 目录 [{}] 与本机受信任的 SbieSvc 服务安装路径不一致或含重解析点，已拒绝以管理员权限执行。",
                            cfg.sandboxie_dir
                        ))
                    } else {
                        match action_owned.as_str() {
                            "sync-all" => sandboxie::sync_all_sandboxes(
                                &mut cfg,
                                &cfg_path,
                                None,
                                "#00cc66",
                                close_running,
                            )
                            .map(|r| feedback(&r, "同步全部托管沙盒")),
                            "ensure-codex-login-box" => {
                                sandboxie::ensure_temp_codex_login_box(&cfg)
                                    .inspect(|error| report_reload(error.clone()))
                                    .map(|reload_err| match reload_err {
                                        Some(re) => (
                                            format!(
                                                "已配置独立临时登录沙盒，但重载 Sandboxie 失败：{re}"
                                            ),
                                            Some((
                                                "临时登录环境已配置但重载失败".to_string(),
                                                format!(
                                                    "Sandboxie.ini 已更新，但执行 Start.exe /reload 失败：\n{re}\n\n请在 Sandboxie-Plus 面板手动重载配置。"
                                                ),
                                            )),
                                        ),
                                        None => (
                                            "独立临时登录沙盒已就绪并完成重载，现在可以直接点击「开始登录」。"
                                                .to_string(),
                                            None,
                                        ),
                                    })
                            }
                            "create-box" => {
                                let bn = bn_owned.as_deref().unwrap_or("");
                                let col = col_owned.as_deref().unwrap_or("#00cc66");
                                sandboxie::sync_all_sandboxes(
                                    &mut cfg,
                                    &cfg_path,
                                    Some(bn),
                                    col,
                                    false,
                                )
                                .map(|r| feedback(&r, &format!("新建沙盒 [{bn}]")))
                            }
                            "edit-box" => {
                                let bn = bn_owned.as_deref().unwrap_or("");
                                let nn = nn_owned.as_deref().unwrap_or("");
                                let col = col_owned.as_deref().unwrap_or("#00cc66");
                                sandboxie::update_existing_sandbox(&mut cfg, &cfg_path, bn, nn, col)
                                    .map(|r| {
                                        let final_name = if !nn.is_empty() { nn } else { bn };
                                        feedback(
                                            &r,
                                            &format!("更新沙盒 [{final_name}]"),
                                        )
                                    })
                            }
                            "delete-box" => {
                                let bn = bn_owned.as_deref().unwrap_or("");
                                sandboxie::remove_existing_sandbox(
                                    &mut cfg,
                                    &cfg_path,
                                    bn,
                                    delete_files,
                                )
                                .inspect(|error| report_reload(error.clone()))
                                .map(|reload_err| match reload_err {
                                    Some(re) => (
                                        format!("已删除沙盒 [{bn}]，但重载 Sandboxie 失败：{re}"),
                                        Some((
                                            "配置已删除但重载失败".to_string(),
                                            format!(
                                                "沙盒 [{bn}] 已从配置移除，但执行 Start.exe /reload 失败：\n{re}\n\n请在 Sandboxie-Plus 面板手动重载配置。"
                                            ),
                                        )),
                                    ),
                                    None => (format!("已删除沙盒 [{bn}] 并重载配置。"), None),
                                })
                            }
                            _ => Ok(("完成".to_string(), None)),
                        }
                    };

                match res {
                    Ok((status, alert)) => WorkerEvent::ActionFinished {
                        status,
                        alert,
                        trigger_refresh: true,
                        require_config_reload: true,
                        updated_cfg: Some(Box::new(cfg)),
                        select_box: success_select_box,
                        clear_create_name: success_clear_create,
                        sync_path_fields: true,
                    },
                    Err(e) => WorkerEvent::ActionFinished {
                        status: format!("操作失败: {e}"),
                        alert: Some(("操作失败".to_string(), e)),
                        trigger_refresh: true,
                        require_config_reload: true,
                        updated_cfg: None,
                        select_box: None,
                        clear_create_name: false,
                        sync_path_fields: false,
                    },
                }
            } else {
                let mut args = vec![
                    "--action".to_string(),
                    action_owned,
                    "--config".to_string(),
                    cfg_path.to_string_lossy().into_owned(),
                    "--user-home".to_string(),
                    cfg.user_home.clone(),
                ];
                if let Some(bn) = bn_owned {
                    args.push("--box".to_string());
                    args.push(bn);
                }
                if let Some(nn) = nn_owned {
                    args.push("--new-name".to_string());
                    args.push(nn);
                }
                if let Some(col) = col_owned {
                    args.push("--color".to_string());
                    args.push(col);
                }
                if delete_files {
                    args.push("--delete-files".to_string());
                }
                if close_running {
                    args.push("--close-running".to_string());
                }

                match winapi::run_elevated_self(&args) {
                    Ok(code @ (0 | 2)) => WorkerEvent::ActionFinished {
                        status: {
                            let error = (code == 2).then(|| "INI 已写入，但 Start.exe /reload 失败".to_string());
                            report_reload(error.clone());
                            error.unwrap_or_else(|| "操作已完成，正在同步刷新最新配置状态...".into())
                        },
                        alert: None,
                        trigger_refresh: true,
                        require_config_reload: true,
                        updated_cfg: None,
                        select_box: success_select_box,
                        clear_create_name: success_clear_create,
                        sync_path_fields: true,
                    },
                    Ok(code) => WorkerEvent::ActionFinished {
                        status: format!("操作未完成 (退出码: {code})。"),
                        alert: None,
                        trigger_refresh: true,
                        require_config_reload: true,
                        updated_cfg: None,
                        select_box: None,
                        clear_create_name: false,
                        sync_path_fields: false,
                    },
                    Err(e) => WorkerEvent::ActionFinished {
                        status: e,
                        alert: None,
                        trigger_refresh: true,
                        require_config_reload: false,
                        updated_cfg: None,
                        select_box: None,
                        clear_create_name: false,
                        sync_path_fields: false,
                    },
                }
            };

            guard.send(ev);
        });
    }

    fn reject_if_in_sandbox(&mut self, action_desc: &str) -> bool {
        if self.in_sandbox {
            self.modal = ModalState::Alert {
                title: "无法在沙盒内执行此操作".to_string(),
                message: format!(
                    "当前 AgentBox 正运行在沙盒内部，拒绝执行「{action_desc}」。\n请关闭本窗口，直接从宿主机双击 AgentBox.exe。"
                ),
            };
            true
        } else {
            false
        }
    }

    fn launch_sandman(&mut self) {
        if self.reject_if_in_sandbox("打开 Sandboxie-Plus 控制面板") {
            return;
        }
        if self.is_admin
            && !winapi::is_trusted_elevated_sandboxie_dir(std::path::Path::new(
                &self.cfg.sandboxie_dir,
            ))
        {
            let msg = format!(
                "提权安全校验未通过：配置的 Sandboxie-Plus 目录 [{}] 与受信任安装目录不一致或含重解析点，已拒绝管理员模式下启动 SandMan.exe。",
                self.cfg.sandboxie_dir
            );
            self.status_text = msg.clone();
            self.modal = ModalState::Alert {
                title: "安全拦截".to_string(),
                message: msg,
            };
            return;
        }
        let sm = self.cfg.sandman_exe();
        if !sm.is_file() {
            self.status_text = format!("找不到 SandMan.exe：{}", sm.display());
            return;
        }
        if let Err(e) = Command::new(&sm).spawn() {
            self.status_text = format!("打开 SandMan.exe 失败：{e}");
        }
    }

    fn mutate_and_save_cfg(
        &mut self,
        ctx: &egui::Context,
        mutate: impl FnOnce(&mut AppConfig),
        ok_status: String,
        refresh_after_save: Option<bool>,
    ) -> bool {
        if self.reject_if_in_sandbox("修改配置") {
            return false;
        }
        if self.is_config_locked() {
            self.status_text = "正在等待最新配置同步刷新，请稍后再保存设置。".to_string();
            return false;
        }
        let prev = self.cfg.clone();
        mutate(&mut self.cfg);
        match self.cfg.save(&self.cfg_path) {
            Ok(()) => {
                self.bump_config_epoch();
                self.status_text = ok_status;
                if let Some(sync_paths) = refresh_after_save {
                    self.spawn_refresh(ctx, sync_paths);
                }
                true
            }
            Err(e) => {
                self.cfg = prev;
                self.status_text = e.clone();
                self.modal = ModalState::Alert {
                    title: "保存配置失败".to_string(),
                    message: e,
                };
                false
            }
        }
    }

    fn trigger_sync_all(&mut self, ctx: &egui::Context) {
        if self.is_config_locked() || self.reject_if_in_sandbox("同步配置") {
            return;
        }
        if self.pending_vault_codex_login.is_some() {
            self.status_text = "当前有沙盒正被 Codex 登录占用，请先完成或取消登录后再同步托管配置。".to_string();
            return;
        }
        let running_with_shadow: Vec<String> = self
            .sandboxes
            .iter()
            .filter(|s| s.running_pids > 0 && s.shadow_count > 0)
            .map(|s| s.name.clone())
            .collect();
        if !running_with_shadow.is_empty() {
            self.modal = ModalState::ConfirmCloseRunningSync {
                running_names: running_with_shadow,
            };
        } else {
            self.run_privileged_action(
                ctx,
                PrivilegedActionReq {
                    action: "sync-all",
                    box_name: None,
                    new_name: None,
                    border_color: None,
                    delete_files: false,
                    close_running: false,
                },
            );
        }
    }

    fn trigger_launch_target(&mut self, ctx: &egui::Context, target_id: String) {
        if self.is_config_locked() || self.reject_if_in_sandbox("启动沙盒程序") {
            return;
        }
        if self.last_reload_error.is_some() {
            self.status_text =
                "上次 Sandboxie 重载失败，请先点击右上角「重新同步并重载」成功后再启动沙盒。"
                    .to_string();
            return;
        }
        if !winapi::is_sbie_service_running() {
            self.modal = ModalState::ConfirmStartSbieSvc;
            return;
        }
        let Some(box_name) = self.selected_box.clone() else {
            self.status_text = "请先在列表中选择一个沙盒。".to_string();
            return;
        };
        if self.login_occupies(&box_name) {
            self.status_text = format!("沙盒 [{box_name}] 正在被 Codex 登录占用，请先完成或取消登录。");
            return;
        }

        self.is_busy = true;
        self.busy_label = format!("正在沙盒 [{box_name}] 中启动...");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, false, "启动沙盒程序");
            let ev = match sandboxie::launch_target_in_box(&cfg, &box_name, &target_id) {
                Ok((msg, isolation_failed)) => {
                    thread::sleep(Duration::from_millis(350));
                    WorkerEvent::ActionFinished {
                        status: msg,
                        alert: isolation_failed.then(|| ("账号隔离告警".into(), ISOLATION_ALERT.into())),
                        trigger_refresh: true,
                        require_config_reload: false,
                        updated_cfg: None,
                        select_box: None,
                        clear_create_name: false,
                        sync_path_fields: true,
                    }
                }
                Err(e) => WorkerEvent::ActionFinished {
                    status: e.clone(),
                    alert: Some(("启动失败".to_string(), e)),
                    trigger_refresh: false,
                    require_config_reload: false,
                    updated_cfg: None,
                    select_box: None,
                    clear_create_name: false,
                    sync_path_fields: false,
                },
            };
            guard.send(ev);
        });
    }

    fn trigger_sync_chrome_extensions_and_data(
        &mut self,
        ctx: &egui::Context,
        target_profiles: Vec<String>,
    ) {
        if self.is_config_locked() || self.reject_if_in_sandbox("一键同步 Chrome 扩展与数据") {
            return;
        }
        if let Err(e) = self.cfg.save(&self.cfg_path) {
            self.status_text = e.clone();
            self.modal = ModalState::Alert {
                title: "保存配置失败".to_string(),
                message: e,
            };
            return;
        }
        self.is_busy = true;
        self.busy_label = format!(
            "正在从 [{}] 一键同步扩展与数据到 {} 个目标 Profile...",
            self.cfg.chrome_ext_source_profile,
            target_profiles.len()
        );
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, false, "一键同步 Chrome 扩展与数据");
            let ev = match sandboxie::sync_chrome_extensions_and_data(&cfg, &target_profiles) {
                Ok(res) => {
                    use sandboxie::ProfileSyncStatus;
                    let mut partial = res.registration_error.is_some();
                    let mut detail = format!(
                        "已注册 {} 个商店扩展，复制 {} 个扩展的数据（{} 个目录 / {} 个文件）。",
                        res.extensions_registered, res.extensions_synced, res.dirs_copied, res.files_copied,
                    );
                    for (profile, status) in &res.profiles {
                        let line = match status {
                            ProfileSyncStatus::Completed => "已完成".to_string(),
                            ProfileSyncStatus::NotRun(reason) => {
                                partial = true;
                                format!("未执行（{reason}）")
                            }
                            ProfileSyncStatus::Failed { error, completed_dirs, rollback } => {
                                partial = true;
                                let recovery = match rollback {
                                    Some(Ok(())) => "失败目录已还原".to_string(),
                                    Some(Err(e)) => format!("失败目录还原失败：{e}"),
                                    None => "失败目录未替换".into(),
                                };
                                format!("失败，已完成 {completed_dirs} 个目录，{recovery}。{error}")
                            }
                        };
                        detail.push_str(&format!("\n• [{profile}] {line}"));
                    }
                    if let Some(e) = res.registration_error {
                        detail.push_str(&format!("\n{e}"));
                    }
                    detail.push_str("\n不复制浏览器 Cookie、密码或账号配置。所选扩展数据可能含插件内会话。");
                    if let Some(ref b) = res.backup_root {
                        detail.push_str(&format!("\n• 被覆盖的目标旧数据已备份至：{}", b.display()));
                    }
                    if !res.warnings.is_empty() {
                        detail.push_str("\n\n提示：\n• ");
                        detail.push_str(&res.warnings.join("\n• "));
                    }
                    let title = if partial { "Chrome 扩展同步有未完成项" } else { "Chrome 扩展同步完成" };
                    WorkerEvent::ActionFinished {
                        status: format!("{title}，已完成 {} 个 Profile。", res.target_profiles_synced),
                        alert: Some((title.to_string(), detail)),
                        trigger_refresh: true,
                        require_config_reload: false,
                        updated_cfg: None,
                        select_box: None,
                        clear_create_name: false,
                        sync_path_fields: false,
                    }
                }
                Err(e) => WorkerEvent::ActionFinished {
                    status: e.clone(),
                    alert: Some(("Chrome 扩展同步预检失败".to_string(), e)),
                    trigger_refresh: false,
                    require_config_reload: false,
                    updated_cfg: None,
                    select_box: None,
                    clear_create_name: false,
                    sync_path_fields: false,
                },
            };
            guard.send(ev);
        });
    }

    fn trigger_wake_target(&mut self, ctx: &egui::Context, target_id: String) {
        if self.is_config_locked() || self.reject_if_in_sandbox("唤起沙盒窗口") {
            return;
        }
        if self.last_reload_error.is_some() {
            self.status_text =
                "上次 Sandboxie 重载失败，请先点击右上角「重新同步并重载」成功后再唤起沙盒。"
                    .to_string();
            return;
        }
        let Some(box_name) = self.selected_box.clone() else {
            self.status_text = "请先在列表中选择一个沙盒。".to_string();
            return;
        };
        if self.login_occupies(&box_name) {
            self.status_text = format!("沙盒 [{box_name}] 正在被 Codex 登录占用，请先完成或取消登录。");
            return;
        }

        self.is_busy = true;
        self.busy_label = format!("正在唤起沙盒 [{box_name}] 的后台窗口...");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, false, "唤起沙盒窗口");
            let ev = match sandboxie::wake_target_in_box(&cfg, &box_name, &target_id) {
                Ok(msg) => {
                    thread::sleep(Duration::from_millis(250));
                    WorkerEvent::ActionFinished {
                        status: msg,
                        alert: None,
                        trigger_refresh: true,
                        require_config_reload: false,
                        updated_cfg: None,
                        select_box: None,
                        clear_create_name: false,
                        sync_path_fields: true,
                    }
                }
                Err(e) => WorkerEvent::ActionFinished {
                    status: e.clone(),
                    alert: Some(("唤起窗口失败".to_string(), e)),
                    trigger_refresh: true,
                    require_config_reload: false,
                    updated_cfg: None,
                    select_box: None,
                    clear_create_name: false,
                    sync_path_fields: false,
                },
            };
            guard.send(ev);
        });
    }

    fn trigger_stop_box(&mut self, ctx: &egui::Context, box_name: String) {
        if self.is_config_locked()
            || self.login_occupies(&box_name)
            || self.reject_if_in_sandbox("关闭沙盒进程")
        {
            return;
        }
        self.is_busy = true;
        self.busy_label = format!("正在关闭沙盒 [{box_name}] 内所有进程...");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, false, "关闭沙盒进程");
            let status = match sandboxie::stop_box_and_wait(&cfg, &box_name, 3500) {
                sandboxie::StopBoxOutcome::Stopped => {
                    format!("已关闭沙盒 [{box_name}] 内所有进程。")
                }
                sandboxie::StopBoxOutcome::StillRunning => {
                    format!("已向沙盒 [{box_name}] 发送终止信号，但仍有残留进程，请稍后刷新确认。")
                }
                sandboxie::StopBoxOutcome::ProbeFailed(err) => {
                    format!("关闭沙盒 [{box_name}] 时无法确认停止状态：{err}")
                }
            };
            guard.send(WorkerEvent::ActionFinished {
                status,
                alert: None,
                trigger_refresh: true,
                require_config_reload: false,
                updated_cfg: None,
                select_box: None,
                clear_create_name: false,
                sync_path_fields: true,
            });
        });
    }

    fn trigger_test_chrome_breakout(&mut self, ctx: &egui::Context, box_name: String) {
        if self.is_config_locked()
            || self.login_occupies(&box_name)
            || self.reject_if_in_sandbox("测试沙盒打开链接")
        {
            return;
        }
        self.is_busy = true;
        self.busy_label = format!("正在从沙盒 [{box_name}] 触发打开测试链接...");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, false, "测试沙盒打开链接");
            let ev = match sandboxie::test_box_chrome_breakout(
                &cfg,
                &box_name,
                "https://accounts.google.com",
            ) {
                Ok(()) => WorkerEvent::ActionFinished {
                    status: format!(
                        "已从沙盒 [{box_name}] 触发打开测试链接，请观察宿主机 Chrome 是否打开对应 Profile。"
                    ),
                    alert: None,
                    trigger_refresh: false,
                    require_config_reload: false,
                    updated_cfg: None,
                    select_box: None,
                    clear_create_name: false,
                    sync_path_fields: false,
                },
                Err(e) => WorkerEvent::ActionFinished {
                    status: e,
                    alert: None,
                    trigger_refresh: false,
                    require_config_reload: false,
                    updated_cfg: None,
                    select_box: None,
                    clear_create_name: false,
                    sync_path_fields: false,
                },
            };
            guard.send(ev);
        });
    }

    fn change_binding(&mut self, ctx: &egui::Context, name: String, change: BindingChange) {
        if self.is_config_locked() || self.login_occupies(&name) {
            return;
        }
        self.is_busy = true;
        let task = if matches!(change, BindingChange::CliWorkdir(_)) {
            "保存 CLI 启动目录"
        } else {
            "更新沙盒身份配置"
        };
        self.busy_label = format!("正在为沙盒 [{name}] {task}...");
        let cfg = self.cfg.clone();
        let path = self.cfg_path.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx, false, task);
            let reset = matches!(change, BindingChange::ResetGpt);
            let (status, alert, updated_cfg) = match apply_and_save_binding(&cfg, &path, &name, change) {
                Ok((next, msg)) => {
                    let alert = reset.then(|| ("GPT 登录态已重置".into(), msg.clone()));
                    (msg, alert, Some(Box::new(next)))
                }
                Err(e) => (e.clone(), Some((format!("{task}失败"), e)), None),
            };
            guard.send(WorkerEvent::ActionFinished {
                status,
                alert,
                trigger_refresh: true,
                require_config_reload: false,
                updated_cfg,
                select_box: None,
                clear_create_name: false,
                sync_path_fields: false,
            });
        });
    }

    fn trigger_apply_chrome_profile(
        &mut self,
        ctx: &egui::Context,
        box_name: String,
        profile: Option<String>,
    ) {
        if self.is_config_locked() || self.reject_if_in_sandbox("修改 Chrome Profile 绑定") {
            return;
        }
        if let Some(ref p) = profile
            && !sandboxie::is_valid_chrome_profile_dir(p)
        {
            self.modal = ModalState::Alert {
                title: "非法 Chrome Profile 名称".to_string(),
                message: format!("拒绝保存含非法字符的 Chrome Profile 目录名: {p}"),
            };
            return;
        }
        if !winapi::is_sbie_service_running() {
            self.modal = ModalState::ConfirmStartSbieSvc;
            return;
        }
        self.change_binding(ctx, box_name, BindingChange::Chrome(profile));
    }

    fn trigger_reset_box_auth(&mut self, ctx: &egui::Context, box_name: String) {
        if self.is_config_locked()
            || self.login_occupies(&box_name)
            || self.reject_if_in_sandbox("重置沙盒登录态")
        {
            return;
        }
        if self.last_reload_error.is_some() {
            self.status_text =
                "上次 Sandboxie 重载失败，请先点击右上角「重新同步并重载」成功后再重置登录态。"
                    .to_string();
            return;
        }
        if !winapi::is_sbie_service_running() {
            self.modal = ModalState::ConfirmStartSbieSvc;
            return;
        }
        self.is_busy = true;
        self.busy_label = format!("正在重置沙盒 [{box_name}] 登录态并写入凭据隔断标记...");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, false, "重置沙盒登录态");
            let ev = match sandboxie::reset_box_antigravity_auth_isolation(&cfg, &box_name) {
                Ok(msg) => WorkerEvent::ActionFinished {
                    status: msg.clone(),
                    alert: Some(("登录态已重置".to_string(), msg)),
                    trigger_refresh: true,
                    require_config_reload: false,
                    updated_cfg: None,
                    select_box: None,
                    clear_create_name: false,
                    sync_path_fields: true,
                },
                Err(e) => WorkerEvent::ActionFinished {
                    status: e.clone(),
                    alert: Some(("重置登录态失败".to_string(), e)),
                    trigger_refresh: true,
                    require_config_reload: false,
                    updated_cfg: None,
                    select_box: None,
                    clear_create_name: false,
                    sync_path_fields: false,
                },
            };
            guard.send(ev);
        });
    }

    fn trigger_reset_box_gpt_auth(&mut self, ctx: &egui::Context, box_name: String) {
        if self.is_config_locked() || self.reject_if_in_sandbox("重置 GPT / Codex 登录态") {
            return;
        }
        if self.last_reload_error.is_some() {
            self.status_text =
                "上次 Sandboxie 重载失败，请先点击右上角「重新同步并重载」成功后再重置登录态。"
                    .to_string();
            return;
        }
        if !winapi::is_sbie_service_running() {
            self.modal = ModalState::ConfirmStartSbieSvc;
            return;
        }
        self.change_binding(ctx, box_name, BindingChange::ResetGpt);
    }

    fn trigger_ensure_temp_codex_login_box(&mut self, ctx: &egui::Context) {
        if self.is_config_locked() || self.reject_if_in_sandbox("初始化临时登录沙盒") {
            return;
        }
        if !winapi::is_sbie_service_running() {
            self.modal = ModalState::ConfirmStartSbieSvc;
            return;
        }
        self.run_privileged_action(
            ctx,
            PrivilegedActionReq {
                action: "ensure-codex-login-box",
                box_name: None,
                new_name: None,
                border_color: None,
                delete_files: false,
                close_running: false,
            },
        );
    }

    fn trigger_start_vault_codex_login(&mut self, ctx: &egui::Context) {
        if self.is_config_locked() || self.reject_if_in_sandbox("登录新增 Codex 账号") {
            return;
        }
        if self.last_reload_error.is_some() {
            self.status_text =
                "上次 Sandboxie 重载失败，请先点击右上角「重新同步并重载」成功后再发起登录。"
                    .to_string();
            return;
        }
        if !winapi::is_sbie_service_running() {
            self.modal = ModalState::ConfirmStartSbieSvc;
            return;
        }
        if self.pending_vault_codex_login.is_some()
            || matches!(self.login_state, LoginState::Invalid(_))
        {
            self.status_text =
                "当前存在未完成的登录或无效恢复记录，请先处理顶部登录恢复栏。".to_string();
            return;
        }
        let browser = match &self.vault_login_browser {
            sandboxie::CodexLoginBrowser::TemporaryChrome => {
                sandboxie::CodexLoginBrowser::TemporaryChrome
            }
            sandboxie::CodexLoginBrowser::SystemDefault => {
                sandboxie::CodexLoginBrowser::SystemDefault
            }
            sandboxie::CodexLoginBrowser::ChromeProfile(_) => {
                let p = self.vault_login_chrome_prof_choice.trim().to_string();
                if p.is_empty() {
                    self.status_text = "请先选择要使用的 Chrome Profile。".to_string();
                    return;
                }
                sandboxie::CodexLoginBrowser::ChromeProfile(p)
            }
        };
        self.is_busy = true;
        self.busy_label = "正在独立临时沙盒中启动 Codex 登录...".to_string();
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, false, "登录新增 Codex 账号");
            let ev = match sandboxie::start_vault_codex_login(&cfg, browser) {
                Ok(session) => WorkerEvent::VaultCodexLoginStarted {
                    session: Box::new(session),
                },
                Err(e) => WorkerEvent::LoginStartFailed(e),
            };
            guard.send(ev);
        });
    }

    fn finish_login(&mut self, ctx: &egui::Context, import: bool) {
        let Some(pending) = self.pending_vault_codex_login.clone() else {
            return;
        };
        self.is_busy = true;
        let label = match &pending {
            sandboxie::PendingCodexLogin::Temporary(_) => "临时登录沙盒".to_string(),
            sandboxie::PendingCodexLogin::LegacyBorrowed(s) => format!("沙盒 [{}]", s.runner_box),
        };
        self.busy_label = format!("正在处理 {label} 的登录结果...");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx, false, "处理登录结果");
            let (message, restore_error, import_failed, updated_pending) = match pending {
                sandboxie::PendingCodexLogin::Temporary(session) => {
                    if import {
                        match sandboxie::finalize_temp_codex_login(&cfg, &session) {
                            Ok(res) => {
                                let mut msg = match res.imported_profile_id {
                                    Some(id) => format!("档案 [{id}] 已入库"),
                                    None => "登录结果已处理".to_string(),
                                };
                                if res.cleanup_error.is_none()
                                    && let Some(ref note) = res.deferred_browser_note
                                {
                                    msg.push_str(&format!("（{note}）"));
                                }
                                (
                                    msg,
                                    res.cleanup_error,
                                    false,
                                    res.updated_session
                                        .map(|s| Box::new(sandboxie::PendingCodexLogin::Temporary(s))),
                                )
                            }
                            Err(e) => (
                                format!("入库失败：{e}，可重新接管检测或取消清理"),
                                None,
                                true,
                                None,
                            ),
                        }
                    } else {
                        let error = sandboxie::cancel_temp_codex_login(&cfg, &session).err();
                        let updated = if error.is_some() {
                            let mut s = session;
                            s.phase = sandboxie::TempLoginPhase::CleanupPending;
                            Some(Box::new(sandboxie::PendingCodexLogin::Temporary(s)))
                        } else {
                            None
                        };
                        ("已停止等待".into(), error, false, updated)
                    }
                }
                sandboxie::PendingCodexLogin::LegacyBorrowed(session) => {
                    if import {
                        match sandboxie::finalize_vault_codex_login(&cfg, &session) {
                            Ok(result) => (
                                format!("档案 [{}] 已入库", result.imported.id),
                                result.restore_error,
                                false,
                                None,
                            ),
                            Err(e) => {
                                (format!("入库失败：{e}，可重新接管检测或还原"), None, true, None)
                            }
                        }
                    } else {
                        let error =
                            sandboxie::restore_codex_login_runner_box(&cfg, &session).err();
                        ("已停止等待".into(), error, false, None)
                    }
                }
            };
            let message = if !import_failed && restore_error.is_none() {
                format!("{message}，{label} 已清理/还原。")
            } else {
                message
            };
            guard.send(WorkerEvent::LoginFinished {
                message,
                restore_error,
                import_failed,
                updated_pending,
            });
        });
    }

    fn login_banner(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        if let LoginState::Invalid(e) = &self.login_state {
            let err_msg = e.clone();
            ui.add_enabled_ui(!self.is_config_locked() && !self.in_sandbox, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(ERROR_TEXT, format!("登录恢复失败：{err_msg}"));
                    if ui_btn(ui, "清理无效记录", BtnVariant::DangerSubtle).clicked() {
                        match sandboxie::clear_invalid_pending_login(&self.cfg) {
                            Ok(kept_backup) => {
                                self.login_state = LoginState::Waiting;
                                self.status_text = if kept_backup {
                                    "已清理损坏的恢复记录（已保留原 pending_login.bak 备份文件）。".into()
                                } else {
                                    "已清理损坏的 Codex 登录恢复记录。".into()
                                };
                            }
                            Err(clear_err) => {
                                self.status_text = clear_err.clone();
                                self.modal = ModalState::Alert {
                                    title: "清理登录恢复记录失败".into(),
                                    message: clear_err,
                                };
                            }
                        }
                    }
                });
            });
            return;
        }
        let Some(pending) = self.pending_vault_codex_login.clone() else {
            return;
        };
        let (is_temp, cleanup_only, cleanup_imported, name) = match &pending {
            sandboxie::PendingCodexLogin::Temporary(s) => (
                true,
                matches!(
                    s.phase,
                    sandboxie::TempLoginPhase::Imported | sandboxie::TempLoginPhase::CleanupPending
                ),
                s.imported_profile_id.is_some(),
                "临时登录沙盒".to_string(),
            ),
            sandboxie::PendingCodexLogin::LegacyBorrowed(s) => {
                (false, false, false, s.runner_box.clone())
            }
        };
        ui.add_enabled_ui(!self.is_config_locked() && !self.in_sandbox, |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut finish_import = None;
                let cancel = match &self.login_state {
                    LoginState::Interrupted => {
                        if cleanup_only {
                            let label = if cleanup_imported {
                                format!("[{name}] 档案已入库，仍有临时目录待清理")
                            } else {
                                format!("[{name}] 登录已取消，仍有临时目录待清理")
                            };
                            ui.colored_label(ERROR_TEXT, label);
                            finish_import = Some(true);
                            "重试清理"
                        } else {
                            ui.colored_label(ERROR_TEXT, format!("[{name}] 存在未完成的 Codex 登录"));
                            if ui_btn(ui, "重新接管检测", BtnVariant::Secondary).clicked() {
                                self.wait_since = sandboxie::login_timestamp();
                                self.login_state = LoginState::Waiting;
                            }
                            if is_temp { "取消并清理" } else { "尝试恢复并清理" }
                        }
                    }
                    LoginState::RestoreFailed(e) => {
                        ui.colored_label(ERROR_TEXT, format!("[{name}] {e}"));
                        if ui_btn(ui, "强制清理恢复记录", BtnVariant::DangerSubtle)
                            .on_hover_text("仅清理本地恢复记录以解除占用锁（绝不删除 pending_login.bak 备份）")
                            .clicked()
                        {
                            match sandboxie::clear_invalid_pending_login(&self.cfg) {
                                Ok(kept_backup) => {
                                    self.pending_vault_codex_login = None;
                                    self.opened_oauth_session_id = None;
                                    self.active_oauth_url = None;
                                    self.login_state = LoginState::Waiting;
                                    self.status_text = if kept_backup {
                                        format!("已清理 [{name}] 的恢复记录（已保留原 pending_login.bak 备份）。")
                                    } else {
                                        format!("已清理 [{name}] 的恢复记录并解除占用。")
                                    };
                                }
                                Err(clear_err) => {
                                    self.status_text = clear_err.clone();
                                    self.modal = ModalState::Alert {
                                        title: "清理登录恢复记录失败".into(),
                                        message: clear_err,
                                    };
                                }
                            }
                            return;
                        }
                        if cleanup_only {
                            finish_import = Some(true);
                            "重试清理"
                        } else if is_temp {
                            "重试清理"
                        } else {
                            "重试还原"
                        }
                    }
                    LoginState::Waiting => {
                        let now = sandboxie::login_timestamp();
                        if now.saturating_sub(self.wait_since) >= 600 {
                            ui.colored_label(ERROR_TEXT, format!("[{name}] 登录等待超时（10 分钟）"));
                            if ui_btn(ui, "继续等待", BtnVariant::Secondary).clicked() {
                                self.wait_since = now;
                            }
                        } else {
                            ui.spinner();
                            ui.label(format!("[{name}] 正在等待 Codex 登录授权"));
                        }
                        if is_temp
                            && let Some(url) = self.active_oauth_url.clone()
                            && let sandboxie::PendingCodexLogin::Temporary(ref s) = pending
                        {
                            if ui_btn(ui, "重新打开授权页", BtnVariant::Secondary).clicked() {
                                if let Err(e) = sandboxie::launch_temp_login_browser(
                                    &self.cfg,
                                    &s.session_id,
                                    &s.browser,
                                    &url,
                                ) {
                                    self.status_text = format!("重新打开授权页失败：{e}");
                                }
                            }
                            if ui_btn(ui, "复制授权链接", BtnVariant::Secondary).clicked() {
                                ctx.copy_text(url);
                                self.status_text = "已复制授权链接到剪贴板。".to_string();
                            }
                        }
                        if is_temp { "取消并清理" } else { "取消并还原" }
                    }
                    LoginState::Invalid(_) => return,
                };
                if ui_btn(ui, cancel, BtnVariant::Secondary).clicked() {
                    self.finish_login(ctx, finish_import.unwrap_or(false));
                }
            });
        });
    }

    fn trigger_apply_codex_profile(
        &mut self,
        ctx: &egui::Context,
        box_name: String,
        binding: Option<String>,
    ) {
        if self.is_config_locked() || self.reject_if_in_sandbox("切换沙盒 Codex 认证档案") {
            return;
        }
        if let Some(ref b) = binding
            && !sandboxie::is_valid_codex_auth_binding(b)
        {
            self.modal = ModalState::Alert {
                title: "非法 Codex 认证档案名".to_string(),
                message: format!("拒绝保存非法 Codex 认证绑定值: {b}"),
            };
            return;
        }
        self.change_binding(ctx, box_name, BindingChange::Codex(binding));
    }

    fn trigger_apply_codex_profile_to_host(
        &mut self,
        ctx: &egui::Context,
        profile_id: String,
    ) {
        if self.is_config_locked() || self.reject_if_in_sandbox("切换宿主机 Codex 认证档案") {
            return;
        }
        if let Some(ref err) = self.cfg.load_error {
            self.modal = ModalState::Alert {
                title: "配置损坏保护".to_string(),
                message: err.clone(),
            };
            return;
        }
        let trimmed = profile_id.trim().to_string();
        if !sandboxie::is_valid_codex_profile_id(&trimmed) {
            self.modal = ModalState::Alert {
                title: "请选择有效的 Codex 认证档案".to_string(),
                message: "请先在 Codex 认证档案库中选择或导入一个有效档案。".to_string(),
            };
            return;
        }
        let display_name = self.cfg.get_codex_profile_display_name(&trimmed).to_string();
        self.is_busy = true;
        self.busy_label = format!("正在将宿主机 Codex 认证切换为档案 [{display_name}]...");
        let mut cfg = self.cfg.clone();
        let cfg_path = self.cfg_path.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, false, "切换宿主机 Codex 认证");
            let ev = match sandboxie::apply_codex_auth_profile_to_host(&cfg, &trimmed) {
                Ok((msg, _bak_id)) => {
                    cfg.host_codex_auth_profile = Some(trimmed);
                    let save_err = cfg.save(&cfg_path).err();
                    let (final_msg, alert, updated_cfg) = if let Some(se) = save_err {
                        let warn = format!(
                            "{msg}（注意：保存宿主机绑定记录到 config.json 失败：{se}）"
                        );
                        (
                            warn.clone(),
                            Some(("宿主机认证已切换但保存记录失败".to_string(), warn)),
                            None,
                        )
                    } else {
                        (msg, None, Some(Box::new(cfg)))
                    };
                    WorkerEvent::ActionFinished {
                        status: final_msg,
                        alert,
                        trigger_refresh: true,
                        require_config_reload: false,
                        updated_cfg,
                        select_box: None,
                        clear_create_name: false,
                        sync_path_fields: true,
                    }
                }
                Err(e) => WorkerEvent::ActionFinished {
                    status: e.clone(),
                    alert: Some(("切换宿主机 Codex 认证失败".to_string(), e)),
                    trigger_refresh: false,
                    require_config_reload: false,
                    updated_cfg: None,
                    select_box: None,
                    clear_create_name: false,
                    sync_path_fields: false,
                },
            };
            guard.send(ev);
        });
    }

    fn trigger_import_codex_profile(
        &mut self,
        ctx: &egui::Context,
        profile_id: String,
        source: CodexImportSource,
    ) {
        if self.is_config_locked() || self.reject_if_in_sandbox("导入 Codex 认证档案") {
            return;
        }
        if let CodexImportSource::Box(ref box_name) = source
            && self.login_occupies(box_name)
        {
            self.status_text = format!("沙盒 [{box_name}] 正在被 Codex 登录占用，请先完成或取消登录。");
            return;
        }
        let trimmed = profile_id.trim().to_string();
        if !trimmed.is_empty() && !sandboxie::is_valid_codex_profile_id(&trimmed) {
            self.modal = ModalState::Alert {
                title: "档案名格式提示".to_string(),
                message: "档案名仅支持 1-48 位英文字母、数字、下划线或短横线（留空将根据账号自动命名）。".to_string(),
            };
            return;
        }
        self.is_busy = true;
        self.busy_label = if trimmed.is_empty() {
            "正在导入 Codex 认证档案并自动命名...".to_string()
        } else {
            format!("正在导入 Codex 认证档案 [{trimmed}]...")
        };
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();
        self.new_codex_profile_id.clear();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, false, "导入 Codex 认证档案");
            let res = match source {
                CodexImportSource::Host => {
                    sandboxie::import_codex_auth_profile_from_host(&cfg, &trimmed)
                }
                CodexImportSource::File(ref p) => {
                    sandboxie::import_codex_auth_profile_from_file(&cfg, &trimmed, p)
                }
                CodexImportSource::Box(ref box_name) => {
                    sandboxie::import_codex_auth_profile_from_box(&cfg, box_name, &trimmed)
                }
            };
            let ev = match res {
                Ok(info) => WorkerEvent::ActionFinished {
                    status: format!(
                        "已保存 Codex 认证档案 [{}] ({})，现在可在任意沙盒或宿主机中自由组合启用。",
                        info.id, info.account_display
                    ),
                    alert: None,
                    trigger_refresh: true,
                    require_config_reload: false,
                    updated_cfg: None,
                    select_box: None,
                    clear_create_name: false,
                    sync_path_fields: true,
                },
                Err(e) => WorkerEvent::ActionFinished {
                    status: e.clone(),
                    alert: Some(("导入 Codex 认证档案失败".to_string(), e)),
                    trigger_refresh: false,
                    require_config_reload: false,
                    updated_cfg: None,
                    select_box: None,
                    clear_create_name: false,
                    sync_path_fields: false,
                },
            };
            guard.send(ev);
        });
    }

    fn trigger_delete_codex_profile(&mut self, ctx: &egui::Context, profile_id: String) {
        if self.is_config_locked()
            || self.pending_vault_codex_login.is_some()
            || self.reject_if_in_sandbox("删除 Codex 认证档案")
        {
            return;
        }
        if let Some(ref err) = self.cfg.load_error {
            self.modal = ModalState::Alert {
                title: "配置损坏保护".to_string(),
                message: err.clone(),
            };
            return;
        }
        if let Err(e) = sandboxie::delete_codex_auth_profile(&self.cfg, &profile_id) {
            self.status_text = e.clone();
            self.modal = ModalState::Alert {
                title: "删除 Codex 认证档案失败".to_string(),
                message: e,
            };
            return;
        }
        let display_name = self
            .cfg
            .get_codex_profile_display_name(&profile_id)
            .to_string();
        if self.edit_codex_profile_id.eq_ignore_ascii_case(&profile_id) {
            self.edit_codex_profile_id.clear();
            self.edit_codex_profile_name.clear();
        }
        let mut updated = self.cfg.clone();
        updated.remove_codex_auth_profile_refs(&profile_id);
        if let Err(e) = updated.save(&self.cfg_path) {
            self.status_text = format!(
                "已删除档案 [{display_name}]，但更新 config.json 绑定引用失败：{e}"
            );
            self.modal = ModalState::Alert {
                title: "清理档案引用失败".to_string(),
                message: self.status_text.clone(),
            };
        } else {
            self.cfg = updated;
            self.bump_config_epoch();
            self.status_text = format!(
                "已删除 Codex 认证档案 [{display_name}]（已自动解除指向该档案的沙盒/宿主机绑定引用）。"
            );
        }
        self.spawn_refresh(ctx, true);
    }

    fn validate_edit_codex_profile_name(
        &self,
        profile_id: &str,
        raw: &str,
    ) -> Result<String, String> {
        let valid = crate::config::validate_codex_profile_display_name(raw)?;
        let cand_key = valid.to_lowercase();
        let conflict = self.codex_auth_profiles.iter().any(|other| {
            !other.id.eq_ignore_ascii_case(profile_id)
                && (other.display_name(&self.cfg).to_lowercase() == cand_key
                    || other.id.to_lowercase() == cand_key)
        });
        if conflict {
            return Err("账号名称与已有账号重复".to_string());
        }
        Ok(valid)
    }

    fn save_codex_profile_display_name(
        &mut self,
        ctx: &egui::Context,
        profile_id: &str,
        new_name: Option<&str>,
    ) -> bool {
        if self.cfg.load_error.is_some() {
            self.status_text = "配置处于损坏保护状态，无法修改账号名称。".to_string();
            return false;
        }
        let Some(canonical_id) = self
            .codex_auth_profiles
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(profile_id))
            .map(|p| p.id.clone())
        else {
            self.edit_codex_profile_id.clear();
            self.edit_codex_profile_name.clear();
            self.status_text = format!("找不到 Codex 认证档案 [{profile_id}]。");
            return false;
        };
        let validated = match new_name {
            Some(raw) => match self.validate_edit_codex_profile_name(&canonical_id, raw) {
                Ok(valid) => Some(valid),
                Err(err) => {
                    self.status_text = err;
                    return false;
                }
            },
            None => None,
        };
        let target_display = validated
            .as_deref()
            .unwrap_or(canonical_id.as_str())
            .to_string();
        let ok_msg = if validated.as_deref().is_some_and(|v| v != canonical_id) {
            format!("已更新账号名称为 [{target_display}]（邮箱信息来自导入档案，未变更）。")
        } else {
            format!("已恢复账号默认名称 [{canonical_id}]。")
        };
        let pid = canonical_id.clone();
        let saved = self.mutate_and_save_cfg(
            ctx,
            move |c| c.set_codex_profile_display_name(&pid, validated.as_deref()),
            ok_msg,
            Some(false),
        );
        if saved {
            for item in &mut self.quotas.items {
                if let AccountTarget::CodexProfile(ref id) = item.target
                    && id.eq_ignore_ascii_case(&canonical_id)
                {
                    item.title = format!("档案 · {target_display}");
                }
            }
            self.edit_codex_profile_id.clear();
            self.edit_codex_profile_name.clear();
        }
        saved
    }
}

fn collect_resolved_target_exes(cfg: &AppConfig) -> HashMap<String, Option<PathBuf>> {
    let mut map = HashMap::new();
    for preset in BUILTIN_PRESETS {
        for t in preset.targets {
            map.insert(t.id.to_string(), cfg.resolve_target_exe(t.id));
        }
    }
    map
}

fn format_sync_feedback(
    r: &sandboxie::SyncResult,
    action_label: &str,
) -> (String, Option<(String, String)>) {
    let mut notes: Vec<String> = Vec::new();
    let mut alert_title: Option<&str> = None;

    if let Some(ref re) = r.reload_error {
        alert_title = Some("部分完成：Sandboxie 重载失败");
        notes.push(format!(
            "• Sandboxie.ini 已写入，但执行 Start.exe /reload 失败：{re}（请手动重载配置）"
        ));
    }

    if !r.backfill_failures.is_empty() {
        if alert_title.is_none() {
            alert_title = Some("部分完成：隔离区回补存在失败项");
        }
        let preview: Vec<String> = r
            .backfill_failures
            .iter()
            .take(6)
            .map(|f| format!("[{}] {} ({})", f.box_name, f.rel_path, f.error))
            .collect();
        let more = if r.backfill_failures.len() > 6 {
            format!("\n  ... 共 {} 项失败", r.backfill_failures.len())
        } else {
            String::new()
        };
        let q_dir = r.backfill_failures[0].quarantine_root.display().to_string();
        notes.push(format!(
            "• 以下 {} 项隔离区回补或安全校验失败（原文件仍保留在 {}）：\n  {}{}",
            r.backfill_failures.len(),
            q_dir,
            preview.join("\n  "),
            more
        ));
    }

    if !r.locked_boxes.is_empty() {
        if alert_title.is_none() {
            alert_title = Some("部分影子目录被占用或状态未知");
        }
        notes.push(format!(
            "• 以下沙盒仍在运行或探测状态未知，未清理影子目录：{}",
            r.locked_boxes.join(", ")
        ));
    }

    if !r.quarantined_conflicts.is_empty() {
        if alert_title.is_none() {
            alert_title = Some("影子文件已移入隔离区（未覆盖宿主机）");
        }
        let preview: Vec<String> = r
            .quarantined_conflicts
            .iter()
            .take(8)
            .map(|c| format!("[{}] {}", c.box_name, c.rel_path))
            .collect();
        let more = if r.quarantined_conflicts.len() > 8 {
            format!("\n  ... 共 {} 项冲突", r.quarantined_conflicts.len())
        } else {
            String::new()
        };
        let q_dir = r.quarantined_conflicts[0]
            .quarantine_root
            .display()
            .to_string();
        notes.push(format!(
            "• 以下 {} 个文件因宿主机已存在而未覆盖，已保留在隔离区 ({})：\n  {}{}",
            r.quarantined_conflicts.len(),
            q_dir,
            preview.join("\n  "),
            more
        ));
    }

    let alert = alert_title.map(|t| (t.to_string(), notes.join("\n\n")));

    let bak_note = r
        .backup_path
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| format!("，已备份 {}", n.to_string_lossy()))
        .unwrap_or_default();

    let partial_issues = r.reload_error.is_some()
        || !r.backfill_failures.is_empty()
        || !r.locked_boxes.is_empty();
    let status = if partial_issues {
        let mut parts = Vec::new();
        if r.reload_error.is_some() {
            parts.push("服务重载失败".to_string());
        }
        if !r.backfill_failures.is_empty() {
            parts.push(format!("回补失败 {} 项", r.backfill_failures.len()));
        }
        if !r.locked_boxes.is_empty() {
            parts.push(format!("未清理影子 [{}]", r.locked_boxes.join(", ")));
        }
        format!(
            "{action_label}部分完成（{}）：INI 已保存 {} 个沙盒（补回 {}，冲突 {}{bak_note}）。",
            parts.join("；"),
            r.box_count,
            r.rescued_files,
            r.quarantined_conflicts.len()
        )
    } else {
        format!(
            "{action_label}完成：共 {} 个托管沙盒已同步重载（补回 {} 个缺失文件，隔离 {} 个冲突文件{bak_note}）。",
            r.box_count,
            r.rescued_files,
            r.quarantined_conflicts.len()
        )
    };
    (status, alert)
}

const EXIT_BLOCKED_MSG: &str =
    "AgentBox 正在执行任务或等待配置同步，请在任务完成后重新退出。";
const EXIT_BLOCKED_DEPLOYMENT_UNKNOWN_MSG: &str =
    "更新部署结果尚未确认，请先在“更新”页面完成核验后再退出。";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseDecision {
    Exit,
    HideToTray,
    RejectAndShow,
}

fn decide_close(
    exit_blocked: bool,
    allow_quit: bool,
    tray_ready: bool,
    close_to_tray: bool,
) -> CloseDecision {
    if exit_blocked {
        CloseDecision::RejectAndShow
    } else if allow_quit {
        CloseDecision::Exit
    } else if tray_ready && close_to_tray {
        CloseDecision::HideToTray
    } else {
        CloseDecision::Exit
    }
}

fn should_start_minimized_now(
    pending: bool,
    tray_ready: bool,
    has_blocking_notice: bool,
    show_requested: bool,
    allow_quit: bool,
    close_requested: bool,
) -> bool {
    pending
        && tray_ready
        && !has_blocking_notice
        && !show_requested
        && !allow_quit
        && !close_requested
}

impl BoxManagerApp {
    fn exit_blocked(&self) -> bool {
        self.is_config_locked()
    }

    fn exit_blocked_message(&self) -> &'static str {
        if self.updates.phase == UpdatePhase::DeploymentUnknown {
            EXIT_BLOCKED_DEPLOYMENT_UNKNOWN_MSG
        } else {
            EXIT_BLOCKED_MSG
        }
    }

    fn active_login_keep_visible_message(&self) -> Option<&'static str> {
        self.pending_vault_codex_login.as_ref()?;
        Some(if matches!(self.login_state, LoginState::Waiting) {
            "当前正在等待登录完成，已保持主窗口可见以便继续轮询授权状态。"
        } else {
            "当前有待处理的登录恢复流程，已保持主窗口可见。"
        })
    }

    fn has_blocking_notice(&self) -> bool {
        self.cfg.load_error.is_some()
            || self.tray_error.is_some()
            || self.ini_read_error.is_some()
            || self.last_reload_error.is_some()
            || self.updates.phase == UpdatePhase::DeploymentUnknown
            || self.pending_vault_codex_login.is_some()
            || !matches!(self.login_state, LoginState::Waiting)
            || !matches!(self.modal, ModalState::None)
    }

    fn show_lifecycle_notice(&mut self, title: &str, message: &str) {
        self.status_text = message.to_string();
        if matches!(self.modal, ModalState::None) {
            self.modal = ModalState::Alert {
                title: title.to_string(),
                message: message.to_string(),
            };
        }
    }

    fn restore_main_window(&mut self, ctx: &egui::Context) {
        if let Some(tray) = self.tray.as_ref()
            && let Err(e) = tray.show_main_window()
        {
            self.show_lifecycle_notice("恢复主窗口失败", &format!("恢复主窗口失败：{e}"));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    }

    fn process_lifecycle(&mut self, ctx: &egui::Context) -> bool {
        let tray_frame = if let Some(tray) = self.tray.as_mut() {
            tray.poll()
        } else {
            crate::tray::TrayFrame::default()
        };

        let tray_ready = !self.in_sandbox && self.tray.is_some() && tray_frame.ready;
        let mut tray_failed_this_frame = false;
        if let Some(err) = tray_frame.error {
            tray_failed_this_frame = true;
            self.start_minimized_pending = false;
            if !tray_ready {
                self.tray_error = Some(err.clone());
                self.show_lifecycle_notice(
                    "系统托盘异常",
                    &format!("系统托盘不可用，关闭窗口将直接退出：{err}"),
                );
            } else {
                self.show_lifecycle_notice("系统托盘异常", &format!("系统托盘操作失败：{err}"));
            }
        } else if tray_ready && self.tray_error.is_some() {
            self.tray_error = None;
        }

        // Refresh Windows autostart state only when regaining focus (never every frame).
        let focused = ctx.input(|i| i.focused);
        if !self.in_sandbox && !self.window_focused_prev && focused {
            self.autostart_state = winapi::query_autostart();
        }
        self.window_focused_prev = focused;

        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested {
            match decide_close(
                self.exit_blocked(),
                tray_frame.allow_quit,
                tray_ready,
                self.cfg.close_to_tray,
            ) {
                CloseDecision::RejectAndShow => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    if let Some(tray) = self.tray.as_mut() {
                        tray.reject_quit();
                    }
                    self.start_minimized_pending = false;
                    self.restore_main_window(ctx);
                    let msg = self.exit_blocked_message().to_string();
                    self.show_lifecycle_notice("暂无法退出", &msg);
                    return false;
                }
                CloseDecision::Exit if !tray_frame.allow_quit && tray_failed_this_frame => {
                    // Same-frame tray failure recovery takes precedence over ordinary close.
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.start_minimized_pending = false;
                    self.restore_main_window(ctx);
                    return false;
                }
                CloseDecision::Exit => {
                    self.start_minimized_pending = false;
                    return true;
                }
                CloseDecision::HideToTray => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    self.start_minimized_pending = false;
                    if tray_failed_this_frame
                        || self.tray_error.is_some()
                        || tray_frame.show_requested
                    {
                        self.restore_main_window(ctx);
                    } else if let Some(msg) = self.active_login_keep_visible_message() {
                        self.restore_main_window(ctx);
                        self.status_text = msg.to_string();
                    } else {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                    }
                    return false;
                }
            }
        }

        if tray_failed_this_frame && !tray_ready {
            self.restore_main_window(ctx);
        }

        if tray_frame.show_requested {
            self.start_minimized_pending = false;
            self.restore_main_window(ctx);
            return false;
        }

        if self.start_minimized_pending {
            self.start_minimized_pending = false;
            if should_start_minimized_now(
                true,
                tray_ready,
                self.has_blocking_notice() || self.exit_blocked(),
                tray_frame.show_requested,
                tray_frame.allow_quit,
                close_requested,
            ) {
                if let Some(tray) = self.tray.as_ref() {
                    match tray.prepare_start_minimized() {
                        Ok(()) => {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                            return false;
                        }
                        Err(e) => {
                            self.show_lifecycle_notice(
                                "启动最小化失败",
                                &format!("无法启动隐藏到托盘，已保持主窗口可见：{e}"),
                            );
                            self.restore_main_window(ctx);
                        }
                    }
                }
            } else if !tray_ready {
                self.restore_main_window(ctx);
            }
        }

        if tray_frame.hide_requested {
            if self.exit_blocked() {
                self.restore_main_window(ctx);
                let msg = self.exit_blocked_message().to_string();
                self.show_lifecycle_notice("暂无法隐藏", &msg);
            } else if tray_failed_this_frame || self.tray_error.is_some() {
                self.restore_main_window(ctx);
            } else if let Some(msg) = self.active_login_keep_visible_message() {
                self.restore_main_window(ctx);
                self.status_text = msg.to_string();
            } else if tray_ready {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else {
                self.restore_main_window(ctx);
            }
        }

        false
    }

    fn apply_autostart(&mut self, enabled: bool) {
        #[cfg(test)]
        if let Some(setter) = self.autostart_setter_override.clone() {
            self.apply_autostart_with(enabled, |e| setter(e), winapi::query_autostart);
            return;
        }
        self.apply_autostart_with(enabled, winapi::set_autostart, winapi::query_autostart);
    }

    fn apply_autostart_with(
        &mut self,
        enabled: bool,
        setter: impl FnOnce(bool) -> Result<winapi::AutostartState, String>,
        querier: impl FnOnce() -> Result<winapi::AutostartState, String>,
    ) {
        if self.in_sandbox {
            self.status_text = "沙盒内禁止访问宿主机开机自启设置。".to_string();
            return;
        }
        if self.is_config_locked() || self.cfg.load_error.is_some() {
            self.status_text = "当前状态不允许修改开机自启设置。".to_string();
            return;
        }
        match setter(enabled) {
            Ok(next) => {
                let msg = match &next {
                    winapi::AutostartState::Enabled => "已开启开机自启。".to_string(),
                    winapi::AutostartState::Disabled => "已关闭开机自启。".to_string(),
                    winapi::AutostartState::DisabledByWindows => {
                        "未生效，Windows 已禁用，请在任务管理器 → 启动应用中启用 AgentBox。"
                            .to_string()
                    }
                    winapi::AutostartState::DifferentExecutable { .. } => {
                        "检测到其他 AgentBox 启动命令，未自动覆盖。".to_string()
                    }
                    winapi::AutostartState::UnknownApproval => {
                        "无法确认 Windows 启动项批准状态。".to_string()
                    }
                };
                self.autostart_state = Ok(next);
                self.status_text = msg;
            }
            Err(e) => {
                if let Ok(actual) = querier() {
                    self.autostart_state = Ok(actual);
                } else {
                    self.autostart_state = Err(e.clone());
                }
                let msg = format!("无法修改开机自启设置：{e}");
                self.show_lifecycle_notice("开机自启设置失败", &msg);
            }
        }
    }
}

impl eframe::App for BoxManagerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_worker_events(ctx);
        self.drain_update_events(ctx);
        self.drain_quota_events();

        if self.process_lifecycle(ctx) {
            return;
        }

        if self.poll_due() {
            self.spawn_running_poll(ctx);
        }

        if self.is_busy || self.refresh_in_flight {
            ctx.request_repaint_after(Duration::from_millis(200));
        } else {
            let interval = Duration::from_millis(1500);
            let elapsed = self.last_poll_at.elapsed();
            ctx.request_repaint_after(if elapsed < interval {
                interval - elapsed
            } else {
                interval
            });
        }

        self.render(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(mut tray) = self.tray.take() {
            tray.shutdown();
        }
    }
}

impl BoxManagerApp {
    fn render(&mut self, ctx: &egui::Context) {
        let footer = egui::TopBottomPanel::bottom("footer")
            .frame(
                egui::Frame::NONE
                    .fill(BG_SURFACE)
                    .inner_margin(egui::Margin::symmetric(16, 8)),
            )
            .show(ctx, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.is_admin {
                        pill_badge(ui, "管理员权限 · 沙盒进程将继承权限，建议普通运行", WARNING);
                    } else if self.in_sandbox {
                        pill_badge(ui, "沙盒内 · 受限", WARNING);
                    } else {
                        pill_badge(ui, "普通权限", NEUTRAL);
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let status = if self.is_busy {
                            ui.spinner();
                            &self.busy_label
                        } else {
                            &self.status_text
                        };
                        ui.add(egui::Label::new(status).truncate())
                            .on_hover_text(status);
                    });
                });
            });
        let divider = Stroke::new(1.0, BORDER_SUBTLE);
        let rect = footer.response.rect;
        ctx.layer_painter(footer.response.layer_id).hline(
            rect.x_range(),
            rect.top() + 0.5,
            divider,
        );

        let header = egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::NONE
                    .fill(BG_SURFACE)
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.set_row_height(38.0);
                    ui.heading("AgentBox");
                    ui.add_space(14.0);
                    segments(
                        ui,
                        &mut self.active_tab,
                        &[
                            (ActiveTab::Launch, "工作台"),
                            (ActiveTab::AuthCenter, "账号"),
                            (ActiveTab::Quotas, "额度"),
                            (ActiveTab::Updates, "更新"),
                            (ActiveTab::ManageBoxes, "管理"),
                        ],
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let issues: usize =
                            self.sandboxes.iter().map(SandboxInfo::issue_count).sum();
                        let (label, variant) = if self.last_reload_error.is_some() {
                            ("重新同步并重载".into(), BtnVariant::Warning)
                        } else if issues > 0 {
                            (format!("同步配置 ({issues})"), BtnVariant::Warning)
                        } else {
                            ("同步配置".into(), BtnVariant::Secondary)
                        };
                        if ui_btn_enabled(ui, &label, variant, self.can_manage_boxes())
                            .on_hover_text("同步托管沙盒规则，迁出旧影子并重载 Sandboxie")
                            .clicked()
                        {
                            self.trigger_sync_all(ctx);
                        }
                        if ui_btn_enabled(ui, "刷新", BtnVariant::Secondary, !self.is_busy)
                            .clicked()
                        {
                            if !self.in_sandbox {
                                self.autostart_state = winapi::query_autostart();
                            }
                            self.spawn_refresh(ctx, true);
                        }
                    });
                });
                if self.in_sandbox {
                    warning_banner(
                        ui,
                        ERROR,
                        "当前在沙盒内运行，无法修改宿主机配置或认证档案。请从宿主机打开 AgentBox。",
                    );
                }
                self.login_banner(ctx, ui);
                if let Some(e) = &self.ini_read_error {
                    warning_banner(ui, ERROR, &format!("Sandboxie.ini 读取失败：{e}"));
                }
                if let Some(e) = &self.last_reload_error {
                    warning_banner(ui, WARNING, &format!("上次重载失败：{e}"));
                }
                if let Some(err) = &self.tray_error {
                    warning_banner(
                        ui,
                        WARNING,
                        &format!("系统托盘不可用，关闭窗口将直接退出：{err}"),
                    );
                }
                if self.updates.phase == UpdatePhase::DeploymentUnknown {
                    let target_name = self.updates.current_name();
                    ui.horizontal_wrapped(|ui| {
                        warning_banner(
                            ui,
                            WARNING,
                            &format!(
                                "{target_name} 部署结果未知，配置写入与启动已锁定。请前往「更新」页重新核验本地状态以解除写入锁。"
                            ),
                        );
                        if self.active_tab != ActiveTab::Updates
                            && ui_btn_compact(ui, "前往「更新」页核验", BtnVariant::Warning, true)
                                .clicked()
                        {
                            self.active_tab = ActiveTab::Updates;
                        }
                    });
                }
                if let Some(err) = &self.cfg.load_error {
                    warning_banner(ui, ERROR, err);
                    if ui_btn_enabled(
                        ui,
                        "重置为默认配置",
                        BtnVariant::Danger,
                        !self.in_sandbox
                            && !self.is_config_locked()
                            && self.pending_vault_codex_login.is_none(),
                    )
                    .clicked()
                    {
                        self.modal = ModalState::ConfirmResetCorruptConfig;
                    }
                }
            });
        let rect = header.response.rect;
        ctx.layer_painter(header.response.layer_id).hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            divider,
        );

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(BG_BASE)
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ctx, |ui| match self.active_tab {
                ActiveTab::Launch => self.ui_tab_launch(ctx, ui),
                ActiveTab::AuthCenter => self.ui_tab_auth_center(ctx, ui),
                ActiveTab::Quotas => self.ui_tab_quotas(ctx, ui),
                ActiveTab::Updates => self.ui_tab_updates(ctx, ui),
                ActiveTab::ManageBoxes => self.ui_tab_manage(ctx, ui),
            });
        self.ui_modals(ctx);
    }

    fn can_manage_boxes(&self) -> bool {
        !self.in_sandbox
            && !self.is_config_locked()
            && self.cfg.load_error.is_none()
            && self.ini_read_error.is_none()
            && self.pending_vault_codex_login.is_none()
    }

    fn box_status(&self, info: &SandboxInfo, compact: bool) -> (String, Tint) {
        let (status, tint) = if self.login_occupies(&info.name) {
            ("登录占用中".into(), WARNING)
        } else if info.probe_error.is_some() {
            ("状态未知".into(), ERROR)
        } else if info.issue_count() > 0 || self.last_reload_error.is_some() {
            ("待同步".into(), WARNING)
        } else if info.running_pids > 0 {
            let label = if compact {
                "运行中".into()
            } else {
                format!("运行中 · {}", info.running_pids)
            };
            (label, RUNNING)
        } else {
            ("已停止".into(), NEUTRAL)
        };
        if info.account_warning.is_some() {
            (format!("! {status}"), ERROR)
        } else {
            (status, tint)
        }
    }

    fn ui_tab_launch(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        if self.sandboxes.is_empty() {
            if self.ini_read_error.is_some()
                || self.last_reload_error.is_some()
                || self.cfg.load_error.is_some()
            {
                return; // Each error has its own global banner.
            }
            if self.refresh_in_flight || self.pending_config_reload {
                ui.label("正在读取托管沙盒列表…");
            } else if self
                .cfg
                .managed_boxes
                .as_ref()
                .is_some_and(|v| !v.is_empty())
            {
                ui.colored_label(
                    WARNING_TEXT,
                    "托管名单在 Sandboxie.ini 中无匹配沙盒，请核对配置。",
                );
            } else {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.32);
                    ui.heading("暂无托管沙盒");
                    if ui_btn(ui, "新建或纳管沙盒", BtnVariant::Primary).clicked() {
                        self.active_tab = ActiveTab::ManageBoxes;
                    }
                });
            }
            return;
        }

        egui::SidePanel::left("box_list")
            .resizable(false)
            .exact_width(236.0)
            .frame(
                egui::Frame::NONE
                    .fill(BG_SURFACE)
                    .corner_radius(10)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .inner_margin(10.0)
                    .outer_margin(egui::Margin {
                        right: 10,
                        ..Default::default()
                    }),
            )
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong("沙盒");
                    ui.colored_label(TEXT_MUTED, self.sandboxes.len().to_string());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui_btn_compact(
                            ui,
                            "+ 新建",
                            BtnVariant::Secondary,
                            self.can_manage_boxes(),
                        )
                        .clicked()
                        {
                            self.show_create = true;
                            self.show_adopt = false;
                            self.active_tab = ActiveTab::ManageBoxes;
                        }
                    });
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("boxes")
                    .show(ui, |ui| {
                        for info in &self.sandboxes {
                            let selected = self.selected_box.as_ref() == Some(&info.name);
                            let mut frame = egui::Frame::NONE
                                .corner_radius(8)
                                .inner_margin(Margin::symmetric(10, 5))
                                .begin(ui);
                            let inner = &mut frame.content_ui;
                            inner.set_width(inner.available_width());
                            inner.horizontal(|ui| {
                                color_dot(ui, &info.border_color);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let (status, tint) = self.box_status(info, true);
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(status)
                                                    .small()
                                                    .color(tint.text),
                                            )
                                            .selectable(false),
                                        );
                                        ui.with_layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(&info.name)
                                                        .truncate()
                                                        .selectable(false),
                                                );
                                            },
                                        );
                                    },
                                );
                            });
                            let row = frame.allocate_space(ui).interact(egui::Sense::click());
                            frame.frame.fill = if selected {
                                BG_ROW_SELECTED
                            } else if row.hovered() {
                                BG_HOVER
                            } else {
                                BG_SURFACE
                            };
                            frame.paint(ui);
                            if selected {
                                let bar = egui::Rect::from_min_size(
                                    row.rect.left_top() + vec2(0.0, 7.0),
                                    vec2(3.0, row.rect.height() - 14.0),
                                );
                                ui.painter().rect_filled(
                                    bar,
                                    2,
                                    parse_hex_color32(&info.border_color),
                                );
                            }
                            if row
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(format!(
                                    "{} · {}",
                                    info.name,
                                    info.run_status_text()
                                ))
                                .clicked()
                            {
                                self.selected_box = Some(info.name.clone());
                            }
                        }
                    });
            });

        if let Some(info) = self
            .sandboxes
            .iter()
            .find(|s| Some(&s.name) == self.selected_box.as_ref())
            .cloned()
        {
            egui::ScrollArea::vertical()
                .id_salt(("box_controls", &info.name))
                .show(ui, |ui| {
                    card_frame(ui, |ui| self.box_controls(ctx, ui, &info));
                });
        }
    }

    fn box_controls(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, info: &SandboxInfo) {
        let name = &info.name;
        let occupied = self.login_occupies(name);
        ui.horizontal(|ui| {
            color_dot(ui, &info.border_color);
            // Allocate fixed controls first; only the name is allowed to shrink.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !occupied {
                    dropdown(ui, "更多 ▾", |ui| self.box_menu(ctx, ui, info));
                    if self.stop_button(ui, info).clicked() {
                        self.trigger_stop_box(ctx, name.clone());
                    }
                }
                let (status, tint) = self.box_status(info, false);
                pill_badge(ui, &status, tint);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let title = egui::RichText::new(name)
                        .heading()
                        .strong()
                        .color(TEXT_PRIMARY);
                    ui.add(egui::Label::new(title).truncate())
                        .on_hover_text(name);
                });
            });
        });
        if occupied {
            warning_banner(ui, WARNING, "登录占用中，请在顶部恢复栏完成或取消登录。");
        }
        surface(ui, BG_RECESSED, Margin::symmetric(10, 7), |ui| {
            ui.label(format!("实际登录态  {}", info.account_summary));
        });
        if let Some(warn) = &info.account_warning {
            warning_banner(ui, ERROR, &format!("账号告警：{warn}"));
        }
        if let Some(e) = &info.probe_error {
            warning_banner(ui, ERROR, &format!("状态未知，无法启动：{e}"));
        }
        if info.issue_count() > 0 {
            warning_banner(ui, WARNING, &info.sync_status_text());
        }
        if occupied {
            return;
        }
        if self.launch_synced_box.as_ref() != Some(name) {
            self.launch_synced_box = Some(name.clone());
            self.sync_launch_bindings();
            self.launch_cli_workdir_buf = self
                .cfg
                .get_box_cli_workdir(name)
                .unwrap_or_default()
                .into();
        }

        ui.separator();
        ui.strong("身份绑定");
        ui.add_enabled_ui(
            !self.is_config_locked() && !self.in_sandbox && self.cfg.load_error.is_none(),
            |ui| {
                ui.horizontal(|ui| {
                    ui.add_sized([64.0, 30.0], egui::Label::new("Chrome"));
                    chrome_combo(
                        ui,
                        &self.chrome_profiles,
                        &mut self.launch_chrome_profile_sel,
                        "默认 Chrome",
                    );
                    let selected = self.launch_chrome_profile_sel.trim();
                    let changed = self.can_apply_binding(
                        name,
                        self.cfg.get_box_chrome_profile(name),
                        selected,
                    );
                    if ui_btn_enabled(ui, "应用", BtnVariant::Primary, changed).clicked() {
                        self.trigger_apply_chrome_profile(ctx, name.clone(), nonempty(selected));
                    }
                });
                if self.cfg.is_agent_enabled("codex")
                    || self.cfg.get_box_codex_auth_profile(name).is_some()
                {
                    ui.horizontal(|ui| {
                        ui.add_sized([64.0, 30.0], egui::Label::new("Codex"));
                        profile_combo(
                            ui,
                            "box_codex",
                            self.format_codex_binding_label(&self.launch_codex_profile_sel),
                            |ui| {
                                ui.selectable_value(
                                    &mut self.launch_codex_profile_sel,
                                    String::new(),
                                    "沙盒独立",
                                );
                                ui.selectable_value(
                                    &mut self.launch_codex_profile_sel,
                                    sandboxie::CODEX_AUTH_BIND_HOST.into(),
                                    "宿主机快照 (@host)",
                                );
                                for p in &self.codex_auth_profiles {
                                    ui.selectable_value(
                                        &mut self.launch_codex_profile_sel,
                                        p.id.clone(),
                                        p.label_with_cfg(&self.cfg),
                                    );
                                }
                            },
                        );
                        let selected = self.launch_codex_profile_sel.trim();
                        let changed = self.can_apply_binding(
                            name,
                            self.cfg.get_box_codex_auth_profile(name),
                            selected,
                        );
                        if ui_btn_enabled(ui, "应用", BtnVariant::Primary, changed).clicked() {
                            self.trigger_apply_codex_profile(ctx, name.clone(), nonempty(selected));
                        }
                    });
                }
            },
        );

        ui.separator();
        ui.strong("工具启动");
        let mut has_cli_targets = false;
        for gui in [true, false] {
            let targets = BUILTIN_PRESETS
                .iter()
                .filter(|p| self.cfg.is_agent_enabled(p.id))
                .flat_map(|p| p.targets)
                .filter(|t| matches!(t.kind, TargetKind::ElectronGui { .. }) == gui)
                .collect::<Vec<_>>();
            if targets.is_empty() {
                continue;
            }
            if !gui {
                has_cli_targets = true;
            }
            ui.horizontal(|ui| {
                let label = egui::RichText::new(if gui { "GUI" } else { "CLI" }).color(TEXT_MUTED);
                ui.add_sized([64.0, 30.0], egui::Label::new(label));
                ui.horizontal_wrapped(|ui| {
                    for target in targets {
                        let state = info.target_state(target.id);
                        let running = gui && state.running;
                        let wake = running && !state.visible;
                        let (label, variant) = if wake {
                            (format!("唤起 {}", target.short_tag), BtnVariant::Teal)
                        } else if running {
                            (
                                format!("{} (已运行)", target.short_tag),
                                BtnVariant::Secondary,
                            )
                        } else {
                            (
                                target.label.into(),
                                if gui {
                                    BtnVariant::Primary
                                } else {
                                    BtnVariant::Secondary
                                },
                            )
                        };
                        let disabled = if info.probe_error.is_some() {
                            Some("沙盒状态未知，请刷新后重试")
                        } else if self.last_reload_error.is_some() {
                            Some("上次 Sandboxie 重载失败，请先点击右上角「重新同步并重载」")
                        } else if running && !wake {
                            Some("窗口已在运行")
                        } else if !wake && !self.target_detected(target.id) {
                            Some("未检测到路径，请在「管理」页指定可执行文件")
                        } else if self.in_sandbox || self.is_config_locked() {
                            Some("请在宿主机上等待配置就绪")
                        } else {
                            None
                        };
                        if ui_btn_enabled(ui, &label, variant, disabled.is_none())
                            .on_disabled_hover_text(disabled.unwrap_or_default())
                            .clicked()
                        {
                            if wake {
                                self.trigger_wake_target(ctx, target.id.into());
                            } else {
                                self.trigger_launch_target(ctx, target.id.into());
                            }
                        }
                    }
                });
            });
        }
        if has_cli_targets {
            let editable =
                !self.is_config_locked() && !self.in_sandbox && self.cfg.load_error.is_none();
            ui.horizontal(|ui| {
                ui.add_sized(
                    [64.0, 30.0],
                    egui::Label::new(egui::RichText::new("CLI 目录").color(TEXT_MUTED)),
                );
                let input_w = (ui.available_width() - 148.0).clamp(140.0, 440.0);
                ui.add_enabled(
                    editable,
                    text_input(&mut self.launch_cli_workdir_buf)
                        .hint_text("默认用户主目录")
                        .desired_width(input_w),
                );
                if ui_btn_enabled(ui, "浏览…", BtnVariant::Secondary, editable).clicked() {
                    if let Some(p) = rfd::FileDialog::new()
                        .set_title("选择沙盒 CLI 启动目录")
                        .pick_folder()
                    {
                        self.launch_cli_workdir_buf =
                            sandboxie::normalize_windows_dir_path(&p.to_string_lossy());
                    }
                }
                let draft = self.launch_cli_workdir_buf.trim();
                let current = self.cfg.get_box_cli_workdir(name).unwrap_or_default();
                let changed = editable && !draft.eq_ignore_ascii_case(current);
                if ui_btn_enabled(ui, "保存", BtnVariant::Primary, changed).clicked() {
                    let dir = sandboxie::normalize_windows_dir_path(draft);
                    self.launch_cli_workdir_buf.clone_from(&dir);
                    self.change_binding(ctx, name.clone(), BindingChange::CliWorkdir(dir));
                }
            });
        }
    }

    fn target_detected(&self, id: &str) -> bool {
        self.resolved_target_exes
            .get(id)
            .is_some_and(Option::is_some)
    }

    fn can_apply_binding(&self, name: &str, current: Option<&str>, selected: &str) -> bool {
        !self.is_config_locked()
            && !self.login_occupies(name)
            && !current.unwrap_or_default().eq_ignore_ascii_case(selected)
    }

    fn stop_button(&self, ui: &mut egui::Ui, info: &SandboxInfo) -> egui::Response {
        let reason = if self.is_config_locked() || self.in_sandbox {
            Some("请在宿主机等待配置就绪")
        } else if info.probe_error.is_some() {
            Some("沙盒状态未知，请先刷新确认")
        } else if info.running_pids == 0 {
            Some("当前沙盒未运行")
        } else {
            None
        };
        ui_btn_enabled(ui, "结束沙盒", BtnVariant::DangerSubtle, reason.is_none())
            .on_hover_text("终止该沙盒内所有运行中进程")
            .on_disabled_hover_text(reason.unwrap_or_default())
    }

    fn box_menu(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, info: &SandboxInfo) {
        ui.spacing_mut().button_padding = vec2(10.0, 4.0);
        ui.spacing_mut().item_spacing.y = 4.0;
        let name = &info.name;
        let enabled = !self.is_config_locked() && !self.in_sandbox;
        let reset_enabled = enabled && self.last_reload_error.is_none();
        if ui_btn_enabled(ui, "测试打开链接", BtnVariant::Ghost, enabled).clicked() {
            self.trigger_test_chrome_breakout(ctx, name.clone());
        }
        if ui_btn(ui, "打开沙盒目录", BtnVariant::Ghost).clicked() {
            let dir = sandboxie::resolve_box_data_dir_best_effort(&self.cfg, name);
            if dir.exists() {
                let _ = Command::new("explorer.exe").arg(dir).spawn();
            } else {
                self.status_text = format!("沙盒目录将在首次启动后生成：{}", dir.display());
            }
        }
        if let Some(dir) = &info.quarantine_dir
            && ui_btn(ui, "打开隔离区", BtnVariant::Ghost).clicked()
        {
            let _ = Command::new("explorer.exe").arg(dir).spawn();
        }
        if ui_btn_enabled(ui, "编辑沙盒", BtnVariant::Ghost, self.can_manage_boxes()).clicked()
        {
            self.load_box_into_editor(name);
            self.active_tab = ActiveTab::ManageBoxes;
        }
        ui.separator();
        if self.cfg.is_agent_enabled("codex")
            && ui_btn_enabled(ui, "重置 GPT 登录态…", BtnVariant::Ghost, reset_enabled).clicked()
        {
            self.modal = ModalState::ConfirmResetBoxGptAuth {
                target: name.clone(),
            };
        }
        if (self.cfg.is_agent_enabled("antigravity") || self.cfg.is_agent_enabled("gemini_cli"))
            && ui_btn_enabled(ui, "重置 AG 登录态…", BtnVariant::Ghost, reset_enabled).clicked()
        {
            self.modal = ModalState::ConfirmResetBoxAuth {
                target: name.clone(),
            };
        }
    }

    fn ui_tab_auth_center(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("accounts")
            .show(ui, |ui| {
                let unlocked =
                    !self.is_config_locked() && !self.in_sandbox && self.cfg.load_error.is_none();
                card_frame(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.heading("Codex 账号");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui_btn_enabled(ui, "+ 添加账号", BtnVariant::Primary, unlocked)
                                .clicked()
                            {
                                self.add_account_mode = self
                                    .add_account_mode
                                    .is_none()
                                    .then_some(AddAccountMode::Login);
                            }
                        });
                    });
                    if let Some(mode) = self.add_account_mode {
                        tray(ui, |ui| {
                            ui.add_enabled_ui(unlocked, |ui| self.add_account_panel(ctx, ui, mode));
                        });
                    }
                    if self.codex_auth_profiles.is_empty() {
                        ui.weak("暂无账号档案");
                    }
                    enum CodexProfileRowAction {
                        ToggleEdit {
                            profile_id: String,
                            current_name: String,
                        },
                        SaveEdit {
                            profile_id: String,
                        },
                        ResetName {
                            profile_id: String,
                        },
                        CancelEdit,
                        ConfirmDelete {
                            profile_id: String,
                        },
                    }
                    let mut row_action: Option<CodexProfileRowAction> = None;
                    for i in 0..self.codex_auth_profiles.len() {
                        let (profile_id, account_display) = {
                            let p = &self.codex_auth_profiles[i];
                            (p.id.clone(), p.account_display.clone())
                        };
                        let display_name = self
                            .cfg
                            .get_codex_profile_display_name(&profile_id)
                            .to_string();
                        let has_custom_name = self.cfg.has_custom_codex_profile_name(&profile_id);
                        let name_hover = if has_custom_name {
                            format!("{display_name}（档案 ID: {profile_id}）")
                        } else {
                            profile_id.clone()
                        };
                        let editing = self.edit_codex_profile_id == profile_id;
                        let mut usage = Vec::new();
                        if self
                            .cfg
                            .host_codex_auth_profile
                            .as_ref()
                            .is_some_and(|id| id.eq_ignore_ascii_case(&profile_id))
                        {
                            usage.push("宿主机".to_string());
                        }
                        for s in &self.sandboxes {
                            if self
                                .cfg
                                .get_box_codex_auth_profile(&s.name)
                                .is_some_and(|id| id.eq_ignore_ascii_case(&profile_id))
                            {
                                usage.push(s.name.clone());
                            }
                        }
                        row_frame(ui, |ui| {
                            ui.allocate_ui(vec2(180.0, 26.0), |ui| {
                                ui.add(
                                    egui::Label::new(egui::RichText::new(&display_name).strong())
                                        .truncate(),
                                )
                                .on_hover_text(&name_hover);
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui_btn_compact(
                                        ui,
                                        "删除",
                                        BtnVariant::DangerSubtle,
                                        unlocked && self.pending_vault_codex_login.is_none(),
                                    )
                                    .clicked()
                                    {
                                        row_action = Some(CodexProfileRowAction::ConfirmDelete {
                                            profile_id: profile_id.clone(),
                                        });
                                    }
                                    let edit_label = if editing { "收起" } else { "编辑" };
                                    if ui_btn_compact(
                                        ui,
                                        edit_label,
                                        BtnVariant::Secondary,
                                        unlocked,
                                    )
                                    .on_hover_text(
                                        "编辑账号显示名称（邮箱信息来自导入档案，不可编辑）",
                                    )
                                    .clicked()
                                    {
                                        row_action = Some(CodexProfileRowAction::ToggleEdit {
                                            profile_id: profile_id.clone(),
                                            current_name: display_name.clone(),
                                        });
                                    }
                                    let used_by = if usage.is_empty() {
                                        "未使用".into()
                                    } else {
                                        usage.join("、")
                                    };
                                    ui.allocate_ui(vec2(190.0, 26.0), |ui| {
                                        pill_badge(ui, &used_by, NEUTRAL)
                                    });
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            let email_text = if account_display.is_empty() {
                                                "未检测到邮箱信息"
                                            } else {
                                                account_display.as_str()
                                            };
                                            ui.add(egui::Label::new(email_text).truncate())
                                                .on_hover_text(email_text);
                                        },
                                    );
                                },
                            );
                        });
                        if unlocked && editing {
                            ui.push_id(&profile_id, |ui| {
                                tray(ui, |ui| {
                                    let mut enter_save = false;
                                    let mut esc_cancel = false;
                                    let mut save_clicked = false;
                                    let mut reset_clicked = false;
                                    let mut cancel_clicked = false;
                                    let mut validation_err: Option<String> = None;
                                    let mut changed = false;
                                    ui.horizontal(|ui| {
                                        ui.label("账号名称");
                                        let resp = ui.add(
                                            text_input(&mut self.edit_codex_profile_name)
                                                .desired_width(220.0)
                                                .hint_text("输入账号名称（支持中英文）"),
                                        );
                                        if resp.lost_focus()
                                            && ui.input(|inp| inp.key_pressed(egui::Key::Enter))
                                        {
                                            enter_save = true;
                                        }
                                        if resp.lost_focus()
                                            && ui.input(|inp| inp.key_pressed(egui::Key::Escape))
                                        {
                                            esc_cancel = true;
                                        }
                                        match self.validate_edit_codex_profile_name(
                                            &profile_id,
                                            &self.edit_codex_profile_name,
                                        ) {
                                            Ok(valid) => {
                                                changed = valid != display_name;
                                            }
                                            Err(err) => {
                                                validation_err = Some(err);
                                            }
                                        }
                                        if ui_btn_enabled(ui, "保存", BtnVariant::Primary, changed)
                                            .clicked()
                                        {
                                            save_clicked = true;
                                        }
                                        if has_custom_name
                                            && ui_btn(ui, "恢复默认", BtnVariant::Secondary)
                                                .on_hover_text(format!(
                                                    "恢复为默认档案名 {profile_id}"
                                                ))
                                                .clicked()
                                        {
                                            reset_clicked = true;
                                        }
                                        if ui_btn(ui, "取消", BtnVariant::Secondary).clicked() {
                                            cancel_clicked = true;
                                        }
                                    });
                                    if let Some(ref err) = validation_err {
                                        ui.colored_label(WARNING_TEXT, err);
                                    }
                                    ui.horizontal(|ui| {
                                        ui.label("邮箱信息");
                                        let email_text = if account_display.is_empty() {
                                            "未检测到邮箱信息"
                                        } else {
                                            account_display.as_str()
                                        };
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.colored_label(
                                                    TEXT_MUTED,
                                                    "（导入内容，不可编辑）",
                                                );
                                                ui.with_layout(
                                                    egui::Layout::left_to_right(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.add(
                                                            egui::Label::new(
                                                                egui::RichText::new(email_text)
                                                                    .color(TEXT_SECONDARY),
                                                            )
                                                            .truncate(),
                                                        )
                                                        .on_hover_text(email_text);
                                                    },
                                                );
                                            },
                                        );
                                    });
                                    if save_clicked || (enter_save && changed) {
                                        row_action = Some(CodexProfileRowAction::SaveEdit {
                                            profile_id: profile_id.clone(),
                                        });
                                    } else if reset_clicked {
                                        row_action = Some(CodexProfileRowAction::ResetName {
                                            profile_id: profile_id.clone(),
                                        });
                                    } else if cancel_clicked || esc_cancel {
                                        row_action = Some(CodexProfileRowAction::CancelEdit);
                                    }
                                });
                            });
                        }
                    }
                    if let Some(action) = row_action {
                        match action {
                            CodexProfileRowAction::ToggleEdit {
                                profile_id,
                                current_name,
                            } => {
                                if self.edit_codex_profile_id == profile_id {
                                    self.edit_codex_profile_id.clear();
                                    self.edit_codex_profile_name.clear();
                                } else {
                                    self.edit_codex_profile_id = profile_id;
                                    self.edit_codex_profile_name = current_name;
                                }
                            }
                            CodexProfileRowAction::SaveEdit { profile_id } => {
                                let draft = self.edit_codex_profile_name.clone();
                                self.save_codex_profile_display_name(
                                    ctx,
                                    &profile_id,
                                    Some(&draft),
                                );
                            }
                            CodexProfileRowAction::ResetName { profile_id } => {
                                self.save_codex_profile_display_name(ctx, &profile_id, None);
                            }
                            CodexProfileRowAction::CancelEdit => {
                                self.edit_codex_profile_id.clear();
                                self.edit_codex_profile_name.clear();
                            }
                            CodexProfileRowAction::ConfirmDelete { profile_id } => {
                                self.modal = ModalState::ConfirmDeleteCodexProfile { profile_id };
                            }
                        }
                    }
                });
                card_frame(ui, |ui| {
                    ui.heading("宿主机 Codex");
                    let host_line = BUILTIN_PRESETS
                        .iter()
                        .filter(|p| self.cfg.is_agent_enabled(p.id))
                        .map(|p| {
                            let acc = self
                                .host_accounts
                                .get(p.id)
                                .map(String::as_str)
                                .unwrap_or("未探测到");
                            format!("{}  {acc}", p.short_name)
                        })
                        .collect::<Vec<_>>()
                        .join("     ");
                    ui.label(host_line);
                    ui.add_enabled_ui(unlocked, |ui| {
                        ui.horizontal(|ui| {
                            let selected = if self.host_codex_profile_sel.is_empty() {
                                "选择档案".into()
                            } else {
                                self.format_codex_binding_label(&self.host_codex_profile_sel)
                            };
                            profile_combo(ui, "host_codex", selected, |ui| {
                                for p in &self.codex_auth_profiles {
                                    ui.selectable_value(
                                        &mut self.host_codex_profile_sel,
                                        p.id.clone(),
                                        p.label_with_cfg(&self.cfg),
                                    );
                                }
                            });
                            if ui_btn_enabled(
                                ui,
                                "应用",
                                BtnVariant::Primary,
                                !self.host_codex_profile_sel.is_empty(),
                            )
                            .on_hover_text("切换宿主机 Codex 登录态，首次切换前自动备份原账号")
                            .clicked()
                            {
                                self.trigger_apply_codex_profile_to_host(
                                    ctx,
                                    self.host_codex_profile_sel.clone(),
                                );
                            }
                        });
                    });
                });
                let profiles = format!("Chrome Profiles ({})", self.chrome_profiles.len());
                collapsible_card(ui, "profiles", profiles, false, |ui| {
                    if self.chrome_profiles.is_empty() {
                        ui.weak("未检测到 Chrome Profile");
                    }
                    for profile in &self.chrome_profiles {
                        let bound = self
                            .sandboxes
                            .iter()
                            .filter(|s| {
                                self.cfg
                                    .get_box_chrome_profile(&s.name)
                                    .is_some_and(|id| id.eq_ignore_ascii_case(&profile.dir_name))
                            })
                            .map(|s| s.name.as_str())
                            .collect::<Vec<_>>();
                        ui.horizontal_wrapped(|ui| {
                            ui.label(profile.label());
                            ui.weak(if bound.is_empty() {
                                "未绑定".into()
                            } else {
                                bound.join("、")
                            });
                        });
                    }
                });
                self.render_chrome_ext_sync_card(ctx, ui);
            });
    }

    fn add_account_blocker(&self, mode: AddAccountMode) -> Option<String> {
        if self.is_config_locked() || self.in_sandbox || self.cfg.load_error.is_some() {
            return Some("当前无法修改账号".to_string());
        }
        if mode == AddAccountMode::Login {
            if self.last_reload_error.is_some() {
                return Some("上次 Sandboxie 重载失败，请先点击右上角「重新同步并重载」".to_string());
            }
            if self.pending_vault_codex_login.is_some()
                || matches!(self.login_state, LoginState::Invalid(_))
            {
                return Some("请先处理顶部的登录恢复记录".to_string());
            }
            if !self.cfg.is_agent_enabled("codex") || !self.target_detected("codex_cli") {
                return Some("请先在「管理」页启用 Codex 并确认 CLI 路径已检测到。".to_string());
            }
            match &self.temp_login_box_status {
                sandboxie::TempCodexLoginBoxStatus::Ready => {}
                sandboxie::TempCodexLoginBoxStatus::Missing => {
                    return Some("独立临时登录沙盒尚未初始化，请点击「初始化登录环境」。".to_string());
                }
                sandboxie::TempCodexLoginBoxStatus::Outdated(why) => {
                    return Some(format!("独立临时登录沙盒规则需要更新（{why}），请点击「初始化登录环境」。"));
                }
                sandboxie::TempCodexLoginBoxStatus::OwnershipConflict(why) => {
                    return Some(why.clone());
                }
                sandboxie::TempCodexLoginBoxStatus::Unsafe(why) => {
                    return Some(why.clone());
                }
            }
            if matches!(
                self.vault_login_browser,
                sandboxie::CodexLoginBrowser::ChromeProfile(_)
            ) && self.vault_login_chrome_prof_choice.trim().is_empty()
            {
                return Some("请选择要使用的 Chrome Profile，或切换为「独立临时窗口」。".to_string());
            }
        } else {
            let id = self.new_codex_profile_id.trim();
            if !id.is_empty() && !sandboxie::is_valid_codex_profile_id(id) {
                return Some("档案名仅支持 1–48 位英文字母、数字、下划线或短横线".to_string());
            }
            if mode == AddAccountMode::Box
                && (self.login_occupies(&self.import_codex_from_box)
                    || !self
                        .sandboxes
                        .iter()
                        .any(|s| s.name == self.import_codex_from_box))
            {
                return Some("请选择未被登录占用的托管沙盒".to_string());
            }
        }
        None
    }

    fn can_init_temp_login_box(&self) -> bool {
        !self.is_config_locked()
            && !self.in_sandbox
            && self.cfg.load_error.is_none()
            && self.pending_vault_codex_login.is_none()
            && !matches!(self.login_state, LoginState::Invalid(_))
            && self.cfg.is_agent_enabled("codex")
            && matches!(
                self.temp_login_box_status,
                sandboxie::TempCodexLoginBoxStatus::Missing
                    | sandboxie::TempCodexLoginBoxStatus::Outdated(_)
            )
    }

    fn add_account_panel(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        mut mode: AddAccountMode,
    ) {
        use AddAccountMode::*;
        segments(
            ui,
            &mut mode,
            &[
                (Login, "浏览器登录"),
                (Host, "从宿主机导入"),
                (File, "从本地 JSON 导入"),
                (Box, "从已有沙盒导入"),
            ],
        );
        self.add_account_mode = Some(mode);
        let need_init = mode == Login
            && matches!(
                self.temp_login_box_status,
                sandboxie::TempCodexLoginBoxStatus::Missing
                    | sandboxie::TempCodexLoginBoxStatus::Outdated(_)
            );
        let mut login_hint: Option<(&'static str, Color32)> = None;
        if mode == Login {
            let env_text = match &self.temp_login_box_status {
                sandboxie::TempCodexLoginBoxStatus::Ready => ("已就绪", RUNNING.text),
                sandboxie::TempCodexLoginBoxStatus::Missing => ("尚未初始化", WARNING_TEXT),
                sandboxie::TempCodexLoginBoxStatus::Outdated(_) => ("需更新规则", WARNING_TEXT),
                sandboxie::TempCodexLoginBoxStatus::OwnershipConflict(_) => ("名称/所有权冲突", ERROR_TEXT),
                sandboxie::TempCodexLoginBoxStatus::Unsafe(_) => ("隔离异常", ERROR_TEXT),
            };
            let mut bmode = match self.vault_login_browser {
                sandboxie::CodexLoginBrowser::TemporaryChrome => 0u8,
                sandboxie::CodexLoginBrowser::SystemDefault => 1u8,
                sandboxie::CodexLoginBrowser::ChromeProfile(_) => 2u8,
            };
            ui.horizontal(|ui| {
                ui.label("登录浏览器");
                segments(
                    ui,
                    &mut bmode,
                    &[
                        (0, "独立临时窗口"),
                        (1, "系统默认"),
                        (2, "指定 Profile"),
                    ],
                );
                ui.colored_label(env_text.1, format!("· 临时沙盒 {}", env_text.0));
            });
            self.vault_login_browser = match bmode {
                1 => sandboxie::CodexLoginBrowser::SystemDefault,
                2 => sandboxie::CodexLoginBrowser::ChromeProfile(
                    self.vault_login_chrome_prof_choice.clone(),
                ),
                _ => sandboxie::CodexLoginBrowser::TemporaryChrome,
            };
            match &self.vault_login_browser {
                sandboxie::CodexLoginBrowser::TemporaryChrome => {
                    login_hint = Some(("独立无痕窗口，完成后自动销毁。", TEXT_MUTED));
                }
                sandboxie::CodexLoginBrowser::SystemDefault => {
                    login_hint = Some(("可能复用已登录账号。", WARNING_TEXT));
                }
                sandboxie::CodexLoginBrowser::ChromeProfile(_) => {
                    ui.horizontal(|ui| {
                        ui.label("选择 Profile");
                        chrome_combo(
                            ui,
                            &self.chrome_profiles,
                            &mut self.vault_login_chrome_prof_choice,
                            "请选择 Chrome Profile（仅本次生效）",
                        );
                    });
                    self.vault_login_browser = sandboxie::CodexLoginBrowser::ChromeProfile(
                        self.vault_login_chrome_prof_choice.clone(),
                    );
                }
            }
        } else {
            ui.horizontal(|ui| {
                if mode == Box {
                    let selected = &self.import_codex_from_box;
                    let label = if selected.is_empty() {
                        "无托管沙盒".into()
                    } else if self.login_occupies(selected) {
                        format!("{selected} · 登录占用中")
                    } else {
                        selected.clone()
                    };
                    egui::ComboBox::from_id_salt("import_box")
                        .width(200.0)
                        .truncate()
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            for s in &self.sandboxes {
                                if self.login_occupies(&s.name) {
                                    ui_btn_enabled(
                                        ui,
                                        &format!("{} · 登录占用中", s.name),
                                        BtnVariant::Ghost,
                                        false,
                                    );
                                } else {
                                    ui.selectable_value(
                                        &mut self.import_codex_from_box,
                                        s.name.clone(),
                                        &s.name,
                                    );
                                }
                            }
                        });
                }
                ui.label("档案名（可选）");
                ui.add(text_input(&mut self.new_codex_profile_id).hint_text("留空自动命名"));
            });
        }
        let blocker = self.add_account_blocker(mode);
        if let Some(ref reason) = blocker {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(WARNING_TEXT, reason);
            });
        }
        ui.horizontal(|ui| {
            if ui_btn(ui, "取消", BtnVariant::Secondary).clicked() {
                self.add_account_mode = None;
                self.new_codex_profile_id.clear();
                return;
            }
            if need_init {
                let can_init = self.can_init_temp_login_box();
                if ui_btn_enabled(ui, "初始化登录环境", BtnVariant::Primary, can_init).clicked() {
                    self.trigger_ensure_temp_codex_login_box(ctx);
                }
                return;
            }
            let action = match mode {
                Login => "开始登录",
                File => "选择文件并导入...",
                Host | Box => "导入",
            };
            if !ui_btn_enabled(ui, action, BtnVariant::Primary, blocker.is_none()).clicked() {
                if let Some((hint, color)) = login_hint {
                    ui.colored_label(color, hint);
                }
                return;
            }
            let source = match mode {
                Login => return self.trigger_start_vault_codex_login(ctx),
                Host => CodexImportSource::Host,
                File => {
                    let Some(path) = rfd::FileDialog::new()
                        .set_title("选择 Codex 认证 JSON 文件")
                        .add_filter("JSON 文件", &["json"])
                        .pick_file()
                    else {
                        return;
                    };
                    CodexImportSource::File(path)
                }
                Box => CodexImportSource::Box(self.import_codex_from_box.clone()),
            };
            self.trigger_import_codex_profile(ctx, self.new_codex_profile_id.clone(), source);
            self.add_account_mode = None;
        });
    }

    fn render_chrome_ext_sync_card(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        collapsible_card(ui, "extensions", "Chrome 扩展同步", false, |ui| {
            section_title(
                ui,
                &format!(
                    "Chrome 扩展与数据一键同步（源: {} · 检测到 {} 个扩展）",
                    self.cfg.chrome_ext_source_profile,
                    self.chrome_extensions.len()
                ),
                "不复制浏览器 Cookie、密码或账号配置，仅复制所选扩展的数据目录。个别扩展可能保存插件内会话，请按需勾选。",
            );
            ui.add_space(8.0);

            ui.add_enabled_ui(
                !self.is_config_locked() && !self.in_sandbox && self.cfg.load_error.is_none(),
                |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("源 Profile:");
                    let mut source_prof = self.cfg.chrome_ext_source_profile.clone();
                    let prev_source = source_prof.clone();
                    egui::ComboBox::from_id_salt("auth_center_chrome_ext_src_combo")
                        .width(200.0)
                        .truncate()
                        .selected_text(&source_prof)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut source_prof,
                                "Default".to_string(),
                                "Default (默认主配置)",
                            );
                            for cp in &self.chrome_profiles {
                                if cp.dir_name.eq_ignore_ascii_case("Default") {
                                    continue;
                                }
                                let label = if cp.user_email.is_empty() {
                                    format!("{} ({})", cp.dir_name, cp.display_name)
                                } else {
                                    format!("{} ({})", cp.dir_name, cp.user_email)
                                };
                                ui.selectable_value(&mut source_prof, cp.dir_name.clone(), label);
                            }
                        });
                    if source_prof != prev_source {
                        let new_src = source_prof.clone();
                        let new_exts =
                            crate::config::list_chrome_extensions(&self.cfg.user_home, &new_src);
                        let ok_msg = format!(
                            "已切换扩展模板源为 [{new_src}]（检测到 {} 个扩展）。",
                            new_exts.len()
                        );
                        if self.mutate_and_save_cfg(
                            ctx,
                            |c| {
                                c.chrome_ext_source_profile = new_src.clone();
                                retain_source_extensions(&mut c.chrome_shared_extension_ids, &new_exts);
                            },
                            ok_msg,
                            None,
                        ) {
                            self.chrome_extensions = new_exts;
                        }
                    }

                    let ext_reg_cnt = self.chrome_external_ext_ids.len();
                    if ext_reg_cnt > 0 {
                        ui.weak(format!("已注册自动安装 {ext_reg_cnt} 个"));
                    }

                    let all_webstore_ids: Vec<String> = self
                        .chrome_extensions
                        .iter()
                        .filter(|e| e.is_web_store())
                        .map(|e| e.id.clone())
                        .collect();
                    if ui_btn_enabled(ui, "全选", BtnVariant::Secondary, !all_webstore_ids.is_empty())
                        .clicked()
                    {
                        let ids = all_webstore_ids.clone();
                        let cnt = ids.len();
                        self.mutate_and_save_cfg(
                            ctx,
                            |c| {
                                c.chrome_shared_extension_ids = ids;
                            },
                            format!("已全选 {cnt} 个标准商店扩展。"),
                            None,
                        );
                    }
                    if ui_btn_enabled(
                        ui,
                        "全选(排除ChatGPT)",
                        BtnVariant::Secondary,
                        !all_webstore_ids.is_empty(),
                    )
                    .on_hover_text("选中全部标准商店扩展，但排除名称含 ChatGPT 的扩展，防止带入扩展内会话")
                    .clicked()
                    {
                        let ids: Vec<String> = self
                            .chrome_extensions
                            .iter()
                            .filter(|e| {
                                e.is_web_store()
                                    && !e.name.to_ascii_lowercase().contains("chatgpt")
                            })
                            .map(|e| e.id.clone())
                            .collect();
                        let cnt = ids.len();
                        self.mutate_and_save_cfg(
                            ctx,
                            |c| {
                                c.chrome_shared_extension_ids = ids;
                            },
                            format!("已选中 {cnt} 个非账号型 Chrome 扩展。"),
                            None,
                        );
                    }
                    if ui_btn_enabled(
                        ui,
                        "清空勾选",
                        BtnVariant::Secondary,
                        !self.cfg.chrome_shared_extension_ids.is_empty(),
                    )
                    .clicked()
                    {
                        self.mutate_and_save_cfg(
                            ctx,
                            |c| {
                                c.chrome_shared_extension_ids.clear();
                            },
                            "已清空 Chrome 扩展勾选。".to_string(),
                            None,
                        );
                    }
                });
            });

            ui.add_space(6.0);

            ui.scope(|ui| {
                if self.chrome_extensions.is_empty() {
                    ui.label(
                        egui::RichText::new(format!(
                            "在源 Profile [{}] 下未检测到可复用的 Chrome 商店扩展。",
                            self.cfg.chrome_ext_source_profile
                        ))
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                } else {
                    let exts_clone = self.chrome_extensions.clone();
                    let ext_reg_ids = self.chrome_external_ext_ids.clone();
                    let mut toggle_ext: Option<(String, bool)> = None;

                    egui::ScrollArea::vertical()
                        .id_salt("auth_center_chrome_ext_list")
                        .max_height(210.0)
                        .show(ui, |ui| {
                            ui.add_enabled_ui(
                !self.is_config_locked() && !self.in_sandbox && self.cfg.load_error.is_none(),
                |ui| {
                                for ext in &exts_clone {
                                    let mut checked = self
                                        .cfg
                                        .chrome_shared_extension_ids
                                        .iter()
                                        .any(|id| id.eq_ignore_ascii_case(&ext.id));
                                    let in_ext_reg = ext_reg_ids
                                        .iter()
                                        .any(|id| id.eq_ignore_ascii_case(&ext.id));
                                    let may_have_ext_session =
                                        ext.name.to_ascii_lowercase().contains("chatgpt");

                                    ui.horizontal_wrapped(|ui| {
                                        let cb = ui.checkbox(&mut checked, "");
                                        if cb.changed() {
                                            toggle_ext = Some((ext.id.clone(), checked));
                                        }
                                        ui.label(
                                            egui::RichText::new(&ext.name)
                                                .size(12.5)
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        );
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "v{} · {}...",
                                                ext.version,
                                                &ext.id[..8.min(ext.id.len())]
                                            ))
                                            .size(11.0)
                                            .color(TEXT_MUTED),
                                        )
                                        .on_hover_text(format!("完整扩展 ID: {}", ext.id));

                                        if in_ext_reg {
                                            ui.weak("已注册外部扩展");
                                        }
                                        if ext.has_local_settings {
                                            ui.weak("Local");
                                        }
                                        if ext.has_sync_settings {
                                            ui.weak("Sync");
                                        }
                                        if ext.has_indexed_db {
                                            ui.weak("IndexedDB");
                                        }
                                        if !ext.has_any_data() {
                                            ui.weak("无本地数据");
                                        }
                                        if !ext.is_web_store() {
                                            pill_badge(ui, "非商店扩展(仅同步数据)", WARNING);
                                        }
                                        if may_have_ext_session {
                                            pill_badge(ui, "可能含扩展内会话", WARNING);
                                        }
                                    });
                                }
                            });
                        });

                    if let Some((ext_id, is_checked)) = toggle_ext {
                        self.mutate_and_save_cfg(
                            ctx,
                            |c| {
                                c.chrome_shared_extension_ids
                                    .retain(|id| !id.eq_ignore_ascii_case(&ext_id));
                                if is_checked {
                                    c.chrome_shared_extension_ids.push(ext_id.clone());
                                }
                            },
                            "已保存 Chrome 扩展勾选列表。".to_string(),
                            None,
                        );
                    }
                }
            });

            ui.add_space(8.0);

            let mut bound_target_profiles = Vec::new();
            for profile in self.sandboxes.iter().filter_map(|s| s.chrome_profile.as_deref()) {
                let name = profile.trim();
                if !name.is_empty()
                    && !name.eq_ignore_ascii_case(&self.cfg.chrome_ext_source_profile)
                    && self.chrome_profiles.iter().any(|p| p.dir_name.eq_ignore_ascii_case(name))
                    && !bound_target_profiles.iter().any(|p: &String| p.eq_ignore_ascii_case(name))
                {
                    bound_target_profiles.push(name.to_string());
                }
            }
            validate_sync_target(&mut self.chrome_ext_sync_target, &bound_target_profiles);
            let selected_ext_count = self
                .chrome_extensions
                .iter()
                .filter(|ext| {
                    self.cfg
                        .chrome_shared_extension_ids
                        .iter()
                        .any(|id| id.eq_ignore_ascii_case(&ext.id))
                })
                .count();
            ui.add_enabled_ui(
                !self.is_config_locked() && !self.in_sandbox && self.cfg.load_error.is_none(),
                |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("同步目标:")
                            .size(12.0)
                            .strong()
                            .color(TEXT_SECONDARY),
                    );
                    let target_label = if self.chrome_ext_sync_target == "@all" {
                        format!(
                            "全部已绑定沙盒 Profile ({} 个)",
                            bound_target_profiles.len()
                        )
                    } else if self.chrome_ext_sync_target.is_empty() {
                        "请重新选择目标 Profile".into()
                    } else {
                        self.chrome_ext_sync_target.clone()
                    };
                    egui::ComboBox::from_id_salt("auth_center_chrome_ext_target_combo")
                        .width(230.0)
                        .truncate()
                        .selected_text(target_label)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.chrome_ext_sync_target,
                                "@all".to_string(),
                                format!(
                                    "全部已绑定沙盒 Profile ({} 个)",
                                    bound_target_profiles.len()
                                ),
                            );
                            for tp in &bound_target_profiles {
                                ui.selectable_value(
                                    &mut self.chrome_ext_sync_target,
                                    tp.clone(),
                                    tp,
                                );
                            }
                        });

                    let targets_to_sync: Vec<String> = if self.chrome_ext_sync_target == "@all" {
                        bound_target_profiles.clone()
                    } else if self.chrome_ext_sync_target.is_empty() {
                        Vec::new()
                    } else {
                        vec![self.chrome_ext_sync_target.clone()]
                    };
                    let can_sync = selected_ext_count > 0 && !targets_to_sync.is_empty();
                    if ui_btn_enabled(
                        ui,
                        &format!(
                            "一键同步所选扩展与数据 ({selected_ext_count} 个 · 需先关闭 Chrome)"
                        ),
                        BtnVariant::Primary,
                        can_sync,
                    )
                    .on_hover_text(
                        "仅为勾选的商店扩展注册自动安装。替换扩展数据前先备份，复制失败时尝试还原该目录。",
                    )
                    .clicked()
                    {
                        self.trigger_sync_chrome_extensions_and_data(ctx, targets_to_sync);
                    }
                });
                ui.label(
                    egui::RichText::new("商店扩展按当前 Windows 用户注册。非商店扩展仅复制数据，可能需要另行安装或启用。")
                        .size(11.0)
                        .color(TEXT_MUTED),
                );
            });
        });
    }

    fn ui_tab_manage(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().id_salt("manage").show(ui, |ui| {
            card_frame(ui, |ui| self.manage_boxes(ctx, ui));
            let unlocked = !self.in_sandbox && !self.is_config_locked() && self.cfg.load_error.is_none();
            card_frame(ui, |ui| {
                ui.heading("Agent 预设");
                ui.add_enabled_ui(unlocked, |ui| self.agent_presets(ctx, ui));
            });
            collapsible_card(ui, "options", "运行选项", false, |ui| {
                self.runtime_options(ctx, ui, unlocked);
            });
            collapsible_card(ui, "paths", "基础路径", false, |ui| {
                ui.add_enabled_ui(unlocked, |ui| self.basic_paths(ctx, ui));
            });
            if self.cfg.is_agent_enabled("antigravity") || self.antigravity_protocol_blocked {
                collapsible_card(ui, "protocols", "宿主机协议辅助", false, |ui| {
                    ui.add_enabled_ui(!self.is_config_locked() && !self.in_sandbox, |ui| {
                        let blocked = self.antigravity_protocol_blocked;
                        let label = if blocked {
                            "恢复 antigravity:// 自动唤起"
                        } else {
                            "屏蔽 antigravity:// 自动唤起"
                        };
                        if ui_btn(ui, label, BtnVariant::Secondary)
                            .on_hover_text("防止浏览器授权后唤起宿主机应用，屏蔽前备份原命令")
                            .clicked()
                        {
                            self.modal = ModalState::ConfirmToggleAntigravityProtocol {
                                currently_blocked: blocked,
                            };
                        }
                    });
                });
            }
            ui.add_space(4.0);
            if ui_btn_enabled(ui, "打开 Sandboxie", BtnVariant::Secondary, !self.is_busy && !self.in_sandbox).clicked() {
                self.launch_sandman();
            }
        });
    }

    fn runtime_options(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, unlocked: bool) {
        let mut autostart_action: Option<bool> = None;
        let (mut autostart_checked, autostart_toggle_allowed, can_remove_entry, autostart_note) =
            match &self.autostart_state {
                Ok(winapi::AutostartState::Enabled) => (
                    true,
                    unlocked,
                    false,
                    Some(("登录 Windows 后自动启动并隐藏到托盘".to_string(), TEXT_MUTED)),
                ),
                Ok(winapi::AutostartState::Disabled) => (
                    false,
                    unlocked,
                    false,
                    Some(("登录 Windows 后自动启动并隐藏到托盘".to_string(), TEXT_MUTED)),
                ),
                Ok(winapi::AutostartState::DisabledByWindows) => (
                    false,
                    false,
                    true,
                    Some((
                        "未生效，Windows 已禁用，请在任务管理器 → 启动应用中启用 AgentBox"
                            .to_string(),
                        WARNING_TEXT,
                    )),
                ),
                Ok(winapi::AutostartState::DifferentExecutable { command }) => (
                    false,
                    false,
                    false,
                    Some((
                        format!("检测到其他 AgentBox 启动命令，未自动覆盖：{command}"),
                        WARNING_TEXT,
                    )),
                ),
                Ok(winapi::AutostartState::UnknownApproval) => (
                    false,
                    false,
                    true,
                    Some(("无法确认 Windows 启动项批准状态".to_string(), WARNING_TEXT)),
                ),
                Err(err) => (
                    false,
                    false,
                    false,
                    Some((format!("无法读取或修改开机自启设置：{err}"), ERROR_TEXT)),
                ),
            };

        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(autostart_toggle_allowed, |ui| {
                if ui
                    .checkbox(&mut autostart_checked, "开机自启")
                    .on_hover_text("仅注册当前用户的 Windows Run 启动项（默认带 --minimized）")
                    .changed()
                {
                    autostart_action = Some(autostart_checked);
                }
            });
            if can_remove_entry
                && ui_btn_enabled(ui, "移除启动项", BtnVariant::Secondary, unlocked).clicked()
            {
                autostart_action = Some(false);
            }
        });
        if self.in_sandbox {
            ui.add(
                egui::Label::new(
                    egui::RichText::new("沙盒内禁止访问宿主机开机自启设置")
                        .size(11.5)
                        .color(WARNING_TEXT),
                )
                .wrap(),
            );
        } else if let Some((text, color)) = autostart_note {
            ui.add(
                egui::Label::new(egui::RichText::new(text).size(11.5).color(color)).wrap(),
            );
        }

        if let Some(enabled) = autostart_action {
            self.apply_autostart(enabled);
        }

        ui.add_space(6.0);

        let tray_available = !self.in_sandbox && self.tray.is_some() && self.tray_error.is_none();
        let mut close_to_tray = self.cfg.close_to_tray;
        ui.add_enabled_ui(unlocked && tray_available, |ui| {
            if ui
                .checkbox(&mut close_to_tray, "关闭时隐藏到托盘")
                .on_hover_text("点击窗口关闭按钮后继续在系统托盘运行")
                .changed()
            {
                self.mutate_and_save_cfg(
                    ctx,
                    |c| c.close_to_tray = close_to_tray,
                    "已保存关闭窗口行为。".into(),
                    None,
                );
            }
        });
        let (close_hint, close_hint_color) = if self.in_sandbox {
            ("沙盒内禁用宿主机系统托盘", WARNING_TEXT)
        } else if self.tray_error.is_some() {
            ("系统托盘不可用，关闭窗口将直接退出", WARNING_TEXT)
        } else if !tray_available {
            ("系统托盘不可用，关闭窗口将直接退出", TEXT_MUTED)
        } else {
            ("点击窗口关闭按钮后继续在系统托盘运行", TEXT_MUTED)
        };
        ui.add(
            egui::Label::new(
                egui::RichText::new(close_hint)
                    .size(11.5)
                    .color(close_hint_color),
            )
            .wrap(),
        );

        if self.cfg.is_agent_enabled("antigravity") {
            ui.add_space(6.0);
            ui.add_enabled_ui(unlocked, |ui| {
                let mut cdp = self.cfg.enable_cdp_theme_daemon;
                if ui
                    .checkbox(&mut cdp, "Antigravity 主题 / 汉化 CDP 守护")
                    .on_hover_text("启动时传入 --remote-debugging-port=0（本机无鉴权，按需开启）")
                    .changed()
                {
                    self.mutate_and_save_cfg(
                        ctx,
                        |c| c.enable_cdp_theme_daemon = cdp,
                        "已保存 Antigravity 主题守护设置。".into(),
                        None,
                    );
                }
            });
        }
    }

    fn manage_boxes(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let enabled = self.can_manage_boxes();
        ui.horizontal(|ui| {
            ui.heading("沙盒管理");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui_btn_enabled(ui, "+ 新建沙盒", BtnVariant::Primary, enabled).clicked() {
                    self.show_create = !self.show_create;
                    self.show_adopt = false;
                }
                let count = self.unmanaged_boxes.len();
                let (label, variant) = if count == 0 {
                    ("纳管已有沙盒".into(), BtnVariant::Secondary)
                } else {
                    (format!("纳管已有沙盒 ({count})"), BtnVariant::Teal)
                };
                if ui_btn_enabled(ui, &label, variant, enabled).clicked() {
                    self.show_adopt = !self.show_adopt;
                    self.show_create = false;
                }
            });
        });
        if self.pending_vault_codex_login.is_some() {
            ui.colored_label(WARNING_TEXT, "登录期间暂停沙盒管理和全量同步。");
        }
        if enabled && self.show_create {
            tray(ui, |ui| {
                ui.horizontal(|ui| {
                    box_fields(
                        ui,
                        "create",
                        &mut self.create_box_name,
                        &mut self.create_box_color,
                    );
                    if ui_btn(ui, "确定", BtnVariant::Primary)
                        .on_hover_text("创建后自动同步规则")
                        .clicked()
                    {
                        self.save_box(ctx, None);
                    }
                    if ui_btn(ui, "取消", BtnVariant::Secondary).clicked() {
                        self.show_create = false;
                        self.create_box_name.clear();
                    }
                });
            });
        }
        if enabled && self.show_adopt {
            tray(ui, |ui| {
                if self.unmanaged_boxes.is_empty() {
                    ui.weak("没有可纳管的沙盒");
                }
                ui.horizontal_wrapped(|ui| {
                    for name in self.unmanaged_boxes.clone() {
                        if ui_btn(ui, &format!("纳管 {name}"), BtnVariant::Secondary).clicked() {
                            self.mutate_and_save_cfg(
                                ctx,
                                |c| c.add_managed_box(&name),
                                format!("已纳管 [{name}]，请同步配置。"),
                                Some(true),
                            );
                        }
                    }
                });
            });
        }
        for i in 0..self.sandboxes.len() {
            let info = &self.sandboxes[i];
            let name = info.name.clone();
            let editing = self.edit_target_box == name;
            let mut edit = false;
            row_frame(ui, |ui| {
                color_dot(ui, &info.border_color);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if editing { "收起" } else { "编辑" };
                    edit = ui_btn_compact(ui, label, BtnVariant::Secondary, enabled).clicked();
                    let (status, tint) = self.box_status(info, false);
                    pill_badge(ui, &status, tint);
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(&name).strong()).truncate())
                            .on_hover_text(&name);
                    });
                });
            });
            if edit {
                if editing {
                    self.edit_target_box.clear();
                } else {
                    self.load_box_into_editor(&name);
                }
            }
            if enabled && self.edit_target_box == name {
                ui.push_id(&name, |ui| {
                    tray(ui, |ui| {
                        ui.horizontal(|ui| {
                            box_fields(
                                ui,
                                "edit",
                                &mut self.edit_new_name,
                                &mut self.edit_color_hex,
                            );
                            if ui_btn(ui, "保存并同步", BtnVariant::Primary)
                                .on_hover_text("改名时自动停止进程并迁移目录")
                                .clicked()
                            {
                                self.save_box(ctx, Some(&name));
                            }
                        });
                        ui.horizontal(|ui| {
                            if ui_btn(ui, "移出托管名单", BtnVariant::Secondary)
                                .on_hover_text("保留 Sandboxie 中的沙盒和数据")
                                .clicked()
                                && self.mutate_and_save_cfg(
                                    ctx,
                                    |c| c.remove_managed_box(&name),
                                    format!("已移出托管名单，保留沙盒 [{name}]。"),
                                    Some(true),
                                )
                            {
                                self.edit_target_box.clear();
                            }
                            if ui_btn(ui, "删除沙盒…", BtnVariant::DangerSubtle).clicked() {
                                self.modal = ModalState::ConfirmDeleteBox {
                                    target: name.clone(),
                                };
                            }
                        });
                    });
                });
            }
        }
    }

    fn save_box(&mut self, ctx: &egui::Context, target: Option<&str>) {
        let (name, color) = if target.is_some() {
            (&self.edit_new_name, &self.edit_color_hex)
        } else {
            (&self.create_box_name, &self.create_box_color)
        };
        let name = name.trim().to_string();
        let color = color.trim().to_string();
        if let Err(message) = sandboxie::validate_box_name_for_manage(&name) {
            self.modal = ModalState::Alert {
                title: "名称格式提示".into(),
                message,
            };
        } else if !sandboxie::is_valid_hex_color(&color) {
            self.modal = ModalState::Alert {
                title: "颜色格式提示".into(),
                message: "请输入 6 位 Hex 颜色，例如 #00cc66。".into(),
            };
        } else {
            self.run_privileged_action(
                ctx,
                PrivilegedActionReq {
                    action: if target.is_some() {
                        "edit-box"
                    } else {
                        "create-box"
                    },
                    box_name: Some(target.unwrap_or(&name)),
                    new_name: target.map(|_| name.as_str()),
                    border_color: Some(&color),
                    delete_files: false,
                    close_running: false,
                },
            );
        }
    }

    fn agent_presets(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        for preset in BUILTIN_PRESETS {
            let mut paths = egui::collapsing_header::CollapsingState::load_with_default_open(
                ctx,
                ui.make_persistent_id(("paths", preset.id)),
                false,
            );
            row_frame(ui, |ui| {
                let mut enabled = self.cfg.is_agent_enabled(preset.id);
                if ui
                    .checkbox(&mut enabled, preset.name)
                    .on_hover_text(preset.summary)
                    .changed()
                {
                    if !enabled && self.cfg.enabled_agents.len() <= 1 {
                        self.status_text = "至少保留启用 1 个 Agent 预设。".into();
                    } else {
                        self.mutate_and_save_cfg(
                            ctx,
                            |c| c.set_agent_enabled(preset.id, enabled),
                            format!("已更新 {}，请同步配置。", preset.name),
                            Some(false),
                        );
                    }
                }
                if self.cfg.is_agent_enabled(preset.id) {
                    let found = preset
                        .targets
                        .iter()
                        .filter(|t| self.target_detected(t.id))
                        .count();
                    if found == preset.targets.len() {
                        pill_badge(ui, "已检测", RUNNING);
                    } else {
                        pill_badge(
                            ui,
                            &format!("已检测 {found}/{}", preset.targets.len()),
                            WARNING,
                        );
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if paths.is_open() {
                        "路径 ▴"
                    } else {
                        "路径 ▾"
                    };
                    if ui_btn_compact(ui, label, BtnVariant::Ghost, true).clicked() {
                        paths.toggle(ui);
                    }
                });
            });
            paths.show_body_unindented(ui, |ui| {
                tray(ui, |ui| {
                    for target in preset.targets {
                        ui.horizontal_wrapped(|ui| {
                            let label = ui.label(target.label);
                            if target.id == "gpt_desktop" {
                                label.on_hover_text("桌面端与 CLI 共用沙盒账号。若 MSIX 受 AppContainer 限制，可指定解包版 ChatGPT.exe 或使用 Codex CLI。");
                            }
                            let path = self.resolved_target_exes.get(target.id).and_then(Option::as_ref);
                            let custom = self.cfg.custom_tool_paths.get(target.id);
                            if let Some(p) = path {
                                ui.weak(p.display().to_string());
                            } else {
                                ui.colored_label(WARNING_TEXT, "未检测到路径");
                            }
                            if ui_btn_compact(ui, "浏览…", BtnVariant::Secondary, true).clicked() {
                                let dialog = rfd::FileDialog::new().set_title(format!("选择 {}", target.label));
                                let dialog = match target.kind {
                                    TargetKind::ElectronGui { .. } => dialog.add_filter("Executable", &["exe"]),
                                    TargetKind::TerminalCli => dialog.add_filter("CLI", &["exe", "cmd", "bat"]),
                                };
                                if let Some(file) = dialog.pick_file() {
                                    self.set_tool_path(ctx, target.id, Some(file.to_string_lossy().into_owned()));
                                }
                            } else if custom.is_some() && ui_btn_compact(ui, "恢复自动探测", BtnVariant::Secondary, true).clicked() {
                                self.set_tool_path(ctx, target.id, None);
                            }
                        });
                    }
                });
            });
        }
    }

    fn set_tool_path(&mut self, ctx: &egui::Context, id: &str, path: Option<String>) {
        if self.mutate_and_save_cfg(
            ctx,
            |cfg| {
                cfg.custom_tool_paths.remove(id);
                if let Some(path) = path {
                    cfg.custom_tool_paths.insert(id.into(), path);
                }
            },
            "已更新工具路径。".into(),
            Some(false),
        ) {
            self.resolved_target_exes
                .insert(id.into(), self.cfg.resolve_target_exe(id));
        }
    }

    fn basic_paths(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let pending = self.pending_vault_codex_login.is_some();
        egui::Grid::new("paths_grid").show(ui, |ui| {
            for (label, value, file) in [
                ("Sandboxie-Plus 目录", &mut self.path_sbie_dir, false),
                ("兜底沙盒根目录", &mut self.path_root_dir, false),
                ("Chrome 路径", &mut self.path_chrome_exe, true),
            ] {
                ui.label(label);
                let enabled = file || !pending;
                ui.add_enabled(
                    enabled,
                    text_input(value).desired_width(470.0),
                );
                if ui_btn_enabled(ui, "浏览…", BtnVariant::Secondary, enabled).clicked() {
                    let dialog = rfd::FileDialog::new().set_title(label);
                    if file {
                        if let Some(p) = dialog.add_filter("Executable", &["exe"]).pick_file() {
                            *value = p.to_string_lossy().into_owned();
                        }
                    } else if let Some(p) = dialog.pick_folder() {
                        *value = sandboxie::normalize_windows_dir_path(&p.to_string_lossy());
                    }
                }
                ui.end_row();
            }
        });
        if ui_btn(ui, "保存路径", BtnVariant::Primary).clicked() {
            let sbie = sandboxie::normalize_windows_dir_path(&self.path_sbie_dir);
            let root = sandboxie::normalize_windows_dir_path(&self.path_root_dir);
            if pending
                && (!sbie.eq_ignore_ascii_case(&self.cfg.sandboxie_dir)
                    || !root.eq_ignore_ascii_case(&self.cfg.sandbox_root_dir))
            {
                self.status_text = "登录期间禁止修改 Sandboxie 或沙盒根目录。".into();
                return;
            }
            let chrome = self.path_chrome_exe.trim().to_string();
            self.mutate_and_save_cfg(
                ctx,
                |cfg| {
                    cfg.sandboxie_dir = sbie;
                    cfg.sandbox_root_dir = root;
                    cfg.chrome_exe = chrome;
                },
                "已保存基础路径。".into(),
                Some(true),
            );
        }
    }
}

fn nonempty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.into())
}

fn color_dot(ui: &mut egui::Ui, hex: &str) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 12.0), egui::Sense::hover());
    ui.painter()
        .circle_filled(r.center(), 4.5, parse_hex_color32(hex));
}

fn text_input(value: &mut String) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(value)
        .margin(Margin::symmetric(9, 4))
        .min_size(vec2(0.0, 30.0))
        .vertical_align(egui::Align::Center)
}

fn box_fields(ui: &mut egui::Ui, id: &str, name: &mut String, color: &mut String) {
    ui.label("名称");
    ui.add(
        text_input(name)
            .desired_width(150.0)
            .hint_text("例如 work_box"),
    );
    ui.label("颜色");
    color_dot(ui, color);
    egui::ComboBox::from_id_salt(id)
        .width(128.0)
        .truncate()
        .selected_text(color_label(color))
        .show_ui(ui, |ui| {
            for &(hex, label) in COLOR_PRESETS {
                ui.selectable_value(color, hex.into(), format!("{hex} {label}"));
            }
        });
    ui.add(text_input(color).desired_width(74.0));
}

fn profile_combo(ui: &mut egui::Ui, id: &str, label: String, list: impl FnOnce(&mut egui::Ui)) {
    // ComboBox::width is a minimum. Bound the child so a long label cannot push Apply off-screen.
    let width = (ui.available_width() - 72.0).clamp(100.0, 350.0);
    ui.allocate_ui(vec2(width, 30.0), |ui| {
        egui::ComboBox::from_id_salt(id)
            .width(width)
            .truncate()
            .selected_text(&label)
            .show_ui(ui, list)
            .response
            .on_hover_text(label);
    });
}

fn chrome_combo(
    ui: &mut egui::Ui,
    profiles: &[ChromeProfileInfo],
    selected: &mut String,
    default: &str,
) {
    let label = if selected.is_empty() {
        default.to_string()
    } else {
        profiles
            .iter()
            .find(|p| p.dir_name == *selected)
            .map(ChromeProfileInfo::label)
            .unwrap_or_else(|| selected.clone())
    };
    profile_combo(ui, default, label, |ui| {
        ui.selectable_value(selected, String::new(), default);
        for p in profiles {
            ui.selectable_value(selected, p.dir_name.clone(), p.label());
        }
    });
}

impl BoxManagerApp {

    fn ui_modals(&mut self, ctx: &egui::Context) {
        let modal = self.modal.clone();
        match modal {
            ModalState::None => {}
            ModalState::ConfirmUpdateConflicts(step) => self.update_conflicts(ctx, step),
            ModalState::ConfirmCloseRunningSync { running_names } => {
                egui::Window::new("检测到正在运行的托管沙盒存在旧影子目录")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(470.0);
                        ui.label(format!(
                            "以下正在运行的沙盒中仍有旧影子目录：\n[{}]\n\n是否先自动关闭这些沙盒窗口，再执行彻底同步与无损隔离区迁移？\n（影子文件将整体移入各自沙盒的 _agbm_quarantine 隔离区，缺失文件自动补回宿主机，冲突文件绝不覆盖宿主机）",
                            running_names.join(", ")
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui_btn(
                                ui,
                                "自动关闭并彻底同步",
                                BtnVariant::Primary,
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.run_privileged_action(
                                    ctx,
                                    PrivilegedActionReq {
                                        action: "sync-all",
                                        box_name: None,
                                        new_name: None,
                                        border_color: None,
                                        delete_files: false,
                                        close_running: true,
                                    },
                                );
                            }
                            if ui_btn(
                                ui,
                                "仅同步配置(不关闭)",
                                BtnVariant::Secondary,
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.run_privileged_action(
                                    ctx,
                                    PrivilegedActionReq {
                                        action: "sync-all",
                                        box_name: None,
                                        new_name: None,
                                        border_color: None,
                                        delete_files: false,
                                        close_running: false,
                                    },
                                );
                            }
                            if ui_btn(ui, "取消", BtnVariant::Secondary)
                                .clicked()
                            {
                                self.modal = ModalState::None;
                            }
                        });
                    });
            }
            ModalState::ConfirmDeleteBox { target } => {
                egui::Window::new("确认删除沙盒")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(460.0);
                        ui.label(format!(
                            "确定要删除沙盒 [{target}] 吗？\n\n· 仅删配置（保留数据）：从 Sandboxie.ini 和托管名单移除，保留沙盒数据文件夹；不会强行关闭运行中的程序（若沙盒仍在运行需先手动关闭）\n· 删除并清空数据：先自动终止该沙盒内所有运行中进程，再删除配置及沙盒数据目录（会清除该账号登录态与隔离区）"
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui_btn(
                                ui,
                                "删除并清空数据",
                                BtnVariant::Danger,
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.run_privileged_action(
                                    ctx,
                                    PrivilegedActionReq {
                                        action: "delete-box",
                                        box_name: Some(&target),
                                        new_name: None,
                                        border_color: None,
                                        delete_files: true,
                                        close_running: false,
                                    },
                                );
                            }
                            if ui_btn(
                                ui,
                                "仅删配置(保留数据)",
                                BtnVariant::Primary,
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.run_privileged_action(
                                    ctx,
                                    PrivilegedActionReq {
                                        action: "delete-box",
                                        box_name: Some(&target),
                                        new_name: None,
                                        border_color: None,
                                        delete_files: false,
                                        close_running: false,
                                    },
                                );
                            }
                            if ui_btn(ui, "取消", BtnVariant::Secondary)
                                .clicked()
                            {
                                self.modal = ModalState::None;
                            }
                        });
                    });
            }
            ModalState::ConfirmStartSbieSvc => {
                egui::Window::new("Sandboxie 服务未就绪")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(420.0);
                        ui.label("检测到 Sandboxie 服务 (SbieSvc) 尚未运行，无法直接启动沙盒。\n是否立即打开 Sandboxie-Plus 主面板 (SandMan.exe) 加载驱动？");
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui_btn(
                                ui,
                                "打开 SandMan.exe",
                                BtnVariant::Primary,
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.launch_sandman();
                            }
                            if ui_btn(ui, "取消", BtnVariant::Secondary)
                                .clicked()
                            {
                                self.modal = ModalState::None;
                            }
                        });
                    });
            }
            ModalState::ConfirmResetCorruptConfig => {
                if self.cfg.load_error.is_none()
                    || self.in_sandbox
                    || self.pending_vault_codex_login.is_some()
                {
                    self.modal = ModalState::None;
                    return;
                }
                egui::Window::new("确认重置损坏的 config.json")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(460.0);
                        let bak_hint = match self.cfg.load_backup_path.as_ref().filter(|p| p.is_file()) {
                            Some(p) => format!("已核实原损坏文件备份位于：\n{}", p.display()),
                            None => "当前尚未生成本次损坏的核实备份；点击「确认重置」时程序会先现场备份原文件，备份失败将拒绝覆盖。".to_string(),
                        };
                        ui.label(format!(
                            "{bak_hint}\n\n确认用默认配置覆盖当前 config.json 并解除写入保护吗？"
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui_btn_enabled(
                                ui,
                                "确认重置",
                                BtnVariant::Danger,
                                !self.in_sandbox
                                    && !self.is_config_locked()
                                    && self.pending_vault_codex_login.is_none()
                                    && self.cfg.load_error.is_some(),
                            )
                            .clicked()
                            {
                                if self.reject_if_in_sandbox("重置损坏配置文件")
                                    || self.is_config_locked()
                                    || self.pending_vault_codex_login.is_some()
                                    || self.cfg.load_error.is_none()
                                {
                                    self.modal = ModalState::None;
                                    return;
                                }
                                match AppConfig::reset_corrupt_config_safely(
                                    &self.cfg_path,
                                    self.cfg.load_backup_path.as_deref(),
                                ) {
                                    Ok((fresh_cfg, bak_opt)) => {
                                        self.bump_config_epoch();
                                        self.cfg = fresh_cfg;
                                        let bak_msg = bak_opt
                                            .map(|p| format!("（原文件备份：{}）", p.display()))
                                            .unwrap_or_default();
                                        self.status_text = format!(
                                            "已重置 config.json，托管名单为空，请按需手动纳管{bak_msg}。"
                                        );
                                        self.spawn_refresh(ctx, true);
                                    }
                                    Err(e) => {
                                        self.status_text = format!("重置失败（已保留损坏保护）：{e}");
                                        self.modal = ModalState::Alert {
                                            title: "重置配置失败".to_string(),
                                            message: format!(
                                                "为防止数据丢失，已中止覆盖且保留损坏写入保护：\n{e}"
                                            ),
                                        };
                                        return;
                                    }
                                }
                                self.modal = ModalState::None;
                            }
                            if ui_btn(ui, "取消", BtnVariant::Secondary)
                                .clicked()
                            {
                                self.modal = ModalState::None;
                            }
                        });
                    });
            }
            ModalState::ConfirmResetBoxAuth { target } => {
                if self.in_sandbox
                    || self.is_config_locked()
                    || self.last_reload_error.is_some()
                    || self.login_occupies(&target)
                {
                    self.modal = ModalState::None;
                    return;
                }
                egui::Window::new("确认重置沙盒 Antigravity / Gemini 登录态")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(480.0);
                        ui.label(format!(
                            "将先核验隔离规则，未通过时请先点击右上角「同步配置」。\n\n1. 关闭沙盒 [{target}] 内的进程\n2. 清除 app_storage.json 中的登录账号、credential-user-scope、统一会话标记、Gemini 登录文件及其临时副本。保留其他设置，损坏的 JSON 会移出备份\n3. 在沙盒内重新隔断 Antigravity 和 Gemini 凭据，包括 Unified Session\n4. 重新应用已绑定的 Chrome Profile\n\n确认重置 [{target}] 的 Antigravity / Gemini 登录态吗？"
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui_btn_enabled(
                                ui,
                                "确认重置",
                                BtnVariant::Warning,
                                !self.in_sandbox
                                    && !self.is_config_locked()
                                    && self.last_reload_error.is_none(),
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.trigger_reset_box_auth(ctx, target);
                            }
                            if ui_btn(ui, "取消", BtnVariant::Secondary)
                                .clicked()
                            {
                                self.modal = ModalState::None;
                            }
                        });
                    });
            }
            ModalState::ConfirmResetBoxGptAuth { target } => {
                if self.in_sandbox
                    || self.is_config_locked()
                    || self.last_reload_error.is_some()
                    || self.login_occupies(&target)
                {
                    self.modal = ModalState::None;
                    return;
                }
                egui::Window::new("确认重置沙盒 GPT / Codex 登录态")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(500.0);
                        ui.label(format!(
                            "即将对沙盒 [{target}] 执行以下操作（绝不影响宿主机或其他沙盒）：\n1. 核验 Sandboxie.ini 隔离规则（未同步或含冲突 OpenFilePath 将安全中止），并停止该沙盒运行中进程\n2. 在沙盒内部写入 OpenAI/ChatGPT/Codex Windows 凭据隔断标记\n3. 在沙盒内部对 .codex\\auth.json、models_cache.json、.codex-global-state*、app-server-daemon 等凭据与状态文件写入隔断删除标记（阻断透读宿主机账号）\n4. 清理该沙盒内的桌面端会话缓存（%AppData%\\Codex|ChatGPT|OpenAI 及 MSIX 会话/Cookie 目录），完整保留共享 AGENTS.md、config.toml、Skills、Rules、Plugins、历史会话与 helper 二进制\n5. 重新向沙盒注册表写入当前绑定的 Chrome Profile\n\n确认重置 [{target}] 的 GPT / Codex 登录态吗？"
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui_btn_enabled(
                                ui,
                                "确认重置",
                                BtnVariant::Warning,
                                !self.in_sandbox
                                    && !self.is_config_locked()
                                    && self.last_reload_error.is_none(),
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.trigger_reset_box_gpt_auth(ctx, target);
                            }
                            if ui_btn(ui, "取消", BtnVariant::Secondary)
                                .clicked()
                            {
                                self.modal = ModalState::None;
                            }
                        });
                    });
            }
            ModalState::ConfirmDeleteCodexProfile { profile_id } => {
                if self.in_sandbox || self.is_config_locked() {
                    self.modal = ModalState::None;
                    return;
                }
                let display_name = self
                    .cfg
                    .get_codex_profile_display_name(&profile_id)
                    .to_string();
                let profile_desc = if display_name != profile_id {
                    format!("[{display_name}]（档案 ID: {profile_id}）")
                } else {
                    format!("[{profile_id}]")
                };
                egui::Window::new("确认删除 Codex 认证档案")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(440.0);
                        ui.label(format!(
                            "确定从档案库删除 Codex 认证档案 {profile_desc} 吗？\n\n• 指向该档案的沙盒/宿主机绑定引用将自动解除\n• 不会删除宿主机或沙盒中当前已生效的 .codex\\auth.json 文件"
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui_btn_enabled(
                                ui,
                                "确认删除",
                                BtnVariant::Danger,
                                !self.in_sandbox && !self.is_config_locked(),
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.trigger_delete_codex_profile(ctx, profile_id);
                            }
                            if ui_btn(ui, "取消", BtnVariant::Secondary)
                                .clicked()
                            {
                                self.modal = ModalState::None;
                            }
                        });
                    });
            }
            ModalState::ConfirmToggleAntigravityProtocol { currently_blocked } => {
                if self.in_sandbox || self.is_config_locked() {
                    self.modal = ModalState::None;
                    return;
                }
                let title = if currently_blocked {
                    "确认恢复宿主机 antigravity:// 协议"
                } else {
                    "确认屏蔽宿主机 antigravity:// 自动唤起"
                };
                egui::Window::new(title)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(480.0);
                        if currently_blocked {
                            ui.label("即将从备份（或检测到的 Antigravity.exe 路径）恢复当前用户的 HKCU\\Software\\Classes\\antigravity\\shell\\open\\command。\n\n确认恢复吗？");
                        } else {
                            ui.label("即将备份当前用户的 HKCU\\Software\\Classes\\antigravity\\shell\\open\\command，并将其改为由 AgentBox 静默吞掉：\n• 解决沙盒内 OAuth 登录成功后宿主机 Chrome 回调 antigravity://oauth-success/ 时意外在沙盒外打开宿主机反重力的问题\n• 若原 HKCU 下无配置，可在下方随时一键恢复\n\n确认执行吗？");
                        }
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            let confirm_label = if currently_blocked { "确认恢复" } else { "确认屏蔽" };
                            if ui_btn_enabled(
                                ui,
                                confirm_label,
                                BtnVariant::Primary,
                                !self.in_sandbox && !self.is_config_locked(),
                            )
                            .clicked()
                            {
                                let res = if currently_blocked {
                                    let fallback = self.cfg.resolve_target_exe("ag_agent");
                                    winapi::restore_host_antigravity_protocol(fallback.as_deref())
                                } else {
                                    std::env::current_exe()
                                        .map_err(|e| format!("获取 AgentBox.exe 路径失败: {e}"))
                                        .and_then(|exe| winapi::block_host_antigravity_protocol(&exe))
                                };
                                match res {
                                    Ok(msg) => self.status_text = msg,
                                    Err(e) => self.status_text = e,
                                }
                                self.antigravity_protocol_blocked =
                                    winapi::is_antigravity_protocol_blocked();
                                self.modal = ModalState::None;
                            }
                            if ui_btn(ui, "取消", BtnVariant::Secondary)
                                .clicked()
                            {
                                self.modal = ModalState::None;
                            }
                        });
                    });
            }
            ModalState::Alert { title, message } => {
                egui::Window::new(&title)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(460.0);
                        egui::ScrollArea::vertical()
                            .max_height(420.0)
                            .show(ui, |ui| {
                                ui.label(&message);
                            });
                        ui.add_space(12.0);
                        if ui_btn(ui, "确定", BtnVariant::Primary).clicked() {
                            self.modal = ModalState::None;
                        }
                    });
            }
        }
    }
}

fn surface(ui: &mut egui::Ui, bg: Color32, margin: Margin, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(bg)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(if bg == BG_SURFACE { 10 } else { 8 })
        .inner_margin(margin)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

fn card_frame(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    surface(ui, BG_SURFACE, Margin::same(14), body);
}

fn tray(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    surface(ui, BG_RECESSED, Margin::same(12), body);
}

fn row_frame(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    surface(ui, BG_ELEVATED, Margin::symmetric(10, 7), |ui| {
        ui.spacing_mut().interact_size.y = 26.0;
        ui.horizontal(body);
    });
}

fn collapsible_card(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    title: impl Into<egui::WidgetText>,
    open: bool,
    body: impl FnOnce(&mut egui::Ui),
) {
    card_frame(ui, |ui| {
        egui::CollapsingHeader::new(title)
            .id_salt(id)
            .default_open(open)
            .show(ui, body)
            .header_response
            .on_hover_cursor(egui::CursorIcon::PointingHand);
    });
}

fn warning_banner(ui: &mut egui::Ui, tint: Tint, msg: &str) {
    egui::Frame::NONE
        .fill(tint.bg)
        .stroke(Stroke::new(1.0, tint.border))
        .corner_radius(8)
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.colored_label(tint.text, msg);
        });
}

fn section_title(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(
        egui::RichText::new(title)
            .size(14.0)
            .strong()
            .color(TEXT_PRIMARY),
    );
    if !subtitle.is_empty() {
        ui.label(egui::RichText::new(subtitle).size(11.5).color(TEXT_MUTED));
    }
}

fn pill_badge(ui: &mut egui::Ui, text: &str, tint: Tint) {
    egui::Frame::NONE
        .fill(tint.bg)
        .stroke(Stroke::new(1.0, tint.border))
        .corner_radius(12)
        .outer_margin(Margin::symmetric(
            0,
            if ui.spacing().interact_size.y < 30.0 {
                2
            } else {
                4
            },
        ))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(egui::RichText::new(text).small().color(tint.text))
                    .truncate()
                    .selectable(false),
            )
            .on_hover_text(text);
        });
}

fn widget(fill: Color32, border: Color32, text: Color32) -> egui::style::WidgetVisuals {
    egui::style::WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: Stroke::new(1.0, border),
        corner_radius: CornerRadius::same(7),
        fg_stroke: Stroke::new(1.0, text),
        expansion: 0.0,
    }
}

fn ui_btn(ui: &mut egui::Ui, label: &str, variant: BtnVariant) -> egui::Response {
    ui_btn_enabled(ui, label, variant, true)
}

fn ui_btn_compact(
    ui: &mut egui::Ui,
    label: &str,
    variant: BtnVariant,
    enabled: bool,
) -> egui::Response {
    button(ui, label, variant, enabled, true)
}

fn ui_btn_enabled(
    ui: &mut egui::Ui,
    label: &str,
    variant: BtnVariant,
    enabled: bool,
) -> egui::Response {
    button(ui, label, variant, enabled, false)
}

fn button(
    ui: &mut egui::Ui,
    label: &str,
    variant: BtnVariant,
    enabled: bool,
    compact: bool,
) -> egui::Response {
    use BtnVariant::*;
    let enabled = enabled && ui.is_enabled();
    let padding = if compact {
        vec2(9.0, 3.0)
    } else {
        ui.spacing().button_padding
    };
    let height = if compact { 26.0 } else { 30.0 };
    let draw = |ui: &mut egui::Ui| {
        ui.spacing_mut().button_padding = padding;
        ui.spacing_mut().interact_size.y = height;
        let w = &mut ui.visuals_mut().widgets;
        if !enabled {
            w.inactive = widget(BG_RECESSED, BORDER_SUBTLE, TEXT_DISABLED);
        } else {
            let mut solid = |colors: [[u8; 3]; 3]| {
                let [base, hover, active] = colors.map(|[r, g, b]| Color32::from_rgb(r, g, b));
                w.inactive = widget(base, hover, TEXT_PRIMARY);
                w.hovered = widget(hover, hover, Color32::WHITE);
                w.active = widget(active, base, TEXT_PRIMARY);
            };
            match variant {
                Secondary => {}
                Ghost => {
                    w.inactive = widget(Color32::TRANSPARENT, Color32::TRANSPARENT, TEXT_SECONDARY);
                }
                DangerSubtle => {
                    w.inactive = widget(ERROR.bg, ERROR.border, ERROR.text);
                    w.hovered = widget(
                        Color32::from_rgb(76, 30, 38),
                        Color32::from_rgb(192, 71, 84),
                        TEXT_PRIMARY,
                    );
                    w.active = widget(Color32::from_rgb(92, 34, 44), ERROR.border, ERROR.text);
                }
                Primary => solid([[37, 99, 235], [59, 130, 246], [29, 78, 216]]),
                Teal => solid([[13, 148, 136], [20, 184, 166], [15, 118, 110]]),
                Warning => solid([[180, 83, 9], [217, 119, 6], [146, 64, 14]]),
                Danger => solid([[185, 28, 28], [220, 38, 38], [153, 27, 27]]),
            }
        }
        ui.add_enabled(
            enabled,
            egui::Button::new(label).wrap_mode(egui::TextWrapMode::Extend),
        )
    };
    // A plain scope starts after the previous item, even when this button needs a new line.
    let response = if ui.layout().main_wrap() {
        let font = egui::TextStyle::Button.resolve(ui.style());
        let width = ui
            .painter()
            .layout_no_wrap(label.into(), font, TEXT_PRIMARY)
            .size()
            .x;
        ui.allocate_ui(vec2(width + 2.0 * padding.x, height), draw)
    } else {
        ui.scope(draw)
    }
    .inner;
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

fn segments<T: Copy + PartialEq>(ui: &mut egui::Ui, current: &mut T, choices: &[(T, &str)]) {
    egui::Frame::NONE
        .fill(BG_BASE)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(9)
        .inner_margin(3)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for &(value, label) in choices {
                    let variant = if value == *current {
                        BtnVariant::Secondary
                    } else {
                        BtnVariant::Ghost
                    };
                    if ui_btn(ui, label, variant).clicked() {
                        *current = value;
                    }
                }
            });
        });
}

fn parse_hex_color32(hex: &str) -> egui::Color32 {
    if sandboxie::is_valid_hex_color(hex) {
        let r = u8::from_str_radix(&hex[1..3], 16).unwrap_or(0);
        let g = u8::from_str_radix(&hex[3..5], 16).unwrap_or(204);
        let b = u8::from_str_radix(&hex[5..7], 16).unwrap_or(102);
        return egui::Color32::from_rgb(r, g, b);
    }
    egui::Color32::from_rgb(0, 204, 102)
}

fn color_label(hex: &str) -> String {
    for (h, name) in COLOR_PRESETS {
        if h.eq_ignore_ascii_case(hex) {
            return format!("{h} {name}");
        }
    }
    format!("{hex} 自定义")
}

fn setup_chinese_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyhl.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
    ];
    for path in candidates {
        if let Ok(data) = std::fs::read(path) {
            fonts.font_data.insert(
                "cn_sys".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(data)),
            );
            if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                fam.insert(0, "cn_sys".to_owned());
            }
            if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                fam.push("cn_sys".to_owned());
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
}

fn setup_dark_style(ctx: &egui::Context) {
    use egui::{FontId, TextStyle};
    ctx.style_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, FontId::proportional(17.5)),
            (TextStyle::Body, FontId::proportional(13.5)),
            (TextStyle::Button, FontId::proportional(13.0)),
            (TextStyle::Small, FontId::proportional(11.5)),
            (TextStyle::Monospace, FontId::monospace(12.5)),
        ]
        .into();
        let spacing = &mut style.spacing;
        spacing.item_spacing = vec2(8.0, 8.0);
        spacing.button_padding = vec2(12.0, 5.5);
        spacing.interact_size = vec2(40.0, 30.0);
        spacing.combo_height = 260.0;
        spacing.menu_margin = Margin::same(6);
        spacing.menu_spacing = 4.0;
        spacing.window_margin = Margin::same(18);
        spacing.indent = 16.0;
        spacing.icon_width = 16.0;
        spacing.icon_spacing = 6.0;
        spacing.scroll = egui::style::ScrollStyle::thin();

        style.visuals = egui::Visuals::dark();
        let v = &mut style.visuals;
        v.window_fill = BG_SURFACE;
        v.panel_fill = BG_BASE;
        v.extreme_bg_color = BG_RECESSED;
        v.faint_bg_color = Color32::from_rgb(23, 28, 39);
        v.window_corner_radius = CornerRadius::same(12);
        v.window_stroke = Stroke::new(1.0, BORDER_CONTROL);
        v.menu_corner_radius = CornerRadius::same(8);
        v.window_shadow = egui::epaint::Shadow {
            offset: [0, 8],
            blur: 28,
            spread: 2,
            color: Color32::from_black_alpha(100),
        };
        v.popup_shadow = egui::epaint::Shadow {
            offset: [0, 4],
            blur: 16,
            spread: 1,
            color: Color32::from_black_alpha(88),
        };
        v.widgets.noninteractive = widget(BG_SURFACE, BORDER_SUBTLE, TEXT_SECONDARY);
        v.widgets.inactive = widget(BG_ELEVATED, BORDER_CONTROL, TEXT_PRIMARY);
        v.widgets.hovered = widget(BG_HOVER, BORDER_HOVER, TEXT_PRIMARY);
        v.widgets.active = widget(BG_ACTIVE, BORDER_FOCUS, TEXT_PRIMARY);
        v.widgets.open = widget(BG_ROW_SELECTED, BORDER_FOCUS, TEXT_PRIMARY);
        v.selection.bg_fill = Color32::from_rgb(34, 67, 118);
        v.selection.stroke = Stroke::new(1.0, BORDER_FOCUS);
    });
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum QuotaFilter {
    #[default]
    All,
    Antigravity,
    Codex,
    ClaudeCode,
}

impl QuotaFilter {
    fn provider(self) -> Option<Provider> {
        match self {
            Self::All => None,
            Self::Antigravity => Some(Provider::Antigravity),
            Self::Codex => Some(Provider::Codex),
            Self::ClaudeCode => Some(Provider::ClaudeCode),
        }
    }

    fn matches(self, provider: Provider) -> bool {
        self.provider().is_none_or(|p| p == provider)
    }
}

enum QuotaEvent {
    ItemStarted {
        key: String,
        identity_fingerprint: String,
    },
    ItemFinished {
        key: String,
        identity_fingerprint: String,
        state: QuotaState,
    },
    BatchFinished,
}

struct QuotaBatchReq {
    id: u64,
    targets: Vec<(String, String, AccountTarget)>,
    qctx: QuotaQueryContext,
    cancel: Arc<AtomicBool>,
    ctx: egui::Context,
}

#[derive(Default)]
struct QuotaCoordinatorSlot {
    pending: Option<QuotaBatchReq>,
    shutdown: bool,
}

struct Quotas {
    items: Vec<QuotaItem>,
    filter: QuotaFilter,
    active_batch_filter: QuotaFilter,
    cancel: Arc<AtomicBool>,
    queue: Arc<(Mutex<QuotaCoordinatorSlot>, Condvar)>,
    coordinator_started: bool,
    running: bool,
    completed: usize,
    total: usize,
}

impl Default for Quotas {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            filter: QuotaFilter::All,
            active_batch_filter: QuotaFilter::All,
            cancel: Arc::new(AtomicBool::new(false)),
            queue: Arc::new((Mutex::new(QuotaCoordinatorSlot::default()), Condvar::new())),
            coordinator_started: false,
            running: false,
            completed: 0,
            total: 0,
        }
    }
}

impl Drop for Quotas {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        let (slot, wake) = &*self.queue;
        if let Ok(mut guard) = slot.lock() {
            guard.shutdown = true;
            guard.pending = None;
            wake.notify_all();
        }
    }
}

fn run_quota_coordinator(
    queue: Arc<(Mutex<QuotaCoordinatorSlot>, Condvar)>,
    tx: Sender<(u64, QuotaEvent)>,
) {
    loop {
        let req = {
            let (slot, wake) = &*queue;
            let Ok(mut guard) = slot.lock() else {
                break;
            };
            while guard.pending.is_none() && !guard.shutdown {
                guard = match wake.wait(guard) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
            if guard.shutdown {
                break;
            }
            guard.pending.take()
        };
        let Some(req) = req else {
            continue;
        };
        let QuotaBatchReq {
            id,
            targets,
            qctx,
            cancel,
            ctx,
        } = req;
        let send = |event| {
            let _ = tx.send((id, event));
            ctx.request_repaint();
        };
        if cancel.load(Ordering::Relaxed) {
            send(QuotaEvent::BatchFinished);
            continue;
        }
        let query = |key: String, identity_fingerprint: String, target: AccountTarget| {
            send(QuotaEvent::ItemStarted {
                key: key.clone(),
                identity_fingerprint: identity_fingerprint.clone(),
            });
            let result = std::panic::catch_unwind(|| quota::query_target(&qctx, &target, &cancel))
                .unwrap_or_else(|_| {
                    Err(quota::QuotaError::new(
                        QuotaErrorKind::Unsupported,
                        "额度查询异常退出，请重试。",
                    ))
                });
            let state = match result {
                Ok(report) => QuotaState::Ready(report),
                Err(err) => QuotaState::Error {
                    kind: err.kind,
                    message: err.message,
                    checked_at_unix: quota::now_unix_secs(),
                },
            };
            send(QuotaEvent::ItemFinished {
                key,
                identity_fingerprint,
                state,
            });
        };
        let (ag, http): (Vec<_>, Vec<_>) = targets
            .into_iter()
            .partition(|(_, _, target)| target.provider() == Provider::Antigravity);
        // Each pool takes the next account as soon as a worker is free.
        let pools = [(ag, 2), (http, 4)].map(|(items, limit)| {
            let workers = limit.min(items.len());
            (Mutex::new(items.into_iter()), workers)
        });
        thread::scope(|scope| {
            for (pool_queue, workers) in &pools {
                for _ in 0..*workers {
                    scope.spawn(|| {
                        loop {
                            if cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            let next_item = pool_queue.lock().ok().and_then(|mut q| q.next());
                            let Some((key, identity_fingerprint, target)) = next_item else {
                                break;
                            };
                            if cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            query(key, identity_fingerprint, target);
                        }
                    });
                }
            }
        });
        send(QuotaEvent::BatchFinished);
    }
}

impl Quotas {
    fn sync_targets(&mut self, mut items: Vec<QuotaItem>) {
        let mut states: HashMap<_, _> = self
            .items
            .drain(..)
            .map(|i| (i.key, (i.identity_fingerprint, i.state)))
            .collect();
        for item in &mut items {
            if let Some((identity, state)) = states.remove(&item.key)
                && identity == item.identity_fingerprint
            {
                item.state = state;
            }
        }
        self.items = items;
    }

    fn visible(&self) -> impl Iterator<Item = &QuotaItem> {
        self.items
            .iter()
            .filter(|i| self.filter.matches(i.provider))
    }
}

impl BoxManagerApp {
    fn drain_quota_events(&mut self) {
        while let Ok((id, event)) = self.quota_rx.try_recv() {
            if id != self.quota_job_id || !self.quotas.running {
                continue;
            }
            let (key, identity_fingerprint, state, finished) = match event {
                QuotaEvent::ItemStarted {
                    key,
                    identity_fingerprint,
                } => (key, identity_fingerprint, QuotaState::Loading, false),
                QuotaEvent::ItemFinished {
                    key,
                    identity_fingerprint,
                    state,
                } => (key, identity_fingerprint, state, true),
                QuotaEvent::BatchFinished => {
                    self.quotas.running = false;
                    continue;
                }
            };
            if finished {
                self.quotas.completed = (self.quotas.completed + 1).min(self.quotas.total);
            }
            if let Some(item) = self
                .quotas
                .items
                .iter_mut()
                .find(|i| i.key == key && i.identity_fingerprint == identity_fingerprint)
            {
                item.state = state;
            }
        }
    }

    fn cancel_quota_query(&mut self) {
        self.quotas.cancel.store(true, Ordering::Relaxed);
        self.quotas.running = false;
        let (slot, _) = &*self.quotas.queue;
        if let Ok(mut guard) = slot.lock() {
            guard.pending = None;
        }
        for item in &mut self.quotas.items {
            if item.state == QuotaState::Loading {
                item.state = QuotaState::Idle;
            }
        }
    }

    fn trigger_quota_query_all(&mut self, ctx: &egui::Context) {
        if self.quotas.running {
            self.cancel_quota_query();
        }
        let filter = self.quotas.filter;
        self.start_quota_query(ctx, filter, |item| filter.matches(item.provider));
    }

    fn trigger_quota_query_one(&mut self, ctx: &egui::Context, key: &str) {
        if !self.quotas.running {
            let filter = self
                .quotas
                .items
                .iter()
                .find(|i| i.key == key)
                .map(|i| match i.provider {
                    Provider::Antigravity => QuotaFilter::Antigravity,
                    Provider::Codex => QuotaFilter::Codex,
                    Provider::ClaudeCode => QuotaFilter::ClaudeCode,
                })
                .unwrap_or(QuotaFilter::All);
            self.start_quota_query(ctx, filter, |item| item.key == key);
        }
    }

    fn start_quota_query(
        &mut self,
        ctx: &egui::Context,
        batch_filter: QuotaFilter,
        select: impl Fn(&QuotaItem) -> bool,
    ) {
        let mut targets = Vec::new();
        for item in &mut self.quotas.items {
            if select(item) {
                item.state = QuotaState::Loading;
                targets.push((
                    item.key.clone(),
                    item.identity_fingerprint.clone(),
                    item.target.clone(),
                ));
            }
        }
        if targets.is_empty() {
            return;
        }

        if !self.quotas.coordinator_started {
            let queue = self.quotas.queue.clone();
            let tx = self.quota_tx.clone();
            if thread::Builder::new()
                .name("quota-coordinator".into())
                .spawn(move || run_quota_coordinator(queue, tx))
                .is_err()
            {
                self.quotas.running = false;
                let now = quota::now_unix_secs();
                for item in &mut self.quotas.items {
                    if item.state == QuotaState::Loading {
                        item.state = QuotaState::Error {
                            kind: QuotaErrorKind::Network,
                            message: "启动额度查询线程失败，请重试".to_string(),
                            checked_at_unix: now,
                        };
                    }
                }
                return;
            }
            self.quotas.coordinator_started = true;
        }

        self.quota_job_id += 1;
        let id = self.quota_job_id;
        let cancel = Arc::new(AtomicBool::new(false));
        self.quotas.cancel = cancel.clone();
        self.quotas.active_batch_filter = batch_filter;
        self.quotas.running = true;
        self.quotas.completed = 0;
        self.quotas.total = targets.len();
        let qctx = QuotaQueryContext {
            cfg: self.cfg.clone(),
            in_sandbox: self.in_sandbox,
            is_admin: self.is_admin,
            ini_read_error: self.ini_read_error.clone(),
            last_reload_error: self.last_reload_error.clone(),
            active_login_box: match self.pending_vault_codex_login.as_ref() {
                Some(sandboxie::PendingCodexLogin::LegacyBorrowed(s)) => Some(s.runner_box.clone()),
                _ => None,
            },
            security_epoch: self.quota_security_epoch.clone(),
            expected_security_epoch: self.quota_security_epoch.load(Ordering::Acquire),
        };
        let (slot, wake) = &*self.quotas.queue;
        if let Ok(mut guard) = slot.lock() {
            guard.pending = Some(QuotaBatchReq {
                id,
                targets,
                qctx,
                cancel,
                ctx: ctx.clone(),
            });
            wake.notify_one();
        }
    }

    fn ui_tab_quotas(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        use QuotaFilter::*;
        let filters = [All, Antigravity, Codex, ClaudeCode].map(|filter| {
            let label = filter.provider().map_or("全部", Provider::label);
            let count = self
                .quotas
                .items
                .iter()
                .filter(|i| filter.matches(i.provider))
                .count();
            (filter, format!("{label} ({count})"))
        });
        let mut visible = 0;
        ui.horizontal(|ui| {
            segments(
                ui,
                &mut self.quotas.filter,
                &filters.each_ref().map(|(f, s)| (*f, s.as_str())),
            );
            visible = self.quotas.visible().count();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let running = self.quotas.running;
                let query_label = match self.quotas.filter.provider() {
                    Some(p) => format!("查询 {}", p.label()),
                    None => "查询全部".to_string(),
                };
                if ui_btn_enabled(ui, &query_label, BtnVariant::Primary, !running && visible > 0)
                    .clicked()
                {
                    self.trigger_quota_query_all(ctx);
                }
                if running && ui_btn(ui, "取消", BtnVariant::Secondary).clicked() {
                    self.cancel_quota_query();
                }
                let summary = if self.quotas.running {
                    match self.quotas.active_batch_filter.provider() {
                        Some(p) => format!(
                            "查询 {} {}/{}",
                            p.label(),
                            self.quotas.completed,
                            self.quotas.total
                        ),
                        None => format!("查询中 {}/{}", self.quotas.completed, self.quotas.total),
                    }
                } else {
                    let checked = self
                        .quotas
                        .visible()
                        .filter(|i| {
                            matches!(i.state, QuotaState::Ready(_) | QuotaState::Error { .. })
                        })
                        .count();
                    format!("已查 {checked}/{visible}")
                };
                ui.colored_label(TEXT_SECONDARY, summary);
                ui.colored_label(TEXT_MUTED, "按周限额 ↓");
            });
        });
        if self.in_sandbox {
            warning_banner(
                ui,
                WARNING,
                "沙盒内无法跨沙盒查询 Antigravity 额度，仍可使用本地凭据查询 Codex 和 Claude Code。",
            );
        }
        if visible == 0 {
            card_frame(ui, |ui| {
                ui.colored_label(TEXT_SECONDARY, "当前范围内尚未发现可查询额度的账号。");
                if ui_btn(ui, "前往「账号」", BtnVariant::Secondary).clicked() {
                    self.active_tab = ActiveTab::AuthCenter;
                }
            });
            return;
        }

        let now = quota::now_unix_secs();
        let mut refresh = None;
        egui::ScrollArea::vertical()
            .id_salt("account-quotas")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for provider in Provider::ALL {
                    let mut group: Vec<_> = self
                        .quotas
                        .visible()
                        .filter(|i| i.provider == provider)
                        .collect();
                    if group.is_empty() {
                        continue;
                    }
                    group.sort_by_key(|item| quota_weekly_sort_key(item));
                    if self.quotas.filter == QuotaFilter::All {
                        ui.colored_label(TEXT_MUTED, provider.label());
                    }
                    for item in group {
                        if ui
                            .push_id(&item.key, |ui| {
                                quota_card(ui, item, now, !self.quotas.running)
                            })
                            .inner
                        {
                            refresh = Some(item.key.clone());
                        }
                    }
                }
            });
        if let Some(key) = refresh {
            self.trigger_quota_query_one(ctx, &key);
        }
    }
}

fn is_weekly_bucket(bucket: &QuotaBucket) -> bool {
    let label = bucket.label.trim().to_ascii_lowercase();
    label.contains("周") || label.contains("7天") || label.contains("7d") || label.contains("weekly")
}

fn is_primary_weekly_group(provider: Provider, group: &str) -> bool {
    let g = group.trim().to_ascii_lowercase();
    match provider {
        Provider::Antigravity => g == "gemini",
        Provider::Codex => g == "主限额",
        Provider::ClaudeCode => g == "claude",
    }
}

/// Orders accounts by remaining weekly quota descending:
/// 0 = Ready with weekly bucket, 1 = Ready without weekly bucket, 2 = Loading/Idle, 3 = Error.
fn quota_weekly_sort_key(
    item: &QuotaItem,
) -> (u8, std::cmp::Reverse<i32>, std::cmp::Reverse<i32>, &str) {
    let to_bp = |f: f32| {
        let clamped = if f.is_finite() { f.clamp(0.0, 1.0) } else { 0.0 };
        (clamped * 10_000.0).round() as i32
    };
    match &item.state {
        QuotaState::Ready(report) => {
            let weekly: Vec<&QuotaBucket> = report
                .buckets
                .iter()
                .filter(|b| is_weekly_bucket(b))
                .collect();
            if weekly.is_empty() {
                let fallback = report
                    .buckets
                    .iter()
                    .map(|b| to_bp(b.remaining_fraction))
                    .min()
                    .unwrap_or(-1);
                (
                    1,
                    std::cmp::Reverse(fallback),
                    std::cmp::Reverse(-1),
                    item.key.as_str(),
                )
            } else {
                let primary = weekly
                    .iter()
                    .find(|b| is_primary_weekly_group(item.provider, &b.group))
                    .copied()
                    .unwrap_or(weekly[0]);
                let secondary_min = weekly
                    .iter()
                    .map(|b| to_bp(b.remaining_fraction))
                    .min()
                    .unwrap_or(0);
                (
                    0,
                    std::cmp::Reverse(to_bp(primary.remaining_fraction)),
                    std::cmp::Reverse(secondary_min),
                    item.key.as_str(),
                )
            }
        }
        QuotaState::Loading | QuotaState::Idle => (
            2,
            std::cmp::Reverse(-1),
            std::cmp::Reverse(-1),
            item.key.as_str(),
        ),
        QuotaState::Error { .. } => (
            3,
            std::cmp::Reverse(-1),
            std::cmp::Reverse(-1),
            item.key.as_str(),
        ),
    }
}

fn quota_card(ui: &mut egui::Ui, item: &QuotaItem, now: u64, enabled: bool) -> bool {
    let mut refresh = false;
    egui::Frame::NONE
        .fill(BG_SURFACE)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.spacing_mut().interact_size.y = 24.0;
            let (checked, plan) = match &item.state {
                QuotaState::Ready(r) => (Some(r.checked_at_unix), r.plan.as_deref()),
                QuotaState::Error {
                    checked_at_unix, ..
                } => (Some(*checked_at_unix), None),
                _ => (None, None),
            };
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    refresh = ui_btn_compact(ui, "刷新", BtnVariant::Secondary, enabled).clicked();
                    if let Some(ts) = checked {
                        ui.colored_label(TEXT_MUTED, quota::format_checked_age(ts, now));
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let width = ui.available_width();
                        pill_badge(ui, item.provider.short_badge(), NEUTRAL);
                        ui.scope(|ui| {
                            ui.set_max_width(width * 0.25);
                            ui.add(
                                egui::Label::new(egui::RichText::new(&item.title).strong())
                                    .truncate(),
                            )
                            .on_hover_text(&item.title);
                        });
                        ui.scope(|ui| {
                            ui.set_max_width(width * 0.28);
                            short_label(ui, &item.subtitle, TEXT_MUTED);
                        });
                        if let Some(plan) = plan {
                            ui.scope(|ui| {
                                ui.set_max_width(width * 0.15);
                                pill_badge(ui, plan, RUNNING);
                            });
                        }
                        let show_scopes = match item.target {
                            AccountTarget::CodexProfile(_) => !item.bound_scopes.is_empty(),
                            AccountTarget::CodexHost => item.bound_scopes.len() > 1,
                            _ => false,
                        };
                        if show_scopes {
                            pill_badge(
                                ui,
                                &format!("绑定: {}", item.bound_scopes.join(" · ")),
                                NEUTRAL,
                            );
                        }
                    });
                });
            });
            match &item.state {
                QuotaState::Idle => {
                    ui.colored_label(TEXT_MUTED, "尚未查询 · 点击右侧「刷新」或顶部「查询全部」");
                }
                QuotaState::Loading => {
                    ui.colored_label(RUNNING.text, "正在查询额度...");
                }
                QuotaState::Ready(report) => {
                    if report.buckets.is_empty() {
                        ui.colored_label(TEXT_MUTED, "已连通账号，暂无可展示的限额窗口");
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                            for bucket in &report.buckets {
                                quota_bucket_ring(ui, bucket, now);
                            }
                        });
                    }
                    if let Some(note) = &report.extra_note {
                        ui.label(egui::RichText::new(note).small().color(TEXT_MUTED));
                    }
                }
                QuotaState::Error { kind, message, .. } => {
                    let tint = match kind {
                        QuotaErrorKind::TokenExpired
                        | QuotaErrorKind::SandboxBlocked
                        | QuotaErrorKind::Network => ERROR,
                        QuotaErrorKind::NotLoggedIn
                        | QuotaErrorKind::ToolMissing
                        | QuotaErrorKind::RateLimited
                        | QuotaErrorKind::Unsupported => WARNING,
                    };
                    ui.horizontal(|ui| {
                        pill_badge(ui, kind.badge(), tint);
                        ui.add(
                            egui::Label::new(egui::RichText::new(message).color(TEXT_SECONDARY))
                                .wrap(),
                        );
                    });
                }
            }
        });
    refresh
}

fn quota_bucket_ring(ui: &mut egui::Ui, bucket: &QuotaBucket, now: u64) {
    let fraction = if bucket.remaining_fraction.is_finite() {
        bucket.remaining_fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let color = if fraction >= 0.40 {
        RUNNING.text
    } else if fraction >= 0.15 {
        Color32::from_rgb(251, 191, 36)
    } else {
        Color32::from_rgb(248, 113, 113)
    };
    let pct_text = quota::format_remaining_percent(fraction);
    let title = format!("{} · {}", bucket.group, bucket.label);
    let reset_text = bucket
        .reset_at_unix
        .map(|ts| quota::format_reset_countdown(ts, now as i64));

    let pad_x = 8.0;
    let pad_y = 5.0;
    let ring_size = 42.0;
    let gap = 8.0;
    let tile_h = ring_size + pad_y * 2.0;
    let small_size = ui.text_style_height(&egui::TextStyle::Small).min(12.5);
    let title_font = egui::FontId::proportional(small_size);
    let sub_font = egui::FontId::proportional((small_size - 0.5).max(10.5));
    let pct_font = egui::FontId::proportional(10.5);

    let title_galley = ui
        .painter()
        .layout_no_wrap(title.clone(), title_font, TEXT_PRIMARY);
    let reset_galley = reset_text
        .as_deref()
        .map(|s| ui.painter().layout_no_wrap(s.to_string(), sub_font.clone(), TEXT_MUTED));
    let detail_galley = bucket
        .detail
        .as_deref()
        .map(|s| ui.painter().layout_no_wrap(s.to_string(), sub_font, TEXT_MUTED));
    let sub_w = match (&reset_galley, &detail_galley) {
        (Some(r), Some(d)) => r.size().x + 6.0 + d.size().x,
        (Some(r), None) => r.size().x,
        (None, Some(d)) => d.size().x,
        (None, None) => 0.0,
    };
    let has_sub = reset_galley.is_some() || detail_galley.is_some();
    let text_w = title_galley.size().x.max(sub_w);
    let tile_w = (pad_x + ring_size + gap + text_w + pad_x).min(ui.available_width().max(120.0));

    let (tile_rect, resp) = ui.allocate_exact_size(vec2(tile_w, tile_h), egui::Sense::hover());
    let painter = ui.painter_at(tile_rect);

    painter.rect(
        tile_rect,
        CornerRadius::same(6),
        BG_RECESSED,
        Stroke::new(1.0, BORDER_SUBTLE),
        egui::StrokeKind::Inside,
    );

    // Circular ring gauge
    let center = egui::pos2(tile_rect.left() + pad_x + ring_size * 0.5, tile_rect.center().y);
    let stroke_w = 3.8;
    let radius = ring_size * 0.5 - stroke_w * 0.5 - 1.0;
    painter.circle_stroke(center, radius, Stroke::new(stroke_w, BG_ELEVATED));
    if fraction > 0.0 {
        if fraction >= 0.999 {
            painter.circle_stroke(center, radius, Stroke::new(stroke_w, color));
        } else {
            let start_angle = -std::f32::consts::FRAC_PI_2;
            let sweep = fraction * std::f32::consts::TAU;
            let steps = ((sweep / std::f32::consts::TAU) * 40.0).ceil().max(4.0) as usize;
            let points: Vec<egui::Pos2> = (0..=steps)
                .map(|i| {
                    let angle = start_angle + sweep * (i as f32 / steps as f32);
                    center + vec2(angle.cos() * radius, angle.sin() * radius)
                })
                .collect();
            painter.add(egui::Shape::line(points, Stroke::new(stroke_w, color)));
        }
    }
    painter.text(center, egui::Align2::CENTER_CENTER, &pct_text, pct_font, color);

    // Compact label & reset metadata beside the ring, vertically centered
    let text_x = tile_rect.left() + pad_x + ring_size + gap;
    let text_h = if has_sub {
        let sub_h = reset_galley
            .as_ref()
            .or(detail_galley.as_ref())
            .map(|g| g.size().y)
            .unwrap_or(0.0);
        title_galley.size().y + 2.0 + sub_h
    } else {
        title_galley.size().y
    };
    let text_top = tile_rect.center().y - text_h * 0.5;
    let sub_y = text_top + title_galley.size().y + 2.0;
    painter.galley(egui::pos2(text_x, text_top), title_galley, TEXT_PRIMARY);

    let mut sub_x = text_x;
    if let Some(g) = reset_galley {
        let w = g.size().x;
        painter.galley(egui::pos2(sub_x, sub_y), g, TEXT_MUTED);
        sub_x += w + 6.0;
    }
    if let Some(g) = detail_galley {
        painter.galley(egui::pos2(sub_x, sub_y), g, TEXT_MUTED);
    }

    let mut hover = format!("{title}：剩余 {pct_text}");
    if let Some(ref reset) = reset_text {
        hover.push_str(&format!("\n{reset}"));
    }
    if let Some(ref detail) = bucket.detail {
        hover.push_str(&format!("\n{detail}"));
    }
    resp.on_hover_text(hover);
}

type LocalCatalog = Vec<(Target, Result<Detection, String>)>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum UpdatePhase {
    #[default]
    Idle,
    Preparing(Action),
    Confirming,
    Closing(Confirmation),
    Deploying,
    DeploymentUnknown,
    Verifying,
}

impl UpdatePhase {
    fn locks_writes(self) -> bool {
        matches!(
            self,
            Self::Confirming
                | Self::Closing(_)
                | Self::Deploying
                | Self::DeploymentUnknown
                | Self::Verifying
        )
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum UpdateFilter {
    #[default]
    All,
    Available,
    Installed,
    Missing,
}

#[derive(Clone, Debug, Default)]
struct UnknownDeploymentContext {
    target_id: String,
    expected_version: Option<String>,
    started_at: String,
    last_verify_note: Option<String>,
    verified_non_single: bool,
    has_running_conflict: bool,
}

#[derive(Default)]
struct Updates {
    phase: UpdatePhase,
    epoch: u64,
    cancel: Arc<AtomicBool>,
    current: String,
    unknown_ctx: Option<UnknownDeploymentContext>,
    progress: Option<Progress>,
    pending: Vec<Batch>,
    conflicts: Vec<updater::Conflict>,
    rows: Vec<UpdateRow>,
    filter: UpdateFilter,
    expanded: Option<String>,
    last_check: Option<String>,
    sync_required: bool,
    result: String,
    scroll_to_top: bool,
}

struct UpdateRow {
    target: Target,
    local: Result<Detection, String>,
    status: Status,
    release: Option<Release>,
    artifact: Option<updater::Artifact>,
}

fn same_target(a: &Target, b: &Target) -> bool {
    a.id() == b.id()
}

impl UpdateRow {
    fn installed(&self) -> bool {
        matches!(self.local, Ok(Detection::Single(_)))
    }

    fn available(&self) -> bool {
        self.installed()
            && self.status == Status::Available
            && !self
                .release
                .as_ref()
                .is_some_and(|r| matches!(r.method, updater::Method::Archive))
    }

    fn matches(&self, filter: UpdateFilter) -> bool {
        match filter {
            UpdateFilter::All => true,
            UpdateFilter::Available => self.available(),
            UpdateFilter::Installed => matches!(
                self.local,
                Ok(Detection::Single(_) | Detection::Conflict(_))
            ),
            UpdateFilter::Missing => matches!(self.local, Ok(Detection::Missing)),
        }
    }

    fn local_status(&self) -> Status {
        match &self.local {
            Ok(Detection::Missing) => Status::Missing,
            Ok(Detection::Conflict(_)) => Status::InstallConflict,
            Ok(Detection::Single(_)) => Status::Pending,
            Err(e) => Status::Failed(e.clone()),
        }
    }

    fn merge_entry(&mut self, entry: &updater::Entry) {
        let local_changed = if !matches!(
            entry.status(),
            Status::Cancelled | Status::Failed(_) | Status::Pending
        ) || entry.after().is_some()
        {
            let next_local = Ok(entry.after().unwrap_or(entry.local()).clone());
            let changed = self.local != next_local;
            self.local = next_local;
            changed
        } else {
            false
        };
        let mut release_changed = false;
        if let Some(release) = entry.release() {
            let prev_ver = self.release.as_ref().and_then(|r| r.version.as_deref());
            let prev_url = self.release.as_ref().map(|r| r.url.as_str());
            if prev_ver != release.version.as_deref() || prev_url != Some(release.url.as_str()) {
                release_changed = true;
            }
            self.release = Some(release.clone());
        }
        if let Some(a) = entry.artifact() {
            self.artifact = Some(updater::Artifact {
                path: a.path.clone(),
                verification: a.verification,
                subject: a.subject.clone(),
                final_url: a.final_url.clone(),
                digest: a.digest.clone(),
                identity: a.identity,
            });
        } else if local_changed
            || release_changed
            || matches!(
                entry.status(),
                Status::Updated | Status::Missing | Status::InstallConflict
            )
        {
            self.artifact = None;
        }
        self.status = match entry.status() {
            Status::Ready | Status::AwaitingConfirmation | Status::AwaitingForce => {
                if self.has_cache() {
                    Status::Downloaded
                } else {
                    Status::Cancelled
                }
            }
            Status::Cancelled => {
                if matches!(self.local, Ok(Detection::Conflict(_))) {
                    Status::InstallConflict
                } else if self.status == Status::Available
                    || self
                        .release
                        .as_ref()
                        .is_some_and(|r| newer_version(&self.local, r))
                {
                    Status::Available
                } else {
                    Status::Cancelled
                }
            }
            other => other.clone(),
        };
    }

    fn has_cache(&self) -> bool {
        // A package manager verifies its own executable, not a cache file.
        self.artifact
            .as_ref()
            .is_some_and(|a| !a.final_url.is_empty())
    }
}

impl Updates {
    fn merge_catalog(&mut self, catalog: LocalCatalog) {
        let mut old: HashMap<_, _> = self
            .rows
            .drain(..)
            .map(|row| (row.target.id().to_owned(), row))
            .collect();
        self.rows = catalog
            .into_iter()
            .map(|(target, mut local)| {
                if let Some(mut row) = old
                    .remove(target.id())
                    .filter(|row| same_target(&row.target, &target))
                {
                    if let (Ok(Detection::Single(prev)), Ok(Detection::Single(now))) =
                        (&row.local, &mut local)
                        && now.exe_path == prev.exe_path
                        && now.version.is_empty()
                    {
                        now.version.clone_from(&prev.version);
                    }
                    if let (Ok(Detection::Conflict(prev)), Ok(Detection::Conflict(now))) =
                        (&row.local, &mut local)
                    {
                        for copy in now.iter_mut() {
                            if copy.version.is_empty()
                                && let Some(old_copy) = prev.iter().find(|p| {
                                    p.exe_path
                                        .to_string_lossy()
                                        .eq_ignore_ascii_case(&copy.exe_path.to_string_lossy())
                                        && !p.version.is_empty()
                                })
                            {
                                copy.version.clone_from(&old_copy.version);
                            }
                        }
                    }
                    if row.local != local {
                        row.local = local;
                        row.artifact = None;
                        row.status = row.local_status();
                    }
                    row
                } else {
                    let mut row = UpdateRow {
                        target,
                        local,
                        status: Status::Pending,
                        release: None,
                        artifact: None,
                    };
                    row.status = row.local_status();
                    row
                }
            })
            .collect();
    }

    fn selection(&self, action: Action) -> Vec<String> {
        self.rows
            .iter()
            .filter(|row| match action {
                Action::Check => true,
                Action::Deploy => row.available(),
                Action::Download => false,
            })
            .map(|row| row.target.id().to_owned())
            .collect()
    }

    fn current_name(&self) -> String {
        self.rows
            .iter()
            .find(|row| row.target.id() == self.current)
            .map_or_else(|| self.current.clone(), |row| row.target.display_name())
    }
}

enum UpdateEvent {
    Progress(String, Option<Progress>),
    Completed(Vec<Batch>),
    ConfirmationFailed(Vec<Batch>, String),
    Verified {
        catalog: LocalCatalog,
        resolved: HashMap<String, Option<PathBuf>>,
        target_has_running: bool,
    },
    Failed(String),
}

struct UpdateWorkerPanicGuard {
    tx: Sender<(u64, UpdateEvent)>,
    id: u64,
    ctx: egui::Context,
}

impl UpdateWorkerPanicGuard {
    fn send(&self, event: UpdateEvent) {
        let _ = self.tx.send((self.id, event));
        self.ctx.request_repaint();
    }
}

impl Drop for UpdateWorkerPanicGuard {
    fn drop(&mut self) {
        if thread::panicking() {
            self.send(UpdateEvent::Failed(
                "更新线程异常退出，请重新检查本地状态。".into(),
            ));
        }
    }
}

fn confirmation_for(status: &Status) -> Option<Confirmation> {
    match status {
        Status::AwaitingConfirmation => Some(Confirmation::Graceful),
        Status::AwaitingForce => Some(Confirmation::ForceAfterTimeout),
        _ => None,
    }
}

impl BoxManagerApp {
    fn update_blocker(&self) -> Option<&'static str> {
        if self.in_sandbox {
            Some("沙盒内仅可查看本地状态，请从宿主机运行。")
        } else if self.is_admin {
            Some("管理员权限下仅可查看本地状态，请以普通权限运行。")
        } else if self.cfg.load_error.is_some() {
            Some("配置损坏，修复配置后才能检查、下载或更新。")
        } else {
            None
        }
    }

    fn deployment_blocker(&self) -> Option<&'static str> {
        self.update_blocker().or_else(|| {
            if self.pending_vault_codex_login.is_some()
                || !matches!(self.login_state, LoginState::Waiting)
            {
                Some("请先完成或恢复 Codex 登录，再部署更新。")
            } else if self.is_busy || self.pending_config_reload {
                Some("请等待当前操作和配置刷新完成后再部署。")
            } else if self.ini_read_error.is_some() || self.last_reload_error.is_some() {
                Some("请先解决 Sandboxie.ini 读取或重载错误，再部署更新。")
            } else {
                None
            }
        })
    }

    fn frozen_blocker(&self) -> Option<&'static str> {
        self.deployment_blocker().or_else(|| {
            (self.config_epoch != self.updates.epoch).then_some("配置已变化，请重新检查更新。")
        })
    }

    fn start_update(&mut self, ctx: &egui::Context, action: Action, ids: Vec<String>) {
        if ids.is_empty()
            || self.updates.phase != UpdatePhase::Idle
            || self.update_blocker().is_some()
            || (action == Action::Deploy && self.deployment_blocker().is_some())
        {
            return;
        }
        // Freeze all targets before starting any work. One batch per target gives
        // precise progress even for channels that never report download bytes.
        let batches: Result<Vec<_>, _> = ids
            .iter()
            .map(|id| Batch::freeze(&self.cfg, &[(id, action)]))
            .collect();
        let batches = match batches {
            Ok(batches) => batches,
            Err(e) => {
                self.status_text = e;
                return;
            }
        };
        self.update_job_id += 1;
        self.updates.epoch = self.config_epoch;
        self.updates.current = ids[0].clone();
        self.updates.cancel = Arc::new(AtomicBool::new(false));
        self.updates.result.clear();
        self.updates.scroll_to_top = true;
        self.run_update_step(ctx, UpdatePhase::Preparing(action), batches);
    }

    fn spawn_update_worker(
        &mut self,
        ctx: &egui::Context,
        phase: UpdatePhase,
        work: impl FnOnce(&UpdateWorkerPanicGuard) -> Result<UpdateEvent, String> + Send + 'static,
    ) {
        self.updates.phase = phase;
        self.updates.progress = None;
        let guard = UpdateWorkerPanicGuard {
            tx: self.update_tx.clone(),
            id: self.update_job_id,
            ctx: ctx.clone(),
        };
        thread::spawn(move || {
            let event = work(&guard).unwrap_or_else(UpdateEvent::Failed);
            guard.send(event);
        });
    }

    fn run_update_step(
        &mut self,
        ctx: &egui::Context,
        phase: UpdatePhase,
        mut batches: Vec<Batch>,
    ) {
        let cancel = self.updates.cancel.clone();
        self.spawn_update_worker(ctx, phase, move |guard| {
            for batch in &mut batches {
                let entry = &batch.entries()[0];
                let id = entry.id().to_owned();
                let starting = || guard.send(UpdateEvent::Progress(id.clone(), None));
                match phase {
                    UpdatePhase::Preparing(_) => {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        starting();
                        batch.prepare(&cancel, &mut |id, p| {
                            guard.send(UpdateEvent::Progress(id.into(), Some(p)))
                        })?;
                    }
                    UpdatePhase::Closing(step)
                        if confirmation_for(entry.status()) == Some(step) =>
                    {
                        starting();
                        if let Err(e) = batch.confirm(&id, step) {
                            return Ok(UpdateEvent::ConfirmationFailed(
                                batches,
                                format!("{id} 关闭失败 · {e}"),
                            ));
                        }
                    }
                    UpdatePhase::Deploying if entry.status() == &Status::Ready => {
                        starting();
                        batch.deploy(&cancel);
                        if batch.entries()[0].status() == &Status::DeploymentUnknown {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            Ok(UpdateEvent::Completed(batches))
        });
    }

    fn drain_update_events(&mut self, ctx: &egui::Context) {
        while let Ok((id, event)) = self.update_rx.try_recv() {
            if id != self.update_job_id {
                continue;
            }
            match event {
                UpdateEvent::Progress(id, progress) => {
                    self.updates.current = id;
                    self.updates.progress = progress;
                }
                UpdateEvent::Failed(error) => {
                    let prev_phase = self.updates.phase;
                    if matches!(prev_phase, UpdatePhase::Deploying | UpdatePhase::Verifying) {
                        self.enter_deployment_unknown(
                            self.updates.current.clone(),
                            Some(error.clone()),
                        );
                    } else {
                        self.updates.phase = UpdatePhase::Idle;
                    }
                    self.updates.progress = None;
                    self.updates.result = error.clone();
                    self.status_text = error;
                    if prev_phase == UpdatePhase::Deploying {
                        self.spawn_refresh(ctx, false);
                    }
                }
                UpdateEvent::Verified {
                    catalog,
                    resolved,
                    target_has_running,
                } => {
                    let target_id = self
                        .updates
                        .unknown_ctx
                        .as_ref()
                        .map(|c| c.target_id.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| self.updates.current.clone());
                    let epoch_ok = self.config_epoch == self.updates.epoch;
                    let probed = catalog
                        .iter()
                        .find(|(target, _)| target.id() == target_id)
                        .map(|(_, local)| local.clone());
                    if epoch_ok {
                        self.resolved_target_exes = resolved;
                        self.updates.merge_catalog(catalog);
                    }
                    let is_single = matches!(probed, Some(Ok(Detection::Single(_))));
                    if epoch_ok && is_single && !target_has_running {
                        for row in &mut self.updates.rows {
                            if row.status == Status::DeploymentUnknown {
                                row.status = row.local_status();
                            }
                        }
                        self.updates.phase = UpdatePhase::Idle;
                        self.updates.unknown_ctx = None;
                        self.status_text = format!(
                            "已重新核验 {} 的本地安装，请检查版本。",
                            self.updates.current_name()
                        );
                        self.spawn_refresh(ctx, false);
                    } else {
                        let detail = if !epoch_ok {
                            "核验期间配置已变化，请再次点击「重新核验本地状态」。".to_string()
                        } else if target_has_running {
                            "检测到目标程序仍在运行，请等待安装器或目标程序完全结束后再次核验。"
                                .to_string()
                        } else {
                            match probed {
                                Some(Ok(Detection::Missing)) => {
                                    "当前未检测到该程序的本地安装（可能尚未完成或已被卸载）。若确认安装器已结束，可手动解除写入锁后重新安装或检查。"
                                        .to_string()
                                }
                                Some(Ok(Detection::Conflict(ref copies))) => format!(
                                    "当前检测到 {} 份并存副本（多副本冲突）。若确认安装器已结束，可手动解除写入锁后处理冲突。",
                                    copies.len()
                                ),
                                Some(Err(ref e)) => format!(
                                    "本地安装探测返回错误：{e}。若确认安装器已结束，可手动解除写入锁后排查。"
                                ),
                                _ => "无法唯一确认本地安装，请检查安装器状态后再次核验。".to_string(),
                            }
                        };
                        self.enter_deployment_unknown(target_id, Some(detail.clone()));
                        if let Some(ctx_info) = &mut self.updates.unknown_ctx {
                            ctx_info.verified_non_single = epoch_ok && !is_single;
                            ctx_info.has_running_conflict = target_has_running;
                        }
                        self.status_text = detail;
                    }
                    self.updates.result.clone_from(&self.status_text);
                }
                UpdateEvent::ConfirmationFailed(batches, error) => {
                    self.finish_update(ctx, batches, Some(&error));
                }
                UpdateEvent::Completed(batches) => self.advance_update(ctx, batches),
            }
        }
    }

    fn advance_update(&mut self, ctx: &egui::Context, batches: Vec<Batch>) {
        let phase = self.updates.phase;
        if phase == UpdatePhase::Preparing(Action::Check)
            && !self.updates.cancel.load(Ordering::Relaxed)
        {
            let time = winapi::local_timestamp_compact();
            self.updates.last_check = Some(format!("{}:{}", &time[9..11], &time[11..13]));
        }
        let entries = || batches.iter().flat_map(Batch::entries);
        if phase != UpdatePhase::Deploying
            && entries().any(|e| {
                e.action() == Action::Deploy
                    && (e.status() == &Status::Ready || confirmation_for(e.status()).is_some())
            })
        {
            let blocker = self
                .frozen_blocker()
                .or_else(|| {
                    self.updates
                        .cancel
                        .load(Ordering::Relaxed)
                        .then_some("已取消")
                })
                .or_else(|| {
                    (!matches!(self.modal, ModalState::None)).then_some("请先处理当前提示")
                });
            if let Some(reason) = blocker {
                self.finish_update(ctx, batches, Some(reason));
            } else if let Some(step) = entries().find_map(|e| confirmation_for(e.status())) {
                self.updates.conflicts = entries()
                    .filter(|e| confirmation_for(e.status()) == Some(step))
                    .flat_map(|e| e.conflicts().iter().cloned())
                    .collect();
                self.updates.pending = batches;
                self.updates.phase = UpdatePhase::Confirming;
                self.modal = ModalState::ConfirmUpdateConflicts(step);
            } else {
                self.run_update_step(ctx, UpdatePhase::Deploying, batches);
            }
        } else {
            self.finish_update(ctx, batches, None);
        }
    }

    fn finish_update(&mut self, ctx: &egui::Context, batches: Vec<Batch>, stopped: Option<&str>) {
        let deployed = self.updates.phase == UpdatePhase::Deploying;
        self.updates.phase = UpdatePhase::Idle;
        self.updates.progress = None;
        let (mut success, mut skipped, mut blocked, mut failed) = (0, 0, 0, 0);
        let mut unknown = None;
        for entry in batches.iter().flat_map(Batch::entries) {
            match entry.status() {
                Status::DeploymentUnknown => {
                    unknown = Some(entry.id().to_owned());
                    failed += 1;
                }
                Status::Failed(_) => failed += 1,
                Status::Blocked(_)
                | Status::Occupied
                | Status::InstallConflict => blocked += 1,
                Status::Updated | Status::Downloaded => success += 1,
                Status::Available | Status::Current | Status::ChannelManaged | Status::Missing
                    if entry.action() == Action::Check =>
                {
                    success += 1
                }
                _ => skipped += 1,
            }
            if entry.status() != &Status::Pending
                && let Some(row) = self
                    .updates
                    .rows
                    .iter_mut()
                    .find(|r| same_target(&r.target, entry.target()))
            {
                row.merge_entry(entry);
            }
        }
        let summary = format!("成功 {success} · 跳过 {skipped} · 拦截 {blocked} · 失败 {failed}");
        self.updates.result = match stopped {
            Some(reason) => format!("{reason} · 已保留校验缓存 · {summary}"),
            None => summary,
        };
        self.status_text.clone_from(&self.updates.result);
        if deployed {
            self.updates.sync_required |= batches.iter().any(|b| b.sync_required);
            let mut cfg = self.cfg.clone();
            for batch in &batches {
                batch.apply_history(&mut cfg);
            }
            if cfg.managed_install_dir_history != self.cfg.managed_install_dir_history {
                if self.updates.epoch == self.config_epoch {
                    self.mutate_and_save_cfg(
                        ctx,
                        |current| {
                            current.managed_install_dir_history = cfg.managed_install_dir_history
                        },
                        self.status_text.clone(),
                        None,
                    );
                } else {
                    self.status_text
                        .push_str(" · 配置已变化，未写入历史路径，请核对同步规则。");
                }
            }
            if let Some(id) = unknown {
                self.enter_deployment_unknown(id, None);
                self.status_text
                    .push_str(" · 部署结果未知，请到「更新」页核验。");
            }
            self.spawn_refresh(ctx, false);
        }
    }

    fn enter_deployment_unknown(&mut self, target_id: String, verify_note: Option<String>) {
        self.updates.current = target_id.clone();
        self.updates.scroll_to_top = true;
        self.updates.phase = UpdatePhase::DeploymentUnknown;
        let expected_version = self
            .updates
            .rows
            .iter()
            .find(|r| r.target.id() == target_id)
            .and_then(|r| r.release.as_ref())
            .and_then(|rel| rel.version.clone());
        let ctx_info = self
            .updates
            .unknown_ctx
            .get_or_insert_with(|| UnknownDeploymentContext {
                target_id: target_id.clone(),
                expected_version: expected_version.clone(),
                started_at: winapi::local_timestamp_compact(),
                last_verify_note: None,
                verified_non_single: false,
                has_running_conflict: false,
            });
        ctx_info.target_id = target_id;
        if ctx_info.expected_version.is_none() {
            ctx_info.expected_version = expected_version;
        }
        if verify_note.is_some() {
            ctx_info.last_verify_note = verify_note;
        }
    }

    fn verify_deployment(&mut self, ctx: &egui::Context) {
        let cfg = self.cfg.clone();
        let target_id = self
            .updates
            .unknown_ctx
            .as_ref()
            .map(|c| c.target_id.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.updates.current.clone());
        self.updates.epoch = self.config_epoch;
        self.update_job_id += 1;
        self.spawn_update_worker(ctx, UpdatePhase::Verifying, move |_| {
            let catalog = updater::probe_catalog(&cfg);
            let resolved = collect_resolved_target_exes(&cfg);
            let target_has_running = updater::target_has_running_conflicts(&cfg, &target_id);
            Ok(UpdateEvent::Verified {
                catalog,
                resolved,
                target_has_running,
            })
        });
    }

    fn confirm_manual_unlock_deployment_unknown(&mut self, ctx: &egui::Context) {
        let can_unlock = self.updates.phase == UpdatePhase::DeploymentUnknown
            && self
                .updates
                .unknown_ctx
                .as_ref()
                .is_some_and(|c| c.verified_non_single && !c.has_running_conflict);
        if !can_unlock {
            return;
        }
        let name = self.updates.current_name();
        for row in &mut self.updates.rows {
            if row.status == Status::DeploymentUnknown {
                row.status = row.local_status();
            }
        }
        self.updates.phase = UpdatePhase::Idle;
        self.updates.unknown_ctx = None;
        self.bump_config_epoch();
        self.status_text = format!("已人工确认 {name} 安装器已结束并解除写入锁，正在刷新状态。");
        self.updates.result.clone_from(&self.status_text);
        self.spawn_refresh(ctx, false);
    }
}

enum RowCommand {
    Run(Action),
    Reveal(PathBuf),
    ResolveConflict,
    Details,
}

fn short_label(ui: &mut egui::Ui, text: &str, color: Color32) {
    ui.add(egui::Label::new(egui::RichText::new(text).color(color)).truncate())
        .on_hover_text(text);
}

fn newer_version(local: &Result<Detection, String>, release: &Release) -> bool {
    let Ok(Detection::Single(l)) = local else {
        return false;
    };
    let Some(version) = &release.version else {
        return false;
    };
    matches!((updater::Version::parse(&l.version),updater::Version::parse(version)),(Ok(old),Ok(new)) if new > old)
}

impl UpdateRow {
    fn version_line(&self) -> String {
        let remote = self.release.as_ref().and_then(|r| r.version.as_deref());
        match &self.local {
            Ok(Detection::Single(l)) => {
                let version = if l.version.is_empty() {
                    "版本未知"
                } else {
                    &l.version
                };
                match remote {
                    Some(v) => {
                        let same = !l.version.is_empty()
                            && matches!(
                                (updater::Version::parse(&l.version), updater::Version::parse(v)),
                                (Ok(a), Ok(b)) if a == b
                            );
                        if same || v == version {
                            version.into()
                        } else {
                            format!("{version} → {v}")
                        }
                    }
                    None => version.into(),
                }
            }
            Ok(Detection::Conflict(_)) => "多副本冲突".into(),
            Ok(Detection::Missing) => {
                remote.map_or_else(|| "未安装".into(), |v| format!("未安装 · 最新 {v}"))
            }
            Err(_) => "探测失败".into(),
        }
    }

    fn badge(&self) -> (&'static str, Tint) {
        match self.status {
            Status::Missing => ("未安装", NEUTRAL),
            Status::Current => ("已是最新", RUNNING),
            Status::InstallConflict => ("副本冲突", WARNING),
            Status::ChannelManaged => ("渠道管理", NEUTRAL),
            Status::Available => ("可更新", RUNNING),
            Status::Downloaded => ("已下载", RUNNING),
            Status::Updated => ("已更新", RUNNING),
            Status::DeploymentUnknown => ("部署未知", WARNING),
            Status::Blocked(_) => ("已拦截", ERROR),
            Status::Failed(_) => ("失败", ERROR),
            Status::Occupied => ("进程占用", WARNING),
            Status::Cancelled => ("已取消", NEUTRAL),
            _ => ("待检查", NEUTRAL),
        }
    }

    fn details(&self, ui: &mut egui::Ui) -> Option<RowCommand> {
        use updater::InstallKind::*;
        let mut detail_cmd = None;
        let kind_label = |kind: &updater::InstallKind| match kind {
            Native => "原生安装",
            NpmGlobal { .. } => "npm",
            Winget { .. } => "WinGet",
            Msix { .. } => "MSIX",
            Portable => "Portable",
        };
        let install = |ui: &mut egui::Ui, l: &updater::LocalInstall| {
            let ver = if l.version.is_empty() {
                "版本待检查"
            } else {
                &l.version
            };
            ui.label(format!("{} · {:?} · {ver}", kind_label(&l.kind), l.scope));
            ui.label(format!("本地路径  {}", l.exe_path.display()));
        };
        match &self.local {
            Ok(Detection::Single(l)) => install(ui, l),
            Ok(Detection::Conflict(copies)) => {
                warning_banner(
                    ui,
                    WARNING,
                    "检测到多个安装副本，为防止覆盖冲突已暂停自动更新；请核对以下路径并手动移除冗余副本后重新检查。",
                );
                for (idx, copy) in copies.iter().enumerate() {
                    ui.push_id(("conflict-copy", idx), |ui| {
                        egui::Frame::NONE
                            .fill(BG_ELEVATED)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(6)
                            .inner_margin(Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let ver = if copy.version.is_empty() {
                                    "版本待检查"
                                } else {
                                    &copy.version
                                };
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{} · {:?} · {ver}",
                                            kind_label(&copy.kind),
                                            copy.scope
                                        ))
                                        .small()
                                        .color(TEXT_SECONDARY),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui_btn_compact(
                                                ui,
                                                "打开目录",
                                                BtnVariant::Ghost,
                                                true,
                                            )
                                            .clicked()
                                            {
                                                detail_cmd = Some(RowCommand::Reveal(
                                                    copy.exe_path.clone(),
                                                ));
                                            }
                                        },
                                    );
                                });
                                short_label(
                                    ui,
                                    &format!("路径  {}", copy.exe_path.display()),
                                    TEXT_PRIMARY,
                                );
                            });
                    });
                }
            }
            Ok(Detection::Missing) => {
                ui.label("未检测到本地安装");
            }
            Err(e) => {
                ui.colored_label(ERROR_TEXT, e);
            }
        }
        if let Status::Failed(e) = &self.status {
            ui.colored_label(ERROR_TEXT, e);
        }
        if let Status::Blocked(reason) = self.status {
            ui.colored_label(ERROR_TEXT, format!("校验拦截 · {reason:?}"));
        }
        if let Some(updater::Artifact {
            path,
            verification,
            subject,
            ..
        }) = &self.artifact
        {
            let is_npm = self
                .release
                .as_ref()
                .is_some_and(|r| r.method == updater::Method::Npm)
                || path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("tgz"));
            if is_npm && subject.is_none() {
                ui.label(format!("校验  {verification:?} · SHA-512 完整性校验（npm 包）"));
            } else {
                ui.label(format!(
                    "校验  {verification:?} · 签名发布者  {}",
                    subject.as_deref().unwrap_or("未知")
                ));
            }
            let label = if self.has_cache() {
                "缓存文件"
            } else {
                "渠道工具"
            };
            ui.label(format!("{label}  {}", path.display()));
        } else {
            ui.weak("尚无安装包校验记录");
        }
        if let Some(r) = &self.release
            && !r.notes.is_empty()
        {
            ui.label(format!("发布摘要  {}", r.notes));
        }
        detail_cmd
    }

    fn show(
        &self,
        ui: &mut egui::Ui,
        expanded: bool,
        enabled: bool,
        deploy: bool,
    ) -> Option<RowCommand> {
        let mut command = None;
        let name = self.target.display_name();
        let version = self.version_line();
        row_frame(ui, |ui| {
            ui.allocate_ui(vec2(185.0, 26.0), |ui| short_label(ui, &name, TEXT_PRIMARY));
            ui.allocate_ui(vec2(100.0, 26.0), |ui| {
                short_label(ui, self.target.source_label(), TEXT_MUTED)
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui_btn_compact(
                    ui,
                    if expanded { "收起 ▴" } else { "详情 ▾" },
                    BtnVariant::Ghost,
                    true,
                )
                .clicked()
                {
                    command = Some(RowCommand::Details);
                }
                let installed = self.installed();
                let can_update = installed
                    && match self.status {
                        Status::Available => !self
                            .release
                            .as_ref()
                            .is_some_and(|r| matches!(r.method, updater::Method::Archive)),
                        Status::ChannelManaged => self.release.as_ref().is_some_and(|r| {
                            !matches!(r.method, updater::Method::Archive)
                                && newer_version(&self.local, r)
                        }),
                        Status::Downloaded => {
                            self.target.id() == "gpt_desktop"
                                || self
                                    .artifact
                                    .as_ref()
                                    .is_some_and(|a| a.verification == Verification::Verified)
                                    && self.release.as_ref().is_some_and(|r| {
                                        !matches!(r.method, updater::Method::Archive)
                                            && newer_version(&self.local, r)
                                    })
                        }
                        _ => false,
                    };
                let download = match self.status {
                    Status::Missing | Status::Available => true,
                    Status::ChannelManaged => self.target.id() == "gpt_desktop",
                    _ => false,
                };
                if self.status == Status::InstallConflict
                    && ui_btn_compact(ui, "解决冲突", BtnVariant::Warning, true).clicked()
                {
                    command = Some(RowCommand::ResolveConflict);
                }
                if can_update
                    && ui_btn_compact(ui, "更新", BtnVariant::Primary, deploy).clicked()
                {
                    command = Some(RowCommand::Run(Action::Deploy));
                }
                if download
                    && ui_btn_compact(ui, "下载", BtnVariant::Secondary, enabled).clicked()
                {
                    command = Some(RowCommand::Run(Action::Download));
                }
                if self.status == Status::Downloaded
                    && self.has_cache()
                    && let Some(a) = &self.artifact
                    && ui_btn_compact(ui, "打开位置", BtnVariant::Secondary, true).clicked()
                {
                    command = Some(RowCommand::Reveal(a.path.clone()));
                }
                let (label, tint) = self.badge();
                pill_badge(ui, label, tint);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    short_label(ui, &version, TEXT_SECONDARY)
                });
            });
        });
        if expanded {
            tray(ui, |ui| {
                if let Some(detail_cmd) = self.details(ui) {
                    command = Some(detail_cmd);
                }
                ui.horizontal(|ui| {
                    if ui_btn_compact(ui, "检查", BtnVariant::Secondary, enabled).clicked() {
                        command = Some(RowCommand::Run(Action::Check));
                    }
                });
            });
        }
        command
    }
}

fn dropdown(ui: &mut egui::Ui, label: &str, body: impl FnOnce(&mut egui::Ui)) {
    let button = ui_btn(ui, label, BtnVariant::Ghost);
    let id = button.id.with("dropdown");
    if button.clicked() {
        ui.memory_mut(|m| m.toggle_popup(id));
    }
    egui::popup_below_widget(
        ui,
        id,
        &button,
        egui::PopupCloseBehavior::CloseOnClick,
        body,
    );
}

impl BoxManagerApp {
    fn update_command(&mut self, ctx: &egui::Context, id: String, command: RowCommand) {
        match command {
            RowCommand::Details => {
                let opening = self.updates.expanded.as_ref() != Some(&id);
                self.updates.expanded = opening.then_some(id.clone());
                if opening {
                    let missing_version = self
                        .updates
                        .rows
                        .iter()
                        .find(|r| r.target.id() == id)
                        .is_some_and(|r| {
                            matches!(
                                &r.local,
                                Ok(Detection::Conflict(copies))
                                    if copies.iter().any(|c| c.version.is_empty())
                            )
                        });
                    if missing_version
                        && self.updates.phase == UpdatePhase::Idle
                        && self.update_blocker().is_none()
                    {
                        self.start_update(ctx, Action::Check, vec![id]);
                    }
                }
            }
            RowCommand::ResolveConflict => {
                self.updates.expanded = Some(id.clone());
                let missing_version = self
                    .updates
                    .rows
                    .iter()
                    .find(|r| r.target.id() == id)
                    .is_some_and(|r| {
                        matches!(
                            &r.local,
                            Ok(Detection::Conflict(copies))
                                if copies.iter().any(|c| c.version.is_empty())
                        )
                    });
                if missing_version
                    && self.updates.phase == UpdatePhase::Idle
                    && self.update_blocker().is_none()
                {
                    self.start_update(ctx, Action::Check, vec![id]);
                }
            }
            RowCommand::Run(action) => self.start_update(ctx, action, vec![id]),
            RowCommand::Reveal(path) => {
                use std::os::windows::process::CommandExt;
                if let Err(e) = updater::safe_path(&path).and_then(|()| {
                    Command::new("explorer.exe")
                        .raw_arg(format!("/select,\"{}\"", path.display()))
                        .spawn()
                        .map(|_| ())
                        .map_err(|err| err.to_string())
                }) {
                    self.status_text = e;
                }
            }
        }
    }

    fn cache_menu(&mut self, ui: &mut egui::Ui, enabled: bool) {
        dropdown(ui, "缓存 ▾", |ui| {
            ui.set_min_width(154.0);
            if ui_btn(ui, "打开缓存目录", BtnVariant::Ghost).clicked() {
                if let Err(e) = updater::cache_root().and_then(|path| {
                    if !path.is_dir() {
                        return Err("暂无下载缓存。".into());
                    }
                    Command::new("explorer.exe")
                        .arg(path)
                        .spawn()
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                }) {
                    self.status_text = e;
                }
            }
            if ui_btn_enabled(ui, "清理已下载缓存", BtnVariant::DangerSubtle, enabled).clicked()
            {
                match updater::clear_cache() {
                    Ok(count) => {
                        for row in &mut self.updates.rows {
                            if row.has_cache() {
                                row.artifact = None;
                            }
                            if row.status == Status::Downloaded {
                                row.status = row.local_status();
                            }
                        }
                        self.status_text = format!("已清理 {count} 个缓存文件。");
                    }
                    Err(e) => self.status_text = e,
                }
            }
        });
    }

    fn update_progress(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let phase = self.updates.phase;
        let stage = match phase {
            UpdatePhase::Idle | UpdatePhase::Confirming => return,
            UpdatePhase::Preparing(Action::Check) => "正在检查",
            UpdatePhase::Preparing(_) if self.updates.progress.is_some() => "正在下载",
            UpdatePhase::Preparing(_) => "正在准备",
            UpdatePhase::Closing(_) => "正在关闭冲突进程",
            UpdatePhase::Deploying => "正在部署",
            UpdatePhase::DeploymentUnknown => "部署结果未知",
            UpdatePhase::Verifying => "正在核验本地状态",
        };
        card_frame(ui, |ui| {
            let name = self.updates.current_name();
            if phase == UpdatePhase::DeploymentUnknown {
                let mut msg = format!(
                    "{name} · 部署结果未知。请等待安装器结束，再核验本地状态以解除写入锁。"
                );
                let mut can_manual_unlock = false;
                if let Some(info) = &self.updates.unknown_ctx {
                    if let Some(ver) = &info.expected_version {
                        msg.push_str(&format!("\n目标版本：{ver}"));
                    }
                    if !info.started_at.is_empty() {
                        msg.push_str(&format!(" · 发起时间：{}", info.started_at));
                    }
                    if let Some(note) = &info.last_verify_note {
                        msg.push_str(&format!("\n最近核验：{note}"));
                    }
                    can_manual_unlock = info.verified_non_single && !info.has_running_conflict;
                }
                warning_banner(ui, WARNING, &msg);
                ui.horizontal_wrapped(|ui| {
                    if ui_btn(ui, "重新核验本地状态", BtnVariant::Warning).clicked() {
                        self.verify_deployment(ctx);
                    }
                    if can_manual_unlock
                        && ui_btn(
                            ui,
                            "确认安装器已结束并解除写入锁",
                            BtnVariant::Secondary,
                        )
                        .clicked()
                    {
                        self.confirm_manual_unlock_deployment_unknown(ctx);
                    }
                });
                return;
            }
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(stage);
                if matches!(phase, UpdatePhase::Preparing(_)) {
                    let cancelling = self.updates.cancel.load(Ordering::Relaxed);
                    if ui_btn_compact(
                        ui,
                        if cancelling { "取消中" } else { "取消" },
                        BtnVariant::Secondary,
                        !cancelling,
                    )
                    .clicked()
                    {
                        self.updates.cancel.store(true, Ordering::Relaxed);
                    }
                }
                short_label(ui, &name, TEXT_PRIMARY);
            });
            if let Some(p) = &self.updates.progress {
                let mb = |bytes: u64| bytes as f64 / 1_048_576.0;
                let speed = mb(p.bytes_per_second);
                if let Some(total) = p.total.filter(|t| *t > 0) {
                    ui.add(
                        egui::ProgressBar::new(p.downloaded as f32 / total as f32).text(format!(
                            "{:.2} MB / {:.2} MB · {speed:.2} MB/s",
                            mb(p.downloaded),
                            mb(total)
                        )),
                    );
                } else {
                    ui.label(format!("已下载 {} 字节 · {speed:.2} MB/s", p.downloaded));
                }
            }
        });
    }

    fn ui_tab_updates(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let enabled = self.updates.phase == UpdatePhase::Idle && self.update_blocker().is_none();
        let deploy = enabled && self.deployment_blocker().is_none();
        let available = self.updates.selection(Action::Deploy);
        let summary = format!(
            "{} 个内置程序 · {} 个可更新 · 上次检查 {}",
            self.updates.rows.len(),
            available.len(),
            self.updates.last_check.as_deref().unwrap_or("—")
        );
        let mut command = None;
        let mut area = egui::ScrollArea::vertical()
            .id_salt("program-updates")
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.updates.scroll_to_top) {
            area = area.vertical_scroll_offset(0.0);
        }
        area.show(ui, |ui| {
            if let Some(reason) = self.deployment_blocker() {
                warning_banner(ui, WARNING, reason);
            }
            if self.updates.sync_required {
                warning_banner(
                    ui,
                    WARNING,
                    "安装路径已更新，请点击右上角「同步配置」以更新沙盒只读保护规则",
                );
            }
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(385.0);
                    section_title(ui, "程序更新", &summary);
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.cache_menu(ui, enabled);
                    if ui_btn_enabled(
                        ui,
                        "更新全部",
                        BtnVariant::Primary,
                        deploy && !available.is_empty(),
                    )
                    .clicked()
                    {
                        self.start_update(ctx, Action::Deploy, available);
                    }
                    if ui_btn_enabled(
                        ui,
                        "检查更新",
                        BtnVariant::Secondary,
                        enabled && !self.updates.rows.is_empty(),
                    )
                    .clicked()
                    {
                        self.start_update(
                            ctx,
                            Action::Check,
                            self.updates.selection(Action::Check),
                        );
                    }
                });
            });
            ui.horizontal(|ui| {
                segments(
                    ui,
                    &mut self.updates.filter,
                    &[
                        (UpdateFilter::All, "全部"),
                        (UpdateFilter::Available, "可更新"),
                        (UpdateFilter::Installed, "已安装"),
                        (UpdateFilter::Missing, "未安装"),
                    ],
                );
                short_label(ui, &self.updates.result, TEXT_MUTED);
            });
            self.update_progress(ctx, ui);
            for row in &self.updates.rows {
                if !row.matches(self.updates.filter) {
                    continue;
                }
                let id = row.target.id();
                let open = self.updates.expanded.as_deref() == Some(id);
                if let Some(cmd) = ui
                    .push_id(id, |ui| row.show(ui, open, enabled, deploy))
                    .inner
                {
                    command = Some((id.to_owned(), cmd));
                }
            }
        });
        if let Some((id, cmd)) = command {
            self.update_command(ctx, id, cmd);
        }
    }

    fn update_conflicts(&mut self, ctx: &egui::Context, step: Confirmation) {
        let force = step == Confirmation::ForceAfterTimeout;
        let mut confirmed = false;
        let mut cancel = false;
        let blocker = self.frozen_blocker();
        if blocker.is_none() {
            let modal =
                egui::Modal::new(egui::Id::new(("update-conflicts", force))).show(ctx, |ui| {
                    ui.set_width(490.0);
                    section_title(
                        ui,
                        if force {
                            "优雅关闭超时，以下进程仍在运行"
                        } else {
                            "确认关闭冲突进程"
                        },
                        "请先保存工作，未保存的内容可能丢失。",
                    );
                    let mut groups = BTreeMap::new();
                    for c in &self.updates.conflicts {
                        let owner = match &c.owner {
                            sandboxie::ProcessOwner::Host => "宿主机".into(),
                            sandboxie::ProcessOwner::ManagedBox(name) => format!("沙盒 {name}"),
                            _ => {
                                cancel = true;
                                return;
                            }
                        };
                        groups
                            .entry(owner)
                            .or_insert_with(Vec::new)
                            .push(&c.process);
                    }
                    egui::ScrollArea::vertical()
                        .max_height(280.0)
                        .show(ui, |ui| {
                            for (owner, processes) in groups {
                                tray(ui, |ui| {
                                    ui.strong(owner);
                                    for p in processes {
                                        let path = p.image_path.to_string_lossy();
                                        let name = p
                                            .image_path
                                            .file_name()
                                            .unwrap_or_default()
                                            .to_string_lossy();
                                        ui.horizontal(|ui| {
                                            ui.label(format!("PID {}", p.pid));
                                            ui.add(egui::Label::new(name).truncate())
                                                .on_hover_text(path);
                                        });
                                    }
                                });
                            }
                        });
                    warning_banner(ui, WARNING, "将仅关闭上述已确认的程序，不会关闭整个沙盒");
                    ui.horizontal(|ui| {
                        cancel = ui_btn(ui, "取消", BtnVariant::Secondary).clicked();
                        let (label, variant) = if force {
                            ("强制终止并继续更新", BtnVariant::Danger)
                        } else {
                            ("关闭并继续更新", BtnVariant::Warning)
                        };
                        confirmed = ui_btn(ui, label, variant).clicked();
                    });
                });
            cancel |= modal.should_close();
        }
        if confirmed || cancel || blocker.is_some() {
            self.modal = ModalState::None;
            self.updates.conflicts.clear();
            let batches = std::mem::take(&mut self.updates.pending);
            if confirmed && !cancel && blocker.is_none() {
                self.run_update_step(ctx, UpdatePhase::Closing(step), batches);
            } else {
                self.finish_update(ctx, batches, Some(blocker.unwrap_or("已取消")));
            }
        }
    }
}

#[cfg(test)]
mod ui_tests {
    use super::*;

    fn app() -> BoxManagerApp {
        let cfg = AppConfig {
            enabled_agents: BUILTIN_PRESETS.iter().map(|p| p.id.into()).collect(),
            managed_boxes: Some(vec!["Work".into()]),
            ..AppConfig::default()
        };
        let mut app = BoxManagerApp::initial(cfg, PathBuf::new(), false, false);
        app.sandboxes.push(SandboxInfo {
            name: "Work".into(),
            border_color: "#00cc66".into(),
            account_summary: "GPT: test@example.com (Plus)".into(),
            preset_accounts: HashMap::new(),
            account_warning: None,
            running_pids: 0,
            probe_error: None,
            target_states: HashMap::new(),
            shadow_count: 0,
            missing_count: 0,
            trailing_slash_count: 0,
            stale_removed_count: 0,
            quarantine_dir: None,
            chrome_profile: None,
            codex_auth_profile: None,
        });
        app.temp_login_box_status = sandboxie::TempCodexLoginBoxStatus::Ready;
        app.selected_box = Some("Work".into());
        app.import_codex_from_box = "Work".into();
        app.resolved_target_exes
            .insert("codex_cli".into(), Some("codex.exe".into()));
        app
    }

    fn session() -> sandboxie::PendingCodexLogin {
        sandboxie::PendingCodexLogin::LegacyBorrowed(sandboxie::VaultCodexLoginSession {
            runner_box: "WORK".into(),
            login_chrome_profile: None,
            box_user_dir: PathBuf::new(),
            auth_file_path: PathBuf::new(),
            prev_auth_backup_path: None,
            started_at: sandboxie::login_timestamp(),
            status_note: String::new(),
            isolation_failed: false,
        })
    }

    fn temp_session() -> sandboxie::PendingCodexLogin {
        sandboxie::PendingCodexLogin::Temporary(sandboxie::TempCodexLoginSession {
            version: 2,
            session_id: "1700000000-1234-abcd".into(),
            started_at: sandboxie::login_timestamp(),
            phase: sandboxie::TempLoginPhase::Waiting,
            browser: sandboxie::CodexLoginBrowser::TemporaryChrome,
            imported_profile_id: None,
            status_note: String::new(),
        })
    }

    #[test]
    fn account_modes_validate_only_the_current_source() {
        use AddAccountMode::*;
        let mut app = app();
        assert!(app.add_account_blocker(Login).is_none());
        app.new_codex_profile_id = "bad/name".into();
        for mode in [Host, File, Box] {
            assert!(app.add_account_blocker(mode).is_some());
        }
        assert!(app.add_account_blocker(Login).is_none());
        app.new_codex_profile_id.clear();
        // Zero managed boxes or probe errors on working boxes MUST NOT block temp login!
        let saved_boxes = app.sandboxes.clone();
        app.sandboxes.clear();
        assert!(app.add_account_blocker(Login).is_none());
        app.sandboxes = saved_boxes;
        app.sandboxes[0].probe_error = Some("unknown".into());
        assert!(app.add_account_blocker(Login).is_none());
        app.sandboxes[0].probe_error = None;
        app.login_state = LoginState::Invalid("invalid".into());
        assert!(app.add_account_blocker(Login).is_some());
        app.login_state = LoginState::Waiting;
        app.pending_vault_codex_login = Some(session());
        assert!(app.add_account_blocker(Login).is_some());
        assert!(app.add_account_blocker(Box).is_some());
        assert!(app.add_account_blocker(Host).is_none());
        assert!(app.add_account_blocker(File).is_none());
        // Temporary pending login must NOT lock working box imports!
        app.pending_vault_codex_login = Some(temp_session());
        assert!(app.add_account_blocker(Login).is_some());
        assert!(app.add_account_blocker(Box).is_none());
        app.pending_vault_codex_login = None;
        assert!(app.add_account_blocker(Box).is_none());
        app.pending_config_reload = true;
        for mode in [Login, Host, File, Box] {
            assert!(app.add_account_blocker(mode).is_some());
        }
    }

    #[test]
    fn add_account_temp_login_box_status_controls_init_and_blocker() {
        let mut app = app();
        app.temp_login_box_status = sandboxie::TempCodexLoginBoxStatus::Missing;
        assert!(app.can_init_temp_login_box());
        assert!(app.add_account_blocker(AddAccountMode::Login).unwrap().contains("初始化"));

        app.temp_login_box_status = sandboxie::TempCodexLoginBoxStatus::Outdated("stale".into());
        assert!(app.can_init_temp_login_box());

        app.temp_login_box_status =
            sandboxie::TempCodexLoginBoxStatus::OwnershipConflict("冲突".into());
        assert!(!app.can_init_temp_login_box());
        assert!(app.add_account_blocker(AddAccountMode::Login).unwrap().contains("冲突"));

        app.temp_login_box_status = sandboxie::TempCodexLoginBoxStatus::Ready;
        assert!(!app.can_init_temp_login_box());
        assert!(app.add_account_blocker(AddAccountMode::Login).is_none());
    }

    #[test]
    fn cleanup_pending_banner_distinguishes_imported_vs_canceled() {
        let mut app = app();
        app.login_state = LoginState::Interrupted;

        app.pending_vault_codex_login = Some(sandboxie::PendingCodexLogin::Temporary(
            sandboxie::TempCodexLoginSession {
                version: 2,
                session_id: "1700000000-imp-1111".into(),
                started_at: sandboxie::login_timestamp(),
                phase: sandboxie::TempLoginPhase::CleanupPending,
                browser: sandboxie::CodexLoginBrowser::TemporaryChrome,
                imported_profile_id: Some("nice_leafier_6a_plus".into()),
                status_note: String::new(),
            },
        ));
        let rows = labels(&mut app, egui::vec2(960.0, 650.0));
        assert!(
            rows.iter()
                .any(|(s, _, _)| s.contains("档案已入库，仍有临时目录待清理")),
            "expected imported cleanup banner"
        );

        app.pending_vault_codex_login = Some(sandboxie::PendingCodexLogin::Temporary(
            sandboxie::TempCodexLoginSession {
                version: 2,
                session_id: "1700000000-can-2222".into(),
                started_at: sandboxie::login_timestamp(),
                phase: sandboxie::TempLoginPhase::CleanupPending,
                browser: sandboxie::CodexLoginBrowser::TemporaryChrome,
                imported_profile_id: None,
                status_note: String::new(),
            },
        ));
        let rows = labels(&mut app, egui::vec2(960.0, 650.0));
        assert!(
            rows.iter()
                .any(|(s, _, _)| s.contains("登录已取消，仍有临时目录待清理")),
            "expected canceled cleanup banner"
        );
    }

    #[test]
    fn bindings_and_global_sync_respect_login_ownership() {
        let mut app = app();
        assert!(app.can_manage_boxes());
        assert!(!app.can_apply_binding("Work", None, ""));
        assert!(!app.can_apply_binding("Work", Some("Default"), "Default"));
        assert!(app.can_apply_binding("Work", Some("@host"), ""));
        app.is_busy = true;
        assert!(!app.can_apply_binding("Work", None, "@host"));
        app.is_busy = false;
        app.pending_vault_codex_login = Some(session());
        assert!(!app.can_manage_boxes());
        assert!(!app.can_apply_binding("Work", None, "@host"));
        assert!(app.can_apply_binding("Other", None, "@host"));
    }

    fn labels(app: &mut BoxManagerApp, size: egui::Vec2) -> Vec<(String, egui::Rect, egui::Rect)> {
        labels_after_scroll(app, size, 0.0)
    }

    fn labels_after_scroll(
        app: &mut BoxManagerApp,
        size: egui::Vec2,
        scroll: f32,
    ) -> Vec<(String, egui::Rect, egui::Rect)> {
        let ctx = egui::Context::default();
        setup_chinese_fonts(&ctx);
        setup_dark_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        let _ = ctx.run(input.clone(), |ctx| app.render(ctx));
        let _ = ctx.run(input.clone(), |ctx| app.render(ctx));
        if scroll > 0.0 {
            let mut wheel = input.clone();
            wheel
                .events
                .push(egui::Event::PointerMoved((size * 0.65).to_pos2()));
            let _ = ctx.run(wheel, |ctx| {
                ctx.input_mut(|input| input.smooth_scroll_delta.y = -scroll);
                app.render(ctx);
            });
        }
        painted(ctx.run(input, |ctx| app.render(ctx)))
    }

    fn open_options_and_paint(
        app: &mut BoxManagerApp,
        size: egui::Vec2,
        initial_scroll: f32,
        after_open_scroll: f32,
    ) -> Vec<Painted> {
        let ctx = egui::Context::default();
        setup_chinese_fonts(&ctx);
        setup_dark_style(&ctx);
        let mut t = 0.0_f64;
        let base_input = |time: f64| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            time: Some(time),
            ..Default::default()
        };
        for _ in 0..2 {
            let _ = ctx.run(base_input(t), |ctx| app.render(ctx));
            t += 0.05;
        }
        if initial_scroll > 0.0 {
            let mut wheel = base_input(t);
            wheel
                .events
                .push(egui::Event::PointerMoved((size * 0.65).to_pos2()));
            let _ = ctx.run(wheel, |ctx| {
                ctx.input_mut(|input| input.smooth_scroll_delta.y = -initial_scroll);
                app.render(ctx);
            });
            t += 0.05;
        }
        let rows = painted(ctx.run(base_input(t), |ctx| app.render(ctx)));
        t += 0.05;
        let (_, header_rect, _) = rows
            .iter()
            .find(|(s, _, _)| s == "运行选项")
            .unwrap_or_else(|| panic!("missing 运行选项 header at {size:?}"));
        let click_pos = header_rect.center();

        let mut down = base_input(t);
        down.events.push(egui::Event::PointerMoved(click_pos));
        down.events.push(egui::Event::PointerButton {
            pos: click_pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        let _ = ctx.run(down, |ctx| app.render(ctx));
        t += 0.05;

        let mut up = base_input(t);
        up.events.push(egui::Event::PointerMoved(click_pos));
        up.events.push(egui::Event::PointerButton {
            pos: click_pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        let _ = ctx.run(up, |ctx| app.render(ctx));
        t += 0.05;

        for _ in 0..10 {
            let _ = ctx.run(base_input(t), |ctx| app.render(ctx));
            t += 0.05;
        }

        if after_open_scroll != 0.0 {
            let mut wheel = base_input(t);
            wheel
                .events
                .push(egui::Event::PointerMoved((size * 0.65).to_pos2()));
            let _ = ctx.run(wheel, |ctx| {
                ctx.input_mut(|input| input.smooth_scroll_delta.y = -after_open_scroll);
                app.render(ctx);
            });
            t += 0.05;
        }

        painted(ctx.run(base_input(t), |ctx| app.render(ctx)))
    }

    fn painted(output: egui::FullOutput) -> Vec<Painted> {
        output.shapes
            .into_iter()
            .filter_map(|s| {
                if let egui::Shape::Text(t) = s.shape {
                    Some((
                        t.galley.text().into(),
                        t.galley.rect.translate(t.pos.to_vec2()),
                        s.clip_rect,
                    ))
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn workbench_controls_fit_both_window_sizes() {
        let mut app = app();
        let name = "W".repeat(32);
        app.sandboxes[0].name = name.clone();
        app.selected_box = Some(name.clone());
        app.sandboxes[0].running_pids = 12;
        app.cfg
            .set_box_chrome_profile(app.selected_box.as_ref().unwrap(), Some(&"P".repeat(80)));
        for i in 0..30 {
            let mut other = app.sandboxes[0].clone();
            other.name = format!("Box{i}");
            app.sandboxes.push(other);
        }
        for size in [egui::vec2(960.0, 650.0), egui::vec2(1140.0, 760.0)] {
            let rows = labels(&mut app, size);
            let mut controls = vec![
                "运行中 · 12",
                "结束沙盒",
                "更多 ▾",
                "Chrome",
                "Codex",
                "应用",
                "GUI",
                "CLI",
                "CLI 目录",
                "浏览…",
                "保存",
            ];
            controls.extend(
                BUILTIN_PRESETS
                    .iter()
                    .flat_map(|p| p.targets)
                    .map(|t| t.label),
            );
            assert_eq!(rows.iter().filter(|(t, _, _)| t == "应用").count(), 2);
            let (_, heading, clip) = rows
                .iter()
                .find(|(s, r, _)| s == &name && r.left() > 235.0)
                .unwrap();
            assert!(clip.contains_rect(*heading) && heading.is_finite());
            let mut seen = vec![*heading];
            for label in ["运行中 · 12", "结束沙盒", "更多 ▾"] {
                let (_, rect, _) = rows.iter().find(|(s, _, _)| s == label).unwrap();
                assert!(
                    (rect.center().y - heading.center().y).abs() < 1.0,
                    "{label} left the header"
                );
            }
            for label in controls {
                let mut found = false;
                for (text, rect, clip) in rows.iter().filter(|(t, _, _)| t == label) {
                    found = true;
                    assert!(
                        clip.expand(1.0).contains_rect(*rect)
                            && rect.left() > 235.0
                            && rect.right() <= size.x
                            && rect.bottom() < size.y - 28.0,
                        "{text} {rect:?} {clip:?} {size:?}"
                    );
                    assert!(
                        seen.iter().all(|r: &egui::Rect| !r.intersects(*rect)),
                        "overlap at {text}"
                    );
                    seen.push(*rect);
                }
                assert!(found, "missing {label}");
            }
        }
    }

    #[test]
    fn stop_button_respects_process_state_and_ownership() {
        let mut app = app();
        let check = |app: &mut BoxManagerApp, expected: Option<bool>| {
            let rows = labels(app, vec2(960.0, 650.0));
            for label in ["结束沙盒", "更多 ▾"] {
                assert_eq!(
                    rows.iter().filter(|(s, _, _)| s == label).count(),
                    usize::from(expected.is_some())
                );
            }
            if let Some(enabled) = expected {
                egui::__run_test_ui(|ui| {
                    assert_eq!(app.stop_button(ui, &app.sandboxes[0]).enabled(), enabled);
                });
            }
        };
        check(&mut app, Some(false));
        app.sandboxes[0].running_pids = 2;
        check(&mut app, Some(true));
        app.sandboxes[0].probe_error = Some("unknown".into());
        check(&mut app, Some(false));
        app.sandboxes[0].probe_error = None;
        app.in_sandbox = true;
        check(&mut app, Some(false));
        app.in_sandbox = false;
        app.is_busy = true;
        check(&mut app, Some(false));
        app.is_busy = false;
        app.pending_config_reload = true;
        check(&mut app, Some(false));
        app.pending_config_reload = false;
        app.pending_vault_codex_login = Some(session());
        check(&mut app, None);
    }

    #[test]
    fn account_and_management_controls_fit_both_window_sizes() {
        let mut app = app();
        app.codex_auth_profiles.push(CodexAuthProfileInfo {
            id: "personal".into(),
            account_display: "test@example.com".into(),
            file_path: PathBuf::new(),
        });
        app.show_create = true;
        for size in [vec2(960.0, 650.0), vec2(1140.0, 760.0)] {
            let check = |rows: &[(String, egui::Rect, egui::Rect)], controls: &[&str]| {
                for label in controls {
                    let (index, (_, rect, clip)) = rows
                        .iter()
                        .enumerate()
                        .find(|(_, (s, _, _))| s == label)
                        .unwrap_or_else(|| panic!("missing {label} at {size:?}"));
                    assert!(
                        rect.is_finite()
                            && rect.is_positive()
                            && clip.expand(1.0).contains_rect(*rect)
                            && egui::Rect::from_min_size(egui::Pos2::ZERO, size)
                                .contains_rect(*rect),
                        "{label} {rect:?} {clip:?} at {size:?}"
                    );
                    for (i, (other, bounds, _)) in rows.iter().enumerate() {
                        if i != index && bounds.is_positive() {
                            assert!(
                                !rect.intersects(*bounds),
                                "{label} {rect:?} overlaps {other} {bounds:?}"
                            );
                        }
                    }
                }
            };
            app.active_tab = ActiveTab::AuthCenter;
            for mode in [AddAccountMode::Login, AddAccountMode::Box] {
                app.add_account_mode = Some(mode);
                let rows = labels(&mut app, size);
                check(
                    &rows,
                    &[
                        "工作台",
                        "账号",
                        "额度",
                        "更新",
                        "管理",
                        "刷新",
                        "同步配置",
                        "+ 添加账号",
                        "浏览器登录",
                        "从宿主机导入",
                        "从本地 JSON 导入",
                        "从已有沙盒导入",
                        "取消",
                        "personal",
                        "test@example.com",
                        "未使用",
                        "编辑",
                        "删除",
                        "应用",
                        "Chrome Profiles (0)",
                        "Chrome 扩展同步",
                    ],
                );
                if mode == AddAccountMode::Login {
                    check(&rows, &["登录浏览器", "开始登录"]);
                } else {
                    check(&rows, &["Work", "档案名（可选）", "导入"]);
                }
            }
            app.active_tab = ActiveTab::ManageBoxes;
            check(
                &labels(&mut app, size),
                &[
                    "沙盒管理",
                    "+ 新建沙盒",
                    "纳管已有沙盒",
                    "名称",
                    "颜色",
                    "例如 work_box",
                    "#00cc66 绿色",
                    "#00cc66",
                    "确定",
                    "取消",
                    "Work",
                    "已停止",
                    "编辑",
                    "Agent 预设",
                    "路径 ▾",
                ],
            );
            let tail = labels_after_scroll(&mut app, size, 540.0);
            check(&tail, &["运行选项", "基础路径", "宿主机协议辅助", "打开 Sandboxie"]);
            let open_tail = open_options_and_paint(&mut app, size, 540.0, 420.0);
            check(
                &open_tail,
                &[
                    "运行选项",
                    "开机自启",
                    "关闭时隐藏到托盘",
                    "Antigravity 主题 / 汉化 CDP 守护",
                    "基础路径",
                    "宿主机协议辅助",
                    "打开 Sandboxie",
                ],
            );
        }
    }

    #[test]
    fn only_a_confirmed_empty_list_offers_creation() {
        let mut app = app();
        app.sandboxes.clear();
        let empty = |app: &mut BoxManagerApp| {
            labels(app, egui::vec2(960.0, 650.0))
                .iter()
                .any(|(s, _, _)| s == "新建或纳管沙盒")
        };
        assert!(!empty(&mut app));
        app.cfg.managed_boxes = Some(vec![]);
        assert!(empty(&mut app));
        app.refresh_in_flight = true;
        assert!(!empty(&mut app));
        app.refresh_in_flight = false;
        app.ini_read_error = Some("ini".into());
        assert!(!empty(&mut app));
        app.ini_read_error = None;
        app.last_reload_error = Some("reload".into());
        assert!(!empty(&mut app));
    }

    #[test]
    fn login_start_collapses_inline_form_and_keeps_recovery_global() {
        let mut app = app();
        app.add_account_mode = Some(AddAccountMode::Login);
        app.tx
            .send(WorkerEvent::VaultCodexLoginStarted {
                session: Box::new(match temp_session() {
                    sandboxie::PendingCodexLogin::Temporary(s) => s,
                    _ => unreachable!(),
                }),
            })
            .unwrap();
        app.drain_worker_events(&egui::Context::default());
        assert_eq!(app.add_account_mode, None);
        assert!(matches!(app.modal, ModalState::None));
        for tab in [
            ActiveTab::Launch,
            ActiveTab::AuthCenter,
            ActiveTab::Quotas,
            ActiveTab::Updates,
            ActiveTab::ManageBoxes,
        ] {
            app.active_tab = tab;
            let rows = labels(&mut app, egui::vec2(960.0, 650.0));
            assert!(rows.iter().any(|(s, _, _)| s == "取消并清理"));
            if tab == ActiveTab::Launch {
                // Temporary login does not borrow or lock any user working sandbox.
                assert!(rows.iter().any(|(s, _, _)| s == "CLI"));
            }
        }
    }

    #[test]
    fn add_account_panel_is_inline_and_shows_only_selected_inputs() {
        use AddAccountMode::*;
        let mut app = app();
        app.active_tab = ActiveTab::AuthCenter;
        for mode in [Login, Host, File, Box] {
            app.add_account_mode = Some(mode);
            let rows = labels(&mut app, egui::vec2(960.0, 650.0));
            let visible = |label: &str| rows.iter().any(|(s, _, _)| s == label);
            assert!(matches!(app.modal, ModalState::None));
            assert!(visible("取消"));
            assert_eq!(visible("登录浏览器"), mode == Login);
            assert_eq!(visible("开始登录"), mode == Login);
            assert_eq!(visible("档案名（可选）"), mode != Login);
            assert_eq!(visible("选择文件并导入..."), mode == File);
            assert_eq!(visible("导入"), matches!(mode, Host | Box));
            assert_eq!(visible("Work"), mode == Box);
        }
    }

    #[test]
    fn alerts_coexist_cleanly_without_legacy_dir_cards() {
        let mut app = app();
        app.active_tab = ActiveTab::ManageBoxes;
        app.ini_read_error = Some("read_failed".into());
        app.last_reload_error = Some("reload_failed".into());
        app.cfg.load_error = Some("config_failed".into());
        app.login_state = LoginState::Invalid("login_failed".into());
        app.in_sandbox = true;
        app.is_admin = true;
        let size = egui::vec2(1140.0, 760.0);
        let mut rows = labels(&mut app, size);
        rows.extend(labels_after_scroll(&mut app, size, 420.0));
        for alert in [
            "沙盒内运行",
            "管理员权限",
            "read_failed",
            "reload_failed",
            "config_failed",
            "重置为默认配置",
            "重新同步并重载",
            "login_failed",
            "清理无效记录",
        ] {
            assert!(
                rows.iter().any(|(s, _, _)| s.contains(alert)),
                "missing {alert}"
            );
        }
    }

    #[test]
    fn cli_workdir_snapshot_updates_clean_input_and_preserves_draft() {
        let mut app = app();
        app.launch_synced_box = app.selected_box.clone();
        app.cfg.set_box_cli_workdir("Work", Some(r"C:\old"));
        app.launch_cli_workdir_buf = r"C:\old".into();
        for (dir, sync_path_fields) in [(r"C:\new", false), (r"C:\external", true)] {
            let mut cfg = app.cfg.clone();
            cfg.set_box_cli_workdir("Work", Some(dir));
            app.apply_snapshot(SnapshotPayload {
                catalog: Vec::new(),
                cfg,
                snapshot: SandboxSnapshot {
                    ini_read_error: None,
                    host_accounts: HashMap::new(),
                    managed: app.sandboxes.clone(),
                    unmanaged_names: Vec::new(),
                },
                temp_login_box_status: sandboxie::TempCodexLoginBoxStatus::Ready,
                chrome_profiles: Vec::new(),
                chrome_extensions: Vec::new(),
                chrome_external_ext_ids: Vec::new(),
                codex_auth_profiles: Vec::new(),
                quota_items: Vec::new(),
                resolved_target_exes: HashMap::new(),
                antigravity_protocol_blocked: false,
                sync_path_fields,
            });
            assert_eq!(app.cfg.get_box_cli_workdir("Work"), Some(dir));
            assert_eq!(app.launch_synced_box.as_deref(), Some("Work"));
            if sync_path_fields {
                assert_eq!(app.launch_cli_workdir_buf, r"C:\draft");
            } else {
                assert_eq!(app.launch_cli_workdir_buf, dir);
                app.launch_cli_workdir_buf = r"C:\draft".into();
            }
        }
    }

    #[test]
    fn cli_workdir_worker_validates_before_saving_and_supports_reset() {
        let mut app = app();
        let dir = winapi::unique_temp_path(&std::env::temp_dir().join("agentbox-workdir-ui"));
        std::fs::create_dir_all(&dir).unwrap();
        app.cfg_path = dir.join("settings.json");
        app.launch_synced_box = app.selected_box.clone();
        let ctx = egui::Context::default();
        for (draft, success) in [
            (".".into(), false),
            ("D:".into(), false),
            (dir.join("missing").display().to_string(), false),
            (dir.display().to_string(), true),
            (String::new(), true),
        ] {
            app.change_binding(&ctx, "Work".into(), BindingChange::CliWorkdir(draft.clone()));
            assert!(app.is_busy);
            let event = app.rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let WorkerEvent::ActionFinished { updated_cfg, alert, .. } = event else {
                panic!("expected save result");
            };
            assert_eq!(alert.is_none(), success);
            assert_eq!(updated_cfg.is_some(), success);
            assert_eq!(app.cfg_path.exists(), success);
            if let Some(cfg) = updated_cfg {
                app.cfg = *cfg;
                let saved = AppConfig::load(&app.cfg_path, None);
                assert_eq!(saved.get_box_cli_workdir("Work").unwrap_or_default(), draft);
            }
            app.is_busy = false;
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn changing_one_binding_preserves_the_other_draft_and_reset_clears_codex() {
        let mut app = app();
        app.cfg.set_box_codex_auth_profile("Work", Some("old"));
        app.launch_synced_box = app.selected_box.clone();
        app.launch_chrome_profile_sel = "Profile 1".into();
        app.launch_codex_profile_sel = "old".into();
        let mut next = app.cfg.clone();
        next.set_box_codex_auth_profile("Work", None);
        app.tx
            .send(WorkerEvent::ActionFinished {
                status: String::new(),
                alert: None,
                trigger_refresh: false,
                require_config_reload: false,
                updated_cfg: Some(Box::new(next)),
                select_box: None,
                clear_create_name: false,
                sync_path_fields: false,
            })
            .unwrap();
        app.drain_worker_events(&egui::Context::default());
        assert_eq!(app.launch_chrome_profile_sel, "Profile 1");
        assert!(app.launch_codex_profile_sel.is_empty());
    }

    #[test]
    fn simplified_manage_tab_hides_retired_panels_and_gates_ag_options() {
        let mut app = app();
        app.active_tab = ActiveTab::ManageBoxes;
        let size = egui::vec2(1140.0, 760.0);
        let mut rows = labels(&mut app, size);
        rows.extend(labels_after_scroll(&mut app, size, 480.0));
        for retired in ["共享目录", "冲突目录", "沙盒全盘直通", "GUI 安装目录只读保护", "修复宿主机链接用 Chrome 打开"] {
            assert!(
                !rows.iter().any(|(s, _, _)| s.contains(retired)),
                "unexpected retired UI label: {retired}"
            );
        }
        assert!(rows.iter().any(|(s, _, _)| s == "运行选项"));
        assert!(rows.iter().any(|(s, _, _)| s == "宿主机协议辅助"));
        let open_ag = open_options_and_paint(&mut app, size, 480.0, 320.0);
        assert!(open_ag.iter().any(|(s, _, _)| s == "开机自启"));
        assert!(open_ag.iter().any(|(s, _, _)| s == "关闭时隐藏到托盘"));
        assert!(open_ag.iter().any(|(s, _, _)| s == "Antigravity 主题 / 汉化 CDP 守护"));
        assert!(open_ag.iter().any(|(s, _, _)| s == "宿主机协议辅助"));

        // When antigravity preset is disabled and protocol is not blocked, 运行选项 stays visible while AG-only items hide.
        app.cfg.enabled_agents = vec!["codex".into()];
        let mut rows_no_ag = labels(&mut app, size);
        rows_no_ag.extend(labels_after_scroll(&mut app, size, 480.0));
        assert!(rows_no_ag.iter().any(|(s, _, _)| s == "运行选项"));
        assert!(!rows_no_ag.iter().any(|(s, _, _)| s == "宿主机协议辅助"));
        let open_no_ag = open_options_and_paint(&mut app, size, 480.0, 320.0);
        assert!(open_no_ag.iter().any(|(s, _, _)| s == "开机自启"));
        assert!(open_no_ag.iter().any(|(s, _, _)| s == "关闭时隐藏到托盘"));
        assert!(!open_no_ag.iter().any(|(s, _, _)| s == "Antigravity 主题 / 汉化 CDP 守护"));
        assert!(!open_no_ag.iter().any(|(s, _, _)| s == "宿主机协议辅助"));

        // Keep protocol recovery card visible if protocol is currently blocked, even when AG preset is disabled.
        app.antigravity_protocol_blocked = true;
        let mut rows_blocked = labels(&mut app, size);
        rows_blocked.extend(labels_after_scroll(&mut app, size, 480.0));
        assert!(rows_blocked.iter().any(|(s, _, _)| s == "运行选项"));
        assert!(rows_blocked.iter().any(|(s, _, _)| s == "宿主机协议辅助"));
        let open_blocked = open_options_and_paint(&mut app, size, 480.0, 320.0);
        assert!(open_blocked.iter().any(|(s, _, _)| s == "开机自启"));
        assert!(open_blocked.iter().any(|(s, _, _)| s == "关闭时隐藏到托盘"));
        assert!(!open_blocked.iter().any(|(s, _, _)| s == "Antigravity 主题 / 汉化 CDP 守护"));
        assert!(open_blocked.iter().any(|(s, _, _)| s == "宿主机协议辅助"));
    }

    #[test]
    fn close_with_ready_tray_hides_when_enabled() {
        assert_eq!(
            decide_close(false, false, true, true),
            CloseDecision::HideToTray,
        );
    }

    #[test]
    fn close_without_tray_exits_normally() {
        assert_eq!(
            decide_close(false, false, false, true),
            CloseDecision::Exit,
        );
    }

    #[test]
    fn close_with_tray_option_disabled_exits() {
        assert_eq!(
            decide_close(false, false, true, false),
            CloseDecision::Exit,
        );
    }

    #[test]
    fn explicit_tray_quit_bypasses_close_to_tray() {
        assert_eq!(
            decide_close(false, true, true, true),
            CloseDecision::Exit,
        );
    }

    fn lifecycle_input(close_requested: bool) -> egui::RawInput {
        let mut input = egui::RawInput::default();
        if close_requested {
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .events
                .push(egui::ViewportEvent::Close);
        }
        input
    }

    fn run_lifecycle(
        app: &mut BoxManagerApp,
        ctx: &egui::Context,
        close_requested: bool,
    ) -> (bool, Vec<egui::ViewportCommand>) {
        let mut exited = false;
        let output = ctx.run(lifecycle_input(close_requested), |ctx| {
            exited = app.process_lifecycle(ctx);
        });
        let cmds = output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .clone();
        (exited, cmds)
    }

    #[test]
    fn busy_close_is_rejected() {
        assert_eq!(
            decide_close(true, true, true, true),
            CloseDecision::RejectAndShow,
        );
        let mut app = app();
        let (tray, handle) = crate::tray::TrayController::new_mock(true);
        app.tray = Some(tray);
        handle.set_allow_quit(true);
        app.is_busy = true;
        assert!(app.exit_blocked());
        assert_eq!(app.exit_blocked_message(), EXIT_BLOCKED_MSG);

        let ctx = egui::Context::default();
        let (exited, cmds) = run_lifecycle(&mut app, &ctx, true);
        assert!(!exited);
        assert!(cmds.contains(&egui::ViewportCommand::CancelClose));
        assert!(cmds.contains(&egui::ViewportCommand::Visible(true)));
        assert!(!cmds.contains(&egui::ViewportCommand::Visible(false)));
        assert_eq!(handle.reject_quit_calls(), 1);
        assert!(!handle.allow_quit());
        assert_eq!(handle.show_main_window_calls(), 1);
        assert_eq!(app.status_text, EXIT_BLOCKED_MSG);
    }

    #[test]
    fn pending_config_reload_rejects_exit() {
        let mut app = app();
        app.pending_config_reload = true;
        assert!(app.exit_blocked());
        assert_eq!(app.exit_blocked_message(), EXIT_BLOCKED_MSG);
        assert_eq!(
            decide_close(app.exit_blocked(), true, true, true),
            CloseDecision::RejectAndShow,
        );
    }

    #[test]
    fn locked_update_phase_rejects_exit() {
        let mut app = app();
        for phase in [
            UpdatePhase::Confirming,
            UpdatePhase::Closing(Confirmation::Graceful),
            UpdatePhase::Closing(Confirmation::ForceAfterTimeout),
            UpdatePhase::Deploying,
            UpdatePhase::Verifying,
        ] {
            app.updates.phase = phase;
            assert!(app.exit_blocked(), "expected lock for {phase:?}");
            assert_eq!(
                decide_close(app.exit_blocked(), true, true, true),
                CloseDecision::RejectAndShow,
            );
        }
        app.updates.phase = UpdatePhase::Idle;
        assert!(!app.exit_blocked());
    }

    #[test]
    fn deployment_unknown_rejects_exit() {
        let mut app = app();
        app.updates.phase = UpdatePhase::DeploymentUnknown;
        assert!(app.exit_blocked());
        assert_eq!(
            app.exit_blocked_message(),
            EXIT_BLOCKED_DEPLOYMENT_UNKNOWN_MSG,
        );
        assert_eq!(
            decide_close(app.exit_blocked(), true, true, true),
            CloseDecision::RejectAndShow,
        );
    }

    #[test]
    fn rejected_quit_does_not_authorize_next_close() {
        let mut app = app();
        let (tray, handle) = crate::tray::TrayController::new_mock(true);
        app.tray = Some(tray);
        handle.set_allow_quit(true);
        let ctx = egui::Context::default();

        // First close attempt is blocked while busy even with allow_quit=true.
        app.is_busy = true;
        let (exited, cmds) = run_lifecycle(&mut app, &ctx, true);
        assert!(!exited);
        assert!(cmds.contains(&egui::ViewportCommand::CancelClose));
        assert!(cmds.contains(&egui::ViewportCommand::Visible(true)));
        assert_eq!(handle.reject_quit_calls(), 1);
        assert!(!handle.allow_quit());

        // Subsequent ordinary close hides to tray without any leaked quit authorization.
        app.is_busy = false;
        let (exited_next, cmds_next) = run_lifecycle(&mut app, &ctx, true);
        assert!(!exited_next);
        assert!(cmds_next.contains(&egui::ViewportCommand::CancelClose));
        assert!(cmds_next.contains(&egui::ViewportCommand::Visible(false)));
    }

    #[test]
    fn same_frame_close_and_show_prefers_show() {
        let mut app = app();
        let (tray, handle) = crate::tray::TrayController::new_mock(true);
        app.tray = Some(tray);
        handle.push_frame(crate::tray::TrayFrame {
            ready: true,
            show_requested: true,
            ..Default::default()
        });
        let ctx = egui::Context::default();
        let (exited, cmds) = run_lifecycle(&mut app, &ctx, true);
        assert!(!exited);
        assert!(cmds.contains(&egui::ViewportCommand::CancelClose));
        assert!(cmds.contains(&egui::ViewportCommand::Visible(true)));
        assert!(!cmds.contains(&egui::ViewportCommand::Visible(false)));
        assert_eq!(handle.show_main_window_calls(), 1);
    }

    #[test]
    fn same_frame_tray_failure_and_close_recovers_instead_of_exiting() {
        let mut app = app();
        let (tray, handle) = crate::tray::TrayController::new_mock(true);
        app.tray = Some(tray);
        app.start_minimized_pending = true;
        handle.push_frame(crate::tray::TrayFrame {
            ready: false,
            show_requested: true,
            error: Some("TaskbarCreated failed".into()),
            allow_quit: false,
            ..Default::default()
        });
        let ctx = egui::Context::default();

        // Frame 1: same-frame tray failure + ordinary close cancels close and recovers window.
        let (exited, cmds) = run_lifecycle(&mut app, &ctx, true);
        assert!(!exited);
        assert!(!app.start_minimized_pending);
        assert!(app.tray_error.is_some());
        assert!(cmds.contains(&egui::ViewportCommand::CancelClose));
        assert!(cmds.contains(&egui::ViewportCommand::Visible(true)));
        assert!(!cmds.contains(&egui::ViewportCommand::Visible(false)));
        assert_eq!(handle.show_main_window_calls(), 1);

        // Frame 2: subsequent ordinary close (no new failure) degrades cleanly to exit.
        let (exited_next, cmds_next) = run_lifecycle(&mut app, &ctx, true);
        assert!(exited_next);
        assert!(!cmds_next.contains(&egui::ViewportCommand::CancelClose));
    }

    #[test]
    fn active_login_prevents_hide_on_close_and_menu_hide() {
        let mut app = app();
        let (tray, handle) = crate::tray::TrayController::new_mock(true);
        app.tray = Some(tray);
        app.pending_vault_codex_login = Some(temp_session());
        app.login_state = LoginState::Waiting;
        let ctx = egui::Context::default();

        // Ordinary close keeps window visible during active login flow.
        let (exited, cmds) = run_lifecycle(&mut app, &ctx, true);
        assert!(!exited);
        assert!(cmds.contains(&egui::ViewportCommand::CancelClose));
        assert!(cmds.contains(&egui::ViewportCommand::Visible(true)));
        assert!(!cmds.contains(&egui::ViewportCommand::Visible(false)));
        assert_eq!(handle.show_main_window_calls(), 1);

        // Tray menu hide also keeps window visible during active login flow.
        handle.push_frame(crate::tray::TrayFrame {
            ready: true,
            hide_requested: true,
            ..Default::default()
        });
        let (exited_hide, cmds_hide) = run_lifecycle(&mut app, &ctx, false);
        assert!(!exited_hide);
        assert!(cmds_hide.contains(&egui::ViewportCommand::Visible(true)));
        assert!(!cmds_hide.contains(&egui::ViewportCommand::Visible(false)));
        assert_eq!(handle.show_main_window_calls(), 2);
    }

    #[test]
    fn start_minimized_with_ready_tray_calls_prepare_and_handles_failure() {
        let mut app = app();
        let (tray, handle) = crate::tray::TrayController::new_mock(true);
        app.tray = Some(tray);
        app.start_minimized_pending = true;
        let ctx = egui::Context::default();
        let (exited, cmds) = run_lifecycle(&mut app, &ctx, false);
        assert!(!exited);
        assert!(!app.start_minimized_pending);
        assert_eq!(handle.prepare_start_minimized_calls(), 1);
        assert!(cmds.contains(&egui::ViewportCommand::Visible(false)));

        // If native pre-minimize fails, keep window visible instead of hiding.
        app.start_minimized_pending = true;
        handle.set_prepare_start_minimized_result(Err("ShowWindow failed".into()));
        let (exited_err, cmds_err) = run_lifecycle(&mut app, &ctx, false);
        assert!(!exited_err);
        assert!(!app.start_minimized_pending);
        assert_eq!(handle.prepare_start_minimized_calls(), 2);
        assert!(cmds_err.contains(&egui::ViewportCommand::Visible(true)));
        assert!(!cmds_err.contains(&egui::ViewportCommand::Visible(false)));
    }

    #[test]
    fn on_exit_and_drop_shutdown_tray_exactly_once() {
        let mut app = app();
        let (tray, handle) = crate::tray::TrayController::new_mock(true);
        app.tray = Some(tray);
        eframe::App::on_exit(&mut app, None);
        eframe::App::on_exit(&mut app, None);
        drop(app);
        assert_eq!(handle.shutdown_calls(), 1);
    }

    #[test]
    fn sandbox_close_never_hides_to_host_tray() {
        let mut app = app();
        app.in_sandbox = true;
        app.cfg.close_to_tray = true;
        let ctx = egui::Context::default();
        let mut input = egui::RawInput::default();
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        let mut exited = false;
        let output = ctx.run(input, |ctx| {
            exited = app.process_lifecycle(ctx);
        });
        assert!(exited);
        let cmds = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(!cmds.contains(&egui::ViewportCommand::Visible(false)));
    }

    #[test]
    fn start_minimized_requires_ready_tray() {
        assert!(!should_start_minimized_now(
            true, false, false, false, false, false
        ));
        assert!(should_start_minimized_now(
            true, true, false, false, false, false
        ));
        let mut app = app();
        app.start_minimized_pending = true;
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            assert!(!app.process_lifecycle(ctx));
        });
        assert!(!app.start_minimized_pending);
        let cmds = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(cmds.contains(&egui::ViewportCommand::Visible(true)));
        assert!(!cmds.contains(&egui::ViewportCommand::Visible(false)));
    }

    #[test]
    fn tray_failure_keeps_main_window_accessible() {
        let mut app = app();
        let (tray, handle) = crate::tray::TrayController::new_mock(true);
        app.tray = Some(tray);
        app.start_minimized_pending = true;
        handle.push_frame(crate::tray::TrayFrame {
            ready: false,
            error: Some("TaskbarCreated failed".into()),
            ..Default::default()
        });
        let ctx = egui::Context::default();
        let (exited, cmds) = run_lifecycle(&mut app, &ctx, false);
        assert!(!exited);
        assert!(!app.start_minimized_pending);
        assert!(app.tray_error.is_some());
        assert_eq!(handle.prepare_start_minimized_calls(), 0);
        assert_eq!(handle.show_main_window_calls(), 1);
        assert!(cmds.contains(&egui::ViewportCommand::Visible(true)));
        assert!(!cmds.contains(&egui::ViewportCommand::Visible(false)));
        let rows = labels(&mut app, vec2(960.0, 650.0));
        assert!(
            rows.iter()
                .any(|(s, _, _)| s.contains("系统托盘不可用，关闭窗口将直接退出")),
            "expected tray degradation banner"
        );
        // Closing after tray failure exits normally instead of hiding.
        let (exited_close, cmds_close) = run_lifecycle(&mut app, &ctx, true);
        assert!(exited_close);
        assert!(!cmds_close.contains(&egui::ViewportCommand::Visible(false)));
    }

    #[test]
    fn activation_overrides_pending_startup_hide() {
        assert!(!should_start_minimized_now(
            true, true, false, true, false, false
        ));
        assert!(!should_start_minimized_now(
            true, true, false, false, true, false
        ));
        assert!(!should_start_minimized_now(
            true, true, false, false, false, true
        ));
    }

    #[test]
    fn close_to_tray_save_persists_value() {
        let dir = std::env::temp_dir().join(format!(
            "agentbox_ui_close_to_tray_ok_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let cfg_path = dir.join("config.json");
        let cfg = AppConfig::default();
        cfg.save(&cfg_path).unwrap();
        let mut app = BoxManagerApp::initial(cfg, cfg_path.clone(), false, false);
        assert!(app.cfg.close_to_tray);
        let ctx = egui::Context::default();
        assert!(app.mutate_and_save_cfg(
            &ctx,
            |c| c.close_to_tray = false,
            "已保存关闭窗口行为。".into(),
            None,
        ));
        assert!(!app.cfg.close_to_tray);
        let reloaded = AppConfig::load(&cfg_path, None);
        assert!(!reloaded.close_to_tray);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_to_tray_save_failure_restores_previous_value() {
        let dir = std::env::temp_dir().join(format!(
            "agentbox_ui_close_to_tray_err_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        // Using a directory path as cfg_path forces save failure without modifying host files.
        let mut app = BoxManagerApp::initial(AppConfig::default(), dir.clone(), false, false);
        assert!(app.cfg.close_to_tray);
        let ctx = egui::Context::default();
        assert!(!app.mutate_and_save_cfg(
            &ctx,
            |c| c.close_to_tray = false,
            "已保存关闭窗口行为。".into(),
            None,
        ));
        assert!(app.cfg.close_to_tray);
        assert!(matches!(app.modal, ModalState::Alert { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn autostart_write_failure_does_not_fake_checked_state() {
        let mut app = app();
        app.autostart_state = Ok(winapi::AutostartState::Disabled);
        app.apply_autostart_with(
            true,
            |_| Err("access denied".into()),
            || Ok(winapi::AutostartState::Disabled),
        );
        assert_eq!(app.autostart_state, Ok(winapi::AutostartState::Disabled));
        assert!(app.status_text.contains("access denied"));
        assert!(matches!(app.modal, ModalState::Alert { .. }));
    }

    #[test]
    fn autostart_windows_disabled_shows_reason_and_remove_button() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let calls_ref = Arc::clone(&calls);
        let mut app = app();
        app.active_tab = ActiveTab::ManageBoxes;
        app.autostart_state = Ok(winapi::AutostartState::DisabledByWindows);
        app.autostart_setter_override = Some(Arc::new(move |enabled| {
            calls_ref.lock().unwrap().push(enabled);
            Ok(winapi::AutostartState::Disabled)
        }));

        let size = vec2(1140.0, 760.0);
        let ctx = egui::Context::default();
        setup_chinese_fonts(&ctx);
        setup_dark_style(&ctx);
        let mut t = 0.0_f64;
        let base_input = |time: f64| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            time: Some(time),
            ..Default::default()
        };
        for _ in 0..2 {
            let _ = ctx.run(base_input(t), |ctx| app.render(ctx));
            t += 0.05;
        }
        let mut wheel = base_input(t);
        wheel
            .events
            .push(egui::Event::PointerMoved((size * 0.65).to_pos2()));
        let _ = ctx.run(wheel, |ctx| {
            ctx.input_mut(|input| input.smooth_scroll_delta.y = -480.0);
            app.render(ctx);
        });
        t += 0.05;
        let rows = painted(ctx.run(base_input(t), |ctx| app.render(ctx)));
        t += 0.05;
        let opt_pos = rows
            .iter()
            .find(|(s, _, _)| s == "运行选项")
            .unwrap()
            .1
            .center();
        for pressed in [true, false] {
            let mut ev = base_input(t);
            ev.events.push(egui::Event::PointerMoved(opt_pos));
            ev.events.push(egui::Event::PointerButton {
                pos: opt_pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            let _ = ctx.run(ev, |ctx| app.render(ctx));
            t += 0.05;
        }
        for _ in 0..10 {
            let _ = ctx.run(base_input(t), |ctx| app.render(ctx));
            t += 0.05;
        }
        let mut wheel2 = base_input(t);
        wheel2
            .events
            .push(egui::Event::PointerMoved((size * 0.65).to_pos2()));
        let _ = ctx.run(wheel2, |ctx| {
            ctx.input_mut(|input| input.smooth_scroll_delta.y = -320.0);
            app.render(ctx);
        });
        t += 0.05;
        let open_rows = painted(ctx.run(base_input(t), |ctx| app.render(ctx)));
        t += 0.05;
        assert!(
            open_rows.iter().any(|(s, _, _)| {
                s.contains("未生效，Windows 已禁用，请在任务管理器 → 启动应用中启用 AgentBox")
            }),
            "expected Windows-disabled explanation"
        );
        let remove_pos = open_rows
            .iter()
            .find(|(s, _, _)| s == "移除启动项")
            .expect("expected 移除启动项 button")
            .1
            .center();
        for pressed in [true, false] {
            let mut ev = base_input(t);
            ev.events.push(egui::Event::PointerMoved(remove_pos));
            ev.events.push(egui::Event::PointerButton {
                pos: remove_pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            let _ = ctx.run(ev, |ctx| app.render(ctx));
            t += 0.05;
        }
        assert_eq!(*calls.lock().unwrap(), vec![false]);
        assert_eq!(app.autostart_state, Ok(winapi::AutostartState::Disabled));
    }

    #[test]
    fn autostart_different_executable_cannot_be_overwritten() {
        let mut app = app();
        app.active_tab = ActiveTab::ManageBoxes;
        app.autostart_state = Ok(winapi::AutostartState::DifferentExecutable {
            command: r#""D:\Old\AgentBox.exe" --minimized"#.into(),
        });
        let rows = open_options_and_paint(&mut app, vec2(1140.0, 760.0), 480.0, 320.0);
        assert!(
            rows.iter()
                .any(|(s, _, _)| s.contains("检测到其他 AgentBox 启动命令，未自动覆盖")),
            "expected foreign command warning"
        );
        assert!(
            !rows.iter().any(|(s, _, _)| s == "移除启动项"),
            "foreign command must not offer direct remove button"
        );
    }

    #[test]
    fn settings_controls_disabled_in_sandbox() {
        let mut app = app();
        app.in_sandbox = true;
        app.active_tab = ActiveTab::ManageBoxes;
        app.autostart_state = Ok(winapi::AutostartState::Disabled);
        let rows = open_options_and_paint(&mut app, vec2(1140.0, 760.0), 480.0, 320.0);
        assert!(
            rows.iter()
                .any(|(s, _, _)| s.contains("沙盒内禁止访问宿主机开机自启设置")),
            "expected sandbox autostart warning"
        );
        assert!(
            rows.iter()
                .any(|(s, _, _)| s.contains("沙盒内禁用宿主机系统托盘")),
            "expected sandbox tray warning"
        );
        app.apply_autostart_with(
            true,
            |_| panic!("sandbox guard must stop before setter"),
            || panic!("sandbox guard must stop before querier"),
        );
        assert!(app.status_text.contains("沙盒内禁止访问宿主机开机自启设置"));
    }

    #[test]
    fn close_to_tray_option_inactive_without_tray() {
        let mut app = app();
        app.active_tab = ActiveTab::ManageBoxes;
        assert!(app.tray.is_none());
        let rows = open_options_and_paint(&mut app, vec2(1140.0, 760.0), 480.0, 320.0);
        assert!(
            rows.iter()
                .any(|(s, _, _)| s.contains("系统托盘不可用，关闭窗口将直接退出")),
            "expected tray unavailable hint when tray is None"
        );
        assert_eq!(
            decide_close(false, false, false, true),
            CloseDecision::Exit,
        );
    }

    const WINDOW_SIZES: [egui::Vec2; 2] = [vec2(960.0, 650.0), vec2(1140.0, 760.0)];
    type Painted = (String, egui::Rect, egui::Rect);

    fn catalog(cfg: &AppConfig) -> LocalCatalog {
        crate::updater::UpdateCatalog::new(cfg)
            .targets
            .into_iter()
            .map(|t| (t, Ok(Detection::Missing)))
            .collect()
    }

    fn quota_items() -> Vec<QuotaItem> {
        let now = quota::now_unix_secs();
        let item = |target: AccountTarget, title: &str, identity: &str, state| QuotaItem {
            key: target.stable_key(),
            identity_fingerprint: identity.into(),
            provider: target.provider(),
            target,
            title: title.into(),
            subtitle: "test@example.com".into(),
            bound_scopes: vec![],
            state,
        };
        let mut profile = item(
            AccountTarget::CodexProfile("personal".into()),
            "档案 · personal",
            "codex:test@example.com",
            QuotaState::Ready(quota::QuotaReport {
                plan: Some("Plus".into()),
                account_label: None,
                buckets: vec![
                    QuotaBucket {
                        group: "主限额".into(),
                        label: "5h".into(),
                        remaining_fraction: 0.84,
                        reset_at_unix: Some(now as i64 + 3600),
                        detail: Some("剩余 84 次".into()),
                    },
                    QuotaBucket {
                        group: "代码审查".into(),
                        label: "7d".into(),
                        remaining_fraction: 0.12,
                        reset_at_unix: Some(now as i64 + 10),
                        detail: None,
                    },
                ],
                extra_note: Some("按账号共享额度".into()),
                checked_at_unix: now,
            }),
        );
        profile.bound_scopes = vec!["宿主机".into(), "runaanis06".into()];
        vec![
            item(
                AccountTarget::AntigravityHost,
                "宿主机 · Antigravity",
                "ag:test@example.com",
                QuotaState::Idle,
            ),
            item(
                AccountTarget::AntigravityBox("Work".into()),
                "沙盒 · Work",
                "ag:",
                QuotaState::Loading,
            ),
            profile,
            item(
                AccountTarget::ClaudeHost,
                "宿主机 · Claude Code",
                "claude:test@example.com",
                QuotaState::Error {
                    kind: QuotaErrorKind::TokenExpired,
                    message: "请重新登录 Claude Code".into(),
                    checked_at_unix: now - 300,
                },
            ),
        ]
    }

    #[test]
    fn quotas_sync_targets_preserves_same_identity_and_invalidates_changed_account() {
        let mut app = app();
        let old = quota_items();
        app.quotas.items = old.clone();
        let mut cfg = app.cfg.clone();
        cfg.user_home.clear();
        cfg.host_codex_auth_profile = Some("personal".into());
        let profiles = vec![CodexAuthProfileInfo {
            id: "Personal".into(),
            account_display: "test@example.com (Plus)".into(),
            file_path: PathBuf::new(),
        }];
        let host_accounts = HashMap::from([("claude_code".into(), "other@example.com".into())]);
        let discovered = quota::discover_targets(&cfg, &app.sandboxes, &profiles, &host_accounts, None);
        app.tx
            .send(WorkerEvent::SnapshotReady {
                epoch: app.config_epoch,
                payload: Box::new(SnapshotPayload {
                    catalog: vec![],
                    cfg,
                    snapshot: SandboxSnapshot {
                        ini_read_error: None,
                        host_accounts,
                        managed: app.sandboxes.clone(),
                        unmanaged_names: vec![],
                    },
                    temp_login_box_status: sandboxie::TempCodexLoginBoxStatus::Ready,
                    chrome_profiles: vec![],
                    chrome_extensions: vec![],
                    chrome_external_ext_ids: vec![],
                    codex_auth_profiles: profiles,
                    quota_items: discovered,
                    resolved_target_exes: HashMap::new(),
                    antigravity_protocol_blocked: false,
                    sync_path_fields: false,
                }),
            })
            .unwrap();
        app.drain_worker_events(&egui::Context::default());
        let items = &app.quotas.items;
        assert!(!items.iter().any(|i| i.key == old[0].key));
        // Same identity (Work ag: and Personal codex:test@example.com) preserve cached state.
        assert_eq!(items[0].key, old[1].key);
        assert_eq!(items[0].state, old[1].state);
        assert_eq!(items[1].key, old[2].key);
        assert_eq!(items[1].state, old[2].state);
        assert_eq!(items[1].title, "档案 · Personal");
        assert_eq!(items[1].bound_scopes, ["宿主机"]);
        // Changed account identity on ClaudeHost resets old cached Error back to Idle.
        assert_eq!(items[2].key, old[3].key);
        assert_eq!(items[2].subtitle, "other@example.com");
        assert_eq!(items[2].state, QuotaState::Idle);
        assert!(items[3..].iter().all(|i| i.state == QuotaState::Idle));

        // Stale in-flight event carrying old identity fingerprint is discarded.
        app.quotas.running = true;
        app.quota_tx
            .send((
                app.quota_job_id,
                QuotaEvent::ItemFinished {
                    key: old[3].key.clone(),
                    identity_fingerprint: old[3].identity_fingerprint.clone(),
                    state: old[3].state.clone(),
                },
            ))
            .unwrap();
        app.drain_quota_events();
        assert_eq!(app.quotas.items[2].state, QuotaState::Idle);
    }

    #[test]
    fn quotas_tab_renders_all_states_without_overlap() {
        let mut app = app();
        app.active_tab = ActiveTab::Quotas;
        app.quotas.items = quota_items();
        app.quotas.running = true;
        app.quotas.completed = 2;
        app.quotas.total = 3;
        let size = vec2(1140.0, 760.0);
        let rows = labels(&mut app, size);
        separate(
            &rows,
            &[
                "全部 (4)",
                "Antigravity (2)",
                "Codex (1)",
                "Claude Code (1)",
                "查询中 2/3",
                "按周限额 ↓",
                "取消",
                "查询全部",
                "Antigravity",
                "AG",
                "宿主机 · Antigravity",
                "尚未查询 · 点击右侧「刷新」或顶部「查询全部」",
                "沙盒 · Work",
                "正在查询额度...",
                "Codex",
                "档案 · personal",
                "test@example.com",
                "Plus",
                "绑定: 宿主机 · runaanis06",
                "刚刚",
                "主限额 · 5h",
                "84%",
                "1h 后重置",
                "剩余 84 次",
                "代码审查 · 7d",
                "12%",
                "即将重置",
                "按账号共享额度",
                "Claude Code",
                "Claude",
                "宿主机 · Claude Code",
                "5分钟前",
                "Token 过期",
                "请重新登录 Claude Code",
            ],
            size,
        );
        assert_eq!(rows.iter().filter(|r| r.0 == "刷新").count(), 5);
        for (i, (text, rect, clip)) in rows.iter().enumerate() {
            assert!(
                clip.expand(1.0).contains_rect(*rect),
                "clipped {text} {rect:?} {clip:?}"
            );
            for (other, bounds, _) in &rows[..i] {
                assert!(
                    !rect.intersects(*bounds),
                    "{text} {rect:?} overlaps {other} {bounds:?}"
                );
            }
        }
    }

    #[test]
    fn quotas_filter_and_non_blocking_invariant() {
        let mut app = app();
        app.quotas.items = quota_items();
        app.quotas.running = true;
        assert!(!app.is_busy && app.can_manage_boxes() && app.poll_due());
        assert!(app.update_blocker().is_none());
        assert!(app.add_account_blocker(AddAccountMode::Login).is_none());
        app.pending_vault_codex_login = Some(session());
        assert!(app.poll_due());
        app.active_tab = ActiveTab::Quotas;
        let rows = click(&mut app, WINDOW_SIZES[0], "Codex (1)");
        assert_eq!(app.quotas.filter, QuotaFilter::Codex);
        assert_eq!(app.quotas.visible().count(), 1);
        assert!(rows.iter().any(|r| r.0 == "查询 Codex"));
        assert!(rows.iter().any(|r| r.0 == "档案 · personal"));
        assert!(
            !rows
                .iter()
                .any(|r| r.0 == "沙盒 · Work" || r.0 == "宿主机 · Claude Code")
        );
        let id = app.quota_job_id;
        app.trigger_quota_query_one(&egui::Context::default(), "codex:profile:personal");
        assert_eq!(app.quota_job_id, id);
        app.cancel_quota_query();
        assert!(!app.quotas.running && app.quotas.cancel.load(Ordering::Relaxed));
        let key = app.quotas.items[1].key.clone();
        let identity_fingerprint = app.quotas.items[1].identity_fingerprint.clone();
        app.quota_tx
            .send((
                id,
                QuotaEvent::ItemStarted {
                    key,
                    identity_fingerprint,
                },
            ))
            .unwrap();
        app.drain_quota_events();
        assert_eq!(app.quotas.items[1].state, QuotaState::Idle);
        assert!(matches!(app.quotas.items[2].state, QuotaState::Ready(_)));
        assert!(matches!(
            app.quotas.items[3].state,
            QuotaState::Error { .. }
        ));

        // CodexHost displays binding badge when @host sandboxes share host quota.
        app.quotas.items.push(QuotaItem {
            key: AccountTarget::CodexHost.stable_key(),
            identity_fingerprint: "codex:host@example.com".into(),
            provider: Provider::Codex,
            target: AccountTarget::CodexHost,
            title: "宿主机 · Codex".into(),
            subtitle: "host@example.com".into(),
            bound_scopes: vec!["宿主机".into(), "LinkedBox".into()],
            state: QuotaState::Idle,
        });
        let host_rows = labels(&mut app, WINDOW_SIZES[1]);
        assert!(host_rows.iter().any(|r| r.0 == "绑定: 宿主机 · LinkedBox"));
    }

    #[test]
    fn quota_restart_ignores_stale_events_and_single_refresh_preserves_other_accounts() {
        let mut app = app();
        app.quotas.items = quota_items();
        let ctx = egui::Context::default();
        // Prevent the persistent coordinator from running real providers during this state test.
        app.quotas.coordinator_started = true;
        app.quotas.filter = QuotaFilter::Antigravity;
        app.trigger_quota_query_all(&ctx);
        assert!(app.quotas.running && !app.is_busy && app.can_manage_boxes() && app.poll_due());
        assert_eq!(app.quotas.total, 2);
        assert_eq!(app.quotas.active_batch_filter, QuotaFilter::Antigravity);
        let batch = app.quota_job_id;
        app.cancel_quota_query();

        app.trigger_quota_query_one(&ctx, "ag:host");
        assert_eq!(app.quotas.total, 1);
        assert_eq!(app.quotas.items[0].state, QuotaState::Loading);
        assert_eq!(app.quotas.items[1].state, QuotaState::Idle);
        assert!(matches!(app.quotas.items[2].state, QuotaState::Ready(_)));
        assert!(matches!(
            app.quotas.items[3].state,
            QuotaState::Error { .. }
        ));
        app.quota_tx
            .send((
                batch,
                QuotaEvent::ItemFinished {
                    key: "ag:host".into(),
                    identity_fingerprint: app.quotas.items[0].identity_fingerprint.clone(),
                    state: QuotaState::Idle,
                },
            ))
            .unwrap();
        app.quota_tx
            .send((batch, QuotaEvent::BatchFinished))
            .unwrap();
        app.drain_quota_events();
        assert!(app.quotas.running);
        assert_eq!(app.quotas.completed, 0);
        assert_eq!(app.quotas.items[0].state, QuotaState::Loading);

        app.cancel_quota_query();
        app.drain_quota_events();
        assert_eq!(app.quotas.items[0].state, QuotaState::Idle);
    }

    #[test]
    fn quotas_sort_by_weekly_remaining_descending_and_ring_row_fits() {
        let now = quota::now_unix_secs();
        let make_ag = |name: &str, gem_5h: f32, gem_week: f32, third_week: f32| QuotaItem {
            key: AccountTarget::AntigravityBox(name.into()).stable_key(),
            identity_fingerprint: format!("ag:{name}"),
            provider: Provider::Antigravity,
            target: AccountTarget::AntigravityBox(name.into()),
            title: format!("沙盒 · {name}"),
            subtitle: format!("{name}@example.com"),
            bound_scopes: vec![name.into()],
            state: QuotaState::Ready(quota::QuotaReport {
                plan: None,
                account_label: None,
                buckets: vec![
                    QuotaBucket {
                        group: "Gemini".into(),
                        label: "5h 窗口".into(),
                        remaining_fraction: gem_5h,
                        reset_at_unix: Some(now as i64 + 3600),
                        detail: None,
                    },
                    QuotaBucket {
                        group: "Gemini".into(),
                        label: "周限额".into(),
                        remaining_fraction: gem_week,
                        reset_at_unix: Some(now as i64 + 86400),
                        detail: None,
                    },
                    QuotaBucket {
                        group: "Claude & GPT".into(),
                        label: "5h 窗口".into(),
                        remaining_fraction: 1.0,
                        reset_at_unix: None,
                        detail: None,
                    },
                    QuotaBucket {
                        group: "Claude & GPT".into(),
                        label: "周限额".into(),
                        remaining_fraction: third_week,
                        reset_at_unix: None,
                        detail: None,
                    },
                ],
                extra_note: None,
                checked_at_unix: now,
            }),
        };
        let low = make_ag("low", 0.9, 0.16, 1.0);
        let mid_a = make_ag("mid_a", 0.5, 0.60, 0.4);
        let mid_b = make_ag("mid_b", 0.5, 0.60, 0.9);
        let high = make_ag("high", 0.2, 0.88, 0.5);
        let no_weekly = QuotaItem {
            key: AccountTarget::AntigravityBox("noweek".into()).stable_key(),
            identity_fingerprint: "ag:noweek".into(),
            provider: Provider::Antigravity,
            target: AccountTarget::AntigravityBox("noweek".into()),
            title: "沙盒 · noweek".into(),
            subtitle: "noweek@example.com".into(),
            bound_scopes: vec!["noweek".into()],
            state: QuotaState::Ready(quota::QuotaReport {
                plan: None,
                account_label: None,
                buckets: vec![QuotaBucket {
                    group: "Gemini".into(),
                    label: "5h 窗口".into(),
                    remaining_fraction: 1.0,
                    reset_at_unix: None,
                    detail: None,
                }],
                extra_note: None,
                checked_at_unix: now,
            }),
        };
        let idle = QuotaItem {
            key: AccountTarget::AntigravityBox("idle".into()).stable_key(),
            identity_fingerprint: "ag:idle".into(),
            provider: Provider::Antigravity,
            target: AccountTarget::AntigravityBox("idle".into()),
            title: "沙盒 · idle".into(),
            subtitle: "idle@example.com".into(),
            bound_scopes: vec!["idle".into()],
            state: QuotaState::Idle,
        };
        let err = QuotaItem {
            key: AccountTarget::AntigravityBox("err".into()).stable_key(),
            identity_fingerprint: "ag:err".into(),
            provider: Provider::Antigravity,
            target: AccountTarget::AntigravityBox("err".into()),
            title: "沙盒 · err".into(),
            subtitle: "err@example.com".into(),
            bound_scopes: vec!["err".into()],
            state: QuotaState::Error {
                kind: QuotaErrorKind::NotLoggedIn,
                message: "未登录".into(),
                checked_at_unix: now,
            },
        };

        let mut items = [&err, &low, &idle, &mid_a, &no_weekly, &high, &mid_b];
        items.sort_by_key(|item| quota_weekly_sort_key(item));
        let keys: Vec<&str> = items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "ag:box:high",
                "ag:box:mid_b",
                "ag:box:mid_a",
                "ag:box:low",
                "ag:box:noweek",
                "ag:box:idle",
                "ag:box:err",
            ]
        );

        // Verify 4 ring tiles fit neatly in one horizontal row at 1140x760 with zero overlap/clip.
        let mut app = app();
        app.active_tab = ActiveTab::Quotas;
        app.quotas.items = vec![low, high];
        let size = vec2(1140.0, 760.0);
        let rows = labels(&mut app, size);
        let high_pos = rows
            .iter()
            .find(|r| r.0 == "沙盒 · high")
            .unwrap()
            .1
            .top();
        let low_pos = rows
            .iter()
            .find(|r| r.0 == "沙盒 · low")
            .unwrap()
            .1
            .top();
        assert!(high_pos < low_pos, "expected high ({high_pos}) above low ({low_pos})");
        for (i, (text, rect, clip)) in rows.iter().enumerate() {
            assert!(
                clip.expand(1.0).contains_rect(*rect),
                "clipped {text} {rect:?} {clip:?}"
            );
            for (other, bounds, _) in &rows[..i] {
                assert!(
                    !rect.intersects(*bounds),
                    "{text} {rect:?} overlaps {other} {bounds:?}"
                );
            }
        }
        // All 4 Gemini/Claude&GPT labels of the first card share the same row (within 1-line/2-line vertical centering delta).
        let ring_tops: Vec<f32> = rows
            .iter()
            .filter(|r| {
                matches!(
                    r.0.as_str(),
                    "Gemini · 5h 窗口"
                        | "Gemini · 周限额"
                        | "Claude & GPT · 5h 窗口"
                        | "Claude & GPT · 周限额"
                )
            })
            .take(4)
            .map(|r| r.1.top())
            .collect();
        assert_eq!(ring_tops.len(), 4);
        assert!(
            ring_tops.iter().all(|y| (*y - ring_tops[0]).abs() < 12.0),
            "expected all 4 rings on one row, got tops: {ring_tops:?}"
        );
    }

    fn updates_app() -> BoxManagerApp {
        let mut app = app();
        app.active_tab = ActiveTab::Updates;
        app.updates.merge_catalog(catalog(&app.cfg));
        app
    }

    fn installed_local() -> Detection {
        Detection::Single(updater::LocalInstall {
            exe_path: r"C:\Apps\Tool.exe".into(),
            install_dir: r"C:\Apps".into(),
            version: "2.9.0".into(),
            kind: updater::InstallKind::Native,
            scope: updater::InstallScope::User,
        })
    }

    fn visible(rows: &[Painted], label: &str, size: egui::Vec2) -> egui::Rect {
        let (_, rect, clip) = rows.iter().find(|(t, _, _)| t == label).unwrap_or_else(|| {
            panic!(
                "missing {label} at {size:?}: {:?}",
                rows.iter().map(|r| &r.0).collect::<Vec<_>>()
            )
        });
        assert!(
            clip.expand(1.0).contains_rect(*rect)
                && egui::Rect::from_min_size(egui::Pos2::ZERO, size)
                    .expand(1.0)
                    .contains_rect(*rect),
            "clipped {label}: {rect:?} {clip:?} {size:?}"
        );
        *rect
    }

    fn separate(rows: &[Painted], labels: &[&str], size: egui::Vec2) {
        let mut seen = vec![];
        for label in labels {
            let rect = visible(rows, label, size);
            assert!(
                seen.iter().all(|r: &egui::Rect| !r.intersects(rect)),
                "overlap {label} {rect:?} {seen:?}"
            );
            seen.push(rect);
        }
    }

    #[test]
    fn five_tabs_keep_order_and_header_clear_at_both_sizes() {
        let mut app = updates_app();
        app.quotas.items.clear();
        for size in WINDOW_SIZES {
            for tab in [
                ActiveTab::Launch,
                ActiveTab::AuthCenter,
                ActiveTab::Quotas,
                ActiveTab::Updates,
                ActiveTab::ManageBoxes,
            ] {
                app.active_tab = tab;
                let rows = labels(&mut app, size);
                let mut right = 0.0;
                for text in [
                    "AgentBox",
                    "工作台",
                    "账号",
                    "额度",
                    "更新",
                    "管理",
                    "刷新",
                    "同步配置",
                ] {
                    let rect = visible(&rows, text, size);
                    assert!(
                        rect.left() > right && rect.bottom() < 62.0,
                        "{text} {rect:?}"
                    );
                    right = rect.right();
                }
                if tab == ActiveTab::Quotas {
                    separate(
                        &rows,
                        &[
                            "全部 (0)",
                            "Antigravity (0)",
                            "Codex (0)",
                            "Claude Code (0)",
                            "已查 0/0",
                            "查询全部",
                            "当前范围内尚未发现可查询额度的账号。",
                            "前往「账号」",
                        ],
                        size,
                    );
                }
                if tab == ActiveTab::Updates {
                    separate(
                        &rows,
                        &[
                            "程序更新",
                            "检查更新",
                            "更新全部",
                            "缓存 ▾",
                            "全部",
                            "可更新",
                            "已安装",
                            "未安装",
                            "详情 ▾",
                            "下载",
                        ],
                        size,
                    );
                }
            }
        }
    }

    #[test]
    fn all_nine_builtin_rows_are_reachable_at_both_sizes() {
        let mut app = updates_app();
        assert_eq!(app.updates.rows.len(), 9);
        for size in WINDOW_SIZES {
            let top = labels(&mut app, size);
            let bottom = labels_after_scroll(&mut app, size, 10000.0);
            for row in &app.updates.rows {
                let name = row.target.display_name();
                let (_, rect, _) = top
                    .iter()
                    .chain(&bottom)
                    .find(|(t, r, c)| t == &name && c.expand(1.0).contains_rect(*r))
                    .unwrap_or_else(|| panic!("unreachable {name} {size:?}"));
                assert!(rect.right() < size.x);
            }
        }
    }

    #[test]
    fn update_long_values_fit_and_details_keep_full_path() {
        for size in WINDOW_SIZES {
            let mut app = updates_app();
            let mut local = catalog(&app.cfg);
            let (target, _) = local.pop().unwrap();
            let target_id = target.id().to_owned();
            let display = target.display_name();
            let src = target.source_label();
            let Detection::Single(mut install) = installed_local() else {
                unreachable!()
            };
            let path = format!(r"C:\Apps\{}\tool.exe", "long".repeat(55));
            install.exe_path = path.clone().into();
            install.version = "123456789.".repeat(9);
            let version = install.version.clone();
            app.updates
                .merge_catalog(vec![(target, Ok(Detection::Single(install)))]);
            app.updates.expanded = Some(target_id);
            let rows = labels(&mut app, size);
            separate(
                &rows,
                &[
                    &display,
                    src,
                    &version,
                    "收起 ▴",
                    "待检查",
                    "检查",
                    &format!("本地路径  {path}"),
                ],
                size,
            );
        }
    }

    #[test]
    fn update_progress_survives_navigation_and_unknown_requires_verification() {
        for size in WINDOW_SIZES {
            let mut app = updates_app();
            app.updates.current = "cursor".into();
            app.updates.phase = UpdatePhase::Preparing(Action::Download);
            app.updates.progress = Some(Progress {
                downloaded: 1048576,
                total: Some(2097152),
                bytes_per_second: 524288,
            });
            app.active_tab = ActiveTab::ManageBoxes;
            let _ = labels(&mut app, size);
            app.active_tab = ActiveTab::Updates;
            let rows = labels(&mut app, size);
            separate(
                &rows,
                &["正在下载", "取消", "1.00 MB / 2.00 MB · 0.50 MB/s"],
                size,
            );
            app.updates.progress.as_mut().unwrap().total = None;
            visible(
                &labels(&mut app, size),
                "已下载 1048576 字节 · 0.50 MB/s",
                size,
            );
            app.updates.progress = None;
            app.updates.phase = UpdatePhase::Deploying;
            let rows = labels(&mut app, size);
            visible(&rows, "正在部署", size);
            assert!(!rows.iter().any(|r| r.0 == "取消"));
            app.updates.phase = UpdatePhase::DeploymentUnknown;
            app.updates.sync_required = true;
            let rows = labels(&mut app, size);
            separate(
                &rows,
                &[
                    "重新核验本地状态",
                    "安装路径已更新，请点击右上角「同步配置」以更新沙盒只读保护规则",
                ],
                size,
            );
            assert!(rows.iter().any(|r| r.0.contains("部署结果未知")));
            app.updates.merge_catalog(catalog(&app.cfg));
            assert!(app.is_config_locked());
            app.updates.phase = UpdatePhase::Verifying;
            let mut detected = catalog(&app.cfg);
            detected
                .iter_mut()
                .find(|(t, _)| t.id() == "cursor")
                .unwrap()
                .1 = Ok(installed_local());
            app.update_tx
                .send((
                    0,
                    UpdateEvent::Verified {
                        catalog: detected,
                        resolved: HashMap::new(),
                        target_has_running: false,
                    },
                ))
                .unwrap();
            app.drain_update_events(&egui::Context::default());
            assert!(!app.is_config_locked());
        }
    }

    #[test]
    fn conflict_modal_groups_processes_and_requires_separate_force_action() {
        for size in WINDOW_SIZES {
            let mut app = updates_app();
            app.updates.phase = UpdatePhase::Confirming;
            let conflict = |pid, owner| updater::Conflict {
                process: winapi::ProcessIdentity {
                    pid,
                    creation_time: 42,
                    image_path: format!(r"C:\Apps\tool{pid}.exe").into(),
                },
                owner,
            };
            app.updates.conflicts = vec![
                conflict(123, sandboxie::ProcessOwner::Host),
                conflict(456, sandboxie::ProcessOwner::ManagedBox("Work".into())),
            ];
            app.modal = ModalState::ConfirmUpdateConflicts(Confirmation::Graceful);
            let rows = labels(&mut app, size);
            separate(
                &rows,
                &[
                    "确认关闭冲突进程",
                    "宿主机",
                    "沙盒 Work",
                    "PID 123",
                    "tool123.exe",
                    "PID 456",
                    "tool456.exe",
                    "将仅关闭上述已确认的程序，不会关闭整个沙盒",
                    "取消",
                    "关闭并继续更新",
                ],
                size,
            );
            assert!(!rows.iter().any(|r| r.0 == "强制终止并继续更新"));
            app.updates.conflicts.remove(0);
            app.modal = ModalState::ConfirmUpdateConflicts(Confirmation::ForceAfterTimeout);
            let rows = labels(&mut app, size);
            separate(
                &rows,
                &[
                    "优雅关闭超时，以下进程仍在运行",
                    "沙盒 Work",
                    "PID 456",
                    "取消",
                    "强制终止并继续更新",
                ],
                size,
            );
            assert!(!rows.iter().any(|r| r.0 == "PID 123"));
            app.pending_vault_codex_login = Some(session());
            let _ = labels(&mut app, size);
            assert!(matches!(app.modal, ModalState::None));
            assert!(!app.is_config_locked());
        }
    }

    #[test]
    fn checking_and_downloading_preserve_login_polling_and_recovery_banner() {
        let mut app = updates_app();
        app.pending_vault_codex_login = Some(session());
        for action in [Action::Check, Action::Download] {
            app.updates.phase = UpdatePhase::Preparing(action);
            app.last_poll_at = Instant::now() - Duration::from_millis(1501);
            assert!(app.poll_due() && !app.is_config_locked());
            assert!(app.update_blocker().is_none() && app.deployment_blocker().is_some());
            app.last_poll_at = Instant::now();
            assert!(!app.poll_due());
        }
        app.login_state = LoginState::Interrupted;
        for size in WINDOW_SIZES {
            let rows = labels(&mut app, size);
            separate(
                &rows,
                &[
                    "重新接管检测",
                    "尝试恢复并清理",
                    "程序更新",
                    "检查更新",
                    "请先完成或恢复 Codex 登录，再部署更新。",
                    "取消",
                ],
                size,
            );
        }
    }

    #[test]
    fn deployment_checks_every_blocker_and_config_epoch() {
        let mut app = updates_app();
        assert_eq!(app.frozen_blocker(), None);
        for state in [
            LoginState::Invalid("bad".into()),
            LoginState::RestoreFailed("bad".into()),
            LoginState::Interrupted,
        ] {
            app.login_state = state;
            assert!(app.deployment_blocker().is_some());
        }
        app.login_state = LoginState::Waiting;
        app.is_busy = true;
        assert!(app.deployment_blocker().is_some());
        app.is_busy = false;
        app.pending_config_reload = true;
        assert!(app.deployment_blocker().is_some());
        app.pending_config_reload = false;
        app.ini_read_error = Some("bad".into());
        assert!(app.deployment_blocker().is_some());
        app.ini_read_error = None;
        app.last_reload_error = Some("bad".into());
        assert!(app.deployment_blocker().is_some());
        app.last_reload_error = None;
        app.bump_config_epoch();
        assert!(app.frozen_blocker().is_some());
        for i in 0..3 {
            app.in_sandbox = i == 0;
            app.is_admin = i == 1;
            app.cfg.load_error = (i == 2).then(|| "bad".into());
            let reason = app.update_blocker().unwrap();
            assert_eq!(app.deployment_blocker(), Some(reason));
            let rows = labels(&mut app, WINDOW_SIZES[0]);
            visible(&rows, reason, WINDOW_SIZES[0]);
            visible(
                &rows,
                &app.updates.rows[0].target.display_name(),
                WINDOW_SIZES[0],
            );
        }
    }

    #[test]
    fn close_deploy_and_unknown_lock_writes_and_launch() {
        let mut app = updates_app();
        for phase in [
            UpdatePhase::Closing(Confirmation::Graceful),
            UpdatePhase::Closing(Confirmation::ForceAfterTimeout),
            UpdatePhase::Deploying,
            UpdatePhase::DeploymentUnknown,
            UpdatePhase::Verifying,
        ] {
            app.updates.phase = phase;
            assert!(app.is_config_locked() && !app.can_manage_boxes());
            assert!(app.add_account_blocker(AddAccountMode::Login).is_some());
            assert!(!app.can_apply_binding("Work", None, "@host"));
            let ctx = egui::Context::default();
            app.trigger_launch_target(&ctx, "codex_cli".into());
            app.trigger_sync_all(&ctx);
            app.trigger_start_vault_codex_login(&ctx);
            app.set_tool_path(&ctx, "codex_cli", Some("none".into()));
            assert!(
                !app.is_busy
                    && matches!(app.modal, ModalState::None)
                    && app.cfg.custom_tool_paths.is_empty()
            );
        }
    }

    #[test]
    fn stale_events_are_ignored_and_worker_panic_unlocks() {
        let mut app = updates_app();
        app.update_job_id = 8;
        app.updates.phase = UpdatePhase::Closing(Confirmation::Graceful);
        let ctx = egui::Context::default();
        app.update_tx
            .send((7, UpdateEvent::Failed("stale".into())))
            .unwrap();
        app.update_tx
            .send((7, UpdateEvent::Progress("stale".into(), None)))
            .unwrap();
        app.drain_update_events(&ctx);
        assert!(app.is_config_locked() && app.updates.current.is_empty());
        let guard = UpdateWorkerPanicGuard {
            tx: app.update_tx.clone(),
            ctx: ctx.clone(),
            id: 8,
        };
        assert!(
            thread::spawn(move || {
                let _guard = guard;
                panic!("simulated update failure")
            })
            .join()
            .is_err()
        );
        app.drain_update_events(&ctx);
        assert!(!app.is_config_locked() && app.status_text.contains("异常退出"));
    }

    #[test]
    fn only_installed_available_targets_are_frozen() {
        let mut app = updates_app();
        for (i, row) in app.updates.rows.iter_mut().enumerate() {
            if i != 1 {
                row.local = Ok(installed_local());
            }
            row.status = match i {
                0 | 1 => Status::Available,
                2 => Status::InstallConflict,
                3 => Status::Missing,
                4 => Status::ChannelManaged,
                _ => Status::Current,
            };
        }
        assert_eq!(app.updates.selection(Action::Deploy), ["ag_agent"]);
        assert_eq!(app.updates.selection(Action::Check).len(), 9);
    }

    #[test]
    fn snapshot_merges_by_id_preserving_cached_release_and_artifact() {
        let mut app = updates_app();
        app.updates.merge_catalog(catalog(&app.cfg));
        for row in &mut app.updates.rows {
            row.status = Status::Downloaded;
            row.release = Some(Release {
                version: Some("3.0".into()),
                url: String::new(),
                digest: None,
                publisher: None,
                method: updater::Method::Npm,
                notes: row.target.id().into(),
            });
            row.artifact = Some(updater::Artifact {
                path: "cache".into(),
                verification: Verification::Verified,
                subject: Some("Signer".into()),
                final_url: "https://example.org/tool".into(),
                digest: vec![0; 32],
                identity: (1, 2, 3),
            });
        }
        let mut local = catalog(&app.cfg);
        local.reverse();
        app.updates.merge_catalog(local);
        for row in &app.updates.rows {
            assert_eq!(row.release.as_ref().unwrap().notes, row.target.id());
            assert_eq!(row.status, Status::Downloaded);
            assert!(row.has_cache());
        }
    }

    fn click(app: &mut BoxManagerApp, size: egui::Vec2, label: &str) -> Vec<Painted> {
        let pos = visible(&labels(app, size), label, size).center();
        let ctx = egui::Context::default();
        setup_chinese_fonts(&ctx);
        setup_dark_style(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        let _ = ctx.run(input.clone(), |ctx| app.render(ctx));
        let _ = ctx.run(input.clone(), |ctx| app.render(ctx));
        for pressed in [true, false] {
            let mut frame = input.clone();
            frame.events = vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::default(),
                },
            ];
            let _ = ctx.run(frame, |ctx| app.render(ctx));
        }
        let _ = ctx.run(input.clone(), |ctx| app.render(ctx));
        painted(ctx.run(input, |ctx| app.render(ctx)))
    }

    #[test]
    fn inline_actions_and_menus_respond_to_pointer_at_both_sizes() {
        for size in WINDOW_SIZES {
            let mut app = updates_app();
            app.active_tab = ActiveTab::Launch;
            let rows = click(&mut app, size, "更多 ▾");
            separate(&rows, &["测试打开链接", "编辑沙盒", "打开沙盒目录"], size);
            assert!(!rows.iter().any(|r| r.0 == "打开隔离区"));
            click(&mut app, size, "更新");
            assert_eq!(app.active_tab, ActiveTab::Updates);
            let rows = click(&mut app, size, "缓存 ▾");
            separate(&rows, &["打开缓存目录", "清理已下载缓存"], size);
            app.updates.phase = UpdatePhase::Preparing(Action::Download);
            click(&mut app, size, "取消");
            assert!(app.updates.cancel.load(Ordering::Relaxed));
            assert!(app.poll_due());
        }
    }

    #[test]
    fn conflict_diagnosis_renders_readonly_paths_and_reveal_at_both_sizes() {
        for size in WINDOW_SIZES {
            let mut app = updates_app();
            app.cfg.user_home = r"C:\Users\cc".into();
            let official = updater::LocalInstall {
                exe_path: PathBuf::from(r"C:\Users\cc\AppData\Local\agy\bin\agy.exe"),
                install_dir: PathBuf::from(r"C:\Users\cc\AppData\Local\agy\bin"),
                version: "1.5.31".into(),
                kind: updater::InstallKind::Portable,
                scope: updater::InstallScope::User,
            };
            let legacy = updater::LocalInstall {
                exe_path: PathBuf::from(r"C:\Users\cc\.gemini\bin\agy.exe"),
                install_dir: PathBuf::from(r"C:\Users\cc\.gemini\bin"),
                version: "1.5.24".into(),
                kind: updater::InstallKind::Portable,
                scope: updater::InstallScope::User,
            };
            let mut local_cat = catalog(&app.cfg);
            local_cat
                .iter_mut()
                .find(|(t, _)| t.id() == "agy_cli")
                .unwrap()
                .1 = Ok(Detection::Conflict(vec![legacy.clone(), official.clone()]));
            app.updates.merge_catalog(local_cat);

            let rows = labels(&mut app, size);
            separate(
                &rows,
                &["Antigravity CLI (agy)", "多副本冲突", "副本冲突", "解决冲突"],
                size,
            );

            let rows = click(&mut app, size, "解决冲突");
            assert_eq!(app.updates.expanded.as_deref(), Some("agy_cli"));
            assert!(!rows.iter().any(|r| r.0 == "一键清理非官方旧副本"));
            assert!(!rows.iter().any(|r| r.0 == "清理此副本…"));
            separate(
                &rows,
                &[
                    &format!("路径  {}", legacy.exe_path.display()),
                    &format!("路径  {}", official.exe_path.display()),
                    "打开目录",
                ],
                size,
            );
        }
    }

    #[test]
    fn reload_error_blocks_launch_wake_resets_and_login_and_unknown_can_recover() {
        let mut app = updates_app();
        let ctx = egui::Context::default();

        // 1. B-03: last_reload_error blocks launch, wake, auth resets, and Codex login
        app.last_reload_error = Some("Start.exe /reload failed".into());
        assert!(app.add_account_blocker(AddAccountMode::Login).is_some());
        app.trigger_launch_target(&ctx, "ag_agent".into());
        app.trigger_wake_target(&ctx, "ag_agent".into());
        app.trigger_reset_box_auth(&ctx, "Work".into());
        app.trigger_reset_box_gpt_auth(&ctx, "Work".into());
        app.trigger_start_vault_codex_login(&ctx);
        assert!(!app.is_busy);
        assert!(app.status_text.contains("重新同步并重载"));
        app.last_reload_error = None;

        // 2. UI B-1: UpdateEvent::Failed during Deploying enters DeploymentUnknown (never Idle),
        //    Verified with running process keeps lock without manual unlock,
        //    Verified with non-Single + no running process enables explicit manual unlock!
        app.updates.current = "cursor".into();
        app.updates.phase = UpdatePhase::Deploying;
        app.update_tx
            .send((app.update_job_id, UpdateEvent::Failed("worker panic".into())))
            .unwrap();
        app.drain_update_events(&ctx);
        assert_eq!(app.updates.phase, UpdatePhase::DeploymentUnknown);
        assert!(app.is_config_locked());

        app.updates.phase = UpdatePhase::Verifying;
        app.updates.epoch = app.config_epoch;
        app.update_tx
            .send((
                app.update_job_id,
                UpdateEvent::Verified {
                    catalog: catalog(&app.cfg),
                    resolved: HashMap::new(),
                    target_has_running: true,
                },
            ))
            .unwrap();
        app.drain_update_events(&ctx);
        assert_eq!(app.updates.phase, UpdatePhase::DeploymentUnknown);
        assert!(
            !app.updates
                .unknown_ctx
                .as_ref()
                .is_some_and(|c| c.verified_non_single && !c.has_running_conflict)
        );

        app.updates.phase = UpdatePhase::Verifying;
        app.updates.epoch = app.config_epoch;
        app.update_tx
            .send((
                app.update_job_id,
                UpdateEvent::Verified {
                    catalog: catalog(&app.cfg),
                    resolved: HashMap::new(),
                    target_has_running: false,
                },
            ))
            .unwrap();
        app.drain_update_events(&ctx);
        assert_eq!(app.updates.phase, UpdatePhase::DeploymentUnknown);
        assert!(
            app.updates
                .unknown_ctx
                .as_ref()
                .is_some_and(|c| c.verified_non_single && !c.has_running_conflict)
        );
        app.refresh_in_flight = true;
        app.confirm_manual_unlock_deployment_unknown(&ctx);
        assert_eq!(app.updates.phase, UpdatePhase::Idle);
        assert!(!app.is_config_locked());

        // 3. UI B-3: SnapshotReady while is_busy defers instead of overwriting self.cfg
        app.is_busy = true;
        app.cfg.user_home = r"C:\Users\original".into();
        let mut stale_cfg = app.cfg.clone();
        stale_cfg.user_home = r"C:\Users\overwritten".into();
        app.tx
            .send(WorkerEvent::SnapshotReady {
                epoch: app.config_epoch,
                payload: Box::new(SnapshotPayload {
                    catalog: Vec::new(),
                    cfg: stale_cfg,
                    snapshot: SandboxSnapshot {
                        ini_read_error: None,
                        host_accounts: HashMap::new(),
                        managed: Vec::new(),
                        unmanaged_names: Vec::new(),
                    },
                    temp_login_box_status: sandboxie::TempCodexLoginBoxStatus::Ready,
                    chrome_profiles: Vec::new(),
                    chrome_extensions: Vec::new(),
                    chrome_external_ext_ids: Vec::new(),
                    codex_auth_profiles: Vec::new(),
                    quota_items: Vec::new(),
                    resolved_target_exes: HashMap::new(),
                    antigravity_protocol_blocked: false,
                    sync_path_fields: true,
                }),
            })
            .unwrap();
        app.drain_worker_events(&ctx);
        assert_eq!(app.cfg.user_home, r"C:\Users\original");
        assert_eq!(app.pending_refresh, Some(true));
        app.is_busy = false;

        // 4. Method::Archive excluded from available(), and version_line normalizes v-prefix
        let row = &mut app.updates.rows[0];
        row.local = Ok(Detection::Single(updater::LocalInstall {
            exe_path: PathBuf::from(r"D:\Apps\codex.exe"),
            install_dir: PathBuf::from(r"D:\Apps"),
            version: "1.2.0".into(),
            kind: updater::InstallKind::Portable,
            scope: updater::InstallScope::User,
        }));
        row.status = Status::Available;
        row.release = Some(Release {
            version: Some("v1.2.0".into()),
            url: "https://github.com/openai/codex/releases/download/v1.2.0/a.zip".into(),
            digest: None,
            publisher: None,
            method: updater::Method::Archive,
            notes: String::new(),
        });
        assert!(!row.available());
        assert_eq!(row.version_line(), "1.2.0");
    }

    #[test]
    fn codex_account_display_name_inline_edit_and_readonly_email() {
        let dir = crate::winapi::unique_temp_path(&std::env::temp_dir().join("agentbox-ui-rename"));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("config.json");
        let mut app = app();
        app.cfg_path = cfg_path.clone();
        app.cfg.host_codex_auth_profile = Some("personal".into());
        app.cfg.set_box_codex_auth_profile("Work", Some("personal"));
        app.cfg.save(&cfg_path).unwrap();
        app.codex_auth_profiles = vec![
            CodexAuthProfileInfo {
                id: "personal".into(),
                account_display: "alice@example.com (Plus)".into(),
                file_path: dir.join("personal.json"),
            },
            CodexAuthProfileInfo {
                id: "backup_1".into(),
                account_display: "bob@example.com (Team)".into(),
                file_path: dir.join("backup_1.json"),
            },
        ];
        app.quotas.items = quota_items();
        let cached_state = app.quotas.items[2].state.clone();
        app.active_tab = ActiveTab::AuthCenter;

        // Opening inline editor never uses ModalState and fits both window sizes without overlap.
        app.edit_codex_profile_id = "personal".into();
        app.edit_codex_profile_name = "personal".into();
        for size in [vec2(960.0, 650.0), vec2(1140.0, 760.0)] {
            let rows = labels(&mut app, size);
            assert!(matches!(app.modal, ModalState::None));
            separate(
                &rows,
                &[
                    "personal",
                    "收起",
                    "账号名称",
                    "保存",
                    "取消",
                    "邮箱信息",
                    "（导入内容，不可编辑）",
                    "backup_1",
                    "bob@example.com (Team)",
                    "编辑",
                ],
                size,
            );
        }

        // Validation rejects empty, overly long, control chars, and conflicts with other profiles.
        assert!(app.validate_edit_codex_profile_name("personal", "   ").is_err());
        assert!(
            app.validate_edit_codex_profile_name("personal", &"名".repeat(49))
                .is_err()
        );
        assert!(
            app.validate_edit_codex_profile_name("personal", "bad\nname")
                .is_err()
        );
        assert!(
            app.validate_edit_codex_profile_name("personal", "BACKUP_1")
                .is_err()
        );

        // Save Chinese/spaced display name: persists to config.json, keeps profile ID & email intact,
        // and updates dropdown label + quota title while preserving cached QuotaState.
        let ctx = egui::Context::default();
        assert!(app.save_codex_profile_display_name(&ctx, "personal", Some("  主力账号 Pro  ")));
        assert!(app.edit_codex_profile_id.is_empty());
        assert_eq!(app.cfg.get_codex_profile_display_name("personal"), "主力账号 Pro");
        assert_eq!(app.cfg.host_codex_auth_profile.as_deref(), Some("personal"));
        assert_eq!(app.cfg.get_box_codex_auth_profile("Work"), Some("personal"));
        assert_eq!(
            app.codex_auth_profiles[0].account_display,
            "alice@example.com (Plus)"
        );
        assert_eq!(
            app.format_codex_binding_label("personal"),
            "主力账号 Pro (alice@example.com (Plus))"
        );
        assert_eq!(app.quotas.items[2].title, "档案 · 主力账号 Pro");
        assert_eq!(app.quotas.items[2].state, cached_state);
        let reloaded = AppConfig::load(&cfg_path, None);
        assert_eq!(
            reloaded.get_codex_profile_display_name("personal"),
            "主力账号 Pro"
        );

        // Conflict check also prevents another profile from reusing an active custom name or hidden ID.
        assert!(
            app.validate_edit_codex_profile_name("backup_1", "主力账号 pro")
                .is_err()
        );
        assert!(
            app.validate_edit_codex_profile_name("backup_1", "personal")
                .is_err()
        );

        // With custom name active, inline editor shows "恢复默认" without overlap at both sizes.
        app.edit_codex_profile_id = "personal".into();
        app.edit_codex_profile_name = "主力账号 Pro".into();
        for size in [vec2(960.0, 650.0), vec2(1140.0, 760.0)] {
            let rows = labels(&mut app, size);
            separate(
                &rows,
                &[
                    "主力账号 Pro",
                    "保存",
                    "恢复默认",
                    "取消",
                    "邮箱信息",
                    "（导入内容，不可编辑）",
                ],
                size,
            );
        }

        // Reset back to default removes codexProfileNames entry and restores default ID everywhere.
        assert!(app.save_codex_profile_display_name(&ctx, "personal", None));
        assert!(!app.cfg.has_custom_codex_profile_name("personal"));
        assert!(app.cfg.codex_profile_names.is_empty());
        assert_eq!(app.quotas.items[2].title, "档案 · personal");
        assert_eq!(
            app.format_codex_binding_label("personal"),
            "personal (alice@example.com (Plus))"
        );

        // Blocked in sandbox or when config is locked / corrupt.
        app.in_sandbox = true;
        assert!(!app.save_codex_profile_display_name(&ctx, "personal", Some("新名字")));
        app.in_sandbox = false;
        app.cfg.load_error = Some("corrupt".into());
        assert!(!app.save_codex_profile_display_name(&ctx, "personal", Some("新名字")));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

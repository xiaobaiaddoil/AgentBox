use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Margin, Stroke, vec2};

use crate::agents::{BUILTIN_PRESETS, TargetKind};
use crate::config::{AppConfig, ChromeExtensionInfo, ChromeProfileInfo, CodexAuthProfileInfo};
use crate::sandboxie::{self, SandboxInfo, SandboxSnapshot};
use crate::winapi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Launch,
    AuthCenter,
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
    cfg: AppConfig,
    snapshot: SandboxSnapshot,
    login_ready_boxes: Vec<String>,
    chrome_profiles: Vec<ChromeProfileInfo>,
    chrome_extensions: Vec<ChromeExtensionInfo>,
    chrome_external_ext_ids: Vec<String>,
    codex_auth_profiles: Vec<CodexAuthProfileInfo>,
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
    ConfirmCloseRunningSync { running_names: Vec<String> },
    ConfirmDeleteBox { target: String },
    ConfirmResetBoxAuth { target: String },
    ConfirmResetBoxGptAuth { target: String },
    ConfirmDeleteCodexProfile { profile_id: String },
    ConfirmStartSbieSvc,
    ConfirmResetCorruptConfig,
    ConfirmFixChromeRegistry,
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
    current: Option<&sandboxie::VaultCodexLoginSession>,
    key: Option<&(String, u64)>,
) -> bool {
    match (current, key) {
        (Some(sess), Some((box_name, started_at))) => {
            sess.runner_box.eq_ignore_ascii_case(box_name) && sess.started_at == *started_at
        }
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
    let s1 = sandboxie::VaultCodexLoginSession {
        runner_box: "boxA".into(),
        login_chrome_profile: None,
        box_user_dir: dir.clone(),
        auth_file_path: dir.join("auth.json"),
        prev_auth_backup_path: None,
        started_at: 100,
        status_note: String::new(),
        isolation_failed: false,
    };
    assert!(login_session_matches_key(Some(&s1), Some(&("boxA".into(), 100))));
    assert!(!login_session_matches_key(Some(&s1), Some(&("boxA".into(), 99))));
    assert!(!login_session_matches_key(Some(&s1), Some(&("boxB".into(), 100))));
    assert!(!login_session_matches_key(None, Some(&("boxA".into(), 100))));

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
    ReloadFinished(Option<String>),
    LoginFinished {
        message: String,
        restore_error: Option<String>,
        import_failed: bool,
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
        vault_login_key: Option<(String, u64)>,
    },
    VaultCodexLoginStarted {
        session: Box<sandboxie::VaultCodexLoginSession>,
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

pub struct BoxManagerApp {
    cfg: AppConfig,
    cfg_path: PathBuf,
    in_sandbox: bool,
    is_admin: bool,

    active_tab: ActiveTab,
    host_accounts: HashMap<String, String>,
    sandboxes: Vec<SandboxInfo>,
    unmanaged_boxes: Vec<String>,
    login_ready_boxes: Vec<String>,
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
    import_codex_from_box: String,
    host_codex_profile_sel: String,
    vault_login_chrome_prof: String,
    pending_vault_codex_login: Option<sandboxie::VaultCodexLoginSession>,
    login_state: LoginState,
    wait_since: u64,
    launch_chrome_profile_sel: String,
    launch_codex_profile_sel: String,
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
}

impl BoxManagerApp {
    pub fn new(cc: &eframe::CreationContext<'_>, cfg_path: PathBuf) -> Self {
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
        app.spawn_refresh(&cc.egui_ctx, true);
        app
    }

    fn initial(cfg: AppConfig, cfg_path: PathBuf, in_sandbox: bool, is_admin: bool) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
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
            login_ready_boxes: Vec::new(),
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
            import_codex_from_box: String::new(),
            host_codex_profile_sel: String::new(),
            vault_login_chrome_prof: String::new(),
            pending_vault_codex_login: None,
            login_state: LoginState::Waiting,
            wait_since: 0,
            launch_chrome_profile_sel: String::new(),
            launch_codex_profile_sel: String::new(),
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
        }
    }

    fn bump_config_epoch(&mut self) {
        self.config_epoch = self.config_epoch.wrapping_add(1);
    }

    fn login_occupies(&self, name: &str) -> bool {
        self.pending_vault_codex_login
            .as_ref()
            .is_some_and(|s| s.runner_box.eq_ignore_ascii_case(name))
    }

    fn is_config_locked(&self) -> bool {
        self.is_busy || self.pending_config_reload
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
            if !winapi::is_in_sandbox() && cfg.managed_boxes.is_none() && cfg.load_error.is_none()
                && let Ok(lines) = sandboxie::read_ini_lines_auto(&cfg.ini_path())
            {
                sandboxie::ensure_managed_boxes_migrated(&mut cfg, &cfg_path, &lines);
            }
            let snapshot = sandboxie::get_sandbox_snapshot(&cfg);
            // Cache isolation checks off the UI thread. Login rechecks rules and PIDs.
            let login_ready_boxes = snapshot.managed.iter()
                .filter(|s| cfg.is_agent_enabled("codex") && cfg.is_box_managed(&s.name))
                .filter(|s| sandboxie::check_gpt_auth_isolation_error(&cfg, &s.name).is_none())
                .map(|s| s.name.clone())
                .collect();
            let chrome_profiles = crate::config::list_chrome_profiles(&cfg.user_home);
            let chrome_extensions = crate::config::list_chrome_extensions(
                &cfg.user_home,
                &cfg.chrome_ext_source_profile,
            );
            let chrome_external_ext_ids = winapi::read_chrome_external_extension_ids();
            let codex_auth_profiles = sandboxie::list_codex_auth_profiles(&cfg);
            let resolved_target_exes = collect_resolved_target_exes(&cfg);
            let antigravity_protocol_blocked = winapi::is_antigravity_protocol_blocked();
            guard.send(WorkerEvent::SnapshotReady {
                epoch,
                payload: Box::new(SnapshotPayload {
                    cfg,
                    snapshot,
                    login_ready_boxes,
                    chrome_profiles,
                    chrome_extensions,
                    chrome_external_ext_ids,
                    codex_auth_profiles,
                    resolved_target_exes,
                    antigravity_protocol_blocked,
                    sync_path_fields,
                }),
            });
        });
    }

    fn spawn_running_poll(&mut self, ctx: &egui::Context) {
        if self.refresh_in_flight || self.sandboxes.is_empty() {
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
            let vault_login_ready = pending_session
                .as_ref()
                .is_some_and(sandboxie::is_vault_codex_login_auth_ready);
            let vault_login_key = pending_session
                .as_ref()
                .map(|s| (s.runner_box.clone(), s.started_at));
            guard.send(WorkerEvent::RunningPollReady {
                epoch,
                states,
                codex_accounts,
                ag_accounts,
                vault_login_ready,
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
        self.cfg = payload.cfg;
        self.ini_read_error = payload.snapshot.ini_read_error;
        self.host_accounts = payload.snapshot.host_accounts;
        self.sandboxes = payload.snapshot.managed;
        self.unmanaged_boxes = payload.snapshot.unmanaged_names;
        self.login_ready_boxes = payload.login_ready_boxes;
        self.chrome_profiles = payload.chrome_profiles;
        self.chrome_extensions = payload.chrome_extensions;
        self.chrome_external_ext_ids = payload.chrome_external_ext_ids;
        self.codex_auth_profiles = payload.codex_auth_profiles;
        self.resolved_target_exes = payload.resolved_target_exes;
        self.antigravity_protocol_blocked = payload.antigravity_protocol_blocked;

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
            self.launch_synced_box = None;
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
                .map(|p| p.label())
                .unwrap_or_else(|| format!("{trimmed} (档案未找到)"))
        }
    }

    fn drain_worker_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                WorkerEvent::SnapshotReady { epoch, payload } => {
                    self.refresh_in_flight = false;
                    let sync_path_fields = payload.sync_path_fields;
                    if epoch == self.config_epoch {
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
                    if vault_login_ready
                        && epoch == self.config_epoch
                        && login_session_matches_key(
                            self.pending_vault_codex_login.as_ref(),
                            vault_login_key.as_ref(),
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
                        }
                        Err(e) => self.login_state = LoginState::Invalid(e),
                        Ok(None) => {}
                    }
                }
                WorkerEvent::ReloadFinished(error) => self.last_reload_error = error,
                WorkerEvent::VaultCodexLoginStarted { session } => {
                    if session.isolation_failed {
                        self.modal = ModalState::Alert {
                            title: "账号隔离告警".into(),
                            message: ISOLATION_ALERT.into(),
                        };
                    }
                    self.is_busy = false;
                    self.busy_label.clear();
                    self.status_text = session.status_note.clone();
                    self.wait_since = session.started_at;
                    self.login_state = LoginState::Waiting;
                    self.add_account_mode = None;
                    self.pending_vault_codex_login = Some(*session);
                }
                WorkerEvent::LoginFinished { message, restore_error, import_failed } => {
                    self.is_busy = false;
                    self.busy_label.clear();
                    self.login_state = if let Some(e) = restore_error {
                        LoginState::RestoreFailed(format!("{message}，还原失败：{e}"))
                    } else if import_failed {
                        LoginState::Interrupted
                    } else {
                        self.pending_vault_codex_login = None;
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
                        if let Some(name) = &self.launch_synced_box
                            && self.cfg.get_box_codex_auth_profile(name) != new_cfg.get_box_codex_auth_profile(name)
                        {
                            self.launch_codex_profile_sel = new_cfg.get_box_codex_auth_profile(name)
                                .unwrap_or_default().to_string();
                        }
                        self.cfg = *new_cfg;
                        self.bump_config_epoch();
                        bumped_epoch = true;
                        if sync_path_fields {
                            self.launch_synced_box = None;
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
                        self.spawn_refresh(ctx, sync_path_fields);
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
            let report_reload = |error| {
                let _ = tx.send(WorkerEvent::ReloadFinished(error));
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
        if self.is_busy || self.reject_if_in_sandbox("启动沙盒程序") {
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
        if self.is_busy || self.reject_if_in_sandbox("唤起沙盒窗口") {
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
        if self.is_busy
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
        if self.is_busy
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
        self.busy_label = format!("正在更新沙盒 [{name}] 的身份配置...");
        let cfg = self.cfg.clone();
        let path = self.cfg_path.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx, false, "更新沙盒身份配置");
            let reset = matches!(change, BindingChange::ResetGpt);
            let (status, alert, updated_cfg) = match apply_and_save_binding(&cfg, &path, &name, change) {
                Ok((next, msg)) => {
                    let alert = reset.then(|| ("GPT 登录态已重置".into(), msg.clone()));
                    (msg, alert, Some(Box::new(next)))
                }
                Err(e) => (e.clone(), Some(("更新沙盒身份失败".into(), e)), None),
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
        if self.is_busy
            || self.login_occupies(&box_name)
            || self.reject_if_in_sandbox("重置沙盒登录态")
        {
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
        if self.is_busy || self.reject_if_in_sandbox("重置 GPT / Codex 登录态") {
            return;
        }
        if !winapi::is_sbie_service_running() {
            self.modal = ModalState::ConfirmStartSbieSvc;
            return;
        }
        self.change_binding(ctx, box_name, BindingChange::ResetGpt);
    }

    fn trigger_start_vault_codex_login(&mut self, ctx: &egui::Context) {
        if self.is_config_locked() || self.reject_if_in_sandbox("登录新增 Codex 账号") {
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
        self.is_busy = true;
        self.busy_label = "正在自动选择隔离沙盒并发起 Codex 登录...".to_string();
        let cfg = self.cfg.clone();
        let sandboxes = self.sandboxes.clone();
        let login_prof = {
            let p = self.vault_login_chrome_prof.trim().to_string();
            if p.is_empty() { None } else { Some(p) }
        };
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx_clone, false, "登录新增 Codex 账号");
            let ev = match sandboxie::start_vault_codex_login(
                &cfg,
                &sandboxes,
                login_prof.as_deref(),
            ) {
                Ok(session) => WorkerEvent::VaultCodexLoginStarted {
                    session: Box::new(session),
                },
                Err(e) => WorkerEvent::LoginStartFailed(e),
            };
            guard.send(ev);
        });
    }

    fn finish_login(&mut self, ctx: &egui::Context, import: bool) {
        let Some(session) = self.pending_vault_codex_login.clone() else {
            return;
        };
        self.is_busy = true;
        self.busy_label = format!("正在处理沙盒 [{}] 的登录结果...", session.runner_box);
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let guard = WorkerPanicGuard::new(tx, ctx, false, "处理登录结果");
            let (message, restore_error, import_failed) = if import {
                match sandboxie::finalize_vault_codex_login(&cfg, &session) {
                    Ok(result) => (
                        format!("档案 [{}] 已入库", result.imported.id),
                        result.restore_error,
                        false,
                    ),
                    Err(e) => (format!("入库失败：{e}，可重新接管检测或还原"), None, true),
                }
            } else {
                let error = sandboxie::restore_codex_login_runner_box(&cfg, &session).err();
                ("已停止等待".into(), error, false)
            };
            let message = if !import_failed && restore_error.is_none() {
                format!("{message}，沙盒 [{}] 已还原。", session.runner_box)
            } else {
                message
            };
            guard.send(WorkerEvent::LoginFinished { message, restore_error, import_failed });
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
                            Ok(()) => {
                                self.login_state = LoginState::Waiting;
                                self.status_text = "已清理损坏的 Codex 登录恢复记录。".into();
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
        let Some(session) = &self.pending_vault_codex_login else {
            return;
        };
        let name = session.runner_box.clone();
        ui.add_enabled_ui(!self.is_config_locked() && !self.in_sandbox, |ui| {
            ui.horizontal_wrapped(|ui| {
                let cancel = match &self.login_state {
                    LoginState::Interrupted => {
                        ui.colored_label(ERROR_TEXT, format!("[{name}] 存在未完成的 Codex 登录"));
                        if ui_btn(ui, "重新接管检测", BtnVariant::Secondary).clicked() {
                            self.wait_since = sandboxie::login_timestamp();
                            self.login_state = LoginState::Waiting;
                        }
                        "尝试恢复并清理"
                    }
                    LoginState::RestoreFailed(e) => {
                        ui.colored_label(ERROR_TEXT, format!("[{name}] {e}"));
                        if ui_btn(ui, "强制清理恢复记录", BtnVariant::DangerSubtle)
                            .on_hover_text("若原沙盒配置已变更或备份丢失导致无法自动还原，可清理本地恢复记录以解除占用锁")
                            .clicked()
                        {
                            match sandboxie::clear_invalid_pending_login(&self.cfg) {
                                Ok(()) => {
                                    self.pending_vault_codex_login = None;
                                    self.login_state = LoginState::Waiting;
                                    self.status_text = format!(
                                        "已强制清理 [{name}] 的登录恢复记录并解除占用（请按需手动核查该沙盒的 .codex\\auth.json）。"
                                    );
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
                        "重试还原"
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
                        "取消并还原"
                    }
                    LoginState::Invalid(_) => return,
                };
                if ui_btn(ui, cancel, BtnVariant::Secondary).clicked() {
                    self.finish_login(ctx, false);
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
        self.is_busy = true;
        self.busy_label = format!("正在将宿主机 Codex 认证切换为档案 [{trimmed}]...");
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
        let mut updated = self.cfg.clone();
        updated.remove_codex_auth_profile_refs(&profile_id);
        if let Err(e) = updated.save(&self.cfg_path) {
            self.status_text = format!(
                "已删除档案 [{profile_id}]，但更新 config.json 绑定引用失败：{e}"
            );
            self.modal = ModalState::Alert {
                title: "清理档案引用失败".to_string(),
                message: self.status_text.clone(),
            };
        } else {
            self.cfg = updated;
            self.bump_config_epoch();
            self.status_text = format!(
                "已删除 Codex 认证档案 [{profile_id}]（已自动解除指向该档案的沙盒/宿主机绑定引用）。"
            );
        }
        self.spawn_refresh(ctx, true);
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

impl eframe::App for BoxManagerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_worker_events(ctx);

        if !self.is_busy
            && !self.refresh_in_flight
            && matches!(self.modal, ModalState::None)
            && !self.sandboxes.is_empty()
            && self.last_poll_at.elapsed() >= Duration::from_millis(1500)
        {
            self.spawn_running_poll(ctx);
        }

        if self.is_busy || self.refresh_in_flight {
            ctx.request_repaint_after(Duration::from_millis(200));
        } else {
            ctx.request_repaint_after(Duration::from_millis(1500));
        }

        self.render(ctx);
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
                    ui.menu_button("更多 ▾", |ui| self.box_menu(ctx, ui, info))
                        .response
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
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
            self.launch_chrome_profile_sel = self
                .cfg
                .get_box_chrome_profile(name)
                .unwrap_or_default()
                .into();
            self.launch_codex_profile_sel = self
                .cfg
                .get_box_codex_auth_profile(name)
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
                                    p.label(),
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
            },
        );

        ui.separator();
        ui.strong("工具启动");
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
        if ui_btn_enabled(ui, "测试打开链接", BtnVariant::Ghost, enabled).clicked() {
            ui.close_menu();
            self.trigger_test_chrome_breakout(ctx, name.clone());
        }
        if ui_btn(ui, "打开沙盒目录", BtnVariant::Ghost).clicked() {
            ui.close_menu();
            let dir = sandboxie::resolve_box_data_dir_best_effort(&self.cfg, name);
            if dir.exists() {
                let _ = Command::new("explorer.exe").arg(dir).spawn();
            } else {
                self.status_text = format!("沙盒目录将在首次启动后生成：{}", dir.display());
            }
        }
        if ui_btn_enabled(
            ui,
            "打开隔离区",
            BtnVariant::Ghost,
            info.quarantine_dir.is_some(),
        )
        .clicked()
            && let Some(dir) = &info.quarantine_dir
        {
            ui.close_menu();
            let _ = Command::new("explorer.exe").arg(dir).spawn();
        }
        if ui_btn_enabled(ui, "编辑沙盒", BtnVariant::Ghost, self.can_manage_boxes()).clicked()
        {
            ui.close_menu();
            self.load_box_into_editor(name);
            self.active_tab = ActiveTab::ManageBoxes;
        }
        ui.separator();
        if self.cfg.is_agent_enabled("codex")
            && ui_btn_enabled(ui, "重置 GPT 登录态…", BtnVariant::Ghost, enabled).clicked()
        {
            ui.close_menu();
            self.modal = ModalState::ConfirmResetBoxGptAuth {
                target: name.clone(),
            };
        }
        if (self.cfg.is_agent_enabled("antigravity") || self.cfg.is_agent_enabled("gemini_cli"))
            && ui_btn_enabled(ui, "重置 AG 登录态…", BtnVariant::Ghost, enabled).clicked()
        {
            ui.close_menu();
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
                    for p in &self.codex_auth_profiles {
                        let mut usage = Vec::new();
                        if self
                            .cfg
                            .host_codex_auth_profile
                            .as_ref()
                            .is_some_and(|id| id.eq_ignore_ascii_case(&p.id))
                        {
                            usage.push("宿主机");
                        }
                        for s in &self.sandboxes {
                            if self
                                .cfg
                                .get_box_codex_auth_profile(&s.name)
                                .is_some_and(|id| id.eq_ignore_ascii_case(&p.id))
                            {
                                usage.push(&s.name);
                            }
                        }
                        row_frame(ui, |ui| {
                            ui.allocate_ui(vec2(180.0, 26.0), |ui| {
                                ui.add(
                                    egui::Label::new(egui::RichText::new(&p.id).strong())
                                        .truncate(),
                                )
                                .on_hover_text(&p.id);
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
                                        self.modal = ModalState::ConfirmDeleteCodexProfile {
                                            profile_id: p.id.clone(),
                                        };
                                    }
                                    let used_by = if usage.is_empty() {
                                        "未使用".into()
                                    } else {
                                        usage.join("、")
                                    };
                                    ui.allocate_ui(vec2(230.0, 26.0), |ui| {
                                        pill_badge(ui, &used_by, NEUTRAL)
                                    });
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.add(egui::Label::new(&p.account_display).truncate())
                                                .on_hover_text(&p.account_display);
                                        },
                                    );
                                },
                            );
                        });
                    }
                });
                card_frame(ui, |ui| {
                    ui.heading("宿主机 Codex");
                    let account = |id: &str| {
                        self.host_accounts
                            .get(id)
                            .map(String::as_str)
                            .unwrap_or("未探测到")
                    };
                    ui.label(format!(
                        "AG  {}     Codex  {}",
                        account("antigravity"),
                        account("codex")
                    ));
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
                                        p.label(),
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

    fn add_account_blocker(&self, mode: AddAccountMode) -> Option<&'static str> {
        if self.is_config_locked() || self.in_sandbox || self.cfg.load_error.is_some() {
            return Some("当前无法修改账号");
        }
        if mode == AddAccountMode::Login {
            if self.pending_vault_codex_login.is_some()
                || matches!(self.login_state, LoginState::Invalid(_))
            {
                return Some("请先处理顶部的登录恢复记录");
            }
            if !self.cfg.is_agent_enabled("codex") || !self.target_detected("codex_cli") {
                return Some(
                    "请启用 Codex，设置 CLI 路径，并准备已停止、未登录 Codex 的托管沙盒。",
                );
            }
            if sandboxie::pick_codex_login_runner_box(&self.sandboxes, |name| {
                self.login_ready_boxes.iter().any(|n| n == name)
            })
            .is_none()
            {
                return Some(
                    "没有符合条件的登录沙盒。请准备已停止、未登录 Codex 的托管沙盒，并同步隔离规则。",
                );
            }
        } else {
            let id = self.new_codex_profile_id.trim();
            if !id.is_empty() && !sandboxie::is_valid_codex_profile_id(id) {
                return Some("档案名仅支持 1–48 位英文字母、数字、下划线或短横线");
            }
            if mode == AddAccountMode::Box
                && (self.login_occupies(&self.import_codex_from_box)
                    || !self
                        .sandboxes
                        .iter()
                        .any(|s| s.name == self.import_codex_from_box))
            {
                return Some("请选择未被登录占用的托管沙盒");
            }
        }
        None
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
        if mode == Login {
            ui.horizontal(|ui| {
                ui.label("登录浏览器");
                chrome_combo(
                    ui,
                    &self.chrome_profiles,
                    &mut self.vault_login_chrome_prof,
                    "优先跟随登录沙盒绑定，未绑定时使用默认 Chrome",
                );
            });
            ui.weak("授权后自动保存账号档案，并尝试还原临时使用的沙盒。");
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
        if let Some(reason) = blocker {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(WARNING_TEXT, reason);
                if mode == Login
                    && self.pending_vault_codex_login.is_none()
                    && !matches!(self.login_state, LoginState::Invalid(_))
                    && ui_btn(ui, "前往管理", BtnVariant::Secondary).clicked()
                {
                    self.active_tab = ActiveTab::ManageBoxes;
                }
            });
        }
        ui.horizontal(|ui| {
            if ui_btn(ui, "取消", BtnVariant::Secondary).clicked() {
                self.add_account_mode = None;
                self.new_codex_profile_id.clear();
                return;
            }
            let action = match mode {
                Login => "开始登录",
                File => "选择文件并导入...",
                Host | Box => "导入",
            };
            if !ui_btn_enabled(ui, action, BtnVariant::Primary, blocker.is_none()).clicked() {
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

            ui.add_enabled_ui(!self.is_config_locked(), |ui| {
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
                            ui.add_enabled_ui(!self.is_config_locked(), |ui| {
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
            ui.add_enabled_ui(!self.is_config_locked(), |ui| {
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
            for shared in [true, false] {
                let (title, dirs) = if shared {
                    ("共享目录", &self.cfg.project_dirs)
                } else {
                    ("冲突目录", &self.cfg.conflict_dll_dirs)
                };
                let unsafe_dirs: Vec<_> = dirs.iter()
                    .filter(|d| !sandboxie::is_safe_user_dir_for_ini_rule(d, &self.cfg, shared))
                    .cloned().collect();
                let warn = !unsafe_dirs.is_empty();
                let title = format!("{title} ({})", dirs.len());
                let heading = if warn {
                    egui::RichText::new(format!("{title} · 存在不安全目录")).color(WARNING_TEXT).strong()
                } else if shared && self.cfg.full_host_access {
                    egui::RichText::new(format!("{title} · 全盘直通已开启"))
                } else {
                    egui::RichText::new(title)
                };
                collapsible_card(ui, ("dirs", shared, warn), heading, warn, |ui| {
                    ui.add_enabled_ui(unlocked, |ui| self.directory_rules(ctx, ui, shared, &unsafe_dirs));
                });
            }
            collapsible_card(ui, "options", "运行选项", false, |ui| {
                ui.add_enabled_ui(unlocked, |ui| {
                    let mut full_access = self.cfg.full_host_access;
                    if ui
                        .checkbox(&mut full_access, "沙盒全盘直通宿主机目录（开发无阻）")
                        .on_hover_text(
                            "所有托管沙盒对宿主机全部盘符 (A:\\..Z:\\) 及 WSL/UNC (\\Device\\Mup\\*) 具备直通读写权限（含盒内新编译/安装程序），并保留原生用户令牌 (OriginalToken=y)；同时严格保留账号 WriteFilePath、跨盒 ClosedFilePath、Sandboxie.ini 只读保护与注册表/凭据隔离。关闭后回退至共享目录白名单模式。更改后请同步配置。",
                        )
                        .changed()
                    {
                        self.mutate_and_save_cfg(
                            ctx,
                            |c| c.full_host_access = full_access,
                            if full_access {
                                "已开启沙盒全盘直通宿主机目录，请同步配置。".into()
                            } else {
                                "已关闭全盘直通（回退为共享目录白名单），请同步配置。".into()
                            },
                            Some(false),
                        );
                    }
                    if self.cfg.is_agent_enabled("antigravity") {
                        let mut cdp = self.cfg.enable_cdp_theme_daemon;
                        if ui.checkbox(&mut cdp, "Antigravity 主题 / 汉化 CDP 守护")
                            .on_hover_text("启动时传入 --remote-debugging-port=0（本机无鉴权，按需开启）").changed() {
                            self.mutate_and_save_cfg(ctx, |c| c.enable_cdp_theme_daemon = cdp,
                                "已保存 Antigravity 主题守护设置。".into(), None);
                        }
                    }
                    let mut protect = self.cfg.protect_install_dirs;
                    if ui.checkbox(&mut protect, "GUI 安装目录只读保护")
                        .on_hover_text("防止自动更新生成沙盒私有副本，不影响 Node / CLI。更改后请同步配置。").changed() {
                        self.mutate_and_save_cfg(ctx, |c| c.protect_install_dirs = protect,
                            "已保存只读保护设置，请同步配置。".into(), Some(false));
                    }
                });
            });
            collapsible_card(ui, "paths", "基础路径", false, |ui| {
                ui.add_enabled_ui(unlocked, |ui| self.basic_paths(ctx, ui));
            });
            collapsible_card(ui, "protocols", "宿主机协议辅助", false, |ui| {
                ui.add_enabled_ui(!self.is_config_locked() && !self.in_sandbox, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui_btn(ui, "修复宿主机链接用 Chrome 打开", BtnVariant::Secondary)
                            .on_hover_text("确认后修改当前用户的 HTTP / HTTPS 打开命令").clicked() {
                            self.modal = ModalState::ConfirmFixChromeRegistry;
                        }
                        let blocked = self.antigravity_protocol_blocked;
                        let label = if blocked { "恢复 antigravity:// 自动唤起" } else { "屏蔽 antigravity:// 自动唤起" };
                        if ui_btn(ui, label, BtnVariant::Secondary).on_hover_text("防止浏览器授权后唤起宿主机应用，屏蔽前备份原命令").clicked() {
                            self.modal = ModalState::ConfirmToggleAntigravityProtocol { currently_blocked: blocked };
                        }
                    });
                });
            });
            ui.add_space(4.0);
            if ui_btn_enabled(ui, "打开 Sandboxie", BtnVariant::Secondary, !self.is_busy && !self.in_sandbox).clicked() {
                self.launch_sandman();
            }
        });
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
                // Remove only the matching legacy override, keeping other candidates intact.
                if let Some(old) = cfg.custom_tool_paths.remove(id) {
                    if id == "ag_agent" {
                        cfg.agent_candidates
                            .retain(|p| !p.eq_ignore_ascii_case(&old));
                    } else if id == "ag_ide" && cfg.ide_exe.eq_ignore_ascii_case(&old) {
                        cfg.ide_exe.clear();
                    }
                }
                if let Some(path) = path {
                    if id == "ag_ide" {
                        cfg.ide_exe = path.clone();
                    } else if id == "ag_agent" {
                        cfg.agent_candidates
                            .retain(|p| !p.eq_ignore_ascii_case(&path));
                        cfg.agent_candidates.insert(0, path.clone());
                    }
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

    fn directory_rules(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        shared: bool,
        unsafe_dirs: &[String],
    ) {
        if !shared {
            ui.label(format!(
                "Codex 认证档案库自动保护  {}",
                sandboxie::CODEX_AUTH_VAULT_CLOSED_RULE
            ));
        }
        if !unsafe_dirs.is_empty() {
            ui.colored_label(
                WARNING_TEXT,
                if shared {
                    "历史共享目录可能破坏账号隔离。清理后请同步配置。"
                } else {
                    "冲突目录存在无效路径。清理后请同步配置。"
                },
            );
            if ui_btn(ui, "一键清理不安全目录", BtnVariant::Warning).clicked() {
                self.remove_dirs(ctx, shared, unsafe_dirs);
            }
        }
        let dirs = if shared {
            &self.cfg.project_dirs
        } else {
            &self.cfg.conflict_dll_dirs
        };
        let mut remove = None;
        for dir in dirs {
            row_frame(ui, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui_btn_compact(ui, "移除", BtnVariant::DangerSubtle, true).clicked() {
                        remove = Some(dir.clone());
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let color = if unsafe_dirs.contains(dir) {
                            WARNING_TEXT
                        } else {
                            TEXT_SECONDARY
                        };
                        ui.add(egui::Label::new(egui::RichText::new(dir).color(color)).truncate())
                            .on_hover_text(dir);
                    });
                });
            });
        }
        if let Some(dir) = remove {
            self.remove_dirs(ctx, shared, &[dir]);
        }
        if ui_btn(ui, "+ 添加目录", BtnVariant::Secondary).clicked()
            && let Some(folder) = rfd::FileDialog::new()
                .set_title(if shared {
                    "选择共享项目目录"
                } else {
                    "选择要屏蔽的冲突 DLL 目录"
                })
                .pick_folder()
        {
            let chosen = sandboxie::normalize_windows_dir_path(&folder.to_string_lossy());
            if !sandboxie::is_safe_user_dir_for_ini_rule(&chosen, &self.cfg, shared) {
                self.modal = ModalState::Alert {
                    title: "目录安全拦截".into(),
                    message: format!(
                        "目录 [{chosen}] 不符合规则。不能包含通配符或控制字符，禁止共享整个用户主目录、系统目录或 Sandboxie 目录。"
                    ),
                };
                return;
            }
            self.mutate_and_save_cfg(
                ctx,
                |cfg| {
                    let (dirs, removed) = rule_dirs(cfg, shared);
                    if !dirs.iter().any(|d| d.eq_ignore_ascii_case(&chosen)) {
                        dirs.push(chosen.clone());
                    }
                    removed.retain(|d| !d.eq_ignore_ascii_case(&chosen));
                },
                format!("已添加 [{chosen}]，请同步配置。"),
                Some(false),
            );
        }
    }

    fn remove_dirs(&mut self, ctx: &egui::Context, shared: bool, selected: &[String]) {
        self.mutate_and_save_cfg(
            ctx,
            |cfg| {
                let (dirs, removed) = rule_dirs(cfg, shared);
                dirs.retain(|dir| {
                    if !selected.contains(dir) {
                        return true;
                    }
                    if !removed.iter().any(|d| d.eq_ignore_ascii_case(dir)) {
                        removed.push(dir.clone());
                    }
                    false
                });
            },
            format!("已移除 {} 项目录，请同步配置。", selected.len()),
            Some(false),
        );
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

fn rule_dirs(cfg: &mut AppConfig, shared: bool) -> (&mut Vec<String>, &mut Vec<String>) {
    if shared {
        (&mut cfg.project_dirs, &mut cfg.removed_project_dirs)
    } else {
        (
            &mut cfg.conflict_dll_dirs,
            &mut cfg.removed_conflict_dll_dirs,
        )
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
                                !self.in_sandbox && !self.is_config_locked(),
                            )
                            .clicked()
                            {
                                if self.reject_if_in_sandbox("重置损坏配置文件")
                                    || self.is_config_locked()
                                {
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
            ModalState::ConfirmFixChromeRegistry => {
                egui::Window::new("确认修改当前用户 HKCU 注册表")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(470.0);
                        ui.label(format!(
                            "即将修改当前登录用户的以下 2 个注册表默认值：\n• HKCU\\Software\\Classes\\http\\shell\\open\\command\n• HKCU\\Software\\Classes\\https\\shell\\open\\command\n\n写入值：\n\"{}\" -- \"%1\"\n\n确认执行吗？",
                            self.path_chrome_exe.trim()
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui_btn(
                                ui,
                                "确认写入",
                                BtnVariant::Primary,
                            )
                            .clicked()
                            {
                                let chrome = self.path_chrome_exe.trim().to_string();
                                match winapi::ensure_chrome_url_handlers(&chrome) {
                                    Ok(()) => {
                                        self.status_text =
                                            "已将当前用户的 http/https 打开命令写入为 Chrome。"
                                                .to_string();
                                    }
                                    Err(e) => {
                                        self.status_text = e;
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
                egui::Window::new("确认重置沙盒 Antigravity / Gemini 登录态")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(480.0);
                        ui.label(format!(
                            "即将对沙盒 [{target}] 执行以下操作（绝不影响宿主机或其他沙盒）：\n1. 若沙盒正在运行，先关闭其所有进程\n2. 在沙盒内部写入 Windows 凭据隔断标记（阻断读取宿主机 WinCred Token）\n3. 清除沙盒 app_storage.json 中的 agy.onboarding.lastLoginUsername 缓存（若 JSON 损坏则移出为 .corrupt-* 备份，不直接删除）\n4. 清除该沙盒内的 Gemini CLI 本地登录文件（.gemini\\google_accounts.json 与 oauth_creds.json）\n5. 重新向沙盒注册表写入当前绑定的 Chrome Profile\n\n确认重置 [{target}] 的 Antigravity / Gemini 登录态吗？"
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui_btn(
                                ui,
                                "确认重置",
                                BtnVariant::Warning,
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
                            if ui_btn(
                                ui,
                                "确认重置",
                                BtnVariant::Warning,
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
                egui::Window::new("确认删除 Codex 认证档案")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(440.0);
                        ui.label(format!(
                            "确定从档案库删除 Codex 认证档案 [{profile_id}] 吗？\n\n• 指向该档案的沙盒/宿主机绑定引用将自动解除\n• 不会删除宿主机或沙盒中当前已生效的 .codex\\auth.json 文件"
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui_btn(
                                ui,
                                "确认删除",
                                BtnVariant::Danger,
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
                            if ui_btn(ui, confirm_label, BtnVariant::Primary).clicked() {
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
        app.login_ready_boxes.push("Work".into());
        app.selected_box = Some("Work".into());
        app.import_codex_from_box = "Work".into();
        app.resolved_target_exes
            .insert("codex_cli".into(), Some("codex.exe".into()));
        app
    }

    fn session() -> sandboxie::VaultCodexLoginSession {
        sandboxie::VaultCodexLoginSession {
            runner_box: "WORK".into(),
            login_chrome_profile: None,
            box_user_dir: PathBuf::new(),
            auth_file_path: PathBuf::new(),
            prev_auth_backup_path: None,
            started_at: sandboxie::login_timestamp(),
            status_note: String::new(),
            isolation_failed: false,
        }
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
        app.sandboxes[0].probe_error = Some("unknown".into());
        assert!(app.add_account_blocker(Login).is_some());
        app.sandboxes[0].probe_error = None;
        app.login_state = LoginState::Invalid("invalid".into());
        assert!(app.add_account_blocker(Login).is_some());
        app.login_state = LoginState::Waiting;
        app.pending_vault_codex_login = Some(session());
        assert!(app.add_account_blocker(Login).is_some());
        assert!(app.add_account_blocker(Box).is_some());
        assert!(app.add_account_blocker(Host).is_none());
        assert!(app.add_account_blocker(File).is_none());
        app.pending_vault_codex_login = None;
        assert!(app.add_account_blocker(Box).is_none());
        app.pending_config_reload = true;
        for mode in [Login, Host, File, Box] {
            assert!(app.add_account_blocker(mode).is_some());
        }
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
        ctx.run(input, |ctx| app.render(ctx))
            .shapes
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
        app.cfg.project_dirs.push("bad*path".into());
        app.cfg.conflict_dll_dirs.push("invalid*dir".into());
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
            let dirs = labels_after_scroll(&mut app, size, 540.0);
            check(
                &dirs,
                &["一键清理不安全目录", "bad*path", "移除", "invalid*dir"],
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
                session: Box::new(session()),
            })
            .unwrap();
        app.drain_worker_events(&egui::Context::default());
        assert_eq!(app.add_account_mode, None);
        assert!(matches!(app.modal, ModalState::None));
        for tab in [
            ActiveTab::Launch,
            ActiveTab::AuthCenter,
            ActiveTab::ManageBoxes,
        ] {
            app.active_tab = tab;
            let rows = labels(&mut app, egui::vec2(960.0, 650.0));
            assert!(rows.iter().any(|(s, _, _)| s == "取消并还原"));
            if tab == ActiveTab::Launch {
                assert!(
                    !rows
                        .iter()
                        .any(|(s, _, _)| matches!(s.as_str(), "应用" | "结束沙盒" | "更多 ▾" | "CLI"))
                );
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
    fn alerts_coexist_and_unsafe_directories_open_by_default() {
        let mut app = app();
        app.active_tab = ActiveTab::ManageBoxes;
        app.cfg.project_dirs.push("bad*path".into());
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
            "一键清理不安全目录",
        ] {
            assert!(
                rows.iter().any(|(s, _, _)| s.contains(alert)),
                "missing {alert}"
            );
        }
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
    fn full_host_access_toggle_and_heading_reflect_config() {
        let mut app = app();
        app.active_tab = ActiveTab::ManageBoxes;
        assert!(app.cfg.full_host_access);
        let size = egui::vec2(1140.0, 760.0);
        let mut rows = labels(&mut app, size);
        rows.extend(labels_after_scroll(&mut app, size, 480.0));
        assert!(
            rows.iter().any(|(s, _, _)| s.contains("全盘直通已开启")),
            "expected full host access indicator on shared dirs heading"
        );

        app.cfg.full_host_access = false;
        let mut rows_off = labels(&mut app, size);
        rows_off.extend(labels_after_scroll(&mut app, size, 480.0));
        assert!(
            !rows_off.iter().any(|(s, _, _)| s.contains("全盘直通已开启")),
            "indicator must disappear when full_host_access is disabled"
        );
    }
}

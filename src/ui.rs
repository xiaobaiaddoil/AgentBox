use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::agents::{BUILTIN_PRESETS, TargetKind};
use crate::config::{AppConfig, ChromeExtensionInfo, ChromeProfileInfo, CodexAuthProfileInfo};
use crate::sandboxie::{self, SandboxInfo, SandboxSnapshot};
use crate::winapi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Launch,
    AuthCenter,
    ManageBoxes,
    Settings,
}

struct SnapshotPayload {
    cfg: AppConfig,
    snapshot: SandboxSnapshot,
    chrome_profiles: Vec<ChromeProfileInfo>,
    chrome_extensions: Vec<ChromeExtensionInfo>,
    chrome_external_ext_ids: Vec<String>,
    codex_auth_profiles: Vec<CodexAuthProfileInfo>,
    resolved_target_exes: HashMap<String, Option<PathBuf>>,
    antigravity_protocol_blocked: bool,
    relay_online: bool,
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
const BG_BASE: egui::Color32 = egui::Color32::from_rgb(15, 18, 24);
const BG_SURFACE: egui::Color32 = egui::Color32::from_rgb(22, 26, 35);
const BG_ELEVATED: egui::Color32 = egui::Color32::from_rgb(29, 35, 48);
const BG_BTN_SUBTLE: egui::Color32 = egui::Color32::from_rgb(38, 45, 58);
const BORDER_SUBTLE: egui::Color32 = egui::Color32::from_rgb(44, 52, 68);
const TEXT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(243, 244, 246);
const TEXT_SECONDARY: egui::Color32 = egui::Color32::from_rgb(196, 203, 214);
const TEXT_MUTED: egui::Color32 = egui::Color32::from_rgb(142, 152, 170);
const ACCENT_BLUE: egui::Color32 = egui::Color32::from_rgb(37, 99, 235);
const ACCENT_INDIGO: egui::Color32 = egui::Color32::from_rgb(79, 70, 229);
const ACCENT_TEAL: egui::Color32 = egui::Color32::from_rgb(13, 148, 136);
const ACCENT_GREEN: egui::Color32 = egui::Color32::from_rgb(5, 150, 105);
const ACCENT_AMBER: egui::Color32 = egui::Color32::from_rgb(180, 83, 9);
const ACCENT_RED: egui::Color32 = egui::Color32::from_rgb(153, 27, 27);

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
        relay_online: bool,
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
    relay_online: bool,

    // Create new box state
    create_box_name: String,
    create_box_color: String,

    // Shared dirs & conflict DLL dirs state
    selected_proj_dir: Option<usize>,
    selected_conflict_dir: Option<usize>,

    // Paths tab state
    path_sbie_dir: String,
    path_root_dir: String,
    path_chrome_exe: String,
    path_protect_install_dirs: bool,
    relay_port_buf: String,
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
        if !in_sandbox && cfg.managed_boxes.is_none() && cfg.load_error.is_none() {
            if let Ok(lines) = sandboxie::read_ini_lines_auto(&cfg.ini_path()) {
                sandboxie::ensure_managed_boxes_migrated(&mut cfg, &cfg_path, &lines);
            }
        }
        let (tx, rx) = mpsc::channel();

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
        let mut app = Self {
            path_sbie_dir: cfg.sandboxie_dir.clone(),
            path_root_dir: cfg.sandbox_root_dir.clone(),
            path_chrome_exe: cfg.chrome_exe.clone(),
            path_protect_install_dirs: cfg.protect_install_dirs,
            relay_port_buf: cfg.local_relay_port.to_string(),
            antigravity_protocol_blocked: winapi::is_antigravity_protocol_blocked(),
            cfg,
            cfg_path,
            in_sandbox,
            is_admin,
            active_tab: ActiveTab::Launch,
            host_accounts: HashMap::new(),
            sandboxes: Vec::new(),
            unmanaged_boxes: Vec::new(),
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
            new_codex_profile_id: String::new(),
            import_codex_from_box: String::new(),
            host_codex_profile_sel: String::new(),
            vault_login_chrome_prof: String::new(),
            pending_vault_codex_login,
            login_state,
            wait_since: 0,
            launch_chrome_profile_sel: String::new(),
            launch_codex_profile_sel: String::new(),
            launch_synced_box: None,
            relay_online: false,
            create_box_name: String::new(),
            create_box_color: "#00cc66".to_string(),
            selected_proj_dir: None,
            selected_conflict_dir: None,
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
            modal: initial_modal,
        };
        app.spawn_refresh(&cc.egui_ctx, true);
        app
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
            if !winapi::is_in_sandbox() && cfg.managed_boxes.is_none() && cfg.load_error.is_none() {
                if let Ok(lines) = sandboxie::read_ini_lines_auto(&cfg.ini_path()) {
                    sandboxie::ensure_managed_boxes_migrated(&mut cfg, &cfg_path, &lines);
                }
            }
            let snapshot = sandboxie::get_sandbox_snapshot(&cfg);
            let chrome_profiles = crate::config::list_chrome_profiles(&cfg.user_home);
            let chrome_extensions = crate::config::list_chrome_extensions(
                &cfg.user_home,
                &cfg.chrome_ext_source_profile,
            );
            let chrome_external_ext_ids = winapi::read_chrome_external_extension_ids();
            let codex_auth_profiles = sandboxie::list_codex_auth_profiles(&cfg);
            let resolved_target_exes = collect_resolved_target_exes(&cfg);
            let antigravity_protocol_blocked = winapi::is_antigravity_protocol_blocked();
            let relay_online = cfg.active_relay_port().is_some();
            guard.send(WorkerEvent::SnapshotReady {
                epoch,
                payload: Box::new(SnapshotPayload {
                    cfg,
                    snapshot,
                    chrome_profiles,
                    chrome_extensions,
                    chrome_external_ext_ids,
                    codex_auth_profiles,
                    resolved_target_exes,
                    antigravity_protocol_blocked,
                    relay_online,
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
            let relay_online = cfg.active_relay_port().is_some();
            guard.send(WorkerEvent::RunningPollReady {
                epoch,
                states,
                codex_accounts,
                ag_accounts,
                vault_login_ready,
                vault_login_key,
                relay_online,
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
        self.chrome_profiles = payload.chrome_profiles;
        self.chrome_extensions = payload.chrome_extensions;
        self.chrome_external_ext_ids = payload.chrome_external_ext_ids;
        self.codex_auth_profiles = payload.codex_auth_profiles;
        self.resolved_target_exes = payload.resolved_target_exes;
        self.antigravity_protocol_blocked = payload.antigravity_protocol_blocked;
        self.relay_online = payload.relay_online;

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
                .or_else(|| self.codex_auth_profiles.first().map(|p| p.id.clone()))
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

        if self.edit_target_box.is_empty()
            || !self.sandboxes.iter().any(|s| s.name == self.edit_target_box)
        {
            if let Some(sel) = self.selected_box.clone() {
                self.load_box_into_editor(&sel);
            }
        } else if sync_path_fields {
            let cur = self.edit_target_box.clone();
            self.load_box_into_editor(&cur);
        }

        if sync_path_fields {
            self.path_sbie_dir = self.cfg.sandboxie_dir.clone();
            self.path_root_dir = self.cfg.sandbox_root_dir.clone();
            self.path_chrome_exe = self.cfg.chrome_exe.clone();
            self.path_protect_install_dirs = self.cfg.protect_install_dirs;
            self.relay_port_buf = self.cfg.local_relay_port.to_string();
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
            "(沙盒独立管理 / 不托管)".to_string()
        } else if trimmed == sandboxie::CODEX_AUTH_BIND_HOST {
            "同步宿主机当前认证 (@host)".to_string()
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
                            self.status_text =
                                "就绪：选择沙盒即可组合 Google × Codex 认证并一键启动工具。"
                                    .to_string();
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
                    relay_online,
                } => {
                    self.refresh_in_flight = false;
                    let mut accounts_changed = false;
                    let mut newly_logged_codex: Option<(String, String)> = None;
                    if epoch == self.config_epoch {
                        self.relay_online = relay_online;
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
                        if let Some((box_n, acc)) = newly_logged_codex {
                            if self.pending_vault_codex_login.is_none() {
                                self.status_text = format!(
                                    "检测到沙盒 [{box_n}] 已完成 Codex 登录 ({acc})，可在「账号与认证」提取入库。"
                                );
                            }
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
                        self.cfg = *new_cfg;
                        self.bump_config_epoch();
                        bumped_epoch = true;
                        self.launch_synced_box = None;
                    }
                    if let Some(target) = select_box {
                        self.pending_select_box = Some(target.clone());
                        self.edit_target_box = target;
                    }
                    if clear_create_name {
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
        if box_name.is_some_and(|b| self.login_occupies(b))
            || (action == "sync-all" && self.pending_vault_codex_login.is_some())
        {
            self.status_text = "当前有沙盒正被 Codex 登录占用，请先在顶部恢复栏完成或取消登录。".to_string();
            return;
        }

        if let Ok(home) = std::env::var("USERPROFILE") {
            if !home.trim().is_empty() && self.cfg.user_home != home {
                self.bump_config_epoch();
                self.cfg.user_home = home;
            }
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
                self.relay_port_buf = self.cfg.local_relay_port.to_string();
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
        if self.is_config_locked() || self.reject_if_in_sandbox("一键同步托管配置") {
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
        if let Some(ref p) = profile {
            if !sandboxie::is_valid_chrome_profile_dir(p) {
                self.modal = ModalState::Alert {
                    title: "非法 Chrome Profile 名称".to_string(),
                    message: format!("拒绝保存含非法字符的 Chrome Profile 目录名: {p}"),
                };
                return;
            }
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
        if self.is_busy || self.reject_if_in_sandbox("登录新增 Codex 账号") {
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
                    ui.colored_label(ACCENT_RED, format!("登录恢复失败：{err_msg}"));
                    if ui.button("清理无效记录").clicked() {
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
                        ui.colored_label(ACCENT_RED, format!("[{name}] 存在未完成的 Codex 登录"));
                        if ui.button("重新接管检测").clicked() {
                            self.wait_since = sandboxie::login_timestamp();
                            self.login_state = LoginState::Waiting;
                        }
                        "尝试恢复并清理"
                    }
                    LoginState::RestoreFailed(e) => {
                        ui.colored_label(ACCENT_RED, format!("[{name}] {e}"));
                        if ui
                            .button("强制清理恢复记录")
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
                            ui.colored_label(ACCENT_RED, format!("[{name}] 登录等待超时（10 分钟）"));
                            if ui.button("继续等待").clicked() {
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
                if ui.button(cancel).clicked() {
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
        if let Some(ref b) = binding {
            if !sandboxie::is_valid_codex_auth_binding(b) {
                self.modal = ModalState::Alert {
                    title: "非法 Codex 认证档案名".to_string(),
                    message: format!("拒绝保存非法 Codex 认证绑定值: {b}"),
                };
                return;
            }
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
        if let CodexImportSource::Box(ref box_name) = source {
            if self.login_occupies(box_name) {
                self.status_text = format!("沙盒 [{box_name}] 正在被 Codex 登录占用，请先完成或取消登录。");
                return;
            }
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
        if self.is_config_locked() || self.reject_if_in_sandbox("删除 Codex 认证档案") {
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

        // Footer
        egui::TopBottomPanel::bottom("footer")
            .frame(
                egui::Frame::NONE
                    .fill(BG_SURFACE)
                    .inner_margin(egui::Margin::symmetric(16, 8))
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let right_text = if self.in_sandbox {
                        "环境: 沙盒内(受限)"
                    } else if self.is_admin {
                        "权限: 管理员 (建议普通权限)"
                    } else {
                        "AgentBox v2.0.0 · Sandboxie-Plus"
                    };
                    let max_left = (ui.available_width() - 240.0).max(200.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(max_left, 18.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            if self.is_busy {
                                ui.spinner();
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&self.busy_label)
                                            .color(egui::Color32::from_rgb(251, 191, 36))
                                            .strong()
                                            .size(12.0),
                                    )
                                    .truncate(),
                                );
                            } else {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&self.status_text)
                                            .color(egui::Color32::from_rgb(147, 197, 253))
                                            .size(12.0),
                                    )
                                    .truncate(),
                                );
                            }
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(right_text)
                                .color(TEXT_MUTED)
                                .size(11.5),
                        );
                    });
                });
            });

        // Header
        egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::NONE
                    .fill(BG_BASE)
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(ctx, |ui| {
                if self.in_sandbox {
                    warning_banner(
                        ui,
                        egui::Color32::from_rgb(127, 29, 29),
                        egui::Color32::from_rgb(239, 68, 68),
                        egui::Color32::from_rgb(254, 202, 202),
                        "警告：当前 AgentBox 运行在沙盒内部！无法修改宿主机 Sandboxie.ini 或认证档案，请从宿主机直接双击 AgentBox.exe。",
                    );
                    ui.add_space(6.0);
                }

                self.login_banner(ctx, ui);
                if let Some(e) = &self.ini_read_error {
                    ui.colored_label(ACCENT_RED, format!("Sandboxie.ini 读取失败：{e}"));
                }
                if let Some(e) = &self.last_reload_error {
                    ui.colored_label(ACCENT_AMBER, format!("上次重载失败，需重载 Sandboxie：{e}"));
                }
                if let Some(ref err) = self.cfg.load_error.clone() {
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgb(127, 29, 29))
                        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(239, 68, 68)))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(err)
                                        .color(egui::Color32::from_rgb(254, 202, 202))
                                        .size(12.0),
                                );
                                if styled_btn_enabled(
                                    ui,
                                    "重置为默认配置",
                                    ACCENT_RED,
                                    !self.in_sandbox && !self.is_config_locked(),
                                )
                                .clicked()
                                {
                                    self.modal = ModalState::ConfirmResetCorruptConfig;
                                }
                            });
                        });
                    ui.add_space(6.0);
                }

                let total_issues: usize = self.sandboxes.iter().map(|s| s.issue_count()).sum();
                let running_boxes = self.sandboxes.iter().filter(|s| s.running_pids > 0).count();
                let total_boxes = self.sandboxes.len();
                let enabled_names: Vec<&str> = BUILTIN_PRESETS
                    .iter()
                    .filter(|p| self.cfg.is_agent_enabled(p.id))
                    .map(|p| p.short_name)
                    .collect();

                egui::Frame::NONE
                    .fill(BG_SURFACE)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("AgentBox")
                                            .size(18.5)
                                            .strong()
                                            .color(egui::Color32::WHITE),
                                    );
                                    ui.label(
                                        egui::RichText::new("多账号 AI Agent 沙箱工作台")
                                            .size(13.0)
                                            .color(TEXT_MUTED),
                                    );
                                });
                                ui.add_space(3.0);
                                ui.horizontal_wrapped(|ui| {
                                    pill_badge(
                                        ui,
                                        &format!("运行中 {running_boxes}/{total_boxes}"),
                                        if running_boxes > 0 {
                                            egui::Color32::from_rgb(6, 78, 59)
                                        } else {
                                            BG_ELEVATED
                                        },
                                        if running_boxes > 0 {
                                            egui::Color32::from_rgb(110, 231, 183)
                                        } else {
                                            TEXT_MUTED
                                        },
                                    );
                                    pill_badge(
                                        ui,
                                        &format!("预设: {}", enabled_names.join(" · ")),
                                        BG_ELEVATED,
                                        egui::Color32::from_rgb(147, 197, 253),
                                    );
                                    if self.cfg.enable_local_relay {
                                        let (r_txt, r_bg, r_fg) = if self.relay_online {
                                            (
                                                format!("中继 :{} 在线", self.cfg.local_relay_port),
                                                egui::Color32::from_rgb(6, 78, 59),
                                                egui::Color32::from_rgb(110, 231, 183),
                                            )
                                        } else {
                                            (
                                                format!("中继 :{} 离线", self.cfg.local_relay_port),
                                                BG_ELEVATED,
                                                TEXT_MUTED,
                                            )
                                        };
                                        pill_badge(ui, &r_txt, r_bg, r_fg);
                                    }
                                });
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_enabled_ui(!self.is_busy, |ui| {
                                    if styled_btn(ui, "Sandboxie", BG_BTN_SUBTLE)
                                        .on_hover_text("打开 Sandboxie-Plus 控制面板 (SandMan.exe)")
                                        .clicked()
                                    {
                                        self.launch_sandman();
                                    }
                                    ui.add_space(4.0);
                                    if styled_btn(ui, "刷新", BG_BTN_SUBTLE).clicked() {
                                        self.spawn_refresh(ctx, true);
                                        self.status_text =
                                            "正在刷新托管沙盒列表、认证档案与运行状态...".to_string();
                                    }
                                    ui.add_space(4.0);
                                    let (sync_label, sync_fill) = if self.cfg.load_error.is_some() {
                                        ("配置文件异常".into(), ACCENT_RED)
                                    } else if self.ini_read_error.is_some() {
                                        ("Sandboxie.ini 读取失败".into(), ACCENT_RED)
                                    } else if self.last_reload_error.is_some() {
                                        ("重新同步并重载".into(), ACCENT_AMBER)
                                    } else if total_boxes == 0 {
                                        ("同步托管配置".into(), BG_BTN_SUBTLE)
                                    } else if total_issues > 0 {
                                        (
                                            format!("一键同步托管配置 ({total_issues})"),
                                            ACCENT_AMBER,
                                        )
                                    } else {
                                        ("配置已同步 · 重新同步".to_string(), ACCENT_GREEN)
                                    };
                                    if styled_btn_enabled(
                                        ui,
                                        &sync_label,
                                        sync_fill,
                                        !self.is_config_locked()
                                            && self.ini_read_error.is_none()
                                            && self.cfg.load_error.is_none()
                                            && self.pending_vault_codex_login.is_none(),
                                    )
                                    .on_hover_text("同步所有托管沙盒的 Sandboxie.ini 隔离/共享规则、无损迁出旧影子并重载驱动")
                                    .clicked()
                                    {
                                        self.trigger_sync_all(ctx);
                                    }
                                });
                            });
                        });
                    });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    tab_btn_badge(
                        ui,
                        &mut self.active_tab,
                        ActiveTab::Launch,
                        "工作台",
                        if total_boxes > 0 {
                            Some(format!("{total_boxes}"))
                        } else {
                            None
                        },
                    );
                    tab_btn_badge(
                        ui,
                        &mut self.active_tab,
                        ActiveTab::AuthCenter,
                        "账号与认证",
                        if self.pending_vault_codex_login.is_some() {
                            Some("登录中".to_string())
                        } else if !self.codex_auth_profiles.is_empty() {
                            Some(format!("{}", self.codex_auth_profiles.len()))
                        } else {
                            None
                        },
                    );
                    tab_btn_badge(
                        ui,
                        &mut self.active_tab,
                        ActiveTab::ManageBoxes,
                        "沙盒与规则",
                        if !self.unmanaged_boxes.is_empty() {
                            Some(format!("+{}", self.unmanaged_boxes.len()))
                        } else {
                            None
                        },
                    );
                    tab_btn_badge(
                        ui,
                        &mut self.active_tab,
                        ActiveTab::Settings,
                        "工具与系统",
                        Some(format!("{}/{}", enabled_names.len(), BUILTIN_PRESETS.len())),
                    );
                });
            });

        // Main Content
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(BG_BASE)
                    .inner_margin(egui::Margin::symmetric(16, 6)),
            )
            .show(ctx, |ui| match self.active_tab {
                ActiveTab::Launch => self.ui_tab_launch(ctx, ui),
                ActiveTab::AuthCenter => self.ui_tab_auth_center(ctx, ui),
                ActiveTab::ManageBoxes => self.ui_tab_manage(ctx, ui),
                ActiveTab::Settings => self.ui_tab_settings(ctx, ui),
            });

        self.ui_modals(ctx);
    }
}

impl BoxManagerApp {
    fn ui_tab_launch(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("launch_workbench_main_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.is_admin {
                    warning_banner(
                        ui,
                        egui::Color32::from_rgb(113, 63, 18),
                        egui::Color32::from_rgb(245, 158, 11),
                        egui::Color32::from_rgb(254, 243, 199),
                        "提示：当前 AgentBox 以管理员权限运行，直接启动的沙盒进程会继承管理员令牌。建议日常以普通权限打开（修改配置时自动按需 UAC 提权）。",
                    );
                    ui.add_space(6.0);
                }

                // 1. Compact Host Status Bar (wrapping-safe, zero overlap)
                egui::Frame::NONE
                    .fill(BG_SURFACE)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            pill_badge(
                                ui,
                                "宿主机",
                                egui::Color32::from_rgb(30, 58, 138),
                                egui::Color32::from_rgb(191, 219, 254),
                            );
                            let host_ag = self
                                .host_accounts
                                .get("antigravity")
                                .map(String::as_str)
                                .unwrap_or("未登录");
                            let host_codex = self
                                .host_accounts
                                .get("codex")
                                .map(String::as_str)
                                .unwrap_or("未登录");
                            ui.label(
                                egui::RichText::new(format!("AG: {host_ag}"))
                                    .size(12.0)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.label(egui::RichText::new("·").color(TEXT_MUTED));
                            ui.label(
                                egui::RichText::new(format!("Codex: {host_codex}"))
                                    .size(12.0)
                                    .color(egui::Color32::from_rgb(94, 234, 212)),
                            );
                            if let Some(ref hp) = self.cfg.host_codex_auth_profile {
                                pill_badge(
                                    ui,
                                    &format!("档案: {hp}"),
                                    egui::Color32::from_rgb(19, 78, 74),
                                    egui::Color32::from_rgb(153, 246, 228),
                                );
                            }
                            ui.add_space(8.0);
                            if ui.small_button("宿主机 / 认证中心").clicked() {
                                self.active_tab = ActiveTab::AuthCenter;
                            }
                            if ui.small_button("+ 新建沙盒").clicked() {
                                self.active_tab = ActiveTab::ManageBoxes;
                            }
                        });
                    });

                ui.add_space(8.0);

                if self.sandboxes.is_empty() {
                    if self.ini_read_error.is_some() {
                        ui.colored_label(ACCENT_RED, "Sandboxie.ini 读取失败，请检查安装路径和文件权限后刷新。");
                        return;
                    }
                    if self.last_reload_error.is_some() {
                        ui.colored_label(ACCENT_AMBER, "上次重载失败，需重载 Sandboxie");
                        return;
                    }
                    if self.refresh_in_flight {
                        ui.label("正在读取托管沙盒列表…");
                        return;
                    }
                    if self.cfg.managed_boxes.as_ref().is_some_and(|v| !v.is_empty()) {
                        ui.colored_label(ACCENT_AMBER, "托管名单在 Sandboxie.ini 中无匹配沙盒，请核对配置。");
                        return;
                    }
                }
                // 2. Full-Width Managed Sandbox Selector List
                card_frame(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new(format!("托管沙盒列表 ({})", self.sandboxes.len()))
                                .size(14.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            egui::RichText::new("点击任意一行选中沙盒，在下方全宽控制面板中切换认证或启动工具")
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    });
                    ui.add_space(6.0);

                    if self.sandboxes.is_empty() {
                        sub_panel(ui, |ui| {
                            ui.label(
                                egui::RichText::new(
                                    "当前托管白名单为空。请前往「沙盒与规则」新建或纳管已有沙盒。",
                                )
                                .size(12.5)
                                .color(TEXT_MUTED),
                            );
                        });
                    } else {
                        let list_h = (self.sandboxes.len() as f32 * 58.0).clamp(64.0, 260.0);
                        egui::ScrollArea::vertical()
                            .id_salt("launch_top_boxes_scroll")
                            .max_height(list_h)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                let list_clone = self.sandboxes.clone();
                                for box_info in list_clone {
                                    let is_sel = self.selected_box.as_deref()
                                        == Some(box_info.name.as_str());
                                    let fill = if is_sel { BG_ELEVATED } else { BG_BASE };
                                    let stroke_col = if is_sel {
                                        egui::Color32::from_rgb(59, 130, 246)
                                    } else if box_info.account_warning.is_some() {
                                        egui::Color32::from_rgb(185, 28, 28)
                                    } else {
                                        egui::Color32::from_rgb(35, 42, 56)
                                    };

                                    let resp = egui::Frame::NONE
                                        .fill(fill)
                                        .stroke(egui::Stroke::new(
                                            if is_sel { 1.5 } else { 1.0 },
                                            stroke_col,
                                        ))
                                        .corner_radius(8.0)
                                        .inner_margin(egui::Margin::symmetric(10, 7))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            let accent_col =
                                                parse_hex_color32(&box_info.border_color);
                                            ui.horizontal(|ui| {
                                                let (bar_rect, _) = ui.allocate_exact_size(
                                                    egui::vec2(4.0, 34.0),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter().rect_filled(bar_rect, 2.0, accent_col);
                                                ui.add_space(6.0);

                                                ui.vertical(|ui| {
                                                    // Row 1: Name + Status Badges (all left-to-right wrapped, ZERO overlap)
                                                    ui.horizontal_wrapped(|ui| {
                                                        ui.label(
                                                            egui::RichText::new(&box_info.name)
                                                                .size(14.0)
                                                                .strong()
                                                                .color(egui::Color32::WHITE),
                                                        );
                                                        if self.login_occupies(&box_info.name) {
                                                            pill_badge(ui, "登录占用中", ACCENT_RED, egui::Color32::WHITE);
                                                        }
                                                        let (r_bg, r_fg) =
                                                            if box_info.probe_error.is_some() {
                                                                (
                                                                    egui::Color32::from_rgb(
                                                                        120, 53, 15,
                                                                    ),
                                                                    egui::Color32::from_rgb(
                                                                        253, 230, 138,
                                                                    ),
                                                                )
                                                            } else if box_info.running_pids > 0 {
                                                                (
                                                                    egui::Color32::from_rgb(
                                                                        6, 78, 59,
                                                                    ),
                                                                    egui::Color32::from_rgb(
                                                                        110, 231, 183,
                                                                    ),
                                                                )
                                                            } else {
                                                                (BG_SURFACE, TEXT_MUTED)
                                                            };
                                                        pill_badge(
                                                            ui,
                                                            &box_info.run_status_text(),
                                                            r_bg,
                                                            r_fg,
                                                        );
                                                        if self.last_reload_error.is_some() && box_info.issue_count() == 0 {
                                                            pill_badge(ui, "需重载", BG_ELEVATED, ACCENT_AMBER);
                                                        } else if box_info.issue_count() == 0 {
                                                            pill_badge(
                                                                ui,
                                                                "已同步",
                                                                egui::Color32::from_rgb(20, 83, 45),
                                                                egui::Color32::from_rgb(
                                                                    134, 239, 172,
                                                                ),
                                                            );
                                                        } else {
                                                            pill_badge(
                                                                ui,
                                                                &format!(
                                                                    "待同步 {}",
                                                                    box_info.issue_count()
                                                                ),
                                                                egui::Color32::from_rgb(
                                                                    120, 53, 15,
                                                                ),
                                                                egui::Color32::from_rgb(
                                                                    253, 230, 138,
                                                                ),
                                                            );
                                                        }
                                                        if let Some(ref prof) =
                                                            box_info.chrome_profile
                                                        {
                                                            pill_badge(
                                                                ui,
                                                                &format!("Chrome: {prof}"),
                                                                egui::Color32::from_rgb(
                                                                    30, 58, 138,
                                                                ),
                                                                egui::Color32::from_rgb(
                                                                    191, 219, 254,
                                                                ),
                                                            );
                                                        }
                                                        if let Some(ref cp) =
                                                            box_info.codex_auth_profile
                                                        {
                                                            let tag = if cp
                                                                == sandboxie::CODEX_AUTH_BIND_HOST
                                                            {
                                                                "Codex: @host".to_string()
                                                            } else {
                                                                format!("Codex: {cp}")
                                                            };
                                                            pill_badge(
                                                                ui,
                                                                &tag,
                                                                egui::Color32::from_rgb(19, 78, 74),
                                                                egui::Color32::from_rgb(
                                                                    153, 246, 228,
                                                                ),
                                                            );
                                                        }
                                                        if box_info.account_warning.is_some() {
                                                            pill_badge(
                                                                ui,
                                                                "账号告警",
                                                                egui::Color32::from_rgb(
                                                                    127, 29, 29,
                                                                ),
                                                                egui::Color32::from_rgb(
                                                                    254, 202, 202,
                                                                ),
                                                            );
                                                        }
                                                    });

                                                    // Row 2: Account summary
                                                    ui.label(
                                                        egui::RichText::new(
                                                            &box_info.account_summary,
                                                        )
                                                        .size(11.5)
                                                        .color(
                                                            if box_info.account_warning.is_some() {
                                                                egui::Color32::from_rgb(
                                                                    252, 165, 165,
                                                                )
                                                            } else {
                                                                TEXT_MUTED
                                                            },
                                                        ),
                                                    );
                                                });
                                            });
                                        })
                                        .response
                                        .interact(egui::Sense::click());

                                    if resp.clicked() {
                                        self.selected_box = Some(box_info.name.clone());
                                    }
                                    ui.add_space(5.0);
                                }
                            });
                    }
                });

                ui.add_space(10.0);

                // 3. Full-Width Selected Sandbox Control Panel (Spacious, Zero Clipping, Zero Overlap)
                let sel_info = self
                    .selected_box
                    .as_deref()
                    .and_then(|n| self.sandboxes.iter().find(|s| s.name == n))
                    .cloned();

                let Some(info) = sel_info else {
                    card_frame(ui, |ui| {
                        ui.label(
                            egui::RichText::new("请先在上方列表中选择一个托管沙盒")
                                .size(14.5)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(6.0);
                        if styled_btn(ui, "前往「沙盒与规则」新建或纳管沙盒", ACCENT_BLUE)
                            .clicked()
                        {
                            self.active_tab = ActiveTab::ManageBoxes;
                        }
                    });
                    return;
                };

                // Sync selectors whenever selected box changes (read from live self.cfg so immediate saves never bounce back)
                if self.launch_synced_box.as_deref() != Some(info.name.as_str()) {
                    self.launch_synced_box = Some(info.name.clone());
                    self.launch_chrome_profile_sel = self
                        .cfg
                        .get_box_chrome_profile(&info.name)
                        .unwrap_or("")
                        .to_string();
                    self.launch_codex_profile_sel = self
                        .cfg
                        .get_box_codex_auth_profile(&info.name)
                        .unwrap_or("")
                        .to_string();
                }

                card_frame(ui, |ui| {
                    if self.login_occupies(&info.name) {
                        ui.colored_label(ACCENT_RED, format!("{} · 登录占用中，请在「账号与认证」完成或取消登录。", info.name));
                        return;
                    }
                    // Selected Sandbox Header + Quick Actions (horizontal_wrapped -> never collides)
                    ui.horizontal_wrapped(|ui| {
                        let dot_col = parse_hex_color32(&info.border_color);
                        let (r, _) =
                            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        ui.painter().circle_filled(r.center(), 6.5, dot_col);
                        ui.label(
                            egui::RichText::new(format!("当前选中沙盒：{}", info.name))
                                .size(15.5)
                                .strong()
                                .color(egui::Color32::WHITE),
                        );
                        pill_badge(
                            ui,
                            &info.run_status_text(),
                            if info.running_pids > 0 {
                                egui::Color32::from_rgb(6, 78, 59)
                            } else {
                                BG_ELEVATED
                            },
                            if info.running_pids > 0 {
                                egui::Color32::from_rgb(110, 231, 183)
                            } else {
                                TEXT_MUTED
                            },
                        );
                        pill_badge(
                            ui,
                            &if self.last_reload_error.is_some() && info.issue_count() == 0 {
                                "规则一致，需重载".to_string()
                            } else {
                                info.sync_status_text()
                            },
                            if info.issue_count() == 0 && self.last_reload_error.is_none() {
                                egui::Color32::from_rgb(20, 83, 45)
                            } else {
                                egui::Color32::from_rgb(120, 53, 15)
                            },
                            if info.issue_count() == 0 && self.last_reload_error.is_none() {
                                egui::Color32::from_rgb(134, 239, 172)
                            } else {
                                egui::Color32::from_rgb(253, 230, 138)
                            },
                        );

                        ui.add_space(10.0);
                        if ui
                            .small_button("打开沙盒目录")
                            .on_hover_text("在资源管理器中打开该沙盒的隔离数据根目录")
                            .clicked()
                        {
                            let dir = sandboxie::resolve_box_data_dir_best_effort(
                                &self.cfg,
                                &info.name,
                            );
                            if dir.exists() {
                                let _ = Command::new("explorer.exe").arg(&dir).spawn();
                            } else {
                                self.status_text = format!(
                                    "沙盒数据目录尚未生成（首次启动后自动创建）：{}",
                                    dir.display()
                                );
                            }
                        }
                        if let Some(ref qdir) = info.quarantine_dir {
                            if ui
                                .small_button("打开隔离区")
                                .on_hover_text(format!(
                                    "查看无损移出的影子备份: {}",
                                    qdir.display()
                                ))
                                .clicked()
                            {
                                let _ = Command::new("explorer.exe").arg(qdir).spawn();
                            }
                        }
                        if ui.small_button("重命名 / 改边框色").clicked() {
                            self.load_box_into_editor(&info.name);
                            self.active_tab = ActiveTab::ManageBoxes;
                        }
                    });

                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!("当前探测登录态: {}", info.account_summary))
                            .size(12.0)
                            .color(TEXT_SECONDARY),
                    );
                    if let Some(ref warn) = info.account_warning {
                        ui.add_space(6.0);
                        warning_banner(
                            ui,
                            egui::Color32::from_rgb(127, 29, 29),
                            egui::Color32::from_rgb(239, 68, 68),
                            egui::Color32::from_rgb(254, 202, 202),
                            &format!("账号告警：{warn}"),
                        );
                    }

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(8.0);

                    // Section A: Identity Composition (Spacious full-width rows, ZERO Grid overflow)
                    section_title(
                        ui,
                        "① 身份组合配置 (Google × Codex)",
                        "两个账号集合独立管理、自由组合；点击按钮即时热切换，无需重启已运行的沙盒程序",
                    );
                    ui.add_space(6.0);

                    ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                        // Row 1: Google / Chrome Profile
                        sub_panel(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.add_sized(
                                    [132.0, 24.0],
                                    egui::Label::new(
                                        egui::RichText::new("Google / Chrome:")
                                            .size(12.5)
                                            .strong()
                                            .color(egui::Color32::from_rgb(147, 197, 253)),
                                    ),
                                );
                                let chrome_label = if self.launch_chrome_profile_sel.is_empty() {
                                    "(未绑定 / 跟随默认)".to_string()
                                } else {
                                    self.chrome_profiles
                                        .iter()
                                        .find(|p| p.dir_name == self.launch_chrome_profile_sel)
                                        .map(|p| p.label())
                                        .unwrap_or_else(|| self.launch_chrome_profile_sel.clone())
                                };
                                egui::ComboBox::from_id_salt("launch_chrome_profile_combo")
                                    .width(340.0)
                                    .selected_text(chrome_label)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.launch_chrome_profile_sel,
                                            String::new(),
                                            "(未绑定 / 跟随默认)",
                                        );
                                        for p in &self.chrome_profiles {
                                            ui.selectable_value(
                                                &mut self.launch_chrome_profile_sel,
                                                p.dir_name.clone(),
                                                p.label(),
                                            );
                                        }
                                    });
                                ui.add_space(6.0);
                                if styled_btn(ui, "应用 Chrome 绑定", ACCENT_GREEN).clicked() {
                                    let prof = if self.launch_chrome_profile_sel.trim().is_empty() {
                                        None
                                    } else {
                                        Some(self.launch_chrome_profile_sel.trim().to_string())
                                    };
                                    self.trigger_apply_chrome_profile(
                                        ctx,
                                        info.name.clone(),
                                        prof,
                                    );
                                }
                                if styled_btn(ui, "测试打开链接", BG_BTN_SUBTLE)
                                    .on_hover_text("从运行中的沙盒内打开 accounts.google.com 验证 Chrome Profile 落点")
                                    .clicked()
                                {
                                    self.trigger_test_chrome_breakout(ctx, info.name.clone());
                                }
                            });
                        });

                        ui.add_space(6.0);

                        // Row 2: Codex Auth Profile
                        sub_panel(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.add_sized(
                                    [132.0, 24.0],
                                    egui::Label::new(
                                        egui::RichText::new("Codex 认证档案:")
                                            .size(12.5)
                                            .strong()
                                            .color(egui::Color32::from_rgb(94, 234, 212)),
                                    ),
                                );
                                let codex_label =
                                    self.format_codex_binding_label(&self.launch_codex_profile_sel);
                                egui::ComboBox::from_id_salt("launch_codex_profile_combo")
                                    .width(340.0)
                                    .selected_text(codex_label)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.launch_codex_profile_sel,
                                            String::new(),
                                            "(沙盒独立管理 / 不托管)",
                                        );
                                        ui.selectable_value(
                                            &mut self.launch_codex_profile_sel,
                                            sandboxie::CODEX_AUTH_BIND_HOST.to_string(),
                                            "同步宿主机当前认证 (@host)",
                                        );
                                        for p in &self.codex_auth_profiles {
                                            ui.selectable_value(
                                                &mut self.launch_codex_profile_sel,
                                                p.id.clone(),
                                                p.label(),
                                            );
                                        }
                                    });
                                ui.add_space(6.0);
                                if styled_btn(ui, "热切换 Codex 认证", ACCENT_TEAL)
                                    .on_hover_text("原子更新该沙盒的 .codex\\auth.json，运行中 Antigravity/Codex 无需重启即刻生效")
                                    .clicked()
                                {
                                    let binding =
                                        if self.launch_codex_profile_sel.trim().is_empty() {
                                            None
                                        } else {
                                            Some(self.launch_codex_profile_sel.trim().to_string())
                                        };
                                    self.trigger_apply_codex_profile(
                                        ctx,
                                        info.name.clone(),
                                        binding,
                                    );
                                }
                                if styled_btn(ui, "新增 / 管理档案 →", BG_BTN_SUBTLE)
                                    .on_hover_text("前往「账号与认证」一键浏览器登录新增 Codex 档案（自动隔离入库）或切换宿主机档案")
                                    .clicked()
                                {
                                    self.active_tab = ActiveTab::AuthCenter;
                                }
                            });
                        });
                    });

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(8.0);

                    // Section B: Launch Tools
                    section_title(
                        ui,
                        "② 启动隔离工具",
                        "启动前自动应用当前沙盒的 Chrome Profile、Codex 认证与本地统一中继",
                    );
                    ui.add_space(6.0);

                    let mut gui_targets = Vec::new();
                    let mut cli_targets = Vec::new();
                    for preset in BUILTIN_PRESETS {
                        if !self.cfg.is_agent_enabled(preset.id) {
                            continue;
                        }
                        for target in preset.targets {
                            match target.kind {
                                TargetKind::ElectronGui { .. } => gui_targets.push(target),
                                TargetKind::TerminalCli => cli_targets.push(target),
                            }
                        }
                    }

                    ui.horizontal_wrapped(|ui| {
                        for target in gui_targets {
                            let st = info.target_state(target.id);
                            let bg_hidden = st.running && !st.visible;
                            let enabled = !self.is_busy && (!st.running || bg_hidden);
                            let (label, fill) = if !st.running {
                                (format!("启动 {}", target.label), ACCENT_BLUE)
                            } else if bg_hidden {
                                (format!("唤起 {} (后台)", target.short_tag), ACCENT_TEAL)
                            } else {
                                (format!("{} (已运行)", target.short_tag), ACCENT_BLUE)
                            };
                            let resp = styled_btn_enabled(ui, &label, fill, enabled)
                                .on_disabled_hover_text(
                                    "当前沙盒已有该程序可见窗口在运行，不可重复启动",
                                );
                            if resp.clicked() {
                                if bg_hidden {
                                    self.trigger_wake_target(ctx, target.id.to_string());
                                } else {
                                    self.trigger_launch_target(ctx, target.id.to_string());
                                }
                            }
                        }
                        for target in cli_targets {
                            let resp = styled_btn_enabled(
                                ui,
                                target.label,
                                ACCENT_INDIGO,
                                !self.is_busy,
                            )
                            .on_hover_text("在当前沙盒内打开带彩色边框的隔离 PowerShell 终端并运行该 CLI");
                            if resp.clicked() {
                                self.trigger_launch_target(ctx, target.id.to_string());
                            }
                        }
                    });

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(8.0);

                    // Section C: Process Control & Account Maintenance
                    section_title(
                        ui,
                        "③ 进程控制与登录态重置",
                        "与日常启动按钮独立分区，避免误触；新增/管理 Codex 账号请前往「账号与认证」",
                    );
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        let can_stop = !self.is_busy && info.running_pids > 0;
                        if styled_btn_enabled(ui, "关闭该沙盒进程", ACCENT_RED, can_stop)
                            .on_disabled_hover_text("当前沙盒未运行任何进程")
                            .clicked()
                        {
                            self.trigger_stop_box(ctx, info.name.clone());
                        }

                        if self.cfg.is_agent_enabled("codex") {
                            let has_gpt_warn = info
                                .account_warning
                                .as_deref()
                                .is_some_and(|w| w.contains("GPT"));
                            if styled_btn_enabled(
                                ui,
                                "重置 GPT 登录态",
                                if has_gpt_warn {
                                    ACCENT_AMBER
                                } else {
                                    BG_BTN_SUBTLE
                                },
                                !self.is_config_locked(),
                            )
                            .on_hover_text("停止该沙盒并清理其 GPT/Codex 登录态与绑定（绝不改宿主机，保留共享配置）")
                            .clicked()
                            {
                                self.modal = ModalState::ConfirmResetBoxGptAuth {
                                    target: info.name.clone(),
                                };
                            }
                        }

                        if self.cfg.is_agent_enabled("antigravity")
                            || self.cfg.is_agent_enabled("gemini_cli")
                        {
                            let has_ag_warn = info
                                .account_warning
                                .as_deref()
                                .is_some_and(|w| w.contains("AG") || w.contains("Gemini"));
                            if styled_btn_enabled(
                                ui,
                                "重置 AG 登录态(修串号)",
                                if has_ag_warn {
                                    ACCENT_AMBER
                                } else {
                                    BG_BTN_SUBTLE
                                },
                                !self.is_busy,
                            )
                            .on_hover_text("停止该沙盒、写入 WinCred 隔断标记并清理缓存邮箱，重写入绑定 Chrome Profile")
                            .clicked()
                            {
                                self.modal = ModalState::ConfirmResetBoxAuth {
                                    target: info.name.clone(),
                                };
                            }
                        }
                    });
                });
            });
    }

    fn ui_tab_auth_center(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("auth_center_scroll")
            .show(ui, |ui| {
                // Card 1: Host Codex Auth Switcher + Chrome Profiles Pool Overview
                card_frame(ui, |ui| {
                    section_title(
                        ui,
                        "宿主机认证配置 & Google Chrome Profile 集合",
                        "宿主机与所有沙盒共用同一套独立的 Google / Codex 账号集合，可任意组合切换",
                    );
                    ui.add_space(8.0);

                    sub_panel(ui, |ui| {
                        ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                            let host_ag = self
                                .host_accounts
                                .get("antigravity")
                                .cloned()
                                .unwrap_or_else(|| "未登录".to_string());
                            let host_codex = self
                                .host_accounts
                                .get("codex")
                                .cloned()
                                .unwrap_or_else(|| "未登录".to_string());
                            ui.horizontal_wrapped(|ui| {
                                pill_badge(
                                    ui,
                                    "宿主机当前状态",
                                    egui::Color32::from_rgb(30, 58, 138),
                                    egui::Color32::from_rgb(191, 219, 254),
                                );
                                ui.label(
                                    egui::RichText::new(format!("Antigravity: {host_ag}"))
                                        .size(12.0)
                                        .color(TEXT_SECONDARY),
                                );
                                ui.label(egui::RichText::new("·").color(TEXT_MUTED));
                                ui.label(
                                    egui::RichText::new(format!("Codex: {host_codex}"))
                                        .size(12.0)
                                        .color(egui::Color32::from_rgb(94, 234, 212)),
                                );
                                if let Some(ref hp) = self.cfg.host_codex_auth_profile {
                                    pill_badge(
                                        ui,
                                        &format!("启用档案: {hp}"),
                                        egui::Color32::from_rgb(19, 78, 74),
                                        egui::Color32::from_rgb(153, 246, 228),
                                    );
                                }
                            });
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    egui::RichText::new("为宿主机切换 Codex 档案:")
                                        .size(12.5)
                                        .color(TEXT_PRIMARY),
                                );
                                let host_sel_label = if self.host_codex_profile_sel.is_empty() {
                                    "(请先在下方导入 Codex 认证档案)".to_string()
                                } else {
                                    self.format_codex_binding_label(&self.host_codex_profile_sel)
                                };
                                egui::ComboBox::from_id_salt("auth_center_host_codex_combo")
                                    .width(290.0)
                                    .selected_text(host_sel_label)
                                    .show_ui(ui, |ui| {
                                        for p in &self.codex_auth_profiles {
                                            ui.selectable_value(
                                                &mut self.host_codex_profile_sel,
                                                p.id.clone(),
                                                p.label(),
                                            );
                                        }
                                    });
                                let can_apply = !self.host_codex_profile_sel.trim().is_empty();
                                if styled_btn_enabled(ui, "应用到宿主机", ACCENT_BLUE, can_apply)
                                    .on_hover_text("原子切换宿主机 %USERPROFILE%\\.codex\\auth.json 为所选档案（首次切换前会自动备份原宿主机登录态，切换走前自动回写刷新后的 Token）")
                                    .clicked()
                                {
                                    let pid = self.host_codex_profile_sel.clone();
                                    self.trigger_apply_codex_profile_to_host(ctx, pid);
                                }
                            });
                        });
                    });

                    ui.add_space(8.0);
                    egui::CollapsingHeader::new(
                        egui::RichText::new(format!(
                            "Google / Chrome Profile 集合 ({} 个已探测 Profile)",
                            self.chrome_profiles.len()
                        ))
                        .size(12.5)
                        .strong()
                        .color(egui::Color32::from_rgb(147, 197, 253)),
                    )
                    .default_open(false)
                    .show(ui, |ui| {
                        if self.chrome_profiles.is_empty() {
                            ui.label(
                                egui::RichText::new("未在本地 Chrome Local State 中检测到 Profile。")
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                            );
                        } else {
                            for cp in &self.chrome_profiles {
                                let bound_boxes: Vec<String> = self
                                    .sandboxes
                                    .iter()
                                    .filter(|s| {
                                        s.chrome_profile
                                            .as_deref()
                                            .is_some_and(|b| b.eq_ignore_ascii_case(&cp.dir_name))
                                    })
                                    .map(|s| s.name.clone())
                                    .collect();
                                ui.horizontal_wrapped(|ui| {
                                    pill_badge(
                                        ui,
                                        &cp.dir_name,
                                        egui::Color32::from_rgb(30, 58, 138),
                                        egui::Color32::from_rgb(191, 219, 254),
                                    );
                                    ui.label(
                                        egui::RichText::new(&cp.display_name)
                                            .size(12.0)
                                            .color(TEXT_PRIMARY),
                                    );
                                    if !cp.user_email.is_empty() {
                                        ui.label(
                                            egui::RichText::new(&cp.user_email)
                                                .size(12.0)
                                                .color(TEXT_MUTED),
                                        );
                                    }
                                    if !bound_boxes.is_empty() {
                                        pill_badge(
                                            ui,
                                            &format!("已绑定: {}", bound_boxes.join(", ")),
                                            egui::Color32::from_rgb(20, 83, 45),
                                            egui::Color32::from_rgb(134, 239, 172),
                                        );
                                    }
                                });
                            }
                        }
                    });
                });

                ui.add_space(10.0);

                // Card 2: Independent Codex Auth Profile Vault (front & center with one-click login!)
                card_frame(ui, |ui| {
                    section_title(
                        ui,
                        &format!(
                            "Codex 认证档案库 ({} 个独立档案)",
                            self.codex_auth_profiles.len()
                        ),
                        "托管于 %LocalAppData%\\AgentBox\\codex_auth_profiles（已通过 ClosedFilePath 禁止沙盒跨档案读取）；档案名留空将按账号自动命名",
                    );
                    ui.add_space(8.0);

                    sub_panel(ui, |ui| {
                        ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                            // Primary one-click browser login flow (auto-picks isolated sandbox, auto-imports & restores!)
                            ui.horizontal_wrapped(|ui| {
                                pill_badge(
                                    ui,
                                    "一键新增",
                                    egui::Color32::from_rgb(30, 58, 138),
                                    egui::Color32::from_rgb(191, 219, 254),
                                );
                                ui.label("登录浏览器 Profile:");
                                let login_prof_label = if self.vault_login_chrome_prof.is_empty() {
                                    "系统默认 Chrome Profile".to_string()
                                } else {
                                    self.chrome_profiles
                                        .iter()
                                        .find(|p| p.dir_name == self.vault_login_chrome_prof)
                                        .map(|p| {
                                            if p.user_email.is_empty() {
                                                format!("{} ({})", p.dir_name, p.display_name)
                                            } else {
                                                format!("{} ({})", p.dir_name, p.user_email)
                                            }
                                        })
                                        .unwrap_or_else(|| self.vault_login_chrome_prof.clone())
                                };
                                egui::ComboBox::from_id_salt("auth_center_vault_login_chrome_combo")
                                    .width(240.0)
                                    .selected_text(login_prof_label)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.vault_login_chrome_prof,
                                            String::new(),
                                            "系统默认 Chrome Profile",
                                        );
                                        for cp in &self.chrome_profiles {
                                            let lbl = if cp.user_email.is_empty() {
                                                format!("{} ({})", cp.dir_name, cp.display_name)
                                            } else {
                                                format!("{} ({})", cp.dir_name, cp.user_email)
                                            };
                                            ui.selectable_value(
                                                &mut self.vault_login_chrome_prof,
                                                cp.dir_name.clone(),
                                                lbl,
                                            );
                                        }
                                    });
                                let can_start_login = self.cfg.is_agent_enabled("codex")
                                    && self.pending_vault_codex_login.is_none()
                                    && !matches!(self.login_state, LoginState::Invalid(_))
                                    && !self.sandboxes.is_empty();
                                if styled_btn_enabled(
                                    ui,
                                    "登录新增 Codex 账号（自动隔离入库）",
                                    ACCENT_BLUE,
                                    can_start_login,
                                )
                                .on_hover_text(
                                    "只使用已停止且无 Codex 账号的托管沙盒，授权成功后自动入库并尝试还原。",
                                )
                                .on_disabled_hover_text(if self.pending_vault_codex_login.is_some() {
                                    "正在等待当前登录完成，请先在浏览器授权或取消"
                                } else {
                                    "请启用 Codex 预设，并在「沙盒与规则」新建空闲或登录专用沙盒"
                                })
                                .clicked()
                                {
                                    self.trigger_start_vault_codex_login(ctx);
                                }
                            });

                            // Secondary manual import / extract row
                            ui.horizontal_wrapped(|ui| {
                                ui.label("手动导入 · 档案名(可选):");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.new_codex_profile_id)
                                        .hint_text("留空自动按邮箱命名")
                                        .desired_width(145.0),
                                );
                                if styled_btn(ui, "导入宿主机认证", ACCENT_GREEN)
                                    .on_hover_text("保存宿主机 %USERPROFILE%\\.codex\\auth.json 为独立档案")
                                    .clicked()
                                {
                                    let id = self.new_codex_profile_id.clone();
                                    self.trigger_import_codex_profile(
                                        ctx,
                                        id,
                                        CodexImportSource::Host,
                                    );
                                }
                                if styled_btn(ui, "从本地 JSON 导入...", BG_BTN_SUBTLE)
                                    .on_hover_text("从磁盘选择任意独立 auth.json 文件导入到档案库")
                                    .clicked()
                                {
                                    let id = self.new_codex_profile_id.trim().to_string();
                                    if !id.is_empty() && !sandboxie::is_valid_codex_profile_id(&id)
                                    {
                                        self.modal = ModalState::Alert {
                                            title: "档案名格式提示".to_string(),
                                            message: "档案名仅支持 1-48 位字母、数字、下划线或短横线（留空将自动命名）。".to_string(),
                                        };
                                    } else if let Some(path) = rfd::FileDialog::new()
                                        .set_title("选择 Codex 认证 JSON 文件 (auth.json)")
                                        .add_filter("JSON 文件", &["json"])
                                        .pick_file()
                                    {
                                        self.trigger_import_codex_profile(
                                            ctx,
                                            id,
                                            CodexImportSource::File(path),
                                        );
                                    }
                                }

                                ui.add_space(6.0);
                                ui.label("从已有沙盒提取:");
                                egui::ComboBox::from_id_salt("auth_center_import_box_combo")
                                    .width(140.0)
                                    .selected_text(if self.import_codex_from_box.is_empty() {
                                        "(无沙盒)".to_string()
                                    } else if self.login_occupies(&self.import_codex_from_box) {
                                        format!("{} · 登录占用中", self.import_codex_from_box)
                                    } else {
                                        self.import_codex_from_box.clone()
                                    })
                                    .show_ui(ui, |ui| {
                                        let names: Vec<String> =
                                            self.sandboxes.iter().map(|s| s.name.clone()).collect();
                                        for n in names {
                                            let lbl = if self.login_occupies(&n) {
                                                format!("{n} · 登录占用中")
                                            } else {
                                                n.clone()
                                            };
                                            ui.selectable_value(
                                                &mut self.import_codex_from_box,
                                                n,
                                                lbl,
                                            );
                                        }
                                    });
                                let can_box = !self.import_codex_from_box.is_empty()
                                    && !self.login_occupies(&self.import_codex_from_box);
                                if styled_btn_enabled(ui, "提取入库", ACCENT_TEAL, can_box)
                                    .on_hover_text("提取该沙盒内已登录的 .codex\\auth.json 保存为独立档案")
                                    .clicked()
                                {
                                    let id = self.new_codex_profile_id.clone();
                                    let src_box = self.import_codex_from_box.clone();
                                    self.trigger_import_codex_profile(
                                        ctx,
                                        id,
                                        CodexImportSource::Box(src_box),
                                    );
                                }
                            });
                        });
                    });

                    ui.add_space(8.0);
                    if self.codex_auth_profiles.is_empty() {
                        ui.label(
                            egui::RichText::new("暂无已入库的 Codex 认证档案。点击上方「导入宿主机认证」或「从本地 JSON 导入...」即可开始自由组合。")
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                    } else {
                        let profiles_clone = self.codex_auth_profiles.clone();
                        let host_active = self.cfg.host_codex_auth_profile.clone();
                        let sel_box_for_assign = self.selected_box.clone().filter(|n| !self.login_occupies(n));
                        for prof in profiles_clone {
                            let used_by_boxes: Vec<String> = self
                                .sandboxes
                                .iter()
                                .filter(|s| {
                                    s.codex_auth_profile
                                        .as_deref()
                                        .is_some_and(|b| b.eq_ignore_ascii_case(&prof.id))
                                })
                                .map(|s| s.name.clone())
                                .collect();
                            let is_host_active = host_active
                                .as_deref()
                                .is_some_and(|h| h.eq_ignore_ascii_case(&prof.id));

                            sub_panel(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        egui::RichText::new(&prof.id)
                                            .size(13.5)
                                            .strong()
                                            .color(egui::Color32::from_rgb(94, 234, 212)),
                                    );
                                    ui.label(
                                        egui::RichText::new(&prof.account_display)
                                            .size(12.0)
                                            .color(TEXT_SECONDARY),
                                    );
                                    if is_host_active {
                                        pill_badge(
                                            ui,
                                            "宿主机当前",
                                            egui::Color32::from_rgb(30, 58, 138),
                                            egui::Color32::from_rgb(191, 219, 254),
                                        );
                                    }
                                    if !used_by_boxes.is_empty() {
                                        pill_badge(
                                            ui,
                                            &format!("沙盒: {}", used_by_boxes.join(", ")),
                                            egui::Color32::from_rgb(20, 83, 45),
                                            egui::Color32::from_rgb(134, 239, 172),
                                        );
                                    }
                                });
                                ui.add_space(4.0);
                                ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        if let Some(ref bn) = sel_box_for_assign {
                                            if ui
                                                .small_button(format!("应用到沙盒 [{bn}]"))
                                                .on_hover_text(format!(
                                                    "热切换沙盒 [{bn}] 使用此 Codex 认证档案"
                                                ))
                                                .clicked()
                                            {
                                                self.trigger_apply_codex_profile(
                                                    ctx,
                                                    bn.clone(),
                                                    Some(prof.id.clone()),
                                                );
                                            }
                                        }
                                        if ui
                                            .small_button("应用到宿主机")
                                            .on_hover_text("将宿主机 Codex 认证切换为此档案")
                                            .clicked()
                                        {
                                            self.trigger_apply_codex_profile_to_host(
                                                ctx,
                                                prof.id.clone(),
                                            );
                                        }
                                        if ui.small_button("删除档案").clicked() {
                                            self.modal = ModalState::ConfirmDeleteCodexProfile {
                                                profile_id: prof.id.clone(),
                                            };
                                        }
                                    });
                                });
                            });
                            ui.add_space(5.0);
                        }
                    }
                });

                ui.add_space(10.0);

                // Card 3: Google x Codex Composition Matrix Overview
                card_frame(ui, |ui| {
                    section_title(
                        ui,
                        "Google × Codex 组合总览矩阵",
                        "一览宿主机与全部托管沙盒当前组合的 Chrome Profile、Codex 认证档案与实际探测登录态",
                    );
                    ui.add_space(8.0);

                    egui::ScrollArea::horizontal()
                        .id_salt("auth_composition_matrix_hscroll")
                        .show(ui, |ui| {
                            egui::Grid::new("auth_composition_matrix")
                                .num_columns(5)
                                .striped(true)
                                .spacing([14.0, 8.0])
                                .min_col_width(100.0)
                                .show(ui, |ui| {
                            for hdr in [
                                "目标环境",
                                "Google / Chrome",
                                "Codex 认证绑定",
                                "当前探测登录态",
                                "操作",
                            ] {
                                ui.label(
                                    egui::RichText::new(hdr)
                                        .size(12.0)
                                        .strong()
                                        .color(TEXT_MUTED),
                                );
                            }
                            ui.end_row();

                            // Host Row
                            ui.horizontal(|ui| {
                                pill_badge(
                                    ui,
                                    "宿主机",
                                    egui::Color32::from_rgb(30, 58, 138),
                                    egui::Color32::from_rgb(191, 219, 254),
                                );
                            });
                            ui.label(
                                egui::RichText::new("系统默认浏览器")
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                            );
                            ui.label(
                                egui::RichText::new(
                                    self.cfg
                                        .host_codex_auth_profile
                                        .as_deref()
                                        .unwrap_or("原生 / 未纳管档案"),
                                )
                                .size(12.0)
                                .color(egui::Color32::from_rgb(94, 234, 212)),
                            );
                            let host_summary = format!(
                                "AG: {} · GPT: {}",
                                self.host_accounts
                                    .get("antigravity")
                                    .map(String::as_str)
                                    .unwrap_or("未登录"),
                                self.host_accounts
                                    .get("codex")
                                    .map(String::as_str)
                                    .unwrap_or("未登录"),
                            );
                            ui.label(
                                egui::RichText::new(host_summary)
                                    .size(12.0)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.label(egui::RichText::new("上方切换").size(11.5).color(TEXT_MUTED));
                            ui.end_row();

                            // Sandbox Rows
                            let boxes_clone = self.sandboxes.clone();
                            for b in boxes_clone {
                                ui.horizontal(|ui| {
                                    let c = parse_hex_color32(&b.border_color);
                                    let (r, _) = ui.allocate_exact_size(
                                        egui::vec2(10.0, 10.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().circle_filled(r.center(), 4.5, c);
                                    ui.label(
                                        egui::RichText::new(&b.name)
                                            .size(12.5)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                });
                                ui.label(
                                    egui::RichText::new(
                                        b.chrome_profile
                                            .as_deref()
                                            .unwrap_or("未绑定"),
                                    )
                                    .size(12.0)
                                    .color(if b.chrome_profile.is_some() {
                                        egui::Color32::from_rgb(147, 197, 253)
                                    } else {
                                        TEXT_MUTED
                                    }),
                                );
                                let codex_text = match b.codex_auth_profile.as_deref() {
                                    Some(sandboxie::CODEX_AUTH_BIND_HOST) => "同步宿主机 (@host)",
                                    Some(id) => id,
                                    None => "沙盒独立",
                                };
                                ui.label(
                                    egui::RichText::new(codex_text)
                                        .size(12.0)
                                        .color(if b.codex_auth_profile.is_some() {
                                            egui::Color32::from_rgb(94, 234, 212)
                                        } else {
                                            TEXT_MUTED
                                        }),
                                );
                                ui.label(
                                    egui::RichText::new(&b.account_summary)
                                        .size(12.0)
                                        .color(if b.account_warning.is_some() {
                                            egui::Color32::from_rgb(252, 165, 165)
                                        } else {
                                            TEXT_SECONDARY
                                        }),
                                );
                                if ui.small_button("去工作台配置").clicked() {
                                    self.selected_box = Some(b.name.clone());
                                    self.active_tab = ActiveTab::Launch;
                                }
                                ui.end_row();
                            }
                                });
                        });
                });

                ui.add_space(10.0);

                // Card 4: Chrome Extension & Extension Data One-Click Sync (Zero Login State)
                self.render_chrome_ext_sync_card(ctx, ui);
            });
    }

    fn render_chrome_ext_sync_card(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        card_frame(ui, |ui| {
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
                        pill_badge(
                            ui,
                            &format!("已注册自动安装 {ext_reg_cnt} 个"),
                            egui::Color32::from_rgb(20, 83, 45),
                            egui::Color32::from_rgb(134, 239, 172),
                        );
                    }

                    let all_webstore_ids: Vec<String> = self
                        .chrome_extensions
                        .iter()
                        .filter(|e| e.is_web_store())
                        .map(|e| e.id.clone())
                        .collect();
                    if styled_btn_enabled(ui, "全选", BG_BTN_SUBTLE, !all_webstore_ids.is_empty())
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
                    if styled_btn_enabled(
                        ui,
                        "全选(排除ChatGPT)",
                        BG_BTN_SUBTLE,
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
                    if styled_btn_enabled(
                        ui,
                        "清空勾选",
                        BG_BTN_SUBTLE,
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

            sub_panel(ui, |ui| {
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
                                            pill_badge(
                                                ui,
                                                "已注册外部扩展",
                                                egui::Color32::from_rgb(20, 83, 45),
                                                egui::Color32::from_rgb(134, 239, 172),
                                            );
                                        }
                                        if ext.has_local_settings {
                                            pill_badge(
                                                ui,
                                                "Local",
                                                egui::Color32::from_rgb(30, 58, 138),
                                                egui::Color32::from_rgb(191, 219, 254),
                                            );
                                        }
                                        if ext.has_sync_settings {
                                            pill_badge(
                                                ui,
                                                "Sync",
                                                egui::Color32::from_rgb(49, 46, 129),
                                                egui::Color32::from_rgb(199, 210, 254),
                                            );
                                        }
                                        if ext.has_indexed_db {
                                            pill_badge(
                                                ui,
                                                "IndexedDB",
                                                egui::Color32::from_rgb(19, 78, 74),
                                                egui::Color32::from_rgb(153, 246, 228),
                                            );
                                        }
                                        if !ext.has_any_data() {
                                            pill_badge(ui, "无本地数据", BG_ELEVATED, TEXT_MUTED);
                                        }
                                        if !ext.is_web_store() {
                                            pill_badge(
                                                ui,
                                                "非商店扩展(仅同步数据)",
                                                egui::Color32::from_rgb(92, 45, 18),
                                                egui::Color32::from_rgb(253, 186, 116),
                                            );
                                        }
                                        if may_have_ext_session {
                                            pill_badge(
                                                ui,
                                                "可能含扩展内会话",
                                                egui::Color32::from_rgb(113, 63, 18),
                                                egui::Color32::from_rgb(253, 224, 71),
                                            );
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
                    if styled_btn_enabled(
                        ui,
                        &format!(
                            "一键同步所选扩展与数据 ({selected_ext_count} 个 · 需先关闭 Chrome)"
                        ),
                        ACCENT_BLUE,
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

    fn ui_tab_settings(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("settings_tab_scroll")
            .show(ui, |ui| {
                // Card 1: Network Relay & Runtime Options (decluttered from Workbench!)
                card_frame(ui, |ui| {
                    section_title(
                        ui,
                        "网络中继与运行选项",
                        "全局生效：控制本地统一代理中继接入、Antigravity 主题 CDP 守护与 GUI 安装目录只读保护",
                    );
                    ui.add_space(8.0);
                    sub_panel(ui, |ui| {
                        ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                let mut relay_enabled = self.cfg.enable_local_relay;
                                ui.checkbox(&mut relay_enabled, "自动接入本地统一中继")
                                    .on_hover_text(
                                        "在线时注入沙盒独立代理（不影响宿主机），离线自动回退宿主机系统代理/默认网络",
                                    );
                                if relay_enabled != self.cfg.enable_local_relay {
                                    self.mutate_and_save_cfg(
                                        ctx,
                                        |c| c.enable_local_relay = relay_enabled,
                                        format!(
                                            "已{}本地统一中继自动接入。",
                                            if relay_enabled { "开启" } else { "关闭" }
                                        ),
                                        None,
                                    );
                                }
                                if self.cfg.enable_local_relay {
                                    ui.label(
                                        egui::RichText::new("端口:")
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                    );
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut self.relay_port_buf)
                                            .desired_width(64.0),
                                    );
                                    let enter_pressed = resp.has_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                    if resp.lost_focus() || enter_pressed {
                                        if let Ok(port) = self.relay_port_buf.trim().parse::<u16>()
                                        {
                                            if port > 0 && port != self.cfg.local_relay_port {
                                                self.mutate_and_save_cfg(
                                                    ctx,
                                                    |c| c.local_relay_port = port,
                                                    format!("已更新本地统一中继端口为 {port}。"),
                                                    Some(false),
                                                );
                                            }
                                        }
                                        self.relay_port_buf =
                                            self.cfg.local_relay_port.to_string();
                                    }
                                    if self.relay_online {
                                        pill_badge(
                                            ui,
                                            &format!("中继在线 :{}", self.cfg.local_relay_port),
                                            egui::Color32::from_rgb(20, 83, 45),
                                            egui::Color32::from_rgb(134, 239, 172),
                                        );
                                    } else {
                                        pill_badge(
                                            ui,
                                            "离线（自动回退宿主机代理）",
                                            BG_ELEVATED,
                                            TEXT_MUTED,
                                        );
                                    }
                                }
                            });

                            ui.add_space(6.0);
                            if self.cfg.is_agent_enabled("antigravity") {
                                let mut cdp_enabled = self.cfg.enable_cdp_theme_daemon;
                                ui.checkbox(
                                    &mut cdp_enabled,
                                    "启动 Antigravity 时加载主题/汉化 CDP 守护 (--remote-debugging-port=0)",
                                )
                                .on_hover_text(
                                    "开启时向 Antigravity Agent 传入 --remote-debugging-port=0 并拉起主题守护进程（本机无鉴权，按需开启）",
                                );
                                if cdp_enabled != self.cfg.enable_cdp_theme_daemon {
                                    self.mutate_and_save_cfg(
                                        ctx,
                                        |c| c.enable_cdp_theme_daemon = cdp_enabled,
                                        format!(
                                            "已{} Antigravity 主题/汉化 CDP 开关。",
                                            if cdp_enabled { "开启" } else { "关闭" }
                                        ),
                                        None,
                                    );
                                }
                                ui.add_space(4.0);
                            }

                            let mut protect = self.cfg.protect_install_dirs;
                            ui.checkbox(
                                &mut protect,
                                "保护已启用 GUI 工具的安装目录为只读 (ReadFilePath · 防止沙盒内自动更新生成私有副本，不影响 Node/CLI)",
                            );
                            if protect != self.cfg.protect_install_dirs {
                                self.path_protect_install_dirs = protect;
                                self.mutate_and_save_cfg(
                                    ctx,
                                    |c| c.protect_install_dirs = protect,
                                    format!(
                                        "已{} GUI 安装目录只读保护（请点击右上角「一键同步托管配置」生效）。",
                                        if protect { "开启" } else { "关闭" }
                                    ),
                                    Some(false),
                                );
                            }
                        });
                    });
                });

                ui.add_space(10.0);

                // Card 2: Built-in AI Agent Presets
                card_frame(ui, |ui| {
                    section_title(
                        ui,
                        "主流 AI Agent 适配预设",
                        "勾选需要管理的工具后点右上角「一键同步托管配置」，同一沙盒可同时运行多个已启用工具并自动隔离各自凭据",
                    );
                });

                ui.add_space(8.0);

                for preset in BUILTIN_PRESETS {
                    let is_enabled = self.cfg.is_agent_enabled(preset.id);
                    egui::Frame::NONE
                        .fill(BG_SURFACE)
                        .stroke(egui::Stroke::new(
                            1.0,
                            if is_enabled {
                                egui::Color32::from_rgb(30, 84, 65)
                            } else {
                                BORDER_SUBTLE
                            },
                        ))
                        .corner_radius(10.0)
                        .inner_margin(14.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                                let mut enabled = is_enabled;
                                ui.horizontal(|ui| {
                                    let resp = ui.checkbox(
                                        &mut enabled,
                                        egui::RichText::new(preset.name)
                                            .size(14.5)
                                            .strong()
                                            .color(egui::Color32::WHITE),
                                    );
                                    if resp.changed() {
                                        if !enabled && self.cfg.enabled_agents.len() <= 1 {
                                            self.status_text =
                                                "至少保留启用 1 个 Agent 预设。".to_string();
                                        } else {
                                            self.mutate_and_save_cfg(
                                                ctx,
                                                |c| c.set_agent_enabled(preset.id, enabled),
                                                format!(
                                                    "已{} [{}]，请点击右上角「一键同步托管配置」应用规则。",
                                                    if enabled { "启用" } else { "停用" },
                                                    preset.name
                                                ),
                                                Some(false),
                                            );
                                        }
                                    }
                                    if enabled {
                                        pill_badge(
                                            ui,
                                            "已启用",
                                            egui::Color32::from_rgb(20, 83, 45),
                                            egui::Color32::from_rgb(134, 239, 172),
                                        );
                                    } else {
                                        pill_badge(ui, "未启用", BG_ELEVATED, TEXT_MUTED);
                                    }

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if let Some(host_acc) =
                                                self.host_accounts.get(preset.id)
                                            {
                                                pill_badge(
                                                    ui,
                                                    &format!("宿主机: {host_acc}"),
                                                    BG_ELEVATED,
                                                    egui::Color32::from_rgb(147, 197, 253),
                                                );
                                            }
                                        },
                                    );
                                });

                                ui.add_space(3.0);
                                ui.label(
                                    egui::RichText::new(preset.summary)
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                );
                                ui.add_space(8.0);

                                for target in preset.targets {
                                    let resolved = self
                                        .resolved_target_exes
                                        .get(target.id)
                                        .and_then(|opt| opt.clone());
                                    let has_custom = self
                                        .cfg
                                        .custom_tool_paths
                                        .get(target.id)
                                        .is_some_and(|v| !v.trim().is_empty());

                                    sub_panel(ui, |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(
                                                egui::RichText::new(target.label)
                                                    .size(12.5)
                                                    .strong()
                                                    .color(TEXT_PRIMARY),
                                            );
                                            match resolved {
                                                Some(_) => {
                                                    pill_badge(
                                                        ui,
                                                        if has_custom {
                                                            "自定义路径"
                                                        } else {
                                                            "已自动检测"
                                                        },
                                                        egui::Color32::from_rgb(20, 83, 45),
                                                        egui::Color32::from_rgb(134, 239, 172),
                                                    );
                                                }
                                                None => {
                                                    pill_badge(
                                                        ui,
                                                        "未检测到",
                                                        egui::Color32::from_rgb(120, 53, 15),
                                                        egui::Color32::from_rgb(253, 230, 138),
                                                    );
                                                }
                                            }
                                            if ui.small_button("指定路径...").clicked() {
                                                let mut dlg = rfd::FileDialog::new()
                                                    .set_title(format!(
                                                        "选择 {} 可执行文件",
                                                        target.label
                                                    ));
                                                dlg = match target.kind {
                                                    TargetKind::ElectronGui { .. } => {
                                                        dlg.add_filter("Executable", &["exe"])
                                                    }
                                                    TargetKind::TerminalCli => dlg
                                                        .add_filter(
                                                            "CLI Executable",
                                                            &["exe", "cmd", "bat"],
                                                        ),
                                                };
                                                if let Some(p) = dlg.pick_file() {
                                                    let path_str =
                                                        p.to_string_lossy().into_owned();
                                                    let tid = target.id.to_string();
                                                    let ok = self.mutate_and_save_cfg(
                                                        ctx,
                                                        |c| {
                                                            c.custom_tool_paths.insert(
                                                                tid.clone(),
                                                                path_str.clone(),
                                                            );
                                                            if tid == "ag_ide" {
                                                                c.ide_exe = path_str.clone();
                                                            } else if tid == "ag_agent" {
                                                                c.agent_candidates.retain(|x| {
                                                                    !x.eq_ignore_ascii_case(
                                                                        &path_str,
                                                                    )
                                                                });
                                                                c.agent_candidates
                                                                    .insert(0, path_str.clone());
                                                            }
                                                        },
                                                        format!(
                                                            "已设置 {} 路径为 {}",
                                                            target.label, path_str
                                                        ),
                                                        Some(false),
                                                    );
                                                    if ok {
                                                        self.resolved_target_exes =
                                                            collect_resolved_target_exes(&self.cfg);
                                                    }
                                                }
                                            }
                                            if has_custom
                                                && ui
                                                    .small_button("恢复自动探测")
                                                    .on_hover_text(
                                                        "清除自定义路径覆盖并重新自动探测",
                                                    )
                                                    .clicked()
                                            {
                                                let tid = target.id.to_string();
                                                let ok = self.mutate_and_save_cfg(
                                                    ctx,
                                                    |c| {
                                                        c.custom_tool_paths.remove(&tid);
                                                    },
                                                    format!(
                                                        "已恢复 {} 为自动探测路径。",
                                                        target.label
                                                    ),
                                                    Some(false),
                                                );
                                                if ok {
                                                    self.resolved_target_exes =
                                                        collect_resolved_target_exes(&self.cfg);
                                                }
                                            }
                                        });
                                        if let Some(ref p) = resolved {
                                            ui.label(
                                                egui::RichText::new(p.display().to_string())
                                                    .size(11.5)
                                                    .color(TEXT_MUTED),
                                            );
                                        }
                                    });
                                    if target.id == "gpt_desktop" {
                                        ui.label(
                                            egui::RichText::new("  提示：桌面端与 CLI 在同一沙盒内共用该沙盒选定的 Codex 认证。若商店版 MSIX 受 AppContainer 限制无法直接沙箱拉起，可指定解包版 ChatGPT.exe，或搭配 Codex CLI 使用。")
                                                .size(11.0)
                                                .color(TEXT_MUTED),
                                        );
                                    }
                                    ui.add_space(4.0);
                                }
                            });
                        });
                    ui.add_space(8.0);
                }

                ui.add_space(4.0);

                // Card 3: Core System Paths & Host Browser/Protocol Helpers
                card_frame(ui, |ui| {
                    section_title(
                        ui,
                        "基础路径与宿主机辅助 (保存到 config.json)",
                        "Sandboxie-Plus 目录、兜底沙盒根目录、Chrome 路径与宿主机协议辅助操作",
                    );
                    ui.add_space(10.0);

                    ui.add_enabled_ui(!self.is_busy, |ui| {
                        egui::Grid::new("paths_grid")
                            .num_columns(3)
                            .spacing([10.0, 8.0])
                            .show(ui, |ui| {
                                ui.label("Sandboxie-Plus 目录:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.path_sbie_dir)
                                        .desired_width(500.0),
                                );
                                if styled_btn(ui, "浏览...", egui::Color32::from_rgb(38, 43, 54))
                                    .clicked()
                                {
                                    if let Some(p) = rfd::FileDialog::new()
                                        .set_title("选择 Sandboxie-Plus 安装目录")
                                        .pick_folder()
                                    {
                                        self.path_sbie_dir =
                                            sandboxie::normalize_windows_dir_path(
                                                &p.to_string_lossy(),
                                            );
                                    }
                                }
                                ui.end_row();

                                ui.label("兜底沙盒根目录:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.path_root_dir)
                                        .desired_width(500.0),
                                )
                                .on_hover_text(
                                    "优先自动解析 Sandboxie.ini 中的 FileRootPath，解析不到时使用此兜底路径",
                                );
                                if styled_btn(ui, "浏览...", egui::Color32::from_rgb(38, 43, 54))
                                    .clicked()
                                {
                                    if let Some(p) = rfd::FileDialog::new()
                                        .set_title("选择沙盒数据兜底根目录")
                                        .pick_folder()
                                    {
                                        self.path_root_dir =
                                            sandboxie::normalize_windows_dir_path(
                                                &p.to_string_lossy(),
                                            );
                                    }
                                }
                                ui.end_row();

                                ui.label("Chrome 路径:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.path_chrome_exe)
                                        .desired_width(500.0),
                                );
                                if styled_btn(ui, "浏览...", egui::Color32::from_rgb(38, 43, 54))
                                    .clicked()
                                {
                                    if let Some(p) = rfd::FileDialog::new()
                                        .set_title("选择 chrome.exe")
                                        .add_filter("Executable", &["exe"])
                                        .pick_file()
                                    {
                                        self.path_chrome_exe = p.to_string_lossy().into_owned();
                                    }
                                }
                                ui.end_row();
                            });
                    });

                    ui.add_space(12.0);
                    ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if styled_btn(ui, "保存路径与只读保护设置", ACCENT_BLUE).clicked() {
                                let sbie_dir =
                                    sandboxie::normalize_windows_dir_path(&self.path_sbie_dir);
                                let root_dir =
                                    sandboxie::normalize_windows_dir_path(&self.path_root_dir);
                                if self.pending_vault_codex_login.is_some()
                                    && (!sbie_dir.eq_ignore_ascii_case(&self.cfg.sandboxie_dir)
                                        || !root_dir.eq_ignore_ascii_case(&self.cfg.sandbox_root_dir))
                                {
                                    self.status_text = "Codex 登录会话进行期间禁止修改 Sandboxie 或沙盒根目录路径，请先完成或取消登录。".to_string();
                                    return;
                                }
                                let chrome_exe = self.path_chrome_exe.trim().to_string();
                                let protect = self.path_protect_install_dirs;
                                let ok = self.mutate_and_save_cfg(
                                    ctx,
                                    |c| {
                                        c.sandboxie_dir = sbie_dir;
                                        c.sandbox_root_dir = root_dir;
                                        c.chrome_exe = chrome_exe;
                                        c.protect_install_dirs = protect;
                                    },
                                    "路径与运行保护设置已保存到 config.json（若改动了只读保护，请再点一次「一键同步托管配置」）。"
                                        .to_string(),
                                    Some(true),
                                );
                                if ok {
                                    self.resolved_target_exes =
                                        collect_resolved_target_exes(&self.cfg);
                                }
                            }

                            ui.add_space(8.0);
                            if styled_btn_enabled(
                                ui,
                                "修复宿主机链接用 Chrome 打开 (HKCU)",
                                BG_BTN_SUBTLE,
                                !self.in_sandbox,
                            )
                            .on_hover_text(
                                "写入当前登录用户的 HKCU\\Software\\Classes\\http(s)\\shell\\open\\command。\n默认同步绝不自动改写宿主机注册表，仅在你手动点击并确认后执行。",
                            )
                            .on_disabled_hover_text("当前 AgentBox 运行在沙盒内，请从宿主机运行后再修改。")
                            .clicked()
                            {
                                self.modal = ModalState::ConfirmFixChromeRegistry;
                            }

                            let proto_label = if self.antigravity_protocol_blocked {
                                "恢复宿主机 antigravity:// 协议 (已屏蔽)"
                            } else {
                                "屏蔽宿主机 antigravity:// 自动唤起"
                            };
                            let proto_fill = if self.antigravity_protocol_blocked {
                                ACCENT_GREEN
                            } else {
                                BG_BTN_SUBTLE
                            };
                            if styled_btn_enabled(ui, proto_label, proto_fill, !self.in_sandbox)
                                .on_hover_text("防止宿主机 Chrome 在 OAuth 登录完成后通过 antigravity://oauth-success/ 自动在沙盒外唤起宿主机反重力。\n开启前会备份原 HKCU 命令，可随时一键恢复；默认同步绝不自动改写宿主机。")
                                .on_disabled_hover_text("当前 AgentBox 运行在沙盒内，请从宿主机运行后再修改。")
                                .clicked()
                            {
                                self.modal = ModalState::ConfirmToggleAntigravityProtocol {
                                    currently_blocked: self.antigravity_protocol_blocked,
                                };
                            }
                        });
                    });
                });
            });
    }

    fn ui_tab_manage(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("manage_tab_scroll")
            .show(ui, |ui| {
                // Card 1: Edit Existing Sandbox (Identity bindings now live in Workbench & Auth Center!)
                card_frame(ui, |ui| {
                    section_title(
                        ui,
                        "修改已有托管沙盒",
                        "修改名称（自动停止进程并同步迁移目录，失败自动回滚）、调整边框颜色、移出托管或删除沙盒；Chrome / Codex 身份组合请在「工作台」或「账号与认证」热切换",
                    );
                    ui.add_space(8.0);

                    ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("选择沙盒:");
                            let prev_target = self.edit_target_box.clone();
                            egui::ComboBox::from_id_salt("edit_box_combo")
                                .width(160.0)
                                .selected_text(if self.edit_target_box.is_empty() {
                                    "(无)"
                                } else {
                                    &self.edit_target_box
                                })
                                .show_ui(ui, |ui| {
                                    let names: Vec<String> =
                                        self.sandboxes.iter().map(|s| s.name.clone()).collect();
                                    for n in names {
                                        let label = if self.login_occupies(&n) {
                                            format!("{n} · 登录占用中")
                                        } else {
                                            n.clone()
                                        };
                                        ui.selectable_value(
                                            &mut self.edit_target_box,
                                            n,
                                            label,
                                        );
                                    }
                                });
                            if self.edit_target_box != prev_target {
                                let sel = self.edit_target_box.clone();
                                self.load_box_into_editor(&sel);
                            }
                            if self.login_occupies(&self.edit_target_box) {
                                ui.colored_label(ACCENT_RED, "登录占用中");
                                return;
                            }

                            ui.add_space(10.0);
                            ui.label("新名称:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.edit_new_name)
                                    .desired_width(150.0),
                            );

                            ui.add_space(10.0);
                            ui.label("边框颜色:");
                            let preview_col = parse_hex_color32(&self.edit_color_hex);
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(20.0, 20.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(rect, 4.0, preview_col);

                            egui::ComboBox::from_id_salt("edit_color_combo")
                                .width(120.0)
                                .selected_text(color_label(&self.edit_color_hex))
                                .show_ui(ui, |ui| {
                                    for (hex, label) in COLOR_PRESETS {
                                        let text = format!("{hex} {label}");
                                        if ui
                                            .selectable_label(
                                                self.edit_color_hex.eq_ignore_ascii_case(hex),
                                                text,
                                            )
                                            .clicked()
                                        {
                                            self.edit_color_hex = (*hex).to_string();
                                        }
                                    }
                                });
                            ui.add(
                                egui::TextEdit::singleline(&mut self.edit_color_hex)
                                    .desired_width(74.0),
                            );
                        });

                        if self.login_occupies(&self.edit_target_box) {
                            return;
                        }
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if styled_btn(ui, "保存修改并同步", ACCENT_BLUE).clicked() {
                                let target = self.edit_target_box.clone();
                                let new_n = self.edit_new_name.trim().to_string();
                                let hex = self.edit_color_hex.trim().to_string();
                                if target.is_empty() {
                                    return;
                                }
                                if let Err(msg) = sandboxie::validate_box_name_for_manage(&new_n) {
                                    self.modal = ModalState::Alert {
                                        title: "名称格式提示".to_string(),
                                        message: msg,
                                    };
                                } else if !sandboxie::is_valid_hex_color(&hex) {
                                    self.modal = ModalState::Alert {
                                        title: "颜色格式提示".to_string(),
                                        message: "颜色格式应为 6 位 Hex 码，例如 #00cc66。"
                                            .to_string(),
                                    };
                                } else {
                                    self.run_privileged_action(
                                        ctx,
                                        PrivilegedActionReq {
                                            action: "edit-box",
                                            box_name: Some(&target),
                                            new_name: Some(&new_n),
                                            border_color: Some(&hex),
                                            delete_files: false,
                                            close_running: false,
                                        },
                                    );
                                }
                            }

                            if styled_btn(ui, "打开沙盒目录", BG_BTN_SUBTLE).clicked() {
                                if !self.edit_target_box.is_empty() {
                                    let dir = sandboxie::resolve_box_data_dir_best_effort(
                                        &self.cfg,
                                        &self.edit_target_box,
                                    );
                                    if dir.exists() {
                                        let _ = Command::new("explorer.exe").arg(&dir).spawn();
                                    } else {
                                        self.status_text = format!(
                                            "目录尚不存在（首次启动沙盒后自动创建）：{}",
                                            dir.display()
                                        );
                                    }
                                }
                            }

                            if styled_btn(ui, "移出托管名单", BG_BTN_SUBTLE)
                                .on_hover_text("不再由 AgentBox 同步或清理，但不删除 Sandboxie.ini 中的沙盒")
                                .clicked()
                            {
                                let target = self.edit_target_box.clone();
                                if !target.is_empty()
                                    && self.mutate_and_save_cfg(
                                        ctx,
                                        |c| c.remove_managed_box(&target),
                                        format!(
                                            "已将 [{target}] 移出托管白名单（沙盒本身已保留）。"
                                        ),
                                        Some(true),
                                    )
                                {
                                    self.edit_target_box.clear();
                                }
                            }

                            if styled_btn(ui, "删除此沙盒", ACCENT_RED).clicked() {
                                if !self.edit_target_box.is_empty() {
                                    self.modal = ModalState::ConfirmDeleteBox {
                                        target: self.edit_target_box.clone(),
                                    };
                                }
                            }
                        });
                    });
                });

                ui.add_space(10.0);

                // Card 2: Create New Sandbox & Adopt Unmanaged Sandboxes
                card_frame(ui, |ui| {
                    section_title(
                        ui,
                        "新建托管账号沙盒 & 纳管未托管沙盒",
                        "新建后自动加入托管白名单并继承全部已启用 Agent 预设的隔离与共享规则",
                    );
                    ui.add_space(8.0);
                    ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("沙盒名称(2-32位字母/数字/下划线):");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.create_box_name)
                                    .hint_text("如 work_box2")
                                    .desired_width(160.0),
                            );
                            ui.add_space(8.0);
                            ui.label("边框颜色:");
                            let create_col = parse_hex_color32(&self.create_box_color);
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(20.0, 20.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(rect, 4.0, create_col);
                            egui::ComboBox::from_id_salt("create_color_combo")
                                .width(125.0)
                                .selected_text(color_label(&self.create_box_color))
                                .show_ui(ui, |ui| {
                                    for (hex, label) in COLOR_PRESETS {
                                        let text = format!("{hex} {label}");
                                        if ui
                                            .selectable_label(
                                                self.create_box_color.eq_ignore_ascii_case(hex),
                                                text,
                                            )
                                            .clicked()
                                        {
                                            self.create_box_color = (*hex).to_string();
                                        }
                                    }
                                });
                            ui.add_space(8.0);
                            if styled_btn(ui, "+ 创建并同步", ACCENT_GREEN).clicked() {
                                let name = self.create_box_name.trim().to_string();
                                if let Err(msg) = sandboxie::validate_box_name_for_manage(&name) {
                                    self.modal = ModalState::Alert {
                                        title: "名称格式提示".to_string(),
                                        message: msg,
                                    };
                                } else {
                                    let col = self.create_box_color.clone();
                                    self.run_privileged_action(
                                        ctx,
                                        PrivilegedActionReq {
                                            action: "create-box",
                                            box_name: Some(&name),
                                            new_name: None,
                                            border_color: Some(&col),
                                            delete_files: false,
                                            close_running: false,
                                        },
                                    );
                                }
                            }
                        });
                    });

                    if !self.unmanaged_boxes.is_empty() {
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new("Sandboxie.ini 中未纳管的其他沙盒（默认逐字保留不触碰，如需纳管可点下方加入）：")
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(4.0);
                        let unmanaged_clone = self.unmanaged_boxes.clone();
                        ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                for ub in unmanaged_clone {
                                    if ui.button(format!("+ 纳入管理: {ub}")).clicked() {
                                        self.mutate_and_save_cfg(
                                            ctx,
                                            |c| c.add_managed_box(&ub),
                                            format!(
                                                "已将 [{ub}] 加入托管名单，请点右上角「一键同步托管配置」为其应用规则。"
                                            ),
                                            Some(true),
                                        );
                                    }
                                }
                            });
                        });
                    }
                });

                ui.add_space(10.0);

                // Card 3: Shared Project Directories (with unsafe legacy rule warning + 1-click clean)
                card_frame(ui, |ui| {
                    section_title(
                        ui,
                        "共享的代码 / 项目根目录 (OpenFilePath)",
                        "改动后请点击右上角「一键同步托管配置」下发到所有托管沙盒",
                    );
                    ui.add_space(8.0);

                    let unsafe_dirs: Vec<String> = self
                        .cfg
                        .project_dirs
                        .iter()
                        .filter(|d| !sandboxie::is_safe_user_dir_for_ini_rule(d, &self.cfg, true))
                        .cloned()
                        .collect();

                    if !unsafe_dirs.is_empty() {
                        warning_banner(
                            ui,
                            egui::Color32::from_rgb(113, 63, 18),
                            egui::Color32::from_rgb(245, 158, 11),
                            egui::Color32::from_rgb(254, 243, 199),
                            &format!(
                                "检测到不安全的遗留共享目录 [{}]（例如整个用户主目录，会破坏账号隔离）。建议点下方「清理不安全目录」并执行一次同步。",
                                unsafe_dirs.join(", ")
                            ),
                        );
                        ui.add_space(6.0);
                    }

                    sub_panel(ui, |ui| {
                        ui.set_min_height(84.0);
                        if self.cfg.project_dirs.is_empty() {
                            ui.label(
                                egui::RichText::new("(暂无共享代码目录，点击下方「+ 添加代码目录」)")
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                            );
                        }
                        for (idx, dir) in self.cfg.project_dirs.iter().enumerate() {
                            let sel = self.selected_proj_dir == Some(idx);
                            let is_safe =
                                sandboxie::is_safe_user_dir_for_ini_rule(dir, &self.cfg, true);
                            ui.horizontal(|ui| {
                                if ui.selectable_label(sel, dir).clicked() {
                                    self.selected_proj_dir = Some(idx);
                                }
                                if !is_safe {
                                    pill_badge(
                                        ui,
                                        "不安全规则 · 建议移除",
                                        egui::Color32::from_rgb(120, 53, 15),
                                        egui::Color32::from_rgb(253, 230, 138),
                                    );
                                }
                            });
                        }
                    });

                    ui.add_space(8.0);
                    ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if styled_btn(ui, "+ 添加代码目录", BG_BTN_SUBTLE).clicked() {
                                if let Some(folder) = rfd::FileDialog::new()
                                    .set_title("选择要与托管沙盒共享的代码/项目根目录")
                                    .pick_folder()
                                {
                                    let chosen = sandboxie::normalize_windows_dir_path(
                                        &folder.to_string_lossy(),
                                    );
                                    if !sandboxie::is_safe_user_dir_for_ini_rule(
                                        &chosen, &self.cfg, true,
                                    ) {
                                        self.modal = ModalState::Alert {
                                            title: "目录安全拦截".to_string(),
                                            message: format!(
                                                "拒绝将 [{chosen}] 加入共享代码目录：不能包含通配符/控制字符，且不能共享整个用户主目录、系统目录或 Sandboxie 目录。"
                                            ),
                                        };
                                    } else if !self
                                        .cfg
                                        .project_dirs
                                        .iter()
                                        .any(|d| d.eq_ignore_ascii_case(&chosen))
                                    {
                                        self.mutate_and_save_cfg(
                                            ctx,
                                            |c| {
                                                c.project_dirs.push(chosen.clone());
                                                c.removed_project_dirs
                                                    .retain(|d| !d.eq_ignore_ascii_case(&chosen));
                                            },
                                            format!(
                                                "已添加目录 [{chosen}]，请点击右上角「一键同步托管配置」使其生效。"
                                            ),
                                            Some(false),
                                        );
                                    }
                                }
                            }

                            if styled_btn(ui, "移除选中目录", BG_BTN_SUBTLE).clicked() {
                                if let Some(idx) = self.selected_proj_dir {
                                    if idx < self.cfg.project_dirs.len() {
                                        let removed = self.cfg.project_dirs[idx].clone();
                                        let ok = self.mutate_and_save_cfg(
                                            ctx,
                                            |c| {
                                                let rem = c.project_dirs.remove(idx);
                                                if !c
                                                    .removed_project_dirs
                                                    .iter()
                                                    .any(|d| d.eq_ignore_ascii_case(&rem))
                                                {
                                                    c.removed_project_dirs.push(rem);
                                                }
                                            },
                                            format!(
                                                "已标记移除 [{removed}]，请点击右上角「一键同步托管配置」从所有托管沙盒中清理。"
                                            ),
                                            Some(false),
                                        );
                                        if ok {
                                            self.selected_proj_dir = None;
                                        }
                                    }
                                }
                            }

                            if !unsafe_dirs.is_empty()
                                && styled_btn(ui, "一键清理不安全目录", ACCENT_AMBER).clicked()
                            {
                                let count = unsafe_dirs.len();
                                let ok = self.mutate_and_save_cfg(
                                    ctx,
                                    |c| {
                                        let cfg_snapshot = c.clone();
                                        let mut kept = Vec::new();
                                        for d in c.project_dirs.drain(..) {
                                            if sandboxie::is_safe_user_dir_for_ini_rule(
                                                &d,
                                                &cfg_snapshot,
                                                true,
                                            ) {
                                                kept.push(d);
                                            } else if !c
                                                .removed_project_dirs
                                                .iter()
                                                .any(|x| x.eq_ignore_ascii_case(&d))
                                            {
                                                c.removed_project_dirs.push(d);
                                            }
                                        }
                                        c.project_dirs = kept;
                                    },
                                    format!(
                                        "已移出 {count} 项不安全共享目录，请点击右上角「一键同步托管配置」从 Sandboxie.ini 彻底清除。"
                                    ),
                                    Some(false),
                                );
                                if ok {
                                    self.selected_proj_dir = None;
                                }
                            }
                        });
                    });
                });

                ui.add_space(10.0);

                // Card 4: Conflict DLL & Vault ClosedFilePath Rules (unified under 沙盒与规则!)
                card_frame(ui, |ui| {
                    section_title(
                        ui,
                        "沙盒屏蔽目录 (ClosedFilePath)",
                        "阻断冲突钩子 DLL（如 MacType）；AgentBox 亦自动将 Codex 认证档案库加入只读屏蔽，改动后请同步托管配置",
                    );
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        pill_badge(
                            ui,
                            "内置自动保护",
                            egui::Color32::from_rgb(20, 83, 45),
                            egui::Color32::from_rgb(134, 239, 172),
                        );
                        ui.label(
                            egui::RichText::new(sandboxie::CODEX_AUTH_VAULT_CLOSED_RULE)
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    });
                    ui.add_space(6.0);
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgb(17, 19, 24))
                        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 48, 60)))
                        .corner_radius(6.0)
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            ui.set_min_height(64.0);
                            ui.set_width(ui.available_width());
                            if self.cfg.conflict_dll_dirs.is_empty() {
                                ui.label(
                                    egui::RichText::new("(无)")
                                        .color(egui::Color32::from_rgb(107, 114, 128)),
                                );
                            }
                            for (idx, dir) in self.cfg.conflict_dll_dirs.iter().enumerate() {
                                let sel = self.selected_conflict_dir == Some(idx);
                                if ui.selectable_label(sel, dir).clicked() {
                                    self.selected_conflict_dir = Some(idx);
                                }
                            }
                        });
                    ui.add_space(8.0);
                    ui.add_enabled_ui(!self.is_config_locked(), |ui| {
                        ui.horizontal(|ui| {
                            if styled_btn(ui, "+ 添加冲突目录", BG_BTN_SUBTLE).clicked() {
                                if let Some(folder) = rfd::FileDialog::new()
                                    .set_title("选择要在沙盒内屏蔽的冲突 DLL 目录（例如 MacType）")
                                    .pick_folder()
                                {
                                    let chosen = sandboxie::normalize_windows_dir_path(
                                        &folder.to_string_lossy(),
                                    );
                                    if !sandboxie::is_safe_user_dir_for_ini_rule(
                                        &chosen, &self.cfg, false,
                                    ) {
                                        self.modal = ModalState::Alert {
                                            title: "目录格式提示".to_string(),
                                            message: format!(
                                                "目录 [{chosen}] 包含非法控制字符或通配符，已拒绝添加。"
                                            ),
                                        };
                                    } else if !self
                                        .cfg
                                        .conflict_dll_dirs
                                        .iter()
                                        .any(|d| d.eq_ignore_ascii_case(&chosen))
                                    {
                                        self.mutate_and_save_cfg(
                                            ctx,
                                            |c| {
                                                c.conflict_dll_dirs.push(chosen.clone());
                                                c.removed_conflict_dll_dirs
                                                    .retain(|d| !d.eq_ignore_ascii_case(&chosen));
                                            },
                                            format!(
                                                "已添加冲突屏蔽目录 [{chosen}]，请点击「一键同步托管配置」生效。"
                                            ),
                                            Some(false),
                                        );
                                    }
                                }
                            }
                            if styled_btn(ui, "移除选中目录", BG_BTN_SUBTLE).clicked() {
                                if let Some(idx) = self.selected_conflict_dir {
                                    if idx < self.cfg.conflict_dll_dirs.len() {
                                        let removed = self.cfg.conflict_dll_dirs[idx].clone();
                                        let ok = self.mutate_and_save_cfg(
                                            ctx,
                                            |c| {
                                                let rem = c.conflict_dll_dirs.remove(idx);
                                                if !c
                                                    .removed_conflict_dll_dirs
                                                    .iter()
                                                    .any(|d| d.eq_ignore_ascii_case(&rem))
                                                {
                                                    c.removed_conflict_dll_dirs.push(rem);
                                                }
                                            },
                                            format!(
                                                "已标记移除冲突屏蔽目录 [{removed}]，请点击「一键同步托管配置」从托管沙盒中清理。"
                                            ),
                                            Some(false),
                                        );
                                        if ok {
                                            self.selected_conflict_dir = None;
                                        }
                                    }
                                }
                            }
                        });
                    });
                });
            });
    }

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
                            if styled_btn(
                                ui,
                                "自动关闭并彻底同步",
                                egui::Color32::from_rgb(5, 150, 105),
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
                            if styled_btn(
                                ui,
                                "仅同步配置(不关闭)",
                                BG_BTN_SUBTLE,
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
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54))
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
                            if styled_btn(
                                ui,
                                "删除并清空数据",
                                egui::Color32::from_rgb(153, 27, 27),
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
                            if styled_btn(
                                ui,
                                "仅删配置(保留数据)",
                                ACCENT_BLUE,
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
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54))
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
                            if styled_btn(
                                ui,
                                "打开 SandMan.exe",
                                egui::Color32::from_rgb(37, 99, 235),
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.launch_sandman();
                            }
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54))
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
                            if styled_btn_enabled(
                                ui,
                                "确认重置",
                                egui::Color32::from_rgb(153, 27, 27),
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
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54))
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
                            if styled_btn(
                                ui,
                                "确认写入",
                                egui::Color32::from_rgb(37, 99, 235),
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
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54))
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
                            if styled_btn(
                                ui,
                                "确认重置",
                                egui::Color32::from_rgb(180, 83, 9),
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.trigger_reset_box_auth(ctx, target);
                            }
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54))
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
                            if styled_btn(
                                ui,
                                "确认重置",
                                egui::Color32::from_rgb(180, 83, 9),
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.trigger_reset_box_gpt_auth(ctx, target);
                            }
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54))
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
                            if styled_btn(
                                ui,
                                "确认删除",
                                egui::Color32::from_rgb(153, 27, 27),
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.trigger_delete_codex_profile(ctx, profile_id);
                            }
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54))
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
                            let confirm_col = if currently_blocked {
                                egui::Color32::from_rgb(5, 150, 105)
                            } else {
                                egui::Color32::from_rgb(37, 99, 235)
                            };
                            if styled_btn(ui, confirm_label, confirm_col).clicked() {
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
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54))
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
                        if styled_btn(ui, "确定", egui::Color32::from_rgb(37, 99, 235)).clicked() {
                            self.modal = ModalState::None;
                        }
                    });
            }
        }
    }
}

fn warning_banner(
    ui: &mut egui::Ui,
    fill: egui::Color32,
    stroke: egui::Color32,
    text_col: egui::Color32,
    msg: &str,
) {
    egui::Frame::NONE
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, stroke))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new(msg).color(text_col).strong().size(12.0));
        });
}

fn card_frame(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(BG_SURFACE)
        .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(10.0)
        .inner_margin(14.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

fn sub_panel(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(BG_BASE)
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(35, 42, 56)))
        .corner_radius(7.0)
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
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

fn pill_badge(
    ui: &mut egui::Ui,
    text: &str,
    bg: egui::Color32,
    text_col: egui::Color32,
) {
    egui::Frame::NONE
        .fill(bg)
        .corner_radius(10.0)
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(11.0).strong().color(text_col));
        });
}

fn styled_btn(ui: &mut egui::Ui, label: &str, fill: egui::Color32) -> egui::Response {
    styled_btn_enabled(ui, label, fill, true)
}

fn styled_btn_enabled(
    ui: &mut egui::Ui,
    label: &str,
    active_fill: egui::Color32,
    enabled: bool,
) -> egui::Response {
    let (fill, text_col) = if enabled {
        (active_fill, egui::Color32::from_rgb(249, 250, 251))
    } else {
        (
            egui::Color32::from_rgb(41, 47, 58),
            egui::Color32::from_rgb(112, 120, 134),
        )
    };
    ui.add_enabled(
        enabled,
        egui::Button::new(egui::RichText::new(label).size(12.5).color(text_col))
            .fill(fill)
            .corner_radius(6.0)
            .min_size(egui::vec2(0.0, 29.0)),
    )
}

fn tab_btn_badge(
    ui: &mut egui::Ui,
    current: &mut ActiveTab,
    target: ActiveTab,
    label: &str,
    badge: Option<String>,
) {
    let active = *current == target;
    let fill = if active { ACCENT_BLUE } else { BG_SURFACE };
    let text_col = if active {
        egui::Color32::WHITE
    } else {
        TEXT_SECONDARY
    };
    let display = match badge {
        Some(b) => format!("{label}  [{b}]"),
        None => label.to_string(),
    };
    let btn = egui::Button::new(egui::RichText::new(display).size(12.5).color(text_col))
        .fill(fill)
        .stroke(egui::Stroke::new(
            1.0,
            if active {
                egui::Color32::from_rgb(96, 165, 250)
            } else {
                BORDER_SUBTLE
            },
        ))
        .corner_radius(7.0)
        .min_size(egui::vec2(0.0, 30.0));
    if ui.add(btn).clicked() {
        *current = target;
    }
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
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_SURFACE;
    visuals.panel_fill = BG_BASE;
    visuals.extreme_bg_color = BG_ELEVATED;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.bg_fill = BG_ELEVATED;
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(44, 53, 70);
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(51, 65, 85);
    visuals.selection.bg_fill = ACCENT_BLUE;
    ctx.set_visuals(visuals);
}

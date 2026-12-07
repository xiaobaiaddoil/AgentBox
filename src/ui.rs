use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::agents::{BUILTIN_PRESETS, TargetKind};
use crate::config::{AppConfig, ChromeProfileInfo};
use crate::sandboxie::{self, SandboxInfo, SandboxSnapshot};
use crate::winapi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Launch,
    Agents,
    ManageBoxes,
    Paths,
}

#[derive(Debug, Clone)]
enum ModalState {
    None,
    ConfirmCloseRunningSync { running_names: Vec<String> },
    ConfirmDeleteBox { target: String },
    ConfirmStartSbieSvc,
    ConfirmResetCorruptConfig,
    ConfirmFixChromeRegistry,
    Alert { title: String, message: String },
}

enum WorkerEvent {
    SnapshotReady {
        epoch: u64,
        cfg: AppConfig,
        snapshot: SandboxSnapshot,
        chrome_profiles: Vec<ChromeProfileInfo>,
        sync_path_fields: bool,
    },
    RunningPollReady {
        epoch: u64,
        states: HashMap<String, sandboxie::BoxRunningState>,
    },
    ActionFinished {
        status: String,
        alert: Option<(String, String)>,
        trigger_refresh: bool,
    },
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
    selected_box: Option<String>,
    pending_select_box: Option<String>,

    // Edit existing box state
    edit_target_box: String,
    edit_new_name: String,
    edit_color_hex: String,
    edit_chrome_profile: String,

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

    // Async worker & polling state
    tx: Sender<WorkerEvent>,
    rx: Receiver<WorkerEvent>,
    config_epoch: u64,
    is_busy: bool,
    busy_label: String,
    refresh_in_flight: bool,
    last_poll_at: Instant,

    status_text: String,
    modal: ModalState,
}

impl BoxManagerApp {
    pub fn new(cc: &eframe::CreationContext<'_>, cfg_path: PathBuf) -> Self {
        setup_chinese_fonts(&cc.egui_ctx);
        setup_dark_style(&cc.egui_ctx);

        let mut cfg = AppConfig::load(&cfg_path, None);
        if cfg.managed_boxes.is_none() && cfg.load_error.is_none() {
            if let Ok(lines) = sandboxie::read_ini_lines_auto(&cfg.ini_path()) {
                sandboxie::ensure_managed_boxes_migrated(&mut cfg, &cfg_path, &lines);
            }
        }

        let in_sandbox = winapi::is_in_sandbox();
        let is_admin = winapi::is_admin();
        let (tx, rx) = mpsc::channel();

        let initial_modal = if let Some(ref err) = cfg.load_error {
            ModalState::Alert {
                title: "配置文件损坏保护".to_string(),
                message: err.clone(),
            }
        } else {
            ModalState::None
        };

        let mut app = Self {
            path_sbie_dir: cfg.sandboxie_dir.clone(),
            path_root_dir: cfg.sandbox_root_dir.clone(),
            path_chrome_exe: cfg.chrome_exe.clone(),
            path_protect_install_dirs: cfg.protect_install_dirs,
            cfg,
            cfg_path,
            in_sandbox,
            is_admin,
            active_tab: ActiveTab::Launch,
            host_accounts: HashMap::new(),
            sandboxes: Vec::new(),
            unmanaged_boxes: Vec::new(),
            chrome_profiles: Vec::new(),
            selected_box: None,
            pending_select_box: None,
            edit_target_box: String::new(),
            edit_new_name: String::new(),
            edit_color_hex: "#00cc66".to_string(),
            edit_chrome_profile: String::new(),
            create_box_name: String::new(),
            create_box_color: "#00cc66".to_string(),
            selected_proj_dir: None,
            selected_conflict_dir: None,
            tx,
            rx,
            config_epoch: 0,
            is_busy: false,
            busy_label: String::new(),
            refresh_in_flight: false,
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

    fn spawn_refresh(&mut self, ctx: &egui::Context, sync_path_fields: bool) {
        if self.refresh_in_flight {
            return;
        }
        self.refresh_in_flight = true;
        self.last_poll_at = Instant::now();

        let epoch = self.config_epoch;
        let cfg_path = self.cfg_path.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let mut cfg = AppConfig::load(&cfg_path, None);
            if cfg.managed_boxes.is_none() && cfg.load_error.is_none() {
                if let Ok(lines) = sandboxie::read_ini_lines_auto(&cfg.ini_path()) {
                    sandboxie::ensure_managed_boxes_migrated(&mut cfg, &cfg_path, &lines);
                }
            }
            let snapshot = sandboxie::get_sandbox_snapshot(&cfg);
            let chrome_profiles = crate::config::list_chrome_profiles(&cfg.user_home);
            let _ = tx.send(WorkerEvent::SnapshotReady {
                epoch,
                cfg,
                snapshot,
                chrome_profiles,
                sync_path_fields,
            });
            ctx_clone.request_repaint();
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
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let mut states = HashMap::with_capacity(box_names.len());
            for bn in box_names {
                let st = sandboxie::get_box_running_state(&cfg, &bn);
                states.insert(bn, st);
            }
            let _ = tx.send(WorkerEvent::RunningPollReady { epoch, states });
            ctx_clone.request_repaint();
        });
    }

    fn apply_snapshot(
        &mut self,
        cfg: AppConfig,
        snapshot: SandboxSnapshot,
        chrome_profiles: Vec<ChromeProfileInfo>,
        sync_path_fields: bool,
    ) {
        self.cfg = cfg;
        self.host_accounts = snapshot.host_accounts;
        self.sandboxes = snapshot.managed;
        self.unmanaged_boxes = snapshot.unmanaged_names;
        self.chrome_profiles = chrome_profiles;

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
        }
    }

    fn load_box_into_editor(&mut self, name: &str) {
        if let Some(b) = self.sandboxes.iter().find(|s| s.name == name) {
            self.edit_target_box = b.name.clone();
            self.edit_new_name = b.name.clone();
            self.edit_color_hex = b.border_color.clone();
            self.edit_chrome_profile = b.chrome_profile.clone().unwrap_or_default();
        }
    }

    fn drain_worker_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                WorkerEvent::SnapshotReady {
                    epoch,
                    cfg,
                    snapshot,
                    chrome_profiles,
                    sync_path_fields,
                } => {
                    self.refresh_in_flight = false;
                    if epoch == self.config_epoch {
                        self.apply_snapshot(cfg, snapshot, chrome_profiles, sync_path_fields);
                        if self.status_text == "正在加载沙盒与 Agent 预设状态..." {
                            self.status_text =
                                "就绪：选择托管沙盒并启动对应 Agent，或在「适配 Agent 预设」勾选更多工具。"
                                    .to_string();
                        }
                    } else {
                        self.spawn_refresh(ctx, false);
                    }
                }
                WorkerEvent::RunningPollReady { epoch, mut states } => {
                    self.refresh_in_flight = false;
                    if epoch == self.config_epoch {
                        for info in &mut self.sandboxes {
                            if let Some(st) = states.remove(&info.name) {
                                info.running_pids = st.total_pids;
                                info.target_states = st.targets;
                            }
                        }
                    }
                }
                WorkerEvent::ActionFinished {
                    status,
                    alert,
                    trigger_refresh,
                } => {
                    self.is_busy = false;
                    self.busy_label.clear();
                    self.status_text = status;
                    if let Some((title, message)) = alert {
                        self.modal = ModalState::Alert { title, message };
                    }
                    if trigger_refresh {
                        self.spawn_refresh(ctx, true);
                    }
                }
            }
        }
    }

    fn run_privileged_action(
        &mut self,
        ctx: &egui::Context,
        action: &str,
        box_name: Option<&str>,
        new_name: Option<&str>,
        border_color: Option<&str>,
        delete_files: bool,
        close_running: bool,
    ) {
        if self.is_busy {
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

        if action == "create-box" {
            if let Some(bn) = box_name {
                self.pending_select_box = Some(bn.to_string());
            }
        } else if action == "edit-box" {
            if let Some(nn) = new_name {
                if !nn.is_empty() {
                    self.pending_select_box = Some(nn.to_string());
                    self.edit_target_box = nn.to_string();
                }
            }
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
            let ev = if is_admin {
                let res: Result<(String, Option<(String, String)>), String> =
                    match action_owned.as_str() {
                        "sync-all" => sandboxie::sync_all_sandboxes(
                            &mut cfg,
                            &cfg_path,
                            None,
                            "#00cc66",
                            close_running,
                        )
                        .map(|r| format_sync_feedback(&r, "同步全部托管沙盒")),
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
                            .map(|r| format_sync_feedback(&r, &format!("新建沙盒 [{bn}]")))
                        }
                        "edit-box" => {
                            let bn = bn_owned.as_deref().unwrap_or("");
                            let nn = nn_owned.as_deref().unwrap_or("");
                            let col = col_owned.as_deref().unwrap_or("#00cc66");
                            sandboxie::update_existing_sandbox(&mut cfg, &cfg_path, bn, nn, col)
                                .map(|r| {
                                    let final_name = if !nn.is_empty() { nn } else { bn };
                                    format_sync_feedback(&r, &format!("更新沙盒 [{final_name}]"))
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
                            .map(|_| (format!("已删除沙盒 [{bn}] 并重载配置。"), None))
                        }
                        _ => Ok(("完成".to_string(), None)),
                    };

                match res {
                    Ok((status, alert)) => WorkerEvent::ActionFinished {
                        status,
                        alert,
                        trigger_refresh: true,
                    },
                    Err(e) => WorkerEvent::ActionFinished {
                        status: format!("操作失败: {e}"),
                        alert: Some(("操作失败".to_string(), e)),
                        trigger_refresh: true,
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
                    Ok(0) => WorkerEvent::ActionFinished {
                        status: "操作已完成并重新加载 Sandboxie 配置！".to_string(),
                        alert: None,
                        trigger_refresh: true,
                    },
                    Ok(code) => WorkerEvent::ActionFinished {
                        status: format!("操作未完成 (退出码: {code})。"),
                        alert: None,
                        trigger_refresh: true,
                    },
                    Err(e) => WorkerEvent::ActionFinished {
                        status: e,
                        alert: None,
                        trigger_refresh: true,
                    },
                }
            };

            let _ = tx.send(ev);
            ctx_clone.request_repaint();
        });
    }

    fn trigger_sync_all(&mut self, ctx: &egui::Context) {
        if self.is_busy {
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
            self.run_privileged_action(ctx, "sync-all", None, None, None, false, false);
        }
    }

    fn trigger_launch_target(&mut self, ctx: &egui::Context, target_id: String) {
        if self.is_busy {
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

        self.is_busy = true;
        self.busy_label = format!("正在沙盒 [{box_name}] 中启动...");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let ev = match sandboxie::launch_target_in_box(&cfg, &box_name, &target_id) {
                Ok(msg) => {
                    thread::sleep(Duration::from_millis(350));
                    WorkerEvent::ActionFinished {
                        status: msg,
                        alert: None,
                        trigger_refresh: true,
                    }
                }
                Err(e) => WorkerEvent::ActionFinished {
                    status: e.clone(),
                    alert: Some(("启动失败".to_string(), e)),
                    trigger_refresh: false,
                },
            };
            let _ = tx.send(ev);
            ctx_clone.request_repaint();
        });
    }

    fn trigger_wake_target(&mut self, ctx: &egui::Context, target_id: String) {
        if self.is_busy {
            return;
        }
        let Some(box_name) = self.selected_box.clone() else {
            self.status_text = "请先在列表中选择一个沙盒。".to_string();
            return;
        };

        self.is_busy = true;
        self.busy_label = format!("正在唤起沙盒 [{box_name}] 的后台窗口...");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let ev = match sandboxie::wake_target_in_box(&cfg, &box_name, &target_id) {
                Ok(msg) => {
                    thread::sleep(Duration::from_millis(250));
                    WorkerEvent::ActionFinished {
                        status: msg,
                        alert: None,
                        trigger_refresh: true,
                    }
                }
                Err(e) => WorkerEvent::ActionFinished {
                    status: e.clone(),
                    alert: Some(("唤起窗口失败".to_string(), e)),
                    trigger_refresh: true,
                },
            };
            let _ = tx.send(ev);
            ctx_clone.request_repaint();
        });
    }

    fn trigger_stop_box(&mut self, ctx: &egui::Context, box_name: String) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.busy_label = format!("正在关闭沙盒 [{box_name}] 内所有进程...");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let stopped = sandboxie::stop_box_and_wait(&cfg, &box_name, 3500);
            let status = if stopped {
                format!("已关闭沙盒 [{box_name}] 内所有进程。")
            } else {
                format!("已向沙盒 [{box_name}] 发送终止信号，但仍有残留进程，请稍后刷新确认。")
            };
            let _ = tx.send(WorkerEvent::ActionFinished {
                status,
                alert: None,
                trigger_refresh: true,
            });
            ctx_clone.request_repaint();
        });
    }

    fn trigger_apply_chrome_profile(
        &mut self,
        ctx: &egui::Context,
        box_name: String,
        profile: Option<String>,
    ) {
        if self.is_busy {
            return;
        }
        if !winapi::is_sbie_service_running() {
            self.modal = ModalState::ConfirmStartSbieSvc;
            return;
        }
        self.bump_config_epoch();
        self.cfg
            .set_box_chrome_profile(&box_name, profile.as_deref());
        if self.cfg.load_error.is_none() {
            let _ = self.cfg.save(&self.cfg_path);
        }

        self.is_busy = true;
        self.busy_label = format!("正在保存/应用沙盒 [{box_name}] 的 Chrome Profile 绑定...");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let ev = match sandboxie::apply_box_chrome_profile_smart(
                &cfg,
                &box_name,
                profile.as_deref(),
            ) {
                Ok(msg) => WorkerEvent::ActionFinished {
                    status: msg,
                    alert: None,
                    trigger_refresh: true,
                },
                Err(e) => WorkerEvent::ActionFinished {
                    status: e.clone(),
                    alert: Some(("Chrome Profile 绑定失败".to_string(), e)),
                    trigger_refresh: false,
                },
            };
            let _ = tx.send(ev);
            ctx_clone.request_repaint();
        });
    }
}

fn format_sync_feedback(
    r: &sandboxie::SyncResult,
    action_label: &str,
) -> (String, Option<(String, String)>) {
    let mut alert: Option<(String, String)> = None;
    if !r.locked_boxes.is_empty() {
        alert = Some((
            "部分影子目录被占用".to_string(),
            format!(
                "配置已同步重载，但以下沙盒仍在运行导致旧影子目录无法移入隔离区：\n{}\n\n请关闭这些沙盒窗口后再点一次同步。",
                r.locked_boxes.join(", ")
            ),
        ));
        return (
            format!(
                "配置已同步，但 [{}] 仍在运行未清理影子！",
                r.locked_boxes.join(", ")
            ),
            alert,
        );
    }

    if !r.quarantined_conflicts.is_empty() {
        let preview: Vec<String> = r
            .quarantined_conflicts
            .iter()
            .take(8)
            .map(|c| format!("[{}] {}", c.box_name, c.rel_path))
            .collect();
        let more = if r.quarantined_conflicts.len() > 8 {
            format!("\n... 共 {} 项冲突", r.quarantined_conflicts.len())
        } else {
            String::new()
        };
        let q_dir = r.quarantined_conflicts[0]
            .quarantine_root
            .display()
            .to_string();
        alert = Some((
            "影子文件已移入隔离区（未覆盖宿主机）".to_string(),
            format!(
                "已无损补回 {} 个缺失文件；以下 {} 个文件因宿主机已存在而未覆盖，已安全保留在 _agbm_quarantine 隔离区：\n{}{}\n\n隔离区路径：{}\n你可在列表点「打开隔离区」查看或手动清理。",
                r.rescued_files,
                r.quarantined_conflicts.len(),
                preview.join("\n"),
                more,
                q_dir
            ),
        ));
    }

    let bak_note = r
        .backup_path
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| format!("，已备份 {}", n.to_string_lossy()))
        .unwrap_or_default();

    let status = format!(
        "{action_label}完成：共 {} 个托管沙盒已同步重载（补回 {} 个缺失文件，隔离 {} 个冲突文件{bak_note}）。",
        r.box_count,
        r.rescued_files,
        r.quarantined_conflicts.len()
    );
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
                    .fill(egui::Color32::from_rgb(24, 28, 36))
                    .inner_margin(egui::Margin::symmetric(16, 10))
                    .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 48, 60))),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.is_busy {
                        ui.spinner();
                        ui.label(
                            egui::RichText::new(&self.busy_label)
                                .color(egui::Color32::from_rgb(251, 191, 36))
                                .strong()
                                .size(12.5),
                        );
                    } else {
                        ui.label(
                            egui::RichText::new(&self.status_text)
                                .color(egui::Color32::from_rgb(147, 197, 253))
                                .size(12.5),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let badge = if self.in_sandbox {
                            "环境: 沙盒内(受限)"
                        } else if self.is_admin {
                            "权限: 管理员 (建议普通权限启动)"
                        } else {
                            "AgentBox v2.0.0 · Powered by Sandboxie-Plus"
                        };
                        ui.label(
                            egui::RichText::new(badge)
                                .color(egui::Color32::from_rgb(156, 163, 175))
                                .size(11.5),
                        );
                    });
                });
            });

        // Header
        egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(17, 19, 24))
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ctx, |ui| {
                if self.in_sandbox {
                    warning_banner(
                        ui,
                        egui::Color32::from_rgb(127, 29, 29),
                        egui::Color32::from_rgb(239, 68, 68),
                        egui::Color32::from_rgb(254, 202, 202),
                        "警告：当前 AgentBox 运行在沙盒内部！无法修改宿主机 Sandboxie.ini，请从宿主机直接双击 AgentBox.exe。",
                    );
                    ui.add_space(6.0);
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
                                if styled_btn(
                                    ui,
                                    "重置为默认配置",
                                    egui::Color32::from_rgb(153, 27, 27),
                                )
                                .clicked()
                                {
                                    self.modal = ModalState::ConfirmResetCorruptConfig;
                                }
                            });
                        });
                    ui.add_space(6.0);
                }

                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(24, 28, 36))
                    .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 48, 60)))
                    .corner_radius(10.0)
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    egui::RichText::new("AgentBox · 多账号 AI Agent 沙箱管理器")
                                        .size(19.0)
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                );
                                let enabled_names: Vec<&str> = BUILTIN_PRESETS
                                    .iter()
                                    .filter(|p| self.cfg.is_agent_enabled(p.id))
                                    .map(|p| p.short_name)
                                    .collect();
                                ui.label(
                                    egui::RichText::new(format!(
                                        "基于 Sandboxie-Plus 零反代内核隔离 · 已启用预设: {} · 托管白名单 + 无损隔离区",
                                        enabled_names.join(" / ")
                                    ))
                                    .size(12.0)
                                    .color(egui::Color32::from_rgb(156, 163, 175)),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_enabled_ui(!self.is_busy, |ui| {
                                    if styled_btn(
                                        ui,
                                        "刷新",
                                        egui::Color32::from_rgb(38, 43, 54),
                                    )
                                    .clicked()
                                    {
                                        self.spawn_refresh(ctx, true);
                                        self.status_text =
                                            "正在刷新托管沙盒列表、运行状态与配置状态...".to_string();
                                    }
                                    ui.add_space(6.0);
                                    if styled_btn(
                                        ui,
                                        "一键同步托管配置",
                                        egui::Color32::from_rgb(5, 150, 105),
                                    )
                                    .clicked()
                                    {
                                        self.trigger_sync_all(ctx);
                                    }
                                });
                            });
                        });
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    tab_btn(ui, &mut self.active_tab, ActiveTab::Launch, "账号沙箱启动");
                    tab_btn(ui, &mut self.active_tab, ActiveTab::Agents, "适配 Agent 预设");
                    tab_btn(
                        ui,
                        &mut self.active_tab,
                        ActiveTab::ManageBoxes,
                        "编辑 / 新建与托管名单",
                    );
                    tab_btn(ui, &mut self.active_tab, ActiveTab::Paths, "系统路径与安全设置");
                });
            });

        // Main Content
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(17, 19, 24))
                    .inner_margin(egui::Margin::symmetric(16, 6)),
            )
            .show(ctx, |ui| match self.active_tab {
                ActiveTab::Launch => self.ui_tab_launch(ctx, ui),
                ActiveTab::Agents => self.ui_tab_agents(ctx, ui),
                ActiveTab::ManageBoxes => self.ui_tab_manage(ctx, ui),
                ActiveTab::Paths => self.ui_tab_paths(ctx, ui),
            });

        self.ui_modals(ctx);
    }
}

impl BoxManagerApp {
    fn ui_tab_launch(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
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

        egui::Frame::NONE
            .fill(egui::Color32::from_rgb(24, 28, 36))
            .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 48, 60)))
            .corner_radius(10.0)
            .inner_margin(14.0)
            .show(ui, |ui| {
                // Column headers
                ui.horizontal(|ui| {
                    ui.add_space(26.0);
                    ui.add_sized(
                        [140.0, 18.0],
                        egui::Label::new(
                            egui::RichText::new("托管沙盒")
                                .size(12.0)
                                .color(egui::Color32::from_rgb(156, 163, 175)),
                        ),
                    );
                    ui.add_sized(
                        [245.0, 18.0],
                        egui::Label::new(
                            egui::RichText::new("已登录账号 / 隔离状态")
                                .size(12.0)
                                .color(egui::Color32::from_rgb(156, 163, 175)),
                        ),
                    );
                    ui.add_sized(
                        [180.0, 18.0],
                        egui::Label::new(
                            egui::RichText::new("运行状态")
                                .size(12.0)
                                .color(egui::Color32::from_rgb(156, 163, 175)),
                        ),
                    );
                    ui.label(
                        egui::RichText::new("共享配置状态")
                            .size(12.0)
                            .color(egui::Color32::from_rgb(156, 163, 175)),
                    );
                });
                ui.separator();

                let avail_h = (ui.available_height() - 135.0).max(140.0);
                egui::ScrollArea::vertical().max_height(avail_h).show(ui, |ui| {
                    if self.sandboxes.is_empty() {
                        ui.add_space(24.0);
                        ui.label(
                            egui::RichText::new("当前托管白名单中没有沙盒。请切换到「编辑 / 新建与托管名单」创建新沙盒或将已有沙盒纳入管理。")
                                .color(egui::Color32::from_rgb(156, 163, 175)),
                        );
                    }
                    let list_clone = self.sandboxes.clone();
                    for box_info in list_clone {
                        let is_sel = self.selected_box.as_deref() == Some(box_info.name.as_str());
                        let bg = if is_sel {
                            egui::Color32::from_rgb(30, 41, 59)
                        } else {
                            egui::Color32::from_rgb(17, 19, 24)
                        };
                        let border = if is_sel {
                            egui::Color32::from_rgb(59, 130, 246)
                        } else if box_info.account_warning.is_some() {
                            egui::Color32::from_rgb(185, 28, 28)
                        } else {
                            egui::Color32::from_rgb(31, 36, 48)
                        };

                        let resp = egui::Frame::NONE
                            .fill(bg)
                            .stroke(egui::Stroke::new(1.0, border))
                            .corner_radius(7.0)
                            .inner_margin(egui::Margin::symmetric(10, 9))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let dot_color = parse_hex_color32(&box_info.border_color);
                                    let (rect, _) = ui.allocate_exact_size(
                                        egui::vec2(14.0, 14.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().circle_filled(rect.center(), 6.0, dot_color);
                                    ui.add_space(8.0);

                                    ui.add_sized(
                                        [140.0, 20.0],
                                        egui::Label::new(
                                            egui::RichText::new(&box_info.name)
                                                .size(14.0)
                                                .strong()
                                                .color(egui::Color32::WHITE),
                                        ),
                                    );

                                    ui.allocate_ui_with_layout(
                                        egui::vec2(245.0, 20.0),
                                        egui::Layout::top_down(egui::Align::LEFT),
                                        |ui| {
                                            ui.label(
                                                egui::RichText::new(&box_info.account_summary)
                                                    .size(12.5)
                                                    .color(if box_info.account_warning.is_some() {
                                                        egui::Color32::from_rgb(252, 165, 165)
                                                    } else {
                                                        egui::Color32::from_rgb(209, 213, 219)
                                                    }),
                                            );
                                            if let Some(ref warn) = box_info.account_warning {
                                                ui.label(
                                                    egui::RichText::new(format!("⚠ {warn}"))
                                                        .size(11.0)
                                                        .strong()
                                                        .color(egui::Color32::from_rgb(248, 113, 113)),
                                                );
                                            }
                                            if let Some(ref prof) = box_info.chrome_profile {
                                                ui.label(
                                                    egui::RichText::new(format!("Chrome: {prof}"))
                                                        .size(11.0)
                                                        .color(egui::Color32::from_rgb(147, 197, 253)),
                                                );
                                            }
                                        },
                                    );

                                    let run_col = if box_info.running_pids > 0 {
                                        egui::Color32::from_rgb(52, 211, 153)
                                    } else {
                                        egui::Color32::from_rgb(107, 114, 128)
                                    };
                                    ui.add_sized(
                                        [180.0, 20.0],
                                        egui::Label::new(
                                            egui::RichText::new(box_info.run_status_text())
                                                .size(12.5)
                                                .strong()
                                                .color(run_col),
                                        ),
                                    );

                                    let sync_col = if box_info.issue_count() == 0 {
                                        egui::Color32::from_rgb(34, 197, 94)
                                    } else {
                                        egui::Color32::from_rgb(245, 158, 11)
                                    };
                                    ui.label(
                                        egui::RichText::new(box_info.sync_status_text())
                                            .size(12.5)
                                            .strong()
                                            .color(sync_col),
                                    );

                                    if let Some(ref qdir) = box_info.quarantine_dir {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui
                                                    .small_button("打开隔离区")
                                                    .on_hover_text(format!(
                                                        "查看无损移出的影子备份: {}",
                                                        qdir.display()
                                                    ))
                                                    .clicked()
                                                {
                                                    let _ = Command::new("explorer.exe")
                                                        .arg(qdir)
                                                        .spawn();
                                                }
                                            },
                                        );
                                    }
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

                ui.add_space(8.0);
                if self.cfg.is_agent_enabled("antigravity") {
                    ui.horizontal(|ui| {
                        let prev = self.cfg.enable_cdp_theme_daemon;
                        ui.checkbox(
                            &mut self.cfg.enable_cdp_theme_daemon,
                            "启动 Antigravity Agent 时加载主题/汉化/统计（需开启本地 CDP 调试端口）",
                        )
                        .on_hover_text(
                            "开启时会传入 --remote-debugging-port=0 并同沙盒拉起主题/汉化/统计守护进程。\n注意：CDP 端口在本机无鉴权，如需更严格隔离可取消勾选。",
                        );
                        if self.cfg.enable_cdp_theme_daemon != prev {
                            self.bump_config_epoch();
                            if self.cfg.load_error.is_none() {
                                let _ = self.cfg.save(&self.cfg_path);
                            }
                        }
                    });
                    ui.add_space(6.0);
                }

                let sel_info = self
                    .selected_box
                    .as_deref()
                    .and_then(|n| self.sandboxes.iter().find(|s| s.name == n))
                    .cloned();
                let has_sel = sel_info.is_some();
                let any_running = sel_info
                    .as_ref()
                    .map(|s| s.running_pids > 0)
                    .unwrap_or(false);

                // Dynamic launch buttons for all enabled Agent presets
                ui.horizontal_wrapped(|ui| {
                    for preset in BUILTIN_PRESETS {
                        if !self.cfg.is_agent_enabled(preset.id) {
                            continue;
                        }
                        for target in preset.targets {
                            let st = sel_info
                                .as_ref()
                                .map(|s| s.target_state(target.id))
                                .unwrap_or_default();
                            match target.kind {
                                TargetKind::ElectronGui { .. } => {
                                    let bg_hidden = st.running && !st.visible;
                                    let enabled =
                                        !self.is_busy && has_sel && (!st.running || bg_hidden);
                                    let (label, fill) = if !st.running {
                                        (
                                            format!("启动 {}", target.label),
                                            egui::Color32::from_rgb(37, 99, 235),
                                        )
                                    } else if bg_hidden {
                                        (
                                            format!("唤起 {} (后台)", target.short_tag),
                                            egui::Color32::from_rgb(13, 148, 136),
                                        )
                                    } else {
                                        (
                                            format!("{} (已运行)", target.short_tag),
                                            egui::Color32::from_rgb(37, 99, 235),
                                        )
                                    };
                                    let resp = styled_btn_enabled(ui, &label, fill, enabled)
                                        .on_disabled_hover_text(if st.running && st.visible {
                                            "当前选中沙盒已有该程序可见窗口在运行，不可重复启动"
                                        } else {
                                            "请先选择一个沙盒"
                                        });
                                    if resp.clicked() {
                                        if bg_hidden {
                                            self.trigger_wake_target(ctx, target.id.to_string());
                                        } else {
                                            self.trigger_launch_target(ctx, target.id.to_string());
                                        }
                                    }
                                }
                                TargetKind::TerminalCli => {
                                    let enabled = !self.is_busy && has_sel;
                                    let resp = styled_btn_enabled(
                                        ui,
                                        target.label,
                                        egui::Color32::from_rgb(79, 70, 229),
                                        enabled,
                                    )
                                    .on_hover_text("在当前选中沙盒内打开带彩色边框的隔离 PowerShell 终端并运行该 CLI 工具");
                                    if resp.clicked() {
                                        self.trigger_launch_target(ctx, target.id.to_string());
                                    }
                                }
                            }
                        }
                    }

                    let can_stop = !self.is_busy && has_sel && any_running;
                    let stop_resp = styled_btn_enabled(
                        ui,
                        "关闭该沙盒进程",
                        egui::Color32::from_rgb(153, 27, 27),
                        can_stop,
                    )
                    .on_disabled_hover_text("当前沙盒未运行任何进程");
                    if stop_resp.clicked() {
                        if let Some(bn) = self.selected_box.clone() {
                            self.trigger_stop_box(ctx, bn);
                        }
                    }

                    ui.add_enabled_ui(!self.is_busy, |ui| {
                        if styled_btn(ui, "修改选中沙盒", egui::Color32::from_rgb(38, 43, 54))
                            .clicked()
                        {
                            if let Some(sel) = self.selected_box.clone() {
                                self.load_box_into_editor(&sel);
                            }
                            self.active_tab = ActiveTab::ManageBoxes;
                        }
                        if styled_btn(ui, "Sandboxie 面板", egui::Color32::from_rgb(38, 43, 54))
                            .clicked()
                        {
                            let sm = self.cfg.sandman_exe();
                            if sm.exists() {
                                let _ = Command::new(&sm).spawn();
                            }
                        }
                    });
                });

                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("多开注意：项目代码、Skills/MCP 与对话历史多实例共享，请避免多窗口在同一秒并发修改同一配置或同一对话。")
                        .size(11.5)
                        .color(egui::Color32::from_rgb(156, 163, 175)),
                );
            });
    }

    fn ui_tab_agents(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("主流 AI Agent 适配预设（勾选后点击右上角「一键同步托管配置」即可将对应隔离与共享规则写入托管沙盒）")
                        .size(14.0)
                        .strong()
                        .color(egui::Color32::WHITE),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("每个托管沙盒是一个独立身份工作槽：同一沙盒内同时启动多个已勾选工具（例如 Antigravity + Claude Code + Codex），会共享代码与 Skills，同时严格隔离各自的账号凭据与设备标识。")
                        .size(12.0)
                        .color(egui::Color32::from_rgb(156, 163, 175)),
                );
            });

            ui.add_space(10.0);

            for preset in BUILTIN_PRESETS {
                card_frame(ui, |ui| {
                    let mut enabled = self.cfg.is_agent_enabled(preset.id);
                    ui.horizontal(|ui| {
                        let resp = ui.checkbox(
                            &mut enabled,
                            egui::RichText::new(preset.name)
                                .size(14.5)
                                .strong()
                                .color(egui::Color32::WHITE),
                        );
                        if resp.changed() {
                            // Keep at least one preset enabled
                            if !enabled && self.cfg.enabled_agents.len() <= 1 {
                                self.status_text = "至少保留启用 1 个 Agent 预设。".to_string();
                            } else {
                                self.bump_config_epoch();
                                self.cfg.set_agent_enabled(preset.id, enabled);
                                match self.cfg.save(&self.cfg_path) {
                                    Ok(()) => {
                                        self.spawn_refresh(ctx, false);
                                        self.status_text = format!(
                                            "已{} [{}]，请点击右上角「一键同步托管配置」将规则应用到托管沙盒。",
                                            if enabled { "启用" } else { "停用" },
                                            preset.name
                                        );
                                    }
                                    Err(e) => self.status_text = e,
                                }
                            }
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if let Some(host_acc) = self.host_accounts.get(preset.id) {
                                ui.label(
                                    egui::RichText::new(format!("宿主机: {host_acc}"))
                                        .size(11.5)
                                        .color(egui::Color32::from_rgb(147, 197, 253)),
                                );
                            }
                        });
                    });

                    ui.label(
                        egui::RichText::new(preset.summary)
                            .size(12.0)
                            .color(egui::Color32::from_rgb(156, 163, 175)),
                    );
                    ui.add_space(6.0);

                    for target in preset.targets {
                        let resolved = self.cfg.resolve_target_exe(target.id);
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(format!("· {}:", target.label))
                                    .size(12.5)
                                    .color(egui::Color32::from_rgb(209, 213, 219)),
                            );
                            match resolved {
                                Some(ref p) => {
                                    ui.label(
                                        egui::RichText::new(format!("已检测到 ({})", p.display()))
                                            .size(12.0)
                                            .color(egui::Color32::from_rgb(52, 211, 153)),
                                    );
                                }
                                None => {
                                    ui.label(
                                        egui::RichText::new("未自动检测到（可点右侧手动指定路径）")
                                            .size(12.0)
                                            .color(egui::Color32::from_rgb(156, 163, 175)),
                                    );
                                }
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("指定路径...").clicked() {
                                        let mut dlg = rfd::FileDialog::new()
                                            .set_title(format!("选择 {} 可执行文件", target.label));
                                        dlg = match target.kind {
                                            TargetKind::ElectronGui { .. } => {
                                                dlg.add_filter("Executable", &["exe"])
                                            }
                                            TargetKind::TerminalCli => {
                                                dlg.add_filter("CLI Executable", &["exe", "cmd", "bat"])
                                            }
                                        };
                                        if let Some(p) = dlg.pick_file() {
                                            let path_str = p.to_string_lossy().into_owned();
                                            self.bump_config_epoch();
                                            self.cfg
                                                .custom_tool_paths
                                                .insert(target.id.to_string(), path_str.clone());
                                            if target.id == "ag_ide" {
                                                self.cfg.ide_exe = path_str.clone();
                                            } else if target.id == "ag_agent" {
                                                self.cfg
                                                    .agent_candidates
                                                    .retain(|x| !x.eq_ignore_ascii_case(&path_str));
                                                self.cfg.agent_candidates.insert(0, path_str.clone());
                                            }
                                            match self.cfg.save(&self.cfg_path) {
                                                Ok(()) => {
                                                    self.spawn_refresh(ctx, false);
                                                    self.status_text = format!(
                                                        "已设置 {} 路径为 {}",
                                                        target.label, path_str
                                                    );
                                                }
                                                Err(e) => self.status_text = e,
                                            }
                                        }
                                    }
                                },
                            );
                        });
                    }
                });
                ui.add_space(8.0);
            }
        });
    }

    fn ui_tab_manage(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            // Card 1: Edit Existing Sandbox + Native Win32 Chrome Profile Binding
            card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("修改已有托管沙盒 (重命名自动停止进程、同步迁移目录，失败时自动回滚)")
                        .size(14.0)
                        .strong()
                        .color(egui::Color32::WHITE),
                );
                ui.add_space(8.0);

                ui.horizontal(|ui| {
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
                                ui.selectable_value(&mut self.edit_target_box, n.clone(), n);
                            }
                        });
                    if self.edit_target_box != prev_target {
                        let sel = self.edit_target_box.clone();
                        self.load_box_into_editor(&sel);
                    }

                    ui.add_space(12.0);
                    ui.label("新名称:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.edit_new_name).desired_width(160.0),
                    );
                });

                ui.add_space(8.0);
                ui.add_enabled_ui(!self.is_busy, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("边框颜色:");
                        let preview_col = parse_hex_color32(&self.edit_color_hex);
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::hover());
                        ui.painter().rect_filled(rect, 4.0, preview_col);

                        egui::ComboBox::from_id_salt("edit_color_combo")
                            .width(125.0)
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
                                .desired_width(78.0),
                        );
                        ui.add_space(8.0);

                        if styled_btn(ui, "保存修改并同步", egui::Color32::from_rgb(37, 99, 235))
                            .clicked()
                        {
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
                                    message: "颜色格式应为 6 位 Hex 码，例如 #00cc66。".to_string(),
                                };
                            } else {
                                self.run_privileged_action(
                                    ctx,
                                    "edit-box",
                                    Some(&target),
                                    Some(&new_n),
                                    Some(&hex),
                                    false,
                                    false,
                                );
                            }
                        }

                        if styled_btn(
                            ui,
                            "移出托管名单",
                            egui::Color32::from_rgb(38, 43, 54),
                        )
                        .on_hover_text("不再由本工具同步或清理，但不删除 Sandboxie.ini 中的沙盒配置")
                        .clicked()
                        {
                            let target = self.edit_target_box.clone();
                            if !target.is_empty() {
                                self.bump_config_epoch();
                                self.cfg.remove_managed_box(&target);
                                if let Err(e) = self.cfg.save(&self.cfg_path) {
                                    self.status_text = e;
                                } else {
                                    self.edit_target_box.clear();
                                    self.status_text =
                                        format!("已将 [{target}] 移出托管白名单（沙盒本身已保留）。");
                                    self.spawn_refresh(ctx, true);
                                }
                            }
                        }

                        if styled_btn(ui, "删除此沙盒", egui::Color32::from_rgb(153, 27, 27))
                            .clicked()
                        {
                            if !self.edit_target_box.is_empty() {
                                self.modal = ModalState::ConfirmDeleteBox {
                                    target: self.edit_target_box.clone(),
                                };
                            }
                        }
                    });
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                ui.label(
                    egui::RichText::new("Chrome Profile 绑定 (原生 Win32 写入 · 运行中即时生效 / 未启动时随启动自动应用，不改宿主机)")
                        .size(12.5)
                        .strong()
                        .color(egui::Color32::from_rgb(147, 197, 253)),
                );
                ui.add_space(4.0);
                ui.add_enabled_ui(!self.is_busy && !self.edit_target_box.is_empty(), |ui| {
                    ui.horizontal(|ui| {
                        ui.label("绑定 Profile:");
                        let selected_label = if self.edit_chrome_profile.is_empty() {
                            "(未绑定 / 跟随默认)".to_string()
                        } else {
                            self.chrome_profiles
                                .iter()
                                .find(|p| p.dir_name == self.edit_chrome_profile)
                                .map(|p| p.label())
                                .unwrap_or_else(|| self.edit_chrome_profile.clone())
                        };
                        egui::ComboBox::from_id_salt("edit_chrome_profile_combo")
                            .width(280.0)
                            .selected_text(selected_label)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.edit_chrome_profile,
                                    String::new(),
                                    "(未绑定 / 跟随默认)",
                                );
                                for p in &self.chrome_profiles {
                                    ui.selectable_value(
                                        &mut self.edit_chrome_profile,
                                        p.dir_name.clone(),
                                        p.label(),
                                    );
                                }
                            });

                        if styled_btn(
                            ui,
                            "保存并应用绑定",
                            egui::Color32::from_rgb(5, 150, 105),
                        )
                        .clicked()
                        {
                            let target = self.edit_target_box.clone();
                            let prof = if self.edit_chrome_profile.trim().is_empty() {
                                None
                            } else {
                                Some(self.edit_chrome_profile.trim().to_string())
                            };
                            self.trigger_apply_chrome_profile(ctx, target, prof);
                        }

                        if styled_btn(
                            ui,
                            "测试沙盒打开链接",
                            egui::Color32::from_rgb(38, 43, 54),
                        )
                        .on_hover_text("从运行中的沙盒内触发打开 https://accounts.google.com，验证是否自动落到目标 Chrome Profile")
                        .clicked()
                        {
                            let target = self.edit_target_box.clone();
                            match sandboxie::test_box_chrome_breakout(
                                &self.cfg,
                                &target,
                                "https://accounts.google.com",
                            ) {
                                Ok(()) => {
                                    self.status_text = format!(
                                        "已从沙盒 [{target}] 触发打开测试链接，请观察宿主机 Chrome 是否打开对应 Profile。"
                                    );
                                }
                                Err(e) => self.status_text = e,
                            }
                        }
                    });
                });
            });

            ui.add_space(10.0);

            // Card 2: Create New Sandbox & Adopt Unmanaged Sandboxes
            card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("新建托管账号沙盒 (自动加入白名单并继承全部已启用 Agent 的隔离与共享规则)")
                        .size(14.0)
                        .strong()
                        .color(egui::Color32::WHITE),
                );
                ui.add_space(8.0);
                ui.add_enabled_ui(!self.is_busy, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("沙盒名称(英文/数字):");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.create_box_name)
                                .desired_width(170.0),
                        );
                        ui.add_space(10.0);
                        ui.label("边框颜色:");
                        egui::ComboBox::from_id_salt("create_color_combo")
                            .width(130.0)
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
                        ui.add_space(10.0);
                        if styled_btn(
                            ui,
                            "+ 创建并同步",
                            egui::Color32::from_rgb(5, 150, 105),
                        )
                        .clicked()
                        {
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
                                    "create-box",
                                    Some(&name),
                                    None,
                                    Some(&col),
                                    false,
                                    false,
                                );
                                self.create_box_name.clear();
                            }
                        }
                    });
                });

                if !self.unmanaged_boxes.is_empty() {
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("Sandboxie.ini 中未纳管的其他沙盒（AgentBox 绝不会修改以下沙盒，如需纳管可手动加入）：")
                            .size(12.0)
                            .color(egui::Color32::from_rgb(156, 163, 175)),
                    );
                    ui.add_space(4.0);
                    let unmanaged_clone = self.unmanaged_boxes.clone();
                    ui.horizontal_wrapped(|ui| {
                        for ub in unmanaged_clone {
                            if ui.button(format!("+ 纳入管理: {ub}")).clicked() {
                                self.bump_config_epoch();
                                self.cfg.add_managed_box(&ub);
                                if let Err(e) = self.cfg.save(&self.cfg_path) {
                                    self.status_text = e;
                                } else {
                                    self.status_text = format!(
                                        "已将 [{ub}] 加入托管名单，请点右上角「一键同步托管配置」为其应用规则。"
                                    );
                                    self.spawn_refresh(ctx, true);
                                }
                            }
                        }
                    });
                }
            });

            ui.add_space(10.0);

            // Card 3: Shared Project Directories
            card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("共享的代码/项目根目录 (添加或移除后，点右上角「一键同步托管配置」应用)")
                        .size(13.5)
                        .strong()
                        .color(egui::Color32::WHITE),
                );
                ui.add_space(8.0);

                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(17, 19, 24))
                    .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 48, 60)))
                    .corner_radius(6.0)
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        ui.set_min_height(90.0);
                        ui.set_width(ui.available_width());
                        for (idx, dir) in self.cfg.project_dirs.iter().enumerate() {
                            let sel = self.selected_proj_dir == Some(idx);
                            if ui.selectable_label(sel, dir).clicked() {
                                self.selected_proj_dir = Some(idx);
                            }
                        }
                    });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if styled_btn(ui, "+ 添加代码目录", egui::Color32::from_rgb(38, 43, 54))
                        .clicked()
                    {
                        if let Some(folder) = rfd::FileDialog::new()
                            .set_title("选择要与托管沙盒共享的代码/项目根目录")
                            .pick_folder()
                        {
                            let chosen =
                                folder.to_string_lossy().trim_end_matches('\\').to_string();
                            if !self
                                .cfg
                                .project_dirs
                                .iter()
                                .any(|d| d.eq_ignore_ascii_case(&chosen))
                            {
                                self.bump_config_epoch();
                                self.cfg.project_dirs.push(chosen.clone());
                                self.cfg
                                    .removed_project_dirs
                                    .retain(|d| !d.eq_ignore_ascii_case(&chosen));
                                match self.cfg.save(&self.cfg_path) {
                                    Ok(()) => {
                                        self.spawn_refresh(ctx, false);
                                        self.status_text = format!(
                                            "已添加目录 [{chosen}]，请点击右上角「一键同步托管配置」使其生效。"
                                        );
                                    }
                                    Err(e) => self.status_text = e,
                                }
                            }
                        }
                    }

                    if styled_btn(ui, "移除选中目录", egui::Color32::from_rgb(38, 43, 54))
                        .clicked()
                    {
                        if let Some(idx) = self.selected_proj_dir {
                            if idx < self.cfg.project_dirs.len() {
                                self.bump_config_epoch();
                                let removed = self.cfg.project_dirs.remove(idx);
                                if !self
                                    .cfg
                                    .removed_project_dirs
                                    .iter()
                                    .any(|d| d.eq_ignore_ascii_case(&removed))
                                {
                                    self.cfg.removed_project_dirs.push(removed.clone());
                                }
                                self.selected_proj_dir = None;
                                match self.cfg.save(&self.cfg_path) {
                                    Ok(()) => {
                                        self.spawn_refresh(ctx, false);
                                        self.status_text = format!(
                                            "已标记移除 [{removed}]，请点击右上角「一键同步托管配置」从所有托管沙盒中清理。"
                                        );
                                    }
                                    Err(e) => self.status_text = e,
                                }
                            }
                        }
                    }
                });
            });
        });
    }

    fn ui_tab_paths(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("Sandboxie-Plus 与系统路径配置 (保存到 config.json)")
                        .size(14.5)
                        .strong()
                        .color(egui::Color32::WHITE),
                );
                ui.add_space(10.0);

                egui::Grid::new("paths_grid")
                    .num_columns(3)
                    .spacing([10.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("Sandboxie-Plus 目录:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.path_sbie_dir)
                                .desired_width(500.0),
                        );
                        if styled_btn(ui, "浏览...", egui::Color32::from_rgb(38, 43, 54)).clicked()
                        {
                            if let Some(p) = rfd::FileDialog::new()
                                .set_title("选择 Sandboxie-Plus 安装目录")
                                .pick_folder()
                            {
                                self.path_sbie_dir =
                                    p.to_string_lossy().trim_end_matches('\\').to_string();
                            }
                        }
                        ui.end_row();

                        ui.label("兜底沙盒根目录:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.path_root_dir)
                                .desired_width(500.0),
                        )
                        .on_hover_text("优先自动解析 Sandboxie.ini 中的 FileRootPath，解析不到时使用此兜底路径");
                        if styled_btn(ui, "浏览...", egui::Color32::from_rgb(38, 43, 54)).clicked()
                        {
                            if let Some(p) = rfd::FileDialog::new()
                                .set_title("选择沙盒数据兜底根目录")
                                .pick_folder()
                            {
                                self.path_root_dir =
                                    p.to_string_lossy().trim_end_matches('\\').to_string();
                            }
                        }
                        ui.end_row();

                        ui.label("Chrome 路径:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.path_chrome_exe)
                                .desired_width(500.0),
                        );
                        if styled_btn(ui, "浏览...", egui::Color32::from_rgb(38, 43, 54)).clicked()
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

                ui.add_space(10.0);
                ui.checkbox(
                    &mut self.path_protect_install_dirs,
                    "保护已启用 GUI 工具的安装目录为只读 (ReadFilePath · 防止沙盒内自动更新生成私有副本，不影响 Node/CLI 目录)",
                );

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if styled_btn(ui, "保存路径与安全设置", egui::Color32::from_rgb(37, 99, 235))
                        .clicked()
                    {
                        self.bump_config_epoch();
                        self.cfg.sandboxie_dir =
                            self.path_sbie_dir.trim().trim_end_matches('\\').to_string();
                        self.cfg.sandbox_root_dir =
                            self.path_root_dir.trim().trim_end_matches('\\').to_string();
                        self.cfg.chrome_exe = self.path_chrome_exe.trim().to_string();
                        self.cfg.protect_install_dirs = self.path_protect_install_dirs;

                        match self.cfg.save(&self.cfg_path) {
                            Ok(()) => {
                                self.spawn_refresh(ctx, true);
                                self.status_text =
                                    "路径与安全配置已保存到 config.json（若改动了只读保护，请再点一次「一键同步托管配置」）。".to_string();
                            }
                            Err(e) => self.status_text = e,
                        }
                    }

                    ui.add_space(10.0);
                    if styled_btn(
                        ui,
                        "手动修复宿主机链接用 Chrome 打开 (HKCU)",
                        egui::Color32::from_rgb(38, 43, 54),
                    )
                    .on_hover_text(
                        "写入当前登录用户的 HKCU\\Software\\Classes\\http(s)\\shell\\open\\command。\n默认同步绝不自动改写宿主机注册表，仅在你手动点击并确认后执行。",
                    )
                    .clicked()
                    {
                        self.modal = ModalState::ConfirmFixChromeRegistry;
                    }
                });
            });

            ui.add_space(10.0);

            card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("沙盒内屏蔽的冲突 DLL 目录 (ClosedFilePath · 如 MacType 字体钩子目录)")
                        .size(13.5)
                        .strong()
                        .color(egui::Color32::WHITE),
                );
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
                ui.horizontal(|ui| {
                    if styled_btn(ui, "+ 添加冲突目录", egui::Color32::from_rgb(38, 43, 54))
                        .clicked()
                    {
                        if let Some(folder) = rfd::FileDialog::new()
                            .set_title("选择要在沙盒内屏蔽的冲突 DLL 目录（例如 MacType）")
                            .pick_folder()
                        {
                            let chosen =
                                folder.to_string_lossy().trim_end_matches('\\').to_string();
                            if !self
                                .cfg
                                .conflict_dll_dirs
                                .iter()
                                .any(|d| d.eq_ignore_ascii_case(&chosen))
                            {
                                self.bump_config_epoch();
                                self.cfg.conflict_dll_dirs.push(chosen.clone());
                                self.cfg
                                    .removed_conflict_dll_dirs
                                    .retain(|d| !d.eq_ignore_ascii_case(&chosen));
                                match self.cfg.save(&self.cfg_path) {
                                    Ok(()) => {
                                        self.spawn_refresh(ctx, false);
                                        self.status_text = format!(
                                            "已添加冲突屏蔽目录 [{chosen}]，请点击「一键同步托管配置」生效。"
                                        );
                                    }
                                    Err(e) => self.status_text = e,
                                }
                            }
                        }
                    }
                    if styled_btn(ui, "移除选中目录", egui::Color32::from_rgb(38, 43, 54))
                        .clicked()
                    {
                        if let Some(idx) = self.selected_conflict_dir {
                            if idx < self.cfg.conflict_dll_dirs.len() {
                                self.bump_config_epoch();
                                let removed = self.cfg.conflict_dll_dirs.remove(idx);
                                if !self
                                    .cfg
                                    .removed_conflict_dll_dirs
                                    .iter()
                                    .any(|d| d.eq_ignore_ascii_case(&removed))
                                {
                                    self.cfg.removed_conflict_dll_dirs.push(removed.clone());
                                }
                                self.selected_conflict_dir = None;
                                match self.cfg.save(&self.cfg_path) {
                                    Ok(()) => {
                                        self.spawn_refresh(ctx, false);
                                        self.status_text = format!(
                                            "已标记移除冲突屏蔽目录 [{removed}]，请点击「一键同步托管配置」从托管沙盒中清理。"
                                        );
                                    }
                                    Err(e) => self.status_text = e,
                                }
                            }
                        }
                    }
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
                                    ctx, "sync-all", None, None, None, false, true,
                                );
                            }
                            if styled_btn(
                                ui,
                                "仅同步配置(不关闭)",
                                egui::Color32::from_rgb(38, 43, 54),
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.run_privileged_action(
                                    ctx, "sync-all", None, None, None, false, false,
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
                            "确定要删除沙盒 [{target}] 吗？\n\n· 仅删配置：从 Sandboxie.ini 和托管名单移除，保留沙盒数据文件夹\n· 删除并清空数据：同时删除沙盒数据目录（会清除该账号登录态与隔离区）"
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
                                    "delete-box",
                                    Some(&target),
                                    None,
                                    None,
                                    true,
                                    false,
                                );
                            }
                            if styled_btn(
                                ui,
                                "仅删配置(保留数据)",
                                egui::Color32::from_rgb(37, 99, 235),
                            )
                            .clicked()
                            {
                                self.modal = ModalState::None;
                                self.run_privileged_action(
                                    ctx,
                                    "delete-box",
                                    Some(&target),
                                    None,
                                    None,
                                    false,
                                    false,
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
                                let sm = self.cfg.sandman_exe();
                                if sm.exists() {
                                    let _ = Command::new(&sm).spawn();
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
            ModalState::ConfirmResetCorruptConfig => {
                egui::Window::new("确认重置损坏的 config.json")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(450.0);
                        ui.label("原损坏文件已备份为 config.json.corrupt-*。\n确认用默认配置覆盖当前 config.json 并解除写入保护吗？");
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if styled_btn(
                                ui,
                                "确认重置",
                                egui::Color32::from_rgb(153, 27, 27),
                            )
                            .clicked()
                            {
                                self.bump_config_epoch();
                                self.cfg.load_error = None;
                                match self.cfg.save(&self.cfg_path) {
                                    Ok(()) => {
                                        self.status_text =
                                            "已重置 config.json 并解除保护。".to_string();
                                        self.spawn_refresh(ctx, true);
                                    }
                                    Err(e) => self.status_text = e,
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
            ModalState::Alert { title, message } => {
                egui::Window::new(&title)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(440.0);
                        ui.label(&message);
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
        .fill(egui::Color32::from_rgb(24, 28, 36))
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 48, 60)))
        .corner_radius(10.0)
        .inner_margin(14.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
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
            egui::Color32::from_rgb(45, 50, 60),
            egui::Color32::from_rgb(115, 122, 134),
        )
    };
    ui.add_enabled(
        enabled,
        egui::Button::new(egui::RichText::new(label).size(13.0).color(text_col))
            .fill(fill)
            .corner_radius(6.0)
            .min_size(egui::vec2(0.0, 30.0)),
    )
}

fn tab_btn(ui: &mut egui::Ui, current: &mut ActiveTab, target: ActiveTab, label: &str) {
    let active = *current == target;
    let fill = if active {
        egui::Color32::from_rgb(37, 99, 235)
    } else {
        egui::Color32::from_rgb(24, 28, 36)
    };
    let text_col = if active {
        egui::Color32::WHITE
    } else {
        egui::Color32::from_rgb(156, 163, 175)
    };
    let btn = egui::Button::new(egui::RichText::new(label).size(13.0).color(text_col))
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 48, 60)))
        .corner_radius(6.0)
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
    visuals.window_fill = egui::Color32::from_rgb(24, 28, 36);
    visuals.panel_fill = egui::Color32::from_rgb(17, 19, 24);
    visuals.extreme_bg_color = egui::Color32::from_rgb(31, 36, 48);
    ctx.set_visuals(visuals);
}

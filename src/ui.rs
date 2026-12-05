use std::path::{Path, PathBuf};
use std::process::Command;

use eframe::egui;

use crate::config::AppConfig;
use crate::sandboxie::{self, LaunchMode, SandboxInfo};
use crate::winapi;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Launch,
    ManageBoxes,
    Paths,
}

#[derive(Debug, Clone)]
enum ModalState {
    None,
    ConfirmCloseRunningSync { running_names: Vec<String> },
    ConfirmDeleteBox { target: String },
    ConfirmStartSbieSvc,
    Alert { title: String, message: String },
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
    sandboxes: Vec<SandboxInfo>,
    selected_box: Option<String>,
    pending_select_box: Option<String>,

    // Edit existing box state
    edit_target_box: String,
    edit_new_name: String,
    edit_color_hex: String,

    // Create new box state
    create_box_name: String,
    create_box_color: String,

    // Shared dirs state
    selected_proj_dir: Option<usize>,

    // Paths tab state
    path_sbie_dir: String,
    path_root_dir: String,
    path_ide_exe: String,
    path_agent_exe: String,

    status_text: String,
    modal: ModalState,
}

impl BoxManagerApp {
    pub fn new(cc: &eframe::CreationContext<'_>, cfg_path: PathBuf) -> Self {
        setup_chinese_fonts(&cc.egui_ctx);
        setup_dark_style(&cc.egui_ctx);

        let cfg = AppConfig::load(&cfg_path, None);
        let in_sandbox = winapi::is_in_sandbox();
        let is_admin = winapi::is_admin();

        let mut app = Self {
            path_sbie_dir: cfg.sandboxie_dir.clone(),
            path_root_dir: cfg.sandbox_root_dir.clone(),
            path_ide_exe: cfg.ide_exe.clone(),
            path_agent_exe: cfg.resolve_agent_exe().to_string_lossy().into_owned(),
            cfg,
            cfg_path,
            in_sandbox,
            is_admin,
            active_tab: ActiveTab::Launch,
            sandboxes: Vec::new(),
            selected_box: None,
            pending_select_box: None,
            edit_target_box: String::new(),
            edit_new_name: String::new(),
            edit_color_hex: "#00cc66".to_string(),
            create_box_name: String::new(),
            create_box_color: "#00cc66".to_string(),
            selected_proj_dir: None,
            status_text: "就绪：选择一个沙盒后点击启动，或切换到「编辑 / 新建沙盒」修改已有配置。".to_string(),
            modal: ModalState::None,
        };
        app.refresh();
        app
    }

    fn refresh(&mut self) {
        self.cfg = AppConfig::load(&self.cfg_path, None);
        self.sandboxes = sandboxie::get_sandbox_list(&self.cfg);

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
        } else {
            let cur = self.edit_target_box.clone();
            self.load_box_into_editor(&cur);
        }

        self.path_sbie_dir = self.cfg.sandboxie_dir.clone();
        self.path_root_dir = self.cfg.sandbox_root_dir.clone();
        self.path_ide_exe = self.cfg.ide_exe.clone();
        self.path_agent_exe = self.cfg.resolve_agent_exe().to_string_lossy().into_owned();
    }

    fn load_box_into_editor(&mut self, name: &str) {
        if let Some(b) = self.sandboxes.iter().find(|s| s.name == name) {
            self.edit_target_box = b.name.clone();
            self.edit_new_name = b.name.clone();
            self.edit_color_hex = b.border_color.clone();
        }
    }

    fn run_privileged_action(
        &mut self,
        action: &str,
        box_name: Option<&str>,
        new_name: Option<&str>,
        border_color: Option<&str>,
        delete_files: bool,
        close_running: bool,
    ) {
        if self.in_sandbox {
            self.modal = ModalState::Alert {
                title: "无法在沙盒内修改配置".to_string(),
                message: "当前管理器正运行在沙盒内部，无法修改宿主机 Sandboxie.ini。\n请关闭本窗口，直接从宿主机双击 AntigravityBoxManager.exe。".to_string(),
            };
            return;
        }

        if let Ok(home) = std::env::var("USERPROFILE") {
            if !home.trim().is_empty() {
                self.cfg.user_home = home;
            }
        }
        if let Err(e) = self.cfg.save(&self.cfg_path) {
            self.status_text = e;
            return;
        }

        if self.is_admin {
            let res = match action {
                "sync-all" => sandboxie::sync_all_sandboxes(
                    &mut self.cfg,
                    &self.cfg_path,
                    None,
                    "#00cc66",
                    close_running,
                )
                .map(|r| {
                    if !r.locked_boxes.is_empty() {
                        self.modal = ModalState::Alert {
                            title: "部分影子目录被占用".to_string(),
                            message: format!(
                                "配置已同步重载，但以下沙盒仍有进程占用导致旧影子目录无法清理：\n{}\n\n请关闭这些沙盒窗口后再点一次同步。",
                                r.locked_boxes.join(", ")
                            ),
                        };
                        format!("配置已同步，但 [{}] 仍在运行未清理影子！", r.locked_boxes.join(", "))
                    } else {
                        format!("已成功同步全部 {} 个沙盒配置并重载 Sandboxie！", r.box_count)
                    }
                }),
                "create-box" => {
                    let bn = box_name.unwrap_or("");
                    let col = border_color.unwrap_or("#00cc66");
                    sandboxie::sync_all_sandboxes(&mut self.cfg, &self.cfg_path, Some(bn), col, false)
                        .map(|r| {
                            self.pending_select_box = Some(bn.to_string());
                            format!("已新建沙盒 [{bn}] 并同步全部 {} 个沙盒配置！", r.box_count)
                        })
                }
                "edit-box" => {
                    let bn = box_name.unwrap_or("");
                    let nn = new_name.unwrap_or("");
                    let col = border_color.unwrap_or("#00cc66");
                    sandboxie::update_existing_sandbox(&mut self.cfg, &self.cfg_path, bn, nn, col)
                        .map(|_| {
                            let final_name = if !nn.is_empty() { nn } else { bn };
                            self.pending_select_box = Some(final_name.to_string());
                            self.edit_target_box = final_name.to_string();
                            format!("已更新沙盒 [{final_name}] 配置并同步重载！")
                        })
                }
                "delete-box" => {
                    let bn = box_name.unwrap_or("");
                    sandboxie::remove_existing_sandbox(&self.cfg, bn, delete_files)
                        .map(|_| format!("已删除沙盒 [{bn}] 并重载配置。"))
                }
                _ => Ok("完成".to_string()),
            };

            match res {
                Ok(msg) => self.status_text = msg,
                Err(e) => {
                    self.modal = ModalState::Alert {
                        title: "操作失败".to_string(),
                        message: e.clone(),
                    };
                    self.status_text = format!("操作失败: {e}");
                }
            }
            self.refresh();
            return;
        }

        // Not admin: elevate self cleanly via Win32 ShellExecuteExW("runas")
        let mut args = vec![
            "--action".to_string(),
            action.to_string(),
            "--config".to_string(),
            self.cfg_path.to_string_lossy().into_owned(),
            "--user-home".to_string(),
            self.cfg.user_home.clone(),
        ];
        if let Some(bn) = box_name {
            args.push("--box".to_string());
            args.push(bn.to_string());
        }
        if let Some(nn) = new_name {
            args.push("--new-name".to_string());
            args.push(nn.to_string());
        }
        if let Some(col) = border_color {
            args.push("--color".to_string());
            args.push(col.to_string());
        }
        if delete_files {
            args.push("--delete-files".to_string());
        }
        if close_running {
            args.push("--close-running".to_string());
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

        match winapi::run_elevated_self(&args) {
            Ok(0) => self.status_text = "操作已完成并重新加载 Sandboxie 配置！".to_string(),
            Ok(code) => self.status_text = format!("操作未完成 (退出码: {code})。"),
            Err(e) => self.status_text = e,
        }
        self.refresh();
    }

    fn trigger_sync_all(&mut self) {
        self.refresh();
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
            self.run_privileged_action("sync-all", None, None, None, false, false);
        }
    }

    fn trigger_launch(&mut self, mode: LaunchMode) {
        if !winapi::is_sbie_service_running() {
            self.modal = ModalState::ConfirmStartSbieSvc;
            return;
        }
        let Some(box_name) = self.selected_box.clone() else {
            self.status_text = "请先在列表中选择一个沙盒。".to_string();
            return;
        };
        match sandboxie::launch_in_box(&self.cfg, &box_name, mode) {
            Ok(()) => {
                let mode_str = match mode {
                    LaunchMode::Agent => "Agent (桌面端)",
                    LaunchMode::Ide => "Antigravity IDE",
                    LaunchMode::Both => "Agent + IDE",
                };
                self.status_text = format!("已在沙盒 [{box_name}] 中启动 {mode_str}。");
                std::thread::sleep(std::time::Duration::from_millis(350));
                self.refresh();
            }
            Err(e) => {
                self.modal = ModalState::Alert {
                    title: "启动失败".to_string(),
                    message: e.clone(),
                };
                self.status_text = e;
            }
        }
    }
}

impl eframe::App for BoxManagerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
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
                    ui.label(
                        egui::RichText::new(&self.status_text)
                            .color(egui::Color32::from_rgb(147, 197, 253))
                            .size(12.5),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let badge = if self.in_sandbox {
                            "环境: 沙盒内(受限)"
                        } else if self.is_admin {
                            "权限: 管理员 (Rust 原生)"
                        } else {
                            "权限: 普通模式 (改配置自动提权 · Rust 原生)"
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
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgb(127, 29, 29))
                        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(239, 68, 68)))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new("警告：当前管理器运行在沙盒内部！无法修改宿主机 Sandboxie.ini，请从宿主机文件管理器直接双击 AntigravityBoxManager.exe。")
                                    .color(egui::Color32::from_rgb(254, 202, 202))
                                    .strong()
                                    .size(12.5),
                            );
                        });
                    ui.add_space(8.0);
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
                                    egui::RichText::new("Antigravity 多账号沙盒管理器")
                                        .size(19.0)
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                );
                                ui.label(
                                    egui::RichText::new(
                                        "纯本地 Rust + Sandboxie 内核隔离 · 零反代 · 项目/对话/插件/汉化全共享 · 账号严格独立",
                                    )
                                    .size(12.0)
                                    .color(egui::Color32::from_rgb(156, 163, 175)),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if styled_btn(ui, "刷新", egui::Color32::from_rgb(38, 43, 54)).clicked() {
                                    self.refresh();
                                    self.status_text = "已刷新沙盒列表、运行状态与配置同步状态。".to_string();
                                }
                                ui.add_space(6.0);
                                if styled_btn(ui, "一键同步全部配置", egui::Color32::from_rgb(5, 150, 105))
                                    .clicked()
                                {
                                    self.trigger_sync_all();
                                }
                            });
                        });
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    tab_btn(ui, &mut self.active_tab, ActiveTab::Launch, "账号沙盒启动");
                    tab_btn(ui, &mut self.active_tab, ActiveTab::ManageBoxes, "编辑 / 新建沙盒与共享目录");
                    tab_btn(ui, &mut self.active_tab, ActiveTab::Paths, "程序路径设置");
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
                ActiveTab::Launch => self.ui_tab_launch(ui),
                ActiveTab::ManageBoxes => self.ui_tab_manage(ui),
                ActiveTab::Paths => self.ui_tab_paths(ui),
            });

        self.ui_modals(ctx);
    }
}

impl BoxManagerApp {
    fn ui_tab_launch(&mut self, ui: &mut egui::Ui) {
        egui::Frame::NONE
            .fill(egui::Color32::from_rgb(24, 28, 36))
            .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(42, 48, 60)))
            .corner_radius(10.0)
            .inner_margin(14.0)
            .show(ui, |ui| {
                // Column headers
                ui.horizontal(|ui| {
                    ui.add_space(26.0);
                    ui.add_sized([160.0, 18.0], egui::Label::new(egui::RichText::new("沙盒名称").size(12.0).color(egui::Color32::from_rgb(156, 163, 175))));
                    ui.add_sized([220.0, 18.0], egui::Label::new(egui::RichText::new("已登录 Google 账号").size(12.0).color(egui::Color32::from_rgb(156, 163, 175))));
                    ui.add_sized([110.0, 18.0], egui::Label::new(egui::RichText::new("运行状态").size(12.0).color(egui::Color32::from_rgb(156, 163, 175))));
                    ui.label(egui::RichText::new("共享配置状态").size(12.0).color(egui::Color32::from_rgb(156, 163, 175)));
                });
                ui.separator();

                let avail_h = (ui.available_height() - 56.0).max(160.0);
                egui::ScrollArea::vertical().max_height(avail_h).show(ui, |ui| {
                    if self.sandboxes.is_empty() {
                        ui.add_space(24.0);
                        ui.label(
                            egui::RichText::new("未在 Sandboxie.ini 中检测到账号沙盒，请切换到「编辑 / 新建沙盒」创建，或在「程序路径设置」检查 Sandboxie-Plus 目录。")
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
                        } else {
                            egui::Color32::from_rgb(31, 36, 48)
                        };

                        let resp = egui::Frame::NONE
                            .fill(bg)
                            .stroke(egui::Stroke::new(1.0, border))
                            .corner_radius(7.0)
                            .inner_margin(egui::Margin::symmetric(10, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let dot_color = parse_hex_color32(&box_info.border_color);
                                    let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                                    ui.painter().circle_filled(rect.center(), 6.0, dot_color);
                                    ui.add_space(8.0);

                                    ui.add_sized(
                                        [160.0, 20.0],
                                        egui::Label::new(
                                            egui::RichText::new(&box_info.name)
                                                .size(14.5)
                                                .strong()
                                                .color(egui::Color32::WHITE),
                                        ),
                                    );
                                    ui.add_sized(
                                        [220.0, 20.0],
                                        egui::Label::new(
                                            egui::RichText::new(&box_info.account)
                                                .size(13.0)
                                                .color(egui::Color32::from_rgb(156, 163, 175)),
                                        ),
                                    );

                                    let run_col = if box_info.running_pids > 0 {
                                        egui::Color32::from_rgb(52, 211, 153)
                                    } else {
                                        egui::Color32::from_rgb(107, 114, 128)
                                    };
                                    ui.add_sized(
                                        [110.0, 20.0],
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

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if styled_btn(ui, "启动 Agent (桌面端)", egui::Color32::from_rgb(37, 99, 235)).clicked() {
                        self.trigger_launch(LaunchMode::Agent);
                    }
                    if styled_btn(ui, "启动 Antigravity IDE", egui::Color32::from_rgb(37, 99, 235)).clicked() {
                        self.trigger_launch(LaunchMode::Ide);
                    }
                    if styled_btn(ui, "同时启动 Agent + IDE", egui::Color32::from_rgb(38, 43, 54)).clicked() {
                        self.trigger_launch(LaunchMode::Both);
                    }
                    if styled_btn(ui, "关闭该沙盒进程", egui::Color32::from_rgb(153, 27, 27)).clicked() {
                        if let Some(ref bn) = self.selected_box {
                            sandboxie::stop_box_and_wait(&self.cfg, bn, 2500);
                            self.status_text = format!("已关闭沙盒 [{bn}] 内所有进程。");
                            self.refresh();
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if styled_btn(ui, "Sandboxie 面板", egui::Color32::from_rgb(38, 43, 54)).clicked() {
                            let sm = self.cfg.sandman_exe();
                            if sm.exists() {
                                let _ = Command::new(&sm).spawn();
                            }
                        }
                        if styled_btn(ui, "修改选中沙盒", egui::Color32::from_rgb(38, 43, 54)).clicked() {
                            if let Some(sel) = self.selected_box.clone() {
                                self.load_box_into_editor(&sel);
                            }
                            self.active_tab = ActiveTab::ManageBoxes;
                        }
                    });
                });
            });
    }

    fn ui_tab_manage(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            // Card 1: Edit Existing Sandbox
            card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("修改已有沙盒配置 (重命名会同步迁移 D 盘数据目录，完整保留登录态)")
                        .size(14.0)
                        .strong()
                        .color(egui::Color32::WHITE),
                );
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.label("选择沙盒:");
                    let prev_target = self.edit_target_box.clone();
                    egui::ComboBox::from_id_salt("edit_box_combo")
                        .width(170.0)
                        .selected_text(if self.edit_target_box.is_empty() {
                            "(无)"
                        } else {
                            &self.edit_target_box
                        })
                        .show_ui(ui, |ui| {
                            let names: Vec<String> = self.sandboxes.iter().map(|s| s.name.clone()).collect();
                            for n in names {
                                ui.selectable_value(&mut self.edit_target_box, n.clone(), n);
                            }
                        });
                    if self.edit_target_box != prev_target {
                        let sel = self.edit_target_box.clone();
                        self.load_box_into_editor(&sel);
                    }

                    ui.add_space(16.0);
                    ui.label("新名称:");
                    ui.add(egui::TextEdit::singleline(&mut self.edit_new_name).desired_width(170.0));
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("边框颜色:");
                    let preview_col = parse_hex_color32(&self.edit_color_hex);
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 4.0, preview_col);

                    egui::ComboBox::from_id_salt("edit_color_combo")
                        .width(130.0)
                        .selected_text(color_label(&self.edit_color_hex))
                        .show_ui(ui, |ui| {
                            for (hex, label) in COLOR_PRESETS {
                                let text = format!("{hex} {label}");
                                if ui
                                    .selectable_label(self.edit_color_hex.eq_ignore_ascii_case(hex), text)
                                    .clicked()
                                {
                                    self.edit_color_hex = (*hex).to_string();
                                }
                            }
                        });

                    ui.add(egui::TextEdit::singleline(&mut self.edit_color_hex).desired_width(82.0));
                    ui.add_space(10.0);

                    if styled_btn(ui, "保存修改并同步", egui::Color32::from_rgb(37, 99, 235)).clicked() {
                        let target = self.edit_target_box.clone();
                        let new_n = self.edit_new_name.trim().to_string();
                        let hex = self.edit_color_hex.trim().to_string();
                        if target.is_empty() {
                            return;
                        }
                        if !sandboxie::is_valid_box_name(&new_n) {
                            self.modal = ModalState::Alert {
                                title: "名称格式提示".to_string(),
                                message: "沙盒名称请使用 2-32 位英文字母、数字或下划线。".to_string(),
                            };
                        } else if !sandboxie::is_valid_hex_color(&hex) {
                            self.modal = ModalState::Alert {
                                title: "颜色格式提示".to_string(),
                                message: "颜色格式应为 6 位 Hex 码，例如 #00cc66。".to_string(),
                            };
                        } else {
                            self.run_privileged_action("edit-box", Some(&target), Some(&new_n), Some(&hex), false, false);
                        }
                    }

                    if styled_btn(ui, "删除此沙盒", egui::Color32::from_rgb(153, 27, 27)).clicked() {
                        if !self.edit_target_box.is_empty() {
                            self.modal = ModalState::ConfirmDeleteBox {
                                target: self.edit_target_box.clone(),
                            };
                        }
                    }
                });
            });

            ui.add_space(10.0);

            // Card 2: Create New Sandbox
            card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("新建账号沙盒 (自动继承全部共享项目/插件/汉化与账号隔离规则)")
                        .size(14.0)
                        .strong()
                        .color(egui::Color32::WHITE),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("沙盒名称(英文/数字):");
                    ui.add(egui::TextEdit::singleline(&mut self.create_box_name).desired_width(170.0));
                    ui.add_space(10.0);
                    ui.label("边框颜色:");
                    egui::ComboBox::from_id_salt("create_color_combo")
                        .width(130.0)
                        .selected_text(color_label(&self.create_box_color))
                        .show_ui(ui, |ui| {
                            for (hex, label) in COLOR_PRESETS {
                                let text = format!("{hex} {label}");
                                if ui
                                    .selectable_label(self.create_box_color.eq_ignore_ascii_case(hex), text)
                                    .clicked()
                                {
                                    self.create_box_color = (*hex).to_string();
                                }
                            }
                        });
                    ui.add_space(10.0);
                    if styled_btn(ui, "+ 创建并同步", egui::Color32::from_rgb(5, 150, 105)).clicked() {
                        let name = self.create_box_name.trim().to_string();
                        if !sandboxie::is_valid_box_name(&name) {
                            self.modal = ModalState::Alert {
                                title: "名称格式提示".to_string(),
                                message: "沙盒名称请使用 2-32 位英文字母、数字或下划线 (例如: pro_account5)。".to_string(),
                            };
                        } else {
                            let col = self.create_box_color.clone();
                            self.run_privileged_action("create-box", Some(&name), None, Some(&col), false, false);
                            self.create_box_name.clear();
                        }
                    }
                });
            });

            ui.add_space(10.0);

            // Card 3: Shared Project Directories
            card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("共享的代码/项目根目录 (添加或移除后，点右上角「一键同步全部配置」应用到全部沙盒)")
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
                        ui.set_min_height(110.0);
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
                    if styled_btn(ui, "+ 添加代码目录", egui::Color32::from_rgb(38, 43, 54)).clicked() {
                        if let Some(folder) = rfd::FileDialog::new()
                            .set_title("选择要与沙盒共享的代码/项目根目录")
                            .pick_folder()
                        {
                            let chosen = folder.to_string_lossy().trim_end_matches('\\').to_string();
                            if !self
                                .cfg
                                .project_dirs
                                .iter()
                                .any(|d| d.eq_ignore_ascii_case(&chosen))
                            {
                                self.cfg.project_dirs.push(chosen.clone());
                                self.cfg
                                    .removed_project_dirs
                                    .retain(|d| !d.eq_ignore_ascii_case(&chosen));
                                let _ = self.cfg.save(&self.cfg_path);
                                self.refresh();
                                self.status_text = format!(
                                    "已添加目录 [{chosen}]，请点击右上角「一键同步全部配置」使其生效。"
                                );
                            }
                        }
                    }

                    if styled_btn(ui, "移除选中目录", egui::Color32::from_rgb(38, 43, 54)).clicked() {
                        if let Some(idx) = self.selected_proj_dir {
                            if idx < self.cfg.project_dirs.len() {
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
                                let _ = self.cfg.save(&self.cfg_path);
                                self.refresh();
                                self.status_text = format!(
                                    "已标记移除 [{removed}]，请点击右上角「一键同步全部配置」从所有沙盒中清理。"
                                );
                            }
                        }
                    }
                });
            });
        });
    }

    fn ui_tab_paths(&mut self, ui: &mut egui::Ui) {
        card_frame(ui, |ui| {
            ui.label(
                egui::RichText::new("程序与沙盒路径配置 (保存到 config.json)")
                    .size(14.5)
                    .strong()
                    .color(egui::Color32::WHITE),
            );
            ui.add_space(12.0);

            egui::Grid::new("paths_grid")
                .num_columns(3)
                .spacing([10.0, 10.0])
                .show(ui, |ui| {
                    ui.label("Sandboxie-Plus 目录:");
                    ui.add(egui::TextEdit::singleline(&mut self.path_sbie_dir).desired_width(500.0));
                    if styled_btn(ui, "浏览...", egui::Color32::from_rgb(38, 43, 54)).clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title("选择 Sandboxie-Plus 安装目录")
                            .pick_folder()
                        {
                            self.path_sbie_dir = p.to_string_lossy().trim_end_matches('\\').to_string();
                        }
                    }
                    ui.end_row();

                    ui.label("沙盒数据存放根目录:");
                    ui.add(egui::TextEdit::singleline(&mut self.path_root_dir).desired_width(500.0));
                    if styled_btn(ui, "浏览...", egui::Color32::from_rgb(38, 43, 54)).clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title("选择沙盒数据存放根目录")
                            .pick_folder()
                        {
                            self.path_root_dir = p.to_string_lossy().trim_end_matches('\\').to_string();
                        }
                    }
                    ui.end_row();

                    ui.label("Antigravity IDE 路径:");
                    ui.add(egui::TextEdit::singleline(&mut self.path_ide_exe).desired_width(500.0));
                    if styled_btn(ui, "浏览...", egui::Color32::from_rgb(38, 43, 54)).clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title("选择 Antigravity IDE.exe")
                            .add_filter("Executable", &["exe"])
                            .pick_file()
                        {
                            self.path_ide_exe = p.to_string_lossy().into_owned();
                        }
                    }
                    ui.end_row();

                    ui.label("Agent 当前识别路径:");
                    ui.add(egui::TextEdit::singleline(&mut self.path_agent_exe).desired_width(500.0));
                    if styled_btn(ui, "浏览...", egui::Color32::from_rgb(38, 43, 54)).clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title("选择 Antigravity.exe")
                            .add_filter("Executable", &["exe"])
                            .pick_file()
                        {
                            self.path_agent_exe = p.to_string_lossy().into_owned();
                        }
                    }
                    ui.end_row();
                });

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if styled_btn(ui, "保存路径设置", egui::Color32::from_rgb(37, 99, 235)).clicked() {
                    self.cfg.sandboxie_dir = self.path_sbie_dir.trim().trim_end_matches('\\').to_string();
                    self.cfg.sandbox_root_dir = self.path_root_dir.trim().trim_end_matches('\\').to_string();
                    self.cfg.ide_exe = self.path_ide_exe.trim().to_string();

                    let custom_agent = self.path_agent_exe.trim().to_string();
                    let fallback_c = Path::new(&self.cfg.user_home)
                        .join(r"AppData\Local\Programs\antigravity\Antigravity.exe")
                        .to_string_lossy()
                        .into_owned();
                    let mut cands = Vec::new();
                    if !custom_agent.is_empty() {
                        cands.push(custom_agent);
                    }
                    if !cands.iter().any(|c| c.eq_ignore_ascii_case(&fallback_c)) {
                        cands.push(fallback_c);
                    }
                    self.cfg.agent_candidates = cands;

                    match self.cfg.save(&self.cfg_path) {
                        Ok(()) => {
                            self.refresh();
                            self.status_text = "路径配置已保存到 config.json！".to_string();
                        }
                        Err(e) => self.status_text = e,
                    }
                }
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("Agent 仍会自动兜底 C 盘默认路径，避免反重力自动更新后找不到文件")
                        .size(12.0)
                        .color(egui::Color32::from_rgb(156, 163, 175)),
                );
            });
        });
    }

    fn ui_modals(&mut self, ctx: &egui::Context) {
        let modal = self.modal.clone();
        match modal {
            ModalState::None => {}
            ModalState::ConfirmCloseRunningSync { running_names } => {
                egui::Window::new("检测到正在运行的沙盒存在旧影子目录")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.set_width(460.0);
                        ui.label(format!(
                            "以下正在运行的沙盒中仍有旧影子目录（可能导致新增项目/插件不生效）：\n[{}]\n\n是否先自动关闭这些沙盒窗口，再执行彻底同步与清理？\n（清理前会自动把沙盒内新建的项目与对话抢救回宿主机）",
                            running_names.join(", ")
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if styled_btn(ui, "自动关闭并彻底同步", egui::Color32::from_rgb(5, 150, 105)).clicked() {
                                self.modal = ModalState::None;
                                self.run_privileged_action("sync-all", None, None, None, false, true);
                            }
                            if styled_btn(ui, "仅同步配置(不关闭)", egui::Color32::from_rgb(38, 43, 54)).clicked() {
                                self.modal = ModalState::None;
                                self.run_privileged_action("sync-all", None, None, None, false, false);
                            }
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54)).clicked() {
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
                        ui.set_width(450.0);
                        ui.label(format!(
                            "确定要删除沙盒 [{target}] 吗？\n\n· 仅删配置：从 Sandboxie.ini 移除，保留 D 盘数据文件夹\n· 删除并清空数据：同时删除 D 盘沙盒目录（会清除该账号登录态）"
                        ));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if styled_btn(ui, "删除并清空数据", egui::Color32::from_rgb(153, 27, 27)).clicked() {
                                self.modal = ModalState::None;
                                self.run_privileged_action("delete-box", Some(&target), None, None, true, false);
                            }
                            if styled_btn(ui, "仅删配置(保留数据)", egui::Color32::from_rgb(37, 99, 235)).clicked() {
                                self.modal = ModalState::None;
                                self.run_privileged_action("delete-box", Some(&target), None, None, false, false);
                            }
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54)).clicked() {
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
                            if styled_btn(ui, "打开 SandMan.exe", egui::Color32::from_rgb(37, 99, 235)).clicked() {
                                let sm = self.cfg.sandman_exe();
                                if sm.exists() {
                                    let _ = Command::new(&sm).spawn();
                                }
                                self.modal = ModalState::None;
                            }
                            if styled_btn(ui, "取消", egui::Color32::from_rgb(38, 43, 54)).clicked() {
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
                        ui.set_width(420.0);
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
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .size(13.0)
                .color(egui::Color32::from_rgb(249, 250, 251)),
        )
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
            fonts
                .font_data
                .insert("cn_sys".to_owned(), std::sync::Arc::new(egui::FontData::from_owned(data)));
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

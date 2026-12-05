#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod sandboxie;
mod ui;
mod winapi;

use std::path::PathBuf;
use std::process::ExitCode;

use config::AppConfig;

fn resolve_default_config_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside_exe = dir.join("config.json");
            if beside_exe.exists() {
                return beside_exe;
            }
            // During `cargo run` from target/release or target/debug, check project root
            if let Some(target_dir) = dir.parent() {
                if let Some(proj_root) = target_dir.parent() {
                    let in_root = proj_root.join("config.json");
                    if in_root.exists() {
                        return in_root;
                    }
                }
            }
            return beside_exe;
        }
    }
    PathBuf::from("config.json")
}

struct CliArgs {
    action: Option<String>,
    box_name: Option<String>,
    new_name: Option<String>,
    color: String,
    delete_files: bool,
    close_running: bool,
    user_home: Option<String>,
    config_path: Option<PathBuf>,
}

fn parse_cli_args() -> CliArgs {
    let mut out = CliArgs {
        action: None,
        box_name: None,
        new_name: None,
        color: "#00cc66".to_string(),
        delete_files: false,
        close_running: false,
        user_home: None,
        config_path: None,
    };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--action" => out.action = iter.next(),
            "--box" => out.box_name = iter.next(),
            "--new-name" => out.new_name = iter.next(),
            "--color" => {
                if let Some(v) = iter.next() {
                    out.color = v;
                }
            }
            "--delete-files" => out.delete_files = true,
            "--close-running" => out.close_running = true,
            "--user-home" => out.user_home = iter.next(),
            "--config" => {
                if let Some(v) = iter.next() {
                    out.config_path = Some(PathBuf::from(v));
                }
            }
            _ => {}
        }
    }
    out
}

fn run_elevated_worker(cli: CliArgs, cfg_path: PathBuf) -> ExitCode {
    let mut cfg = AppConfig::load(&cfg_path, cli.user_home.as_deref());
    let action = cli.action.as_deref().unwrap_or("");

    let result = match action {
        "sync-all" => {
            sandboxie::sync_all_sandboxes(&mut cfg, &cfg_path, None, &cli.color, cli.close_running)
                .map(|res| {
                    if !res.locked_boxes.is_empty() {
                        winapi::show_message_box(
                            "部分影子目录被占用",
                            &format!(
                                "Sandboxie.ini 已同步重载，但以下沙盒仍在运行导致旧影子目录无法清理：\n{}\n\n请先关闭这些沙盒窗口，再点一次「一键同步全部配置」。",
                                res.locked_boxes.join(", ")
                            ),
                            "warning",
                        );
                    }
                })
        }
        "create-box" => {
            let bn = cli.box_name.as_deref().unwrap_or("");
            sandboxie::sync_all_sandboxes(&mut cfg, &cfg_path, Some(bn), &cli.color, false)
                .map(|_| ())
        }
        "edit-box" => {
            let bn = cli.box_name.as_deref().unwrap_or("");
            let nn = cli.new_name.as_deref().unwrap_or("");
            sandboxie::update_existing_sandbox(&mut cfg, &cfg_path, bn, nn, &cli.color).map(|_| ())
        }
        "delete-box" => {
            let bn = cli.box_name.as_deref().unwrap_or("");
            sandboxie::remove_existing_sandbox(&cfg, bn, cli.delete_files)
        }
        other => Err(format!("未知操作: {other}")),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            winapi::show_message_box("Antigravity 多账号沙盒管理器 - 操作失败", &e, "error");
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    let cli = parse_cli_args();
    let cfg_path = cli
        .config_path
        .clone()
        .unwrap_or_else(resolve_default_config_path);

    // Headless elevated worker mode (invoked by self via Win32 ShellExecuteExW "runas")
    if cli.action.is_some() {
        return run_elevated_worker(cli, cfg_path);
    }

    // Single-instance guard for GUI mode
    let _guard = match winapi::SingleInstanceGuard::try_acquire(
        "Local\\AntigravityBoxManager_Rust_SingleInstance",
    ) {
        Some(g) => g,
        None => {
            winapi::show_message_box(
                "提示",
                "Antigravity 多账号沙盒管理器已经在运行中，请检查任务栏。",
                "info",
            );
            return ExitCode::SUCCESS;
        }
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([920.0, 660.0])
            .with_min_inner_size([820.0, 560.0]),
        ..Default::default()
    };

    if let Err(e) = eframe::run_native(
        "Antigravity 多账号沙盒管理器",
        options,
        Box::new(move |cc| Ok(Box::new(ui::BoxManagerApp::new(cc, cfg_path)))),
    ) {
        winapi::show_message_box(
            "Antigravity 多账号沙盒管理器",
            &format!("启动 GUI 失败: {e}"),
            "error",
        );
        return ExitCode::from(1);
    }

    ExitCode::SUCCESS
}

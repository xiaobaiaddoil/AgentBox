#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agents;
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
    chrome: Option<String>,
    profile: Option<String>,
    progids: Option<String>,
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
        chrome: None,
        profile: None,
        progids: None,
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
            "--chrome" => out.chrome = iter.next(),
            "--profile" => out.profile = iter.next(),
            "--progids" => out.progids = iter.next(),
            _ => {}
        }
    }
    out
}

fn notify_sync_side_notes(res: &sandboxie::SyncResult) {
    if !res.locked_boxes.is_empty() {
        winapi::show_message_box(
            "AgentBox - 部分影子目录被占用",
            &format!(
                "Sandboxie.ini 已同步重载，但以下沙盒仍在运行导致旧影子目录无法移入隔离区：\n{}\n\n请先关闭这些沙盒窗口，再点一次「一键同步托管配置」。",
                res.locked_boxes.join(", ")
            ),
            "warning",
        );
    }
    if !res.quarantined_conflicts.is_empty() {
        let preview: Vec<String> = res
            .quarantined_conflicts
            .iter()
            .take(8)
            .map(|c| format!("[{}] {}", c.box_name, c.rel_path))
            .collect();
        let more = if res.quarantined_conflicts.len() > 8 {
            format!("\n... 共 {} 项冲突", res.quarantined_conflicts.len())
        } else {
            String::new()
        };
        let q_dir = res.quarantined_conflicts[0]
            .quarantine_root
            .display()
            .to_string();
        winapi::show_message_box(
            "AgentBox - 影子文件已安全移入隔离区（未覆盖宿主机）",
            &format!(
                "已无损补回 {} 个宿主机缺失文件；以下 {} 个文件因宿主机已存在而未覆盖，已保留在各自沙盒的 _agbm_quarantine 隔离区：\n{}{}\n\n示例位置：{}\n可按需手动检查或清理。",
                res.rescued_files,
                res.quarantined_conflicts.len(),
                preview.join("\n"),
                more,
                q_dir
            ),
            "info",
        );
    }
}

fn run_elevated_worker(cli: CliArgs, cfg_path: PathBuf) -> ExitCode {
    let action = cli.action.as_deref().unwrap_or("");

    // In-sandbox native Win32 Chrome Profile writer (zero reg.exe / temp files / UAC / space-splitting)
    if action == "apply-chrome-profile-in-box" {
        let cfg = AppConfig::load(&cfg_path, cli.user_home.as_deref());
        if cfg.load_error.is_some()
            && cli
                .chrome
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
        {
            return ExitCode::from(2);
        }
        let box_name = cli.box_name.as_deref().unwrap_or("");
        let chrome = cli
            .chrome
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&cfg.chrome_exe);
        let profile = cli
            .profile
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| cfg.get_box_chrome_profile(box_name));
        let progids: Vec<String> = cli
            .progids
            .as_deref()
            .unwrap_or("")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        return match sandboxie::apply_chrome_profile_in_current_process(chrome, profile, &progids) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }

    let mut cfg = AppConfig::load(&cfg_path, cli.user_home.as_deref());
    if let Some(ref err) = cfg.load_error {
        winapi::show_message_box("AgentBox - 配置异常", err, "error");
        return ExitCode::from(1);
    }

    let result = match action {
        "sync-all" => sandboxie::sync_all_sandboxes(
            &mut cfg,
            &cfg_path,
            None,
            &cli.color,
            cli.close_running,
        )
        .map(|res| notify_sync_side_notes(&res)),
        "create-box" => {
            let bn = cli.box_name.as_deref().unwrap_or("");
            sandboxie::sync_all_sandboxes(&mut cfg, &cfg_path, Some(bn), &cli.color, false)
                .map(|res| notify_sync_side_notes(&res))
        }
        "edit-box" => {
            let bn = cli.box_name.as_deref().unwrap_or("");
            let nn = cli.new_name.as_deref().unwrap_or("");
            sandboxie::update_existing_sandbox(&mut cfg, &cfg_path, bn, nn, &cli.color)
                .map(|res| notify_sync_side_notes(&res))
        }
        "delete-box" => {
            let bn = cli.box_name.as_deref().unwrap_or("");
            sandboxie::remove_existing_sandbox(&mut cfg, &cfg_path, bn, cli.delete_files)
        }
        other => Err(format!("未知操作: {other}")),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            winapi::show_message_box("AgentBox - 操作失败", &e, "error");
            ExitCode::from(1)
        }
    }
}

fn load_app_icon() -> egui::IconData {
    const ICON_RGBA: &[u8] = include_bytes!("../assets/icon_64.rgba");
    egui::IconData {
        rgba: ICON_RGBA.to_vec(),
        width: 64,
        height: 64,
    }
}

fn main() -> ExitCode {
    let cli = parse_cli_args();
    let cfg_path = cli
        .config_path
        .clone()
        .unwrap_or_else(resolve_default_config_path);

    if cli.action.is_some() {
        return run_elevated_worker(cli, cfg_path);
    }

    let _guard = match winapi::SingleInstanceGuard::try_acquire("Local\\AgentBox_SingleInstance_v2")
    {
        Some(g) => g,
        None => {
            winapi::show_message_box(
                "AgentBox",
                "AgentBox 已经在运行中，请检查任务栏。",
                "info",
            );
            return ExitCode::SUCCESS;
        }
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1020.0, 720.0])
            .with_min_inner_size([880.0, 620.0])
            .with_icon(load_app_icon()),
        ..Default::default()
    };

    if let Err(e) = eframe::run_native(
        "AgentBox — 多账号 AI Agent 沙箱管理器 v2.0.0",
        options,
        Box::new(move |cc| Ok(Box::new(ui::BoxManagerApp::new(cc, cfg_path)))),
    ) {
        winapi::show_message_box("AgentBox", &format!("启动 GUI 失败: {e}"), "error");
        return ExitCode::from(1);
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_icon_bytes_match_64x64_rgba() {
        let icon = load_app_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
    }
}

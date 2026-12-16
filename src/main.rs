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
            let is_cargo_profile_dir = dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case("debug") || n.eq_ignore_ascii_case("release"))
                .unwrap_or(false);
            if is_cargo_profile_dir {
                if let Some(target_dir) = dir.parent() {
                    let is_target_dir = target_dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.eq_ignore_ascii_case("target"))
                        .unwrap_or(false);
                    if is_target_dir {
                        if let Some(proj_root) = target_dir.parent() {
                            let in_root = proj_root.join("config.json");
                            if in_root.exists() {
                                return in_root;
                            }
                        }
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
    chrome_b64: Option<String>,
    profile: Option<String>,
    profile_b64: Option<String>,
    clear_profile: bool,
    progids: Option<String>,
    relay_port: Option<u16>,
    configured_relay_port: Option<u16>,
    fallback_enable: u32,
    fallback_server: String,
    fallback_override: String,
    apply_relay: bool,
    apply_chrome: bool,
    clear_wincred: bool,
    clear_openai_wincred: bool,
    clear_openai_auth_files: bool,
    launch_exe: Option<String>,
    theme_vbs: Option<String>,
    url: Option<String>,
    passthrough_args: Vec<String>,
}

fn parse_cli_args_from<I: IntoIterator<Item = String>>(args: I) -> CliArgs {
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
        chrome_b64: None,
        profile: None,
        profile_b64: None,
        clear_profile: false,
        progids: None,
        relay_port: None,
        configured_relay_port: None,
        fallback_enable: 0,
        fallback_server: String::new(),
        fallback_override: String::new(),
        apply_relay: false,
        apply_chrome: false,
        clear_wincred: false,
        clear_openai_wincred: false,
        clear_openai_auth_files: false,
        launch_exe: None,
        theme_vbs: None,
        url: None,
        passthrough_args: Vec::new(),
    };
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--" => {
                out.passthrough_args = iter.collect();
                break;
            }
            "--action" => {
                let next_act = iter.next();
                let is_proto_sink = next_act.as_deref() == Some(winapi::ANTIGRAVITY_PROTOCOL_ACTION_MARKER);
                out.action = next_act;
                if is_proto_sink {
                    break;
                }
            }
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
            "--chrome-b64" => out.chrome_b64 = iter.next(),
            "--profile" => out.profile = iter.next(),
            "--profile-b64" => out.profile_b64 = iter.next(),
            "--clear-profile" => out.clear_profile = true,
            "--progids" => out.progids = iter.next(),
            "--relay-port" => out.relay_port = iter.next().and_then(|s| s.parse::<u16>().ok()),
            "--configured-relay-port" => {
                out.configured_relay_port = iter.next().and_then(|s| s.parse::<u16>().ok());
            }
            "--fallback-enable" => {
                if let Some(v) = iter.next().and_then(|s| s.parse::<u32>().ok()) {
                    out.fallback_enable = v;
                }
            }
            "--fallback-server" => {
                if let Some(v) = iter.next() {
                    out.fallback_server = v;
                }
            }
            "--fallback-override" => {
                if let Some(v) = iter.next() {
                    out.fallback_override = v;
                }
            }
            "--apply-relay" => out.apply_relay = true,
            "--apply-chrome" => out.apply_chrome = true,
            "--clear-wincred" => out.clear_wincred = true,
            "--clear-openai-wincred" => out.clear_openai_wincred = true,
            "--clear-openai-auth-files" => out.clear_openai_auth_files = true,
            "--launch-exe" => out.launch_exe = iter.next(),
            "--theme-vbs" => out.theme_vbs = iter.next(),
            "--url" => out.url = iter.next(),
            _ => {}
        }
    }
    out
}

fn parse_cli_args_from_os(raw_args: &[std::ffi::OsString]) -> CliArgs {
    parse_cli_args_from(raw_args.iter().map(|s| s.to_string_lossy().into_owned()))
}

fn notify_sync_side_notes(res: &sandboxie::SyncResult) -> ExitCode {
    if let Some(ref reload_err) = res.reload_error {
        winapi::show_message_box(
            "AgentBox - 配置已保存但重载失败",
            &format!(
                "Sandboxie.ini 已更新，但执行 Start.exe /reload 失败：\n{reload_err}\n\n请在 Sandboxie-Plus 面板手动执行「重新加载配置」以确保新规则生效。"
            ),
            "warning",
        );
    }
    if !res.backfill_failures.is_empty() {
        let preview: Vec<String> = res
            .backfill_failures
            .iter()
            .take(8)
            .map(|f| format!("[{}] {} ({})", f.box_name, f.rel_path, f.error))
            .collect();
        let more = if res.backfill_failures.len() > 8 {
            format!("\n... 共 {} 项失败", res.backfill_failures.len())
        } else {
            String::new()
        };
        let q_dir = res.backfill_failures[0]
            .quarantine_root
            .display()
            .to_string();
        winapi::show_message_box(
            "AgentBox - 隔离区回补部分失败（原文件仍在隔离区）",
            &format!(
                "已补回 {} 个文件，但以下 {} 项回补或安全检查失败：\n{}{}\n\n原始文件仍保留在隔离区，请检查磁盘空间/权限后手动处理：\n{}",
                res.rescued_files,
                res.backfill_failures.len(),
                preview.join("\n"),
                more,
                q_dir
            ),
            "warning",
        );
    }
    if !res.locked_boxes.is_empty() {
        winapi::show_message_box(
            "AgentBox - 部分影子目录被占用或状态未知",
            &format!(
                "Sandboxie.ini 已更新，但以下沙盒仍在运行或状态未知，旧影子目录未移入隔离区：\n{}\n\n请先关闭这些沙盒窗口，再点一次「一键同步托管配置」。",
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
    reload_exit_code(res.reload_error.as_deref())
}

fn reload_exit_code(error: Option<&str>) -> ExitCode {
    if error.is_some() { ExitCode::from(2) } else { ExitCode::SUCCESS }
}

fn paths_match_canonical_or_lex(a: &std::path::Path, b: &std::path::Path) -> bool {
    let norm = |p: &std::path::Path| -> String {
        let resolved = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        resolved
            .to_string_lossy()
            .replace('/', "\\")
            .trim()
            .trim_start_matches(r"\\?\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

fn run_elevated_worker(cli: CliArgs, cfg_path: PathBuf) -> ExitCode {
    let action = cli.action.as_deref().unwrap_or("");

    // No-op sink for host `antigravity://oauth-success/` when user opted in to protocol guard
    if action == winapi::ANTIGRAVITY_PROTOCOL_ACTION_MARKER {
        return ExitCode::SUCCESS;
    }

    // In-sandbox ShellExecute URL opener (replaces `cmd.exe /c start "" <url>`)
    if action == "open-url-in-box" {
        if !winapi::is_in_sandbox() {
            return ExitCode::from(2);
        }
        let Some(raw_url) = cli.url.as_deref() else {
            return ExitCode::from(1);
        };
        let trimmed = raw_url.trim();
        if !sandboxie::is_safe_http_url(trimmed) {
            return ExitCode::from(1);
        }
        return match winapi::open_http_url_via_shell(trimmed) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }

    // In-sandbox native WinCred tombstone writer (never touches host Credential Manager)
    if action == "clear-antigravity-wincred-in-box" {
        return match winapi::tombstone_antigravity_wincred_in_sandbox() {
            Ok(_) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }

    if action == "clear-openai-wincred-in-box" {
        return match winapi::tombstone_openai_wincred_in_sandbox() {
            Ok(_) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }

    // Combined single-invocation in-sandbox preflight + target launcher (eliminates cold-start SBIE2308 race)
    if action == "prepare-box-in-box" {
        let progids: Vec<String> = cli
            .progids
            .as_deref()
            .unwrap_or("")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let decoded_chrome = cli
            .chrome_b64
            .as_deref()
            .and_then(sandboxie::decode_base64_utf8)
            .or(cli.chrome)
            .unwrap_or_default();
        let decoded_profile = cli
            .profile_b64
            .as_deref()
            .and_then(sandboxie::decode_base64_utf8)
            .or(cli.profile)
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let req = sandboxie::PrepareBoxRequest {
            apply_relay: cli.apply_relay,
            relay_port: cli.relay_port.filter(|&p| p > 0),
            configured_relay_port: cli.configured_relay_port.unwrap_or(17890),
            fallback_enable: cli.fallback_enable,
            fallback_server: cli.fallback_server,
            fallback_override: cli.fallback_override,
            apply_chrome: cli.apply_chrome,
            chrome_exe: decoded_chrome,
            chrome_profile: decoded_profile,
            progids,
            clear_wincred: cli.clear_wincred,
            clear_openai_wincred: cli.clear_openai_wincred,
            clear_openai_auth_files: cli.clear_openai_auth_files,
            launch_exe: cli.launch_exe,
            launch_args: cli.passthrough_args,
            theme_vbs: cli.theme_vbs,
        };
        return ExitCode::from(sandboxie::prepare_box_in_current_process(&req));
    }

    // In-sandbox native Win32 Chrome Profile writer (zero reg.exe / temp files / UAC / space-splitting)
    if action == "apply-chrome-profile-in-box" {
        let progids: Vec<String> = cli
            .progids
            .as_deref()
            .unwrap_or("")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let explicit_chrome = match cli
            .chrome_b64
            .as_deref()
            .and_then(sandboxie::decode_base64_utf8)
            .or(cli.chrome)
        {
            Some(raw) => {
                let trimmed = raw.trim().to_string();
                if trimmed.is_empty() {
                    return ExitCode::from(1);
                }
                Some(trimmed)
            }
            None => None,
        };
        let explicit_profile = if cli.clear_profile {
            Some(String::new())
        } else {
            cli.profile_b64
                .as_deref()
                .and_then(sandboxie::decode_base64_utf8)
                .or(cli.profile)
        };
        if let (Some(chrome), Some(raw_profile)) = (&explicit_chrome, &explicit_profile) {
            let profile = Some(raw_profile.trim()).filter(|s| !s.is_empty());
            return match sandboxie::apply_chrome_profile_in_current_process(
                chrome, profile, &progids,
            ) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::from(1),
            };
        }

        let cfg = AppConfig::load_with_backup(&cfg_path, cli.user_home.as_deref(), false);
        if cfg.load_error.is_some() {
            return ExitCode::from(2);
        }
        let box_name = cli.box_name.as_deref().unwrap_or("");
        let chrome = explicit_chrome.as_deref().unwrap_or(&cfg.chrome_exe);
        let profile = match explicit_profile.as_deref() {
            Some(p) => Some(p.trim()).filter(|s| !s.is_empty()),
            None => cfg.get_box_chrome_profile(box_name),
        };
        return match sandboxie::apply_chrome_profile_in_current_process(chrome, profile, &progids) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }

    // In-sandbox native Win32 unified relay proxy writer (isolated to sandbox RegHive, never touches host)
    if action == "apply-relay-proxy-in-box" {
        return match sandboxie::apply_relay_proxy_in_current_process(
            cli.relay_port.filter(|&p| p > 0),
            cli.configured_relay_port.unwrap_or(17890),
            cli.fallback_enable,
            &cli.fallback_server,
            &cli.fallback_override,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(1),
        };
    }

    if winapi::is_admin() {
        let default_cfg = resolve_default_config_path();
        if !paths_match_canonical_or_lex(&cfg_path, &default_cfg) {
            winapi::show_message_box(
                "AgentBox - 安全拦截",
                &format!(
                    "提权模式仅允许使用本程序默认配置文件 ({})，已拒绝外部 --config 参数 ({})。",
                    default_cfg.display(),
                    cfg_path.display()
                ),
                "error",
            );
            return ExitCode::from(1);
        }
    }

    let mut cfg = AppConfig::load_with_backup(&cfg_path, cli.user_home.as_deref(), false);
    if let Some(ref err) = cfg.load_error {
        winapi::show_message_box("AgentBox - 配置异常", err, "error");
        return ExitCode::from(1);
    }

    if winapi::is_admin()
        && !winapi::is_trusted_elevated_sandboxie_dir(std::path::Path::new(&cfg.sandboxie_dir))
    {
        winapi::show_message_box(
            "AgentBox - 安全拦截",
            &format!(
                "提权安全校验未通过：配置的 Sandboxie-Plus 目录 [{}] 与本机受信任的 SbieSvc 服务安装路径不一致或包含重解析点，已拒绝以管理员权限执行操作。",
                cfg.sandboxie_dir
            ),
            "error",
        );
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
            sandboxie::remove_existing_sandbox(&mut cfg, &cfg_path, bn, cli.delete_files).map(
                |reload_err| {
                    if let Some(ref re) = reload_err {
                        winapi::show_message_box(
                            "AgentBox - 配置已删除但重载失败",
                            &format!(
                                "沙盒 [{bn}] 已从配置移除，但执行 Start.exe /reload 失败：\n{re}\n\n请在 Sandboxie-Plus 面板手动重载配置。"
                            ),
                            "warning",
                        );
                    }
                    reload_exit_code(reload_err.as_deref())
                },
            )
        }
        other => Err(format!("未知操作: {other}")),
    };

    match result {
        Ok(code) => code,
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

/// Detects direct URL relay invocations inside a sandbox, e.g.:
/// `AgentBox.exe "https://auth.openai.com/oauth/authorize?a=1&b=http%3A%2F%2F..."`
/// or `AgentBox.exe -- "https://..."` or `AgentBox.exe --single-argument "https://..."`
/// produced by Rust `webbrowser-rs` (`codex login`, `ASSOCSTR_EXECUTABLE`) or `ShellExecuteW`.
fn extract_sandbox_relay_url_from<I, S>(args: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.into()).collect();
    if items.iter().any(|a| a == "--action") {
        return None;
    }
    let candidate = match items.as_slice() {
        [single] => single.trim(),
        [sep, url] if sep == "--" || sep.eq_ignore_ascii_case("--single-argument") => url.trim(),
        _ => return None,
    };
    if sandboxie::is_safe_browser_http_url(candidate) {
        Some(candidate.to_string())
    } else {
        None
    }
}

fn should_reject_sandbox_unexpected_args(
    in_sandbox: bool,
    raw_args: &[std::ffi::OsString],
    cli: &CliArgs,
) -> bool {
    in_sandbox && !raw_args.is_empty() && cli.action.is_none() && cli.config_path.is_none()
}

fn main() -> ExitCode {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let in_sandbox = winapi::is_in_sandbox();
    if in_sandbox {
        let utf8_args: Option<Vec<String>> = raw_args
            .iter()
            .map(|a| a.to_str().map(|s| s.to_string()))
            .collect();
        if let Some(args) = utf8_args {
            if let Some(url) = extract_sandbox_relay_url_from(args) {
                return match sandboxie::open_url_in_bound_chrome_from_sandbox(&url) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(_) => ExitCode::from(1),
                };
            }
        }
    }

    let cli = parse_cli_args_from_os(&raw_args);
    let cfg_path = cli
        .config_path
        .clone()
        .unwrap_or_else(resolve_default_config_path);

    if cli.action.is_some() {
        return run_elevated_worker(cli, cfg_path);
    }
    if should_reject_sandbox_unexpected_args(in_sandbox, &raw_args, &cli) {
        return ExitCode::from(1);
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
            .with_inner_size([1140.0, 760.0])
            .with_min_inner_size([960.0, 650.0])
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

    #[test]
    fn parse_cli_args_stops_at_double_dash() {
        let parsed = parse_cli_args_from([
            "--action".to_string(),
            winapi::ANTIGRAVITY_PROTOCOL_ACTION_MARKER.to_string(),
            "--".to_string(),
            "--action".to_string(),
            "delete-box".to_string(),
            "--box".to_string(),
            "box1".to_string(),
            "--delete-files".to_string(),
        ]);
        assert_eq!(
            parsed.action.as_deref(),
            Some(winapi::ANTIGRAVITY_PROTOCOL_ACTION_MARKER)
        );
        assert!(parsed.box_name.is_none());
        assert!(!parsed.delete_files);

        // Even without explicit "--", protocol sink action must stop parsing immediately
        let parsed_no_sep = parse_cli_args_from([
            "--action".to_string(),
            winapi::ANTIGRAVITY_PROTOCOL_ACTION_MARKER.to_string(),
            "--action".to_string(),
            "delete-box".to_string(),
            "--box".to_string(),
            "box1".to_string(),
        ]);
        assert_eq!(
            parsed_no_sep.action.as_deref(),
            Some(winapi::ANTIGRAVITY_PROTOCOL_ACTION_MARKER)
        );
        assert!(parsed_no_sep.box_name.is_none());
    }

    #[test]
    fn reload_exit_code_and_sandbox_arg_rejection() {
        assert_eq!(reload_exit_code(None), ExitCode::SUCCESS);
        assert_eq!(reload_exit_code(Some("failed")), ExitCode::from(2));

        let bad_url_args = vec![std::ffi::OsString::from("file:///C:/Windows/win.ini")];
        let cli = parse_cli_args_from_os(&bad_url_args);
        assert!(should_reject_sandbox_unexpected_args(true, &bad_url_args, &cli));
        assert!(!should_reject_sandbox_unexpected_args(false, &bad_url_args, &cli));
        assert!(!should_reject_sandbox_unexpected_args(true, &[], &parse_cli_args_from_os(&[])));
    }

    #[test]
    fn parse_cli_args_captures_passthrough_after_double_dash_and_prepare_flags() {
        let parsed = parse_cli_args_from([
            "--action".to_string(),
            "prepare-box-in-box".to_string(),
            "--box".to_string(),
            "box1".to_string(),
            "--apply-relay".to_string(),
            "--apply-chrome".to_string(),
            "--clear-wincred".to_string(),
            "--clear-openai-wincred".to_string(),
            "--clear-openai-auth-files".to_string(),
            "--launch-exe".to_string(),
            r"D:\Program Files\Antigravity\Antigravity.exe".to_string(),
            "--".to_string(),
            "--no-sandbox".to_string(),
            "--action".to_string(),
            "delete-box".to_string(),
            "--proxy-server=http://127.0.0.1:17890".to_string(),
        ]);
        assert_eq!(parsed.action.as_deref(), Some("prepare-box-in-box"));
        assert!(parsed.apply_relay);
        assert!(parsed.apply_chrome);
        assert!(parsed.clear_wincred);
        assert!(parsed.clear_openai_wincred);
        assert!(parsed.clear_openai_auth_files);
        assert_eq!(
            parsed.launch_exe.as_deref(),
            Some(r"D:\Program Files\Antigravity\Antigravity.exe")
        );
        assert!(!parsed.delete_files);
        assert_eq!(
            parsed.passthrough_args,
            vec![
                "--no-sandbox",
                "--action",
                "delete-box",
                "--proxy-server=http://127.0.0.1:17890"
            ]
        );
    }

    #[test]
    fn extract_sandbox_relay_url_accepts_http_urls_and_rejects_actions_or_unsafe_schemes() {
        let oauth_url = "https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_123&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback&scope=openid%20profile";
        assert_eq!(
            extract_sandbox_relay_url_from([oauth_url]),
            Some(oauth_url.to_string())
        );
        assert_eq!(
            extract_sandbox_relay_url_from(["--", oauth_url]),
            Some(oauth_url.to_string())
        );
        assert_eq!(
            extract_sandbox_relay_url_from(["--single-argument", oauth_url]),
            Some(oauth_url.to_string())
        );
        assert!(extract_sandbox_relay_url_from(["--action", "sync-all"]).is_none());
        assert!(extract_sandbox_relay_url_from(["file:///C:/Windows/win.ini"]).is_none());
        assert!(extract_sandbox_relay_url_from(["javascript:alert(1)"]).is_none());
        assert!(extract_sandbox_relay_url_from(["https://a.com/a\"b"]).is_none());
        assert!(extract_sandbox_relay_url_from(["https://a.com", "https://b.com"]).is_none());
    }
}

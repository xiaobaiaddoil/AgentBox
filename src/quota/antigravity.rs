use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

use super::{
    QuotaBucket, QuotaError, QuotaErrorKind, QuotaQueryContext, QuotaReport, now_unix_secs,
    sanitize_display_label,
};
use crate::{config::AppConfig, sandboxie, updater};

const MAX_GROUPS: usize = 16;
const MAX_BUCKETS_PER_GROUP: usize = 16;
const MAX_TOTAL_BUCKETS: usize = 32;
const MAX_GROUP_NAME_CHARS: usize = 48;

fn valid_exe(path: &Path) -> bool {
    path.is_file() && !sandboxie::path_has_any_reparse_point_from_root(path)
}

pub(crate) fn detect_agy_exe(cfg: &AppConfig) -> Option<PathBuf> {
    let trimmed = cfg.user_home.trim();
    if !trimmed.is_empty() {
        let home = Path::new(trimmed);
        if let Some(p) = [r"AppData\Local\agy\bin\agy.exe", r".gemini\bin\agy.exe"]
            .into_iter()
            .map(|rel| home.join(rel))
            .find(|p| valid_exe(p))
        {
            return Some(p);
        }
    }
    crate::agents::find_in_path(&["agy.exe"]).filter(|p| valid_exe(p))
}

fn agy_exe(cfg: &AppConfig) -> Result<PathBuf, QuotaError> {
    detect_agy_exe(cfg).ok_or_else(|| {
        QuotaError::new(
            QuotaErrorKind::ToolMissing,
            "未检测到 agy.exe，请先在「更新」页安装 Antigravity CLI",
        )
    })
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), QuotaError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(QuotaError::new(QuotaErrorKind::Network, "查询已取消"));
    }
    Ok(())
}

fn check_common_guards(ctx: &QuotaQueryContext) -> Result<(), QuotaError> {
    if ctx.is_admin {
        return Err(QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "当前以管理员权限运行，为避免高权限执行外部 CLI 已禁止查询 Antigravity 额度",
        ));
    }
    if ctx.is_security_stale() {
        return Err(QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "安全状态已变更，本次查询已中止，请重试",
        ));
    }
    Ok(())
}

pub(crate) fn query_host(
    ctx: &QuotaQueryContext,
    cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    check_cancel(cancel)?;
    check_common_guards(ctx)?;
    let exe = agy_exe(&ctx.cfg)?;
    let _agy_lock = updater::verify_locked_publisher(&exe, "Google LLC").map_err(|_| {
        QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "agy.exe 未通过 Google LLC 数字签名核验",
        )
    })?;
    check_common_guards(ctx)?;
    run_usage(Command::new(&exe), "agy usage", cancel)
}

pub(crate) fn query_box(
    ctx: &QuotaQueryContext,
    box_name: &str,
    cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    check_cancel(cancel)?;
    let blocked = QuotaErrorKind::SandboxBlocked;
    if ctx.in_sandbox {
        return Err(QuotaError::new(
            blocked,
            "AgentBox 当前运行于沙盒内，无法跨沙盒查询其他账号额度",
        ));
    }
    check_common_guards(ctx)?;
    if ctx.ini_read_error.is_some() || ctx.last_reload_error.is_some() {
        return Err(QuotaError::new(
            blocked,
            "Sandboxie 配置存在未修复异常，请先同步并重载后再查询",
        ));
    }
    if ctx
        .active_login_box
        .as_deref()
        .is_some_and(|b| b.eq_ignore_ascii_case(box_name))
    {
        return Err(QuotaError::new(
            blocked,
            "该沙盒正在执行登录流程，暂不可查询额度",
        ));
    }
    if box_name.is_empty()
        || !box_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(QuotaError::new(blocked, "沙盒名称无效"));
    }
    if let Some(err) = sandboxie::check_antigravity_auth_isolation_error(&ctx.cfg, box_name) {
        return Err(QuotaError::new(blocked, format!("隔离预检未通过：{err}")));
    }
    let box_dir = sandboxie::resolve_box_data_dir_authoritative(&ctx.cfg, box_name).map_err(|_| {
        QuotaError::new(blocked, "无法权威解析沙盒数据目录，请检查 Sandboxie.ini")
    })?;
    let box_user = box_dir.join(r"user\current");
    match sandboxie::antigravity_launch_isolation(&ctx.cfg, box_name, "ag_agent", &box_user) {
        Ok(None) => {}
        Ok(Some(_)) => {
            return Err(QuotaError::new(
                blocked,
                "该沙盒尚未完成 Antigravity 凭据隔断准备，请先从「工作台」启动一次或重新同步",
            ));
        }
        Err(err) => {
            return Err(QuotaError::new(blocked, format!("隔离预检未通过：{err}")));
        }
    }
    let start = Path::new(ctx.cfg.sandboxie_dir.trim()).join("Start.exe");
    if !valid_exe(&start) {
        return Err(QuotaError::new(
            QuotaErrorKind::ToolMissing,
            "未找到 Sandboxie Start.exe，请检查管理页基础路径",
        ));
    }
    let _start_lock = updater::open_verified_readonly_file(&start).map_err(|_| {
        QuotaError::new(blocked, "Sandboxie Start.exe 路径校验失败")
    })?;
    let exe = agy_exe(&ctx.cfg)?;
    let _agy_lock = updater::verify_locked_publisher(&exe, "Google LLC").map_err(|_| {
        QuotaError::new(blocked, "agy.exe 未通过 Google LLC 数字签名核验")
    })?;
    check_common_guards(ctx)?;
    let mut cmd = Command::new(&start);
    cmd.arg(format!("/box:{box_name}"))
        .args(["/silent", "/hide_window", "/wait"])
        .arg(&exe);
    run_usage(cmd, &format!("Start.exe [{box_name}] agy usage"), cancel)
}

fn run_usage(
    mut cmd: Command,
    label: &str,
    cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    check_cancel(cancel)?;
    cmd.args(["usage", "--json"]).creation_flags(0x0800_0000);
    let result =
        sandboxie::run_command_output_with_timeout_cancel(&mut cmd, 25_000, label, Some(cancel));
    check_cancel(cancel)?;
    let output = result.map_err(|err| QuotaError::new(QuotaErrorKind::Network, err))?;
    parse_agy_command_output(&output)
}

pub(super) fn parse_agy_command_output(output: &Output) -> Result<QuotaReport, QuotaError> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || stdout.trim_start_matches('\u{feff}').trim().is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(agy_error(&format!("{stderr}\n{stdout}")));
    }
    parse_agy_usage_json(&stdout, now_unix_secs())
}

// Diagnostics may contain credentials. Only return short, fixed messages to the UI.
fn agy_error(text: &str) -> QuotaError {
    let text = text.to_ascii_lowercase().replace(['_', '-'], " ");
    let has = |patterns: &[&str]| patterns.iter().any(|p| text.contains(p));
    let code = |status: &str| {
        text.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|s| s == status)
    };
    if code("429")
        || has(&[
            "rate limit",
            "too many requests",
            "resource exhausted",
            "限流",
        ])
    {
        QuotaError::new(
            QuotaErrorKind::RateLimited,
            "Antigravity 请求限流，请稍后重试",
        )
    } else if has(&["expired", "invalid grant", "invalid token", "过期"]) {
        QuotaError::new(
            QuotaErrorKind::TokenExpired,
            "Antigravity 登录已过期，请重新登录",
        )
    } else if code("401")
        || has(&[
            "not logged in",
            "not signed in",
            "unauthenticated",
            "not authenticated",
            "login",
            "log in",
            "sign in",
            "authentication required",
            "unauthorized",
            "未登录",
        ])
    {
        QuotaError::new(
            QuotaErrorKind::NotLoggedIn,
            "未登录 Antigravity，请先在该沙盒内登录",
        )
    } else {
        QuotaError::new(
            QuotaErrorKind::Network,
            "Antigravity 额度查询失败，请检查网络后重试",
        )
    }
}

fn field<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn parse_agy_usage_json(stdout: &str, now_unix: u64) -> Result<QuotaReport, QuotaError> {
    let stdout = stdout.trim_start_matches('\u{feff}').trim();
    let mut data = stdout
        .lines()
        .rev()
        .find_map(|line| {
            let line = line.trim().trim_start_matches('\u{feff}');
            let obj: Value = serde_json::from_str(line).ok()?;
            (obj.get("status").is_some() || obj.get("command").is_some()).then_some(obj)
        })
        .or_else(|| {
            let json = stdout.get(stdout.find('{')?..=stdout.rfind('}')?)?;
            serde_json::from_str(json).ok()
        })
        .ok_or_else(|| agy_error(stdout))?;

    if let Some(status) = data.get("status")
        && !status
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("SUCCESS"))
    {
        return Err(agy_error(&format!(
            "{} {} {} {}",
            status, data["error"], data["message"], data["response"]
        )));
    }
    let invalid = || QuotaError::new(QuotaErrorKind::Network, "未能解析 Antigravity 额度数据");
    let groups = data
        .pointer_mut("/command/data/groups")
        .and_then(Value::as_array_mut)
        .ok_or_else(invalid)?;
    let mut buckets = Vec::new();
    for group in groups.iter_mut().take(MAX_GROUPS) {
        if buckets.len() >= MAX_TOTAL_BUCKETS {
            break;
        }
        let raw_name = field(group, "name").unwrap_or_default();
        let mapped = match raw_name {
            "Gemini Models" => "Gemini",
            "Claude and GPT models" => "Claude & GPT",
            other => other,
        };
        let Some(name) = sanitize_display_label(mapped, MAX_GROUP_NAME_CHARS) else {
            return Err(invalid());
        };
        let windows = group
            .get_mut("buckets")
            .and_then(Value::as_array_mut)
            .ok_or_else(invalid)?;
        windows.sort_by_key(|b| match field(b, "window") {
            Some("5h") => 0,
            Some("weekly") => 1,
            _ => 2,
        });
        for bucket in windows.iter().take(MAX_BUCKETS_PER_GROUP) {
            if buckets.len() >= MAX_TOTAL_BUCKETS {
                break;
            }
            let label = match field(bucket, "window") {
                Some("5h") => "5h 窗口".to_string(),
                Some("weekly") => "周限额".to_string(),
                _ => field(bucket, "name")
                    .or_else(|| field(bucket, "id"))
                    .and_then(|raw| sanitize_display_label(raw, 32))
                    .ok_or_else(invalid)?,
            };
            let fraction = bucket["remaining_fraction"].as_f64().ok_or_else(invalid)?;
            if !fraction.is_finite() {
                return Err(invalid());
            }
            buckets.push(QuotaBucket {
                group: name.clone(),
                label,
                remaining_fraction: (fraction as f32).clamp(0.0, 1.0),
                reset_at_unix: field(bucket, "reset_time")
                    .filter(|s| s.is_ascii())
                    .and_then(super::parse_rfc3339_unix),
                detail: None,
            });
        }
    }
    if buckets.is_empty() {
        return Err(invalid());
    }
    Ok(QuotaReport {
        plan: None,
        account_label: None,
        buckets,
        extra_note: None,
        checked_at_unix: now_unix,
    })
}

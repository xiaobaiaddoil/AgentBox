use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

use super::{
    QuotaBucket, QuotaError, QuotaErrorKind, QuotaQueryContext, QuotaReport, now_unix_secs,
    sanitize_display_label,
};
use crate::{config::AppConfig, sandboxie, updater, winapi};

const MAX_GROUPS: usize = 16;
const MAX_BUCKETS_PER_GROUP: usize = 16;
const MAX_TOTAL_BUCKETS: usize = 32;
const MAX_GROUP_NAME_CHARS: usize = 48;
const MAX_HELPER_STREAM_BYTES: usize = 2 * 1024 * 1024;
const MAX_HELPER_FILE_BYTES: u64 = 4 * 1024 * 1024;
const HELPER_FILE_PREFIX: &str = "agentbox-agy-quota-";
const AGY_HOST_TIMEOUT_MS: u64 = 30_000;
const AGY_BOX_HELPER_TIMEOUT_MS: u64 = 25_000;
const AGY_BOX_TOTAL_TIMEOUT_MS: u64 = 32_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct AgyHelperResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub(super) struct TempFileGuard(pub(super) PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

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

fn normalize_path_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    resolved
        .to_string_lossy()
        .replace('/', "\\")
        .trim()
        .trim_start_matches(r"\\?\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

pub(super) fn is_valid_helper_out_path(path: &Path, expected_temp_dir: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    if normalize_path_key(parent) != normalize_path_key(expected_temp_dir) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.starts_with(HELPER_FILE_PREFIX)
        && name.ends_with(".json")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(super) fn create_helper_output_file() -> Result<TempFileGuard, QuotaError> {
    let temp_dir = std::env::temp_dir();
    if sandboxie::path_has_any_reparse_point_from_root(&temp_dir) {
        return Err(QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "系统临时目录含重解析点，已中止沙盒额度查询",
        ));
    }
    let stem = temp_dir.join(HELPER_FILE_PREFIX);
    for _ in 0..8 {
        let candidate =
            PathBuf::from(format!("{}.json", winapi::unique_temp_path(&stem).display()));
        if !is_valid_helper_out_path(&candidate, &temp_dir) {
            return Err(QuotaError::new(
                QuotaErrorKind::SandboxBlocked,
                "沙盒额度查询临时文件路径校验失败",
            ));
        }
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&candidate)
        {
            Ok(_) => return Ok(TempFileGuard(candidate)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                return Err(QuotaError::new(
                    QuotaErrorKind::Network,
                    "无法创建沙盒额度查询临时输出文件",
                ));
            }
        }
    }
    Err(QuotaError::new(
        QuotaErrorKind::Network,
        "无法分配唯一的沙盒额度查询临时文件",
    ))
}

/// Runs inside a Sandboxie sandbox via `AgentBox.exe --action agy-usage-in-box`.
/// Executes `agy.exe usage --json`, captures its stdout/stderr directly via OS pipes,
/// and writes a JSON envelope into the host-precreated temp output file.
pub(crate) fn run_agy_usage_in_box(agy_b64: Option<&str>, out_b64: Option<&str>) -> bool {
    if !winapi::is_in_sandbox() {
        return false;
    }
    let Some(agy_raw) = agy_b64.and_then(sandboxie::decode_base64_utf8) else {
        return false;
    };
    let Some(out_raw) = out_b64.and_then(sandboxie::decode_base64_utf8) else {
        return false;
    };
    let agy_path = PathBuf::from(agy_raw.trim());
    let out_path = PathBuf::from(out_raw.trim());
    let temp_dir = std::env::temp_dir();
    if !is_valid_helper_out_path(&out_path, &temp_dir)
        || sandboxie::path_has_any_reparse_point_from_root(&out_path)
    {
        return false;
    }
    let Ok(_agy_lock) = updater::verify_locked_publisher(&agy_path, "Google LLC") else {
        return false;
    };
    let mut cmd = Command::new(&agy_path);
    cmd.args(["usage", "--json"]).creation_flags(0x0800_0000);
    let payload = match sandboxie::run_command_output_with_timeout(
        &mut cmd,
        AGY_BOX_HELPER_TIMEOUT_MS,
        "agy usage",
    ) {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(
                &out.stdout[..out.stdout.len().min(MAX_HELPER_STREAM_BYTES)],
            )
            .into_owned();
            let stderr = String::from_utf8_lossy(
                &out.stderr[..out.stderr.len().min(MAX_HELPER_STREAM_BYTES)],
            )
            .into_owned();
            AgyHelperResult {
                exit_code: out.status.code().unwrap_or(-1),
                stdout,
                stderr,
            }
        }
        Err(err) => AgyHelperResult {
            exit_code: -1,
            stdout: String::new(),
            stderr: err,
        },
    };
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return false;
    };
    let Ok(mut file) = OpenOptions::new()
        .write(true)
        .truncate(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&out_path)
    else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return false;
    }
    file.write_all(&bytes).is_ok()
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
    let _start_lock = updater::open_verified_readonly_file(&start)
        .map_err(|_| QuotaError::new(blocked, "Sandboxie Start.exe 路径校验失败"))?;
    let self_exe = std::env::current_exe()
        .map_err(|_| QuotaError::new(QuotaErrorKind::Network, "无法定位当前 AgentBox 程序路径"))?;
    let _self_lock = updater::open_verified_readonly_file(&self_exe)
        .map_err(|_| QuotaError::new(blocked, "当前 AgentBox 程序路径校验失败"))?;
    let exe = agy_exe(&ctx.cfg)?;
    let _agy_lock = updater::verify_locked_publisher(&exe, "Google LLC")
        .map_err(|_| QuotaError::new(blocked, "agy.exe 未通过 Google LLC 数字签名核验"))?;
    check_common_guards(ctx)?;

    let out_guard = create_helper_output_file()?;
    let agy_b64 = sandboxie::encode_base64(exe.to_string_lossy().as_bytes());
    let out_b64 = sandboxie::encode_base64(out_guard.0.to_string_lossy().as_bytes());

    let mut cmd = Command::new(&start);
    cmd.arg(format!("/box:{box_name}"))
        .args(["/silent", "/hide_window", "/wait"])
        .arg(&self_exe)
        .args([
            "--action",
            "agy-usage-in-box",
            "--agy-b64",
            &agy_b64,
            "--out-b64",
            &out_b64,
        ])
        .creation_flags(0x0800_0000);
    let label = format!("Start.exe [{box_name}] agy usage");
    let run_res = sandboxie::run_command_output_with_timeout_cancel(
        &mut cmd,
        AGY_BOX_TOTAL_TIMEOUT_MS,
        &label,
        Some(cancel),
    );
    check_cancel(cancel)?;
    let start_out = run_res.map_err(|err| QuotaError::new(QuotaErrorKind::Network, err))?;

    let (_dirs, file) = updater::open_verified_readonly_file(&out_guard.0).map_err(|_| {
        QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "沙盒额度输出临时文件校验失败",
        )
    })?;
    let mut raw = String::new();
    file.take(MAX_HELPER_FILE_BYTES)
        .read_to_string(&mut raw)
        .map_err(|_| {
            QuotaError::new(
                QuotaErrorKind::Network,
                "读取沙盒内 agy.exe 额度输出失败",
            )
        })?;
    if raw.trim().is_empty() {
        let code_note = start_out
            .status
            .code()
            .map(|c| format!("（Start.exe 退出码 {c}）"))
            .unwrap_or_default();
        return Err(QuotaError::new(
            QuotaErrorKind::Network,
            format!("沙盒内 agy.exe 未返回额度输出{code_note}，请确认该沙盒可正常启动"),
        ));
    }
    let helper: AgyHelperResult = serde_json::from_str(&raw).map_err(|_| {
        QuotaError::new(
            QuotaErrorKind::Network,
            "未能解析沙盒内 agy.exe 额度返回封装",
        )
    })?;
    parse_agy_helper_output(&helper)
}

fn run_usage(
    mut cmd: Command,
    label: &str,
    cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    check_cancel(cancel)?;
    cmd.args(["usage", "--json"]).creation_flags(0x0800_0000);
    let result = sandboxie::run_command_output_with_timeout_cancel(
        &mut cmd,
        AGY_HOST_TIMEOUT_MS,
        label,
        Some(cancel),
    );
    check_cancel(cancel)?;
    let output = result.map_err(|err| QuotaError::new(QuotaErrorKind::Network, err))?;
    parse_agy_command_output(&output)
}

pub(super) fn parse_agy_helper_output(result: &AgyHelperResult) -> Result<QuotaReport, QuotaError> {
    if result.exit_code != 0 || result.stdout.trim_start_matches('\u{feff}').trim().is_empty() {
        return Err(agy_error(&format!("{}\n{}", result.stderr, result.stdout)));
    }
    parse_agy_usage_json(&result.stdout, now_unix_secs())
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
    if has(&["超时", "timed out", "deadline exceeded", "timeout"]) {
        QuotaError::new(
            QuotaErrorKind::Network,
            "Antigravity 额度查询超时，请稍后重试",
        )
    } else if code("429")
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
            // Proto3 JSON serialization omits zero-valued float fields (`remaining_fraction == 0.0`).
            let fraction = match bucket.get("remaining_fraction") {
                None | Some(Value::Null) => 0.0,
                Some(v) => v.as_f64().ok_or_else(invalid)?,
            };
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

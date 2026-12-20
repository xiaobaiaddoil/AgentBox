use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::agents;
use crate::config::{AppConfig, CodexAuthProfileInfo};
use crate::sandboxie::{self, SandboxInfo};

pub(crate) mod antigravity;
pub(crate) mod claude;
pub(crate) mod codex;
pub(crate) mod http;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    Antigravity,
    Codex,
    ClaudeCode,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Antigravity, Provider::Codex, Provider::ClaudeCode];

    pub fn label(self) -> &'static str {
        match self {
            Provider::Antigravity => "Antigravity",
            Provider::Codex => "Codex",
            Provider::ClaudeCode => "Claude Code",
        }
    }

    pub fn short_badge(self) -> &'static str {
        match self {
            Provider::Antigravity => "AG",
            Provider::Codex => "Codex",
            Provider::ClaudeCode => "Claude",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AccountTarget {
    AntigravityHost,
    AntigravityBox(String),
    CodexProfile(String),
    CodexHost,
    CodexBox(String),
    ClaudeHost,
    ClaudeBox(String),
}

impl AccountTarget {
    pub fn provider(&self) -> Provider {
        match self {
            AccountTarget::AntigravityHost | AccountTarget::AntigravityBox(_) => {
                Provider::Antigravity
            }
            AccountTarget::CodexProfile(_)
            | AccountTarget::CodexHost
            | AccountTarget::CodexBox(_) => Provider::Codex,
            AccountTarget::ClaudeHost | AccountTarget::ClaudeBox(_) => Provider::ClaudeCode,
        }
    }

    pub fn stable_key(&self) -> String {
        match self {
            AccountTarget::AntigravityHost => "ag:host".to_string(),
            AccountTarget::AntigravityBox(b) => format!("ag:box:{}", b.to_ascii_lowercase()),
            AccountTarget::CodexProfile(id) => format!("codex:profile:{}", id.to_ascii_lowercase()),
            AccountTarget::CodexHost => "codex:host".to_string(),
            AccountTarget::CodexBox(b) => format!("codex:box:{}", b.to_ascii_lowercase()),
            AccountTarget::ClaudeHost => "claude:host".to_string(),
            AccountTarget::ClaudeBox(b) => format!("claude:box:{}", b.to_ascii_lowercase()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaBucket {
    /// Group label, e.g. "Gemini", "Claude & GPT", "Codex", "Code Review"
    pub group: String,
    /// Window label, e.g. "5h 窗口", "7天窗口", "周限额"
    pub label: String,
    /// Remaining quota fraction normalized to `0.0..=1.0`
    pub remaining_fraction: f32,
    /// Optional reset timestamp in UTC Unix seconds
    pub reset_at_unix: Option<i64>,
    /// Optional short allowlisted hint/detail (never free-form untrusted prose)
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaReport {
    pub plan: Option<String>,
    pub account_label: Option<String>,
    pub buckets: Vec<QuotaBucket>,
    pub extra_note: Option<String>,
    pub checked_at_unix: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaErrorKind {
    NotLoggedIn,
    TokenExpired,
    ToolMissing,
    SandboxBlocked,
    RateLimited,
    Network,
    Unsupported,
}

impl QuotaErrorKind {
    pub fn badge(self) -> &'static str {
        match self {
            QuotaErrorKind::NotLoggedIn => "未登录",
            QuotaErrorKind::TokenExpired => "Token 过期",
            QuotaErrorKind::ToolMissing => "缺少 CLI",
            QuotaErrorKind::SandboxBlocked => "沙盒受限",
            QuotaErrorKind::RateLimited => "请求限流",
            QuotaErrorKind::Network => "网络异常",
            QuotaErrorKind::Unsupported => "暂不支持",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum QuotaState {
    Idle,
    Loading,
    Ready(QuotaReport),
    Error {
        kind: QuotaErrorKind,
        message: String,
        checked_at_unix: u64,
    },
}

#[derive(Debug, Clone)]
pub struct QuotaItem {
    pub key: String,
    /// Tracks the currently detected account identity occupying this location/profile so
    /// switching accounts invalidates cached quota state and discards stale in-flight results.
    pub identity_fingerprint: String,
    pub provider: Provider,
    pub target: AccountTarget,
    pub title: String,
    pub subtitle: String,
    pub bound_scopes: Vec<String>,
    pub state: QuotaState,
}

#[derive(Debug, Clone)]
pub struct QuotaQueryContext {
    pub cfg: AppConfig,
    pub in_sandbox: bool,
    pub is_admin: bool,
    pub ini_read_error: Option<String>,
    pub last_reload_error: Option<String>,
    pub active_login_box: Option<String>,
    pub security_epoch: Arc<AtomicU64>,
    pub expected_security_epoch: u64,
}

impl QuotaQueryContext {
    pub fn is_security_stale(&self) -> bool {
        self.security_epoch.load(Ordering::Acquire) != self.expected_security_epoch
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaError {
    pub kind: QuotaErrorKind,
    pub message: String,
}

impl QuotaError {
    pub fn new(kind: QuotaErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Sanitizes an untrusted short display label (plan/group name) before placing it into UI state.
/// Rejects control characters and credential-shaped strings (Bearer/JWT/API keys/tokens).
pub(crate) fn sanitize_display_label(raw: &str, max_chars: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for forbidden in [
        "bearer ",
        "authorization",
        "sk-",
        "eyj",
        "api_key",
        "apikey",
        "access_token",
        "refresh_token",
        "id_token",
        "secret",
        "password",
        "cookie",
    ] {
        if lower.contains(forbidden) {
            return None;
        }
    }
    let out: String = trimmed.chars().take(max_chars).collect();
    let out = out.trim();
    if out.is_empty() {
        None
    } else {
        Some(out.to_string())
    }
}

fn safe_regular_file_exists(path: &Path) -> bool {
    if !path.is_absolute() || sandboxie::path_has_any_reparse_point_from_root(path) {
        return false;
    }
    std::fs::symlink_metadata(path)
        .map(|m| m.is_file() && !sandboxie::is_reparse_point_or_symlink(&m))
        .unwrap_or(false)
}

fn account_identity_matches(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => {
            match (
                agents::normalize_account_identity_for_dedup(x),
                agents::normalize_account_identity_for_dedup(y),
            ) {
                (Some(nx), Some(ny)) => nx == ny,
                _ => x.trim().eq_ignore_ascii_case(y.trim()),
            }
        }
        _ => false,
    }
}

fn fingerprint_for(tag: &str, display: Option<&str>) -> String {
    let norm = display
        .and_then(agents::normalize_account_identity_for_dedup)
        .or_else(|| display.map(|s| s.trim().to_ascii_lowercase()))
        .unwrap_or_default();
    format!("{tag}:{norm}")
}

/// Discovers all quota-queryable accounts across Antigravity, Codex, and Claude Code,
/// deduplicating Codex accounts only when the configured representative actually matches.
/// Pass pre-read `ini_lines` from the background snapshot worker to avoid re-reading `Sandboxie.ini`.
pub fn discover_targets(
    cfg: &AppConfig,
    sandboxes: &[SandboxInfo],
    codex_profiles: &[CodexAuthProfileInfo],
    host_accounts: &HashMap<String, String>,
    ini_lines: Option<&[String]>,
) -> Vec<QuotaItem> {
    let sandboxes: Vec<&SandboxInfo> = sandboxes
        .iter()
        .filter(|sb| !sandboxie::is_internal_codex_login_box(&sb.name))
        .collect();
    let mut items = Vec::new();
    let host_home = Path::new(cfg.user_home.trim());
    let has_host_home = !cfg.user_home.trim().is_empty();

    // 1. Antigravity (managed sandboxes + host if logged in / configured)
    let ag_enabled = cfg.is_agent_enabled("antigravity");
    let host_ag_acc = host_accounts.get("antigravity").cloned();
    if ag_enabled
        || host_ag_acc.is_some()
        || sandboxes
            .iter()
            .any(|s| s.preset_accounts.contains_key("antigravity"))
    {
        for sb in &sandboxes {
            let raw_acc = sb.preset_accounts.get("antigravity").map(String::as_str);
            let target = AccountTarget::AntigravityBox(sb.name.clone());
            items.push(QuotaItem {
                key: target.stable_key(),
                identity_fingerprint: fingerprint_for("ag", raw_acc),
                provider: Provider::Antigravity,
                target,
                title: format!("沙盒 · {}", sb.name),
                subtitle: raw_acc
                    .map(str::to_owned)
                    .unwrap_or_else(|| "未检测到 Antigravity 登录态".to_string()),
                bound_scopes: vec![sb.name.clone()],
                state: QuotaState::Idle,
            });
        }
        if let Some(acc) = host_ag_acc {
            let target = AccountTarget::AntigravityHost;
            items.push(QuotaItem {
                key: target.stable_key(),
                identity_fingerprint: fingerprint_for("ag", Some(&acc)),
                provider: Provider::Antigravity,
                target,
                title: "宿主机 · Antigravity".to_string(),
                subtitle: acc,
                bound_scopes: vec!["宿主机".to_string()],
                state: QuotaState::Idle,
            });
        }
    }

    // 2. Codex (Vault profiles + standalone host/sandboxes not equivalent to a represented target)
    let codex_enabled = cfg.is_agent_enabled("codex");
    let host_codex_acc = host_accounts.get("codex").cloned();
    let host_auth_exists =
        has_host_home && safe_regular_file_exists(&host_home.join(r".codex\auth.json"));
    let host_has_codex = host_codex_acc.is_some() || host_auth_exists;

    let host_bound_profile = cfg.host_codex_auth_profile.as_deref().and_then(|id| {
        codex_profiles
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(id))
    });
    // Only merge host into its configured Vault profile when host's actual account doesn't diverge.
    let host_covered_by_profile = host_bound_profile.is_some_and(|prof| {
        !host_has_codex
            || host_codex_acc.is_none()
            || account_identity_matches(host_codex_acc.as_deref(), Some(&prof.account_display))
    });

    if codex_enabled
        || !codex_profiles.is_empty()
        || host_has_codex
        || sandboxes
            .iter()
            .any(|s| s.preset_accounts.contains_key("codex"))
    {
        for prof in codex_profiles {
            let mut scopes = Vec::new();
            let is_host_prof = host_covered_by_profile
                && host_bound_profile.is_some_and(|h| h.id.eq_ignore_ascii_case(&prof.id));
            if is_host_prof {
                scopes.push("宿主机".to_string());
            }
            for sb in &sandboxes {
                let bound = cfg.get_box_codex_auth_profile(&sb.name);
                let sb_acc = sb.preset_accounts.get("codex").map(String::as_str);
                let acc_ok = sb_acc.is_none()
                    || account_identity_matches(sb_acc, Some(&prof.account_display));
                let bound_direct =
                    bound.is_some_and(|b| b.eq_ignore_ascii_case(&prof.id)) && acc_ok;
                let bound_via_host =
                    bound == Some(sandboxie::CODEX_AUTH_BIND_HOST) && is_host_prof && acc_ok;
                if bound_direct || bound_via_host {
                    scopes.push(sb.name.clone());
                }
            }
            let target = AccountTarget::CodexProfile(prof.id.clone());
            items.push(QuotaItem {
                key: target.stable_key(),
                identity_fingerprint: fingerprint_for(
                    "codex",
                    if prof.account_display.is_empty() {
                        Some(&prof.id)
                    } else {
                        Some(&prof.account_display)
                    },
                ),
                provider: Provider::Codex,
                target,
                title: format!("档案 · {}", prof.display_name(cfg)),
                subtitle: if prof.account_display.is_empty() {
                    "Codex 档案".to_string()
                } else {
                    prof.account_display.clone()
                },
                bound_scopes: scopes,
                state: QuotaState::Idle,
            });
        }

        // Host Codex (when not covered by an equivalent Vault profile)
        let show_host_codex = !host_covered_by_profile && host_has_codex;
        if show_host_codex {
            let target = AccountTarget::CodexHost;
            let mut scopes = vec!["宿主机".to_string()];
            for sb in &sandboxes {
                if cfg.get_box_codex_auth_profile(&sb.name) == Some(sandboxie::CODEX_AUTH_BIND_HOST)
                {
                    let sb_acc = sb.preset_accounts.get("codex").map(String::as_str);
                    if sb_acc.is_none()
                        || host_codex_acc.is_none()
                        || account_identity_matches(sb_acc, host_codex_acc.as_deref())
                    {
                        scopes.push(sb.name.clone());
                    }
                }
            }
            items.push(QuotaItem {
                key: target.stable_key(),
                identity_fingerprint: fingerprint_for("codex", host_codex_acc.as_deref()),
                provider: Provider::Codex,
                target,
                title: "宿主机 · Codex".to_string(),
                subtitle: host_codex_acc
                    .clone()
                    .unwrap_or_else(|| "宿主机独立 auth.json".to_string()),
                bound_scopes: scopes,
                state: QuotaState::Idle,
            });
        }

        // Standalone sandbox Codex (only suppress when an equivalent Vault profile or live Host covers it)
        for sb in &sandboxes {
            let Some(acc) = sb.preset_accounts.get("codex") else {
                continue;
            };
            let bound = cfg.get_box_codex_auth_profile(&sb.name);
            let covered_by_direct_profile = bound.and_then(|b| {
                codex_profiles
                    .iter()
                    .find(|p| p.id.eq_ignore_ascii_case(b))
            }).is_some_and(|p| account_identity_matches(Some(acc), Some(&p.account_display)));
            let covered_by_host = bound == Some(sandboxie::CODEX_AUTH_BIND_HOST)
                && ((host_covered_by_profile
                    && host_bound_profile.is_some_and(|p| {
                        account_identity_matches(Some(acc), Some(&p.account_display))
                    }))
                    || (show_host_codex
                        && (host_codex_acc.is_none()
                            || account_identity_matches(Some(acc), host_codex_acc.as_deref()))));
            if covered_by_direct_profile || covered_by_host {
                continue;
            }
            let target = AccountTarget::CodexBox(sb.name.clone());
            items.push(QuotaItem {
                key: target.stable_key(),
                identity_fingerprint: fingerprint_for("codex", Some(acc)),
                provider: Provider::Codex,
                target,
                title: format!("沙盒 · {}", sb.name),
                subtitle: acc.clone(),
                bound_scopes: vec![sb.name.clone()],
                state: QuotaState::Idle,
            });
        }
    }

    // 3. Claude Code (host + managed sandboxes that have credentials/account or when preset enabled)
    let claude_enabled = cfg.is_agent_enabled("claude_code");
    let host_claude_acc = host_accounts.get("claude_code").cloned();
    let host_claude_creds =
        has_host_home && safe_regular_file_exists(&host_home.join(r".claude\.credentials.json"));

    if claude_enabled || host_claude_acc.is_some() || host_claude_creds {
        let target = AccountTarget::ClaudeHost;
        items.push(QuotaItem {
            key: target.stable_key(),
            identity_fingerprint: fingerprint_for(
                "claude",
                host_claude_acc
                    .as_deref()
                    .or(if host_claude_creds { Some("creds") } else { None }),
            ),
            provider: Provider::ClaudeCode,
            target,
            title: "宿主机 · Claude Code".to_string(),
            subtitle: host_claude_acc.unwrap_or_else(|| {
                if host_claude_creds {
                    "已检测到 OAuth 凭据".to_string()
                } else {
                    "未检测到 Claude Code 登录态".to_string()
                }
            }),
            bound_scopes: vec!["宿主机".to_string()],
            state: QuotaState::Idle,
        });
    }

    for sb in &sandboxes {
        let box_acc = sb.preset_accounts.get("claude_code").cloned();
        let box_creds = ini_lines
            .map(|lines| {
                sandboxie::resolve_box_data_dir_with_lines(cfg, lines, &sb.name)
                    .join(r"user\current\.claude\.credentials.json")
            })
            .is_some_and(|p| safe_regular_file_exists(&p));
        if claude_enabled || box_acc.is_some() || box_creds {
            let target = AccountTarget::ClaudeBox(sb.name.clone());
            items.push(QuotaItem {
                key: target.stable_key(),
                identity_fingerprint: fingerprint_for(
                    "claude",
                    box_acc
                        .as_deref()
                        .or(if box_creds { Some("creds") } else { None }),
                ),
                provider: Provider::ClaudeCode,
                target,
                title: format!("沙盒 · {}", sb.name),
                subtitle: box_acc.unwrap_or_else(|| {
                    if box_creds {
                        "已检测到 OAuth 凭据".to_string()
                    } else {
                        "未检测到 Claude Code 登录态".to_string()
                    }
                }),
                bound_scopes: vec![sb.name.clone()],
                state: QuotaState::Idle,
            });
        }
    }

    items
}

/// Strictly read-only quota query for a single account target.
/// Never refreshes OAuth refresh tokens or writes back credential files.
pub fn query_target(
    ctx: &QuotaQueryContext,
    target: &AccountTarget,
    cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(QuotaError::new(QuotaErrorKind::Network, "查询已取消"));
    }
    match target {
        AccountTarget::AntigravityBox(b)
        | AccountTarget::CodexBox(b)
        | AccountTarget::ClaudeBox(b)
            if sandboxie::is_internal_codex_login_box(b) =>
        {
            return Err(QuotaError::new(
                QuotaErrorKind::SandboxBlocked,
                "内部临时登录沙盒不支持额度查询",
            ));
        }
        _ => {}
    }
    match target {
        AccountTarget::AntigravityHost => antigravity::query_host(ctx, cancel),
        AccountTarget::AntigravityBox(box_name) => antigravity::query_box(ctx, box_name, cancel),
        AccountTarget::CodexProfile(profile_id) => codex::query_profile(ctx, profile_id, cancel),
        AccountTarget::CodexHost => codex::query_host(ctx, cancel),
        AccountTarget::CodexBox(box_name) => codex::query_box(ctx, box_name, cancel),
        AccountTarget::ClaudeHost => claude::query_host(ctx, cancel),
        AccountTarget::ClaudeBox(box_name) => claude::query_box(ctx, box_name, cancel),
    }
}

fn parse_ascii_digits<T: std::str::FromStr>(slice: &str) -> Option<T> {
    if slice.is_empty() || !slice.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    slice.parse().ok()
}

/// Parses an RFC-3339 UTC/offset timestamp (e.g. `"2026-12-21T00:54:36Z"` or
/// `"2026-04-11T07:00:00.528743+00:00"`) into Unix epoch seconds without external crates.
pub fn parse_rfc3339_unix(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.len() < 20 || !s.is_ascii() {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !(bytes[10] == b'T' || bytes[10] == b't' || bytes[10] == b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = parse_ascii_digits(&s[0..4])?;
    let month: u32 = parse_ascii_digits(&s[5..7])?;
    let day: u32 = parse_ascii_digits(&s[8..10])?;
    let hour: i64 = parse_ascii_digits(&s[11..13])?;
    let min: i64 = parse_ascii_digits(&s[14..16])?;
    let sec: i64 = parse_ascii_digits(&s[17..19])?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        rest = &after_dot[digits..];
    }
    let offset_secs: i64 = if rest.eq_ignore_ascii_case("Z") {
        0
    } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        if rest.as_bytes()[3] != b':' {
            return None;
        }
        let oh: i64 = parse_ascii_digits(&rest[1..3])?;
        let om: i64 = parse_ascii_digits(&rest[4..6])?;
        if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day)?;
    Some(days * 86_400 + hour * 3600 + min * 60 + sec - offset_secs)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-from-days inverse algorithm: days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    if day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + (day as i64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Formats a remaining fraction (`0.0..=1.0`) as an integer percentage string (e.g. `"84%"`).
pub fn format_remaining_percent(remaining_fraction: f32) -> String {
    let pct = (remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
    format!("{pct}%")
}

/// Formats a reset countdown relative to `now_unix` using saturating arithmetic.
pub fn format_reset_countdown(reset_at_unix: i64, now_unix: i64) -> String {
    let diff = reset_at_unix.saturating_sub(now_unix);
    if diff <= 0 {
        return "已重置（待刷新）".to_string();
    }
    if diff <= 60 {
        return "即将重置".to_string();
    }
    let total_mins = diff.saturating_add(59) / 60;
    let days = total_mins / (24 * 60);
    let hours = (total_mins % (24 * 60)) / 60;
    let mins = total_mins % 60;
    if days > 0 {
        if hours > 0 {
            format!("{days}天 {hours}h 后重置")
        } else {
            format!("{days}天 后重置")
        }
    } else if hours > 0 {
        if mins > 0 {
            format!("{hours}h {mins}m 后重置")
        } else {
            format!("{hours}h 后重置")
        }
    } else {
        format!("{mins}m 后重置")
    }
}

/// Formats how long ago a quota entry was checked.
pub fn format_checked_age(checked_at_unix: u64, now_unix: u64) -> String {
    let diff = now_unix.saturating_sub(checked_at_unix);
    if diff < 15 {
        "刚刚".to_string()
    } else if diff < 60 {
        format!("{diff}秒前")
    } else if diff < 3600 {
        format!("{}分钟前", diff / 60)
    } else {
        format!("{}小时前", diff / 3600)
    }
}

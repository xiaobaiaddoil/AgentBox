use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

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
    /// Group label, e.g. "Gemini Models", "Claude & GPT", "主限额", "代码审查"
    pub group: String,
    /// Window label, e.g. "5h", "7d", "周限额", "Sonnet 7d"
    pub label: String,
    /// Remaining quota fraction normalized to `0.0..=1.0`
    pub remaining_fraction: f32,
    /// Optional reset timestamp in UTC Unix seconds
    pub reset_at_unix: Option<i64>,
    /// Optional human-readable hint/detail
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
    pub ini_read_error: Option<String>,
    pub last_reload_error: Option<String>,
    pub active_login_box: Option<String>,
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

/// Discovers all quota-queryable accounts across Antigravity, Codex, and Claude Code,
/// deduplicating Codex accounts already represented by a managed Vault profile.
pub fn discover_targets(
    cfg: &AppConfig,
    sandboxes: &[SandboxInfo],
    codex_profiles: &[CodexAuthProfileInfo],
    host_accounts: &HashMap<String, String>,
) -> Vec<QuotaItem> {
    let mut items = Vec::new();
    let host_home = Path::new(cfg.user_home.trim());

    // 1. Antigravity (managed sandboxes + host if logged in / configured)
    let ag_enabled = cfg.is_agent_enabled("antigravity");
    let host_ag_acc = host_accounts.get("antigravity").cloned();
    if ag_enabled || host_ag_acc.is_some() || sandboxes.iter().any(|s| s.preset_accounts.contains_key("antigravity")) {
        for sb in sandboxes {
            let acc = sb
                .preset_accounts
                .get("antigravity")
                .cloned()
                .unwrap_or_else(|| "未检测到 Antigravity 登录态".to_string());
            let target = AccountTarget::AntigravityBox(sb.name.clone());
            items.push(QuotaItem {
                key: target.stable_key(),
                provider: Provider::Antigravity,
                target,
                title: format!("沙盒 · {}", sb.name),
                subtitle: acc,
                bound_scopes: vec![sb.name.clone()],
                state: QuotaState::Idle,
            });
        }
        if let Some(acc) = host_ag_acc {
            let target = AccountTarget::AntigravityHost;
            items.push(QuotaItem {
                key: target.stable_key(),
                provider: Provider::Antigravity,
                target,
                title: "宿主机 · Antigravity".to_string(),
                subtitle: acc,
                bound_scopes: vec!["宿主机".to_string()],
                state: QuotaState::Idle,
            });
        }
    }

    // 2. Codex (Vault profiles + standalone host/sandboxes not bound to a Vault profile)
    let codex_enabled = cfg.is_agent_enabled("codex");
    let host_codex_acc = host_accounts.get("codex").cloned();
    let host_bound_profile = cfg
        .host_codex_auth_profile
        .as_deref()
        .filter(|id| codex_profiles.iter().any(|p| p.id.eq_ignore_ascii_case(id)));

    if codex_enabled
        || !codex_profiles.is_empty()
        || host_codex_acc.is_some()
        || sandboxes.iter().any(|s| s.preset_accounts.contains_key("codex"))
    {
        for prof in codex_profiles {
            let mut scopes = Vec::new();
            if host_bound_profile.is_some_and(|h| h.eq_ignore_ascii_case(&prof.id)) {
                scopes.push("宿主机".to_string());
            }
            for sb in sandboxes {
                let bound = cfg.get_box_codex_auth_profile(&sb.name);
                let bound_direct = bound.is_some_and(|b| b.eq_ignore_ascii_case(&prof.id));
                let bound_via_host = bound == Some(sandboxie::CODEX_AUTH_BIND_HOST)
                    && host_bound_profile.is_some_and(|h| h.eq_ignore_ascii_case(&prof.id));
                if bound_direct || bound_via_host {
                    scopes.push(sb.name.clone());
                }
            }
            let target = AccountTarget::CodexProfile(prof.id.clone());
            items.push(QuotaItem {
                key: target.stable_key(),
                provider: Provider::Codex,
                target,
                title: format!("档案 · {}", prof.id),
                subtitle: if prof.account_display.is_empty() {
                    "Codex 档案".to_string()
                } else {
                    prof.account_display.clone()
                },
                bound_scopes: scopes,
                state: QuotaState::Idle,
            });
        }

        // Host Codex (only if not already covered by a Vault profile)
        let host_auth_exists = !cfg.user_home.trim().is_empty()
            && host_home.join(r".codex\auth.json").is_file();
        if host_bound_profile.is_none() && (host_codex_acc.is_some() || host_auth_exists) {
            let target = AccountTarget::CodexHost;
            let mut scopes = vec!["宿主机".to_string()];
            for sb in sandboxes {
                if cfg.get_box_codex_auth_profile(&sb.name) == Some(sandboxie::CODEX_AUTH_BIND_HOST)
                {
                    scopes.push(sb.name.clone());
                }
            }
            items.push(QuotaItem {
                key: target.stable_key(),
                provider: Provider::Codex,
                target,
                title: "宿主机 · Codex".to_string(),
                subtitle: host_codex_acc.unwrap_or_else(|| "宿主机独立 auth.json".to_string()),
                bound_scopes: scopes,
                state: QuotaState::Idle,
            });
        }

        // Standalone sandbox Codex (only when not bound to a Vault profile or @host)
        for sb in sandboxes {
            let bound = cfg.get_box_codex_auth_profile(&sb.name);
            let covered_by_profile = bound.is_some_and(|b| {
                b == sandboxie::CODEX_AUTH_BIND_HOST
                    || codex_profiles.iter().any(|p| p.id.eq_ignore_ascii_case(b))
            });
            if covered_by_profile {
                continue;
            }
            if let Some(acc) = sb.preset_accounts.get("codex") {
                let target = AccountTarget::CodexBox(sb.name.clone());
                items.push(QuotaItem {
                    key: target.stable_key(),
                    provider: Provider::Codex,
                    target,
                    title: format!("沙盒 · {}", sb.name),
                    subtitle: acc.clone(),
                    bound_scopes: vec![sb.name.clone()],
                    state: QuotaState::Idle,
                });
            }
        }
    }

    // 3. Claude Code (host + managed sandboxes that have credentials/account or when preset enabled)
    let claude_enabled = cfg.is_agent_enabled("claude_code");
    let host_claude_acc = host_accounts.get("claude_code").cloned();
    let host_claude_creds = !cfg.user_home.trim().is_empty()
        && host_home.join(r".claude\.credentials.json").is_file();

    if claude_enabled || host_claude_acc.is_some() || host_claude_creds {
        let target = AccountTarget::ClaudeHost;
        items.push(QuotaItem {
            key: target.stable_key(),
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

    for sb in sandboxes {
        let box_acc = sb.preset_accounts.get("claude_code").cloned();
        let box_user = sandboxie::resolve_box_data_dir_best_effort(cfg, &sb.name).join(r"user\current");
        let box_creds = box_user.join(r".claude\.credentials.json").is_file();
        if claude_enabled || box_acc.is_some() || box_creds {
            let target = AccountTarget::ClaudeBox(sb.name.clone());
            items.push(QuotaItem {
                key: target.stable_key(),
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
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(QuotaError::new(QuotaErrorKind::Network, "查询已取消"));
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

/// Parses an RFC-3339 UTC/offset timestamp (e.g. `"2026-12-21T00:54:36Z"` or
/// `"2026-04-11T07:00:00.528743+00:00"`) into Unix epoch seconds without external crates.
pub fn parse_rfc3339_unix(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.len() < 20 {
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
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let min: i64 = s[14..16].parse().ok()?;
    let sec: i64 = s[17..19].parse().ok()?;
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
        rest = &after_dot[digits..];
    }
    let offset_secs: i64 = if rest.eq_ignore_ascii_case("Z") {
        0
    } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        if rest.as_bytes()[3] != b':' {
            return None;
        }
        let oh: i64 = rest[1..3].parse().ok()?;
        let om: i64 = rest[4..6].parse().ok()?;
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

/// Formats a reset countdown relative to `now_unix` (e.g. `"4h 30m 后重置"`, `"1天 9h 后重置"`, `"即将重置"`).
pub fn format_reset_countdown(reset_at_unix: i64, now_unix: i64) -> String {
    let diff = reset_at_unix - now_unix;
    if diff <= 60 {
        return "即将重置".to_string();
    }
    let total_mins = (diff + 59) / 60;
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

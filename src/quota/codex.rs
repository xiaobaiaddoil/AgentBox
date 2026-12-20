use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use serde_json::Value;

use super::{
    QuotaBucket, QuotaError, QuotaErrorKind, QuotaQueryContext, QuotaReport, http, now_unix_secs,
    parse_rfc3339_unix,
};
use crate::{agents, sandboxie};

const AUTH_FILE: &str = r".codex\auth.json";

struct Auth {
    token: String,
    account_id: Option<String>,
    expires: Option<f64>,
    identity: Option<String>,
    refreshed: Option<(i64, u32)>,
    modified: Option<SystemTime>,
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn claims(jwt: &str) -> Option<Value> {
    let payload = jwt.split('.').nth(1)?;
    serde_json::from_str(&sandboxie::decode_base64_utf8(payload)?).ok()
}

fn claim_account_id(claims: &Value) -> Option<String> {
    text(&claims["https://api.openai.com/auth"]["chatgpt_account_id"]).map(str::to_owned)
}

// Keep subsecond precision when two peers refresh in the same second.
fn refresh_time(timestamp: &str) -> Option<(i64, u32)> {
    if !timestamp.is_ascii() {
        return None;
    }
    let seconds = parse_rfc3339_unix(timestamp)?;
    let mut nanos = 0;
    if let Some((_, fraction)) = timestamp.split_once('.') {
        for (digit, power) in fraction
            .bytes()
            .take_while(u8::is_ascii_digit)
            .zip((0..9).rev())
        {
            nanos += u32::from(digit - b'0') * 10u32.pow(power);
        }
    }
    Some((seconds, nanos))
}

fn not_logged_in() -> QuotaError {
    QuotaError::new(QuotaErrorKind::NotLoggedIn, "未检测到 Codex 登录态")
}

fn parse_auth(raw: &str) -> Result<Auth, QuotaError> {
    let raw = raw.trim_start_matches('\u{feff}');
    let v: Value = serde_json::from_str(raw).map_err(|_| not_logged_in())?;
    let field = |key: &str| text(&v["tokens"][key]).or_else(|| text(&v[key]));
    let Some(token) = field("access_token") else {
        if text(&v["OPENAI_API_KEY"]).is_some() {
            return Err(QuotaError::new(
                QuotaErrorKind::Unsupported,
                "API Key 认证无 ChatGPT 订阅额度窗口，请在 OpenAI 控制台查看账单",
            ));
        }
        return Err(not_logged_in());
    };
    let access = claims(token);
    let account_id = field("account_id")
        .map(str::to_owned)
        .or_else(|| {
            field("id_token")
                .and_then(claims)
                .as_ref()
                .and_then(claim_account_id)
        })
        .or_else(|| access.as_ref().and_then(claim_account_id));
    Ok(Auth {
        token: token.to_owned(),
        account_id,
        expires: access.and_then(|v| v["exp"].as_f64()),
        identity: agents::probe_codex_auth_json_display(raw)
            .and_then(|s| agents::normalize_account_identity_for_dedup(&s)),
        refreshed: sandboxie::extract_codex_last_refresh(raw)
            .as_deref()
            .and_then(refresh_time),
        modified: None,
    })
}

fn read_auth(path: &Path) -> Result<Auth, QuotaError> {
    if !path.is_absolute() {
        return Err(QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "Codex 认证路径不安全",
        ));
    }
    let root = path.ancestors().last().ok_or_else(not_logged_in)?;
    if sandboxie::path_has_reparse_point_between(root, path).unwrap_or(true) {
        return Err(QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "Codex 认证路径不安全",
        ));
    }
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(not_logged_in()),
        Err(_) => {
            return Err(QuotaError::new(
                QuotaErrorKind::SandboxBlocked,
                "Codex 认证路径不安全",
            ));
        }
    }
    let (_dirs, file) = crate::updater::open_verified_readonly_file(path).map_err(|_| {
        QuotaError::new(QuotaErrorKind::SandboxBlocked, "Codex 认证路径不安全")
    })?;
    let modified = file.metadata().ok().and_then(|m| m.modified().ok());
    let mut raw = String::new();
    file.take(1024 * 1024)
        .read_to_string(&mut raw)
        .map_err(|_| not_logged_in())?;
    let mut auth = parse_auth(&raw)?;
    auth.modified = modified;
    Ok(auth)
}

impl Auth {
    fn account_id_matches(&self, other: &Self) -> bool {
        match (self.account_id.as_deref(), other.account_id.as_deref()) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            (None, None) => true,
            _ => false,
        }
    }

    fn newer_than(&self, current: &Self) -> bool {
        if self.identity.is_none()
            || self.identity != current.identity
            || !self.account_id_matches(current)
        {
            return false;
        }
        match (self.refreshed, current.refreshed) {
            (None, None) => {
                matches!((self.modified, current.modified), (Some(a), Some(b)) if a > b)
            }
            (live, stored) => live > stored,
        }
    }

    fn consider_peer(&mut self, user: &Path) {
        if let Ok(peer) = read_auth(&user.join(AUTH_FILE))
            && peer.newer_than(self)
        {
            *self = peer;
        }
    }

    fn check_expiry(&self, now: u64) -> Result<(), QuotaError> {
        if self.expires.is_some_and(|exp| exp <= now as f64) {
            return Err(QuotaError::new(
                QuotaErrorKind::TokenExpired,
                "Access Token 已过期，请在对应终端或桌面端运行一次 Codex 刷新，或重新登录",
            ));
        }
        Ok(())
    }
}

pub(crate) fn query_profile(
    ctx: &QuotaQueryContext,
    profile_id: &str,
    cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    let cfg = &ctx.cfg;
    let profile_id = profile_id.trim();
    if !sandboxie::is_valid_codex_profile_id(profile_id) {
        return Err(QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "非法 Codex 档案名",
        ));
    }
    let path = cfg
        .codex_auth_profiles_dir()
        .join(format!("{profile_id}.json"));
    let mut auth = read_auth(&path)?;
    if auth.identity.is_none() {
        return query(auth, cancel);
    }
    let host_bound = cfg
        .host_codex_auth_profile
        .as_deref()
        .is_some_and(|id| id.eq_ignore_ascii_case(profile_id));
    if host_bound {
        auth.consider_peer(Path::new(cfg.user_home.trim()));
    }
    for name in cfg.managed_boxes.as_deref().unwrap_or_default() {
        if cancel.load(Ordering::Relaxed) {
            return Err(QuotaError::new(QuotaErrorKind::Network, "查询已取消"));
        }
        if !sandboxie::is_valid_box_name(name) || sandboxie::is_internal_codex_login_box(name) {
            continue;
        }
        let Ok(box_dir) = sandboxie::resolve_box_data_dir_authoritative(cfg, name) else {
            continue;
        };
        let user = box_dir.join(r"user\current");
        let bound = |id: &str| {
            id.eq_ignore_ascii_case(profile_id)
                || (host_bound && id == sandboxie::CODEX_AUTH_BIND_HOST)
        };
        if cfg.get_box_codex_auth_profile(name).is_some_and(bound)
            || (!sandboxie::path_has_any_reparse_point_from_root(&user)
                && sandboxie::read_codex_auth_binding_marker(&user)
                    .as_deref()
                    .is_some_and(bound))
        {
            auth.consider_peer(&user);
        }
    }
    query(auth, cancel)
}

pub(crate) fn query_host(
    ctx: &QuotaQueryContext,
    cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    let home = Path::new(ctx.cfg.user_home.trim());
    if home.as_os_str().is_empty() {
        return Err(not_logged_in());
    }
    let mut auth = read_auth(&home.join(AUTH_FILE))?;
    if auth.identity.is_some() {
        for name in ctx.cfg.managed_boxes.as_deref().unwrap_or_default() {
            if cancel.load(Ordering::Relaxed) {
                return Err(QuotaError::new(QuotaErrorKind::Network, "查询已取消"));
            }
            if !sandboxie::is_valid_box_name(name) || sandboxie::is_internal_codex_login_box(name) {
                continue;
            }
            if ctx.cfg.get_box_codex_auth_profile(name) != Some(sandboxie::CODEX_AUTH_BIND_HOST) {
                continue;
            }
            if let Ok(box_dir) = sandboxie::resolve_box_data_dir_authoritative(&ctx.cfg, name) {
                auth.consider_peer(&box_dir.join(r"user\current"));
            }
        }
    }
    query(auth, cancel)
}

pub(crate) fn query_box(
    ctx: &QuotaQueryContext,
    box_name: &str,
    cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    if !sandboxie::is_valid_box_name(box_name) || sandboxie::is_internal_codex_login_box(box_name) {
        return Err(QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            if sandboxie::is_internal_codex_login_box(box_name) {
                "内部临时登录沙盒不支持额度查询"
            } else {
                "非法沙盒名称"
            },
        ));
    }
    let root = sandboxie::resolve_box_data_dir_authoritative(&ctx.cfg, box_name).map_err(|_| {
        QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "无法权威解析沙盒数据目录，请检查 Sandboxie.ini",
        )
    })?;
    query(
        read_auth(&root.join(r"user\current").join(AUTH_FILE))?,
        cancel,
    )
}

fn query(auth: Auth, cancel: &AtomicBool) -> Result<QuotaReport, QuotaError> {
    auth.check_expiry(now_unix_secs())?;
    let bearer = format!("Bearer {}", auth.token);
    let mut headers = vec![
        ("Authorization", bearer.as_str()),
        ("Accept", "application/json"),
        ("User-Agent", "codex-cli/0.178.0"),
    ];
    if let Some(id) = auth.account_id.as_deref() {
        headers.push(("ChatGPT-Account-Id", id));
    }
    let response = http::get_json(
        "https://chatgpt.com/backend-api/wham/usage",
        "chatgpt.com",
        &headers,
        cancel,
    )?;
    parse_response(&response, now_unix_secs())
}

fn window_label(seconds: Option<u64>, fallback: &str) -> String {
    match seconds {
        Some(86_400) => "24h 窗口".to_string(),
        Some(s) if s > 0 && s % 86_400 == 0 => format!("{}天窗口", s / 86_400),
        Some(s) if s > 0 && s % 3600 == 0 => format!("{}h 窗口", s / 3600),
        _ => fallback.to_string(),
    }
}

fn add_windows(buckets: &mut Vec<QuotaBucket>, group: &str, limit: &Value, now: i64) {
    for (key, fallback) in [("primary_window", "主窗口"), ("secondary_window", "次窗口")] {
        let window = &limit[key];
        let Some(used) = window["used_percent"].as_f64() else {
            continue;
        };
        let reset_at_unix = window["reset_at"]
            .as_i64()
            .or_else(|| now.checked_add(window["reset_after_seconds"].as_i64()?));
        buckets.push(QuotaBucket {
            group: group.to_string(),
            label: window_label(window["limit_window_seconds"].as_u64(), fallback),
            remaining_fraction: ((100.0 - used).clamp(0.0, 100.0) / 100.0) as f32,
            reset_at_unix,
            detail: (limit["limit_reached"] == true).then(|| "已触达限额".to_string()),
        });
    }
}

fn credits_note(credits: &Value) -> Option<String> {
    if credits["unlimited"] == true {
        return Some("含无限额外额度".to_string());
    }
    if credits["has_credits"] != true {
        return None;
    }
    let numeric = match &credits["balance"] {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }?;
    if !numeric.is_finite() {
        return None;
    }
    Some(format!("额外额度余额: ${numeric:.2}"))
}

fn parse_response(response: &http::HttpResponse, now: u64) -> Result<QuotaReport, QuotaError> {
    let v = response
        .usage_json("Token 已过期或失效，请在对应终端/桌面端运行一次 Codex 刷新或重新登录")?;
    let recognized = [
        "rate_limit",
        "code_review_rate_limit",
        "additional_rate_limits",
        "credits",
        "plan_type",
    ]
    .into_iter()
    .any(|key| v.get(key).is_some_and(|field| !field.is_null()));
    if !recognized {
        return Err(QuotaError::new(
            QuotaErrorKind::Network,
            "Codex 额度响应缺少有效字段",
        ));
    }
    let plan = text(&v["plan_type"]).and_then(|raw| {
        ["Plus", "Pro", "Team", "Free", "Enterprise", "Edu"]
            .into_iter()
            .find(|p| p.eq_ignore_ascii_case(raw))
            .map(str::to_string)
    });
    let mut buckets = Vec::new();
    add_windows(&mut buckets, "主限额", &v["rate_limit"], now as i64);
    add_windows(
        &mut buckets,
        "Code Review",
        &v["code_review_rate_limit"],
        now as i64,
    );
    if let Some(limits) = v["additional_rate_limits"].as_array() {
        for limit in limits.iter().take(16) {
            if let Some(name) = text(&limit["limit_name"])
                .and_then(|raw| super::sanitize_display_label(raw, 48))
            {
                add_windows(&mut buckets, &name, &limit["rate_limit"], now as i64);
            }
        }
    }
    Ok(QuotaReport {
        plan,
        account_label: text(&v["email"]).and_then(|raw| super::sanitize_display_label(raw, 64)),
        buckets,
        extra_note: credits_note(&v["credits"]),
        checked_at_unix: now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, UNIX_EPOCH};

    const ACCOUNT: &str =
        "a.eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsiY2hhdGdwdF9hY2NvdW50X2lkIjoiYWNjdCJ9fQ.b";

    #[test]
    fn rejects_unsafe_paths_and_reports_missing_files() {
        let relative = Path::new(AUTH_FILE);
        assert!(matches!(read_auth(relative), Err(e) if e.kind == QuotaErrorKind::SandboxBlocked));
        let missing = std::env::current_dir()
            .unwrap()
            .join("missing-codex-quota-test.json");
        assert!(matches!(read_auth(&missing), Err(e) if e.kind == QuotaErrorKind::NotLoggedIn));
    }

    #[test]
    fn tombstones_and_api_keys_are_not_oauth() {
        for raw in [
            "",
            " \n",
            "\u{feff} ",
            "{}",
            r#"{"tokens":{"access_token":" "}}"#,
        ] {
            assert!(matches!(parse_auth(raw), Err(e) if e.kind == QuotaErrorKind::NotLoggedIn));
        }
        let err = parse_auth(r#"{"OPENAI_API_KEY":"secret"}"#).err().unwrap();
        assert_eq!(err.kind, QuotaErrorKind::Unsupported);
        assert!(!err.message.contains("secret"));
    }

    #[test]
    fn oauth_fields_claims_and_expiry() {
        let raw = json!({"OPENAI_API_KEY":"key","access_token":"unused","tokens":{
            "access_token":"a.eyJleHAiOjEwMH0.b", "id_token":ACCOUNT
        }});
        let auth = parse_auth(&format!("\u{feff}{raw}")).unwrap();
        assert_eq!(auth.account_id.as_deref(), Some("acct"));
        assert!(auth.check_expiry(99).is_ok());
        assert_eq!(
            auth.check_expiry(100).unwrap_err().kind,
            QuotaErrorKind::TokenExpired
        );
        let auth = parse_auth(&json!({"access_token":ACCOUNT}).to_string()).unwrap();
        assert_eq!(auth.account_id.as_deref(), Some("acct"));
        let auth = parse_auth(
            &json!({"account_id":"explicit","tokens":{"access_token":"opaque","id_token":ACCOUNT}})
                .to_string(),
        )
        .unwrap();
        assert_eq!(auth.account_id.as_deref(), Some("explicit"));
        assert!(auth.check_expiry(101).is_ok());
    }

    #[test]
    fn only_strictly_fresher_matching_accounts_win() {
        let make = |id: &str, time: &str| {
            parse_auth(
                &json!({
                    "last_refresh":time, "tokens":{"access_token":"opaque","id_token":id}
                })
                .to_string(),
            )
            .unwrap()
        };
        let mut current = make(
            "a.eyJlbWFpbCI6IkFsaWNlQGV4YW1wbGUub3JnIn0.b",
            "2026-12-01T00:00:00Z",
        );
        let mut peer = make(
            "a.eyJlbWFpbCI6ImFsaWNlQGV4YW1wbGUub3JnIn0.b",
            "2026-12-01T08:00:00.01+08:00",
        );
        let other = make(
            "a.eyJlbWFpbCI6ImJvYkBleGFtcGxlLm9yZyJ9.b",
            "2026-12-02T00:00:00Z",
        );
        assert!(peer.newer_than(&current));
        assert!(!current.newer_than(&peer));
        assert!(!other.newer_than(&current));
        current.account_id = Some("workspace".into());
        assert!(!peer.newer_than(&current));
        peer.account_id = Some("other".into());
        assert!(!peer.newer_than(&current));
        current.account_id = None;
        assert!(!peer.newer_than(&current));
        current.account_id = Some("OTHER".into());
        assert!(peer.newer_than(&current));
        peer.modified = Some(UNIX_EPOCH + Duration::from_secs(1));
        current.modified = Some(UNIX_EPOCH);
        peer.refreshed = current.refreshed;
        assert!(!peer.newer_than(&current));
        peer.refreshed = None;
        assert!(!peer.newer_than(&current));
        current.refreshed = None;
        assert!(peer.newer_than(&current));
        peer.identity = None;
        current.identity = None;
        assert!(!peer.newer_than(&current));
    }

    #[test]
    fn parses_primary_review_and_additional_groups() {
        let body = json!({
            "plan_type":" plus ", "email":" a@example.org ",
            "rate_limit":{"limit_reached":true,
                "primary_window":{"used_percent":12.5,"limit_window_seconds":18000,"reset_at":567,"reset_after_seconds":40},
                "secondary_window":{"used_percent":101,"limit_window_seconds":604800,"reset_after_seconds":7}},
            "code_review_rate_limit":{"primary_window":{"used_percent":-1,"limit_window_seconds":86400}},
            "additional_rate_limits":[{"limit_name":" Spark ","rate_limit":{"secondary_window":{"used_percent":45}}},null],
            "credits":{"has_credits":true,"balance":"1.50"}
        }).to_string();
        let r = parse_response(&http::HttpResponse { status: 200, body }, 100).unwrap();
        assert_eq!(r.plan.as_deref(), Some("Plus"));
        assert_eq!(r.account_label.as_deref(), Some("a@example.org"));
        assert_eq!(r.checked_at_unix, 100);
        assert_eq!(r.extra_note.as_deref(), Some("额外额度余额: $1.50"));
        let b = r.buckets;
        assert_eq!(b.len(), 4);
        assert_eq!(b[0].label, "5h 窗口");
        assert_eq!(b[0].reset_at_unix, Some(567));
        assert_eq!(b[0].remaining_fraction, 0.875);
        assert_eq!(b[0].detail.as_deref(), Some("已触达限额"));
        assert_eq!(b[1].label, "7天窗口");
        assert_eq!(b[1].reset_at_unix, Some(107));
        assert_eq!(b[1].remaining_fraction, 0.0);
        assert_eq!(b[2].group, "Code Review");
        assert_eq!(b[2].label, "24h 窗口");
        assert_eq!(b[2].remaining_fraction, 1.0);
        assert_eq!(b[3].group, "Spark");
        assert_eq!(b[3].label, "次窗口");
        assert_eq!(b[3].detail, None);
    }

    #[test]
    fn handles_custom_durations_and_credits() {
        assert_eq!(window_label(Some(172800), ""), "2天窗口");
        assert_eq!(window_label(Some(10800), ""), "3h 窗口");
        assert_eq!(window_label(Some(90), "主窗口"), "主窗口");
        assert_eq!(
            credits_note(&json!({"unlimited":true})).as_deref(),
            Some("含无限额外额度")
        );
        assert_eq!(
            credits_note(&json!({"has_credits":false,"balance":3})),
            None
        );
        let r = parse_response(
            &http::HttpResponse {
                status: 200,
                body: r#"{"plan_type":" Custom ","email":" "}"#.into(),
            },
            0,
        )
        .unwrap();
        assert_eq!(r.plan, None);
        assert_eq!(r.account_label, None);
        assert!(r.buckets.is_empty());
    }

    #[test]
    fn rejects_untrusted_display_fields_and_nonfinite_balances() {
        let body = json!({
            "plan_type":"sk-test", "email":"Bearer abc",
            "additional_rate_limits":[{"limit_name":"access_token",
                "rate_limit":{"primary_window":{"used_percent":0}}}],
            "credits":{"has_credits":true,"balance":"secret"}
        }).to_string();
        let r = parse_response(&http::HttpResponse { status: 200, body }, 0).unwrap();
        assert!(r.plan.is_none() && r.account_label.is_none() && r.extra_note.is_none());
        assert!(r.buckets.is_empty());
        for balance in [json!("NaN"), json!("inf"), json!("1e999")] {
            assert_eq!(credits_note(&json!({"has_credits":true,"balance":balance})), None);
        }
        for balance in [json!(" 2.5 "), json!(2.5)] {
            assert_eq!(credits_note(&json!({"has_credits":true,"balance":balance})).as_deref(),
                Some("额外额度余额: $2.50"));
        }
    }

    #[test]
    fn rejects_empty_or_error_payloads() {
        for body in ["{}", r#"{"plan_type":null}"#, r#"{"error":"unauthorized"}"#] {
            let response = http::HttpResponse { status: 200, body: body.into() };
            let err = parse_response(&response, 0).unwrap_err();
            assert_eq!(err.kind, QuotaErrorKind::Network);
            assert!(!err.message.contains("unauthorized"));
        }
    }

    #[test]
    fn classifies_http_errors_without_echoing_the_body() {
        use QuotaErrorKind::*;
        for (status, kind) in [
            (401, TokenExpired),
            (403, TokenExpired),
            (429, RateLimited),
            (302, Network),
            (500, Network),
            (200, Network),
        ] {
            let err = parse_response(
                &http::HttpResponse {
                    status,
                    body: "secret".to_string(),
                },
                0,
            )
            .unwrap_err();
            assert_eq!(err.kind, kind);
            assert!(!err.message.contains("secret"));
            if status == 500 {
                assert_eq!(err.message, "HTTP 500");
            }
        }
    }
}

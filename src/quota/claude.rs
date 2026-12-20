use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde_json::Value;

use super::{
    QuotaBucket, QuotaError, QuotaErrorKind, QuotaQueryContext, QuotaReport, http, now_unix_secs,
    parse_rfc3339_unix,
};
use crate::sandboxie;

const EXPIRED: &str = "Claude OAuth Token 已过期，请在对应终端运行一次 claude 自动刷新或重新登录";

fn not_logged_in() -> QuotaError {
    QuotaError::new(QuotaErrorKind::NotLoggedIn, "未检测到 Claude Code 登录态")
}

fn parse_credentials(raw: &str, now: i64) -> Result<(String, Option<String>), QuotaError> {
    let v: Value =
        serde_json::from_str(raw.trim_start_matches('\u{feff}')).map_err(|_| not_logged_in())?;
    let oauth = &v["claudeAiOauth"];
    let field = |key: &str| oauth[key].as_str().map(str::trim).filter(|s| !s.is_empty());
    let token = field("accessToken").ok_or_else(not_logged_in)?;
    if let Some(exp) = oauth["expiresAt"].as_i64() {
        let seconds = if exp > 10_000_000_000 {
            exp / 1000
        } else {
            exp
        };
        if seconds <= now {
            return Err(QuotaError::new(QuotaErrorKind::TokenExpired, EXPIRED));
        }
    }
    let plan = match (
        field("subscriptionType").and_then(|s| super::sanitize_display_label(s, 32)),
        field("rateLimitTier").and_then(|s| super::sanitize_display_label(s, 32)),
    ) {
        (Some(plan), Some(tier)) => Some(format!("{plan} ({tier})")),
        (plan, tier) => plan.or(tier),
    };
    Ok((token.to_owned(), plan))
}

pub(crate) fn query_host(
    ctx: &QuotaQueryContext,
    cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    let home = Path::new(ctx.cfg.user_home.trim());
    if home.as_os_str().is_empty() {
        return Err(not_logged_in());
    }
    query(home, cancel)
}

pub(crate) fn query_box(
    ctx: &QuotaQueryContext,
    box_name: &str,
    cancel: &AtomicBool,
) -> Result<QuotaReport, QuotaError> {
    if !sandboxie::is_valid_box_name(box_name) {
        return Err(QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "非法沙盒名称",
        ));
    }
    let root = sandboxie::resolve_box_data_dir_authoritative(&ctx.cfg, box_name).map_err(|_| {
        QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "无法权威解析沙盒数据目录，请检查 Sandboxie.ini",
        )
    })?;
    query(&root.join(r"user\current"), cancel)
}

fn query(user_root: &Path, cancel: &AtomicBool) -> Result<QuotaReport, QuotaError> {
    let path = user_root.join(r".claude\.credentials.json");
    if !path.is_absolute() {
        return Err(QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "Claude 认证路径不安全",
        ));
    }
    let root = path.ancestors().last().ok_or_else(not_logged_in)?;
    if sandboxie::path_has_reparse_point_between(root, &path).unwrap_or(true) {
        return Err(QuotaError::new(
            QuotaErrorKind::SandboxBlocked,
            "Claude 认证路径不安全",
        ));
    }
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(not_logged_in()),
        Err(_) => {
            return Err(QuotaError::new(
                QuotaErrorKind::SandboxBlocked,
                "Claude 认证路径不安全",
            ));
        }
    }
    let (_dirs, file) = crate::updater::open_verified_readonly_file(&path).map_err(|_| {
        QuotaError::new(QuotaErrorKind::SandboxBlocked, "Claude 认证路径不安全")
    })?;
    let mut raw = String::new();
    file.take(1024 * 1024)
        .read_to_string(&mut raw)
        .map_err(|_| not_logged_in())?;
    let (token, plan) = parse_credentials(&raw, now_unix_secs() as i64)?;
    let bearer = format!("Bearer {token}");
    let headers = [
        ("Authorization", bearer.as_str()),
        ("anthropic-beta", "oauth-2025-04-20"),
        ("User-Agent", "claude-code/2.1.0"),
        ("Accept", "application/json"),
    ];
    let response = http::get_json(
        "https://api.anthropic.com/api/oauth/usage",
        "api.anthropic.com",
        &headers,
        cancel,
    )?;
    parse_response(&response, plan)
}

fn extra_note(extra: &Value) -> Option<String> {
    if extra["is_enabled"] != true {
        return None;
    }
    Some(if let Some(percent) = extra["utilization"].as_f64() {
        format!("额外用量已用 {percent}%")
    } else if let (Some(used), Some(limit)) = (
        extra["used_credits"].as_f64(),
        extra["monthly_limit"].as_f64(),
    ) {
        format!("额外用量: {used}/{limit}")
    } else {
        "已启用额外用量".to_string()
    })
}

fn parse_response(
    response: &http::HttpResponse,
    plan: Option<String>,
) -> Result<QuotaReport, QuotaError> {
    let v = response.usage_json(EXPIRED)?;
    let recognized = [
        "five_hour",
        "seven_day",
        "seven_day_sonnet",
        "seven_day_opus",
        "seven_day_oauth_apps",
        "extra_usage",
    ]
    .into_iter()
    .any(|key| v.get(key).is_some());
    if !recognized {
        return Err(QuotaError::new(
            QuotaErrorKind::Network,
            "Claude 额度响应缺少有效字段",
        ));
    }
    let mut buckets = Vec::new();
    for (key, group, label) in [
        ("five_hour", "Claude", "5h 窗口"),
        ("seven_day", "Claude", "7天窗口"),
        ("seven_day_sonnet", "Sonnet", "7天窗口"),
        ("seven_day_opus", "Opus", "7天窗口"),
        ("seven_day_oauth_apps", "OAuth Apps", "7天窗口"),
    ] {
        let window = &v[key];
        let Some(used) = window["utilization"].as_f64() else {
            continue;
        };
        buckets.push(QuotaBucket {
            group: group.to_string(),
            label: label.to_string(),
            remaining_fraction: ((100.0 - used).clamp(0.0, 100.0) / 100.0) as f32,
            reset_at_unix: window["resets_at"]
                .as_str()
                .filter(|s| s.is_ascii())
                .and_then(parse_rfc3339_unix),
            detail: None,
        });
    }
    Ok(QuotaReport {
        plan,
        account_label: None,
        buckets,
        extra_note: extra_note(&v["extra_usage"]),
        checked_at_unix: now_unix_secs(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_relative_roots_and_reports_missing_files() {
        let cancel = AtomicBool::new(true);
        assert_eq!(
            query(Path::new("relative"), &cancel).unwrap_err().kind,
            QuotaErrorKind::SandboxBlocked
        );
        let missing = std::env::current_dir()
            .unwrap()
            .join("missing-claude-quota-test");
        assert_eq!(
            query(&missing, &cancel).unwrap_err().kind,
            QuotaErrorKind::NotLoggedIn
        );
    }

    #[test]
    fn missing_or_empty_oauth_is_not_logged_in() {
        for raw in [
            "",
            "  ",
            "\u{feff}\n",
            "{}",
            r#"{"claudeAiOauth":{"accessToken":" ","expiresAt":0}}"#,
        ] {
            assert_eq!(
                parse_credentials(raw, 1).unwrap_err().kind,
                QuotaErrorKind::NotLoggedIn
            );
        }
    }

    #[test]
    fn handles_seconds_and_milliseconds_at_expiry() {
        for exp in [1_800_000_000i64, 1_800_000_000_999] {
            let data = json!({"claudeAiOauth":{"accessToken":"secret","expiresAt":exp,"subscriptionType":" max ","rateLimitTier":"tier"}});
            let raw = format!("\u{feff}{data}");
            let (token, plan) = parse_credentials(&raw, 1_799_999_999).unwrap();
            assert_eq!(token, "secret");
            assert_eq!(plan.as_deref(), Some("max (tier)"));
            let e = parse_credentials(&raw, 1_800_000_000).unwrap_err();
            assert_eq!(e.kind, QuotaErrorKind::TokenExpired);
            assert!(!e.message.contains("secret"));
        }
        let (_, plan) = parse_credentials(
            r#"{"claudeAiOauth":{"accessToken":"token","rateLimitTier":"tier"}}"#,
            1,
        )
        .unwrap();
        assert_eq!(plan.as_deref(), Some("tier"));
    }

    fn report(data: Value) -> QuotaReport {
        parse_response(
            &http::HttpResponse {
                status: 200,
                body: data.to_string(),
            },
            Some("Pro".into()),
        )
        .unwrap()
    }

    #[test]
    fn maps_all_windows_in_order_with_offset_resets() {
        let r = report(json!({
            "five_hour":{"utilization":12.5,"resets_at":"1970-01-01T08:01:00.123+08:00"},
            "seven_day":{"utilization":100,"resets_at":"1970-01-02T00:00:00Z"},
            "seven_day_sonnet":{"utilization":110},
            "seven_day_opus":{"utilization":-1},
            "seven_day_oauth_apps":{"utilization":50,"resets_at":"invalid"},
            "extra_usage":{"is_enabled":true,"utilization":34.5}
        }));
        assert_eq!(r.plan.as_deref(), Some("Pro"));
        assert_eq!(r.extra_note.as_deref(), Some("额外用量已用 34.5%"));
        let b = r.buckets;
        assert_eq!(
            b.iter().map(|w| w.group.as_str()).collect::<Vec<_>>(),
            ["Claude", "Claude", "Sonnet", "Opus", "OAuth Apps"]
        );
        assert_eq!(b[0].label, "5h 窗口");
        assert!(b[1..].iter().all(|w| w.label == "7天窗口"));
        assert_eq!(b[0].reset_at_unix, Some(60));
        assert_eq!(b[1].reset_at_unix, Some(86400));
        assert_eq!(b[4].reset_at_unix, None);
        assert_eq!(
            b.iter().map(|w| w.remaining_fraction).collect::<Vec<_>>(),
            [0.875, 0.0, 0.0, 1.0, 0.5]
        );
    }

    #[test]
    fn ignores_null_or_invalid_windows_and_disabled_extra_usage() {
        let r = report(
            json!({"five_hour":null,"seven_day":{"utilization":"0"},"seven_day_opus":{},"extra_usage":{"is_enabled":false}}),
        );
        assert!(r.buckets.is_empty());
        assert!(r.extra_note.is_none());
        let note = extra_note(&json!({"is_enabled":true,"used_credits":5,"monthly_limit":50}));
        assert_eq!(note.as_deref(), Some("额外用量: 5/50"));
    }

    #[test]
    fn filters_untrusted_plan_fields_independently() {
        let plan = |subscription: &str, tier: &str| {
            let data = json!({"claudeAiOauth":{"accessToken":"token",
                "subscriptionType":subscription,"rateLimitTier":tier}});
            parse_credentials(&data.to_string(), 0).unwrap().1
        };
        assert_eq!(plan("Bearer xyz", "sk-test"), None);
        assert_eq!(plan("pro", "bad\ntier").as_deref(), Some("pro"));
        assert_eq!(plan("eyJxxx", &"a".repeat(50)), Some("a".repeat(32)));
    }

    #[test]
    fn rejects_empty_or_error_payloads_but_allows_null_windows() {
        for body in ["{}", r#"{"error":"unauthorized"}"#] {
            let response = http::HttpResponse { status: 200, body: body.into() };
            let err = parse_response(&response, None).unwrap_err();
            assert_eq!(err.kind, QuotaErrorKind::Network);
            assert!(!err.message.contains("unauthorized"));
        }
        assert!(report(json!({"five_hour":null})).buckets.is_empty());
    }

    #[test]
    fn classifies_status_without_exposing_response() {
        use QuotaErrorKind::*;
        for (status, kind) in [
            (401, TokenExpired),
            (403, TokenExpired),
            (429, RateLimited),
            (500, Network),
            (200, Network),
        ] {
            let e = parse_response(
                &http::HttpResponse {
                    status,
                    body: "secret".into(),
                },
                None,
            )
            .unwrap_err();
            assert_eq!(e.kind, kind);
            assert!(!e.message.contains("secret"));
        }
    }
}

use std::fs;
use std::os::windows::process::ExitStatusExt;
use std::process::{ExitStatus, Output};

use super::*;
use antigravity::parse_agy_usage_json;

#[test]
fn rfc3339_utc_fraction_offsets_and_leap_day() {
    for timestamp in [
        "1970-01-01T00:00:00Z",
        "1970-01-01T00:00:00.528743Z",
        "1970-01-01T08:00:00+08:00",
        "1969-12-31T19:00:00-05:00",
    ] {
        assert_eq!(parse_rfc3339_unix(timestamp), Some(0), "{timestamp}");
    }
    assert_eq!(
        parse_rfc3339_unix("2024-02-29T00:00:00Z"),
        Some(1_709_164_800)
    );
    for invalid in [
        "2026-02-29T00:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-12-01T00:00:00+25:00",
        "2026-12-20T12:00:00.Z",
        "2026-12-20T12:00:00+1",
        "2026-12-20T+1:00:00Z",
        "+1",
        "malformed",
    ] {
        assert_eq!(parse_rfc3339_unix(invalid), None, "{invalid}");
    }
}

#[test]
fn internal_codex_login_box_is_excluded_from_discovery_and_queries() {
    let mut cfg = AppConfig::default();
    cfg.user_home.clear();
    cfg.enabled_agents = vec!["antigravity".into(), "codex".into(), "claude_code".into()];
    let mut accounts = HashMap::new();
    accounts.insert("codex".into(), "temp@example.com (Plus)".into());
    accounts.insert("antigravity".into(), "temp@example.com".into());
    accounts.insert("claude_code".into(), "temp@example.com".into());
    let internal = SandboxInfo {
        name: sandboxie::CODEX_LOGIN_BOX.into(),
        border_color: "#00cc66".into(),
        account_summary: String::new(),
        preset_accounts: accounts,
        account_warning: None,
        running_pids: 0,
        probe_error: None,
        target_states: HashMap::new(),
        shadow_count: 0,
        missing_count: 0,
        trailing_slash_count: 0,
        stale_removed_count: 0,
        quarantine_dir: None,
        chrome_profile: None,
        codex_auth_profile: None,
    };
    let items = discover_targets(&cfg, &[internal], &[], &HashMap::new(), None);
    assert!(
        items.iter().all(|item| !matches!(
            &item.target,
            AccountTarget::AntigravityBox(b)
                | AccountTarget::CodexBox(b)
                | AccountTarget::ClaudeBox(b)
                if sandboxie::is_internal_codex_login_box(b)
        )),
        "internal login box must be excluded from quota discovery: {:?}",
        items.iter().map(|i| &i.target).collect::<Vec<_>>()
    );

    let ctx = QuotaQueryContext {
        cfg,
        in_sandbox: false,
        is_admin: false,
        ini_read_error: None,
        last_reload_error: None,
        active_login_box: None,
        security_epoch: Arc::new(AtomicU64::new(0)),
        expected_security_epoch: 0,
    };
    let cancel = AtomicBool::new(false);
    for target in [
        AccountTarget::AntigravityBox(sandboxie::CODEX_LOGIN_BOX.into()),
        AccountTarget::CodexBox(sandboxie::CODEX_LOGIN_BOX.into()),
        AccountTarget::ClaudeBox(sandboxie::CODEX_LOGIN_BOX.into()),
    ] {
        let err = query_target(&ctx, &target, &cancel).unwrap_err();
        assert_eq!(err.kind, QuotaErrorKind::SandboxBlocked);
    }
}

#[test]
fn remaining_percent_rounds_and_clamps() {
    for (fraction, expected) in [
        (-0.5, "0%"),
        (0.1583, "16%"),
        (0.8387, "84%"),
        (1.1, "100%"),
    ] {
        assert_eq!(format_remaining_percent(fraction), expected);
    }
}

#[test]
fn reset_countdown_rounds_up_to_minutes() {
    assert_eq!(format_reset_countdown(i64::MIN, 100), "已重置（待刷新）");
    for (seconds, expected) in [
        (-1, "已重置（待刷新）"),
        (0, "已重置（待刷新）"),
        (60, "即将重置"),
        (61, "2m 后重置"),
        (3600, "1h 后重置"),
        (16_200, "4h 30m 后重置"),
        (86_400, "1天 后重置"),
        (118_800, "1天 9h 后重置"),
    ] {
        assert_eq!(format_reset_countdown(100 + seconds, 100), expected);
    }
}

#[test]
fn checked_age_handles_thresholds_and_clock_skew() {
    assert_eq!(format_checked_age(101, 100), "刚刚");
    for (age, expected) in [
        (14, "刚刚"),
        (15, "15秒前"),
        (59, "59秒前"),
        (60, "1分钟前"),
        (3599, "59分钟前"),
        (3600, "1小时前"),
    ] {
        assert_eq!(format_checked_age(100, 100 + age), expected);
    }
}

fn config() -> AppConfig {
    let root = crate::winapi::unique_temp_path(&std::env::temp_dir().join("agentbox-quota"));
    AppConfig {
        user_home: root.to_str().unwrap().into(),
        sandboxie_dir: root.join("Sandboxie").to_str().unwrap().into(),
        sandbox_root_dir: root.join("Boxes").to_str().unwrap().into(),
        enabled_agents: Vec::new(),
        ..Default::default()
    }
}

fn sandbox(name: &str) -> SandboxInfo {
    SandboxInfo {
        name: name.into(),
        border_color: String::new(),
        account_summary: String::new(),
        preset_accounts: HashMap::new(),
        account_warning: None,
        running_pids: 0,
        probe_error: None,
        target_states: HashMap::new(),
        shadow_count: 0,
        missing_count: 0,
        trailing_slash_count: 0,
        stale_removed_count: 0,
        quarantine_dir: None,
        chrome_profile: None,
        codex_auth_profile: None,
    }
}

#[test]
fn discovers_antigravity_boxes_and_signed_in_host() {
    let mut cfg = config();
    cfg.enabled_agents.push("antigravity".into());
    let mut boxes = [sandbox("Alpha"), sandbox("Beta")];
    boxes[0]
        .preset_accounts
        .insert("antigravity".into(), "alice".into());
    let host = HashMap::from([("antigravity".into(), "bob".into())]);
    let items = discover_targets(&cfg, &boxes, &[], &host, None);
    assert_eq!(items.len(), 3);
    assert_eq!(
        items[0].target,
        AccountTarget::AntigravityBox("Alpha".into())
    );
    assert_eq!(items[0].subtitle, "alice");
    assert_eq!(
        items[1].target,
        AccountTarget::AntigravityBox("Beta".into())
    );
    assert_eq!(items[2].target, AccountTarget::AntigravityHost);
    assert_eq!(items[2].subtitle, "bob");
    assert_eq!(
        discover_targets(&cfg, &boxes, &[], &HashMap::new(), None).len(),
        2
    );
}

#[test]
fn codex_vault_merges_direct_and_host_bindings_but_keeps_standalone_box() {
    let mut cfg = config();
    cfg.host_codex_auth_profile = Some("WORK".into());
    cfg.set_box_codex_auth_profile("direct", Some("Work"));
    cfg.set_box_codex_auth_profile("Linked", Some("@host"));
    let mut boxes = [sandbox("Direct"), sandbox("Linked"), sandbox("Local")];
    for sb in &mut boxes {
        sb.preset_accounts.insert("codex".into(), "alice".into());
    }
    let profiles = [CodexAuthProfileInfo {
        id: "work".into(),
        account_display: "alice".into(),
        file_path: Path::new(&cfg.user_home).join("work.json"),
    }];
    let host = HashMap::from([("codex".into(), "alice".into())]);
    let items = discover_targets(&cfg, &boxes, &profiles, &host, None);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].target, AccountTarget::CodexProfile("work".into()));
    assert_eq!(items[0].bound_scopes, ["宿主机", "Direct", "Linked"]);
    assert_eq!(items[1].target, AccountTarget::CodexBox("Local".into()));
    assert_eq!(items[1].bound_scopes, ["Local"]);

    cfg.host_codex_auth_profile = None;
    let items = discover_targets(&cfg, &boxes, &profiles, &host, None);
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].bound_scopes, ["Direct"]);
    assert_eq!(items[1].target, AccountTarget::CodexHost);
    assert_eq!(items[1].bound_scopes, ["宿主机", "Linked"]);
    assert_eq!(items[2].target, AccountTarget::CodexBox("Local".into()));
}

#[test]
fn stale_codex_host_binding_and_missing_host_keep_distinct_accounts() {
    let mut cfg = config();
    cfg.host_codex_auth_profile = Some("work".into());
    cfg.set_box_codex_auth_profile("Linked", Some("@host"));
    let mut linked = sandbox("Linked");
    linked.preset_accounts.insert("codex".into(), "bob".into());
    let boxes = [linked];
    let profiles = [CodexAuthProfileInfo {
        id: "work".into(),
        account_display: "alice".into(),
        file_path: Path::new(&cfg.user_home).join("work.json"),
    }];
    let host = HashMap::from([("codex".into(), "bob".into())]);
    let items = discover_targets(&cfg, &boxes, &profiles, &host, None);
    assert_eq!(items.len(), 2);
    assert!(items[0].bound_scopes.is_empty());
    assert_eq!(items[1].target, AccountTarget::CodexHost);
    assert_eq!(items[1].bound_scopes, ["宿主机", "Linked"]);

    cfg.host_codex_auth_profile = None;
    let items = discover_targets(&cfg, &boxes, &profiles, &HashMap::new(), None);
    assert_eq!(items.len(), 2);
    assert_eq!(items[1].target, AccountTarget::CodexBox("Linked".into()));
}

#[test]
fn codex_profile_custom_display_name_updates_title_without_changing_key_or_email() {
    let mut cfg = config();
    cfg.host_codex_auth_profile = Some("work".into());
    cfg.set_codex_profile_display_name("work", Some("主力账号 Pro"));
    let profiles = [CodexAuthProfileInfo {
        id: "work".into(),
        account_display: "alice@example.com (Plus)".into(),
        file_path: Path::new(&cfg.user_home).join("work.json"),
    }];
    let host = HashMap::from([("codex".into(), "alice@example.com (Plus)".into())]);
    let items = discover_targets(&cfg, &[], &profiles, &host, None);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].target, AccountTarget::CodexProfile("work".into()));
    assert_eq!(items[0].key, "codex:profile:work");
    assert_eq!(items[0].title, "档案 · 主力账号 Pro");
    assert_eq!(items[0].subtitle, "alice@example.com (Plus)");
}

#[test]
fn claude_discovery_respects_preset_and_existing_credentials() {
    let mut cfg = config();
    let boxes = [sandbox("Alpha"), sandbox("Empty")];
    let ini_lines = vec!["[Alpha]".to_string()];
    let discover = |cfg: &AppConfig| {
        discover_targets(cfg, &boxes, &[], &HashMap::new(), Some(&ini_lines))
            .into_iter()
            .map(|item| item.target)
            .collect::<Vec<_>>()
    };
    assert!(discover(&cfg).is_empty());
    cfg.enabled_agents.push("claude_code".into());
    assert_eq!(
        discover(&cfg),
        [
            AccountTarget::ClaudeHost,
            AccountTarget::ClaudeBox("Alpha".into()),
            AccountTarget::ClaudeBox("Empty".into())
        ]
    );
    cfg.enabled_agents.clear();
    let home = Path::new(&cfg.user_home);
    fs::create_dir(home).unwrap();
    for dir in [
        home.join(".claude"),
        Path::new(&cfg.sandbox_root_dir).join(r"Alpha\user\current\.claude"),
    ] {
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".credentials.json"), "{}").unwrap();
    }
    let found = discover(&cfg);
    fs::remove_dir_all(home).unwrap();
    assert_eq!(
        found,
        [
            AccountTarget::ClaudeHost,
            AccountTarget::ClaudeBox("Alpha".into())
        ]
    );
}

#[test]
fn detects_current_agy_install_before_legacy_install() {
    let cfg = config();
    let home = Path::new(&cfg.user_home);
    fs::create_dir(home).unwrap();
    for rel in [r".gemini\bin\agy.exe", r"AppData\Local\agy\bin\agy.exe"] {
        let exe = home.join(rel);
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"fixture").unwrap();
        assert_eq!(antigravity::detect_agy_exe(&cfg), Some(exe));
    }
    fs::remove_dir_all(home).unwrap();
}

const USAGE: &str = r#"{"conversation_id":"","status":"SUCCESS","response":"...","command":{"name":"usage","data":{"description":"...","groups":[{"name":"Gemini Models","description":"Models within this group: ...","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","description":"You have used some of your weekly limit...","window":"weekly","remaining_fraction":0.15833474695682526,"reset_time":"2026-12-21T00:54:36Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.8387055993080139,"reset_time":"2026-12-19T20:30:48Z"}]},{"name":"Claude and GPT models","description":"...","buckets":[{"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1},{"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1}]}]}}}"#;

#[test]
fn parses_agy_usage_in_group_and_window_order() {
    let report = parse_agy_usage_json(USAGE, 123).unwrap();
    assert_eq!(report.checked_at_unix, 123);
    let buckets = &report.buckets;
    assert_eq!(buckets.len(), 4);
    assert!(buckets.iter().all(|b| b.detail.is_none()));
    let expected = [
        (
            "Gemini",
            "5h 窗口",
            0.8387055993080139_f64 as f32,
            Some(1_797_712_248),
        ),
        (
            "Gemini",
            "周限额",
            0.15833474695682526_f64 as f32,
            Some(1_797_814_476),
        ),
        ("Claude & GPT", "5h 窗口", 1.0, None),
        ("Claude & GPT", "周限额", 1.0, None),
    ];
    for (b, fields) in buckets.iter().zip(expected) {
        assert_eq!(
            (
                b.group.as_str(),
                b.label.as_str(),
                b.remaining_fraction,
                b.reset_at_unix
            ),
            fields
        );
    }
}

#[test]
fn agy_usage_ignores_bom_and_log_lines() {
    let noisy = format!("\u{feff}starting {{agy}}\r\n{USAGE}\r\nfinished\r\n");
    assert_eq!(
        parse_agy_usage_json(&noisy, 42).unwrap(),
        parse_agy_usage_json(USAGE, 42).unwrap()
    );
}

#[test]
fn agy_usage_clamps_fractions_and_preserves_unknown_window_order() {
    let data = r#"log
    {"status":"success","command":{"data":{"groups":[
        {"name":" Other ","buckets":[
            {"name":" Day ","remaining_fraction":1.2,"description":"  "},
            {"id":"custom","remaining_fraction":-1,"reset_time":"invalid"},
            {"window":"5h","remaining_fraction":0.4}
        ]}
    ]}}}
    end"#;
    let b = parse_agy_usage_json(data, 0).unwrap().buckets;
    assert_eq!(b[0].label, "5h 窗口");
    assert_eq!(b[1].group, "Other");
    assert_eq!(b[1].label, "Day");
    assert_eq!(b[1].remaining_fraction, 1.0);
    assert_eq!(b[1].detail, None);
    assert_eq!(b[2].label, "custom");
    assert_eq!(b[2].remaining_fraction, 0.0);
    assert_eq!(b[2].reset_at_unix, None);
}

#[test]
fn agy_rejects_secret_labels_and_bounds_groups_and_windows() {
    use serde_json::json;
    let parse = |groups| {
        let data = json!({"command":{"data":{"groups":groups}}});
        parse_agy_usage_json(&data.to_string(), 0)
    };
    let window = json!({"window":"5h","remaining_fraction":0.5,"description":"Bearer secret"});
    for group in [
        json!({"name":"sk-test","buckets":[window]}),
        json!({"name":"Other","buckets":[{"name":"Bearer abc","remaining_fraction":1}]}),
    ] {
        assert!(parse(vec![group]).is_err());
    }
    let group = json!({"name":"界".repeat(1024),"buckets":vec![window.clone(); 17]});
    let report = parse(vec![group.clone()]).unwrap();
    assert_eq!(report.buckets.len(), 16);
    assert!(report.buckets.iter().all(|b| b.group.chars().count() == 48 && b.detail.is_none()));
    assert_eq!(parse(vec![group; 3]).unwrap().buckets.len(), 32);
    let single = json!({"name":"Other","buckets":[window]});
    assert_eq!(parse(vec![single; 17]).unwrap().buckets.len(), 16);
}

#[test]
fn agy_treats_proto3_omitted_remaining_fraction_as_zero_and_validates_helper_path() {
    use serde_json::json;
    let zero_json = json!({
        "status": "SUCCESS",
        "command": {
            "data": {
                "groups": [{
                    "name": "Gemini Models",
                    "buckets": [
                        {"id": "gemini-5h", "window": "5h", "reset_time": "2026-12-19T20:30:48Z"},
                        {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": null}
                    ]
                }]
            }
        }
    })
    .to_string();
    let report = parse_agy_usage_json(&zero_json, 42).unwrap();
    assert_eq!(report.buckets.len(), 2);
    assert_eq!(report.buckets[0].remaining_fraction, 0.0);
    assert_eq!(report.buckets[1].remaining_fraction, 0.0);

    let bad_fraction = json!({
        "status": "SUCCESS",
        "command": {
            "data": {
                "groups": [{
                    "name": "Gemini Models",
                    "buckets": [{"id": "gemini-5h", "window": "5h", "remaining_fraction": "oops"}]
                }]
            }
        }
    })
    .to_string();
    assert!(parse_agy_usage_json(&bad_fraction, 42).is_err());

    let helper_ok = antigravity::AgyHelperResult {
        exit_code: 0,
        stdout: USAGE.to_string(),
        stderr: String::new(),
    };
    assert_eq!(antigravity::parse_agy_helper_output(&helper_ok).unwrap().buckets.len(), 4);

    let helper_timeout = antigravity::AgyHelperResult {
        exit_code: -1,
        stdout: String::new(),
        stderr: "执行 agy usage 超时（超过 25000ms）".to_string(),
    };
    let err = antigravity::parse_agy_helper_output(&helper_timeout).unwrap_err();
    assert_eq!(err.kind, QuotaErrorKind::Network);
    assert!(err.message.contains("超时"));

    let temp = std::env::temp_dir();
    let created = antigravity::create_helper_output_file().unwrap();
    assert!(antigravity::is_valid_helper_out_path(&created.0, &temp));
    let created_path = created.0.clone();
    assert!(created_path.is_file());
    drop(created);
    assert!(!created_path.exists());
    assert!(antigravity::is_valid_helper_out_path(
        &temp.join("agentbox-agy-quota-1234-abcd.json"),
        &temp
    ));
    assert!(!antigravity::is_valid_helper_out_path(
        &temp.join("other-file.json"),
        &temp
    ));
    assert!(!antigravity::is_valid_helper_out_path(
        &temp.join("agentbox-agy-quota-1234.txt"),
        &temp
    ));
    assert!(!antigravity::is_valid_helper_out_path(
        &temp.join("sub").join("agentbox-agy-quota-1234.json"),
        &temp
    ));
    assert!(!antigravity::is_valid_helper_out_path(
        Path::new("agentbox-agy-quota-1234.json"),
        &temp
    ));
}

#[test]
fn agy_failures_are_classified_without_echoing_sensitive_output() {
    for (json, kind) in [
        (
            r#"{"status":"ERROR","error":"Not logged in"}"#,
            QuotaErrorKind::NotLoggedIn,
        ),
        (
            r#"{"status":"FAILED","message":"Token expired. Please log in again"}"#,
            QuotaErrorKind::TokenExpired,
        ),
        (
            r#"{"status":"ERROR","response":"429 Too Many Requests"}"#,
            QuotaErrorKind::RateLimited,
        ),
        (
            r#"{"status":"ERROR","error":{"message":"connection failed: Bearer SECRET"}}"#,
            QuotaErrorKind::Network,
        ),
        (
            r#"{"status":"SUCCESS","command":{"data":{"groups":[]}}}"#,
            QuotaErrorKind::Network,
        ),
        ("malformed", QuotaErrorKind::Network),
    ] {
        let err = parse_agy_usage_json(json, 0).unwrap_err();
        assert_eq!(err.kind, kind);
        assert!(err.message.chars().count() <= 160);
        assert!(!err.message.contains("SECRET"));
    }
}

#[test]
fn agy_command_errors_use_both_streams() {
    for (code, stdout, stderr, kind) in [
        (1, "", "not logged in", QuotaErrorKind::NotLoggedIn),
        (1, "TOKEN_EXPIRED", "", QuotaErrorKind::TokenExpired),
        (0, "  ", "rate limited", QuotaErrorKind::RateLimited),
        (1, USAGE, "unavailable", QuotaErrorKind::Network),
        (0, "", "", QuotaErrorKind::Network),
    ] {
        let output = Output {
            status: ExitStatus::from_raw(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        };
        assert_eq!(
            antigravity::parse_agy_command_output(&output)
                .unwrap_err()
                .kind,
            kind
        );
    }
}

fn context() -> QuotaQueryContext {
    QuotaQueryContext {
        cfg: config(),
        in_sandbox: false,
        is_admin: false,
        security_epoch: Arc::new(AtomicU64::new(0)),
        expected_security_epoch: 0,
        ini_read_error: None,
        last_reload_error: None,
        active_login_box: None,
    }
}

#[test]
fn agy_rejects_admin_and_stale_queries_before_tool_lookup() {
    let mut ctx = context();
    let cancel = AtomicBool::new(false);
    for admin in [true, false] {
        ctx.is_admin = admin;
        if !admin {
            ctx.security_epoch.fetch_add(1, Ordering::Release);
        }
        let host = antigravity::query_host(&ctx, &cancel).unwrap_err();
        assert_eq!(host.kind, QuotaErrorKind::SandboxBlocked);
        assert_eq!(blocked(&ctx, "Box"), host.message);
        assert!(host.message.contains(if admin { "管理员" } else { "安全状态" }));
    }
}

#[test]
fn box_queries_require_authoritative_ini() {
    let ctx = context();
    for target in [
        AccountTarget::CodexBox("Box".into()),
        AccountTarget::ClaudeBox("Box".into()),
    ] {
        let err = query_target(&ctx, &target, &AtomicBool::new(false)).unwrap_err();
        assert_eq!(err.kind, QuotaErrorKind::SandboxBlocked);
        assert!(err.message.contains("Sandboxie.ini"));
    }
}

#[test]
fn agy_cancellation_precedes_lookup_and_sandbox_guards() {
    let mut ctx = context();
    ctx.in_sandbox = true;
    let cancel = AtomicBool::new(true);
    let expected = QuotaError::new(QuotaErrorKind::Network, "查询已取消");
    assert_eq!(
        antigravity::query_host(&ctx, &cancel).unwrap_err(),
        expected
    );
    assert_eq!(
        antigravity::query_box(&ctx, "Box", &cancel).unwrap_err(),
        expected
    );
}

fn blocked(ctx: &QuotaQueryContext, name: &str) -> String {
    let err = antigravity::query_box(ctx, name, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(err.kind, QuotaErrorKind::SandboxBlocked);
    err.message
}

#[test]
fn agy_blocks_unsafe_contexts_before_isolation_check() {
    let mut ctx = context();
    ctx.in_sandbox = true;
    assert_eq!(
        blocked(&ctx, "Box"),
        "AgentBox 当前运行于沙盒内，无法跨沙盒查询其他账号额度"
    );
    ctx.in_sandbox = false;

    let config_error = "Sandboxie 配置存在未修复异常，请先同步并重载后再查询";
    ctx.ini_read_error = Some("read failed".into());
    assert_eq!(blocked(&ctx, "Box"), config_error);
    ctx.ini_read_error = None;
    ctx.last_reload_error = Some("reload failed".into());
    assert_eq!(blocked(&ctx, "Box"), config_error);
    ctx.last_reload_error = None;

    ctx.active_login_box = Some("bOX".into());
    assert_eq!(
        blocked(&ctx, "Box"),
        "该沙盒正在执行登录流程，暂不可查询额度"
    );
    for invalid in ["", " ", "../Box", "Box /silent", "Box:Other"] {
        assert_eq!(blocked(&ctx, invalid), "沙盒名称无效");
    }
}

#[test]
fn agy_blocks_missing_and_unsynced_ini_before_tool_lookup() {
    let ctx = context();
    let name = "Box_1-Test";
    let missing = blocked(&ctx, name);
    assert!(missing.starts_with("隔离预检未通过："));
    assert!(missing.contains("Sandboxie.ini"));
    let target = AccountTarget::AntigravityBox(name.into());
    let error = query_target(&ctx, &target, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(
        error,
        QuotaError::new(QuotaErrorKind::SandboxBlocked, &missing)
    );
    let home = Path::new(&ctx.cfg.user_home);
    fs::create_dir(home).unwrap();
    fs::create_dir(&ctx.cfg.sandboxie_dir).unwrap();
    fs::write(ctx.cfg.ini_path(), "[Box_1-Test]\r\nEnabled=y\r\n").unwrap();
    let unsynced = blocked(&ctx, name);
    fs::remove_dir_all(home).unwrap();
    assert!(unsynced.starts_with("隔离预检未通过："));
    assert_ne!(unsynced, missing);
}

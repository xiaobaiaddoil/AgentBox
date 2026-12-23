use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    /// Electron / native GUI window (supports single-instance duplicate guard & tray wake)
    ElectronGui { supports_cdp_theme: bool },
    /// Interactive CLI agent launched inside a sandboxed terminal (prefers Windows Terminal + Zsh, falls back to PowerShell)
    TerminalCli,
}

#[derive(Debug, Clone)]
pub struct LaunchTargetSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub short_tag: &'static str,
    pub kind: TargetKind,
    pub process_names: &'static [&'static str],
}

#[derive(Debug, Clone)]
pub struct AgentPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub short_name: &'static str,
    pub summary: &'static str,
    /// Relative to `<user_home>`, written as `OpenFilePath=<user_home>\<rel>`
    pub shared_user_rel_paths: &'static [&'static str],
    /// Relative to `<user_home>`, written as `ReadFilePath=<user_home>\<rel>` (shared read-only, prevents cross-box tampering)
    pub readonly_user_rel_paths: &'static [&'static str],
    /// Relative to `<user_home>` (without glob `*`), checked for stale sandbox shadow copies
    pub shadow_check_rel_paths: &'static [&'static str],
    /// Relative to `<user_home>`, written as `WriteFilePath=<user_home>\<rel>`
    pub isolated_user_rel_paths: &'static [&'static str],
    /// Raw Sandboxie path expressions, written as `WriteFilePath=<expr>`
    pub isolated_raw_paths: &'static [&'static str],
    /// Background helper processes auto-reaped by Sandboxie when primary apps exit
    pub linger_processes: &'static [&'static str],
    pub targets: &'static [LaunchTargetSpec],
}

pub const ANTIGRAVITY_TARGETS: &[LaunchTargetSpec] = &[
    LaunchTargetSpec {
        id: "ag_agent",
        label: "Antigravity Agent",
        short_tag: "AG-Agent",
        kind: TargetKind::ElectronGui {
            supports_cdp_theme: true,
        },
        process_names: &["Antigravity.exe"],
    },
    LaunchTargetSpec {
        id: "ag_ide",
        label: "Antigravity IDE",
        short_tag: "AG-IDE",
        kind: TargetKind::ElectronGui {
            supports_cdp_theme: false,
        },
        process_names: &["Antigravity IDE.exe"],
    },
    LaunchTargetSpec {
        id: "agy_cli",
        label: "Antigravity CLI (终端)",
        short_tag: "AGY",
        kind: TargetKind::TerminalCli,
        process_names: &["agy.exe"],
    },
];

pub const CURSOR_TARGETS: &[LaunchTargetSpec] = &[LaunchTargetSpec {
    id: "cursor",
    label: "Cursor IDE",
    short_tag: "Cursor",
    kind: TargetKind::ElectronGui {
        supports_cdp_theme: false,
    },
    process_names: &["Cursor.exe"],
}];

pub const WINDSURF_TARGETS: &[LaunchTargetSpec] = &[LaunchTargetSpec {
    id: "windsurf",
    label: "Windsurf IDE",
    short_tag: "Windsurf",
    kind: TargetKind::ElectronGui {
        supports_cdp_theme: false,
    },
    process_names: &["Windsurf.exe"],
}];

pub const CLAUDE_CODE_TARGETS: &[LaunchTargetSpec] = &[LaunchTargetSpec {
    id: "claude_cli",
    label: "Claude Code (终端)",
    short_tag: "Claude",
    kind: TargetKind::TerminalCli,
    process_names: &["claude.exe"],
}];

pub const CODEX_TARGETS: &[LaunchTargetSpec] = &[
    LaunchTargetSpec {
        id: "gpt_desktop",
        label: "ChatGPT / Codex 桌面端",
        short_tag: "GPT-App",
        kind: TargetKind::ElectronGui {
            supports_cdp_theme: false,
        },
        process_names: &["ChatGPT.exe", "Codex.exe", "chatgpt-desktop.exe"],
    },
    LaunchTargetSpec {
        id: "codex_cli",
        label: "Codex CLI (终端)",
        short_tag: "Codex",
        kind: TargetKind::TerminalCli,
        process_names: &["codex.exe"],
    },
];

pub const GEMINI_CLI_TARGETS: &[LaunchTargetSpec] = &[LaunchTargetSpec {
    id: "gemini_cli",
    label: "Gemini CLI (终端)",
    short_tag: "GeminiCLI",
    kind: TargetKind::TerminalCli,
    process_names: &["gemini.exe"],
}];

pub const BUILTIN_PRESETS: &[AgentPreset] = &[
    AgentPreset {
        id: "antigravity",
        name: "Google Antigravity (Agent + IDE + CLI)",
        short_name: "AG",
        summary: "隔离 Google 凭据、会话、daemon 与摘要运行态；共享项目、对话本体、presence 跨窗锁、插件、主题汉化、MCP 与 Skills",
        shared_user_rel_paths: &[
            r".gemini\antigravity\conversations",
            r".gemini\antigravity\brain",
            r".gemini\antigravity\annotations",
            // Shared 0-byte OS file locks (<conv_id>.lock) so concurrent sandboxes detect OpenElsewhere
            r".gemini\antigravity\presence",
            r".gemini\antigravity\plugin_data",
            r".gemini\antigravity\sidecar_data",
            r".gemini\antigravity\mcp",
            r".gemini\antigravity-cli\conversations",
            r".gemini\antigravity-cli\brain",
            r".gemini\antigravity-cli\annotations",
            r".gemini\antigravity-cli\implicit",
            r".gemini\antigravity-cli\presence",
            r".gemini\antigravity-cli\history.jsonl",
            r".gemini\antigravity-cli\settings.json",
            r".gemini\antigravity-ide",
            r".gemini\config\projects",
            r".gemini\config\plugins",
            r".gemini\config\sidecars",
            r".gemini\config\node_modules",
            r".gemini\config\config.json",
            r".gemini\config\mcp_config.json",
            r".gemini\extensions",
            r".gemini\hooks",
            r".gemini\GEMINI.md",
            r".gemini\settings.json",
            r".gemini\projects.json",
            r".gemini\trustedFolders.json",
            r".agents",
            r".antigravity-ide",
        ],
        readonly_user_rel_paths: &[r".gemini\antigravity\theme-patch"],
        shadow_check_rel_paths: &[
            r".gemini\config\projects",
            r".gemini\config\plugins",
            r".gemini\config\sidecars",
            r".gemini\config\node_modules",
            r".gemini\antigravity\conversations",
            r".gemini\antigravity\brain",
            r".gemini\antigravity\annotations",
            r".gemini\antigravity\presence",
            r".gemini\antigravity\plugin_data",
            r".gemini\antigravity\sidecar_data",
            r".gemini\antigravity\mcp",
            r".gemini\antigravity-cli\conversations",
            r".gemini\antigravity-cli\brain",
            r".gemini\antigravity-cli\annotations",
            r".gemini\antigravity-cli\implicit",
            r".gemini\antigravity-cli\presence",
            r".gemini\antigravity-cli\history.jsonl",
            r".gemini\antigravity-cli\settings.json",
            r".gemini\antigravity-ide",
            r".gemini\extensions",
            r".gemini\hooks",
            r".agents",
            r".antigravity-ide",
            r".gemini\config\config.json",
            r".gemini\config\mcp_config.json",
            r".gemini\GEMINI.md",
            r".gemini\settings.json",
            r".gemini\projects.json",
            r".gemini\trustedFolders.json",
        ],
        isolated_user_rel_paths: &[
            r".gemini\google_accounts.json*",
            r".gemini\oauth_creds.json*",
            r".gemini\installation_id*",
            r".gemini\antigravity-unified-session*",
            r".gemini\antigravity\installation_id*",
            r".gemini\antigravity\antigravity_state.pbtxt*",
            r".gemini\antigravity\daemon",
            // Isolate per-instance summary caches & RUNNING/InterruptedConversationIDs state so starting
            // Sandbox B never auto-resumes Sandbox A's live conversations or double-sends API requests.
            r".gemini\antigravity\conversation_summaries.db*",
            r".gemini\antigravity\agyhub_summaries_proto.pb*",
            r".gemini\antigravity-cli\installation_id*",
            r".gemini\antigravity-cli\jetski_state.pbtxt*",
            r".gemini\antigravity-cli\conversation_summaries.db*",
            r".gemini\antigravity-cli\jetbox_summaries_proto.pb*",
        ],
        isolated_raw_paths: &[
            r"%AppData%\Antigravity",
            r"%AppData%\Antigravity IDE",
            r"%LocalAppData%\antigravity-updater",
            r"%LocalAppData%\Temp\ag-theme-daemon-*",
            r"%LocalAppData%\Temp\ag-theme-daemon.log",
            r"%LocalAppData%\Temp\ag-cdp-relaunch-guard.json",
            r"%LocalAppData%\Temp\ag-win32-lnk-sig.json",
        ],
        linger_processes: &["node.exe"],
        targets: ANTIGRAVITY_TARGETS,
    },
    AgentPreset {
        id: "cursor",
        name: "Cursor IDE",
        short_name: "Cursor",
        summary: "隔离 %AppData%\\Cursor 登录态、machineId 与单实例锁；共享扩展插件、全局 Rules 与 MCP 配置",
        shared_user_rel_paths: &[
            r".cursor\extensions",
            r".cursor\mcp.json",
            r".cursor\rules",
            r".agents",
        ],
        readonly_user_rel_paths: &[],
        shadow_check_rel_paths: &[
            r".cursor\extensions",
            r".cursor\mcp.json",
            r".cursor\rules",
            r".agents",
        ],
        isolated_user_rel_paths: &[r".cursor\ide_state.json*"],
        isolated_raw_paths: &[r"%AppData%\Cursor"],
        linger_processes: &[],
        targets: CURSOR_TARGETS,
    },
    AgentPreset {
        id: "windsurf",
        name: "Windsurf IDE",
        short_name: "Windsurf",
        summary: "隔离 %AppData%\\Windsurf 会话与 Codeium 设备认证态；共享扩展插件、Memories 与 MCP 配置",
        shared_user_rel_paths: &[
            r".windsurf\extensions",
            r".codeium\windsurf\mcp_config.json",
            r".codeium\windsurf\memories",
            r".agents",
        ],
        readonly_user_rel_paths: &[],
        shadow_check_rel_paths: &[
            r".windsurf\extensions",
            r".codeium\windsurf\mcp_config.json",
            r".codeium\windsurf\memories",
            r".agents",
        ],
        isolated_user_rel_paths: &[
            r".codeium\windsurf\installation_id*",
            r".codeium\windsurf\user_settings.pb*",
        ],
        isolated_raw_paths: &[r"%AppData%\Windsurf"],
        linger_processes: &[],
        targets: WINDSURF_TARGETS,
    },
    AgentPreset {
        id: "claude_code",
        name: "Claude Code (CLI)",
        short_name: "Claude",
        summary: "隔离 .claude.json (OAuth 账号凭据) 与会话遥测；共享全局 CLAUDE.md、Skills、Plugins、历史与 settings.json",
        shared_user_rel_paths: &[
            r".claude\skills",
            r".claude\plugins",
            r".claude\projects",
            r".claude\sessions",
            r".claude\settings.json",
            r".claude\CLAUDE.md",
            r".claude\history.jsonl",
            r".agents",
        ],
        readonly_user_rel_paths: &[],
        shadow_check_rel_paths: &[
            r".claude\skills",
            r".claude\plugins",
            r".claude\projects",
            r".claude\sessions",
            r".claude\settings.json",
            r".claude\CLAUDE.md",
            r".claude\history.jsonl",
            r".agents",
        ],
        isolated_user_rel_paths: &[
            r".claude.json*",
            r".claude\.credentials.json*",
            r".claude\telemetry",
            r".claude\session-env",
        ],
        isolated_raw_paths: &[r"%AppData%\Claude"],
        linger_processes: &[],
        targets: CLAUDE_CODE_TARGETS,
    },
    AgentPreset {
        id: "codex",
        name: "OpenAI GPT / Codex (桌面端 + CLI)",
        short_name: "GPT",
        summary: "桌面端与 CLI 共用沙盒独立 GPT 账号；按沙盒隔离 auth.json、会话、记忆、历史、全部 SQLite 运行库与守护进程锁；共享 AGENTS.md、config.toml、Skills、Rules 与 Plugins",
        shared_user_rel_paths: &[
            r".codex\AGENTS.md",
            r".codex\config.toml",
            r".codex\skills",
            r".codex\rules",
            r".codex\plugins",
            r".agents",
        ],
        readonly_user_rel_paths: &[],
        shadow_check_rel_paths: &[
            r".codex\AGENTS.md",
            r".codex\config.toml",
            r".codex\skills",
            r".codex\rules",
            r".codex\plugins",
            r".agents",
        ],
        isolated_user_rel_paths: &[
            // Auth, secrets & per-account identity
            r".codex\auth.json",
            r".codex\auth.json.*",
            r".codex\.auth-*",
            r".codex\auth.json.lock",
            r".codex\auth.lock",
            r".codex\.agentbox_codex_profile",
            r".codex\installation_id*",
            r".codex\cap_sid*",
            r".codex\secrets",
            r".codex\.sandbox-secrets",
            r".codex\mcp-oauth-locks",
            r".codex\models_cache.json*",
            // Per-sandbox sessions, memories & prompt history (prevents multi-box lock/index split-brain)
            r".codex\sessions",
            r".codex\archived_sessions",
            r".codex\memories",
            r".codex\history.jsonl",
            // Desktop & CLI daemon locks, global state and all SQLite runtime DBs (including catch-all *.sqlite*)
            r".codex\process_manager",
            r".codex\app-server-control",
            r".codex\app-server-daemon",
            r".codex\.codex-global-state.json*",
            r".codex\.codex-global-state.sqlite*",
            r".codex\*.sqlite*",
            r".codex\.sqlite-maintenance.lock",
            r".codex\state_*.sqlite*",
            r".codex\memories_*.sqlite*",
            r".codex\thread_history_*.sqlite*",
            r".codex\logs_*.sqlite*",
            r".codex\goals_*.sqlite*",
            r".codex\queue_*.sqlite*",
            r".codex\turn_metadata_*.sqlite*",
            r".codex\session_index.jsonl*",
            r".codex\slash_command_usage.json*",
            r".codex\slash_command_usage.lock",
            r".codex\sqlite",
            r".codex\thread-writer-locks",
            r".codex\project-metadata-locks",
            r".codex\rollout-migrations",
            r".codex\tui-thread-reference-capabilities",
            r".codex\node_repl",
            r".codex\.sandbox",
            r".codex\dictation-history",
            r".codex\transcription-history.jsonl",
            r".codex\chrome-native-hosts-v2.json*",
            r".codex\version.json*",
            r".codex\automations",
            r".codex\browser",
            r".codex\computer-use",
            r".codex\ambient-suggestions",
            r".codex\cache",
            r".codex\log",
            r".codex\tmp",
            // Sandboxie-Plus implicitly appends `*` so this also matches `.tmpXXXXXX`
            // (keep until shared `config.toml` atomic write layout is separated).
            r".codex\.tmp",
        ],
        isolated_raw_paths: &[
            r"%AppData%\Codex",
            r"%AppData%\ChatGPT",
            r"%AppData%\OpenAI",
            r"%LocalAppData%\OpenAI\Codex",
            r"%LocalAppData%\Packages\OpenAI.Codex_*",
            r"%LocalAppData%\Packages\OpenAI.ChatGPT_*",
        ],
        linger_processes: &[],
        targets: CODEX_TARGETS,
    },
    AgentPreset {
        id: "gemini_cli",
        name: "Gemini CLI",
        short_name: "Gemini",
        summary: "隔离 Google OAuth 凭据与 installation_id（与同沙箱 Antigravity 自动共用同一 Google 账号）；共享 GEMINI.md、Extensions、Hooks 与 Skills",
        shared_user_rel_paths: &[
            r".gemini\GEMINI.md",
            r".gemini\settings.json",
            r".gemini\extensions",
            r".gemini\hooks",
            r".gemini\history",
            r".gemini\trustedFolders.json",
            r".agents",
        ],
        readonly_user_rel_paths: &[],
        shadow_check_rel_paths: &[
            r".gemini\GEMINI.md",
            r".gemini\settings.json",
            r".gemini\extensions",
            r".gemini\hooks",
            r".gemini\history",
            r".gemini\trustedFolders.json",
            r".agents",
        ],
        isolated_user_rel_paths: &[
            r".gemini\google_accounts.json*",
            r".gemini\oauth_creds.json*",
            r".gemini\installation_id*",
            r".gemini\state.json*",
        ],
        isolated_raw_paths: &[],
        linger_processes: &[],
        targets: GEMINI_CLI_TARGETS,
    },
];

pub fn get_preset(id: &str) -> Option<&'static AgentPreset> {
    BUILTIN_PRESETS
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(id))
}

pub fn get_target_spec(target_id: &str) -> Option<&'static LaunchTargetSpec> {
    for p in BUILTIN_PRESETS {
        for t in p.targets {
            if t.id.eq_ignore_ascii_case(target_id) {
                return Some(t);
            }
        }
    }
    None
}

pub fn preset_id_for_target(target_id: &str) -> Option<&'static str> {
    BUILTIN_PRESETS.iter().find_map(|p| {
        p.targets
            .iter()
            .any(|t| t.id.eq_ignore_ascii_case(target_id))
            .then_some(p.id)
    })
}

/// Checks whether `p` is a launchable file, including WindowsApps App Execution Aliases
/// (`IO_REPARSE_TAG_APPEXECLINK`) whose `metadata()` follow returns an error despite being executable.
pub fn is_launchable_file(p: &Path) -> bool {
    if p.is_file() {
        return true;
    }
    let lower = p.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    if lower.contains(r"\windowsapps\") && lower.ends_with(".exe") {
        return fs::symlink_metadata(p)
            .map(|m| !m.is_dir())
            .unwrap_or(false);
    }
    false
}

pub fn find_in_path(candidates: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in candidates {
            let full = dir.join(name);
            if is_launchable_file(&full) {
                return Some(full);
            }
        }
    }
    None
}

pub fn auto_detect_target_path(target_id: &str, user_home: &str) -> Option<PathBuf> {
    let u = user_home.trim_end_matches('\\');
    let check_list = |cands: &[String]| -> Option<PathBuf> {
        for c in cands {
            let p = PathBuf::from(c);
            if is_launchable_file(&p) {
                return Some(p);
            }
        }
        None
    };

    match target_id {
        "ag_agent" => check_list(&[
            r"D:\Program Files\Antigravity\Antigravity.exe".to_string(),
            format!(r"{u}\AppData\Local\Programs\antigravity\Antigravity.exe"),
            r"C:\Program Files\Antigravity\Antigravity.exe".to_string(),
        ]),
        "ag_ide" => check_list(&[
            r"D:\Program Files\Antigravity IDE\Antigravity IDE.exe".to_string(),
            r"C:\Program Files\Antigravity IDE\Antigravity IDE.exe".to_string(),
            format!(r"{u}\AppData\Local\Programs\Antigravity IDE\Antigravity IDE.exe"),
        ]),
        "agy_cli" => check_list(&[
            format!(r"{u}\AppData\Local\agy\bin\agy.exe"),
            format!(r"{u}\.gemini\bin\agy.exe"),
        ])
        .or_else(|| find_in_path(&["agy.exe"])),
        "cursor" => check_list(&[
            format!(r"{u}\AppData\Local\Programs\cursor\Cursor.exe"),
            r"D:\Program Files\Cursor\Cursor.exe".to_string(),
            r"C:\Program Files\Cursor\Cursor.exe".to_string(),
        ]),
        "windsurf" => check_list(&[
            format!(r"{u}\AppData\Local\Programs\Windsurf\Windsurf.exe"),
            r"D:\Program Files\Windsurf\Windsurf.exe".to_string(),
            r"C:\Program Files\Windsurf\Windsurf.exe".to_string(),
        ]),
        "claude_cli" => check_list(&[
            format!(r"{u}\.local\bin\claude.exe"),
            format!(r"{u}\AppData\Local\Programs\claude-code\claude.exe"),
        ])
        .or_else(|| find_in_path(&["claude.exe", "claude.cmd"])),
        "gpt_desktop" => crate::winapi::detect_openai_desktop_exe()
            .or_else(|| {
                check_list(&[
                    format!(r"{u}\AppData\Local\Programs\ChatGPT\ChatGPT.exe"),
                    format!(r"{u}\AppData\Local\Programs\Codex\Codex.exe"),
                    r"D:\Program Files\ChatGPT\ChatGPT.exe".to_string(),
                    r"C:\Program Files\ChatGPT\ChatGPT.exe".to_string(),
                    r"D:\Program Files\Codex\Codex.exe".to_string(),
                    r"C:\Program Files\Codex\Codex.exe".to_string(),
                    format!(
                        r"{u}\AppData\Local\Microsoft\WindowsApps\OpenAI.Codex_2p2nqsd0c76g0\chatgpt-desktop.exe"
                    ),
                    format!(r"{u}\AppData\Local\Microsoft\WindowsApps\chatgpt-desktop.exe"),
                ])
            })
            .or_else(|| find_in_path(&["chatgpt-desktop.exe", "ChatGPT.exe", "Codex.exe"])),
        "codex_cli" => find_in_path(&["codex.exe", "codex.cmd"]),
        "gemini_cli" => find_in_path(&["gemini.exe", "gemini.cmd"]),
        _ => None,
    }
}

fn decode_base64url(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b' ' | b'\r' | b'\n' | b'\t' => continue,
            _ => return None,
        } as u32;
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn format_plan_badge(raw_plan: &str) -> Option<String> {
    let p = raw_plan.trim();
    if p.is_empty() {
        return None;
    }
    let badge = match p.to_ascii_lowercase().as_str() {
        "free" => "Free".to_string(),
        "plus" => "Plus".to_string(),
        "pro" => "Pro".to_string(),
        "team" => "Team".to_string(),
        "enterprise" => "Enterprise".to_string(),
        "edu" => "Edu".to_string(),
        other => other.to_string(),
    };
    Some(badge)
}

fn non_empty_str_field(obj: &serde_json::Value, key: &str) -> bool {
    obj.get(key)
        .and_then(|x| x.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

/// Checks whether `.codex\auth.json` text contains actual OpenAI/Codex credentials
/// (non-empty OAuth tokens or `OPENAI_API_KEY`), rejecting placeholder objects such as
/// `{}` or `{"status":"initializing"}`.
pub fn has_valid_codex_auth_credentials(raw: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}'))
    else {
        return false;
    };
    if !v.is_object() {
        return false;
    }
    if non_empty_str_field(&v, "OPENAI_API_KEY") || non_empty_str_field(&v, "id_token") {
        return true;
    }
    if let Some(tokens) = v.get("tokens").filter(|t| t.is_object()) {
        if non_empty_str_field(tokens, "id_token")
            || non_empty_str_field(tokens, "access_token")
            || non_empty_str_field(tokens, "refresh_token")
        {
            return true;
        }
    }
    false
}

/// Strict OAuth credential check for browser login auto-import.
/// Requires `tokens.id_token` plus at least one of `tokens.access_token` / `tokens.refresh_token`,
/// and a parseable JWT identity display. Rejects API-key-only files and placeholder JSON.
pub fn has_valid_codex_oauth_credentials(raw: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}'))
    else {
        return false;
    };
    let Some(tokens) = v.get("tokens").filter(|t| t.is_object()) else {
        return false;
    };
    non_empty_str_field(tokens, "id_token")
        && (non_empty_str_field(tokens, "access_token")
            || non_empty_str_field(tokens, "refresh_token"))
        && probe_codex_auth_json_display(raw).is_some()
}

/// Read-only parser for `.codex\auth.json` that extracts ONLY human-readable identity metadata
/// (email & subscription tier from the JWT `id_token` payload). Never returns tokens or API keys.
pub fn probe_codex_auth_json_display(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')).ok()?;
    if !v.is_object() {
        return None;
    }
    let id_token = v
        .get("tokens")
        .and_then(|t| t.get("id_token"))
        .or_else(|| v.get("id_token"))
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(jwt) = id_token {
        let mut parts = jwt.split('.');
        let _header = parts.next();
        if let Some(payload_b64) = parts.next() {
            if let Some(payload_bytes) = decode_base64url(payload_b64) {
                if let Ok(payload_str) = std::str::from_utf8(&payload_bytes) {
                    if let Ok(claims) = serde_json::from_str::<serde_json::Value>(payload_str) {
                        let email = claims
                            .get("email")
                            .and_then(|x| x.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let auth_ns = claims.get("https://api.openai.com/auth");
                        let plan = auth_ns
                            .and_then(|o| o.get("chatgpt_plan_type"))
                            .and_then(|x| x.as_str())
                            .and_then(format_plan_badge);
                        if let Some(em) = email {
                            return Some(match plan {
                                Some(pl) => format!("{em} ({pl})"),
                                None => em.to_string(),
                            });
                        }
                        if let Some(uid) = auth_ns
                            .and_then(|o| o.get("chatgpt_user_id"))
                            .or_else(|| claims.get("sub"))
                            .and_then(|x| x.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            return Some(match plan {
                                Some(pl) => format!("{uid} ({pl})"),
                                None => uid.to_string(),
                            });
                        }
                    }
                }
            }
        }
    }

    if non_empty_str_field(&v, "OPENAI_API_KEY") {
        return Some("API Key 认证".to_string());
    }

    if id_token.is_some()
        || v.get("tokens").is_some_and(|t| {
            t.is_object()
                && (non_empty_str_field(t, "access_token")
                    || non_empty_str_field(t, "refresh_token"))
        })
    {
        return Some("已配置认证".to_string());
    }
    None
}

/// Normalizes a probed account label (e.g. `"alice@example.com (Pro)"` -> `"alice@example.com"`)
/// for duplicate-account detection across host and sandboxes. Returns `None` for generic placeholders.
pub fn normalize_account_identity_for_dedup(acc: &str) -> Option<String> {
    let trimmed = acc.trim();
    if trimmed.is_empty() || trimmed == "已配置认证" || trimmed == "API Key 认证" {
        return None;
    }
    let core = if let Some((base, suffix)) = trimmed.rsplit_once(" (") {
        if suffix.ends_with(')') && !base.trim().is_empty() {
            base.trim()
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    Some(core.to_ascii_lowercase())
}

/// Read-only account probe inside `<user_root>` (either host `user_home` or `<box_dir>\user\current`).
/// Never reads or exposes tokens/secrets — only extracts human-readable username/email identifiers.
pub fn probe_preset_account(preset_id: &str, user_root: &Path) -> Option<String> {
    match preset_id {
        "antigravity" => {
            let p = user_root.join(r"AppData\Roaming\Antigravity\app_storage.json");
            let raw = fs::read_to_string(p).ok()?;
            let v = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')).ok()?;
            v.get("agy.onboarding.lastLoginUsername")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        }
        "gemini_cli" => {
            let p = user_root.join(r".gemini\google_accounts.json");
            let raw = fs::read_to_string(p).ok()?;
            let v = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')).ok()?;
            v.get("active")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        }
        "claude_code" => {
            let p = user_root.join(".claude.json");
            let raw = fs::read_to_string(p).ok()?;
            let v = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')).ok()?;
            v.get("oauthAccount")
                .and_then(|o| o.get("emailAddress").or_else(|| o.get("email")))
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        }
        "cursor" => {
            let p = user_root.join(r"AppData\Roaming\Cursor\User\globalStorage\storage.json");
            let raw = fs::read_to_string(p).ok()?;
            let v = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')).ok()?;
            v.get("cursorAuth/cachedEmail")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        }
        "codex" => {
            let p = user_root.join(r".codex\auth.json");
            if !p.is_file() {
                return None;
            }
            let raw = fs::read_to_string(&p).ok()?;
            // 0-byte or whitespace-only files include Sandboxie native deletion tombstones
            if raw.trim().is_empty() {
                return None;
            }
            probe_codex_auth_json_display(&raw)
        }
        "windsurf" => {
            let p = user_root.join(r"AppData\Roaming\Windsurf\User\globalStorage\storage.json");
            let raw = fs::read_to_string(p).ok()?;
            let v = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')).ok()?;
            v.get("codeium.windsurf.email")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        }
        _ => None,
    }
}

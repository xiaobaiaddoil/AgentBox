use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    /// Electron / native GUI window (supports single-instance duplicate guard & tray wake)
    ElectronGui { supports_cdp_theme: bool },
    /// Interactive CLI agent launched inside a sandboxed PowerShell window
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

pub const CODEX_TARGETS: &[LaunchTargetSpec] = &[LaunchTargetSpec {
    id: "codex_cli",
    label: "Codex CLI (终端)",
    short_tag: "Codex",
    kind: TargetKind::TerminalCli,
    process_names: &["codex.exe"],
}];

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
        summary: "隔离 Google 凭据、会话与 daemon 端口锁；共享项目、对话历史、插件、主题汉化、MCP 与 Skills",
        shared_user_rel_paths: &[
            r".gemini\antigravity\conversations",
            r".gemini\antigravity\brain",
            r".gemini\antigravity\annotations",
            r".gemini\antigravity\conversation_summaries.db*",
            r".gemini\antigravity\agyhub_summaries_proto.pb",
            r".gemini\antigravity\plugin_data",
            r".gemini\antigravity\sidecar_data",
            r".gemini\antigravity\theme-patch",
            r".gemini\antigravity\mcp",
            r".gemini\antigravity-cli\conversations",
            r".gemini\antigravity-cli\brain",
            r".gemini\antigravity-cli\annotations",
            r".gemini\antigravity-cli\implicit",
            r".gemini\antigravity-cli\conversation_summaries.db*",
            r".gemini\antigravity-cli\jetbox_summaries_proto.pb",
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
        shadow_check_rel_paths: &[
            r".gemini\config\projects",
            r".gemini\config\plugins",
            r".gemini\config\sidecars",
            r".gemini\config\node_modules",
            r".gemini\antigravity\conversations",
            r".gemini\antigravity\brain",
            r".gemini\antigravity\annotations",
            r".gemini\antigravity\plugin_data",
            r".gemini\antigravity\sidecar_data",
            r".gemini\antigravity\theme-patch",
            r".gemini\antigravity\mcp",
            r".gemini\antigravity-cli\conversations",
            r".gemini\antigravity-cli\brain",
            r".gemini\antigravity-cli\annotations",
            r".gemini\antigravity-cli\implicit",
            r".gemini\antigravity-cli\conversation_summaries.db",
            r".gemini\antigravity-cli\conversation_summaries.db-shm",
            r".gemini\antigravity-cli\conversation_summaries.db-wal",
            r".gemini\antigravity-cli\jetbox_summaries_proto.pb",
            r".gemini\antigravity-cli\history.jsonl",
            r".gemini\antigravity-cli\settings.json",
            r".gemini\antigravity-ide",
            r".gemini\extensions",
            r".gemini\hooks",
            r".agents",
            r".antigravity-ide",
            r".gemini\config\config.json",
            r".gemini\config\mcp_config.json",
            r".gemini\antigravity\agyhub_summaries_proto.pb",
            r".gemini\antigravity\conversation_summaries.db",
            r".gemini\antigravity\conversation_summaries.db-shm",
            r".gemini\antigravity\conversation_summaries.db-wal",
            r".gemini\GEMINI.md",
            r".gemini\settings.json",
            r".gemini\projects.json",
            r".gemini\trustedFolders.json",
        ],
        isolated_user_rel_paths: &[
            r".gemini\google_accounts.json",
            r".gemini\oauth_creds.json",
            r".gemini\installation_id",
            r".gemini\antigravity\installation_id",
            r".gemini\antigravity\antigravity_state.pbtxt",
            r".gemini\antigravity\daemon",
            r".gemini\antigravity\presence",
            r".gemini\antigravity-cli\installation_id",
            r".gemini\antigravity-cli\jetski_state.pbtxt",
            r".gemini\antigravity-cli\presence",
        ],
        isolated_raw_paths: &[
            r"%AppData%\Antigravity",
            r"%AppData%\Antigravity IDE",
            r"%LocalAppData%\Temp\ag-theme-daemon-*",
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
        shadow_check_rel_paths: &[
            r".cursor\extensions",
            r".cursor\mcp.json",
            r".cursor\rules",
            r".agents",
        ],
        isolated_user_rel_paths: &[r".cursor\ide_state.json"],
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
        shadow_check_rel_paths: &[
            r".windsurf\extensions",
            r".codeium\windsurf\mcp_config.json",
            r".codeium\windsurf\memories",
            r".agents",
        ],
        isolated_user_rel_paths: &[
            r".codeium\windsurf\installation_id",
            r".codeium\windsurf\user_settings.pb",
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
            r".claude.json",
            r".claude\telemetry",
            r".claude\session-env",
        ],
        isolated_raw_paths: &[r"%AppData%\Claude"],
        linger_processes: &[],
        targets: CLAUDE_CODE_TARGETS,
    },
    AgentPreset {
        id: "codex",
        name: "OpenAI Codex (CLI)",
        short_name: "Codex",
        summary: "隔离 .codex\\auth.json、密钥与实例锁；共享 AGENTS.md、config.toml、Skills、Rules、Plugins 与历史会话",
        shared_user_rel_paths: &[
            r".codex\AGENTS.md",
            r".codex\config.toml",
            r".codex\skills",
            r".codex\rules",
            r".codex\plugins",
            r".codex\memories",
            r".codex\sessions",
            r".codex\archived_sessions",
            r".codex\history.jsonl",
            r".agents",
        ],
        shadow_check_rel_paths: &[
            r".codex\AGENTS.md",
            r".codex\config.toml",
            r".codex\skills",
            r".codex\rules",
            r".codex\plugins",
            r".codex\memories",
            r".codex\sessions",
            r".codex\archived_sessions",
            r".codex\history.jsonl",
            r".agents",
        ],
        isolated_user_rel_paths: &[
            r".codex\auth.json",
            r".codex\auth.json.lock",
            r".codex\auth.lock",
            r".codex\installation_id",
            r".codex\cap_sid",
            r".codex\secrets",
            r".codex\.sandbox-secrets",
            r".codex\mcp-oauth-locks",
            r".codex\process_manager",
        ],
        isolated_raw_paths: &[r"%AppData%\Codex"],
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
            r".gemini\google_accounts.json",
            r".gemini\oauth_creds.json",
            r".gemini\installation_id",
            r".gemini\state.json",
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

pub fn find_in_path(candidates: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in candidates {
            let full = dir.join(name);
            if full.is_file() {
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
            if p.is_file() {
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
        "codex_cli" => find_in_path(&["codex.exe", "codex.cmd"]),
        "gemini_cli" => find_in_path(&["gemini.exe", "gemini.cmd"]),
        _ => None,
    }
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
            if p.is_file() {
                Some("已配置认证".to_string())
            } else {
                None
            }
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

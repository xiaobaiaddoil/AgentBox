use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::config::AppConfig;
use crate::winapi;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoxRunningState {
    pub total_pids: usize,
    pub agent_running: bool,
    pub agent_visible: bool,
    pub ide_running: bool,
    pub ide_visible: bool,
    pub agent_pids: Vec<u32>,
    pub ide_pids: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct SandboxInfo {
    pub name: String,
    pub border_color: String,
    pub account: String,
    pub account_warning: Option<String>,
    pub running_pids: usize,
    pub agent_running: bool,
    pub agent_visible: bool,
    pub ide_running: bool,
    pub ide_visible: bool,
    pub shadow_count: usize,
    pub missing_count: usize,
    pub trailing_slash_count: usize,
    pub stale_removed_count: usize,
    pub quarantine_dir: Option<PathBuf>,
    pub chrome_profile: Option<String>,
}

impl SandboxInfo {
    pub fn issue_count(&self) -> usize {
        self.missing_count
            + self.trailing_slash_count
            + self.shadow_count
            + self.stale_removed_count
    }

    pub fn sync_status_text(&self) -> String {
        let issues = self.issue_count();
        if issues == 0 {
            "已同步完整共享".to_string()
        } else if self.shadow_count > 0 || self.trailing_slash_count > 0 {
            format!(
                "待修复 (影子:{} / 规则:{})",
                self.shadow_count,
                self.missing_count + self.trailing_slash_count + self.stale_removed_count
            )
        } else {
            format!("待同步 ({issues} 项)")
        }
    }

    pub fn run_status_text(&self) -> String {
        if self.running_pids == 0 {
            return "未启动".to_string();
        }
        let agent_tag = if self.agent_running {
            if self.agent_visible {
                Some("Agent")
            } else {
                Some("Agent后台")
            }
        } else {
            None
        };
        let ide_tag = if self.ide_running {
            if self.ide_visible {
                Some("IDE")
            } else {
                Some("IDE后台")
            }
        } else {
            None
        };
        match (agent_tag, ide_tag) {
            (Some(a), Some(i)) => format!("运行中 ({a}+{i} · {})", self.running_pids),
            (Some(a), None) => format!("运行中 ({a} · {})", self.running_pids),
            (None, Some(i)) => format!("运行中 ({i} · {})", self.running_pids),
            (None, None) => format!("运行中 ({})", self.running_pids),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SandboxSnapshot {
    pub host_account: Option<String>,
    pub managed: Vec<SandboxInfo>,
    pub unmanaged_names: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct QuarantineConflict {
    pub box_name: String,
    pub rel_path: String,
    pub quarantine_root: PathBuf,
}

#[derive(Debug, Clone)]
pub struct SyncResult {
    pub box_count: usize,
    pub backup_path: Option<PathBuf>,
    pub locked_boxes: Vec<String>,
    pub rescued_files: usize,
    pub quarantined_conflicts: Vec<QuarantineConflict>,
}

pub fn is_valid_box_name(name: &str) -> bool {
    let len = name.len();
    (2..=32).contains(&len)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn is_valid_hex_color(hex: &str) -> bool {
    let bytes = hex.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(|b| b.is_ascii_hexdigit())
}

pub fn is_system_section(name: &str) -> bool {
    name.eq_ignore_ascii_case("GlobalSettings")
        || name.eq_ignore_ascii_case("DefaultBox")
        || name.to_ascii_lowercase().starts_with("usersettings_")
        || name.to_ascii_lowercase().starts_with("template")
}

pub fn normalize_rule_key(line: &str) -> String {
    let t = line.trim();
    if let Some((k, v)) = t.split_once('=') {
        let k_norm = k.trim().to_ascii_lowercase();
        let v_norm = v.trim().trim_end_matches('\\').to_ascii_lowercase();
        format!("{k_norm}={v_norm}")
    } else {
        t.to_ascii_lowercase()
    }
}

pub fn shadow_check_rel_paths() -> &'static [&'static str] {
    &[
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
        r".gemini\antigravity\theme-patch",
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
    ]
}

pub fn required_open_paths(cfg: &AppConfig) -> Vec<String> {
    let u = cfg.user_home.trim_end_matches('\\');
    let mut list = Vec::new();
    for d in &cfg.project_dirs {
        let trimmed = d.trim().trim_end_matches('\\');
        if !trimmed.is_empty() {
            list.push(trimmed.to_string());
        }
    }
    let shared = [
        // Antigravity Agent shared data
        r".gemini\antigravity\conversations",
        r".gemini\antigravity\brain",
        r".gemini\antigravity\annotations",
        // Shared 0-byte exclusive OS file locks (<conv_id>.lock) so concurrent sandboxes detect OpenElsewhere
        r".gemini\antigravity\presence",
        r".gemini\antigravity\plugin_data",
        r".gemini\antigravity\sidecar_data",
        r".gemini\antigravity\theme-patch",
        r".gemini\antigravity\mcp",
        // Antigravity CLI & IDE shared data (per user decision B8, keeping CLI device/summary runtime isolated)
        r".gemini\antigravity-cli\conversations",
        r".gemini\antigravity-cli\brain",
        r".gemini\antigravity-cli\annotations",
        r".gemini\antigravity-cli\implicit",
        r".gemini\antigravity-cli\presence",
        r".gemini\antigravity-cli\history.jsonl",
        r".gemini\antigravity-cli\settings.json",
        r".gemini\antigravity-ide",
        // Projects, plugins, sidecars, MCP, Skills, Rules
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
    ];
    for s in shared {
        list.push(format!(r"{u}\{s}"));
    }
    list
}

pub fn required_write_paths(cfg: &AppConfig) -> Vec<String> {
    let u = cfg.user_home.trim_end_matches('\\');
    vec![
        format!(r"{u}\.gemini\google_accounts.json"),
        format!(r"{u}\.gemini\oauth_creds.json"),
        format!(r"{u}\.gemini\installation_id"),
        format!(r"{u}\.gemini\antigravity\installation_id"),
        format!(r"{u}\.gemini\antigravity\antigravity_state.pbtxt"),
        // A1: Prevent sandbox from reading host language_server hub_*.json / csrfToken (anti-hijack)
        format!(r"{u}\.gemini\antigravity\daemon"),
        // Isolate per-instance summary caches & RUNNING/InterruptedConversationIDs state so starting
        // Sandbox B never auto-resumes Sandbox A's live conversations or double-sends API requests.
        // Shared `conversations/` is still indexed automatically via reconcileSummaries + runWatcher.
        format!(r"{u}\.gemini\antigravity\conversation_summaries.db*"),
        format!(r"{u}\.gemini\antigravity\agyhub_summaries_proto.pb"),
        // CLI per-instance identity & summary runtime state stay isolated even though CLI history is shared
        format!(r"{u}\.gemini\antigravity-cli\installation_id"),
        format!(r"{u}\.gemini\antigravity-cli\jetski_state.pbtxt"),
        format!(r"{u}\.gemini\antigravity-cli\conversation_summaries.db*"),
        format!(r"{u}\.gemini\antigravity-cli\jetbox_summaries_proto.pb"),
        r"%AppData%\Antigravity".to_string(),
        r"%AppData%\Antigravity IDE".to_string(),
        r"%LocalAppData%\Microsoft\Credentials".to_string(),
        r"%AppData%\Microsoft\Credentials".to_string(),
        r"%LocalAppData%\Temp\ag-theme-daemon-*".to_string(),
    ]
}

fn conflicting_rule_keys(req_open: &[String], req_write: &[String]) -> HashSet<String> {
    let mut keys = HashSet::with_capacity(req_open.len() + req_write.len());
    for p in req_open {
        keys.insert(normalize_rule_key(&format!("WriteFilePath={p}")));
    }
    for p in req_write {
        keys.insert(normalize_rule_key(&format!("OpenFilePath={p}")));
    }
    keys
}

fn is_safe_install_dir(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    // Reject drive roots (e.g. C:\) or top-level system directories
    let s = dir.to_string_lossy().trim_end_matches('\\').to_string();
    if s.len() <= 3 {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if lower.ends_with(r":\windows")
        || lower.ends_with(r":\program files")
        || lower.ends_with(r":\program files (x86)")
        || lower.ends_with(r"\programs")
    {
        return false;
    }
    true
}

/// B7: ReadFilePath for Agent & IDE install dirs so auto-updater cannot create 600MB private copies inside sandboxes.
pub fn required_read_paths(cfg: &AppConfig) -> Vec<String> {
    if !cfg.protect_install_dirs {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let agent_exe = cfg.resolve_agent_exe();
    if agent_exe.exists() {
        if let Some(parent) = agent_exe.parent() {
            if is_safe_install_dir(parent) {
                let s = parent.to_string_lossy().trim_end_matches('\\').to_string();
                if seen.insert(s.to_ascii_lowercase()) {
                    out.push(s);
                }
            }
        }
    }

    let ide_trimmed = cfg.ide_exe.trim();
    if !ide_trimmed.is_empty() {
        let ide_path = Path::new(ide_trimmed);
        if ide_path.exists() {
            if let Some(parent) = ide_path.parent() {
                if is_safe_install_dir(parent) {
                    let s = parent.to_string_lossy().trim_end_matches('\\').to_string();
                    if seen.insert(s.to_ascii_lowercase()) {
                        out.push(s);
                    }
                }
            }
        }
    }

    out
}

/// B3: ClosedFilePath rules derived from config `conflict_dll_dirs` (no hardcoded machine paths).
pub fn required_closed_paths(cfg: &AppConfig) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for dir in &cfg.conflict_dll_dirs {
        let trimmed = dir.trim().trim_end_matches('\\').trim_end_matches('*').trim_end_matches('\\');
        if trimmed.is_empty() {
            continue;
        }
        let rule = format!(r"{trimmed}\*");
        if seen.insert(rule.to_ascii_lowercase()) {
            out.push(rule);
        }
    }
    out
}

pub fn read_ini_lines_auto(ini_path: &Path) -> Result<Vec<String>, String> {
    let bytes =
        fs::read(ini_path).map_err(|e| format!("读取 {} 失败: {e}", ini_path.display()))?;
    let text = if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Ok(text
        .split('\n')
        .map(|s| s.trim_end_matches('\r').to_string())
        .collect())
}

/// A4: Atomic write with UTF-8 BOM + CRLF + flush + MoveFileExW replace.
pub fn write_ini_lines_atomic(ini_path: &Path, lines: &[String]) -> Result<(), String> {
    let mut out = Vec::with_capacity(lines.len() * 48 + 3);
    // UTF-8 BOM so Sandboxie-Plus natively parses Chinese paths cleanly
    out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    let joined = lines.join("\r\n");
    out.extend_from_slice(joined.as_bytes());
    if !joined.ends_with("\r\n") {
        out.extend_from_slice(b"\r\n");
    }

    let tmp_path = PathBuf::from(format!("{}.tmp.{}", ini_path.display(), std::process::id()));
    {
        let mut f = fs::File::create(&tmp_path)
            .map_err(|e| format!("创建临时 INI 失败 ({}): {e}", tmp_path.display()))?;
        f.write_all(&out)
            .map_err(|e| format!("写入临时 INI 失败 ({}): {e}", tmp_path.display()))?;
        let _ = f.sync_all();
    }

    if let Err(e) = winapi::atomic_replace_file(&tmp_path, ini_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("写入 {} 失败: {e}", ini_path.display()));
    }
    Ok(())
}

/// A4: Create a timestamped backup `Sandboxie.ini.<YYYYMMDD-HHMMSS>.bak` and retain latest 10 backups.
pub fn backup_ini_timestamped(ini_path: &Path) -> Result<PathBuf, String> {
    let parent = ini_path
        .parent()
        .ok_or_else(|| format!("无法确定备份目录: {}", ini_path.display()))?;
    let file_name = ini_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Sandboxie.ini");
    let ts = winapi::local_timestamp_compact();

    let mut bak_path = parent.join(format!("{file_name}.{ts}.bak"));
    let mut seq = 1usize;
    while bak_path.exists() {
        bak_path = parent.join(format!("{file_name}.{ts}-{seq}.bak"));
        seq += 1;
    }

    fs::copy(ini_path, &bak_path)
        .map_err(|e| format!("备份 {} 到 {} 失败: {e}", ini_path.display(), bak_path.display()))?;

    // Prune older timestamped backups, keeping the newest 10
    let prefix = format!("{file_name}.");
    if let Ok(entries) = fs::read_dir(parent) {
        let mut backups: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with(&prefix) && n.ends_with(".bak") && n != format!("{file_name}.bak"))
                    .unwrap_or(false)
            })
            .collect();
        backups.sort();
        if backups.len() > 10 {
            let remove_count = backups.len() - 10;
            for old in backups.into_iter().take(remove_count) {
                let _ = fs::remove_file(old);
            }
        }
    }

    Ok(bak_path)
}

fn find_section_bounds(lines: &[String], section: &str) -> Option<(usize, usize)> {
    let target = format!("[{section}]");
    let start = lines
        .iter()
        .position(|l| l.trim().eq_ignore_ascii_case(&target))?;
    let mut end = lines.len();
    for (i, line) in lines.iter().enumerate().skip(start + 1) {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') && t.len() >= 3 {
            end = i;
            break;
        }
    }
    Some((start, end))
}

fn collect_all_non_system_sections(lines: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in lines {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') && t.len() >= 3 {
            let sec = &t[1..t.len() - 1];
            if !is_system_section(sec) && seen.insert(sec.to_ascii_lowercase()) {
                out.push(sec.to_string());
            }
        }
    }
    out
}

/// A3: If `cfg.managed_boxes` is `None` (legacy config), migrate existing non-system boxes once.
pub fn ensure_managed_boxes_migrated(cfg: &mut AppConfig, cfg_path: &Path, lines: &[String]) {
    if cfg.managed_boxes.is_none() {
        let existing = collect_all_non_system_sections(lines);
        cfg.managed_boxes = Some(existing);
        if cfg.load_error.is_none() {
            let _ = cfg.save(cfg_path);
        }
    }
}

fn replace_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    let lower_h = haystack.to_ascii_lowercase();
    let lower_n = needle.to_ascii_lowercase();
    if lower_n.is_empty() {
        return haystack.to_string();
    }
    let mut result = String::with_capacity(haystack.len());
    let mut start = 0usize;
    while let Some(pos) = lower_h[start..].find(&lower_n) {
        let abs = start + pos;
        result.push_str(&haystack[start..abs]);
        result.push_str(replacement);
        start = abs + needle.len();
    }
    result.push_str(&haystack[start..]);
    result
}

/// B4: Resolve actual sandbox data directory from `FileRootPath` in `[box_name]` or `[GlobalSettings]`,
/// falling back to `cfg.sandbox_root_dir/<box_name>`.
pub fn resolve_box_data_dir(cfg: &AppConfig, lines: &[String], box_name: &str) -> PathBuf {
    let mut raw_root: Option<String> = None;

    if let Some((start, end)) = find_section_bounds(lines, box_name) {
        for line in &lines[start + 1..end] {
            let t = line.trim();
            if let Some((k, v)) = t.split_once('=') {
                if k.trim().eq_ignore_ascii_case("FileRootPath") && !v.trim().is_empty() {
                    raw_root = Some(v.trim().to_string());
                    break;
                }
            }
        }
    }

    if raw_root.is_none() {
        if let Some((start, end)) = find_section_bounds(lines, "GlobalSettings") {
            for line in &lines[start + 1..end] {
                let t = line.trim();
                if let Some((k, v)) = t.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("FileRootPath") && !v.trim().is_empty() {
                        raw_root = Some(v.trim().to_string());
                        break;
                    }
                }
            }
        }
    }

    if let Some(template) = raw_root {
        let mut expanded = replace_case_insensitive(&template, "%SANDBOX%", box_name);
        if let Ok(user) = std::env::var("USERNAME") {
            expanded = replace_case_insensitive(&expanded, "%USER%", &user);
        }
        if let Ok(sys_drive) = std::env::var("SystemDrive") {
            expanded = replace_case_insensitive(&expanded, "%SystemDrive%", &sys_drive);
        }
        if !expanded.contains('%') {
            return PathBuf::from(expanded.trim_end_matches('\\'));
        }
    }

    Path::new(&cfg.sandbox_root_dir).join(box_name)
}

pub fn parse_listpids_output(text: &str) -> (usize, Vec<u32>) {
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return (0, Vec::new());
    };
    let Ok(count) = first.trim().parse::<usize>() else {
        return (0, Vec::new());
    };
    if count == 0 {
        return (0, Vec::new());
    }
    let pids: Vec<u32> = lines
        .filter_map(|l| l.trim().parse::<u32>().ok())
        .filter(|&pid| pid != 0)
        .collect();
    (count, pids)
}

pub fn get_box_running_state(cfg: &AppConfig, box_name: &str) -> BoxRunningState {
    let start_exe = cfg.start_exe();
    if !start_exe.exists() {
        return BoxRunningState::default();
    }
    let output = Command::new(&start_exe)
        .args([format!("/box:{box_name}"), "/listpids".to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let Ok(out) = output else {
        return BoxRunningState::default();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let (total_pids, pids) = parse_listpids_output(&text);
    if total_pids == 0 {
        return BoxRunningState::default();
    }

    let agent_name = cfg
        .resolve_agent_exe()
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Antigravity.exe".to_string());
    let ide_name = Path::new(&cfg.ide_exe)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Antigravity IDE.exe".to_string());

    let mut agent_pids = Vec::new();
    let mut ide_pids = Vec::new();
    for pid in pids {
        if let Some(exe_name) = winapi::get_process_exe_name(pid) {
            if exe_name.eq_ignore_ascii_case(&agent_name) {
                agent_pids.push(pid);
            }
            if exe_name.eq_ignore_ascii_case(&ide_name) {
                ide_pids.push(pid);
            }
        }
    }

    let agent_running = !agent_pids.is_empty();
    let ide_running = !ide_pids.is_empty();
    let agent_visible = agent_running && winapi::has_visible_main_window(&agent_pids);
    let ide_visible = ide_running && winapi::has_visible_main_window(&ide_pids);

    BoxRunningState {
        total_pids,
        agent_running,
        agent_visible,
        ide_running,
        ide_visible,
        agent_pids,
        ide_pids,
    }
}

pub fn get_box_running_pid_count(cfg: &AppConfig, box_name: &str) -> usize {
    let start_exe = cfg.start_exe();
    if !start_exe.exists() {
        return 0;
    }
    let output = Command::new(&start_exe)
        .args([format!("/box:{box_name}"), "/listpids".to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    if let Ok(out) = output {
        let text = String::from_utf8_lossy(&out.stdout);
        return parse_listpids_output(&text).0;
    }
    0
}

pub fn stop_box_and_wait(cfg: &AppConfig, box_name: &str, timeout_ms: u64) -> bool {
    let start_exe = cfg.start_exe();
    if !start_exe.exists() {
        return true;
    }
    let _ = Command::new(&start_exe)
        .args([format!("/box:{box_name}"), "/terminate".to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(timeout_ms) {
        if get_box_running_pid_count(cfg, box_name) == 0 {
            return true;
        }
        thread::sleep(Duration::from_millis(200));
    }
    get_box_running_pid_count(cfg, box_name) == 0
}

pub fn reload_sandboxie(cfg: &AppConfig) {
    let start_exe = cfg.start_exe();
    if start_exe.exists() {
        let _ = Command::new(&start_exe)
            .arg("/reload")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
}

fn read_account_from_user_root(user_root: &Path) -> Option<String> {
    let app_storage = user_root.join(r"AppData\Roaming\Antigravity\app_storage.json");
    let raw = fs::read_to_string(&app_storage).ok()?;
    let v = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')).ok()?;
    let u = v
        .get("agy.onboarding.lastLoginUsername")
        .and_then(|x| x.as_str())?
        .trim();
    if u.is_empty() {
        None
    } else {
        Some(u.to_string())
    }
}

fn find_latest_quarantine_dir(box_dir: &Path) -> Option<PathBuf> {
    let qroot = box_dir.join("_agbm_quarantine");
    if !qroot.is_dir() {
        return None;
    }
    let mut dirs: Vec<PathBuf> = fs::read_dir(&qroot)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.pop()
}

/// Reads managed & unmanaged sandboxes, host account, duplicate account warnings (B9),
/// shadow status, rule status, and live PID counts.
pub fn get_sandbox_snapshot(cfg: &AppConfig) -> SandboxSnapshot {
    let ini_path = cfg.ini_path();
    let host_account = if !cfg.user_home.trim().is_empty() {
        read_account_from_user_root(Path::new(&cfg.user_home))
    } else {
        None
    };

    let lines = match read_ini_lines_auto(&ini_path) {
        Ok(l) => l,
        Err(_) => {
            return SandboxSnapshot {
                host_account,
                managed: Vec::new(),
                unmanaged_names: Vec::new(),
            };
        }
    };

    let mut section_order: Vec<String> = Vec::new();
    let mut section_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut current: Option<String> = None;

    for raw in &lines {
        let t = raw.trim();
        if t.starts_with('[') && t.ends_with(']') && t.len() >= 3 {
            let sec = t[1..t.len() - 1].to_string();
            if !section_map.contains_key(&sec) {
                section_order.push(sec.clone());
                section_map.insert(sec.clone(), Vec::new());
            }
            current = Some(sec);
        } else if let Some(ref sec) = current {
            if let Some(vec) = section_map.get_mut(sec) {
                vec.push(t.to_string());
            }
        }
    }

    let req_open = required_open_paths(cfg);
    let req_write = required_write_paths(cfg);
    let req_read = required_read_paths(cfg);
    let req_closed = required_closed_paths(cfg);
    let conflict_keys = conflicting_rule_keys(&req_open, &req_write);
    let shadow_checks = shadow_check_rel_paths();

    let mut managed = Vec::new();
    let mut unmanaged_names = Vec::new();

    for name in section_order {
        if is_system_section(&name) {
            continue;
        }
        // If managed_boxes is Some, enforce allowlist strictly; if None (not yet migrated), treat as managed for display
        let is_managed = match &cfg.managed_boxes {
            Some(_) => cfg.is_box_managed(&name),
            None => true,
        };
        if !is_managed {
            unmanaged_names.push(name);
            continue;
        }

        let box_lines = section_map.get(&name).cloned().unwrap_or_default();
        let mut color = "#00cc66".to_string();
        let mut norm_set: HashSet<String> = HashSet::new();
        let mut trailing_slash_count = 0usize;

        for bl in &box_lines {
            if let Some(rest) = bl.strip_prefix("BorderColor=") {
                if rest.len() >= 7 && is_valid_hex_color(&rest[..7]) {
                    color = rest[..7].to_string();
                }
            }
            if let Some(rest) = bl.strip_prefix("OpenFilePath=") {
                if rest.ends_with('\\') {
                    trailing_slash_count += 1;
                }
            }
            norm_set.insert(normalize_rule_key(bl));
        }

        let mut missing_count = 0usize;
        for p in &req_open {
            if !norm_set.contains(&normalize_rule_key(&format!("OpenFilePath={p}"))) {
                missing_count += 1;
            }
        }
        for p in &req_write {
            if !norm_set.contains(&normalize_rule_key(&format!("WriteFilePath={p}"))) {
                missing_count += 1;
            }
        }
        for p in &req_read {
            if !norm_set.contains(&normalize_rule_key(&format!("ReadFilePath={p}"))) {
                missing_count += 1;
            }
        }
        for p in &req_closed {
            if !norm_set.contains(&normalize_rule_key(&format!("ClosedFilePath={p}"))) {
                missing_count += 1;
            }
        }
        if !norm_set.contains("breakoutprocess=chrome.exe") {
            missing_count += 1;
        }
        if !norm_set.contains("lingerprocess=node.exe") {
            missing_count += 1;
        }

        let mut stale_removed_count = 0usize;
        for rp in &cfg.removed_project_dirs {
            if !rp.trim().is_empty()
                && norm_set.contains(&normalize_rule_key(&format!("OpenFilePath={rp}")))
            {
                stale_removed_count += 1;
            }
        }
        for ck in &conflict_keys {
            if norm_set.contains(ck) {
                stale_removed_count += 1;
            }
        }

        let box_data_dir = resolve_box_data_dir(cfg, &lines, &name);
        let box_user = box_data_dir.join(r"user\current");

        let mut shadow_count = 0usize;
        if box_user.exists() {
            for rel in shadow_checks {
                if box_user.join(rel).exists() {
                    shadow_count += 1;
                }
            }
        }

        let running_state = get_box_running_state(cfg, &name);
        let account = read_account_from_user_root(&box_user)
            .unwrap_or_else(|| "未登录 / 待首次登录".to_string());
        let quarantine_dir = find_latest_quarantine_dir(&box_data_dir);
        let chrome_profile = cfg.get_box_chrome_profile(&name).map(|s| s.to_string());

        managed.push(SandboxInfo {
            name,
            border_color: color,
            account,
            account_warning: None,
            running_pids: running_state.total_pids,
            agent_running: running_state.agent_running,
            agent_visible: running_state.agent_visible,
            ide_running: running_state.ide_running,
            ide_visible: running_state.ide_visible,
            shadow_count,
            missing_count,
            trailing_slash_count,
            stale_removed_count,
            quarantine_dir,
            chrome_profile,
        });
    }

    // B9: Detect duplicate accounts across managed sandboxes and against host
    let mut account_counts: HashMap<String, usize> = HashMap::new();
    for info in &managed {
        if info.account != "未登录 / 待首次登录" {
            *account_counts
                .entry(info.account.to_ascii_lowercase())
                .or_insert(0) += 1;
        }
    }
    let host_lower = host_account.as_ref().map(|a| a.to_ascii_lowercase());
    for info in &mut managed {
        if info.account == "未登录 / 待首次登录" {
            continue;
        }
        let acc_lower = info.account.to_ascii_lowercase();
        if host_lower.as_deref() == Some(acc_lower.as_str()) {
            info.account_warning = Some("与宿主机重复 / 未独立登录".to_string());
        } else if account_counts.get(&acc_lower).copied().unwrap_or(0) > 1 {
            info.account_warning = Some("与其他沙盒账号重复".to_string());
        }
    }

    SandboxSnapshot {
        host_account,
        managed,
        unmanaged_names,
    }
}

fn ensure_box_in_grouping(lines: &mut [String], old_name: Option<&str>, new_name: &str) {
    for line in lines.iter_mut() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("BoxGrouping=") {
            let prefix = if rest.starts_with(':') { ":" } else { "" };
            let mut parts: Vec<String> = Vec::new();
            let mut replaced = false;
            for item in rest.trim_start_matches(':').split(',') {
                if item.is_empty() {
                    continue;
                }
                if let Some(old) = old_name {
                    if item.eq_ignore_ascii_case(old) {
                        parts.push(new_name.to_string());
                        replaced = true;
                        continue;
                    }
                }
                if item.eq_ignore_ascii_case(new_name) {
                    replaced = true;
                }
                parts.push(item.to_string());
            }
            if !replaced {
                parts.push(new_name.to_string());
            }
            *line = format!("BoxGrouping={prefix}{}", parts.join(","));
            break;
        }
    }
}

fn remove_box_from_grouping(lines: &mut [String], target: &str) {
    for line in lines.iter_mut() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("BoxGrouping=") {
            let prefix = if rest.starts_with(':') { ":" } else { "" };
            let parts: Vec<&str> = rest
                .trim_start_matches(':')
                .split(',')
                .filter(|item| !item.is_empty() && !item.eq_ignore_ascii_case(target))
                .collect();
            *line = format!("BoxGrouping={prefix}{}", parts.join(","));
            break;
        }
    }
}

fn is_transient_runtime_file(path: &Path) -> bool {
    let lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    lower.ends_with("-shm")
        || lower.ends_with("-wal")
        || lower.ends_with("-journal")
        || lower.ends_with(".lock")
}

/// A2: Non-destructive backfill from quarantined path into host.
/// NEVER overwrites existing host files! Existing host conflicts are left in quarantine and reported.
fn backfill_missing_only_from_quarantine(
    box_name: &str,
    quarantine_root: &Path,
    q_path: &Path,
    host_root: &Path,
    rescued_files: &mut usize,
    conflicts: &mut Vec<QuarantineConflict>,
) {
    let mut stack = vec![q_path.to_path_buf()];
    while let Some(curr) = stack.pop() {
        if curr.is_dir() {
            if let Ok(entries) = fs::read_dir(&curr) {
                for entry in entries.flatten() {
                    stack.push(entry.path());
                }
            }
        } else if curr.is_file() {
            if is_transient_runtime_file(&curr) {
                continue;
            }
            let Ok(rel) = curr.strip_prefix(quarantine_root) else {
                continue;
            };
            let host_dst = host_root.join(rel);
            if host_dst.exists() {
                conflicts.push(QuarantineConflict {
                    box_name: box_name.to_string(),
                    rel_path: rel.to_string_lossy().into_owned(),
                    quarantine_root: quarantine_root.to_path_buf(),
                });
            } else {
                if let Some(parent) = host_dst.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if fs::copy(&curr, &host_dst).is_ok() {
                    *rescued_files += 1;
                }
            }
        }
    }
}

fn quarantine_and_rescue_shadows(
    cfg: &AppConfig,
    lines: &[String],
    managed_names: &[String],
    terminate_if_needed: bool,
) -> (Vec<String>, usize, Vec<QuarantineConflict>) {
    let shadow_all = shadow_check_rel_paths();
    let mut locked_boxes: Vec<String> = Vec::new();
    let mut rescued_files = 0usize;
    let mut conflicts: Vec<QuarantineConflict> = Vec::new();
    let host_root = Path::new(&cfg.user_home);

    for box_name in managed_names {
        let box_data_dir = resolve_box_data_dir(cfg, lines, box_name);
        let box_user = box_data_dir.join(r"user\current");
        if !box_user.exists() {
            continue;
        }
        let has_any_shadow = shadow_all.iter().any(|rel| box_user.join(rel).exists());
        if !has_any_shadow {
            continue;
        }

        if terminate_if_needed && get_box_running_pid_count(cfg, box_name) > 0 {
            stop_box_and_wait(cfg, box_name, 3500);
        }

        // Never move shadows while the sandbox is still running
        if get_box_running_pid_count(cfg, box_name) > 0 {
            locked_boxes.push(box_name.clone());
            continue;
        }

        let ts = winapi::local_timestamp_compact();
        let q_parent = box_data_dir.join("_agbm_quarantine");
        let mut q_root = q_parent.join(&ts);
        let mut seq = 1usize;
        while q_root.exists() {
            q_root = q_parent.join(format!("{ts}-{seq}"));
            seq += 1;
        }

        let mut still_locked = false;
        let mut moved_any = false;

        for rel in shadow_all {
            let sb_path = box_user.join(rel);
            if !sb_path.exists() {
                continue;
            }
            let q_dst = q_root.join(rel);
            if let Some(parent) = q_dst.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if fs::rename(&sb_path, &q_dst).is_ok() {
                moved_any = true;
                backfill_missing_only_from_quarantine(
                    box_name,
                    &q_root,
                    &q_dst,
                    host_root,
                    &mut rescued_files,
                    &mut conflicts,
                );
            } else {
                still_locked = true;
            }
        }

        if !moved_any && q_root.exists() {
            let _ = fs::remove_dir_all(&q_root);
        }
        if still_locked {
            locked_boxes.push(box_name.clone());
        }
    }

    (locked_boxes, rescued_files, conflicts)
}

/// Pure in-memory INI rule sync applied ONLY to `managed_names` (A3).
/// Unmanaged sandbox sections are left byte-for-byte untouched.
fn apply_sync_rules_in_memory(
    lines: &mut Vec<String>,
    cfg: &AppConfig,
    managed_names: &[String],
) {
    // 1. Ensure UseElectronWorkaround=y in [GlobalSettings]
    if let Some((g_start, g_end)) = find_section_bounds(lines, "GlobalSettings") {
        let has_electron = lines[g_start + 1..g_end]
            .iter()
            .any(|l| l.trim().eq_ignore_ascii_case("UseElectronWorkaround=y"));
        if !has_electron {
            lines.insert(g_start + 1, "UseElectronWorkaround=y".to_string());
        }
    }

    // 1b. Suppress harmless SBIE2205 / SBIE2189 popups in [UserSettings_*]
    if let Some(u_start) = lines.iter().position(|l| {
        let t = l.trim().to_ascii_lowercase();
        t.starts_with("[usersettings_") && t.ends_with(']')
    }) {
        let mut u_end = lines.len();
        for (i, line) in lines.iter().enumerate().skip(u_start + 1) {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') && t.len() >= 3 {
                u_end = i;
                break;
            }
        }
        let has_2205 = lines[u_start + 1..u_end]
            .iter()
            .any(|l| l.trim().starts_with("SbieCtrl_HideMessage=2205"));
        let has_2189 = lines[u_start + 1..u_end]
            .iter()
            .any(|l| l.trim().starts_with("SbieCtrl_HideMessage=2189"));
        if !has_2205 {
            lines.insert(u_start + 1, "SbieCtrl_HideMessage=2205".to_string());
        }
        if !has_2189 {
            lines.insert(u_start + 1, "SbieCtrl_HideMessage=2189".to_string());
        }
    }

    let req_open = required_open_paths(cfg);
    let req_write = required_write_paths(cfg);
    let conflict_keys = conflicting_rule_keys(&req_open, &req_write);

    let mut req_entries: Vec<String> = vec![
        "UseFileDeleteV2=y".to_string(),
        "UseRegDeleteV2=y".to_string(),
        "AutoRecover=y".to_string(),
        "BoxNameTitle=y".to_string(),
        "OpenWPADEndpoint=y".to_string(),
    ];
    for p in &req_open {
        req_entries.push(format!("OpenFilePath={p}"));
    }
    for p in &req_write {
        req_entries.push(format!("WriteFilePath={p}"));
    }
    for p in required_read_paths(cfg) {
        req_entries.push(format!("ReadFilePath={p}"));
    }
    for p in required_closed_paths(cfg) {
        req_entries.push(format!("ClosedFilePath={p}"));
    }
    req_entries.push("BreakoutProcess=chrome.exe".to_string());
    // Auto-reap orphan theme daemon node.exe once both Agent and IDE exit the sandbox
    req_entries.push("LingerProcess=node.exe".to_string());

    let bad_keys: HashSet<&str> = [
        "fakeadminrights=y",
        "dropadminrights=y",
        "autodelete=y",
        "autodeletesnapshottarget=current",
        "customcolor=y",
    ]
    .into_iter()
    .collect();

    let removed_keys: HashSet<String> = cfg
        .removed_project_dirs
        .iter()
        .filter(|s| !s.trim().is_empty())
        .map(|s| normalize_rule_key(&format!("OpenFilePath={s}")))
        .collect();

    for box_name in managed_names {
        let Some((start_idx, mut end_idx)) = find_section_bounds(lines, box_name) else {
            continue;
        };

        let mut seen_in_box: HashSet<String> = HashSet::new();
        let mut i = end_idx;
        while i > start_idx + 1 {
            i -= 1;
            let mut raw = lines[i].trim().to_string();

            if let Some(rest) = raw.strip_prefix("BorderColor=") {
                if rest.len() > 11
                    && is_valid_hex_color(&rest[..7])
                    && rest[7..].starts_with(",ttl,")
                {
                    let fixed = format!("BorderColor={},ttl", &rest[..7]);
                    lines[i] = fixed.clone();
                    raw = fixed;
                }
            } else if let Some(rest) = raw.strip_prefix("OpenFilePath=") {
                let stripped = rest.trim_end_matches('\\');
                if stripped.len() < rest.len() {
                    let fixed = format!("OpenFilePath={stripped}");
                    lines[i] = fixed.clone();
                    raw = fixed;
                }
            }

            let nk = normalize_rule_key(&raw);
            if bad_keys.contains(nk.as_str())
                || removed_keys.contains(&nk)
                || conflict_keys.contains(&nk)
            {
                lines.remove(i);
                end_idx -= 1;
            } else if !raw.is_empty() && seen_in_box.contains(&nk) {
                lines.remove(i);
                end_idx -= 1;
            } else if !raw.is_empty() {
                seen_in_box.insert(nk);
            }
        }

        let mut insert_at = end_idx;
        while insert_at > start_idx + 1 && lines[insert_at - 1].trim().is_empty() {
            insert_at -= 1;
        }

        for entry in &req_entries {
            let ek = normalize_rule_key(entry);
            if !seen_in_box.contains(&ek) {
                lines.insert(insert_at, entry.clone());
                insert_at += 1;
                seen_in_box.insert(ek);
            }
        }
    }
}

pub fn sync_all_sandboxes(
    cfg: &mut AppConfig,
    cfg_path: &Path,
    new_box_name: Option<&str>,
    new_box_color: &str,
    terminate_if_needed: bool,
) -> Result<SyncResult, String> {
    let ini_path = cfg.ini_path();
    if !ini_path.exists() {
        return Err(format!("找不到 Sandboxie.ini: {}", ini_path.display()));
    }

    let mut lines = read_ini_lines_auto(&ini_path)?;
    ensure_managed_boxes_migrated(cfg, cfg_path, &lines);

    // Single timestamped backup before any write (A4)
    let backup_path = backup_ini_timestamped(&ini_path)?;

    // Optionally append a new sandbox section & register it in managed_boxes
    if let Some(new_name) = new_box_name {
        let new_name = new_name.trim();
        if !new_name.is_empty() {
            if find_section_bounds(&lines, new_name).is_none() {
                if lines.last().map(|l| !l.trim().is_empty()).unwrap_or(false) {
                    lines.push(String::new());
                }
                let color = if is_valid_hex_color(new_box_color) {
                    new_box_color
                } else {
                    "#00cc66"
                };
                let template = [
                    format!("[{new_name}]"),
                    "Enabled=y".to_string(),
                    "BlockNetworkFiles=y".to_string(),
                    "RecoverFolder=%Desktop%".to_string(),
                    "RecoverFolder=%Personal%".to_string(),
                    "RecoverFolder=%{374DE290-123F-4565-9164-39C4925E467B}%".to_string(),
                    format!("BorderColor={color},ttl"),
                    "Template=AutoRecoverIgnore".to_string(),
                    "Template=LingerPrograms".to_string(),
                    "Template=BlockPorts".to_string(),
                    "Template=qWave".to_string(),
                    "Template=FileCopy".to_string(),
                    "Template=SkipHook".to_string(),
                    "Template=OpenBluetooth".to_string(),
                    "ConfigLevel=10".to_string(),
                    String::new(),
                ];
                lines.extend(template);
                ensure_box_in_grouping(&mut lines, None, new_name);
            }
            cfg.add_managed_box(new_name);
        }
    }

    // Collect ONLY managed non-system boxes that exist in ini (A3)
    let managed_names: Vec<String> = collect_all_non_system_sections(&lines)
        .into_iter()
        .filter(|sec| cfg.is_box_managed(sec))
        .collect();

    apply_sync_rules_in_memory(&mut lines, cfg, &managed_names);
    write_ini_lines_atomic(&ini_path, &lines)?;

    if !cfg.removed_project_dirs.is_empty() || new_box_name.is_some() {
        cfg.removed_project_dirs.clear();
        if cfg.load_error.is_none() {
            let _ = cfg.save(cfg_path);
        }
    }

    let (locked_boxes, rescued_files, quarantined_conflicts) =
        quarantine_and_rescue_shadows(cfg, &lines, &managed_names, terminate_if_needed);

    reload_sandboxie(cfg);

    Ok(SyncResult {
        box_count: managed_names.len(),
        backup_path: Some(backup_path),
        locked_boxes,
        rescued_files,
        quarantined_conflicts,
    })
}

/// A4 + B5: Single backup, single in-memory pass, safe directory rename with rollback on write failure,
/// and support for case-only renames.
pub fn update_existing_sandbox(
    cfg: &mut AppConfig,
    cfg_path: &Path,
    target_box: &str,
    renamed_box: &str,
    new_color: &str,
) -> Result<SyncResult, String> {
    let ini_path = cfg.ini_path();
    if !ini_path.exists() {
        return Err(format!("找不到 Sandboxie.ini: {}", ini_path.display()));
    }

    let mut lines = read_ini_lines_auto(&ini_path)?;
    ensure_managed_boxes_migrated(cfg, cfg_path, &lines);

    let (start_idx, end_idx) = find_section_bounds(&lines, target_box)
        .ok_or_else(|| format!("未找到沙盒 [{target_box}]"))?;

    let renamed = renamed_box.trim();
    let case_only_rename =
        !renamed.is_empty() && renamed != target_box && renamed.eq_ignore_ascii_case(target_box);
    let full_rename = !renamed.is_empty() && !renamed.eq_ignore_ascii_case(target_box);
    let do_rename = full_rename || case_only_rename;

    if full_rename && find_section_bounds(&lines, renamed).is_some() {
        return Err(format!("目标名称 [{renamed}] 已存在，请换一个名称。"));
    }

    let old_dir = resolve_box_data_dir(cfg, &lines, target_box);
    let new_dir = resolve_box_data_dir(cfg, &lines, if do_rename { renamed } else { target_box });

    if full_rename && old_dir.exists() && new_dir.exists() {
        return Err(format!("沙盒数据目录已存在: {}", new_dir.display()));
    }

    // Prepare all in-memory edits first
    if do_rename {
        lines[start_idx] = format!("[{renamed}]");
        ensure_box_in_grouping(&mut lines, Some(target_box), renamed);
    }

    if is_valid_hex_color(new_color) {
        let mut updated = false;
        for line in &mut lines[start_idx + 1..end_idx] {
            if line.trim().starts_with("BorderColor=") {
                *line = format!("BorderColor={new_color},ttl");
                updated = true;
                break;
            }
        }
        if !updated {
            lines.insert(start_idx + 1, format!("BorderColor={new_color},ttl"));
        }
    }

    // Build managed list reflecting the rename
    let final_box_name = if do_rename { renamed } else { target_box };
    let mut cfg_updated = cfg.clone();
    if do_rename {
        cfg_updated.rename_managed_box(target_box, final_box_name);
    } else {
        cfg_updated.add_managed_box(final_box_name);
    }

    let managed_names: Vec<String> = collect_all_non_system_sections(&lines)
        .into_iter()
        .filter(|sec| cfg_updated.is_box_managed(sec))
        .collect();

    apply_sync_rules_in_memory(&mut lines, &cfg_updated, &managed_names);

    // Single backup before touching filesystem or INI (A4)
    let backup_path = backup_ini_timestamped(&ini_path)?;

    // Perform directory rename only after verifying sandbox processes are fully stopped (B5)
    let mut dir_was_renamed = false;
    if do_rename && old_dir.exists() && old_dir != new_dir {
        if !stop_box_and_wait(cfg, target_box, 3500) {
            return Err(format!(
                "沙盒 [{target_box}] 仍有进程在运行，无法安全重命名。请先关闭该沙盒窗口后重试。"
            ));
        }
        fs::rename(&old_dir, &new_dir).map_err(|e| {
            format!("重命名沙盒目录失败 (请确认该沙盒进程已完全退出): {e}")
        })?;
        dir_was_renamed = true;
    }

    // Atomically write INI; rollback directory rename if INI write fails (B5)
    if let Err(write_err) = write_ini_lines_atomic(&ini_path, &lines) {
        if dir_was_renamed {
            let _ = fs::rename(&new_dir, &old_dir);
        }
        return Err(write_err);
    }

    // Commit config state
    *cfg = cfg_updated;
    cfg.removed_project_dirs.clear();
    if cfg.load_error.is_none() {
        let _ = cfg.save(cfg_path);
    }

    let (locked_boxes, rescued_files, quarantined_conflicts) =
        quarantine_and_rescue_shadows(cfg, &lines, &managed_names, false);

    reload_sandboxie(cfg);

    Ok(SyncResult {
        box_count: managed_names.len(),
        backup_path: Some(backup_path),
        locked_boxes,
        rescued_files,
        quarantined_conflicts,
    })
}

pub fn remove_existing_sandbox(
    cfg: &mut AppConfig,
    cfg_path: &Path,
    target_box: &str,
    also_delete_files: bool,
) -> Result<(), String> {
    let ini_path = cfg.ini_path();
    if !ini_path.exists() {
        return Err(format!("找不到 Sandboxie.ini: {}", ini_path.display()));
    }

    let mut lines = read_ini_lines_auto(&ini_path)?;
    let data_dir = resolve_box_data_dir(cfg, &lines, target_box);

    let _backup = backup_ini_timestamped(&ini_path)?;

    if !stop_box_and_wait(cfg, target_box, 3500) && also_delete_files {
        return Err(format!(
            "沙盒 [{target_box}] 仍有进程在运行，无法删除并清空数据，请先关闭该沙盒窗口。"
        ));
    }

    if let Some((start_idx, end_idx)) = find_section_bounds(&lines, target_box) {
        lines.drain(start_idx..end_idx);
    }
    remove_box_from_grouping(&mut lines, target_box);

    write_ini_lines_atomic(&ini_path, &lines)?;
    reload_sandboxie(cfg);

    cfg.remove_managed_box(target_box);
    if cfg.load_error.is_none() {
        let _ = cfg.save(cfg_path);
    }

    if also_delete_files && data_dir.exists() {
        fs::remove_dir_all(&data_dir).map_err(|e| {
            format!(
                "配置已删除，但数据目录仍有文件被占用未能完全删除 ({}): {e}",
                data_dir.display()
            )
        })?;
    }
    Ok(())
}

pub fn chrome_profile_target_progids(extra_progids: &[String]) -> Vec<String> {
    let mut progids: Vec<String> = vec![
        "http".to_string(),
        "https".to_string(),
        "ChromeHTML".to_string(),
    ];
    for p in extra_progids {
        let t = p.trim();
        if !t.is_empty() && !progids.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            progids.push(t.to_string());
        }
    }
    progids
}

pub fn chrome_profile_command_value(chrome_exe: &str, profile_dir: Option<&str>) -> String {
    match profile_dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(prof) => format!("\"{chrome_exe}\" --profile-directory=\"{prof}\" -- \"%1\""),
        None => format!("\"{chrome_exe}\" -- \"%1\""),
    }
}

/// Runs INSIDE the target sandbox (`AntigravityBoxManager.exe --action apply-chrome-profile-in-box ...`).
/// Uses native Win32 Registry API (`HKEY_CLASSES_ROOT`) with ZERO `reg.exe` / temp `.reg` files.
/// Refuses to run outside a sandbox so the host registry can never be modified by accident.
pub fn apply_chrome_profile_in_current_process(
    chrome_exe: &str,
    profile_dir: Option<&str>,
    progids: &[String],
) -> Result<(), String> {
    if !winapi::is_in_sandbox() {
        return Err("安全保护：apply-chrome-profile-in-box 仅允许在沙盒内部进程执行，已拒绝写入宿主机注册表。".to_string());
    }
    let chrome = chrome_exe.trim();
    if chrome.is_empty() {
        return Err("Chrome 路径为空".to_string());
    }
    let cmd_val = chrome_profile_command_value(chrome, profile_dir);
    let targets = chrome_profile_target_progids(progids);
    for pid in targets {
        let subkey = format!(r"{pid}\shell\open\command");
        winapi::set_hkcr_default_str(&subkey, &cmd_val)?;
    }
    Ok(())
}

/// Spawns our own native GUI executable inside `box_name` to write HKCR URL overrides directly via Win32 API.
/// Only passes space-free arguments (`--box <name> --progids <csv>`); the in-box helper reads the exact
/// `chromeExe` and `boxChromeProfiles[box_name]` from `config.json`, completely avoiding `Start.exe`
/// space/quote mangling on paths like `C:\Program Files\...` or `Profile 16`.
pub fn spawn_in_box_chrome_profile_apply(
    cfg: &AppConfig,
    box_name: &str,
) -> Result<Vec<String>, String> {
    let start_exe = cfg.start_exe();
    if !start_exe.exists() {
        return Err(format!("找不到 Start.exe: {}", start_exe.display()));
    }
    let chrome = cfg.chrome_exe.trim();
    if chrome.is_empty() || !Path::new(chrome).exists() {
        return Err(format!("找不到 Chrome 可执行文件: {chrome}"));
    }
    let self_exe = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;
    let targets = chrome_profile_target_progids(&winapi::detect_url_progids());

    let args = vec![
        format!("/box:{box_name}"),
        self_exe.to_string_lossy().into_owned(),
        "--action".to_string(),
        "apply-chrome-profile-in-box".to_string(),
        "--box".to_string(),
        box_name.to_string(),
        "--progids".to_string(),
        targets.join(","),
    ];

    Command::new(&start_exe)
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("在沙盒 [{box_name}] 内拉起原生绑定写入器失败: {e}"))?;

    Ok(targets)
}

/// C1 (Option 2): Hot-apply via native Win32 helper if sandbox is currently running;
/// if sandbox is idle, do NOT cold-start it (eliminates cold-box `SBIE2308` completely) —
/// the saved binding in `config.json` is automatically self-applied whenever `launch_in_box` starts it.
pub fn apply_box_chrome_profile_smart(
    cfg: &AppConfig,
    box_name: &str,
    profile_dir: Option<&str>,
) -> Result<String, String> {
    let chrome = cfg.chrome_exe.trim();
    if chrome.is_empty() || !Path::new(chrome).exists() {
        return Err(format!("找不到 Chrome 可执行文件: {chrome}"));
    }

    let prof_clean = profile_dir.map(str::trim).filter(|s| !s.is_empty());
    let is_running = get_box_running_pid_count(cfg, box_name) > 0;

    if is_running {
        let targets = spawn_in_box_chrome_profile_apply(cfg, box_name)?;
        let targets_str = targets.join(", ");
        match prof_clean {
            Some(prof) => Ok(format!(
                "已保存并在运行中的沙盒 [{box_name}] 即时应用 Chrome Profile [{prof}]（原生 Win32 覆盖 {targets_str}，不影响宿主机）。"
            )),
            None => Ok(format!(
                "已清除绑定并在运行中的沙盒 [{box_name}] 即时恢复默认 Chrome（覆盖 {targets_str}）。"
            )),
        }
    } else {
        match prof_clean {
            Some(prof) => Ok(format!(
                "已保存沙盒 [{box_name}] → Chrome Profile [{prof}]。该沙盒当前未运行，将在下次「启动 Agent / IDE」时自动生效（不冷启空沙盒，零弹窗）。"
            )),
            None => Ok(format!(
                "已清除沙盒 [{box_name}] 的 Chrome Profile 绑定配置；下次启动时将使用默认 Chrome。"
            )),
        }
    }
}

/// C1: Trigger a test URL open from inside an already-running sandbox to verify Chrome Profile breakout.
pub fn test_box_chrome_breakout(cfg: &AppConfig, box_name: &str, url: &str) -> Result<(), String> {
    let start_exe = cfg.start_exe();
    if !start_exe.exists() {
        return Err(format!("找不到 Start.exe: {}", start_exe.display()));
    }
    if get_box_running_pid_count(cfg, box_name) == 0 {
        return Err(format!(
            "沙盒 [{box_name}] 当前未运行。请先在首页启动该沙盒（启动时会自动应用 Chrome Profile 绑定），再点击测试。"
        ));
    }
    Command::new(&start_exe)
        .args([
            format!("/box:{box_name}"),
            "cmd.exe".to_string(),
            "/c".to_string(),
            "start".to_string(),
            "".to_string(),
            url.to_string(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("触发沙盒内测试链接失败: {e}"))?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    Agent,
    Ide,
    Both,
}

pub fn launch_in_box(cfg: &AppConfig, box_name: &str, mode: LaunchMode) -> Result<(), String> {
    let start_exe = cfg.start_exe();
    if !start_exe.exists() {
        return Err(format!("找不到 Start.exe: {}", start_exe.display()));
    }

    // Backend duplicate-launch guard (protects against rapid double clicks between UI polls)
    let running = get_box_running_state(cfg, box_name);
    match mode {
        LaunchMode::Agent if running.agent_running => {
            return Err(format!(
                "沙盒 [{box_name}] 中已在运行 Antigravity Agent，无需重复启动。"
            ));
        }
        LaunchMode::Ide if running.ide_running => {
            return Err(format!(
                "沙盒 [{box_name}] 中已在运行 Antigravity IDE，无需重复启动。"
            ));
        }
        LaunchMode::Both if running.agent_running && running.ide_running => {
            return Err(format!(
                "沙盒 [{box_name}] 中 Agent 与 IDE 均已在运行，无需重复启动。"
            ));
        }
        LaunchMode::Both if running.agent_running => {
            return Err(format!(
                "沙盒 [{box_name}] 中 Agent 已在运行，请单独点击「启动 Antigravity IDE」。"
            ));
        }
        LaunchMode::Both if running.ide_running => {
            return Err(format!(
                "沙盒 [{box_name}] 中 IDE 已在运行，请单独点击「启动 Agent (桌面端)」。"
            ));
        }
        _ => {}
    }

    let agent_exe = cfg.resolve_agent_exe();
    let ide_exe = PathBuf::from(&cfg.ide_exe);

    if matches!(mode, LaunchMode::Agent | LaunchMode::Both) {
        if !agent_exe.exists() {
            return Err(format!("找不到 Antigravity Agent: {}", agent_exe.display()));
        }
        let mut agent_args = vec![
            format!("/box:{box_name}"),
            agent_exe.to_string_lossy().into_owned(),
            "--no-sandbox".to_string(),
        ];
        if cfg.enable_cdp_theme_daemon {
            agent_args.push("--remote-debugging-port=0".to_string());
        }
        Command::new(&start_exe)
            .args(&agent_args)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动 Agent 失败: {e}"))?;

        if cfg.enable_cdp_theme_daemon {
            let theme_vbs = Path::new(&cfg.user_home)
                .join(r".gemini\antigravity\theme-patch\AntigravityThemeDaemon.vbs");
            if theme_vbs.exists() {
                let _ = Command::new(&start_exe)
                    .args([
                        format!("/box:{box_name}"),
                        "wscript.exe".to_string(),
                        theme_vbs.to_string_lossy().into_owned(),
                    ])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn();
            }
        }
    }

    if matches!(mode, LaunchMode::Ide | LaunchMode::Both) {
        if !ide_exe.exists() {
            return Err(format!("找不到 Antigravity IDE: {}", ide_exe.display()));
        }
        Command::new(&start_exe)
            .args([
                format!("/box:{box_name}"),
                ide_exe.to_string_lossy().into_owned(),
                "--no-sandbox".to_string(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动 IDE 失败: {e}"))?;
    }

    // C1 auto-apply & self-heal: ensure this box's Chrome Profile binding is applied inside its virtual RegHive
    if !cfg.chrome_exe.trim().is_empty()
        && Path::new(cfg.chrome_exe.trim()).exists()
        && cfg.get_box_chrome_profile(box_name).is_some()
    {
        let _ = spawn_in_box_chrome_profile_apply(cfg, box_name);
    }

    Ok(())
}

/// Brings a background/tray-hidden Agent or IDE window in `box_name` back to the foreground.
/// First tries Win32 `ShowWindow`/`SetForegroundWindow`; if the Electron BrowserWindow was closed
/// while the main process stayed alive in tray, triggers a single-instance wake via `Start.exe`.
pub fn wake_background_in_box(
    cfg: &AppConfig,
    box_name: &str,
    mode: LaunchMode,
) -> Result<String, String> {
    let running = get_box_running_state(cfg, box_name);
    let (is_running, pids, exe_path, label) = match mode {
        LaunchMode::Agent => (
            running.agent_running,
            running.agent_pids,
            cfg.resolve_agent_exe(),
            "Antigravity Agent",
        ),
        LaunchMode::Ide => (
            running.ide_running,
            running.ide_pids,
            PathBuf::from(&cfg.ide_exe),
            "Antigravity IDE",
        ),
        LaunchMode::Both => {
            return Err("不支持同时唤起，请单独选择 Agent 或 IDE。".to_string());
        }
    };

    if !is_running {
        return Ok(format!(
            "沙盒 [{box_name}] 中的 {label} 已退出，状态已刷新，现在可直接重新启动。"
        ));
    }

    if winapi::restore_and_focus_window_for_pids(&pids) {
        return Ok(format!("已将沙盒 [{box_name}] 的 {label} 窗口唤起至前台。"));
    }

    let start_exe = cfg.start_exe();
    if !start_exe.exists() || !exe_path.exists() {
        return Err(format!("无法唤起 {label}：找不到 Start.exe 或目标可执行文件。"));
    }

    Command::new(&start_exe)
        .args([
            format!("/box:{box_name}"),
            exe_path.to_string_lossy().into_owned(),
            "--no-sandbox".to_string(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("唤起后台 {label} 失败: {e}"))?;

    Ok(format!(
        "已向沙盒 [{box_name}] 的后台 {label} 发送唤起指令。"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ag_box_mgr_test_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_normalize_and_validators() {
        assert_eq!(
            normalize_rule_key(r"OpenFilePath=E:\Projects\"),
            r"openfilepath=e:\projects"
        );
        assert!(is_valid_box_name("maquisnoeleen"));
        assert!(is_valid_box_name("AG_PRO4"));
        assert!(!is_valid_box_name("a"));
        assert!(!is_valid_box_name("bad name"));
        assert!(is_valid_hex_color("#00cc66"));
        assert!(!is_valid_hex_color("00cc66"));
    }

    #[test]
    fn test_corrupt_config_protected_from_overwrite() {
        let tmp = make_temp_test_dir("corrupt_cfg");
        let cfg_file = tmp.join("config.json");
        fs::write(&cfg_file, "{ invalid json !!!").unwrap();

        let cfg = AppConfig::load(&cfg_file, None);
        assert!(cfg.load_error.is_some());

        // A corrupt backup must exist and original must not be overwritten by save()
        let backups: Vec<_> = fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.json.corrupt-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert!(cfg.save(&cfg_file).is_err());
        assert_eq!(fs::read_to_string(&cfg_file).unwrap(), "{ invalid json !!!");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_unmanaged_box_untouched_and_single_timestamped_backup() {
        let tmp = make_temp_test_dir("allowlist_backup");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&sb_root).unwrap();

        let unmanaged_block = "[BrowserThrowaway]\r\nEnabled=y\r\nAutoDelete=y\r\nBorderColor=#112233,ttl\r\n";
        let ini_content = format!(
            "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[UserSettings_1234]\r\nBoxGrouping=:DefaultBox,box1,BrowserThrowaway\r\n\r\n[DefaultBox]\r\nEnabled=y\r\n\r\n{unmanaged_block}\r\n[box1]\r\nEnabled=y\r\nBorderColor=#ff00ff,ttl,6,192,in,6\r\nFakeAdminRights=y\r\nOpenFilePath=E:\\Projects\\\r\nOpenFilePath=E:\\OldRemoved\\\r\n",
            sb_root.display()
        );
        fs::write(&ini, &ini_content).unwrap();

        let mut cfg = AppConfig {
            user_home: tmp.join("home").to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            ide_exe: String::new(),
            agent_candidates: vec![],
            project_dirs: vec![r"E:\Projects".to_string(), r"E:\中文项目".to_string()],
            removed_project_dirs: vec![r"E:\OldRemoved".to_string()],
            managed_boxes: Some(vec!["box1".to_string()]),
            conflict_dll_dirs: vec![],
            chrome_exe: String::new(),
            enable_cdp_theme_daemon: true,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            load_error: None,
        };

        // Sync + create box2
        let res = sync_all_sandboxes(&mut cfg, &cfg_file, Some("box2"), "#3399ff", false).unwrap();
        assert_eq!(res.box_count, 2);
        assert!(res.backup_path.as_ref().unwrap().exists());

        let lines = read_ini_lines_auto(&ini).unwrap();
        // A3: Unmanaged box section must remain untouched (AutoDelete=y preserved, no .gemini OpenFilePath added)
        let (u_start, u_end) = find_section_bounds(&lines, "BrowserThrowaway").unwrap();
        let u_slice = &lines[u_start..u_end];
        assert!(u_slice.iter().any(|l| l == "AutoDelete=y"));
        assert!(!u_slice.iter().any(|l| l.contains(".gemini")));

        // A1 + cross-box resume fix: daemon & summary caches isolated, presence lock shared
        let (b1_start, b1_end) = find_section_bounds(&lines, "box1").unwrap();
        let b1_slice = &lines[b1_start..b1_end];
        assert!(b1_slice.iter().any(|l| l.ends_with(r"\.gemini\antigravity\daemon") && l.starts_with("WriteFilePath=")));
        assert!(b1_slice.iter().any(|l| l.ends_with(r"\.gemini\antigravity\conversation_summaries.db*") && l.starts_with("WriteFilePath=")));
        assert!(b1_slice.iter().any(|l| l.ends_with(r"\.gemini\antigravity\agyhub_summaries_proto.pb") && l.starts_with("WriteFilePath=")));
        assert!(b1_slice.iter().any(|l| l.ends_with(r"\.gemini\antigravity\presence") && l.starts_with("OpenFilePath=")));
        // B8: CLI conversations & presence shared, CLI installation_id & summary caches isolated
        assert!(b1_slice.iter().any(|l| l.ends_with(r"\.gemini\antigravity-cli\conversations") && l.starts_with("OpenFilePath=")));
        assert!(b1_slice.iter().any(|l| l.ends_with(r"\.gemini\antigravity-cli\presence") && l.starts_with("OpenFilePath=")));
        assert!(b1_slice.iter().any(|l| l.ends_with(r"\.gemini\antigravity-cli\installation_id") && l.starts_with("WriteFilePath=")));
        assert!(b1_slice.iter().any(|l| l.ends_with(r"\.gemini\antigravity-cli\conversation_summaries.db*") && l.starts_with("WriteFilePath=")));
        assert!(b1_slice.iter().any(|l| l.ends_with(r"\.gemini\antigravity-cli\jetbox_summaries_proto.pb") && l.starts_with("WriteFilePath=")));
        assert!(b1_slice.iter().any(|l| l == r"OpenFilePath=E:\中文项目"));
        assert!(b1_slice.iter().any(|l| l == "LingerProcess=node.exe"));
        assert!(!u_slice.iter().any(|l| l == "LingerProcess=node.exe"));
        assert!(!b1_slice.iter().any(|l| l == "FakeAdminRights=y"));
        assert!(!b1_slice.iter().any(|l| l.contains("OldRemoved")));

        // A4 + B5: Rename box2 -> box2_new produces only 1 new backup (total 2 backups)
        let res_edit = update_existing_sandbox(&mut cfg, &cfg_file, "box2", "box2_new", "#ff9900").unwrap();
        assert!(res_edit.backup_path.is_some());
        let bak_count = fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.starts_with("Sandboxie.ini.") && n.ends_with(".bak")
            })
            .count();
        assert_eq!(bak_count, 2);

        let lines2 = read_ini_lines_auto(&ini).unwrap();
        assert!(lines2.iter().any(|l| l == "[box2_new]"));
        assert!(!lines2.iter().any(|l| l == "[box2]"));
        assert!(lines2.iter().any(|l| l == "BorderColor=#ff9900,ttl"));

        // Case-only rename box2_new -> Box2_New
        update_existing_sandbox(&mut cfg, &cfg_file, "box2_new", "Box2_New", "#ff9900").unwrap();
        let lines_case = read_ini_lines_auto(&ini).unwrap();
        assert!(lines_case.iter().any(|l| l == "[Box2_New]"));

        // Delete Box2_New
        remove_existing_sandbox(&mut cfg, &cfg_file, "Box2_New", false).unwrap();
        let lines3 = read_ini_lines_auto(&ini).unwrap();
        assert!(!lines3.iter().any(|l| l == "[Box2_New]"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_quarantine_shadow_never_overwrites_host() {
        let tmp = make_temp_test_dir("quarantine");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");

        // Host has existing config.json and project A
        let host_cfg_dir = host_home.join(r".gemini\config");
        let host_proj_dir = host_cfg_dir.join("projects");
        fs::create_dir_all(&host_proj_dir).unwrap();
        fs::write(host_cfg_dir.join("config.json"), "HOST_CONFIG_ORIGINAL").unwrap();
        fs::write(host_proj_dir.join("existing.json"), "HOST_EXISTING").unwrap();

        // Sandbox shadow has conflicting config.json (even newer!) + new project B + plugin file
        let sb_user = sb_root.join("box1").join(r"user\current");
        let sb_cfg_dir = sb_user.join(r".gemini\config");
        let sb_proj_dir = sb_cfg_dir.join("projects");
        let sb_plug_dir = sb_cfg_dir.join("plugins");
        fs::create_dir_all(&sb_proj_dir).unwrap();
        fs::create_dir_all(&sb_plug_dir).unwrap();
        fs::write(sb_cfg_dir.join("config.json"), "SANDBOX_CONFLICTING_CONFIG").unwrap();
        fs::write(sb_proj_dir.join("new_from_box.json"), "NEW_PROJECT_DATA").unwrap();
        fs::write(sb_plug_dir.join("my_plugin.txt"), "PLUGIN_DATA").unwrap();

        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        let mut cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            ide_exe: String::new(),
            agent_candidates: vec![],
            project_dirs: vec![],
            removed_project_dirs: vec![],
            managed_boxes: Some(vec!["box1".to_string()]),
            conflict_dll_dirs: vec![],
            chrome_exe: String::new(),
            enable_cdp_theme_daemon: false,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            load_error: None,
        };

        let res = sync_all_sandboxes(&mut cfg, &cfg_file, None, "#00cc66", false).unwrap();

        // Host original config.json MUST NOT be overwritten
        assert_eq!(
            fs::read_to_string(host_cfg_dir.join("config.json")).unwrap(),
            "HOST_CONFIG_ORIGINAL"
        );
        // Non-conflicting files (project + plugin) MUST be backfilled to host
        assert_eq!(
            fs::read_to_string(host_proj_dir.join("new_from_box.json")).unwrap(),
            "NEW_PROJECT_DATA"
        );
        assert_eq!(
            fs::read_to_string(host_cfg_dir.join("plugins").join("my_plugin.txt")).unwrap(),
            "PLUGIN_DATA"
        );
        // Conflict MUST be reported and preserved in quarantine
        assert_eq!(res.quarantined_conflicts.len(), 1);
        assert!(res.quarantined_conflicts[0].rel_path.ends_with("config.json"));
        let q_file = res.quarantined_conflicts[0]
            .quarantine_root
            .join(&res.quarantined_conflicts[0].rel_path);
        assert_eq!(
            fs::read_to_string(&q_file).unwrap(),
            "SANDBOX_CONFLICTING_CONFIG"
        );
        // Shadow location inside box user dir is now clean
        assert!(!sb_proj_dir.exists());
        assert!(!sb_plug_dir.exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_duplicate_account_detection_and_file_root_resolution() {
        let tmp = make_temp_test_dir("dup_acc");
        let ini = tmp.join("Sandboxie.ini");
        let host_home = tmp.join("home");
        let custom_sb_root = tmp.join("CustomRoot");

        fs::create_dir_all(host_home.join(r"AppData\Roaming\Antigravity")).unwrap();
        fs::write(
            host_home.join(r"AppData\Roaming\Antigravity\app_storage.json"),
            r#"{"agy.onboarding.lastLoginUsername": "host@gmail.com"}"#,
        )
        .unwrap();

        for (bx, acc) in [
            ("box1", "host@gmail.com"),
            ("box2", "dup@gmail.com"),
            ("box3", "dup@gmail.com"),
            ("box4", "unique@gmail.com"),
        ] {
            let dir = custom_sb_root
                .join(bx)
                .join(r"user\current\AppData\Roaming\Antigravity");
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("app_storage.json"),
                format!(r#"{{"agy.onboarding.lastLoginUsername": "{acc}"}}"#),
            )
            .unwrap();
        }

        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\n[box2]\r\nEnabled=y\r\n[box3]\r\nEnabled=y\r\n[box4]\r\nEnabled=y\r\n",
                custom_sb_root.display()
            ),
        )
        .unwrap();

        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            // Deliberately wrong fallback root to verify B4 FileRootPath resolution wins
            sandbox_root_dir: tmp.join("WrongFallback").to_string_lossy().into_owned(),
            ide_exe: String::new(),
            agent_candidates: vec![],
            project_dirs: vec![],
            removed_project_dirs: vec![],
            managed_boxes: Some(vec![
                "box1".into(),
                "box2".into(),
                "box3".into(),
                "box4".into(),
            ]),
            conflict_dll_dirs: vec![],
            chrome_exe: String::new(),
            enable_cdp_theme_daemon: true,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            load_error: None,
        };

        let snap = get_sandbox_snapshot(&cfg);
        assert_eq!(snap.host_account.as_deref(), Some("host@gmail.com"));
        assert!(snap.managed[0].account_warning.as_deref().unwrap().contains("宿主机"));
        assert!(snap.managed[1].account_warning.as_deref().unwrap().contains("其他沙盒"));
        assert!(snap.managed[2].account_warning.as_deref().unwrap().contains("其他沙盒"));
        assert!(snap.managed[3].account_warning.is_none());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_chrome_profile_helpers_and_idle_smart_apply() {
        let chrome = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let targets = chrome_profile_target_progids(&[
            "MSEdgeHTM".to_string(),
            "ChromeHTML".to_string(),
            "msedgehtm".to_string(),
        ]);
        assert_eq!(targets, vec!["http", "https", "ChromeHTML", "MSEdgeHTM"]);

        assert_eq!(
            chrome_profile_command_value(chrome, Some("Profile 16")),
            r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --profile-directory="Profile 16" -- "%1""#
        );
        assert_eq!(
            chrome_profile_command_value(chrome, None),
            r#""C:\Program Files\Google\Chrome\Application\chrome.exe" -- "%1""#
        );

        // Idle box should NOT fail or cold-start Start.exe; should defer cleanly to next launch
        let tmp = make_temp_test_dir("c1_idle");
        let fake_chrome = tmp.join("chrome.exe");
        fs::write(&fake_chrome, b"stub").unwrap();
        let cfg = AppConfig {
            user_home: tmp.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: tmp.to_string_lossy().into_owned(),
            ide_exe: String::new(),
            agent_candidates: vec![],
            project_dirs: vec![],
            removed_project_dirs: vec![],
            managed_boxes: Some(vec!["wwcc671".to_string()]),
            conflict_dll_dirs: vec![],
            chrome_exe: fake_chrome.to_string_lossy().into_owned(),
            enable_cdp_theme_daemon: true,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            load_error: None,
        };
        let msg = apply_box_chrome_profile_smart(&cfg, "wwcc671", Some("Default")).unwrap();
        assert!(msg.contains("下次「启动 Agent / IDE」时自动生效"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_parse_listpids_and_run_status_text() {
        assert_eq!(parse_listpids_output("0\r\n"), (0, vec![]));
        assert_eq!(
            parse_listpids_output("3\r\n10976\r\n13612\r\n33896\r\n"),
            (3, vec![10976, 13612, 33896])
        );
        assert_eq!(parse_listpids_output(""), (0, vec![]));

        let mut info = SandboxInfo {
            name: "box1".to_string(),
            border_color: "#00cc66".to_string(),
            account: "a@b.com".to_string(),
            account_warning: None,
            running_pids: 0,
            agent_running: false,
            agent_visible: false,
            ide_running: false,
            ide_visible: false,
            shadow_count: 0,
            missing_count: 0,
            trailing_slash_count: 0,
            stale_removed_count: 0,
            quarantine_dir: None,
            chrome_profile: None,
        };
        assert_eq!(info.run_status_text(), "未启动");
        info.running_pids = 12;
        info.agent_running = true;
        assert_eq!(info.run_status_text(), "运行中 (Agent后台 · 12)");
        info.agent_visible = true;
        assert_eq!(info.run_status_text(), "运行中 (Agent · 12)");
        info.ide_running = true;
        info.ide_visible = true;
        assert_eq!(info.run_status_text(), "运行中 (Agent+IDE · 12)");
        info.agent_running = false;
        info.agent_visible = false;
        assert_eq!(info.run_status_text(), "运行中 (IDE · 12)");
        info.ide_visible = false;
        assert_eq!(info.run_status_text(), "运行中 (IDE后台 · 12)");
    }

    #[test]
    fn test_migrate_summary_isolation_and_presence_sharing() {
        let tmp = make_temp_test_dir("migrate_summary_presence");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();

        let u = host_home.to_string_lossy().into_owned();
        // Legacy v1.1.0 INI where summaries were OpenFilePath and presence was WriteFilePath
        let legacy_ini = format!(
            "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nOpenFilePath={u}\\.gemini\\antigravity\\conversation_summaries.db*\r\nOpenFilePath={u}\\.gemini\\antigravity\\agyhub_summaries_proto.pb\r\nOpenFilePath={u}\\.gemini\\antigravity-cli\\conversation_summaries.db*\r\nOpenFilePath={u}\\.gemini\\antigravity-cli\\jetbox_summaries_proto.pb\r\nWriteFilePath={u}\\.gemini\\antigravity\\presence\r\nWriteFilePath={u}\\.gemini\\antigravity-cli\\presence\r\nWriteFilePath={u}\\.gemini\\antigravity\\daemon\r\n",
            sb_root.display()
        );
        fs::write(&ini, &legacy_ini).unwrap();

        // Populate sandbox with:
        // 1) old isolated presence/*.lock shadow (should be quarantined, NOT backfilled to host)
        // 2) sandbox-local conversation_summaries.db + agyhub_summaries_proto.pb (must remain untouched, NOT treated as shadow)
        let sb_ag = sb_root.join(r"box1\user\current\.gemini\antigravity");
        fs::create_dir_all(sb_ag.join("presence")).unwrap();
        fs::write(sb_ag.join(r"presence\dead-conv.lock"), b"").unwrap();
        fs::write(sb_ag.join("conversation_summaries.db"), b"BOX_LOCAL_DB").unwrap();
        fs::write(sb_ag.join("agyhub_summaries_proto.pb"), b"BOX_LOCAL_PB").unwrap();

        let mut cfg = AppConfig {
            user_home: u.clone(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            ide_exe: String::new(),
            agent_candidates: vec![],
            project_dirs: vec![],
            removed_project_dirs: vec![],
            managed_boxes: Some(vec!["box1".to_string()]),
            conflict_dll_dirs: vec![],
            chrome_exe: String::new(),
            enable_cdp_theme_daemon: true,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            load_error: None,
        };

        // Before sync: 6 conflicting legacy rules + 1 presence shadow detected
        let snap_before = get_sandbox_snapshot(&cfg);
        assert_eq!(snap_before.managed.len(), 1);
        assert!(snap_before.managed[0].stale_removed_count >= 6);
        assert_eq!(snap_before.managed[0].shadow_count, 1);

        let res = sync_all_sandboxes(&mut cfg, &cfg_file, None, "#00cc66", false).unwrap();
        assert_eq!(res.quarantined_conflicts.len(), 0);
        assert_eq!(res.rescued_files, 0);

        // Old presence shadow moved out of box, and dead .lock was NOT copied onto host
        assert!(!sb_ag.join("presence").exists());
        assert!(!host_home.join(r".gemini\antigravity\presence\dead-conv.lock").exists());

        // Sandbox-local isolated summary files MUST stay intact inside box
        assert_eq!(
            fs::read(sb_ag.join("conversation_summaries.db")).unwrap(),
            b"BOX_LOCAL_DB"
        );
        assert_eq!(
            fs::read(sb_ag.join("agyhub_summaries_proto.pb")).unwrap(),
            b"BOX_LOCAL_PB"
        );

        // INI must have opposite legacy rules stripped and new rules present
        let lines = read_ini_lines_auto(&ini).unwrap();
        let (s, e) = find_section_bounds(&lines, "box1").unwrap();
        let sec = &lines[s..e];
        assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(r"OpenFilePath={u}\.gemini\antigravity\conversation_summaries.db*"))));
        assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(r"OpenFilePath={u}\.gemini\antigravity\agyhub_summaries_proto.pb"))));
        assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(r"WriteFilePath={u}\.gemini\antigravity\presence"))));
        assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(r"WriteFilePath={u}\.gemini\antigravity\conversation_summaries.db*"))));
        assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(r"WriteFilePath={u}\.gemini\antigravity\agyhub_summaries_proto.pb"))));
        assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(r"OpenFilePath={u}\.gemini\antigravity\presence"))));
        assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(r"WriteFilePath={u}\.gemini\antigravity\daemon"))));

        // After sync: 0 issues
        let snap_after = get_sandbox_snapshot(&cfg);
        assert_eq!(snap_after.managed[0].issue_count(), 0);

        let _ = fs::remove_dir_all(&tmp);
    }
}

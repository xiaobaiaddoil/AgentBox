use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::agents::{self, BUILTIN_PRESETS, TargetKind};
use crate::config::AppConfig;
use crate::winapi;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetRunState {
    pub running: bool,
    pub visible: bool,
    pub pids: Vec<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoxRunningState {
    pub total_pids: usize,
    pub targets: HashMap<String, TargetRunState>,
}

impl BoxRunningState {
    pub fn get(&self, target_id: &str) -> TargetRunState {
        self.targets.get(target_id).cloned().unwrap_or_default()
    }
}

#[derive(Debug, Clone)]
pub struct SandboxInfo {
    pub name: String,
    pub border_color: String,
    pub account_summary: String,
    pub preset_accounts: HashMap<String, String>,
    pub account_warning: Option<String>,
    pub running_pids: usize,
    pub target_states: HashMap<String, TargetRunState>,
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

    pub fn target_state(&self, target_id: &str) -> TargetRunState {
        self.target_states
            .get(target_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn run_status_text(&self) -> String {
        if self.running_pids == 0 {
            return "未启动".to_string();
        }
        let mut active_tags = Vec::new();
        for preset in BUILTIN_PRESETS {
            for t in preset.targets {
                if let Some(st) = self.target_states.get(t.id) {
                    if st.running {
                        if matches!(t.kind, TargetKind::ElectronGui { .. }) && !st.visible {
                            active_tags.push(format!("{}后台", t.short_tag));
                        } else {
                            active_tags.push(t.short_tag.to_string());
                        }
                    }
                }
            }
        }
        if active_tags.is_empty() {
            format!("运行中 ({})", self.running_pids)
        } else {
            format!("运行中 ({} · {})", active_tags.join("+"), self.running_pids)
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SandboxSnapshot {
    pub host_accounts: HashMap<String, String>,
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

pub fn validate_box_name_for_manage(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if !is_valid_box_name(trimmed) {
        return Err("沙盒名称请使用 2-32 位英文字母、数字或下划线。".to_string());
    }
    if is_system_section(trimmed) {
        return Err(format!(
            "名称 [{trimmed}] 为 Sandboxie 系统保留段名，不能用于新建或重命名托管沙盒。"
        ));
    }
    Ok(())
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

fn enabled_presets(cfg: &AppConfig) -> Vec<&'static agents::AgentPreset> {
    let mut out = Vec::new();
    for preset in BUILTIN_PRESETS {
        if cfg.is_agent_enabled(preset.id) {
            out.push(preset);
        }
    }
    if out.is_empty() {
        if let Some(ag) = agents::get_preset("antigravity") {
            out.push(ag);
        }
    }
    out
}

pub fn shadow_check_rel_paths_for_cfg(cfg: &AppConfig) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for preset in enabled_presets(cfg) {
        for &rel in preset.shadow_check_rel_paths {
            if seen.insert(rel.to_ascii_lowercase()) {
                out.push(rel);
            }
        }
    }
    out
}

pub fn required_open_paths(cfg: &AppConfig) -> Vec<String> {
    let u = cfg.user_home.trim_end_matches('\\');
    let mut list = Vec::new();
    let mut seen = HashSet::new();

    for d in &cfg.project_dirs {
        let trimmed = d.trim().trim_end_matches('\\');
        if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
            list.push(trimmed.to_string());
        }
    }

    for preset in enabled_presets(cfg) {
        for rel in preset.shared_user_rel_paths {
            let full = format!(r"{u}\{rel}");
            if seen.insert(full.to_ascii_lowercase()) {
                list.push(full);
            }
        }
    }
    list
}

pub fn required_write_paths(cfg: &AppConfig) -> Vec<String> {
    let u = cfg.user_home.trim_end_matches('\\');
    let mut list = Vec::new();
    let mut seen = HashSet::new();

    let mut push_unique = |val: String| {
        if seen.insert(val.to_ascii_lowercase()) {
            list.push(val);
        }
    };

    for preset in enabled_presets(cfg) {
        for rel in preset.isolated_user_rel_paths {
            push_unique(format!(r"{u}\{rel}"));
        }
        for raw in preset.isolated_raw_paths {
            push_unique((*raw).to_string());
        }
    }

    // Always isolate OS Credential Manager directories across managed boxes
    push_unique(r"%LocalAppData%\Microsoft\Credentials".to_string());
    push_unique(r"%AppData%\Microsoft\Credentials".to_string());

    list
}

pub fn required_linger_processes(cfg: &AppConfig) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for preset in enabled_presets(cfg) {
        for &proc_name in preset.linger_processes {
            if seen.insert(proc_name.to_ascii_lowercase()) {
                out.push(proc_name.to_string());
            }
        }
    }
    out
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

fn is_safe_install_dir(dir: &Path, user_home: &str) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let s = dir.to_string_lossy().trim_end_matches('\\').to_string();
    if s.len() <= 3 {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    let home_norm = user_home.trim().trim_end_matches('\\').to_ascii_lowercase();
    if !home_norm.is_empty() && lower == home_norm {
        return false;
    }
    // Never mark OS/Program roots, user profile/desktop/downloads, or shared Node/CLI bin directories as ReadFilePath
    if lower.ends_with(r":\windows")
        || lower.ends_with(r":\program files")
        || lower.ends_with(r":\program files (x86)")
        || lower.ends_with(r"\programs")
        || lower.ends_with(r"\desktop")
        || lower.ends_with(r"\downloads")
        || lower.ends_with(r"\documents")
        || lower.ends_with(r"\nodejs")
        || lower.ends_with(r"\npm")
        || lower.ends_with(r"\bin")
    {
        return false;
    }
    true
}

/// ReadFilePath for enabled Electron GUI install dirs so auto-updaters cannot create private copies inside sandboxes.
pub fn required_read_paths(cfg: &AppConfig) -> Vec<String> {
    if !cfg.protect_install_dirs {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for preset in enabled_presets(cfg) {
        for target in preset.targets {
            if !matches!(target.kind, TargetKind::ElectronGui { .. }) {
                continue;
            }
            if let Some(exe_path) = cfg.resolve_target_exe(target.id) {
                if let Some(parent) = exe_path.parent() {
                    if is_safe_install_dir(parent, &cfg.user_home) {
                        let s = parent.to_string_lossy().trim_end_matches('\\').to_string();
                        if seen.insert(s.to_ascii_lowercase()) {
                            out.push(s);
                        }
                    }
                }
            }
        }
    }

    out
}

fn normalize_closed_dll_rule(dir: &str) -> Option<String> {
    let trimmed = dir
        .trim()
        .trim_end_matches('\\')
        .trim_end_matches('*')
        .trim_end_matches('\\');
    if trimmed.is_empty() {
        None
    } else {
        Some(format!(r"{trimmed}\*"))
    }
}

pub fn required_closed_paths(cfg: &AppConfig) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for dir in &cfg.conflict_dll_dirs {
        if let Some(rule) = normalize_closed_dll_rule(dir) {
            if seen.insert(rule.to_ascii_lowercase()) {
                out.push(rule);
            }
        }
    }
    out
}

fn stale_managed_rule_keys(
    cfg: &AppConfig,
    req_open: &[String],
    req_write: &[String],
    req_read: &[String],
    req_closed: &[String],
    req_linger: &[String],
) -> HashSet<String> {
    let mut active_keys = HashSet::new();
    for p in req_open {
        active_keys.insert(normalize_rule_key(&format!("OpenFilePath={p}")));
    }
    for p in req_write {
        active_keys.insert(normalize_rule_key(&format!("WriteFilePath={p}")));
    }
    for p in req_read {
        active_keys.insert(normalize_rule_key(&format!("ReadFilePath={p}")));
    }
    for p in req_closed {
        active_keys.insert(normalize_rule_key(&format!("ClosedFilePath={p}")));
    }
    for lp in req_linger {
        active_keys.insert(normalize_rule_key(&format!("LingerProcess={lp}")));
    }

    let mut stale = HashSet::new();
    let mut insert_if_inactive = |line: String| {
        let nk = normalize_rule_key(&line);
        if !active_keys.contains(&nk) {
            stale.insert(nk);
        }
    };

    for rp in &cfg.removed_project_dirs {
        let t = rp.trim();
        if !t.is_empty() {
            insert_if_inactive(format!("OpenFilePath={t}"));
        }
    }
    for rc in &cfg.removed_conflict_dll_dirs {
        if let Some(rule) = normalize_closed_dll_rule(rc) {
            insert_if_inactive(format!("ClosedFilePath={rule}"));
        }
    }

    let u = cfg.user_home.trim_end_matches('\\');
    let enabled_ids: HashSet<&str> = enabled_presets(cfg).into_iter().map(|p| p.id).collect();
    for preset in BUILTIN_PRESETS {
        if enabled_ids.contains(preset.id) {
            continue;
        }
        for rel in preset.shared_user_rel_paths {
            insert_if_inactive(format!(r"OpenFilePath={u}\{rel}"));
        }
        for rel in preset.isolated_user_rel_paths {
            insert_if_inactive(format!(r"WriteFilePath={u}\{rel}"));
        }
        for raw in preset.isolated_raw_paths {
            insert_if_inactive(format!("WriteFilePath={raw}"));
        }
        for lp in preset.linger_processes {
            insert_if_inactive(format!("LingerProcess={lp}"));
        }
    }

    if !cfg.protect_install_dirs {
        for preset in BUILTIN_PRESETS {
            for target in preset.targets {
                if !matches!(target.kind, TargetKind::ElectronGui { .. }) {
                    continue;
                }
                if let Some(exe_path) = cfg.resolve_target_exe(target.id) {
                    if let Some(parent) = exe_path.parent() {
                        if is_safe_install_dir(parent, &cfg.user_home) {
                            let s = parent.to_string_lossy().trim_end_matches('\\').to_string();
                            insert_if_inactive(format!("ReadFilePath={s}"));
                        }
                    }
                }
            }
        }
    }

    stale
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

pub fn write_ini_lines_atomic(ini_path: &Path, lines: &[String]) -> Result<(), String> {
    let mut out = Vec::with_capacity(lines.len() * 48 + 3);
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

    fs::copy(ini_path, &bak_path).map_err(|e| {
        format!(
            "备份 {} 到 {} 失败: {e}",
            ini_path.display(),
            bak_path.display()
        )
    })?;

    let prefix = format!("{file_name}.");
    if let Ok(entries) = fs::read_dir(parent) {
        let mut backups: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| {
                        n.starts_with(&prefix)
                            && n.ends_with(".bak")
                            && n != format!("{file_name}.bak")
                    })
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

fn resolve_box_data_dir_with_section(
    cfg: &AppConfig,
    lines: &[String],
    section_name: &str,
    sandbox_var: &str,
) -> PathBuf {
    let mut raw_root: Option<String> = None;

    if let Some((start, end)) = find_section_bounds(lines, section_name) {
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
        let mut expanded = replace_case_insensitive(&template, "%SANDBOX%", sandbox_var);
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

    Path::new(&cfg.sandbox_root_dir).join(sandbox_var)
}

pub fn resolve_box_data_dir(cfg: &AppConfig, lines: &[String], box_name: &str) -> PathBuf {
    resolve_box_data_dir_with_section(cfg, lines, box_name, box_name)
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

    // Map each running PID's executable basename once
    let mut pid_exes: Vec<(u32, String)> = Vec::with_capacity(pids.len());
    for pid in pids {
        if let Some(exe_name) = winapi::get_process_exe_name(pid) {
            pid_exes.push((pid, exe_name));
        }
    }

    let mut targets = HashMap::new();
    for preset in enabled_presets(cfg) {
        for t in preset.targets {
            let custom_exe_name = cfg
                .resolve_target_exe(t.id)
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));

            let mut matched_pids = Vec::new();
            for (pid, exe_name) in &pid_exes {
                let matches_default = t
                    .process_names
                    .iter()
                    .any(|cand| exe_name.eq_ignore_ascii_case(cand));
                let matches_custom = custom_exe_name
                    .as_deref()
                    .map(|c| exe_name.eq_ignore_ascii_case(c))
                    .unwrap_or(false);
                if matches_default || matches_custom {
                    matched_pids.push(*pid);
                }
            }

            let running = !matched_pids.is_empty();
            let visible = if running && matches!(t.kind, TargetKind::ElectronGui { .. }) {
                winapi::has_visible_main_window(&matched_pids)
            } else {
                running
            };
            targets.insert(
                t.id.to_string(),
                TargetRunState {
                    running,
                    visible,
                    pids: matched_pids,
                },
            );
        }
    }

    BoxRunningState {
        total_pids,
        targets,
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

fn collect_accounts_for_root(cfg: &AppConfig, user_root: &Path) -> (HashMap<String, String>, String) {
    let presets = enabled_presets(cfg);
    let multi = presets.len() > 1;
    let mut map = HashMap::new();
    let mut parts = Vec::new();
    let mut seen_display = HashSet::new();

    for p in &presets {
        if let Some(acc) = agents::probe_preset_account(p.id, user_root) {
            map.insert(p.id.to_string(), acc.clone());
            if multi {
                let entry = format!("{}: {acc}", p.short_name);
                if seen_display.insert(entry.to_ascii_lowercase()) {
                    parts.push(entry);
                }
            } else {
                parts.push(acc);
            }
        }
    }

    let summary = if parts.is_empty() {
        "未登录 / 待首次登录".to_string()
    } else {
        parts.join(" · ")
    };
    (map, summary)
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

pub fn get_sandbox_snapshot(cfg: &AppConfig) -> SandboxSnapshot {
    let ini_path = cfg.ini_path();
    let host_accounts = if !cfg.user_home.trim().is_empty() {
        collect_accounts_for_root(cfg, Path::new(&cfg.user_home)).0
    } else {
        HashMap::new()
    };

    let lines = match read_ini_lines_auto(&ini_path) {
        Ok(l) => l,
        Err(_) => {
            return SandboxSnapshot {
                host_accounts,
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
    let req_linger = required_linger_processes(cfg);
    let conflict_keys = conflicting_rule_keys(&req_open, &req_write);
    let stale_keys = stale_managed_rule_keys(
        cfg,
        &req_open,
        &req_write,
        &req_read,
        &req_closed,
        &req_linger,
    );
    let shadow_checks = shadow_check_rel_paths_for_cfg(cfg);

    let mut managed = Vec::new();
    let mut unmanaged_names = Vec::new();

    for name in section_order {
        if is_system_section(&name) {
            continue;
        }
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
                if let Some(hex) = rest.get(..7) {
                    if is_valid_hex_color(hex) {
                        color = hex.to_string();
                    }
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
        for lp in &req_linger {
            if !norm_set.contains(&normalize_rule_key(&format!("LingerProcess={lp}"))) {
                missing_count += 1;
            }
        }
        if !norm_set.contains("breakoutprocess=chrome.exe") {
            missing_count += 1;
        }

        let mut stale_removed_count = 0usize;
        for sk in &stale_keys {
            if norm_set.contains(sk) {
                stale_removed_count += 1;
            }
        }
        for ck in &conflict_keys {
            if !stale_keys.contains(ck) && norm_set.contains(ck) {
                stale_removed_count += 1;
            }
        }

        let box_data_dir = resolve_box_data_dir(cfg, &lines, &name);
        let box_user = box_data_dir.join(r"user\current");

        let mut shadow_count = 0usize;
        if box_user.exists() {
            for rel in &shadow_checks {
                if box_user.join(rel).exists() {
                    shadow_count += 1;
                }
            }
        }

        let running_state = get_box_running_state(cfg, &name);
        let (preset_accounts, account_summary) = collect_accounts_for_root(cfg, &box_user);
        let quarantine_dir = find_latest_quarantine_dir(&box_data_dir);
        let chrome_profile = cfg.get_box_chrome_profile(&name).map(|s| s.to_string());

        managed.push(SandboxInfo {
            name,
            border_color: color,
            account_summary,
            preset_accounts,
            account_warning: None,
            running_pids: running_state.total_pids,
            target_states: running_state.targets,
            shadow_count,
            missing_count,
            trailing_slash_count,
            stale_removed_count,
            quarantine_dir,
            chrome_profile,
        });
    }

    // Detect duplicate email/account across managed sandboxes and against host (per preset, ignoring generic markers like "已配置认证")
    let mut pair_counts: HashMap<(String, String), usize> = HashMap::new();
    for info in &managed {
        for (pid, acc) in &info.preset_accounts {
            if acc == "已配置认证" {
                continue;
            }
            *pair_counts
                .entry((pid.clone(), acc.to_ascii_lowercase()))
                .or_insert(0) += 1;
        }
    }

    for info in &mut managed {
        for (pid, acc) in &info.preset_accounts {
            if acc == "已配置认证" {
                continue;
            }
            let acc_lower = acc.to_ascii_lowercase();
            let short = agents::get_preset(pid)
                .map(|p| p.short_name)
                .unwrap_or(pid.as_str());
            if let Some(h_acc) = host_accounts.get(pid) {
                if h_acc != "已配置认证" && h_acc.eq_ignore_ascii_case(acc) {
                    info.account_warning =
                        Some(format!("{short} 与宿主机账号重复 / 未独立登录"));
                    break;
                }
            }
            if pair_counts
                .get(&(pid.clone(), acc_lower))
                .copied()
                .unwrap_or(0)
                > 1
            {
                info.account_warning = Some(format!("{short} 与其他沙箱账号重复"));
                break;
            }
        }
    }

    SandboxSnapshot {
        host_accounts,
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
    let shadow_all = shadow_check_rel_paths_for_cfg(cfg);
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

        for rel in &shadow_all {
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

fn apply_sync_rules_in_memory(
    lines: &mut Vec<String>,
    cfg: &AppConfig,
    managed_names: &[String],
) {
    if let Some((g_start, g_end)) = find_section_bounds(lines, "GlobalSettings") {
        let has_electron = lines[g_start + 1..g_end]
            .iter()
            .any(|l| l.trim().eq_ignore_ascii_case("UseElectronWorkaround=y"));
        if !has_electron {
            lines.insert(g_start + 1, "UseElectronWorkaround=y".to_string());
        }
    }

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
    let req_read = required_read_paths(cfg);
    let req_closed = required_closed_paths(cfg);
    let req_linger = required_linger_processes(cfg);
    let conflict_keys = conflicting_rule_keys(&req_open, &req_write);
    let stale_keys = stale_managed_rule_keys(
        cfg,
        &req_open,
        &req_write,
        &req_read,
        &req_closed,
        &req_linger,
    );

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
    for p in &req_read {
        req_entries.push(format!("ReadFilePath={p}"));
    }
    for p in &req_closed {
        req_entries.push(format!("ClosedFilePath={p}"));
    }
    req_entries.push("BreakoutProcess=chrome.exe".to_string());
    for lp in &req_linger {
        req_entries.push(format!("LingerProcess={lp}"));
    }

    let bad_keys: HashSet<&str> = [
        "fakeadminrights=y",
        "dropadminrights=y",
        "autodelete=y",
        "autodeletesnapshottarget=current",
        "customcolor=y",
    ]
    .into_iter()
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
                if let (Some(hex), Some(tail)) = (rest.get(..7), rest.get(7..)) {
                    if rest.len() > 11 && is_valid_hex_color(hex) && tail.starts_with(",ttl,") {
                        let fixed = format!("BorderColor={hex},ttl");
                        lines[i] = fixed.clone();
                        raw = fixed;
                    }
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
                || stale_keys.contains(&nk)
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

    if let Some(new_name) = new_box_name {
        let new_name = new_name.trim();
        if !new_name.is_empty() {
            validate_box_name_for_manage(new_name)?;
        }
    }

    let backup_path = backup_ini_timestamped(&ini_path)?;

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

    let managed_names: Vec<String> = collect_all_non_system_sections(&lines)
        .into_iter()
        .filter(|sec| cfg.is_box_managed(sec))
        .collect();

    apply_sync_rules_in_memory(&mut lines, cfg, &managed_names);
    write_ini_lines_atomic(&ini_path, &lines)?;

    if !cfg.removed_project_dirs.is_empty()
        || !cfg.removed_conflict_dll_dirs.is_empty()
        || new_box_name.is_some()
    {
        cfg.removed_project_dirs.clear();
        cfg.removed_conflict_dll_dirs.clear();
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
        .ok_or_else(|| format!("未找到沙箱 [{target_box}]"))?;

    let renamed = renamed_box.trim();
    let case_only_rename =
        !renamed.is_empty() && renamed != target_box && renamed.eq_ignore_ascii_case(target_box);
    let full_rename = !renamed.is_empty() && !renamed.eq_ignore_ascii_case(target_box);
    let do_rename = full_rename || case_only_rename;

    if do_rename {
        validate_box_name_for_manage(renamed)?;
    }

    if full_rename && find_section_bounds(&lines, renamed).is_some() {
        return Err(format!("目标名称 [{renamed}] 已存在，请换一个名称。"));
    }

    let old_dir = resolve_box_data_dir(cfg, &lines, target_box);
    let new_dir = resolve_box_data_dir_with_section(
        cfg,
        &lines,
        target_box,
        if do_rename { renamed } else { target_box },
    );

    if full_rename && old_dir.exists() && new_dir.exists() {
        return Err(format!("沙箱数据目录已存在: {}", new_dir.display()));
    }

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

    let backup_path = backup_ini_timestamped(&ini_path)?;

    let mut dir_was_renamed = false;
    if do_rename && old_dir.exists() && old_dir != new_dir {
        if !stop_box_and_wait(cfg, target_box, 3500) {
            return Err(format!(
                "沙箱 [{target_box}] 仍有进程在运行，无法安全重命名。请先关闭该沙箱进程后重试。"
            ));
        }
        fs::rename(&old_dir, &new_dir)
            .map_err(|e| format!("重命名沙箱目录失败 (请确认该沙箱进程已完全退出): {e}"))?;
        dir_was_renamed = true;
    }

    if let Err(write_err) = write_ini_lines_atomic(&ini_path, &lines) {
        if dir_was_renamed {
            let _ = fs::rename(&new_dir, &old_dir);
        }
        return Err(write_err);
    }

    *cfg = cfg_updated;
    cfg.removed_project_dirs.clear();
    cfg.removed_conflict_dll_dirs.clear();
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
            "沙箱 [{target_box}] 仍有进程在运行，无法删除并清空数据，请先关闭该沙箱进程。"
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

pub fn apply_chrome_profile_in_current_process(
    chrome_exe: &str,
    profile_dir: Option<&str>,
    progids: &[String],
) -> Result<(), String> {
    if !winapi::is_in_sandbox() {
        return Err(
            "安全保护：apply-chrome-profile-in-box 仅允许在沙箱内部进程执行，已拒绝写入宿主机注册表。"
                .to_string(),
        );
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

pub fn spawn_in_box_chrome_profile_apply(
    cfg: &AppConfig,
    box_name: &str,
    wait_verify: bool,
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

    let mut child = Command::new(&start_exe)
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("在沙箱 [{box_name}] 内拉起原生绑定写入器失败: {e}"))?;

    if wait_verify {
        let deadline = Instant::now() + Duration::from_millis(3000);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return Err(format!(
                            "沙箱 [{box_name}] 内 Chrome Profile 绑定写入器执行失败 (退出码: {:?})。",
                            status.code()
                        ));
                    }
                    break;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                Err(e) => {
                    return Err(format!("等待沙箱 [{box_name}] 绑定写入器状态失败: {e}"));
                }
            }
        }
    }

    Ok(targets)
}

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
        let targets = spawn_in_box_chrome_profile_apply(cfg, box_name, true)?;
        let targets_str = targets.join(", ");
        match prof_clean {
            Some(prof) => Ok(format!(
                "已保存并在运行中的沙箱 [{box_name}] 即时应用 Chrome Profile [{prof}]（原生 Win32 覆盖 {targets_str}，不影响宿主机）。"
            )),
            None => Ok(format!(
                "已清除绑定并在运行中的沙箱 [{box_name}] 即时恢复默认 Chrome（覆盖 {targets_str}）。"
            )),
        }
    } else {
        match prof_clean {
            Some(prof) => Ok(format!(
                "已保存沙箱 [{box_name}] → Chrome Profile [{prof}]。该沙箱当前未运行，将在下次启动任意 Agent 时自动生效（零冷启弹窗）。"
            )),
            None => Ok(format!(
                "已清除沙箱 [{box_name}] 的 Chrome Profile 绑定配置；下次启动时将使用默认 Chrome。"
            )),
        }
    }
}

pub fn test_box_chrome_breakout(cfg: &AppConfig, box_name: &str, url: &str) -> Result<(), String> {
    let start_exe = cfg.start_exe();
    if !start_exe.exists() {
        return Err(format!("找不到 Start.exe: {}", start_exe.display()));
    }
    if get_box_running_pid_count(cfg, box_name) == 0 {
        return Err(format!(
            "沙箱 [{box_name}] 当前未运行。请先在首页启动该沙箱中的任意工具（启动时会自动应用 Chrome Profile 绑定），再点击测试。"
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
        .map_err(|e| format!("触发沙箱内测试链接失败: {e}"))?;
    Ok(())
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn build_powershell_encoded_command(
    box_name: &str,
    short_tag: &str,
    workdir: &Path,
    cli_exe: &Path,
) -> String {
    let box_esc = box_name.replace('\'', "''");
    let tag_esc = short_tag.replace('\'', "''");
    let workdir_esc = workdir.to_string_lossy().replace('\'', "''");
    let cli_esc = cli_exe.to_string_lossy().replace('\'', "''");
    let ps_cmd = format!(
        "$Host.UI.RawUI.WindowTitle = '[{box_esc}] {tag_esc}'; Set-Location -LiteralPath '{workdir_esc}'; & '{cli_esc}'"
    );
    let mut utf16le = Vec::with_capacity(ps_cmd.len() * 2);
    for unit in ps_cmd.encode_utf16() {
        utf16le.extend_from_slice(&unit.to_le_bytes());
    }
    encode_base64(&utf16le)
}

/// Launches any configured target (`ag_agent`, `ag_ide`, `cursor`, `windsurf`, `claude_cli`, `codex_cli`, `gemini_cli`)
/// inside `box_name` via Sandboxie `Start.exe`.
pub fn launch_target_in_box(
    cfg: &AppConfig,
    box_name: &str,
    target_id: &str,
) -> Result<String, String> {
    let start_exe = cfg.start_exe();
    if !start_exe.exists() {
        return Err(format!("找不到 Start.exe: {}", start_exe.display()));
    }

    let spec = agents::get_target_spec(target_id)
        .ok_or_else(|| format!("未知启动目标: {target_id}"))?;
    let exe_path = cfg.resolve_target_exe(target_id).ok_or_else(|| {
        format!(
            "未在本机检测到 {} 的可执行文件，请切换到「适配 Agent 预设」手动指定路径。",
            spec.label
        )
    })?;

    match spec.kind {
        TargetKind::ElectronGui { supports_cdp_theme } => {
            let running = get_box_running_state(cfg, box_name);
            if running.get(target_id).running {
                return Err(format!(
                    "沙箱 [{box_name}] 中已在运行 {}，无需重复启动。",
                    spec.label
                ));
            }

            let mut args = vec![
                format!("/box:{box_name}"),
                exe_path.to_string_lossy().into_owned(),
                "--no-sandbox".to_string(),
            ];
            let use_cdp = supports_cdp_theme && cfg.enable_cdp_theme_daemon;
            if use_cdp {
                args.push("--remote-debugging-port=0".to_string());
            }

            Command::new(&start_exe)
                .args(&args)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("启动 {} 失败: {e}", spec.label))?;

            if use_cdp {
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
        TargetKind::TerminalCli => {
            let workdir = cfg.default_cli_workdir();
            let encoded =
                build_powershell_encoded_command(box_name, spec.short_tag, &workdir, &exe_path);

            Command::new(&start_exe)
                .args([
                    format!("/box:{box_name}"),
                    "powershell.exe".to_string(),
                    "-NoExit".to_string(),
                    "-EncodedCommand".to_string(),
                    encoded,
                ])
                .spawn()
                .map_err(|e| format!("在沙箱终端中启动 {} 失败: {e}", spec.label))?;
        }
    }

    // Auto-apply & self-heal Chrome Profile binding inside this sandbox
    if !cfg.chrome_exe.trim().is_empty()
        && Path::new(cfg.chrome_exe.trim()).exists()
        && cfg.get_box_chrome_profile(box_name).is_some()
    {
        let _ = spawn_in_box_chrome_profile_apply(cfg, box_name, false);
    }

    Ok(format!("已在沙箱 [{box_name}] 中启动 {}。", spec.label))
}

pub fn wake_target_in_box(
    cfg: &AppConfig,
    box_name: &str,
    target_id: &str,
) -> Result<String, String> {
    let spec = agents::get_target_spec(target_id)
        .ok_or_else(|| format!("未知目标: {target_id}"))?;
    let running = get_box_running_state(cfg, box_name);
    let st = running.get(target_id);

    if !st.running {
        return Ok(format!(
            "沙箱 [{box_name}] 中的 {} 已退出，状态已刷新，现在可直接重新启动。",
            spec.label
        ));
    }

    if winapi::restore_and_focus_window_for_pids(&st.pids) {
        return Ok(format!(
            "已将沙箱 [{box_name}] 的 {} 窗口唤起至前台。",
            spec.label
        ));
    }

    let start_exe = cfg.start_exe();
    let Some(exe_path) = cfg.resolve_target_exe(target_id) else {
        return Err(format!("找不到 {} 可执行文件。", spec.label));
    };
    if !start_exe.exists() {
        return Err("找不到 Start.exe。".to_string());
    }

    Command::new(&start_exe)
        .args([
            format!("/box:{box_name}"),
            exe_path.to_string_lossy().into_owned(),
            "--no-sandbox".to_string(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("唤起后台 {} 失败: {e}", spec.label))?;

    Ok(format!(
        "已向沙箱 [{box_name}] 的后台 {} 发送唤起指令。",
        spec.label
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent_box_test_{}_{}",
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
    fn test_v1_config_migration_preserves_antigravity_rules() {
        let tmp = make_temp_test_dir("v1_compat");
        let cfg_file = tmp.join("config.json");
        // Legacy v1 config without `enabledAgents` or `customToolPaths`
        fs::write(
            &cfg_file,
            r#"{
              "userHome": "C:\\Users\\testuser",
              "sandboxieDir": "D:\\Program Files\\Sandboxie-Plus",
              "sandboxRootDir": "D:\\Program Files\\Sandbox",
              "projectDirs": ["E:\\Projects"],
              "managedBoxes": ["runaanis06", "maquisnoeleen"],
              "boxChromeProfiles": { "maquisnoeleen": "Profile 16" }
            }"#,
        )
        .unwrap();

        let cfg = AppConfig::load(&cfg_file, None);
        assert!(cfg.load_error.is_none());
        assert_eq!(cfg.enabled_agents, vec!["antigravity".to_string()]);
        assert!(cfg.is_box_managed("runaanis06"));
        assert_eq!(cfg.get_box_chrome_profile("maquisnoeleen"), Some("Profile 16"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_corrupt_config_protected_from_overwrite() {
        let tmp = make_temp_test_dir("corrupt_cfg");
        let cfg_file = tmp.join("config.json");
        fs::write(&cfg_file, "{ invalid json !!!").unwrap();

        let cfg = AppConfig::load(&cfg_file, None);
        assert!(cfg.load_error.is_some());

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
    fn test_multi_agent_presets_and_unmanaged_box_untouched() {
        let tmp = make_temp_test_dir("multi_preset");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&sb_root).unwrap();

        let unmanaged_block =
            "[BrowserThrowaway]\r\nEnabled=y\r\nAutoDelete=y\r\nBorderColor=#112233,ttl\r\n";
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
            removed_conflict_dll_dirs: vec![],
            chrome_exe: String::new(),
            enable_cdp_theme_daemon: true,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            enabled_agents: vec![
                "antigravity".to_string(),
                "cursor".to_string(),
                "claude_code".to_string(),
                "codex".to_string(),
            ],
            custom_tool_paths: HashMap::new(),
            load_error: None,
        };

        let res = sync_all_sandboxes(&mut cfg, &cfg_file, Some("box2"), "#3399ff", false).unwrap();
        assert_eq!(res.box_count, 2);
        assert!(res.backup_path.as_ref().unwrap().exists());

        let lines = read_ini_lines_auto(&ini).unwrap();
        let (u_start, u_end) = find_section_bounds(&lines, "BrowserThrowaway").unwrap();
        let u_slice = &lines[u_start..u_end];
        assert!(u_slice.iter().any(|l| l == "AutoDelete=y"));
        assert!(!u_slice.iter().any(|l| l.contains(".gemini")));
        assert!(!u_slice.iter().any(|l| l.contains(".claude")));

        let (b1_start, b1_end) = find_section_bounds(&lines, "box1").unwrap();
        let b1_slice = &lines[b1_start..b1_end];
        // Antigravity rules
        assert!(b1_slice
            .iter()
            .any(|l| l.ends_with(r"\.gemini\antigravity\daemon") && l.starts_with("WriteFilePath=")));
        // Cursor rules
        assert!(b1_slice.iter().any(|l| l == r"WriteFilePath=%AppData%\Cursor"));
        assert!(b1_slice
            .iter()
            .any(|l| l.ends_with(r"\.cursor\extensions") && l.starts_with("OpenFilePath=")));
        // Claude Code rules
        assert!(b1_slice
            .iter()
            .any(|l| l.ends_with(r"\.claude.json") && l.starts_with("WriteFilePath=")));
        assert!(b1_slice
            .iter()
            .any(|l| l.ends_with(r"\.claude\skills") && l.starts_with("OpenFilePath=")));
        // Codex rules
        assert!(b1_slice
            .iter()
            .any(|l| l.ends_with(r"\.codex\auth.json") && l.starts_with("WriteFilePath=")));
        assert!(b1_slice
            .iter()
            .any(|l| l.ends_with(r"\.codex\skills") && l.starts_with("OpenFilePath=")));
        // Shared `.agents` deduplicated cleanly (only 1 occurrence)
        assert_eq!(
            b1_slice
                .iter()
                .filter(|l| l.ends_with(r"\.agents") && l.starts_with("OpenFilePath="))
                .count(),
            1
        );
        assert!(b1_slice.iter().any(|l| l == "LingerProcess=node.exe"));

        update_existing_sandbox(&mut cfg, &cfg_file, "box2", "Box2_New", "#ff9900").unwrap();
        let lines2 = read_ini_lines_auto(&ini).unwrap();
        assert!(lines2.iter().any(|l| l == "[Box2_New]"));

        remove_existing_sandbox(&mut cfg, &cfg_file, "Box2_New", false).unwrap();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_quarantine_shadow_never_overwrites_host() {
        let tmp = make_temp_test_dir("quarantine");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");

        let host_cfg_dir = host_home.join(r".gemini\config");
        let host_proj_dir = host_cfg_dir.join("projects");
        fs::create_dir_all(&host_proj_dir).unwrap();
        fs::write(host_cfg_dir.join("config.json"), "HOST_CONFIG_ORIGINAL").unwrap();

        let sb_user = sb_root.join("box1").join(r"user\current");
        let sb_cfg_dir = sb_user.join(r".gemini\config");
        let sb_proj_dir = sb_cfg_dir.join("projects");
        fs::create_dir_all(&sb_proj_dir).unwrap();
        fs::write(sb_cfg_dir.join("config.json"), "SANDBOX_CONFLICTING_CONFIG").unwrap();
        fs::write(sb_proj_dir.join("new_from_box.json"), "NEW_PROJECT_DATA").unwrap();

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
            removed_conflict_dll_dirs: vec![],
            chrome_exe: String::new(),
            enable_cdp_theme_daemon: false,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            enabled_agents: vec!["antigravity".to_string()],
            custom_tool_paths: HashMap::new(),
            load_error: None,
        };

        let res = sync_all_sandboxes(&mut cfg, &cfg_file, None, "#00cc66", false).unwrap();
        assert_eq!(
            fs::read_to_string(host_cfg_dir.join("config.json")).unwrap(),
            "HOST_CONFIG_ORIGINAL"
        );
        assert_eq!(
            fs::read_to_string(host_proj_dir.join("new_from_box.json")).unwrap(),
            "NEW_PROJECT_DATA"
        );
        assert_eq!(res.quarantined_conflicts.len(), 1);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_duplicate_account_detection_across_presets() {
        let tmp = make_temp_test_dir("dup_acc");
        let ini = tmp.join("Sandboxie.ini");
        let host_home = tmp.join("home");
        let custom_sb_root = tmp.join("CustomRoot");

        fs::create_dir_all(&host_home).unwrap();
        fs::write(
            host_home.join(".claude.json"),
            r#"{"oauthAccount": {"emailAddress": "host@claude.ai"}}"#,
        )
        .unwrap();

        let b1 = custom_sb_root.join("box1").join(r"user\current");
        fs::create_dir_all(&b1).unwrap();
        fs::write(
            b1.join(".claude.json"),
            r#"{"oauthAccount": {"emailAddress": "host@claude.ai"}}"#,
        )
        .unwrap();

        let b2 = custom_sb_root.join("box2").join(r"user\current");
        fs::create_dir_all(&b2).unwrap();
        fs::write(
            b2.join(".claude.json"),
            r#"{"oauthAccount": {"emailAddress": "unique@claude.ai"}}"#,
        )
        .unwrap();

        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\n[box2]\r\nEnabled=y\r\n",
                custom_sb_root.display()
            ),
        )
        .unwrap();

        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: tmp.join("WrongFallback").to_string_lossy().into_owned(),
            ide_exe: String::new(),
            agent_candidates: vec![],
            project_dirs: vec![],
            removed_project_dirs: vec![],
            managed_boxes: Some(vec!["box1".into(), "box2".into()]),
            conflict_dll_dirs: vec![],
            removed_conflict_dll_dirs: vec![],
            chrome_exe: String::new(),
            enable_cdp_theme_daemon: true,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            enabled_agents: vec!["claude_code".to_string()],
            custom_tool_paths: HashMap::new(),
            load_error: None,
        };

        let snap = get_sandbox_snapshot(&cfg);
        assert!(snap.managed[0]
            .account_warning
            .as_deref()
            .unwrap()
            .contains("Claude 与宿主机账号重复"));
        assert!(snap.managed[1].account_warning.is_none());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_chrome_profile_helpers_and_idle_smart_apply() {
        let chrome = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let targets = chrome_profile_target_progids(&[
            "MSEdgeHTM".to_string(),
            "ChromeHTML".to_string(),
        ]);
        assert_eq!(targets, vec!["http", "https", "ChromeHTML", "MSEdgeHTM"]);
        assert_eq!(
            chrome_profile_command_value(chrome, Some("Profile 16")),
            r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --profile-directory="Profile 16" -- "%1""#
        );

        let tmp = make_temp_test_dir("c1_idle");
        let fake_chrome = tmp.join("chrome.exe");
        fs::write(&fake_chrome, b"stub").unwrap();
        let cfg = AppConfig {
            user_home: tmp.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: tmp.to_string_lossy().into_owned(),
            chrome_exe: fake_chrome.to_string_lossy().into_owned(),
            ..AppConfig::default()
        };
        let msg = apply_box_chrome_profile_smart(&cfg, "wwcc671", Some("Default")).unwrap();
        assert!(msg.contains("下次启动任意 Agent 时自动生效"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_parse_listpids_and_multi_target_status_text() {
        assert_eq!(
            parse_listpids_output("2\r\n10976\r\n13612\r\n"),
            (2, vec![10976, 13612])
        );
        let mut states = HashMap::new();
        states.insert(
            "ag_agent".to_string(),
            TargetRunState {
                running: true,
                visible: false,
                pids: vec![100],
            },
        );
        states.insert(
            "cursor".to_string(),
            TargetRunState {
                running: true,
                visible: true,
                pids: vec![200],
            },
        );
        let info = SandboxInfo {
            name: "box1".to_string(),
            border_color: "#00cc66".to_string(),
            account_summary: "a@b.com".to_string(),
            preset_accounts: HashMap::new(),
            account_warning: None,
            running_pids: 12,
            target_states: states,
            shadow_count: 0,
            missing_count: 0,
            trailing_slash_count: 0,
            stale_removed_count: 0,
            quarantine_dir: None,
            chrome_profile: None,
        };
        assert_eq!(
            info.run_status_text(),
            "运行中 (AG-Agent后台+Cursor · 12)"
        );
    }

    #[test]
    fn test_migrate_summary_isolation_and_presence_sharing() {
        let tmp = make_temp_test_dir("summary_presence_mig");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();

        let u = host_home.to_string_lossy().into_owned();
        let legacy_ini = format!(
            "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nOpenFilePath={u}\\.gemini\\antigravity\\conversation_summaries.db*\r\nOpenFilePath={u}\\.gemini\\antigravity\\agyhub_summaries_proto.pb\r\nOpenFilePath={u}\\.gemini\\antigravity-cli\\conversation_summaries.db*\r\nOpenFilePath={u}\\.gemini\\antigravity-cli\\jetbox_summaries_proto.pb\r\nWriteFilePath={u}\\.gemini\\antigravity\\presence\r\nWriteFilePath={u}\\.gemini\\antigravity-cli\\presence\r\nWriteFilePath={u}\\.gemini\\antigravity\\daemon\r\n",
            sb_root.display()
        );
        fs::write(&ini, &legacy_ini).unwrap();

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
            removed_conflict_dll_dirs: vec![],
            chrome_exe: String::new(),
            enable_cdp_theme_daemon: true,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            enabled_agents: vec!["antigravity".to_string()],
            custom_tool_paths: HashMap::new(),
            load_error: None,
        };

        let snap_before = get_sandbox_snapshot(&cfg);
        assert!(snap_before.managed[0].stale_removed_count >= 6);
        assert_eq!(snap_before.managed[0].shadow_count, 1);

        let res = sync_all_sandboxes(&mut cfg, &cfg_file, None, "#00cc66", false).unwrap();
        assert_eq!(res.quarantined_conflicts.len(), 0);
        assert_eq!(res.rescued_files, 0);
        assert!(!sb_ag.join("presence").exists());
        assert!(!host_home
            .join(r".gemini\antigravity\presence\dead-conv.lock")
            .exists());
        assert_eq!(
            fs::read(sb_ag.join("conversation_summaries.db")).unwrap(),
            b"BOX_LOCAL_DB"
        );

        let lines = read_ini_lines_auto(&ini).unwrap();
        let (s, e) = find_section_bounds(&lines, "box1").unwrap();
        let sec = &lines[s..e];
        assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(
            r"OpenFilePath={u}\.gemini\antigravity\conversation_summaries.db*"
        ))));
        assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(
            r"WriteFilePath={u}\.gemini\antigravity\conversation_summaries.db*"
        ))));
        assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(
            r"OpenFilePath={u}\.gemini\antigravity\presence"
        ))));

        let snap_after = get_sandbox_snapshot(&cfg);
        assert_eq!(snap_after.managed[0].issue_count(), 0);
        let _ = fs::remove_dir_all(&tmp);
    }

    fn decode_base64_utf16le(b64: &str) -> String {
        let mut bytes = Vec::new();
        let mut buf: u32 = 0;
        let mut bits: u8 = 0;
        for b in b64.bytes() {
            if b == b'=' {
                break;
            }
            let val = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => continue,
            } as u32;
            buf = (buf << 6) | val;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                bytes.push(((buf >> bits) & 0xFF) as u8);
            }
        }
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    }

    #[test]
    fn test_border_color_non_ascii_does_not_panic() {
        let tmp = make_temp_test_dir("non_ascii_color");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&sb_root).unwrap();

        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nBorderColor=测试非ASCII颜色值,ttl,6\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        let mut cfg = AppConfig {
            user_home: tmp.join("home").to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            ide_exe: String::new(),
            agent_candidates: vec![],
            project_dirs: vec![],
            removed_project_dirs: vec![],
            managed_boxes: Some(vec!["box1".to_string()]),
            conflict_dll_dirs: vec![],
            removed_conflict_dll_dirs: vec![],
            chrome_exe: String::new(),
            enable_cdp_theme_daemon: false,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            enabled_agents: vec!["antigravity".to_string()],
            custom_tool_paths: HashMap::new(),
            load_error: None,
        };

        let snap = get_sandbox_snapshot(&cfg);
        assert_eq!(snap.managed[0].border_color, "#00cc66");
        sync_all_sandboxes(&mut cfg, &cfg_file, None, "#00cc66", false).unwrap();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_rename_box_with_section_file_root_and_reject_system_names() {
        assert!(validate_box_name_for_manage("DefaultBox").is_err());
        assert!(validate_box_name_for_manage("GlobalSettings").is_err());
        assert!(validate_box_name_for_manage("UserSettings_123").is_err());
        assert!(validate_box_name_for_manage("my_box_1").is_ok());

        let tmp = make_temp_test_dir("sec_fileroot_rename");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let global_root = tmp.join("GlobalRoot");
        let section_root = tmp.join("SectionCustomRoot");
        fs::create_dir_all(section_root.join("box1").join("data")).unwrap();

        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nFileRootPath={}\\%SANDBOX%\r\n",
                global_root.display(),
                section_root.display()
            ),
        )
        .unwrap();

        let mut cfg = AppConfig {
            user_home: tmp.join("home").to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: global_root.to_string_lossy().into_owned(),
            ide_exe: String::new(),
            agent_candidates: vec![],
            project_dirs: vec![],
            removed_project_dirs: vec![],
            managed_boxes: Some(vec!["box1".to_string()]),
            conflict_dll_dirs: vec![],
            removed_conflict_dll_dirs: vec![],
            chrome_exe: String::new(),
            enable_cdp_theme_daemon: false,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            enabled_agents: vec!["antigravity".to_string()],
            custom_tool_paths: HashMap::new(),
            load_error: None,
        };

        assert!(sync_all_sandboxes(&mut cfg, &cfg_file, Some("DefaultBox"), "#00cc66", false).is_err());
        assert!(update_existing_sandbox(&mut cfg, &cfg_file, "box1", "GlobalSettings", "#00cc66").is_err());

        update_existing_sandbox(&mut cfg, &cfg_file, "box1", "box1_renamed", "#3399ff").unwrap();
        assert!(!section_root.join("box1").exists());
        assert!(section_root.join("box1_renamed").join("data").exists());
        assert!(!global_root.join("box1_renamed").exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_powershell_encoded_command_roundtrip() {
        let workdir = Path::new(r"E:\Projects\My 'App' (v2)\src");
        let cli = Path::new(r"C:\Program Files\NodeJS\claude.cmd");
        let encoded = build_powershell_encoded_command("box'1", "Claude", workdir, cli);
        assert!(!encoded.contains(' '));
        assert!(!encoded.contains('"'));
        let decoded = decode_base64_utf16le(&encoded);
        assert!(decoded.contains("WindowTitle = '[box''1] Claude'"));
        assert!(decoded.contains(r"Set-Location -LiteralPath 'E:\Projects\My ''App'' (v2)\src'"));
        assert!(decoded.contains(r"& 'C:\Program Files\NodeJS\claude.cmd'"));
    }

    #[test]
    fn test_cleanup_disabled_preset_and_removed_conflict_dir() {
        let tmp = make_temp_test_dir("cleanup_disabled");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();

        let u = host_home.to_string_lossy().into_owned();
        let initial_ini = format!(
            "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nWriteFilePath=%AppData%\\Cursor\r\nOpenFilePath={u}\\.cursor\\extensions\r\nOpenFilePath={u}\\.agents\r\nClosedFilePath=D:\\OS\\MacType\\*\r\n",
            sb_root.display()
        );
        fs::write(&ini, initial_ini).unwrap();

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
            removed_conflict_dll_dirs: vec![r"D:\OS\MacType".to_string()],
            chrome_exe: String::new(),
            enable_cdp_theme_daemon: false,
            protect_install_dirs: false,
            box_chrome_profiles: HashMap::new(),
            enabled_agents: vec!["antigravity".to_string()],
            custom_tool_paths: HashMap::new(),
            load_error: None,
        };

        let snap_before = get_sandbox_snapshot(&cfg);
        assert!(snap_before.managed[0].stale_removed_count >= 3);

        sync_all_sandboxes(&mut cfg, &cfg_file, None, "#00cc66", false).unwrap();
        assert!(cfg.removed_conflict_dll_dirs.is_empty());

        let lines = read_ini_lines_auto(&ini).unwrap();
        let (s, e) = find_section_bounds(&lines, "box1").unwrap();
        let sec = &lines[s..e];
        assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case(r"WriteFilePath=%AppData%\Cursor")));
        assert!(!sec.iter().any(|l| l.to_ascii_lowercase().contains(r"\.cursor\extensions")));
        assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case(r"ClosedFilePath=D:\OS\MacType\*")));
        // `.agents` is shared by antigravity too, so it must stay!
        assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(r"OpenFilePath={u}\.agents"))));

        let snap_after = get_sandbox_snapshot(&cfg);
        assert_eq!(snap_after.managed[0].issue_count(), 0);
        let _ = fs::remove_dir_all(&tmp);
    }
}

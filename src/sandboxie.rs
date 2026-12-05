use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::config::AppConfig;
use crate::winapi;

#[derive(Debug, Clone)]
pub struct SandboxInfo {
    pub name: String,
    pub border_color: String,
    pub account: String,
    pub running_pids: usize,
    pub shadow_count: usize,
    pub missing_count: usize,
    pub trailing_slash_count: usize,
    pub stale_removed_count: usize,
}

impl SandboxInfo {
    pub fn issue_count(&self) -> usize {
        self.missing_count + self.trailing_slash_count + self.shadow_count + self.stale_removed_count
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
        if self.running_pids > 0 {
            format!("运行中 ({})", self.running_pids)
        } else {
            "未启动".to_string()
        }
    }
}

#[derive(Debug, Clone)]
pub struct SyncResult {
    pub box_count: usize,
    pub locked_boxes: Vec<String>,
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
        r".gemini\antigravity\plugin_data",
        r".gemini\antigravity\sidecar_data",
        r".gemini\antigravity\theme-patch",
        r".gemini\antigravity\mcp",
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
        r".gemini\antigravity\conversations",
        r".gemini\antigravity\brain",
        r".gemini\antigravity\annotations",
        r".gemini\antigravity\conversation_summaries.db*",
        r".gemini\antigravity\agyhub_summaries_proto.pb",
        r".gemini\antigravity\plugin_data",
        r".gemini\antigravity\sidecar_data",
        r".gemini\antigravity\theme-patch",
        r".gemini\antigravity\mcp",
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
        r"%AppData%\Antigravity".to_string(),
        r"%AppData%\Antigravity IDE".to_string(),
        r"%LocalAppData%\Microsoft\Credentials".to_string(),
        r"%AppData%\Microsoft\Credentials".to_string(),
        r"%LocalAppData%\Temp\ag-theme-daemon-*".to_string(),
    ]
}

pub fn read_ini_lines_auto(ini_path: &Path) -> Result<Vec<String>, String> {
    let bytes = fs::read(ini_path)
        .map_err(|e| format!("读取 {} 失败: {e}", ini_path.display()))?;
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

pub fn write_ini_lines_safe(ini_path: &Path, lines: &[String]) -> Result<(), String> {
    let mut out = Vec::with_capacity(lines.len() * 48 + 3);
    // UTF-8 BOM so Sandboxie-Plus natively parses Chinese paths cleanly
    out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    let joined = lines.join("\r\n");
    out.extend_from_slice(joined.as_bytes());
    if !joined.ends_with("\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    fs::write(ini_path, out).map_err(|e| format!("写入 {} 失败: {e}", ini_path.display()))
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
        if let Some(first) = text.lines().next() {
            if let Ok(n) = first.trim().parse::<usize>() {
                return n;
            }
        }
    }
    0
}

pub fn stop_box_and_wait(cfg: &AppConfig, box_name: &str, timeout_ms: u64) {
    let start_exe = cfg.start_exe();
    if !start_exe.exists() {
        return;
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
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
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

pub fn get_sandbox_list(cfg: &AppConfig) -> Vec<SandboxInfo> {
    let ini_path = cfg.ini_path();
    let lines = match read_ini_lines_auto(&ini_path) {
        Ok(l) => l,
        Err(_) => return Vec::new(),
    };

    let mut section_order: Vec<String> = Vec::new();
    let mut section_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut current: Option<String> = None;

    for raw in lines {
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
    let shadow_checks = shadow_check_rel_paths();
    let has_mactype = Path::new(r"D:\OS\MacType").exists();

    let mut result = Vec::new();
    for name in section_order {
        if is_system_section(&name) {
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
        if !norm_set.contains("breakoutprocess=chrome.exe") {
            missing_count += 1;
        }
        if has_mactype && !norm_set.contains(r"closedfilepath=d:\os\mactype\*") {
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

        let mut shadow_count = 0usize;
        let box_user = Path::new(&cfg.sandbox_root_dir)
            .join(&name)
            .join(r"user\current");
        if box_user.exists() {
            for rel in shadow_checks {
                if box_user.join(rel).exists() {
                    shadow_count += 1;
                }
            }
        }

        let running_pids = get_box_running_pid_count(cfg, &name);

        let mut account = "未登录 / 待首次登录".to_string();
        let app_storage = box_user.join(r"AppData\Roaming\Antigravity\app_storage.json");
        if let Ok(raw) = fs::read_to_string(&app_storage) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')) {
                if let Some(u) = v
                    .get("agy.onboarding.lastLoginUsername")
                    .and_then(|x| x.as_str())
                {
                    if !u.trim().is_empty() {
                        account = u.trim().to_string();
                    }
                }
            }
        }

        result.push(SandboxInfo {
            name,
            border_color: color,
            account,
            running_pids,
            shadow_count,
            missing_count,
            trailing_slash_count,
            stale_removed_count,
        });
    }

    result
}

fn rescue_directory_non_destructive(src_dir: &Path, dst_dir: &Path) {
    if !src_dir.is_dir() {
        return;
    }
    let _ = fs::create_dir_all(dst_dir);
    let mut stack = vec![src_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(rel) = path.strip_prefix(src_dir) else {
                continue;
            };
            let dst = dst_dir.join(rel);
            if path.is_dir() {
                let _ = fs::create_dir_all(&dst);
                stack.push(path);
            } else if path.is_file() {
                let should_copy = match (fs::metadata(&path), fs::metadata(&dst)) {
                    (Ok(sm), Ok(dm)) => match (sm.modified(), dm.modified()) {
                        (Ok(st), Ok(dt)) => st > dt,
                        _ => false,
                    },
                    (Ok(_), Err(_)) => true,
                    _ => false,
                };
                if should_copy {
                    if let Some(parent) = dst.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let _ = fs::copy(&path, &dst);
                }
            }
        }
    }
}

fn find_section_bounds(lines: &[String], section: &str) -> Option<(usize, usize)> {
    let target = format!("[{section}]");
    let start = lines.iter().position(|l| l.trim().eq_ignore_ascii_case(&target))?;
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

    let bak_path = PathBuf::from(format!("{}.bak", ini_path.display()));
    let _ = fs::copy(&ini_path, &bak_path);

    let mut lines = read_ini_lines_auto(&ini_path)?;

    // 1. Ensure UseElectronWorkaround=y in [GlobalSettings]
    if let Some((g_start, g_end)) = find_section_bounds(&lines, "GlobalSettings") {
        let has_electron = lines[g_start + 1..g_end]
            .iter()
            .any(|l| l.trim().eq_ignore_ascii_case("UseElectronWorkaround=y"));
        if !has_electron {
            lines.insert(g_start + 1, "UseElectronWorkaround=y".to_string());
        }
    }

    // 1b. Suppress harmless SBIE2205 (WMI/ConsoleInit) and SBIE2189 (false-positive Chromium heuristic) popups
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

    // 2. Optionally append a new sandbox section
    if let Some(new_name) = new_box_name {
        let new_name = new_name.trim();
        if !new_name.is_empty() && find_section_bounds(&lines, new_name).is_none() {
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
    }

    // 3. Collect all non-system sandboxes
    let mut box_names: Vec<String> = Vec::new();
    for line in &lines {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') && t.len() >= 3 {
            let sec = &t[1..t.len() - 1];
            if !is_system_section(sec) {
                box_names.push(sec.to_string());
            }
        }
    }

    let mut req_entries: Vec<String> = vec![
        "UseFileDeleteV2=y".to_string(),
        "UseRegDeleteV2=y".to_string(),
        "AutoRecover=y".to_string(),
        "BoxNameTitle=y".to_string(),
        "OpenWPADEndpoint=y".to_string(),
    ];
    for p in required_open_paths(cfg) {
        req_entries.push(format!("OpenFilePath={p}"));
    }
    for p in required_write_paths(cfg) {
        req_entries.push(format!("WriteFilePath={p}"));
    }
    if Path::new(r"D:\OS\MacType").exists() {
        req_entries.push(r"ClosedFilePath=D:\OS\MacType\*".to_string());
    }
    req_entries.push("BreakoutProcess=chrome.exe".to_string());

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

    for box_name in &box_names {
        let Some((start_idx, mut end_idx)) = find_section_bounds(&lines, box_name) else {
            continue;
        };

        let mut seen_in_box: HashSet<String> = HashSet::new();
        let mut i = end_idx;
        while i > start_idx + 1 {
            i -= 1;
            let mut raw = lines[i].trim().to_string();

            if let Some(rest) = raw.strip_prefix("BorderColor=") {
                if rest.len() > 11 && is_valid_hex_color(&rest[..7]) && rest[7..].starts_with(",ttl,")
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
            if bad_keys.contains(nk.as_str()) || removed_keys.contains(&nk) {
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

    write_ini_lines_safe(&ini_path, &lines)?;

    if !cfg.removed_project_dirs.is_empty() {
        cfg.removed_project_dirs.clear();
        let _ = cfg.save(cfg_path);
    }

    // Rescue & clean stale shadowed copies of shared .gemini paths inside each sandbox
    let rescue_dirs = [
        r".gemini\config\projects",
        r".gemini\antigravity\conversations",
        r".gemini\antigravity\brain",
        r".gemini\antigravity\annotations",
    ];
    let shadow_all = shadow_check_rel_paths();
    let mut locked_boxes: Vec<String> = Vec::new();

    for box_name in &box_names {
        let box_user = Path::new(&cfg.sandbox_root_dir)
            .join(box_name)
            .join(r"user\current");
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

        // Never half-delete shadow copies while the sandbox is still running
        if get_box_running_pid_count(cfg, box_name) > 0 {
            locked_boxes.push(box_name.clone());
            continue;
        }

        for rel in rescue_dirs {
            let src = box_user.join(rel);
            let dst = Path::new(&cfg.user_home).join(rel);
            rescue_directory_non_destructive(&src, &dst);
        }

        let mut still_locked = false;
        for rel in shadow_all {
            let sb_path = box_user.join(rel);
            if sb_path.exists() {
                let _ = if sb_path.is_dir() {
                    fs::remove_dir_all(&sb_path)
                } else {
                    fs::remove_file(&sb_path)
                };
                if sb_path.exists() {
                    still_locked = true;
                }
            }
        }
        if still_locked {
            locked_boxes.push(box_name.clone());
        }
    }

    winapi::ensure_chrome_url_handlers();
    reload_sandboxie(cfg);

    Ok(SyncResult {
        box_count: box_names.len(),
        locked_boxes,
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

    let bak_path = PathBuf::from(format!("{}.bak", ini_path.display()));
    let _ = fs::copy(&ini_path, &bak_path);

    let mut lines = read_ini_lines_auto(&ini_path)?;
    let (start_idx, end_idx) = find_section_bounds(&lines, target_box)
        .ok_or_else(|| format!("未找到沙盒 [{target_box}]"))?;

    let renamed = renamed_box.trim();
    let do_rename = !renamed.is_empty() && !renamed.eq_ignore_ascii_case(target_box);
    if do_rename {
        if find_section_bounds(&lines, renamed).is_some() {
            return Err(format!("目标名称 [{renamed}] 已存在，请换一个名称。"));
        }
        stop_box_and_wait(cfg, target_box, 3500);
        let old_dir = Path::new(&cfg.sandbox_root_dir).join(target_box);
        let new_dir = Path::new(&cfg.sandbox_root_dir).join(renamed);
        if old_dir.exists() {
            if new_dir.exists() {
                return Err(format!("沙盒数据目录已存在: {}", new_dir.display()));
            }
            fs::rename(&old_dir, &new_dir)
                .map_err(|e| format!("重命名沙盒目录失败 (请确认该沙盒进程已完全退出): {e}"))?;
        }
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

    write_ini_lines_safe(&ini_path, &lines)?;
    sync_all_sandboxes(cfg, cfg_path, None, new_color, false)
}

pub fn remove_existing_sandbox(
    cfg: &AppConfig,
    target_box: &str,
    also_delete_files: bool,
) -> Result<(), String> {
    let ini_path = cfg.ini_path();
    if !ini_path.exists() {
        return Err(format!("找不到 Sandboxie.ini: {}", ini_path.display()));
    }

    let bak_path = PathBuf::from(format!("{}.bak", ini_path.display()));
    let _ = fs::copy(&ini_path, &bak_path);

    stop_box_and_wait(cfg, target_box, 3500);

    let mut lines = read_ini_lines_auto(&ini_path)?;
    if let Some((start_idx, end_idx)) = find_section_bounds(&lines, target_box) {
        lines.drain(start_idx..end_idx);
    }
    remove_box_from_grouping(&mut lines, target_box);

    write_ini_lines_safe(&ini_path, &lines)?;
    reload_sandboxie(cfg);

    if also_delete_files {
        let data_dir = Path::new(&cfg.sandbox_root_dir).join(target_box);
        if data_dir.exists() {
            fs::remove_dir_all(&data_dir).map_err(|e| {
                format!(
                    "配置已删除，但数据目录仍有文件被占用未能完全删除 ({}): {e}",
                    data_dir.display()
                )
            })?;
        }
    }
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

    let agent_exe = cfg.resolve_agent_exe();
    let ide_exe = PathBuf::from(&cfg.ide_exe);

    if matches!(mode, LaunchMode::Agent | LaunchMode::Both) {
        if !agent_exe.exists() {
            return Err(format!("找不到 Antigravity Agent: {}", agent_exe.display()));
        }
        Command::new(&start_exe)
            .args([
                format!("/box:{box_name}"),
                agent_exe.to_string_lossy().into_owned(),
                "--no-sandbox".to_string(),
                "--remote-debugging-port=0".to_string(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动 Agent 失败: {e}"))?;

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

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn test_ini_sync_create_rename_delete() {
        let tmp = std::env::temp_dir().join("ag_box_mgr_rust_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&sb_root).unwrap();

        fs::write(
            &ini,
            "[GlobalSettings]\r\nFileRootPath=D:\\SB\\%SANDBOX%\r\n\r\n[UserSettings_1234]\r\nBoxGrouping=:DefaultBox,box1\r\n\r\n[DefaultBox]\r\nEnabled=y\r\n\r\n[box1]\r\nEnabled=y\r\nBorderColor=#ff00ff,ttl,6,192,in,6\r\nFakeAdminRights=y\r\nOpenFilePath=E:\\Projects\\\r\nOpenFilePath=E:\\OldRemoved\\\r\n",
        )
        .unwrap();

        let mut cfg = AppConfig {
            user_home: tmp.join("home").to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            ide_exe: String::new(),
            agent_candidates: vec![],
            project_dirs: vec![r"E:\Projects".to_string(), r"E:\中文项目".to_string()],
            removed_project_dirs: vec![r"E:\OldRemoved".to_string()],
        };

        // Sync + create box2
        let res = sync_all_sandboxes(&mut cfg, &cfg_file, Some("box2"), "#3399ff", false).unwrap();
        assert_eq!(res.box_count, 2);

        let lines = read_ini_lines_auto(&ini).unwrap();
        assert!(lines.iter().any(|l| l == "UseElectronWorkaround=y"));
        assert!(lines.iter().any(|l| l == "SbieCtrl_HideMessage=2205"));
        assert!(lines.iter().any(|l| l == "SbieCtrl_HideMessage=2189"));
        assert!(lines.iter().any(|l| l == "BorderColor=#ff00ff,ttl"));
        assert!(lines.iter().any(|l| l == r"OpenFilePath=E:\Projects"));
        assert!(lines.iter().any(|l| l == r"OpenFilePath=E:\中文项目"));
        assert!(!lines.iter().any(|l| l == "FakeAdminRights=y"));
        assert!(!lines.iter().any(|l| l.contains("OldRemoved")));
        assert!(lines.iter().any(|l| l == "[box2]"));
        assert!(lines.iter().any(|l| l.contains("box2") && l.starts_with("BoxGrouping=")));

        // Rename box2 -> box2_new + color change
        update_existing_sandbox(&mut cfg, &cfg_file, "box2", "box2_new", "#ff9900").unwrap();
        let lines2 = read_ini_lines_auto(&ini).unwrap();
        assert!(lines2.iter().any(|l| l == "[box2_new]"));
        assert!(!lines2.iter().any(|l| l == "[box2]"));
        assert!(lines2.iter().any(|l| l == "BorderColor=#ff9900,ttl"));

        // Delete box2_new
        remove_existing_sandbox(&cfg, "box2_new", false).unwrap();
        let lines3 = read_ini_lines_auto(&ini).unwrap();
        assert!(!lines3.iter().any(|l| l == "[box2_new]"));

        let _ = fs::remove_dir_all(&tmp);
    }
}

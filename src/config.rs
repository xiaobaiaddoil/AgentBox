use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agents::{self, BUILTIN_PRESETS};
use crate::winapi;

#[derive(Debug, Clone)]
pub struct ChromeProfileInfo {
    pub dir_name: String,
    pub display_name: String,
    pub user_email: String,
}

impl ChromeProfileInfo {
    pub fn label(&self) -> String {
        if self.user_email.is_empty() {
            format!("{} ({})", self.dir_name, self.display_name)
        } else {
            format!(
                "{} ({} · {})",
                self.dir_name, self.display_name, self.user_email
            )
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    #[serde(default = "default_user_home")]
    pub user_home: String,
    #[serde(default = "default_sandboxie_dir")]
    pub sandboxie_dir: String,
    #[serde(default = "default_sandbox_root_dir")]
    pub sandbox_root_dir: String,
    #[serde(default = "default_ide_exe")]
    pub ide_exe: String,
    #[serde(default = "default_agent_candidates")]
    pub agent_candidates: Vec<String>,
    #[serde(default)]
    pub project_dirs: Vec<String>,
    #[serde(default)]
    pub removed_project_dirs: Vec<String>,

    /// Explicit allowlist of managed sandboxes.
    /// `None` means legacy config before allowlist migration (will migrate existing non-system boxes once).
    #[serde(default)]
    pub managed_boxes: Option<Vec<String>>,

    /// Conflict DLL directories blocked inside managed sandboxes via ClosedFilePath=<dir>\*
    #[serde(default = "default_conflict_dll_dirs")]
    pub conflict_dll_dirs: Vec<String>,

    #[serde(default)]
    pub removed_conflict_dll_dirs: Vec<String>,

    /// Detected/configured Chrome executable path
    #[serde(default = "default_chrome_exe")]
    pub chrome_exe: String,

    /// Optional toggle for launching Antigravity Agent with `--remote-debugging-port=0` + theme daemon
    #[serde(default = "default_true")]
    pub enable_cdp_theme_daemon: bool,

    /// Mark GUI Agent/IDE install directories as ReadFilePath to prevent sandbox-private auto-update copies
    #[serde(default = "default_true")]
    pub protect_install_dirs: bool,

    /// Per-box Chrome profile directory name (e.g., "Default", "Profile 14")
    #[serde(default)]
    pub box_chrome_profiles: HashMap<String, String>,

    /// v2: Enabled AI Agent preset IDs (defaults to `["antigravity"]` when upgrading from v1 config.json
    /// so existing sandboxes stay 100% compatible without unexpected rule diffs).
    #[serde(default = "default_legacy_enabled_agents")]
    pub enabled_agents: Vec<String>,

    /// v2: Optional custom executable path overrides keyed by target_id (`cursor`, `windsurf`, `claude_cli`, `codex_cli`, `gemini_cli`, etc.)
    #[serde(default)]
    pub custom_tool_paths: HashMap<String, String>,

    /// Set when existing config.json failed to parse; prevents silent overwrite on save.
    #[serde(skip)]
    pub load_error: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_legacy_enabled_agents() -> Vec<String> {
    vec!["antigravity".to_string()]
}

fn default_fresh_enabled_agents(user_home: &str) -> Vec<String> {
    let mut detected = Vec::new();
    for preset in BUILTIN_PRESETS {
        let any_installed = preset
            .targets
            .iter()
            .any(|t| agents::auto_detect_target_path(t.id, user_home).is_some());
        if any_installed {
            detected.push(preset.id.to_string());
        }
    }
    if detected.is_empty() {
        detected.push("antigravity".to_string());
    }
    detected
}

fn default_user_home() -> String {
    std::env::var("USERPROFILE").unwrap_or_default()
}

fn default_sandboxie_dir() -> String {
    let candidates = [
        r"D:\Program Files\Sandboxie-Plus",
        r"C:\Program Files\Sandboxie-Plus",
    ];
    for c in candidates {
        if Path::new(c).exists() {
            return c.to_string();
        }
    }
    r"C:\Program Files\Sandboxie-Plus".to_string()
}

fn default_sandbox_root_dir() -> String {
    let candidates = [r"D:\Program Files\Sandbox", r"C:\Sandbox"];
    for c in candidates {
        if Path::new(c).exists() {
            return c.to_string();
        }
    }
    r"C:\Sandbox".to_string()
}

fn default_ide_exe() -> String {
    let home = default_user_home();
    agents::auto_detect_target_path("ag_ide", &home)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn default_agent_candidates() -> Vec<String> {
    let mut out = Vec::new();
    let home = default_user_home();
    if !home.is_empty() {
        out.push(format!(
            r"{home}\AppData\Local\Programs\antigravity\Antigravity.exe"
        ));
    }
    out
}

fn default_conflict_dll_dirs() -> Vec<String> {
    let candidates = [
        r"D:\OS\MacType",
        r"C:\Program Files\MacType",
        r"C:\Program Files (x86)\MacType",
    ];
    let mut out = Vec::new();
    for c in candidates {
        if Path::new(c).exists() {
            out.push(c.to_string());
        }
    }
    out
}

fn default_chrome_exe() -> String {
    winapi::detect_chrome_exe().unwrap_or_default()
}

impl Default for AppConfig {
    fn default() -> Self {
        let user_home = default_user_home();
        let enabled_agents = default_fresh_enabled_agents(&user_home);
        Self {
            user_home,
            sandboxie_dir: default_sandboxie_dir(),
            sandbox_root_dir: default_sandbox_root_dir(),
            ide_exe: default_ide_exe(),
            agent_candidates: default_agent_candidates(),
            project_dirs: Vec::new(),
            removed_project_dirs: Vec::new(),
            managed_boxes: None,
            conflict_dll_dirs: default_conflict_dll_dirs(),
            removed_conflict_dll_dirs: Vec::new(),
            chrome_exe: default_chrome_exe(),
            enable_cdp_theme_daemon: true,
            protect_install_dirs: true,
            box_chrome_profiles: HashMap::new(),
            enabled_agents,
            custom_tool_paths: HashMap::new(),
            load_error: None,
        }
    }
}

impl AppConfig {
    pub fn load(path: &Path, user_home_override: Option<&str>) -> Self {
        let mut cfg = if path.exists() {
            match fs::read_to_string(path) {
                Ok(raw) => {
                    let trimmed = raw.trim_start_matches('\u{feff}');
                    match serde_json::from_str::<AppConfig>(trimmed) {
                        Ok(parsed) => parsed,
                        Err(parse_err) => {
                            let ts = winapi::local_timestamp_compact();
                            let backup_path =
                                PathBuf::from(format!("{}.corrupt-{ts}", path.display()));
                            let bak_note = match fs::copy(path, &backup_path) {
                                Ok(_) => format!("已自动备份原文件至 {}", backup_path.display()),
                                Err(be) => format!("备份原文件失败: {be}"),
                            };
                            let mut def = Self::default();
                            def.load_error = Some(format!(
                                "config.json 解析失败 ({parse_err})。{bak_note}。为防止覆盖你的原配置，已禁止自动保存；请修复原文件或在界面中主动选择重置。"
                            ));
                            def
                        }
                    }
                }
                Err(io_err) => {
                    let mut def = Self::default();
                    def.load_error = Some(format!(
                        "读取 config.json 失败 ({io_err})。为防止覆盖原配置，已禁止自动保存。"
                    ));
                    def
                }
            }
        } else {
            Self::default()
        };

        if cfg.user_home.trim().is_empty() {
            cfg.user_home = default_user_home();
        }
        if let Some(u) = user_home_override {
            if !u.trim().is_empty() {
                cfg.user_home = u.trim().to_string();
            }
        }
        if cfg.chrome_exe.trim().is_empty() {
            cfg.chrome_exe = default_chrome_exe();
        }
        if cfg.enabled_agents.is_empty() {
            cfg.enabled_agents.push("antigravity".to_string());
        }
        cfg
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(ref err) = self.load_error {
            return Err(format!("配置处于损坏保护状态，拒绝覆盖保存：{err}"));
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化 config.json 失败: {e}"))?;
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp_path = PathBuf::from(format!("{}.tmp.{}", path.display(), std::process::id()));
        {
            let mut f = fs::File::create(&tmp_path)
                .map_err(|e| format!("创建临时配置文件失败: {e}"))?;
            f.write_all(json.as_bytes())
                .map_err(|e| format!("写入临时配置文件失败: {e}"))?;
            let _ = f.sync_all();
        }
        if let Err(e) = winapi::atomic_replace_file(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("保存 config.json 失败: {e}"));
        }
        Ok(())
    }

    pub fn is_agent_enabled(&self, preset_id: &str) -> bool {
        self.enabled_agents
            .iter()
            .any(|id| id.eq_ignore_ascii_case(preset_id))
    }

    pub fn set_agent_enabled(&mut self, preset_id: &str, enabled: bool) {
        if enabled {
            if !self.is_agent_enabled(preset_id) {
                self.enabled_agents.push(preset_id.to_string());
            }
        } else {
            self.enabled_agents
                .retain(|id| !id.eq_ignore_ascii_case(preset_id));
        }
    }

    pub fn is_box_managed(&self, box_name: &str) -> bool {
        match &self.managed_boxes {
            Some(list) => list.iter().any(|b| b.eq_ignore_ascii_case(box_name)),
            None => false,
        }
    }

    pub fn add_managed_box(&mut self, box_name: &str) {
        let name = box_name.trim();
        if name.is_empty() {
            return;
        }
        let list = self.managed_boxes.get_or_insert_with(Vec::new);
        if !list.iter().any(|b| b.eq_ignore_ascii_case(name)) {
            list.push(name.to_string());
        }
    }

    pub fn remove_managed_box(&mut self, box_name: &str) {
        if let Some(ref mut list) = self.managed_boxes {
            list.retain(|b| !b.eq_ignore_ascii_case(box_name));
        }
        let keys_to_remove: Vec<String> = self
            .box_chrome_profiles
            .keys()
            .filter(|k| k.eq_ignore_ascii_case(box_name))
            .cloned()
            .collect();
        for k in keys_to_remove {
            self.box_chrome_profiles.remove(&k);
        }
    }

    pub fn rename_managed_box(&mut self, old_name: &str, new_name: &str) {
        if let Some(ref mut list) = self.managed_boxes {
            let mut found = false;
            for item in list.iter_mut() {
                if item.eq_ignore_ascii_case(old_name) {
                    *item = new_name.to_string();
                    found = true;
                }
            }
            if !found {
                list.push(new_name.to_string());
            }
        }
        let old_key = self
            .box_chrome_profiles
            .keys()
            .find(|k| k.eq_ignore_ascii_case(old_name))
            .cloned();
        if let Some(k) = old_key {
            if let Some(val) = self.box_chrome_profiles.remove(&k) {
                self.box_chrome_profiles.insert(new_name.to_string(), val);
            }
        }
    }

    pub fn get_box_chrome_profile(&self, box_name: &str) -> Option<&str> {
        self.box_chrome_profiles
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(box_name))
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
    }

    pub fn set_box_chrome_profile(&mut self, box_name: &str, profile_dir: Option<&str>) {
        let keys_to_remove: Vec<String> = self
            .box_chrome_profiles
            .keys()
            .filter(|k| k.eq_ignore_ascii_case(box_name))
            .cloned()
            .collect();
        for k in keys_to_remove {
            self.box_chrome_profiles.remove(&k);
        }
        if let Some(p) = profile_dir {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                self.box_chrome_profiles
                    .insert(box_name.to_string(), trimmed.to_string());
            }
        }
    }

    pub fn ini_path(&self) -> PathBuf {
        Path::new(&self.sandboxie_dir).join("Sandboxie.ini")
    }

    pub fn start_exe(&self) -> PathBuf {
        Path::new(&self.sandboxie_dir).join("Start.exe")
    }

    pub fn sandman_exe(&self) -> PathBuf {
        Path::new(&self.sandboxie_dir).join("SandMan.exe")
    }

    pub fn resolve_agent_exe(&self) -> PathBuf {
        for cand in &self.agent_candidates {
            let trimmed = cand.trim();
            if !trimmed.is_empty() && Path::new(trimmed).exists() {
                return PathBuf::from(trimmed);
            }
        }
        let fallback = Path::new(&self.user_home)
            .join(r"AppData\Local\Programs\antigravity\Antigravity.exe");
        if fallback.exists() {
            return fallback;
        }
        if let Some(first) = self.agent_candidates.first() {
            if !first.trim().is_empty() {
                return PathBuf::from(first.trim());
            }
        }
        fallback
    }

    /// Resolves the executable/wrapper path for any `LaunchTargetSpec` (`ag_agent`, `ag_ide`, `cursor`, `windsurf`, `claude_cli`, `codex_cli`, `gemini_cli`).
    pub fn resolve_target_exe(&self, target_id: &str) -> Option<PathBuf> {
        if let Some(custom) = self.custom_tool_paths.get(target_id) {
            let trimmed = custom.trim();
            if !trimmed.is_empty() && Path::new(trimmed).is_file() {
                return Some(PathBuf::from(trimmed));
            }
        }
        match target_id {
            "ag_agent" => {
                let p = self.resolve_agent_exe();
                if p.is_file() {
                    return Some(p);
                }
            }
            "ag_ide" => {
                let trimmed = self.ide_exe.trim();
                if !trimmed.is_empty() && Path::new(trimmed).is_file() {
                    return Some(PathBuf::from(trimmed));
                }
            }
            _ => {}
        }
        agents::auto_detect_target_path(target_id, &self.user_home)
    }

    pub fn default_cli_workdir(&self) -> PathBuf {
        for d in &self.project_dirs {
            let trimmed = d.trim();
            if !trimmed.is_empty() && Path::new(trimmed).is_dir() {
                return PathBuf::from(trimmed);
            }
        }
        if !self.user_home.trim().is_empty() && Path::new(&self.user_home).is_dir() {
            return PathBuf::from(&self.user_home);
        }
        PathBuf::from(".")
    }
}

pub fn list_chrome_profiles(user_home: &str) -> Vec<ChromeProfileInfo> {
    let local_state =
        Path::new(user_home).join(r"AppData\Local\Google\Chrome\User Data\Local State");
    let Ok(raw) = fs::read_to_string(&local_state) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}'))
    else {
        return Vec::new();
    };
    let Some(cache) = val
        .get("profile")
        .and_then(|p| p.get("info_cache"))
        .and_then(|c| c.as_object())
    else {
        return Vec::new();
    };
    let mut out: Vec<ChromeProfileInfo> = cache
        .iter()
        .map(|(dir, obj)| ChromeProfileInfo {
            dir_name: dir.clone(),
            display_name: obj
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            user_email: obj
                .get("user_name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        })
        .collect();
    out.sort_by(|a, b| a.dir_name.cmp(&b.dir_name));
    out
}

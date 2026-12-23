use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agents::{self, BUILTIN_PRESETS};
use crate::winapi;

pub(crate) fn is_absolute_windows_dir(path: &str) -> bool {
    Path::new(path).is_absolute()
}

fn normalize_case_insensitive_map_keys(map: &mut HashMap<String, String>, managed: &[String]) {
    // Prefer the managed spelling, then the lexicographically first key.
    let mut keys: Vec<_> = map.keys().cloned().collect();
    keys.sort_by_cached_key(|key| (!managed.contains(key), key.clone()));
    let mut seen = std::collections::HashSet::new();
    for key in keys {
        if !seen.insert(key.to_ascii_lowercase()) {
            map.remove(&key);
        }
    }
}

fn normalize_abs_config_path(path: &Path) -> Option<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let s = abs
        .to_string_lossy()
        .replace('/', "\\")
        .trim_start_matches(r"\\?\")
        .to_string();
    if s.is_empty() {
        None
    } else {
        Some(PathBuf::from(s))
    }
}

#[derive(Debug, Clone)]
pub struct ChromeProfileInfo {
    pub dir_name: String,
    pub display_name: String,
    pub user_email: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeExtensionInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub update_url: String,
    pub has_local_settings: bool,
    pub has_sync_settings: bool,
    pub has_indexed_db: bool,
}

impl ChromeExtensionInfo {
    pub fn is_web_store(&self) -> bool {
        let lower = self.update_url.trim().to_ascii_lowercase();
        lower.starts_with("https://clients2.google.com/service/update2/crx")
            || lower.starts_with("http://clients2.google.com/service/update2/crx")
    }

    pub fn has_any_data(&self) -> bool {
        self.has_local_settings || self.has_sync_settings || self.has_indexed_db
    }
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexAuthProfileInfo {
    pub id: String,
    pub account_display: String,
    pub file_path: PathBuf,
}

pub fn validate_codex_profile_display_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("账号名称不能为空".to_string());
    }
    if trimmed.chars().count() > 48 {
        return Err("账号名称不能超过 48 个字符".to_string());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("账号名称不能包含控制字符或换行符".to_string());
    }
    Ok(trimmed.to_string())
}

impl CodexAuthProfileInfo {
    pub fn display_name<'a>(&'a self, cfg: &'a AppConfig) -> &'a str {
        cfg.get_codex_profile_display_name(&self.id)
    }

    pub fn label_with_cfg(&self, cfg: &AppConfig) -> String {
        let name = self.display_name(cfg);
        if self.account_display.is_empty() {
            name.to_string()
        } else {
            format!("{name} ({})", self.account_display)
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

    /// Legacy v1 fields: deserialized once for lossless migration into `custom_tool_paths`, never written back.
    #[serde(default, skip_serializing, rename = "ideExe")]
    pub(crate) legacy_ide_exe: String,
    #[serde(default, skip_serializing, rename = "agentCandidates")]
    pub(crate) legacy_agent_candidates: Vec<String>,

    /// Legacy directory rule fields: deserialized once and moved into `removed_*` queues so the next
    /// sync strips orphaned rules from `Sandboxie.ini`, then omitted from `config.json` once cleared.
    #[serde(default, skip_serializing, rename = "projectDirs")]
    pub(crate) legacy_project_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) removed_project_dirs: Vec<String>,

    /// Explicit allowlist of managed sandboxes.
    /// `None` means legacy config before allowlist migration (will migrate existing non-system boxes once).
    #[serde(default)]
    pub managed_boxes: Option<Vec<String>>,

    #[serde(default, skip_serializing, rename = "conflictDllDirs")]
    pub(crate) legacy_conflict_dll_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) removed_conflict_dll_dirs: Vec<String>,

    /// Per-sandbox default working directory for CLI terminal launches (defaults to `user_home` when unset).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub box_cli_workdirs: HashMap<String, String>,

    /// Detected/configured Chrome executable path
    #[serde(default = "default_chrome_exe")]
    pub chrome_exe: String,

    /// Optional toggle for launching Antigravity Agent with `--remote-debugging-port=0` + theme daemon
    #[serde(default = "default_false")]
    pub enable_cdp_theme_daemon: bool,

    /// Hide the main window to the system tray when closing.
    #[serde(default = "default_close_to_tray")]
    pub close_to_tray: bool,

    /// Per-box Chrome profile directory name (e.g., "Default", "Profile 14")
    #[serde(default)]
    pub box_chrome_profiles: HashMap<String, String>,

    /// Source Chrome profile used as extension & extension-data template (defaults to "Default")
    #[serde(default = "default_chrome_ext_source_profile")]
    pub chrome_ext_source_profile: String,

    /// Checked Chrome extension IDs to register (additive-only HKCU) and/or sync extension data
    #[serde(default)]
    pub chrome_shared_extension_ids: Vec<String>,

    /// Per-box Codex auth profile binding (`"@host"` for host snapshot sync, or a profile ID in the managed Codex vault)
    #[serde(default)]
    pub box_codex_auth_profiles: HashMap<String, String>,

    /// Host Codex auth profile ID currently applied/tracked for `%USERPROFILE%\.codex\auth.json`
    #[serde(default)]
    pub host_codex_auth_profile: Option<String>,

    /// Optional custom display names for Codex auth profiles, keyed by profile ID.
    /// Underlying `<profile_id>.json` files and sandbox binding markers stay unchanged.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub codex_profile_names: HashMap<String, String>,

    /// v2: Enabled AI Agent preset IDs (defaults to `["antigravity"]` when upgrading from v1 config.json
    /// so existing sandboxes stay 100% compatible without unexpected rule diffs).
    #[serde(default = "default_legacy_enabled_agents")]
    pub enabled_agents: Vec<String>,

    /// v2: Optional custom executable path overrides keyed by target_id (`ag_agent`, `ag_ide`, `cursor`, `windsurf`, `claude_cli`, `gpt_desktop`, `codex_cli`, `gemini_cli`, etc.)
    #[serde(default)]
    pub custom_tool_paths: HashMap<String, String>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub managed_install_dir_history: Vec<String>,

    /// Set when existing config.json failed to parse; prevents silent overwrite on save.
    #[serde(skip)]
    pub load_error: Option<String>,

    /// Verified backup path created when corrupt config.json was loaded (if any).
    #[serde(skip)]
    pub load_backup_path: Option<PathBuf>,

    /// Active config.json path used when generating exact host ReadFilePath protection rules.
    #[serde(skip)]
    pub config_file_path: Option<PathBuf>,
}

fn default_false() -> bool {
    false
}

fn default_close_to_tray() -> bool {
    true
}

fn default_chrome_ext_source_profile() -> String {
    "Default".to_string()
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

pub(crate) fn detect_mactype_dll_dirs() -> Vec<String> {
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
            legacy_ide_exe: String::new(),
            legacy_agent_candidates: Vec::new(),
            legacy_project_dirs: Vec::new(),
            removed_project_dirs: Vec::new(),
            managed_boxes: None,
            legacy_conflict_dll_dirs: Vec::new(),
            removed_conflict_dll_dirs: Vec::new(),
            box_cli_workdirs: HashMap::new(),
            chrome_exe: default_chrome_exe(),
            enable_cdp_theme_daemon: false,
            close_to_tray: default_close_to_tray(),
            box_chrome_profiles: HashMap::new(),
            chrome_ext_source_profile: default_chrome_ext_source_profile(),
            chrome_shared_extension_ids: Vec::new(),
            box_codex_auth_profiles: HashMap::new(),
            host_codex_auth_profile: None,
            codex_profile_names: HashMap::new(),
            enabled_agents,
            custom_tool_paths: HashMap::new(),
            managed_install_dir_history: Vec::new(),
            load_error: None,
            load_backup_path: None,
            config_file_path: None,
        }
    }
}

fn create_corrupt_config_backup(path: &Path) -> Result<PathBuf, String> {
    let ts = winapi::local_timestamp_compact();
    let mut backup_path = PathBuf::from(format!("{}.corrupt-{ts}", path.display()));
    let mut seq = 1usize;
    while backup_path.exists() {
        backup_path = PathBuf::from(format!("{}.corrupt-{ts}-{seq}", path.display()));
        seq += 1;
    }
    fs::copy(path, &backup_path).map_err(|e| format!("备份原配置文件失败: {e}"))?;
    Ok(backup_path)
}

impl AppConfig {
    pub fn load(path: &Path, user_home_override: Option<&str>) -> Self {
        Self::load_with_backup(path, user_home_override, true)
    }

    pub fn load_with_backup(
        path: &Path,
        user_home_override: Option<&str>,
        create_corrupt_backup: bool,
    ) -> Self {
        let mut cfg = if path.exists() {
            match fs::read_to_string(path) {
                Ok(raw) => {
                    let trimmed = raw.trim_start_matches('\u{feff}');
                    match serde_json::from_str::<AppConfig>(trimmed) {
                        Ok(parsed) => parsed,
                        Err(parse_err) => {
                            let mut def = Self::default();
                            let bak_note = if create_corrupt_backup {
                                match create_corrupt_config_backup(path) {
                                    Ok(backup_path) => {
                                        let note = format!(
                                            "已自动备份原文件至 {}",
                                            backup_path.display()
                                        );
                                        def.load_backup_path = Some(backup_path);
                                        note
                                    }
                                    Err(be) => {
                                        format!("注意：{be}（当前尚未成功备份原文件）")
                                    }
                                }
                            } else {
                                "后台刷新未创建新备份；若选择重置，程序会先现场备份原文件再覆盖"
                                    .to_string()
                            };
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
            Self {
                managed_boxes: Some(Vec::new()),
                ..Self::default()
            }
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
        cfg.migrate_legacy_fields();
        normalize_case_insensitive_map_keys(
            &mut cfg.box_cli_workdirs,
            cfg.managed_boxes.as_deref().unwrap_or_default(),
        );
        cfg.config_file_path = normalize_abs_config_path(path);
        cfg
    }

    pub(crate) fn migrate_legacy_fields(&mut self) {
        let push_unique = |dst: &mut Vec<String>, raw: String| {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !dst.iter().any(|d| d.eq_ignore_ascii_case(trimmed)) {
                dst.push(trimmed.to_string());
            }
        };
        for dir in std::mem::take(&mut self.legacy_project_dirs) {
            push_unique(&mut self.removed_project_dirs, dir);
        }
        for dir in std::mem::take(&mut self.legacy_conflict_dll_dirs) {
            push_unique(&mut self.removed_conflict_dll_dirs, dir);
        }

        let norm = |p: &Path| {
            p.to_string_lossy()
                .replace('/', "\\")
                .trim()
                .trim_end_matches('\\')
                .to_ascii_lowercase()
        };

        let legacy_ide = std::mem::take(&mut self.legacy_ide_exe);
        let ide_trimmed = legacy_ide.trim();
        if !self.custom_tool_paths.contains_key("ag_ide")
            && !ide_trimmed.is_empty()
            && Path::new(ide_trimmed).is_file()
        {
            let auto = agents::auto_detect_target_path("ag_ide", &self.user_home);
            if auto.as_deref().map(&norm) != Some(norm(Path::new(ide_trimmed))) {
                self.custom_tool_paths
                    .insert("ag_ide".to_string(), ide_trimmed.to_string());
            }
        }

        let legacy_agents = std::mem::take(&mut self.legacy_agent_candidates);
        if !self.custom_tool_paths.contains_key("ag_agent") {
            if let Some(found) = legacy_agents
                .into_iter()
                .map(|s| s.trim().to_string())
                .find(|s| !s.is_empty() && Path::new(s).is_file())
            {
                let auto = agents::auto_detect_target_path("ag_agent", &self.user_home);
                if auto.as_deref().map(&norm) != Some(norm(Path::new(&found))) {
                    self.custom_tool_paths.insert("ag_agent".to_string(), found);
                }
            }
        }
    }

    /// Safely resets a corrupt config.json: guarantees a verified backup of the existing file
    /// exists on disk BEFORE writing defaults, and never mutates caller state on failure.
    pub fn reset_corrupt_config_safely(
        path: &Path,
        existing_backup: Option<&Path>,
    ) -> Result<(Self, Option<PathBuf>), String> {
        let verified_backup = if path.exists() {
            if let Some(bak) = existing_backup.filter(|p| p.is_file()) {
                Some(bak.to_path_buf())
            } else {
                Some(create_corrupt_config_backup(path)?)
            }
        } else {
            None
        };
        let fresh = Self {
            managed_boxes: Some(Vec::new()),
            config_file_path: normalize_abs_config_path(path),
            ..Self::default()
        };
        fresh.save(path)?;
        Ok((fresh, verified_backup))
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(ref err) = self.load_error {
            return Err(format!("配置处于损坏保护状态，拒绝覆盖保存：{err}"));
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化 config.json 失败: {e}"))?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("创建配置目录失败 ({}): {e}", parent.display()))?;
            }
        }
        let (tmp_path, mut f) = winapi::create_unique_temp_file(path)
            .map_err(|e| format!("创建临时配置文件失败: {e}"))?;
        if let Err(e) = f.write_all(json.as_bytes()) {
            drop(f);
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("写入临时配置文件失败: {e}"));
        }
        let _ = f.sync_all();
        drop(f);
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
        if crate::sandboxie::is_internal_codex_login_box(box_name) {
            return false;
        }
        match &self.managed_boxes {
            Some(list) => list.iter().any(|b| b.eq_ignore_ascii_case(box_name)),
            None => false,
        }
    }

    pub fn add_managed_box(&mut self, box_name: &str) {
        let name = box_name.trim();
        if name.is_empty() || crate::sandboxie::is_internal_codex_login_box(name) {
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
        let codex_keys_to_remove: Vec<String> = self
            .box_codex_auth_profiles
            .keys()
            .filter(|k| k.eq_ignore_ascii_case(box_name))
            .cloned()
            .collect();
        for k in codex_keys_to_remove {
            self.box_codex_auth_profiles.remove(&k);
        }
        self.box_cli_workdirs.retain(|key, _| !key.eq_ignore_ascii_case(box_name));
    }

    pub fn rename_managed_box(&mut self, old_name: &str, new_name: &str) {
        if crate::sandboxie::is_internal_codex_login_box(old_name)
            || crate::sandboxie::is_internal_codex_login_box(new_name)
        {
            return;
        }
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
        let old_codex_key = self
            .box_codex_auth_profiles
            .keys()
            .find(|k| k.eq_ignore_ascii_case(old_name))
            .cloned();
        if let Some(k) = old_codex_key {
            if let Some(val) = self.box_codex_auth_profiles.remove(&k) {
                self.box_codex_auth_profiles
                    .insert(new_name.to_string(), val);
            }
        }
        let workdir = self.get_box_cli_workdir(old_name).map(str::to_owned);
        self.set_box_cli_workdir(old_name, None);
        self.set_box_cli_workdir(new_name, workdir.as_deref());
    }

    pub fn get_box_chrome_profile(&self, box_name: &str) -> Option<&str> {
        self.box_chrome_profiles
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(box_name))
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
    }

    pub fn set_box_chrome_profile(&mut self, box_name: &str, profile_dir: Option<&str>) {
        if crate::sandboxie::is_internal_codex_login_box(box_name) {
            return;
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
        if let Some(p) = profile_dir {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                self.box_chrome_profiles
                    .insert(box_name.to_string(), trimmed.to_string());
            }
        }
    }

    pub fn codex_auth_profiles_dir(&self) -> PathBuf {
        Path::new(&self.user_home).join(r"AppData\Local\AgentBox\codex_auth_profiles")
    }

    pub fn codex_login_owner_path(&self) -> PathBuf {
        Path::new(&self.user_home).join(r"AppData\Local\AgentBox\codex_login_box_owner.json")
    }

    pub fn codex_login_browser_root(&self) -> PathBuf {
        Path::new(&self.user_home).join(r"AppData\Local\AgentBox\codex_login_browser")
    }

    pub fn pending_vault_codex_login_path(&self) -> PathBuf {
        Path::new(&self.user_home).join(r"AppData\Local\AgentBox\pending_vault_codex_login.json")
    }

    pub fn get_box_codex_auth_profile(&self, box_name: &str) -> Option<&str> {
        self.box_codex_auth_profiles
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(box_name))
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
    }

    pub fn set_box_codex_auth_profile(&mut self, box_name: &str, profile: Option<&str>) {
        if crate::sandboxie::is_internal_codex_login_box(box_name) {
            return;
        }
        let keys_to_remove: Vec<String> = self
            .box_codex_auth_profiles
            .keys()
            .filter(|k| k.eq_ignore_ascii_case(box_name))
            .cloned()
            .collect();
        for k in keys_to_remove {
            self.box_codex_auth_profiles.remove(&k);
        }
        if let Some(p) = profile {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                self.box_codex_auth_profiles
                    .insert(box_name.to_string(), trimmed.to_string());
            }
        }
    }

    pub fn get_codex_profile_display_name<'a>(&'a self, profile_id: &'a str) -> &'a str {
        self.codex_profile_names
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(profile_id))
            .map(|(_, v)| v.trim())
            .filter(|v| validate_codex_profile_display_name(v).is_ok())
            .unwrap_or(profile_id)
    }

    pub fn has_custom_codex_profile_name(&self, profile_id: &str) -> bool {
        self.get_codex_profile_display_name(profile_id) != profile_id
    }

    pub fn set_codex_profile_display_name(&mut self, profile_id: &str, display_name: Option<&str>) {
        let keys_to_remove: Vec<String> = self
            .codex_profile_names
            .keys()
            .filter(|k| k.eq_ignore_ascii_case(profile_id))
            .cloned()
            .collect();
        for k in keys_to_remove {
            self.codex_profile_names.remove(&k);
        }
        if let Some(raw) = display_name {
            if let Ok(valid) = validate_codex_profile_display_name(raw) {
                if valid != profile_id {
                    self.codex_profile_names
                        .insert(profile_id.to_string(), valid);
                }
            }
        }
    }

    pub fn remove_codex_auth_profile_refs(&mut self, profile_id: &str) {
        self.box_codex_auth_profiles
            .retain(|_, v| !v.eq_ignore_ascii_case(profile_id));
        self.codex_profile_names
            .retain(|k, _| !k.eq_ignore_ascii_case(profile_id));
        if self
            .host_codex_auth_profile
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case(profile_id))
        {
            self.host_codex_auth_profile = None;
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

    /// Resolves the executable/wrapper path for any `LaunchTargetSpec` (`ag_agent`, `ag_ide`, `cursor`, `windsurf`, `claude_cli`, `gpt_desktop`, `codex_cli`, `gemini_cli`).
    pub fn resolve_target_exe(&self, target_id: &str) -> Option<PathBuf> {
        if let Some(custom) = self.custom_tool_paths.get(target_id) {
            let trimmed = custom.trim();
            if !trimmed.is_empty() && agents::is_launchable_file(Path::new(trimmed)) {
                return Some(PathBuf::from(trimmed));
            }
        }
        agents::auto_detect_target_path(target_id, &self.user_home)
    }

    pub fn get_box_cli_workdir(&self, box_name: &str) -> Option<&str> {
        self.box_cli_workdirs
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(box_name))
            .min_by_key(|(k, _)| (k.as_str() != box_name, *k))
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
    }

    pub fn set_box_cli_workdir(&mut self, box_name: &str, dir: Option<&str>) {
        if crate::sandboxie::is_internal_codex_login_box(box_name) {
            return;
        }
        self.box_cli_workdirs.retain(|key, _| !key.eq_ignore_ascii_case(box_name));
        if let Some(raw) = dir {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                self.box_cli_workdirs
                    .insert(box_name.to_string(), trimmed.to_string());
            }
        }
    }

    pub fn cli_workdir_for_box(&self, box_name: &str) -> PathBuf {
        if let Some(custom) = self.get_box_cli_workdir(box_name) {
            let dir = custom.trim();
            if is_absolute_windows_dir(dir) && Path::new(dir).is_dir() {
                return PathBuf::from(dir);
            }
        }
        if is_absolute_windows_dir(&self.user_home) && Path::new(&self.user_home).is_dir() {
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
        .filter(|(dir, _)| crate::sandboxie::is_valid_chrome_profile_dir(dir))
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

const CHROME_BUILTIN_EXTENSION_IDS: &[&str] = &[
    // Chrome Web Store Payments built-in component
    "nmmhkkegccagdldgiimedpiccmgmieda",
];

/// Chrome extension IDs are strictly 32 lowercase characters in `'a'..='p'`.
pub fn is_valid_chrome_extension_id(id: &str) -> bool {
    let trimmed = id.trim();
    trimmed.len() == 32 && trimmed.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

fn parse_ext_version_key(ver: &str) -> Vec<u64> {
    ver.split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u64>().ok())
        .collect()
}

fn resolve_chrome_manifest_msg(ver_dir: &Path, raw_name: &str, default_locale: Option<&str>) -> String {
    let trimmed = raw_name.trim();
    if !(trimmed.starts_with("__MSG_") && trimmed.ends_with("__") && trimmed.len() > 8) {
        return trimmed.to_string();
    }
    let msg_key = &trimmed[6..trimmed.len() - 2];
    let mut locales: Vec<String> = vec!["zh_CN".to_string(), "zh".to_string()];
    if let Some(dl) = default_locale.map(str::trim).filter(|s| {
        !s.is_empty()
            && s.len() <= 32
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    }) {
        if !locales.iter().any(|l| l.eq_ignore_ascii_case(dl)) {
            locales.push(dl.to_string());
        }
    }
    for fallback in ["en", "en_US"] {
        if !locales.iter().any(|l| l.eq_ignore_ascii_case(fallback)) {
            locales.push(fallback.to_string());
        }
    }
    for loc in locales {
        let msg_path = ver_dir.join("_locales").join(&loc).join("messages.json");
        let Ok(raw) = fs::read_to_string(&msg_path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')) else {
            continue;
        };
        let Some(obj) = val.as_object() else {
            continue;
        };
        for (k, v) in obj {
            if k.eq_ignore_ascii_case(msg_key) {
                if let Some(m) = v.get("message").and_then(|x| x.as_str()) {
                    let clean = m.trim();
                    if !clean.is_empty() {
                        return clean.to_string();
                    }
                }
            }
        }
    }
    trimmed.to_string()
}

pub fn chrome_user_data_dir(user_home: &str) -> PathBuf {
    Path::new(user_home).join(r"AppData\Local\Google\Chrome\User Data")
}

pub fn list_chrome_extensions_in_root(
    user_data_dir: &Path,
    profile_dir: &str,
) -> Vec<ChromeExtensionInfo> {
    if !crate::sandboxie::is_valid_chrome_profile_dir(profile_dir) {
        return Vec::new();
    }
    let profile_path = user_data_dir.join(profile_dir);
    let ext_root = profile_path.join("Extensions");
    let Ok(entries) = fs::read_dir(&ext_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let ext_id = entry.file_name().to_string_lossy().to_string();
        if !is_valid_chrome_extension_id(&ext_id) {
            continue;
        }
        if CHROME_BUILTIN_EXTENSION_IDS
            .iter()
            .any(|b| b.eq_ignore_ascii_case(&ext_id))
        {
            continue;
        }
        let ext_path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&ext_path) else {
            continue;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            continue;
        }
        let mut versions: Vec<(Vec<u64>, String, PathBuf)> = Vec::new();
        if let Ok(ver_entries) = fs::read_dir(&ext_path) {
            for ve in ver_entries.flatten() {
                let vp = ve.path();
                if vp.is_dir() && vp.join("manifest.json").is_file() {
                    let vn = ve.file_name().to_string_lossy().to_string();
                    versions.push((parse_ext_version_key(&vn), vn, vp));
                }
            }
        }
        versions.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let Some((_, version, ver_dir)) = versions.into_iter().next() else {
            continue;
        };
        let manifest_path = ver_dir.join("manifest.json");
        let (name, update_url) = match fs::read_to_string(&manifest_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')).ok())
        {
            Some(val) => {
                let default_locale = val.get("default_locale").and_then(|x| x.as_str());
                let raw_name = val
                    .get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or(&ext_id);
                let resolved_name = resolve_chrome_manifest_msg(&ver_dir, raw_name, default_locale);
                let upd = val
                    .get("update_url")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                (resolved_name, upd)
            }
            None => (ext_id.clone(), String::new()),
        };

        let has_local_settings = profile_path
            .join("Local Extension Settings")
            .join(&ext_id)
            .is_dir();
        let has_sync_settings = profile_path
            .join("Sync Extension Settings")
            .join(&ext_id)
            .is_dir();
        let idb_root = profile_path.join("IndexedDB");
        let has_indexed_db = idb_root
            .join(format!("chrome-extension_{ext_id}_0.indexeddb.leveldb"))
            .is_dir()
            || idb_root
                .join(format!("chrome-extension_{ext_id}_0.indexeddb.blob"))
                .is_dir();

        out.push(ChromeExtensionInfo {
            id: ext_id,
            name,
            version,
            update_url,
            has_local_settings,
            has_sync_settings,
            has_indexed_db,
        });
    }
    out.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

pub fn list_chrome_extensions(user_home: &str, profile_dir: &str) -> Vec<ChromeExtensionInfo> {
    list_chrome_extensions_in_root(&chrome_user_data_dir(user_home), profile_dir)
}

#[cfg(test)]
mod config_tests {
    use super::*;
    use crate::updater::UpdateCatalog;
    use serde_json::json;

    #[test]
    fn legacy_roundtrip_omits_removed_and_empty_settings() {
        let legacy = json!({
            "enabledAgents": ["cursor"],
            "customToolPaths": {"cursor": "D:\\Tools\\Cursor.exe"},
            "managedBoxes": ["one"],
            "boxCodexAuthProfiles": {"one": "work"},
            "fullHostAccess": false,
            "protectInstallDirs": false,
            "customUpdaterItems": [{"id": "sample", "package": "@test/tool"}]
        });
        let mut cfg: AppConfig = serde_json::from_value(legacy.clone()).unwrap();
        cfg.migrate_legacy_fields();
        let saved = serde_json::to_value(&cfg).unwrap();
        assert!(saved.get("projectDirs").is_none());
        assert!(saved.get("removedProjectDirs").is_none());
        assert!(saved.get("conflictDllDirs").is_none());
        assert!(saved.get("removedConflictDllDirs").is_none());
        assert!(saved.get("fullHostAccess").is_none());
        assert!(saved.get("protectInstallDirs").is_none());
        assert!(saved.get("customUpdaterItems").is_none());
        assert!(saved.get("managedInstallDirHistory").is_none());
        assert!(saved.get("ideExe").is_none());
        assert!(saved.get("agentCandidates").is_none());
        assert_eq!(UpdateCatalog::new(&cfg).targets.len(), 9);
        for key in ["enabledAgents", "customToolPaths", "managedBoxes", "boxCodexAuthProfiles"] {
            assert_eq!(&saved[key], &legacy[key]);
        }
    }

    #[test]
    fn legacy_dirs_and_custom_exes_migrate_cleanly_on_load() {
        let tmp = winapi::unique_temp_path(&std::env::temp_dir().join("agentbox-cfg-migrate"));
        fs::create_dir_all(&tmp).unwrap();
        let custom_ag = tmp.join("CustomAntigravity.exe");
        let custom_ide = tmp.join("CustomIDE.exe");
        fs::write(&custom_ag, b"stub").unwrap();
        fs::write(&custom_ide, b"stub").unwrap();
        let cfg_path = tmp.join("config.json");
        let raw = json!({
            "userHome": tmp.to_string_lossy(),
            "ideExe": custom_ide.to_string_lossy(),
            "agentCandidates": [custom_ag.to_string_lossy()],
            "projectDirs": ["E:\\OldProj"],
            "removedProjectDirs": ["E:\\AlreadyRemoved"],
            "conflictDllDirs": ["D:\\OS\\OldHook"],
            "removedConflictDllDirs": ["D:\\OS\\OldHook2"]
        });
        fs::write(&cfg_path, serde_json::to_string_pretty(&raw).unwrap()).unwrap();

        let cfg = AppConfig::load_with_backup(&cfg_path, None, false);
        assert!(cfg.load_error.is_none());
        assert_eq!(
            cfg.custom_tool_paths.get("ag_ide").map(String::as_str),
            Some(custom_ide.to_string_lossy().as_ref())
        );
        assert_eq!(
            cfg.custom_tool_paths.get("ag_agent").map(String::as_str),
            Some(custom_ag.to_string_lossy().as_ref())
        );
        assert_eq!(
            cfg.removed_project_dirs,
            vec!["E:\\AlreadyRemoved".to_string(), "E:\\OldProj".to_string()]
        );
        assert_eq!(
            cfg.removed_conflict_dll_dirs,
            vec!["D:\\OS\\OldHook2".to_string(), "D:\\OS\\OldHook".to_string()]
        );
        // Persisting unrelated settings before sync MUST keep the cleanup queues intact!
        let saved = serde_json::to_value(&cfg).unwrap();
        assert!(saved.get("projectDirs").is_none());
        assert!(saved.get("conflictDllDirs").is_none());
        assert_eq!(saved["removedProjectDirs"], json!(["E:\\AlreadyRemoved", "E:\\OldProj"]));
        assert_eq!(saved["removedConflictDllDirs"], json!(["D:\\OS\\OldHook2", "D:\\OS\\OldHook"]));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_profile_display_name_validation_and_config_roundtrip() {
        assert!(validate_codex_profile_display_name("").is_err());
        assert!(validate_codex_profile_display_name("   ").is_err());
        assert!(validate_codex_profile_display_name("bad\nname").is_err());
        assert!(validate_codex_profile_display_name("bad\tname").is_err());
        assert!(validate_codex_profile_display_name(&"测".repeat(49)).is_err());
        assert_eq!(
            validate_codex_profile_display_name(&"测".repeat(48)).unwrap(),
            "测".repeat(48)
        );
        assert_eq!(
            validate_codex_profile_display_name("  主力账号 Pro  ").unwrap(),
            "主力账号 Pro"
        );

        let mut cfg = AppConfig::default();
        assert_eq!(cfg.get_codex_profile_display_name("work"), "work");
        assert!(!cfg.has_custom_codex_profile_name("work"));
        assert!(serde_json::to_value(&cfg).unwrap().get("codexProfileNames").is_none());

        cfg.set_codex_profile_display_name("work", Some("  主力账号 Pro  "));
        assert_eq!(cfg.get_codex_profile_display_name("work"), "主力账号 Pro");
        assert_eq!(cfg.get_codex_profile_display_name("WORK"), "主力账号 Pro");
        assert!(cfg.has_custom_codex_profile_name("work"));

        let prof = CodexAuthProfileInfo {
            id: "work".into(),
            account_display: "alice@example.com (Plus)".into(),
            file_path: PathBuf::new(),
        };
        assert_eq!(prof.display_name(&cfg), "主力账号 Pro");
        assert_eq!(
            prof.label_with_cfg(&cfg),
            "主力账号 Pro (alice@example.com (Plus))"
        );

        let serialized = serde_json::to_value(&cfg).unwrap();
        assert_eq!(serialized["codexProfileNames"]["work"], json!("主力账号 Pro"));

        // Corrupted/invalid value in JSON falls back safely to profile_id
        let mut corrupt_cfg = cfg.clone();
        corrupt_cfg
            .codex_profile_names
            .insert("work".into(), "bad\nname".into());
        assert_eq!(corrupt_cfg.get_codex_profile_display_name("work"), "work");
        assert!(!corrupt_cfg.has_custom_codex_profile_name("work"));

        // Setting back to exact profile_id removes redundant entry
        cfg.set_codex_profile_display_name("work", Some("work"));
        assert!(!cfg.has_custom_codex_profile_name("work"));
        assert!(serde_json::to_value(&cfg).unwrap().get("codexProfileNames").is_none());

        // Deleting profile refs removes custom display name as well
        cfg.set_codex_profile_display_name("work", Some("公司号"));
        cfg.box_codex_auth_profiles
            .insert("Box1".into(), "work".into());
        cfg.host_codex_auth_profile = Some("work".into());
        cfg.remove_codex_auth_profile_refs("WORK");
        assert!(cfg.codex_profile_names.is_empty());
        assert!(cfg.box_codex_auth_profiles.is_empty());
        assert!(cfg.host_codex_auth_profile.is_none());
    }

    #[test]
    fn close_to_tray_defaults_to_true() {
        assert!(AppConfig::default().close_to_tray);
    }

    #[test]
    fn legacy_config_missing_close_to_tray_defaults_to_true() {
        let mut value = serde_json::to_value(AppConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("closeToTray");
        let cfg: AppConfig = serde_json::from_value(value).unwrap();
        assert!(cfg.close_to_tray);
    }

    #[test]
    fn close_to_tray_round_trips_false() {
        let cfg = AppConfig {
            close_to_tray: false,
            ..AppConfig::default()
        };
        let raw = serde_json::to_string(&cfg).unwrap();
        let decoded: AppConfig = serde_json::from_str(&raw).unwrap();
        assert!(!decoded.close_to_tray);
    }

    #[test]
    fn close_to_tray_serializes_as_camel_case() {
        let value = serde_json::to_value(AppConfig::default()).unwrap();
        assert_eq!(value.get("closeToTray"), Some(&json!(true)));
        assert!(value.get("close_to_tray").is_none());
    }

    #[test]
    fn autostart_is_not_persisted_in_config() {
        let mut raw = serde_json::to_value(AppConfig::default()).unwrap();
        for key in [
            "autoStart",
            "auto_start",
            "startMinimized",
            "start_minimized",
            "trayEnabled",
            "tray_enabled",
        ] {
            assert!(raw.get(key).is_none(), "unexpected persisted field: {key}");
        }

        // Legacy/external JSON containing those keys must deserialize cleanly and omit them on save.
        let obj = raw.as_object_mut().unwrap();
        obj.insert("autoStart".to_string(), json!(true));
        obj.insert("startMinimized".to_string(), json!(true));
        obj.insert("trayEnabled".to_string(), json!(false));
        let cfg: AppConfig = serde_json::from_value(raw).unwrap();
        let saved = serde_json::to_value(&cfg).unwrap();
        for key in [
            "autoStart",
            "auto_start",
            "startMinimized",
            "start_minimized",
            "trayEnabled",
            "tray_enabled",
        ] {
            assert!(saved.get(key).is_none(), "field must not be re-serialized: {key}");
        }
    }

    #[test]
    fn cli_workdir_requires_absolute_paths_and_deduplicates_keys() {
        for path in [r"C:\", r"C:\foo", r"\\server\share\foo"] {
            assert!(is_absolute_windows_dir(path));
        }
        let base = winapi::unique_temp_path(&std::env::temp_dir().join("agentbox-workdirs"));
        fs::create_dir_all(&base).unwrap();
        let path = base.join("workdirs.json");
        let mut cfg = AppConfig {
            user_home: base.display().to_string(),
            managed_boxes: Some(vec!["BoxA".into()]),
            ..AppConfig::default()
        };
        for dir in ["foo", r".\foo", ".", "D:", "D:foo", r"\foo"] {
            assert!(!is_absolute_windows_dir(dir));
            cfg.set_box_cli_workdir("BoxA", Some(dir));
            assert_eq!(cfg.cli_workdir_for_box("BoxA"), base);
        }

        let work = base.join("work");
        fs::create_dir(&work).unwrap();
        cfg.set_box_cli_workdir("BoxA", Some(&work.to_string_lossy()));
        cfg.box_cli_workdirs.insert("BOXA".into(), "other".into());
        cfg.box_cli_workdirs.insert("boxa".into(), "another".into());
        cfg.save(&path).unwrap();
        let mut loaded = AppConfig::load(&path, None);
        assert_eq!(loaded.box_cli_workdirs.len(), 1);
        assert_eq!(loaded.cli_workdir_for_box("boxa"), work);
        loaded.set_box_cli_workdir("BOXA", Some("  "));
        loaded.save(&path).unwrap();
        let reset = AppConfig::load(&path, None);
        assert!(reset.box_cli_workdirs.is_empty());
        assert_eq!(reset.cli_workdir_for_box("BoxA"), base);

        cfg.box_cli_workdirs.insert("BoxB".into(), "stale".into());
        cfg.box_cli_workdirs.insert("boxb".into(), "stale".into());
        cfg.rename_managed_box("BoxA", "BoxB");
        assert_eq!(cfg.box_cli_workdirs.len(), 1);
        assert_eq!(cfg.cli_workdir_for_box("BOXB"), work);
        cfg.box_cli_workdirs.insert("BOXB".into(), "other".into());
        cfg.remove_managed_box("boxb");
        assert!(cfg.box_cli_workdirs.is_empty());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn box_cli_workdir_is_per_sandbox_and_cleans_up_on_rename_remove() {
        let base = std::env::temp_dir().join(format!(
            "agent_box_test_box_cli_workdir_{}",
            std::process::id()
        ));
        let home = base.join("home");
        let work_a = base.join("work_a");
        let missing = base.join("missing");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&work_a).unwrap();

        let mut cfg = AppConfig {
            user_home: home.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["boxA".into(), "boxB".into()]),
            ..AppConfig::default()
        };
        assert_eq!(cfg.cli_workdir_for_box("boxA"), home);
        assert!(
            serde_json::to_value(&cfg)
                .unwrap()
                .get("boxCliWorkdirs")
                .is_none()
        );

        let work_a_str = work_a.to_string_lossy().into_owned();
        cfg.set_box_cli_workdir("boxA", Some(&work_a_str));
        assert_eq!(cfg.cli_workdir_for_box("boxA"), work_a);
        assert_eq!(cfg.cli_workdir_for_box("BOXA"), work_a);
        assert_eq!(cfg.cli_workdir_for_box("boxB"), home);

        let raw = serde_json::to_value(&cfg).unwrap();
        assert_eq!(raw["boxCliWorkdirs"]["boxA"], json!(work_a_str));
        let decoded: AppConfig = serde_json::from_value(raw).unwrap();
        assert_eq!(decoded.get_box_cli_workdir("boxA"), Some(work_a_str.as_str()));

        cfg.rename_managed_box("boxa", "boxA2");
        assert_eq!(cfg.get_box_cli_workdir("boxA"), None);
        assert_eq!(cfg.cli_workdir_for_box("boxA2"), work_a);

        cfg.set_box_cli_workdir("boxB", Some(&missing.to_string_lossy()));
        assert_eq!(cfg.cli_workdir_for_box("boxB"), home);

        cfg.remove_managed_box("BOXA2");
        assert_eq!(cfg.get_box_cli_workdir("boxA2"), None);

        let _ = fs::remove_dir_all(&base);
    }
}

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::agents::{self, BUILTIN_PRESETS};
use crate::winapi;

/// Keep even unrecognized records intact when unrelated settings are saved.
#[derive(Debug, Clone, Serialize)]
#[serde(transparent)]
pub struct CustomUpdaterItem {
    raw: serde_json::Value,
    #[serde(skip)]
    pub(crate) parsed: Result<crate::updater::CustomSpec, String>,
}

impl<'de> Deserialize<'de> for CustomUpdaterItem {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(input)?;
        let parsed = crate::updater::CustomSpec::parse(&raw);
        Ok(Self { raw, parsed })
    }
}

impl CustomUpdaterItem {
    pub fn from_spec(spec: crate::updater::CustomSpec) -> Result<Self, String> {
        let raw = serde_json::to_value(spec).map_err(|e| e.to_string())?;
        let parsed = crate::updater::CustomSpec::parse(&raw)?;
        Ok(Self {
            raw,
            parsed: Ok(parsed),
        })
    }

    pub fn raw(&self) -> &serde_json::Value {
        &self.raw
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdaterTrustStore {
    #[serde(default)]
    trusted_fingerprints: HashMap<String, String>,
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

impl CodexAuthProfileInfo {
    pub fn label(&self) -> String {
        if self.account_display.is_empty() {
            self.id.clone()
        } else {
            format!("{} ({})", self.id, self.account_display)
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
    #[serde(default = "default_false")]
    pub enable_cdp_theme_daemon: bool,

    /// Mark GUI Agent/IDE install directories as ReadFilePath to prevent sandbox-private auto-update copies
    #[serde(default = "default_true")]
    pub protect_install_dirs: bool,

    /// Grant sandboxed agents unobstructed full read/write access to all host drives and UNC/WSL paths
    /// with native user token (`OpenPipePath=A:\..Z:\`, `OpenPipePath=\Device\Mup\*`,
    /// `DontOpenForBoxed=n`, `BlockNetworkFiles=n`, `OriginalToken=y`), while keeping account/credential
    /// `WriteFilePath`, cross-sandbox `ClosedFilePath`, and registry isolation intact.
    #[serde(default = "default_true")]
    pub full_host_access: bool,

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

    /// v2: Enabled AI Agent preset IDs (defaults to `["antigravity"]` when upgrading from v1 config.json
    /// so existing sandboxes stay 100% compatible without unexpected rule diffs).
    #[serde(default = "default_legacy_enabled_agents")]
    pub enabled_agents: Vec<String>,

    /// v2: Optional custom executable path overrides keyed by target_id (`cursor`, `windsurf`, `claude_cli`, `codex_cli`, `gemini_cli`, etc.)
    #[serde(default)]
    pub custom_tool_paths: HashMap<String, String>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_updater_items: Vec<CustomUpdaterItem>,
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

fn default_true() -> bool {
    true
}

fn default_false() -> bool {
    false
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
            enable_cdp_theme_daemon: false,
            protect_install_dirs: true,
            full_host_access: true,
            box_chrome_profiles: HashMap::new(),
            chrome_ext_source_profile: default_chrome_ext_source_profile(),
            chrome_shared_extension_ids: Vec::new(),
            box_codex_auth_profiles: HashMap::new(),
            host_codex_auth_profile: None,
            enabled_agents,
            custom_tool_paths: HashMap::new(),
            custom_updater_items: Vec::new(),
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
        cfg.config_file_path = normalize_abs_config_path(path);
        cfg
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
        let codex_keys_to_remove: Vec<String> = self
            .box_codex_auth_profiles
            .keys()
            .filter(|k| k.eq_ignore_ascii_case(box_name))
            .cloned()
            .collect();
        for k in codex_keys_to_remove {
            self.box_codex_auth_profiles.remove(&k);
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

    pub fn codex_auth_profiles_dir(&self) -> PathBuf {
        Path::new(&self.user_home).join(r"AppData\Local\AgentBox\codex_auth_profiles")
    }

    /// Host-only trust store for user-confirmed custom updater fingerprints.
    /// Protected from sandbox access via `ClosedFilePath=%LocalAppData%\AgentBox\updater_trust.json*`.
    pub fn updater_trust_path(&self) -> PathBuf {
        Path::new(&self.user_home).join(r"AppData\Local\AgentBox\updater_trust.json")
    }

    pub fn load_updater_trust_map(&self) -> HashMap<String, String> {
        if self.user_home.trim().is_empty() {
            return HashMap::new();
        }
        let path = self.updater_trust_path();
        if crate::sandboxie::path_has_any_reparse_point_from_root(&path) {
            return HashMap::new();
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            return HashMap::new();
        };
        let Ok(store) = serde_json::from_str::<UpdaterTrustStore>(raw.trim_start_matches('\u{feff}'))
        else {
            return HashMap::new();
        };
        store
            .trusted_fingerprints
            .into_iter()
            .filter(|(id, fp)| {
                !id.trim().is_empty()
                    && fp.len() == 64
                    && fp.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .collect()
    }

    fn save_updater_trust_map(&self, map: &HashMap<String, String>) -> Result<(), String> {
        if self.user_home.trim().is_empty() {
            return Err("用户目录为空，无法保存更新器信任记录。".into());
        }
        let path = self.updater_trust_path();
        if crate::sandboxie::path_has_any_reparse_point_from_root(&path) {
            return Err(format!(
                "安全拦截：更新器信任文件路径含重解析点 ({})",
                path.display()
            ));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建更新器信任目录失败 ({}): {e}", parent.display()))?;
        }
        if crate::sandboxie::path_has_any_reparse_point_from_root(&path) {
            return Err(format!(
                "安全拦截：更新器信任目录含重解析点 ({})",
                path.display()
            ));
        }
        let store = UpdaterTrustStore {
            trusted_fingerprints: map.clone(),
        };
        let json = serde_json::to_string_pretty(&store)
            .map_err(|e| format!("序列化 updater_trust.json 失败: {e}"))?;
        let (tmp_path, mut f) = winapi::create_unique_temp_file(&path)
            .map_err(|e| format!("创建临时信任文件失败: {e}"))?;
        if let Err(e) = f.write_all(json.as_bytes()) {
            drop(f);
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("写入临时信任文件失败: {e}"));
        }
        let _ = f.sync_all();
        drop(f);
        if let Err(e) = winapi::atomic_replace_file(&tmp_path, &path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("保存 updater_trust.json 失败: {e}"));
        }
        Ok(())
    }

    pub(crate) fn confirm_custom_updater_trust_with_guard(
        &self,
        in_sandbox: bool,
        index: usize,
    ) -> Result<(), String> {
        if in_sandbox {
            return Err("安全保护：沙盒内禁止写入更新器信任记录，请在宿主机确认。".into());
        }
        let item = self
            .custom_updater_items
            .get(index)
            .ok_or_else(|| "自定义条目索引无效。".to_string())?;
        let spec = item.parsed.as_ref().map_err(|e| e.clone())?;
        let fp = spec.fingerprint()?;
        let path = self.updater_trust_path();
        if crate::sandboxie::path_has_any_reparse_point_from_root(&path) {
            return Err(format!(
                "安全拦截：更新器信任文件路径含重解析点 ({})",
                path.display()
            ));
        }
        let mut map = match fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str::<UpdaterTrustStore>(raw.trim_start_matches('\u{feff}'))
                .map_err(|e| format!("updater_trust.json 已损坏，拒绝覆盖：{e}"))?
                .trusted_fingerprints,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(format!("读取 updater_trust.json 失败：{e}")),
        };
        map.insert(spec.id.clone(), fp);
        self.save_updater_trust_map(&map)
    }

    pub(crate) fn revoke_custom_updater_trust_with_guard(&self, in_sandbox: bool, id: &str) {
        if in_sandbox || self.user_home.trim().is_empty() {
            return;
        }
        let path = self.updater_trust_path();
        if crate::sandboxie::path_has_any_reparse_point_from_root(&path) {
            return;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            return;
        };
        let Ok(mut store) =
            serde_json::from_str::<UpdaterTrustStore>(raw.trim_start_matches('\u{feff}'))
        else {
            return;
        };
        if store.trusted_fingerprints.remove(id).is_some() {
            let _ = self.save_updater_trust_map(&store.trusted_fingerprints);
        }
    }

    pub fn get_box_codex_auth_profile(&self, box_name: &str) -> Option<&str> {
        self.box_codex_auth_profiles
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(box_name))
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
    }

    pub fn set_box_codex_auth_profile(&mut self, box_name: &str, profile: Option<&str>) {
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

    pub fn remove_codex_auth_profile_refs(&mut self, profile_id: &str) {
        self.box_codex_auth_profiles
            .retain(|_, v| !v.eq_ignore_ascii_case(profile_id));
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

    /// Resolves the executable/wrapper path for any `LaunchTargetSpec` (`ag_agent`, `ag_ide`, `cursor`, `windsurf`, `claude_cli`, `gpt_desktop`, `codex_cli`, `gemini_cli`).
    pub fn resolve_target_exe(&self, target_id: &str) -> Option<PathBuf> {
        if let Some(custom) = self.custom_tool_paths.get(target_id) {
            let trimmed = custom.trim();
            if !trimmed.is_empty() && agents::is_launchable_file(Path::new(trimmed)) {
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
mod updater_tests {
    use super::*;
    use crate::updater::UpdateCatalog;
    use serde_json::json;

    #[test]
    fn legacy_roundtrip_omits_empty_update_settings() {
        let legacy = json!({"enabledAgents":["cursor"],"customToolPaths":{"cursor":"D:\\Tools\\Cursor.exe"},
            "managedBoxes":["one"],"boxCodexAuthProfiles":{"one":"work"}});
        let cfg: AppConfig = serde_json::from_value(legacy.clone()).unwrap();
        let saved = serde_json::to_value(cfg).unwrap();
        assert!(saved.get("customUpdaterItems").is_none());
        assert!(saved.get("managedInstallDirHistory").is_none());
        for (key, value) in legacy.as_object().unwrap() {
            assert_eq!(&saved[key], value);
        }
    }

    #[test]
    fn malformed_records_roundtrip_without_poisoning_siblings() {
        let items = json!([null,42,{"id":"future","unknown":true},{"package":false},
            {"id":"sample","package":"@test/tool"},{"id":"sample","package":"duplicate"}]);
        let cfg: AppConfig = serde_json::from_value(json!({"customUpdaterItems":items})).unwrap();
        assert!(cfg.load_error.is_none());
        let catalog = UpdateCatalog::new(&cfg);
        assert_eq!(catalog.targets.len(), 10);
        assert_eq!(catalog.disabled.len(), 5);
        assert!(catalog.disabled.iter().all(|(_, err)| !err.is_empty()));
        assert_eq!(cfg.custom_updater_items[2].raw(), &items[2]);
        assert_eq!(serde_json::to_value(cfg).unwrap()["customUpdaterItems"], items);
    }

    #[test]
    fn trust_is_bound_to_item_contents() {
        let tmp = winapi::unique_temp_path(&std::env::temp_dir().join("agentbox-trust-test"));
        fs::create_dir_all(&tmp).unwrap();
        let cfg: AppConfig = serde_json::from_value(json!({
            "userHome": tmp.to_string_lossy(),
            "customUpdaterItems":[{"id":"sample","package":"@test/tool"}]
        }))
        .unwrap();
        let pending = |cfg: &AppConfig| UpdateCatalog::new(cfg).targets[9].needs_trust();
        assert!(pending(&cfg));

        // Legacy/planted trustedFingerprint in config.json alone must NEVER grant trust!
        let fp = cfg.custom_updater_items[0]
            .parsed
            .as_ref()
            .unwrap()
            .fingerprint()
            .unwrap();
        let planted: AppConfig = serde_json::from_value(json!({
            "userHome": tmp.to_string_lossy(),
            "customUpdaterItems":[{"id":"sample","package":"@test/tool","trustedFingerprint": fp}]
        }))
        .unwrap();
        assert!(pending(&planted));

        // In-sandbox trust writes are blocked; host trust write binds strictly to item contents.
        assert!(cfg.confirm_custom_updater_trust_with_guard(true, 0).is_err());
        cfg.confirm_custom_updater_trust_with_guard(false, 0)
            .unwrap();
        assert!(!pending(&cfg));
        let mut saved = serde_json::to_value(&cfg).unwrap();
        assert!(!pending(&serde_json::from_value(saved.clone()).unwrap()));
        saved["customUpdaterItems"][0]["package"] = json!("@test/changed");
        assert!(pending(&serde_json::from_value(saved).unwrap()));
        let _ = fs::remove_dir_all(&tmp);
    }
}

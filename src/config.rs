use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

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
    #[serde(default = "default_project_dirs")]
    pub project_dirs: Vec<String>,
    #[serde(default)]
    pub removed_project_dirs: Vec<String>,
}

fn default_user_home() -> String {
    std::env::var("USERPROFILE").unwrap_or_else(|_| r"C:\Users\cc".to_string())
}

fn default_sandboxie_dir() -> String {
    r"D:\Program Files\Sandboxie-Plus".to_string()
}

fn default_sandbox_root_dir() -> String {
    r"D:\Program Files\Sandbox".to_string()
}

fn default_ide_exe() -> String {
    r"D:\Program Files\Antigravity IDE\Antigravity IDE.exe".to_string()
}

fn default_agent_candidates() -> Vec<String> {
    let home = default_user_home();
    vec![
        r"D:\Program Files\Antigravity\Antigravity.exe".to_string(),
        format!(r"{}\AppData\Local\Programs\antigravity\Antigravity.exe", home),
    ]
}

fn default_project_dirs() -> Vec<String> {
    vec![
        r"E:\Projects".to_string(),
        r"E:\LearnProject".to_string(),
    ]
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            user_home: default_user_home(),
            sandboxie_dir: default_sandboxie_dir(),
            sandbox_root_dir: default_sandbox_root_dir(),
            ide_exe: default_ide_exe(),
            agent_candidates: default_agent_candidates(),
            project_dirs: default_project_dirs(),
            removed_project_dirs: Vec::new(),
        }
    }
}

impl AppConfig {
    pub fn load(path: &Path, user_home_override: Option<&str>) -> Self {
        let mut cfg = if let Ok(raw) = fs::read_to_string(path) {
            let trimmed = raw.trim_start_matches('\u{feff}');
            serde_json::from_str::<AppConfig>(trimmed).unwrap_or_default()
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
        cfg
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("序列化 config.json 失败: {e}"))?;
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(path, json).map_err(|e| format!("保存 config.json 失败: {e}"))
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
}

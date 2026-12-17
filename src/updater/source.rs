use super::*;
use InstallScope::*;
const AGENT: &str = "antigravity-hub-auto-updater-974169037036.us-central1.run.app";
const IDE: &str = "antigravity-ide-auto-updater-974169037036.us-central1.run.app";
const AGY: &str = "antigravity-cli-auto-updater-974169037036.us-central1.run.app";
const ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "x64"
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    Setup(Installer),
    Npm,
    Winget(String),
    Store,
    Msix,
    Archive,
}
#[derive(Debug, Clone)]
pub struct Release {
    pub version: Option<String>,
    pub url: String,
    pub digest: Option<Vec<u8>>,
    pub publisher: Option<String>,
    pub method: Method,
    pub notes: String,
}
impl Release {
    fn new(v: Option<String>, url: String, method: Method) -> Result<Self> {
        if let Some(v) = &v {
            Version::parse(v)?;
        }
        if !url.is_empty() {
            transport::parse(&url)?;
        }
        Ok(Self {
            version: v,
            url,
            method,
            digest: None,
            publisher: None,
            notes: String::new(),
        })
    }
    pub fn hosts<'a>(&self, t: &'a Target) -> Result<Vec<&'a str>> {
        if self.method == Method::Npm {
            return Ok(vec!["registry.npmjs.org"]);
        }
        if let Some(s) = &t.custom {
            if let Some(url) = &s.url {
                let rest = url.strip_prefix("https://").ok_or("仅支持 HTTPS")?;
                return Ok(vec![rest.split(['/', '?']).next().ok_or("来源缺失")?]);
            }
        }
        Ok(match t.id() {
            "ag_agent" => vec![
                AGENT,
                "storage.googleapis.com",
                "edgedl.me.gvt1.com",
                "dl.google.com",
            ],
            "ag_ide" => vec![
                IDE,
                "edgedl.me.gvt1.com",
                "dl.google.com",
                "storage.googleapis.com",
            ],
            "agy_cli" => vec![AGY, "storage.googleapis.com"],
            "cursor" => vec![
                "downloads.cursor.com",
                "download.cursor.sh",
                "cursor.com",
                "cursor.blob.core.windows.net",
            ],
            "windsurf" => vec![
                "windsurf-stable.codeiumdata.com",
                "windsurf-stable.codeium.com",
                "windsurf.com",
            ],
            "claude_cli" => vec!["downloads.claude.ai", "storage.googleapis.com"],
            "gpt_desktop" => vec!["persistent.oaistatic.com"],
            _ => vec![
                "github.com",
                "release-assets.githubusercontent.com",
                "objects.githubusercontent.com",
                "github-releases.githubusercontent.com",
            ],
        })
    }
    pub fn identity(&self, t: &Target, local: Option<&LocalInstall>, final_url: &str) -> bool {
        if t.id() != "windsurf" {
            return true;
        }
        let prefix = if local.is_none_or(|l| l.scope == User) {
            "windsurfusersetup-"
        } else {
            "windsurfsetup-"
        };
        local.is_none_or(|l| {
            l.exe_path
                .file_name()
                .is_some_and(|s| s.eq_ignore_ascii_case("Windsurf.exe"))
        }) && [&self.url, final_url].into_iter().all(|url| {
            url.split('?')
                .next()
                .unwrap_or("")
                .rsplit('/')
                .next()
                .is_some_and(|name| name.to_ascii_lowercase().starts_with(prefix))
        })
    }
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().ok_or_else(|| format!("元数据缺少 {k}"))
}
fn json(url: &str, cancel: &AtomicBool) -> Result<Value> {
    serde_json::from_str(&transport::metadata(url, cancel)?).map_err(|e| e.to_string())
}
fn npm(data: &Value, package: &str) -> Result<Release> {
    if field(data, "name")? != package {
        return Err("npm 包名不匹配".into());
    }
    let dist = &data["dist"];
    let mut r = Release::new(
        Some(field(data, "version")?.into()),
        field(dist, "tarball")?.into(),
        Method::Npm,
    )?;
    r.digest = Some(trust::sha512_base64(
        field(dist, "integrity")?
            .strip_prefix("sha512-")
            .ok_or("需要 SHA-512 SRI")?,
    )?);
    Ok(r)
}
fn github(j: &Value, repo: &str, pattern: &str, method: Method) -> Result<Release> {
    let mut assets = j["assets"]
        .as_array()
        .ok_or("无资产列表")?
        .iter()
        .filter(|asset| {
            let Some(name) = asset["name"].as_str() else {
                return false;
            };
            if let Some((a, b)) = pattern.split_once('*') {
                name.len() >= a.len() + b.len() && name.starts_with(a) && name.ends_with(b)
            } else {
                name == pattern
            }
        });
    let asset = assets.next().ok_or("没有匹配的资产")?;
    if assets.next().is_some() {
        return Err("匹配到多个资产".into());
    }
    let url = field(asset, "browser_download_url")?;
    let expected_prefix = format!("https://github.com/{repo}/releases/download/");
    if !url
        .get(..expected_prefix.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(&expected_prefix))
    {
        return Err("资产来源不符".into());
    }
    let v = field(j, "tag_name")?.trim_start_matches("rust-");
    let mut r = Release::new(Some(v.into()), url.into(), method)?;
    if let Some(hash) = asset["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
    {
        r.digest = Some(trust::hex(hash, 32)?)
    }
    r.notes = j["body"].as_str().unwrap_or_default().into();
    Ok(r)
}
fn agent(yaml: &str) -> Result<Release> {
    // Only electron-builder's scalar manifest fields, never evaluate YAML tags.
    let scalar = |key: &str| {
        yaml.lines()
            .find_map(|l| l.strip_prefix(key))
            .map(|s| s.trim().trim_matches(['\'', '"']))
            .ok_or_else(|| format!("缺少 {key}"))
    };
    let url = yaml
        .lines()
        .skip_while(|l| l.trim_end() != "files:")
        .skip(1)
        .take_while(|l| l.is_empty() || l.starts_with(' ') || l.starts_with("- "))
        .filter_map(|l| l.trim_start().strip_prefix("- url:"))
        .map(|s| s.trim().trim_matches(['\'', '"']))
        .find(|s| s.starts_with("https://"))
        .or_else(|| scalar("path:").ok().filter(|s| s.starts_with("https://")))
        .ok_or("缺少 HTTPS 下载地址")?;
    let mut r = Release::new(
        Some(scalar("version:")?.into()),
        url.into(),
        Method::Setup(Installer::Nsis),
    )?;
    r.digest = Some(trust::sha512_base64(scalar("sha512:")?)?);
    r.publisher = Some("Google LLC".into());
    Ok(r)
}
fn vendor(id: &str, j: &Value) -> Result<Release> {
    let cli = id == "agy_cli";
    let url = field(j, if id == "cursor" { "downloadUrl" } else { "url" })?;
    let version_field = |key: &str| j[key].as_str().filter(|v| Version::parse(v).is_ok());
    let version = match id {
        "ag_ide" => url
            .split('?')
            .next()
            .and_then(|s| s.split_once("/stable/"))
            .and_then(|(_, rest)| rest.split('/').next()?.split_once('-'))
            .map(|(v, _)| v)
            .filter(|v| Version::parse(v).is_ok())
            .or_else(|| version_field("ideVersion"))
            .or_else(|| version_field("productVersion")),
        "windsurf" => version_field("windsurfVersion").or_else(|| version_field("productVersion")),
        _ => j["productVersion"]
            .as_str()
            .or_else(|| j["version"].as_str()),
    }
    .ok_or("缺少发布版本")?;
    let mut r = Release::new(
        Some(version.into()),
        if id == "ag_ide" {
            url.replace(' ', "%20")
        } else {
            url.into()
        },
        Method::Setup(if cli {
            Installer::Portable
        } else {
            Installer::Inno
        }),
    )?;
    r.publisher = Some(
        match id {
            "cursor" => "Anysphere, Inc.",
            "windsurf" => "Exafunction, Inc.",
            _ => "Google LLC",
        }
        .into(),
    );
    r.digest = if cli {
        Some(trust::hex(field(j, "sha512")?, 64)?)
    } else {
        // commitSha identifies a source revision, never the installer.
        j["sha256hash"]
            .as_str()
            .or_else(|| j["sha256"].as_str())
            .map(|s| trust::hex(s, 32))
            .transpose()?
    };
    r.notes = j["releaseNotes"].as_str().unwrap_or_default().into();
    Ok(r)
}
fn manifest(arch: &str) -> String {
    let arch = if arch == "x64" { "amd64" } else { arch };
    format!("https://{AGY}/manifests/windows_{arch}.json")
}
fn platform(id: &str, scope: InstallScope) -> String {
    let user = if id == "ag_ide" || scope == User {
        "-user"
    } else {
        ""
    };
    format!("win32-{ARCH}{user}")
}
pub fn expected_winget_package_id(t: &Target) -> Option<&str> {
    match t.id() {
        "codex_cli" => Some("OpenAI.Codex"),
        "claude_cli" => Some("Anthropic.ClaudeCode"),
        "cursor" => Some("Anysphere.Cursor"),
        "windsurf" => Some("Codeium.Windsurf"),
        "ag_agent" => Some("Google.Antigravity"),
        "ag_ide" => Some("Google.AntigravityIDE"),
        _ => t.custom.as_ref().and_then(|s| s.package_id.as_deref()),
    }
}

pub fn winget_package_allowed(t: &Target, package_id: &str) -> bool {
    expected_winget_package_id(t)
        .is_some_and(|expected| expected.eq_ignore_ascii_case(package_id))
}

pub fn resolve(
    t: &Target,
    local: Option<&LocalInstall>,
    action: Action,
    cancel: &AtomicBool,
) -> Result<Release> {
    let id = t.id();
    let platform = platform(id, local.map_or(User, |l| l.scope));
    let fetch = |url: &str| json(url, cancel);
    let kind = local.map(|l| &l.kind);
    let package = match kind {
        Some(InstallKind::NpmGlobal { package, .. }) => Some(package.as_str()),
        None if id == "gemini_cli" => t.package(),
        _ => None,
    };
    if let Some(package) = package {
        return npm(
            &fetch(&format!("https://registry.npmjs.org/{package}/latest"))?,
            package,
        );
    }
    if let Some(InstallKind::Winget { package_id }) = kind {
        if !winget_package_allowed(t, package_id) {
            return Err("WinGet 包身份不匹配".into());
        }
        if action != Action::Download && id != "windsurf" {
            return Release::new(None, String::new(), Method::Winget(package_id.clone()));
        }
    }
    if let Some(spec) = &t.custom {
        let method = Method::Setup(spec.installer.ok_or("该通道不提供直链")?);
        let mut r = if let (Some(repo), Some(pattern)) = (&spec.repo, &spec.asset_pattern) {
            github(
                &fetch(&format!(
                    "https://api.github.com/repos/{repo}/releases/latest"
                ))?,
                repo,
                pattern,
                method,
            )?
        } else {
            Release::new(
                spec.version.clone(),
                spec.url.clone().ok_or("缺少 URL")?,
                method,
            )?
        };
        if let Some(h) = &spec.sha256 {
            r.digest = Some(trust::hex(h, 32)?)
        }
        r.publisher = spec.publisher.clone();
        return Ok(r);
    }
    match id {
        "ag_agent" => agent(&transport::metadata(
            &format!("https://{AGENT}/manifest/latest-{ARCH}-win.yml"),
            cancel,
        )?),
        "ag_ide" => vendor(
            id,
            &fetch(&format!(
                "https://{IDE}/api/update/{platform}/stable/latest"
            ))?,
        ),
        "agy_cli" => vendor(id, &fetch(&manifest(ARCH))?),
        "cursor" => vendor(
            id,
            &fetch(&format!(
                "https://cursor.com/api/download?platform={platform}&releaseTrack=stable"
            ))?,
        ),
        "windsurf" => vendor(
            id,
            &fetch(&format!(
                "https://windsurf-stable.codeium.com/api/update/{platform}/stable/latest"
            ))?,
        ),
        "gpt_desktop" if action == Action::Download || local.is_none() => Release::new(
            None,
            format!("https://persistent.oaistatic.com/codex-app-prod/ChatGPT-{ARCH}.msix"),
            Method::Msix,
        ),
        "gpt_desktop" if matches!(kind, Some(InstallKind::Msix { package_family }) if package_family == detect::DESKTOP) => {
            Release::new(None, String::new(), Method::Store)
        }
        "codex_cli" => {
            let arch = if ARCH == "x64" { "x86_64" } else { "aarch64" };
            github(
                &fetch("https://api.github.com/repos/openai/codex/releases/latest")?,
                "openai/codex",
                &format!("codex-{arch}-pc-windows-msvc.exe.zip"),
                Method::Archive,
            )
        }
        "claude_cli" => {
            let base = "https://downloads.claude.ai/claude-code-releases";
            let latest = transport::metadata(&format!("{base}/latest"), cancel)?;
            let v = latest.trim();
            Version::parse(v)?;
            let j = fetch(&format!("{base}/{v}/manifest.json"))?;
            let mut r = Release::new(
                Some(v.into()),
                format!("{base}/{v}/win32-{ARCH}/claude.exe"),
                Method::Setup(Installer::Portable),
            )?;
            r.digest = Some(trust::hex(
                field(&j["platforms"][format!("win32-{ARCH}")], "checksum")?,
                32,
            )?);
            r.publisher = Some("Anthropic, PBC".into());
            Ok(r)
        }
        _ => Err("无法确认该安装通道".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn agy_uses_cli_manifest_and_exact_sha512() {
        assert_eq!(
            manifest("x64"),
            "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/windows_amd64.json"
        );
        assert!(manifest("arm64").ends_with("/windows_arm64.json"));
        let mut v = json!({"version":"1.2.0","url":"https://storage.googleapis.com/antigravity-public/agy.exe","sha512":"ab".repeat(64)});
        assert_eq!(
            vendor("agy_cli", &v).unwrap().digest.unwrap(),
            vec![0xab; 64]
        );
        v["sha512"] = json!("bad");
        assert!(vendor("agy_cli", &v).is_err());
    }
    #[test]
    fn hub_and_ide_are_distinct_installers() {
        let hub=agent(&format!("version: 2.10.0\npath: https://storage.googleapis.com/antigravity-public/Antigravity.exe\nsha512: {}==","A".repeat(86))).unwrap();
        assert_eq!(hub.method, Method::Setup(Installer::Nsis));
        let ide=vendor("ag_ide",&json!({"version":"commit","productVersion":"2.0.1","url":"https://dl.google.com/a.exe","sha256hash":"ff".repeat(32)})).unwrap();
        assert_eq!(ide.method, Method::Setup(Installer::Inno));
        assert_eq!(ide.version.as_deref(), Some("2.0.1"));
    }
    #[test]
    fn hub_prefers_https_file_over_basename() {
        let yaml = "version: 2.41.1
files:
  - url: https://storage.googleapis.com/antigravity-public/antigravity-hub/2.41.1-6030960702128128/windows-x64/Antigravity-x64.exe
    sha512: Be3LhgTCffVpXopNvN4DvyIONB6aXAXJtbLvUaZJ4lhyk4pSVOy3E05W6tqx/3esfyQ0z28qm9lGhqemXujZfQ==
    size: 188742048
path: Antigravity-x64.exe
sha512: Be3LhgTCffVpXopNvN4DvyIONB6aXAXJtbLvUaZJ4lhyk4pSVOy3E05W6tqx/3esfyQ0z28qm9lGhqemXujZfQ==";
        let r = agent(yaml).unwrap();
        assert_eq!(r.version.as_deref(), Some("2.41.1"));
        assert_eq!(
            r.url,
            yaml.lines().nth(2).unwrap().trim_start_matches("  - url: ")
        );
        assert_eq!(r.digest.unwrap().len(), 64);
        assert!(agent(&yaml.replace("files:", "other:")).is_err());
        assert!(agent(&yaml.replace("https://", "http://")).is_err());
        let alternate = yaml.replace("path: ", "path: https://dl.google.com/");
        assert_eq!(agent(&alternate).unwrap().url, r.url);
        assert_eq!(
            agent(&alternate.replace("files:", "other:")).unwrap().url,
            "https://dl.google.com/Antigravity-x64.exe"
        );
    }
    #[test]
    fn ide_stable_path_precedes_base_version_and_encodes_spaces() {
        for scope in [User, Machine] {
            assert_eq!(platform("ag_ide", scope), format!("win32-{ARCH}-user"));
        }
        assert_eq!(platform("cursor", Machine), format!("win32-{ARCH}"));
        let mut j = json!({
            "timestamp":1796434430,"supportsFastUpdate":true,
            "version":"e712547946e22d9e25f4b8d2c262da5f6862ac8b","ideVersion":"Antigravity IDE",
            "productVersion":"1.107.0","name":"1.107.0","hash":"85767c9565f525e08592817ddbd1e971ae7528f1",
            "sha256hash":"9e15b8febad544327855a006c91245f95355a3187028a7e3d7982489e5a41e3d",
            "url":"https://edgedl.me.gvt1.com/edgedl/release2/j0qc3/antigravity/stable/2.10.0-5643617398816768/windows-x64/Antigravity IDE.exe",
            "displayName":"Windows x64 (.zip)"
        });
        let r = vendor("ag_ide", &j).unwrap();
        assert_eq!(r.version.as_deref(), Some("2.10.0"));
        assert!(r.url.ends_with("/Antigravity%20IDE.exe"));
        assert_eq!(r.digest.unwrap().len(), 32);
        j["url"] = json!("https://dl.google.com/stable/bad-42/a.exe?x=/stable/9.0-1");
        assert_eq!(vendor("ag_ide", &j).unwrap().version.unwrap(), "1.107.0");
        j["ideVersion"] = json!("2.9.0");
        assert_eq!(vendor("ag_ide", &j).unwrap().version.unwrap(), "2.9.0");
        j["url"] = json!("https://dl.google.com/IDE\tSetup.exe");
        assert!(vendor("ag_ide", &j).is_err());
    }
    #[test]
    fn windsurf_uses_product_specific_version() {
        let mut j = json!({"windsurfVersion":"3.17.21","productVersion":"1.141.2",
            "url":"https://windsurf-stable.codeiumdata.com/WindsurfUserSetup-x64-3.17.21.exe"});
        assert_eq!(vendor("windsurf", &j).unwrap().version.unwrap(), "3.17.21");
        j["windsurfVersion"] = json!("invalid");
        assert_eq!(vendor("windsurf", &j).unwrap().version.unwrap(), "1.141.2");
    }
    #[test]
    fn cursor_commit_is_never_a_digest() {
        let r=vendor("cursor",&json!({"version":"2.0.0","commitSha":"ab".repeat(32),"downloadUrl":"https://downloads.cursor.com/Cursor.exe"})).unwrap();
        assert!(r.digest.is_none());
    }
    #[test]
    fn npm_requires_exact_name_and_canonical_sri() {
        let mut j = json!({"name":"pkg","version":"2.0.0","dist":{"tarball":"https://registry.npmjs.org/pkg/-/pkg.tgz","integrity":format!("sha512-{}==","A".repeat(86))}});
        assert_eq!(npm(&j, "pkg").unwrap().digest.unwrap(), vec![0; 64]);
        assert!(npm(&j, "other").is_err());
        for invalid in ["sha256-xxxx", "sha512-xxx", "sha512-", ""] {
            j["dist"]["integrity"] = json!(invalid);
            assert!(npm(&j, "pkg").is_err());
        }
    }
    #[test]
    fn github_requires_unique_matching_asset_in_same_repo() {
        let asset = json!({"name":"App-x64.exe","browser_download_url":"https://github.com/a/b/releases/download/v1/App-x64.exe"});
        let j = json!({"tag_name":"v1.0.0","assets":[asset]});
        let parse = |j: &Value| github(j, "a/b", "App-*.exe", Method::Setup(Installer::Inno));
        assert!(parse(&j).is_ok());
        assert!(parse(&json!({"tag_name":"v1","assets":[asset,asset]})).is_err());
        assert!(github(&j, "a/c", "App-*.exe", Method::Setup(Installer::Inno)).is_err());
    }
}

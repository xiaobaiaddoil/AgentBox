use super::*;
use serde_json::Value;
use std::{env, fs, ptr};
use windows_sys::Win32::{Foundation::ERROR_INSUFFICIENT_BUFFER, Storage::Packaging::Appx::*};

pub const DESKTOP: &str = "OpenAI.Codex_2p2nqsd0c76g0";
pub const WINGET: &str = "Microsoft.DesktopAppInstaller_8wekyb3d8bbwe";

pub fn package_roots(family: &str) -> Result<Vec<(String, PathBuf)>> {
    let family: Vec<_> = family.encode_utf16().chain([0]).collect();
    let (mut count, mut len) = (0, 0);
    let mut roots = vec![];
    unsafe {
        let rc = GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            ptr::null_mut(),
            &mut len,
            ptr::null_mut(),
        );
        if rc == 0 && count == 0 {
            return Ok(roots);
        }
        if rc != ERROR_INSUFFICIENT_BUFFER {
            return Err(format!("AppModel {rc}"));
        }
        let mut names = vec![ptr::null_mut(); count as usize];
        let mut buf = vec![0u16; len as usize];
        let rc = GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            names.as_mut_ptr(),
            &mut len,
            buf.as_mut_ptr(),
        );
        if rc != 0 {
            return Err(format!("AppModel {rc}"));
        }
        for name in names.into_iter().take(count as usize) {
            let mut path = vec![0u16; 32768];
            let mut n = path.len() as u32;
            if GetPackagePathByFullName(name, &mut n, path.as_mut_ptr()) != 0 || n == 0 {
                continue;
            }
            let mut info = [0u64; 256];
            let mut size = size_of_val(&info) as u32;
            if PackageIdFromFullName(name, 0, &mut size, info.as_mut_ptr().cast()) != 0 {
                return Err("AppModel 版本读取失败".into());
            }
            let version = (*info.as_ptr().cast::<PACKAGE_ID>())
                .version
                .Anonymous
                .Anonymous;
            let v = format!(
                "{}.{}.{}.{}",
                version.Major, version.Minor, version.Build, version.Revision
            );
            roots.push((
                v,
                PathBuf::from(
                    String::from_utf16(&path[..n as usize - 1]).map_err(|e| e.to_string())?,
                ),
            ));
        }
    }
    roots.sort_by_key(|(v, _)| std::cmp::Reverse(Version::parse(v).ok()));
    Ok(roots)
}

fn json(path: &Path) -> Option<Value> {
    if fs::metadata(path).ok()?.len() > LIMIT as u64 {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}
fn valid_version(data: &Value, key: &str) -> Option<String> {
    data[key]
        .as_str()
        .filter(|v| Version::parse(v).is_ok())
        .map(str::to_owned)
}
fn product_version(product: &Value, exe: &Path) -> Option<String> {
    ["ideVersion", "windsurfVersion", "applicationVersion"]
        .into_iter()
        .find_map(|k| valid_version(product, k))
        .or_else(|| winapi::pe_version(exe).filter(|v| Version::parse(v).is_ok()))
        .or_else(|| valid_version(product, "version"))
}
fn version(dir: &Path, exe: &Path) -> Option<String> {
    let app = dir.join(r"resources\app");
    let product = json(&app.join("product.json")).unwrap_or_default();
    product_version(&product, exe)
        .or_else(|| valid_version(&json(&app.join("package.json"))?, "version"))
}
fn cli_version(output: &[u8]) -> Option<String> {
    String::from_utf8_lossy(output)
        .split_whitespace()
        .find(|v| v.contains('.') && Version::parse(v).is_ok())
        .map(str::to_owned)
}
fn agy_version(exe: &Path) -> Option<String> {
    use std::{os::windows::process::CommandExt, process::Command};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    let _dirs = engine::directories(exe.parent()?, false).ok()?;
    let file = engine::lock_file(exe).ok()?;
    if trust::publisher(exe, &file).as_deref() != Some("Google LLC") {
        return None;
    }
    let mut cmd = Command::new(exe);
    cmd.arg("--version").creation_flags(CREATE_NO_WINDOW);
    let out = sandboxie::run_command_output_with_timeout(&mut cmd, 5000, "agy --version").ok()?;
    if !out.status.success() {
        return None;
    }
    cli_version(&out.stdout).or_else(|| cli_version(&out.stderr))
}
fn scope(dir: &Path) -> InstallScope {
    let path = dir.to_string_lossy().to_ascii_lowercase();
    if path.get(2..).is_some_and(|s| {
        s.starts_with(r"\program files\") || s.starts_with(r"\program files (x86)\")
    }) {
        InstallScope::Machine
    } else {
        InstallScope::User
    }
}
fn npm(prefix: &Path, package: &str, data: &Value) -> Option<LocalInstall> {
    if data["name"].as_str() != Some(package) {
        return None;
    }
    let version = data["version"].as_str()?;
    Version::parse(version).ok()?;
    let install_dir = prefix.join("node_modules").join(package.replace('/', r"\"));
    let bin = &data["bin"];
    let name = match package {
        "@anthropic-ai/claude-code" => "claude",
        "@google/gemini-cli" => "gemini",
        _ => package.rsplit('/').next()?,
    };
    let script = bin.as_str().or_else(|| bin[name].as_str()).or_else(|| {
        let entries = bin.as_object()?;
        if entries.len() != 1 {
            return None;
        }
        entries.values().next()?.as_str()
    })?;
    let exe_path = install_dir.join(script.trim_start_matches("./").replace('/', r"\"));
    engine::safe_path(&exe_path).ok()?;
    if !exe_path.starts_with(&install_dir) {
        return None;
    }
    Some(LocalInstall {
        exe_path,
        install_dir,
        version: version.into(),
        kind: InstallKind::NpmGlobal {
            prefix: prefix.into(),
            package: package.into(),
        },
        scope: scope(prefix),
    })
}

fn normalize_probe_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy().replace('/', r"\");
    let trimmed = raw.trim();
    if trimmed.len() == 3 && trimmed.as_bytes()[1] == b':' && trimmed.as_bytes()[2] == b'\\' {
        return PathBuf::from(trimmed);
    }
    PathBuf::from(trimmed.trim_end_matches('\\'))
}

fn norm_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', r"\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn unique(mut found: Vec<LocalInstall>) -> Detection {
    let mut seen = HashSet::new();
    found.retain(|x| seen.insert(norm_path(&x.exe_path)));
    match found.len() {
        0 => Detection::Missing,
        1 => Detection::Single(found.remove(0)),
        _ => Detection::Conflict(found),
    }
}
pub fn probe(cfg: &AppConfig, t: &Target) -> Result<Detection> {
    probe_inner(cfg, t, true)
}
pub(super) fn probe_inner(cfg: &AppConfig, t: &Target, run_cli: bool) -> Result<Detection> {
    let mut found = vec![];
    let id = t.id();
    let home = Path::new(&cfg.user_home);
    let mut candidates = vec![];
    if id == "gpt_desktop" {
        for family in [DESKTOP, "OpenAI.ChatGPT_2p2nqsd0c76g0"] {
            for (version, root) in package_roots(family)? {
                if let Some(exe_path) = [
                    r"app\ChatGPT.exe",
                    r"app\Codex.exe",
                    "ChatGPT.exe",
                    "Codex.exe",
                ]
                .iter()
                .map(|p| root.join(p))
                .find(|p| p.is_file())
                {
                    found.push(LocalInstall {
                        exe_path,
                        install_dir: root,
                        version,
                        scope: InstallScope::User,
                        kind: InstallKind::Msix {
                            package_family: family.into(),
                        },
                    });
                    break;
                }
            }
        }
    }
    if let Some(p) = cfg.custom_tool_paths.get(id) {
        candidates.push(PathBuf::from(p));
    }
    let programs = home.join(r"AppData\Local\Programs");
    let paths = env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<_> = env::split_paths(&paths)
        .filter(|p| p.is_absolute())
        .map(|p| normalize_probe_path(&p))
        .collect();
    let app = match id {
        "ag_agent" => Some("Antigravity"),
        "ag_ide" => Some("Antigravity IDE"),
        "cursor" => Some("Cursor"),
        "windsurf" => Some("Windsurf"),
        _ => None,
    };
    if let Some(name) = app {
        for root in [
            programs.clone(),
            PathBuf::from(r"C:\Program Files"),
            PathBuf::from(r"D:\Program Files"),
        ] {
            candidates.push(root.join(name).join(format!("{name}.exe")));
        }
    }
    if id == "gpt_desktop" {
        for app in ["ChatGPT", "Codex"] {
            for root in [
                programs.clone(),
                r"C:\Program Files".into(),
                r"D:\Program Files".into(),
            ] {
                candidates.push(root.join(app).join(format!("{app}.exe")));
            }
        }
    }
    if id == "agy_cli" {
        candidates.push(home.join(r"AppData\Local\agy\bin\agy.exe"));
        candidates.push(home.join(r".gemini\bin\agy.exe"));
    }
    if id == "claude_cli" {
        candidates.push(programs.join(r"claude-code\claude.exe"));
    }
    if let Some(name) = id.strip_suffix("_cli") {
        let exe = format!("{name}.exe");
        candidates.push(home.join(r".local\bin").join(&exe));
        candidates.extend(dirs.iter().map(|p| p.join(&exe)));
    }
    if let Some(package) = t.package() {
        let mut prefixes = dirs;
        prefixes.push(home.join(r"AppData\Roaming\npm"));
        if let Some(p) = env::var_os("npm_config_prefix") {
            prefixes.push(p.into());
        }
        if let Ok(rc) = fs::read_to_string(home.join(".npmrc")) {
            for line in rc.lines() {
                if let Some((key, value)) = line.trim().split_once('=')
                    && key.trim() == "prefix"
                {
                    prefixes.push(value.trim().trim_matches('"').into());
                }
            }
        }
        prefixes.extend(
            candidates
                .iter()
                .filter_map(|p| p.parent().map(Path::to_path_buf)),
        );
        let mut seen = HashSet::new();
        for raw_prefix in prefixes {
            let prefix = normalize_probe_path(&raw_prefix);
            if engine::safe_path(&prefix).is_err() || !seen.insert(norm_path(&prefix)) {
                continue;
            }
            let file = prefix
                .join("node_modules")
                .join(package.replace('/', r"\"))
                .join("package.json");
            if let Some(data) = json(&file) {
                let local = npm(&prefix, package, &data).ok_or("npm 安装身份不完整")?;
                if !local.exe_path.is_file() {
                    return Err("npm 入口缺失".into());
                }
                found.push(local);
            } else if file.try_exists().map_err(|e| e.to_string())? {
                return Err("npm package.json 无法解析".into());
            }
        }
    }
    let mut seen = HashSet::new();
    for raw_exe in candidates {
        let exe = normalize_probe_path(&raw_exe);
        if engine::safe_path(&exe).is_err()
            || !seen.insert(norm_path(&exe))
            || !exe.is_file()
            || !exe
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("exe"))
        {
            continue;
        }
        let expected = app.or_else(|| id.strip_suffix("_cli"));
        if expected.is_some_and(|name| {
            !exe.file_stem()
                .is_some_and(|x| x.eq_ignore_ascii_case(name))
        }) {
            return Err("安装目标名称不符".into());
        }
        let dir = exe.parent().ok_or("安装路径无效")?;
        let registered = winapi::winget_identity(dir);
        let kind = if let Some(pkg) = registered.filter(|p| source::winget_package_allowed(t, p)) {
            InstallKind::Winget { package_id: pkg }
        } else if app.is_some()
            || id == "gpt_desktop"
            || dir.join("unins000.exe").is_file()
            || dir.join("Uninstall Antigravity.exe").is_file()
            || dir.join(r"resources\app\product.json").is_file()
        {
            InstallKind::Native
        } else {
            InstallKind::Portable
        };
        let version = if app.is_some() {
            version(dir, &exe)
        } else {
            winapi::pe_version(&exe).or_else(|| {
                if run_cli && id == "agy_cli" {
                    agy_version(&exe)
                } else {
                    None
                }
            })
        }
        .unwrap_or_default();
        found.push(LocalInstall {
            version,
            scope: scope(dir),
            kind,
            install_dir: dir.into(),
            exe_path: exe,
        });
    }
    Ok(unique(found))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn nondefault_prefix_and_multiple_copies() {
        let package = "@openai/codex";
        let data = json!({"name":package,"version":"1.2.3","bin":{"codex":"./bin/codex.js"}});
        let p = Path::new(r"E:\Env\nodejs");
        let a = npm(p, package, &data).unwrap();
        assert_eq!(
            a.exe_path,
            Path::new(r"E:\Env\nodejs\node_modules\@openai\codex\bin\codex.js")
        );
        assert_eq!(
            a.kind,
            InstallKind::NpmGlobal {
                prefix: p.into(),
                package: package.into()
            }
        );
        assert!(matches!(
            unique(vec![a.clone(), a.clone()]),
            Detection::Single(_)
        ));
        let b = npm(Path::new(r"C:\user\npm"), package, &data).unwrap();
        assert!(matches!(unique(vec![a, b]), Detection::Conflict(_)));
        assert!(npm(p, "other", &data).is_none());
    }
    #[test]
    fn npm_script_cannot_escape_prefix() {
        for bin in ["../../evil.exe", r"D:\evil.exe", r"..\evil.js"] {
            assert!(
                npm(
                    Path::new(r"C:\npm"),
                    "pkg",
                    &json!({"name":"pkg","version":"1.2.3","bin":bin})
                )
                .is_none()
            )
        }
    }
    #[test]
    fn product_versions_precede_base_and_skip_invalid_fields() {
        let mut j = json!({"ideVersion":"2.9.0", "windsurfVersion":"3.17.21",
            "applicationVersion":"2.8.0", "version":"1.107.0"});
        let exe = Path::new("");
        for (field, expected) in [
            ("ideVersion", "2.9.0"),
            ("windsurfVersion", "3.17.21"),
            ("applicationVersion", "2.8.0"),
            ("version", "1.107.0"),
        ] {
            assert_eq!(product_version(&j, exe).unwrap(), expected);
            j[field] = json!("invalid");
        }
        assert_eq!(product_version(&j, exe), None);
    }
    #[test]
    fn catalog_finds_local_agy_without_running_it() {
        let root = winapi::unique_temp_path(&env::temp_dir().join("agentbox-agy"));
        let exe = root.join(r"AppData\Local\agy\bin\agy.exe");
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"no version resource").unwrap();
        let cfg = AppConfig {
            user_home: root.to_str().unwrap().into(),
            ..Default::default()
        };
        let catalog = probe_catalog(&cfg);
        let (_, agy) = catalog
            .into_iter()
            .find(|(t, _)| t.id() == "agy_cli")
            .unwrap();
        let found = match agy.unwrap() {
            Detection::Single(l) => vec![l],
            Detection::Conflict(items) => items,
            Detection::Missing => vec![],
        };
        assert!(
            found
                .iter()
                .any(|l| l.exe_path == exe && l.version.is_empty())
        );
        fs::remove_file(&exe).unwrap();
        for dir in exe.ancestors().skip(1).take_while(|p| p.starts_with(&root)) {
            fs::remove_dir(dir).unwrap();
        }
    }
    #[test]
    fn agy_output_uses_first_valid_version() {
        assert_eq!(
            cli_version(b"agy version v1.2.3 (build 123)").unwrap(),
            "v1.2.3"
        );
        assert_eq!(cli_version(b"agy 2026 1..0 2.10.0\r\n").unwrap(), "2.10.0");
        assert_eq!(cli_version(b"agy 2026"), None);
        assert_eq!(cli_version(b"agy unknown"), None);
    }
    #[test]
    fn machine_scope_uses_path_components() {
        assert_eq!(
            scope(Path::new(r"D:\Program Files\Cursor")),
            InstallScope::Machine
        );
        assert_eq!(
            scope(Path::new(r"D:\Program Files Other\Cursor")),
            InstallScope::User
        );
    }
    #[test]
    fn unique_deduplicates_case_and_separator_variants() {
        let official = LocalInstall {
            exe_path: PathBuf::from(r"C:\Users\cc\AppData\Local\agy\bin\agy.exe"),
            install_dir: PathBuf::from(r"C:\Users\cc\AppData\Local\agy\bin"),
            version: "1.5.31".into(),
            kind: InstallKind::Portable,
            scope: InstallScope::User,
        };
        let dup_same_exe = LocalInstall {
            exe_path: PathBuf::from(r"c:/Users/cc/AppData/Local/agy/bin/AGY.EXE"),
            version: String::new(),
            ..official.clone()
        };
        assert!(matches!(
            unique(vec![official, dup_same_exe]),
            Detection::Single(kept) if kept.version == "1.5.31"
        ));
    }
}

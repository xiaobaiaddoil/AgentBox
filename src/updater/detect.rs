use super::*;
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
    let custom = t.custom.as_ref();
    if let Some(p) = custom
        .and_then(|s| s.exe_path.as_ref())
        .or_else(|| cfg.custom_tool_paths.get(id))
    {
        candidates.push(PathBuf::from(p))
    }
    if id == "ag_agent" {
        candidates.extend(cfg.agent_candidates.iter().map(PathBuf::from))
    }
    if id == "ag_ide" {
        candidates.push(cfg.ide_exe.clone().into())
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
        candidates.push(home.join(r".gemini\bin\agy.exe"))
    }
    if id == "claude_cli" {
        candidates.push(programs.join(r"claude-code\claude.exe"))
    }
    if let Some(name) = id.strip_suffix("_cli").filter(|_| custom.is_none()) {
        let exe = format!("{name}.exe");
        candidates.push(home.join(r".local\bin").join(&exe));
        candidates.extend(dirs.iter().map(|p| p.join(&exe)));
    }
    if let Some(package) = t.package() {
        let mut prefixes = dirs;
        prefixes.push(home.join(r"AppData\Roaming\npm"));
        if let Some(p) = env::var_os("npm_config_prefix") {
            prefixes.push(p.into())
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
        let expected = app.or_else(|| id.strip_suffix("_cli").filter(|_| custom.is_none()));
        if expected.is_some_and(|name| {
            !exe.file_stem()
                .is_some_and(|x| x.eq_ignore_ascii_case(name))
        }) {
            return Err("安装目标名称不符".into());
        }
        let dir = exe.parent().ok_or("安装路径无效")?;
        if custom.is_some_and(|s| s.package.is_some()) {
            continue;
        }
        let registered = winapi::winget_identity(dir);
        if let Some(pkg) = custom.and_then(|s| s.package_id.as_ref())
            && !registered
                .as_deref()
                .is_some_and(|r| r.eq_ignore_ascii_case(pkg))
        {
            return Err("WinGet 安装目录与包注册不匹配".into());
        }
        let kind = if let Some(pkg) = registered.filter(|p| source::winget_package_allowed(t, p)) {
            InstallKind::Winget { package_id: pkg }
        } else if custom
            .is_some_and(|s| matches!(s.installer, Some(Installer::Inno | Installer::Nsis)))
            || app.is_some()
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyRole {
    /// Matches official documented path / active registered install — recommended to keep.
    OfficialCanonical,
    /// Non-official legacy or redundant path — safe to auto-clean.
    RemovableDuplicate,
    /// Ambiguous, newer non-official copy, or native directory requiring manual review.
    ManualReview,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CleanupMethod {
    /// Safely delete single user-scope portable executable (exclusive handle, no reparse/hardlink).
    DeletePortableFile,
    /// Run `node.exe npm-cli.js uninstall --global --prefix <prefix> <package>`.
    NpmUninstall { prefix: PathBuf, package: String },
    /// Run verified `winget.exe uninstall --id <package_id> --exact --disable-interactivity`.
    WingetUninstall { package_id: String },
    /// Native multi-file directory, MSIX, or machine-scope copy — never blindly deleted.
    ManualNativeUninstall,
}

impl CleanupMethod {
    pub fn is_automated(&self) -> bool {
        !matches!(self, Self::ManualNativeUninstall)
    }

    pub fn describe(&self) -> String {
        match self {
            Self::DeletePortableFile => "安全删除该非官方便携可执行文件".into(),
            Self::NpmUninstall { prefix, package } => {
                format!("通过 npm 卸载 {package}（prefix: {}）", prefix.display())
            }
            Self::WingetUninstall { package_id } => format!("通过 WinGet 卸载 {package_id}"),
            Self::ManualNativeUninstall => "需通过 Windows 卸载程序或打开所在目录手动移除".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyDiagnosis {
    pub install: LocalInstall,
    pub role: CopyRole,
    pub active_in_path: bool,
    pub cleanup: Option<CleanupMethod>,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictDiagnosis {
    pub cause: String,
    pub official_path_guide: String,
    pub copies: Vec<CopyDiagnosis>,
}

impl ConflictDiagnosis {
    pub fn official_count(&self) -> usize {
        self.copies
            .iter()
            .filter(|c| c.role == CopyRole::OfficialCanonical)
            .count()
    }

    pub fn removable_copies(&self) -> Vec<&CopyDiagnosis> {
        self.copies
            .iter()
            .filter(|c| {
                c.role == CopyRole::RemovableDuplicate
                    && c.cleanup.as_ref().is_some_and(CleanupMethod::is_automated)
            })
            .collect()
    }

    pub fn can_auto_clean(&self) -> bool {
        self.official_count() == 1 && !self.removable_copies().is_empty()
    }
}

fn norm_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', r"\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn path_match_index(copy: &LocalInstall, path_dirs: &[String]) -> Option<usize> {
    let dir = match &copy.kind {
        InstallKind::NpmGlobal { prefix, .. } => norm_path(prefix),
        InstallKind::Portable | InstallKind::Native | InstallKind::Winget { .. } => {
            norm_path(&copy.install_dir)
        }
        InstallKind::Msix { .. } => return None,
    };
    path_dirs.iter().position(|p| p == &dir)
}

fn is_strictly_newer(a: &LocalInstall, b: &LocalInstall) -> bool {
    matches!(
        (Version::parse(&a.version), Version::parse(&b.version)),
        (Ok(va), Ok(vb)) if va > vb
    )
}

pub(super) fn cleanup_method_for(target: &Target, copy: &LocalInstall) -> CleanupMethod {
    match &copy.kind {
        InstallKind::Portable
            if copy.scope == InstallScope::User
                && engine::safe_path(&copy.exe_path).is_ok()
                && !engine::shared_host(&copy.exe_path)
                && copy
                    .exe_path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe")) =>
        {
            CleanupMethod::DeletePortableFile
        }
        InstallKind::NpmGlobal { prefix, package }
            if copy.scope == InstallScope::User
                && engine::safe_path(prefix).is_ok()
                && npm_name(package)
                && target.package() == Some(package.as_str()) =>
        {
            CleanupMethod::NpmUninstall {
                prefix: prefix.clone(),
                package: package.clone(),
            }
        }
        InstallKind::Winget { package_id }
            if copy.scope == InstallScope::User
                && atom(package_id)
                && package_id.contains('.')
                && source::winget_package_allowed(target, package_id)
                && !copy.version.is_empty()
                && Version::parse(&copy.version).is_ok() =>
        {
            CleanupMethod::WingetUninstall {
                package_id: package_id.clone(),
            }
        }
        _ => CleanupMethod::ManualNativeUninstall,
    }
}

fn official_gui_dir_name(id: &str) -> Option<&'static str> {
    match id {
        "ag_agent" => Some("Antigravity"),
        "ag_ide" => Some("Antigravity IDE"),
        "cursor" => Some("Cursor"),
        "windsurf" => Some("Windsurf"),
        _ => None,
    }
}

pub fn diagnose_conflict(
    cfg: &AppConfig,
    target: &Target,
    copies: &[LocalInstall],
) -> ConflictDiagnosis {
    let paths = env::var_os("PATH").unwrap_or_default();
    let path_dirs: Vec<String> = env::split_paths(&paths)
        .filter(|p| p.is_absolute())
        .map(|p| norm_path(&p))
        .collect();
    diagnose_conflict_with(cfg, target, copies, &path_dirs, |dir| {
        winapi::is_registered_uninstall_dir(dir)
    })
}

pub(super) fn diagnose_conflict_with(
    cfg: &AppConfig,
    target: &Target,
    copies: &[LocalInstall],
    path_dirs: &[String],
    mut is_registered: impl FnMut(&Path) -> bool,
) -> ConflictDiagnosis {
    let home = Path::new(&cfg.user_home);
    let id = target.id();
    let path_indices: Vec<Option<usize>> = copies
        .iter()
        .map(|c| path_match_index(c, path_dirs))
        .collect();
    let best_path_idx = path_indices.iter().flatten().copied().min();
    let active_flags: Vec<bool> = path_indices
        .iter()
        .map(|idx| idx.is_some() && *idx == best_path_idx)
        .collect();
    let unique_active = {
        let mut iter = active_flags
            .iter()
            .enumerate()
            .filter_map(|(i, &active)| active.then_some(i));
        match (iter.next(), iter.next()) {
            (Some(i), None) => Some(i),
            _ => None,
        }
    };

    let agy_official = norm_path(&home.join(r"AppData\Local\agy\bin\agy.exe"));
    let agy_legacy = norm_path(&home.join(r".gemini\bin\agy.exe"));
    let claude_native = norm_path(&home.join(r".local\bin\claude.exe"));

    let (canonical, cause, official_path_guide): (Option<usize>, String, String) =
        if let Some(spec) = target.custom_spec() {
            let guide = "自定义程序以配置中指定的应用路径或当前 PATH 唯一生效的 npm prefix 为准。"
                .to_string();
            if let Some(expected) = &spec.exe_path {
                let want = norm_path(Path::new(expected));
                let matches: Vec<usize> = copies
                    .iter()
                    .enumerate()
                    .filter_map(|(i, c)| (norm_path(&c.exe_path) == want).then_some(i))
                    .collect();
                if matches.len() == 1 {
                    (
                        Some(matches[0]),
                        "同时检测到配置指定的目标路径与其他位置的同名副本。".into(),
                        guide,
                    )
                } else {
                    (
                        None,
                        "检测到多个副本，请核对自定义配置路径后清理多余副本。".into(),
                        guide,
                    )
                }
            } else if spec.package.is_some() && unique_active.is_some() {
                (
                    unique_active,
                    "在多个 npm 全局 prefix 中检测到同一个包，当前 PATH 仅生效其中 1 份，其余副本被遮蔽。"
                        .into(),
                    guide,
                )
            } else {
                (
                    None,
                    "检测到多个 npm 全局副本且未在 PATH 中唯一命中，请核对后选择清理多余副本。"
                        .into(),
                    guide,
                )
            }
        } else {
            match id {
                "agy_cli" => {
                    let guide = "官方标准路径：%LocalAppData%\\agy\\bin\\agy.exe（antigravity.google 官方安装脚本默认目录）"
                        .to_string();
                    let official_matches: Vec<usize> = copies
                        .iter()
                        .enumerate()
                        .filter_map(|(i, c)| (norm_path(&c.exe_path) == agy_official).then_some(i))
                        .collect();
                    let has_legacy = copies
                        .iter()
                        .any(|c| norm_path(&c.exe_path) == agy_legacy);
                    if official_matches.len() == 1 {
                        let cause = if has_legacy {
                            "Antigravity CLI (agy) 官方安装目录已从早期 %UserProfile%\\.gemini\\bin 迁移至 %LocalAppData%\\agy\\bin\\agy.exe，旧目录残留的 agy.exe 导致多副本冲突。"
                        } else {
                            "同时检测到官方标准目录 (%LocalAppData%\\agy\\bin\\agy.exe) 与其他非标准路径的 agy.exe 副本，导致更新器无法确定唯一目标。"
                        };
                        (Some(official_matches[0]), cause.into(), guide)
                    } else {
                        (
                            None,
                            "在多个非官方路径检测到 agy.exe 副本，均不位于官方标准路径 %LocalAppData%\\agy\\bin\\agy.exe，请核对后清理或改用官方脚本重装。"
                                .into(),
                            guide,
                        )
                    }
                }
                "claude_cli" => {
                    let guide = "Anthropic 官方 Windows 原生路径为 %UserProfile%\\.local\\bin\\claude.exe；若使用 npm 全局安装，应仅保留当前 PATH 生效的唯一 npm prefix。"
                        .to_string();
                    let native_idx = copies
                        .iter()
                        .position(|c| norm_path(&c.exe_path) == claude_native);
                    match (native_idx, unique_active) {
                        (Some(ni), Some(ai)) if ni == ai => (
                            Some(ni),
                            "同时检测到官方原生路径 (%UserProfile%\\.local\\bin\\claude.exe) 与其他渠道（npm / WinGet / 旧目录）副本，当前 PATH 已优先命中官方原生副本。"
                                .into(),
                            guide,
                        ),
                        (Some(ni), None) => (
                            Some(ni),
                            "同时检测到官方原生路径 (%UserProfile%\\.local\\bin\\claude.exe) 与其他非标准路径副本。"
                                .into(),
                            guide,
                        ),
                        (None, Some(ai)) => (
                            Some(ai),
                            "在多个安装渠道或 npm prefix 中检测到重复的 Claude Code CLI，当前 PATH 仅生效其中 1 份，其余副本已被遮蔽。"
                                .into(),
                            guide,
                        ),
                        (Some(ni), Some(ai)) => {
                            if is_strictly_newer(&copies[ai], &copies[ni]) {
                                (
                                    Some(ai),
                                    "同时存在当前 PATH 生效的新版渠道副本与未生效的旧版原生路径副本，其余副本已被遮蔽。"
                                        .into(),
                                    guide,
                                )
                            } else {
                                (
                                    None,
                                    "同时存在官方原生路径 (%UserProfile%\\.local\\bin\\claude.exe) 与 PATH 优先命中的另一渠道副本，请确认希望保留的安装渠道后再清理多余副本。"
                                        .into(),
                                    guide,
                                )
                            }
                        }
                        (None, None) => (
                            None,
                            "检测到多个 Claude Code CLI 副本且未在 PATH 中唯一命中，请核对版本与路径后清理多余副本。"
                                .into(),
                            guide,
                        ),
                    }
                }
                "codex_cli" | "gemini_cli" => {
                    let guide = if id == "codex_cli" {
                        "官方推荐使用 npm 全局安装（@openai/codex），本机应仅保留当前 PATH 生效的唯一 npm prefix 副本。"
                    } else {
                        "官方推荐使用 npm 全局安装（@google/gemini-cli），本机应仅保留当前 PATH 生效的唯一 npm prefix 副本。"
                    }
                    .to_string();
                    if let Some(ai) = unique_active {
                        (
                            Some(ai),
                            "检测到多个 npm prefix 或多渠道重复安装（常见于切换 Node/npm 全局目录后残留旧副本），当前 PATH 仅命中其中 1 份，其余副本已被遮蔽。"
                                .into(),
                            guide,
                        )
                    } else {
                        (
                            None,
                            "检测到多个安装副本但均未出现在当前 PATH 中，无法自动确定生效副本，请核对后清理多余副本。"
                                .into(),
                            guide,
                        )
                    }
                }
                "gpt_desktop" => {
                    let guide = "官方 Windows 桌面端通过 Microsoft Store (MSIX: OpenAI.Codex_2p2nqsd0c76g0) 分发。"
                        .to_string();
                    let store_matches: Vec<usize> = copies
                        .iter()
                        .enumerate()
                        .filter_map(|(i, c)| {
                            matches!(&c.kind, InstallKind::Msix { package_family } if package_family == DESKTOP)
                                .then_some(i)
                        })
                        .collect();
                    if store_matches.len() == 1 {
                        (
                            Some(store_matches[0]),
                            "同时检测到 Microsoft Store 官方应用包 (OpenAI.Codex) 与其他旧版包或独立可执行副本。"
                                .into(),
                            guide,
                        )
                    } else {
                        (
                            None,
                            "检测到多个桌面端副本，请通过 Windows「已安装的应用」保留唯一官方版本。"
                                .into(),
                            guide,
                        )
                    }
                }
                _ if official_gui_dir_name(id).is_some() => {
                    let app_name = official_gui_dir_name(id).unwrap();
                    let guide = format!(
                        "官方默认用户安装目录为 %LocalAppData%\\Programs\\{app_name}，或以 Windows 卸载注册表登记的正式安装目录为准。"
                    );
                    let default_dir =
                        norm_path(&home.join(r"AppData\Local\Programs").join(app_name));
                    let registered_matches: Vec<usize> = copies
                        .iter()
                        .enumerate()
                        .filter_map(|(i, c)| is_registered(&c.install_dir).then_some(i))
                        .collect();
                    let default_matches: Vec<usize> = copies
                        .iter()
                        .enumerate()
                        .filter_map(|(i, c)| (norm_path(&c.install_dir) == default_dir).then_some(i))
                        .collect();
                    if registered_matches.len() == 1 {
                        (
                            Some(registered_matches[0]),
                            "同时检测到 Windows 卸载注册表登记的正式安装目录与未登记目录（常见于更改安装路径或残留旧目录）。"
                                .into(),
                            guide,
                        )
                    } else if registered_matches.is_empty() && default_matches.len() == 1 {
                        (
                            Some(default_matches[0]),
                            "同时检测到官方默认用户目录与其他目录副本（可能同时存在用户级与系统级安装）。"
                                .into(),
                            guide,
                        )
                    } else {
                        (
                            None,
                            "同时检测到多个桌面程序安装目录（例如用户级与系统级并存），请通过 Windows「已安装的应用」卸载多余版本。"
                                .into(),
                            guide,
                        )
                    }
                }
                _ => (
                    None,
                    "检测到多个安装副本，请核对路径与版本后保留唯一副本。".into(),
                    "请保留唯一正式安装路径并移除其余旧副本。".into(),
                ),
            }
        };

    let mut diagnosed: Vec<CopyDiagnosis> = copies
        .iter()
        .enumerate()
        .map(|(i, copy)| {
            let active_in_path = active_flags[i];
            if canonical == Some(i) {
                let reason = if id == "agy_cli" && norm_path(&copy.exe_path) == agy_official {
                    if active_in_path {
                        "位于官方标准安装路径 (%LocalAppData%\\agy\\bin\\agy.exe) 且当前 PATH 优先命中，推荐保留。"
                    } else {
                        "位于官方标准安装路径 (%LocalAppData%\\agy\\bin\\agy.exe)，推荐保留。"
                    }
                } else if id == "claude_cli" && norm_path(&copy.exe_path) == claude_native {
                    if active_in_path {
                        "位于 Anthropic 官方原生安装路径 (%UserProfile%\\.local\\bin\\claude.exe) 且当前 PATH 生效，推荐保留。"
                    } else {
                        "位于 Anthropic 官方原生安装路径 (%UserProfile%\\.local\\bin\\claude.exe)，推荐保留。"
                    }
                } else if matches!(&copy.kind, InstallKind::Msix { package_family } if package_family == DESKTOP) {
                    "Microsoft Store 官方分发包 (OpenAI.Codex)，推荐保留。"
                } else if active_in_path {
                    "当前系统 PATH 优先命中的生效安装路径，推荐保留。"
                } else if official_gui_dir_name(id).is_some() {
                    "系统卸载注册表登记或官方默认安装目录，推荐保留。"
                } else {
                    "匹配推荐主路径，建议保留。"
                };
                CopyDiagnosis {
                    install: copy.clone(),
                    role: CopyRole::OfficialCanonical,
                    active_in_path,
                    cleanup: None,
                    reason: reason.into(),
                }
            } else {
                let method = cleanup_method_for(target, copy);
                if let Some(ci) = canonical {
                    let version_probed = Version::parse(&copy.version).is_ok()
                        && Version::parse(&copies[ci].version).is_ok();
                    if !version_probed {
                        CopyDiagnosis {
                            install: copy.clone(),
                            role: CopyRole::ManualReview,
                            active_in_path,
                            cleanup: Some(method),
                            reason: "版本号尚未核验（未知版本无法确认新旧顺序），请先点击「检查」获取各副本版本后再清理。"
                                .into(),
                        }
                    } else if is_strictly_newer(copy, &copies[ci]) {
                        CopyDiagnosis {
                            install: copy.clone(),
                            role: CopyRole::ManualReview,
                            active_in_path,
                            cleanup: Some(method),
                            reason: "虽不在推荐主路径，但版本号高于推荐副本，请核对后再决定清理或升级官方副本。"
                                .into(),
                        }
                    } else if method.is_automated() {
                        let reason = if id == "agy_cli" && norm_path(&copy.exe_path) == agy_legacy {
                            "早期版本迁路径前的非官方旧副本 (%UserProfile%\\.gemini\\bin\\agy.exe)，已被官方目录替代，建议删除。"
                        } else if matches!(copy.kind, InstallKind::NpmGlobal { .. }) {
                            "未被当前 PATH 命中的冗余 npm 全局副本，建议通过 npm uninstall 卸载。"
                        } else if matches!(copy.kind, InstallKind::Winget { .. }) {
                            "被当前生效通道遮蔽的冗余 WinGet 副本，建议通过 WinGet 卸载。"
                        } else {
                            "位于非官方路径的多余便携副本，建议删除。"
                        };
                        CopyDiagnosis {
                            install: copy.clone(),
                            role: CopyRole::RemovableDuplicate,
                            active_in_path,
                            cleanup: Some(method),
                            reason: reason.into(),
                        }
                    } else {
                        CopyDiagnosis {
                            install: copy.clone(),
                            role: CopyRole::ManualReview,
                            active_in_path,
                            cleanup: Some(method),
                            reason: "非推荐路径的原生目录或系统级应用，为防误删请通过 Windows 卸载程序或打开目录手动移除。"
                                .into(),
                        }
                    }
                } else {
                    let reason = if !method.is_automated() {
                        "原生目录或系统级安装，请先人工核对后通过系统卸载程序处理。"
                    } else if active_in_path {
                        "当前 PATH 命中此副本，但与另一路径/渠道冲突，请确认保留哪一份。"
                    } else {
                        "未自动确定唯一官方主副本，请核对版本与路径后按需清理多余副本。"
                    };
                    CopyDiagnosis {
                        install: copy.clone(),
                        role: CopyRole::ManualReview,
                        active_in_path,
                        cleanup: Some(method),
                        reason: reason.into(),
                    }
                }
            }
        })
        .collect();

    diagnosed.sort_by_key(|c| match c.role {
        CopyRole::OfficialCanonical => 0,
        CopyRole::RemovableDuplicate => 1,
        CopyRole::ManualReview => 2,
    });

    ConflictDiagnosis {
        cause,
        official_path_guide,
        copies: diagnosed,
    }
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
    fn agy_conflict_identifies_official_path_and_legacy_gemini_copy() {
        let cfg = AppConfig {
            user_home: r"C:\Users\cc".into(),
            ..Default::default()
        };
        let target = Target {
            id: "agy_cli".into(),
            custom: None,
            trusted: true,
        };
        let official = LocalInstall {
            exe_path: PathBuf::from(r"C:\Users\cc\AppData\Local\agy\bin\agy.exe"),
            install_dir: PathBuf::from(r"C:\Users\cc\AppData\Local\agy\bin"),
            version: "1.5.31".into(),
            kind: InstallKind::Portable,
            scope: InstallScope::User,
        };
        let legacy = LocalInstall {
            exe_path: PathBuf::from(r"C:\Users\cc\.gemini\bin\agy.exe"),
            install_dir: PathBuf::from(r"C:\Users\cc\.gemini\bin"),
            version: "1.5.24".into(),
            kind: InstallKind::Portable,
            scope: InstallScope::User,
        };
        let path_dirs = vec![r"c:\users\cc\appdata\local\agy\bin".into()];
        let diag = diagnose_conflict_with(
            &cfg,
            &target,
            &[legacy.clone(), official.clone()],
            &path_dirs,
            |_| false,
        );
        assert!(diag.can_auto_clean());
        assert_eq!(diag.official_count(), 1);
        assert_eq!(diag.copies[0].role, CopyRole::OfficialCanonical);
        assert_eq!(diag.copies[0].install.exe_path, official.exe_path);
        assert!(diag.copies[0].active_in_path);
        assert!(diag.copies[0].cleanup.is_none());
        assert_eq!(diag.copies[1].role, CopyRole::RemovableDuplicate);
        assert_eq!(diag.copies[1].install.exe_path, legacy.exe_path);
        assert_eq!(diag.copies[1].cleanup, Some(CleanupMethod::DeletePortableFile));
        assert!(diag.cause.contains(".gemini\\bin"));
        assert!(diag.official_path_guide.contains("%LocalAppData%\\agy\\bin\\agy.exe"));

        // Safety: if the legacy copy is strictly newer than official, require manual review.
        let newer_legacy = LocalInstall {
            version: "1.6.0".into(),
            ..legacy
        };
        let guarded = diagnose_conflict_with(
            &cfg,
            &target,
            &[official, newer_legacy],
            &path_dirs,
            |_| false,
        );
        assert!(!guarded.can_auto_clean());
        assert_eq!(guarded.copies[1].role, CopyRole::ManualReview);
    }

    #[test]
    fn npm_multi_prefix_conflict_keeps_active_path_and_marks_shadowed_uninstall() {
        let cfg = AppConfig {
            user_home: r"C:\Users\cc".into(),
            ..Default::default()
        };
        let target = Target {
            id: "codex_cli".into(),
            custom: None,
            trusted: true,
        };
        let active = LocalInstall {
            exe_path: PathBuf::from(r"E:\Env\nodejs\node_modules\@openai\codex\bin\codex.js"),
            install_dir: PathBuf::from(r"E:\Env\nodejs\node_modules\@openai\codex"),
            version: "0.177.4".into(),
            kind: InstallKind::NpmGlobal {
                prefix: PathBuf::from(r"E:\Env\nodejs"),
                package: "@openai/codex".into(),
            },
            scope: InstallScope::User,
        };
        let shadowed = LocalInstall {
            exe_path: PathBuf::from(
                r"C:\Users\cc\AppData\Roaming\npm\node_modules\@openai\codex\bin\codex.js",
            ),
            install_dir: PathBuf::from(
                r"C:\Users\cc\AppData\Roaming\npm\node_modules\@openai\codex",
            ),
            version: "0.150.0".into(),
            kind: InstallKind::NpmGlobal {
                prefix: PathBuf::from(r"C:\Users\cc\AppData\Roaming\npm"),
                package: "@openai/codex".into(),
            },
            scope: InstallScope::User,
        };
        let path_dirs = vec![
            r"e:\env\nodejs".into(),
            r"c:\users\cc\appdata\roaming\npm".into(),
        ];
        let diag =
            diagnose_conflict_with(&cfg, &target, &[shadowed, active], &path_dirs, |_| false);
        assert!(diag.can_auto_clean());
        assert_eq!(diag.copies[0].role, CopyRole::OfficialCanonical);
        assert!(diag.copies[0].active_in_path);
        assert_eq!(diag.copies[1].role, CopyRole::RemovableDuplicate);
        assert!(!diag.copies[1].active_in_path);
        assert_eq!(
            diag.copies[1].cleanup,
            Some(CleanupMethod::NpmUninstall {
                prefix: PathBuf::from(r"C:\Users\cc\AppData\Roaming\npm"),
                package: "@openai/codex".into(),
            })
        );
    }

    #[test]
    fn gui_native_conflict_never_recommends_raw_directory_deletion() {
        let cfg = AppConfig {
            user_home: r"C:\Users\cc".into(),
            ..Default::default()
        };
        let target = Target {
            id: "ag_ide".into(),
            custom: None,
            trusted: true,
        };
        let registered = LocalInstall {
            exe_path: PathBuf::from(r"D:\Program Files\Antigravity IDE\Antigravity IDE.exe"),
            install_dir: PathBuf::from(r"D:\Program Files\Antigravity IDE"),
            version: "2.9.0".into(),
            kind: InstallKind::Native,
            scope: InstallScope::Machine,
        };
        let extra = LocalInstall {
            exe_path: PathBuf::from(
                r"C:\Users\cc\AppData\Local\Programs\Antigravity IDE\Antigravity IDE.exe",
            ),
            install_dir: PathBuf::from(r"C:\Users\cc\AppData\Local\Programs\Antigravity IDE"),
            version: "2.8.0".into(),
            kind: InstallKind::Native,
            scope: InstallScope::User,
        };
        let diag = diagnose_conflict_with(&cfg, &target, &[extra, registered], &[], |dir| {
            dir == Path::new(r"D:\Program Files\Antigravity IDE")
        });
        assert!(!diag.can_auto_clean());
        assert_eq!(diag.copies[0].role, CopyRole::OfficialCanonical);
        assert_eq!(diag.copies[1].role, CopyRole::ManualReview);
        assert_eq!(
            diag.copies[1].cleanup,
            Some(CleanupMethod::ManualNativeUninstall)
        );
    }

    #[test]
    fn unprobed_version_and_machine_npm_or_winget_require_manual_review_and_unique_dedups_path() {
        let cfg = AppConfig {
            user_home: r"C:\Users\cc".into(),
            ..Default::default()
        };
        let target = Target {
            id: "agy_cli".into(),
            custom: None,
            trusted: true,
        };
        let official = LocalInstall {
            exe_path: PathBuf::from(r"C:\Users\cc\AppData\Local\agy\bin\agy.exe"),
            install_dir: PathBuf::from(r"C:\Users\cc\AppData\Local\agy\bin"),
            version: "1.5.31".into(),
            kind: InstallKind::Portable,
            scope: InstallScope::User,
        };
        let unprobed = LocalInstall {
            exe_path: PathBuf::from(r"C:\Users\cc\.gemini\bin\agy.exe"),
            install_dir: PathBuf::from(r"C:\Users\cc\.gemini\bin"),
            version: String::new(),
            kind: InstallKind::Portable,
            scope: InstallScope::User,
        };
        // Unprobed/empty version copy must NEVER be marked RemovableDuplicate.
        let diag = diagnose_conflict_with(
            &cfg,
            &target,
            &[official.clone(), unprobed.clone()],
            &[r"c:\users\cc\appdata\local\agy\bin".into()],
            |_| false,
        );
        assert!(!diag.can_auto_clean());
        assert_eq!(diag.copies[1].role, CopyRole::ManualReview);

        // unique() deduplicates identical exe_path even with different case/version.
        let dup_same_exe = LocalInstall {
            exe_path: PathBuf::from(r"c:/Users/cc/AppData/Local/agy/bin/AGY.EXE"),
            version: String::new(),
            ..official.clone()
        };
        assert!(matches!(
            unique(vec![official, dup_same_exe]),
            Detection::Single(kept) if kept.version == "1.5.31"
        ));

        // Machine-scope npm and winget copies must downgrade to ManualNativeUninstall.
        let codex_target = Target {
            id: "codex_cli".into(),
            custom: None,
            trusted: true,
        };
        let machine_npm = LocalInstall {
            exe_path: PathBuf::from(r"C:\Program Files\nodejs\node_modules\@openai\codex\bin\codex.js"),
            install_dir: PathBuf::from(r"C:\Program Files\nodejs\node_modules\@openai\codex"),
            version: "0.170.0".into(),
            kind: InstallKind::NpmGlobal {
                prefix: PathBuf::from(r"C:\Program Files\nodejs"),
                package: "@openai/codex".into(),
            },
            scope: InstallScope::Machine,
        };
        assert_eq!(
            cleanup_method_for(&codex_target, &machine_npm),
            CleanupMethod::ManualNativeUninstall
        );
        let machine_wg = LocalInstall {
            exe_path: PathBuf::from(r"C:\Program Files\Codex\codex.exe"),
            install_dir: PathBuf::from(r"C:\Program Files\Codex"),
            version: "0.170.0".into(),
            kind: InstallKind::Winget {
                package_id: "OpenAI.Codex".into(),
            },
            scope: InstallScope::Machine,
        };
        assert_eq!(
            cleanup_method_for(&codex_target, &machine_wg),
            CleanupMethod::ManualNativeUninstall
        );
    }
}

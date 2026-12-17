use super::*;
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle},
        process::CommandExt,
    },
    process::Command,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_CANCELLED, ERROR_HANDLE_EOF, ERROR_MORE_DATA, GENERIC_READ, GENERIC_WRITE,
        GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    },
    Storage::FileSystem::*,
    System::Threading::{CREATE_NO_WINDOW, GetExitCodeProcess, WaitForSingleObject},
    UI::{Shell::*, WindowsAndMessaging::SW_SHOWNORMAL},
};

const MAX_INSTALLER_BYTES: u64 = 1024 * 1024 * 1024;
const WINGET_NO_APPLICATIONS_FOUND: i32 = 0x8A15_0014u32 as i32;

pub fn component(s: &str) -> bool {
    let stem = s
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !s.is_empty()
        && !s.ends_with([' ', '.'])
        && !s
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*%".contains(c))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p)
                .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
        })
}
pub fn safe_path(p: &Path) -> Result<()> {
    let s = p.to_str().ok_or("非法路径编码")?;
    if !s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        || !s[1..].starts_with(":\\")
        || s[3..]
            .split('\\')
            .any(|c| !component(c) || c.eq_ignore_ascii_case("WindowsApps"))
    {
        return Err("拒绝不安全路径或 WindowsApps 别名".into());
    }
    Ok(())
}
pub fn shared_host(p: &Path) -> bool {
    matches!(
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase()
            .as_str(),
        "node.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "cmd.exe"
            | "conhost.exe"
            | "explorer.exe"
            | "wscript.exe"
            | "cscript.exe"
            | "msiexec.exe"
    )
}
fn io(e: std::io::Error) -> String {
    e.to_string()
}
fn ordinary_dir(attrs: u32) -> bool {
    attrs & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == FILE_ATTRIBUTE_DIRECTORY
}

// Pin each ancestor without FILE_SHARE_DELETE. Inspect the opened object itself,
// never follow a junction while creating the next component.
pub(super) fn directories(dir: &Path, create: bool) -> Result<Vec<File>> {
    safe_path(dir)?;
    let mut locks = vec![];
    let mut parts: Vec<_> = dir.ancestors().collect();
    parts.reverse();
    for part in parts {
        if create && part.parent().is_some() {
            match fs::create_dir(part) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(e)),
            }
        }
        let f = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(part)
            .map_err(io)?;
        let meta = f.metadata().map_err(io)?;
        if !ordinary_dir(meta.file_attributes()) {
            return Err("拒绝重解析目录".into());
        }
        locks.push(f);
    }
    Ok(locks)
}
pub(super) fn lock_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(io)?;
    let meta = file.metadata().map_err(io)?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("非法文件".into());
    }
    Ok(file)
}
fn file_info(f: &File) -> Result<((u32, u32, u32), u32)> {
    unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(f.as_raw_handle(), &mut info) == 0 {
            return Err(io(std::io::Error::last_os_error()));
        }
        Ok((
            (
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
            ),
            info.nNumberOfLinks,
        ))
    }
}
fn identity(f: &File) -> Result<(u32, u32, u32)> {
    let (id, links) = file_info(f)?;
    if links != 1 {
        return Err("拒绝硬链接".into());
    }
    Ok(id)
}
fn hardlink_paths(path: &Path) -> Result<Vec<PathBuf>> {
    use std::os::windows::ffi::OsStrExt;
    struct FindGuard(HANDLE);
    impl Drop for FindGuard {
        fn drop(&mut self) {
            if self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    FindClose(self.0);
                }
            }
        }
    }

    safe_path(path)?;
    let raw = path.to_str().ok_or("非法路径编码")?;
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let drive = stripped.get(..2).ok_or("无效驱动器路径")?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();

    let decode = |buf: &[u16], len: u32| -> Result<PathBuf> {
        let limit = (len as usize).min(buf.len());
        let end = buf[..limit].iter().position(|&c| c == 0).unwrap_or(limit);
        let rel = String::from_utf16(&buf[..end]).map_err(|e| e.to_string())?;
        let rel = rel.strip_prefix(r"\\?\").unwrap_or(&rel);
        let full = if rel.starts_with('\\') {
            PathBuf::from(format!("{drive}{rel}"))
        } else if rel.as_bytes().get(1) == Some(&b':') {
            PathBuf::from(rel)
        } else {
            return Err("无法解析硬链接路径".into());
        };
        safe_path(&full)?;
        Ok(full)
    };

    let mut buf = vec![0u16; 512];
    let (guard, first_len) = loop {
        let mut len = buf.len() as u32;
        let h = unsafe { FindFirstFileNameW(wide.as_ptr(), 0, &mut len, buf.as_mut_ptr()) };
        if h != INVALID_HANDLE_VALUE {
            break (FindGuard(h), len);
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_MORE_DATA && (len as usize) > buf.len() && (len as usize) <= 32768 {
            buf.resize(len as usize, 0);
            continue;
        }
        return Err(io(std::io::Error::from_raw_os_error(err as i32)));
    };
    let mut out = vec![decode(&buf, first_len)?];
    loop {
        if out.len() > 64 {
            return Err("硬链接数量过多".into());
        }
        let mut len = buf.len() as u32;
        let ok = unsafe { FindNextFileNameW(guard.0, &mut len, buf.as_mut_ptr()) };
        if ok != 0 {
            out.push(decode(&buf, len)?);
            continue;
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_HANDLE_EOF {
            break;
        }
        if err == ERROR_MORE_DATA && (len as usize) > buf.len() && (len as usize) <= 32768 {
            buf.resize(len as usize, 0);
            continue;
        }
        return Err(io(std::io::Error::from_raw_os_error(err as i32)));
    }
    Ok(out)
}
fn path_under_dir(path: &Path, dir: &Path) -> bool {
    let p = path.to_string_lossy().replace('/', r"\");
    let d = dir
        .to_string_lossy()
        .replace('/', r"\")
        .trim_end_matches('\\')
        .to_owned();
    p.len() > d.len()
        && p.get(..d.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(&d))
        && p.as_bytes().get(d.len()) == Some(&b'\\')
}
// Native-binary npm wrapper packages (e.g. `@anthropic-ai/claude-code`) hardlink
// `bin/<name>.exe` to their platform `optionalDependencies` binary inside `node_modules`.
// Allow such hardlinks strictly for npm global packages when every link stays inside `<prefix>\node_modules\`.
fn verify_local_install_file(l: &LocalInstall, local: &File) -> Result<()> {
    let (id_before, links_before) = file_info(local)?;
    if links_before == 1 {
        return Ok(());
    }
    let InstallKind::NpmGlobal { prefix, .. } = &l.kind else {
        return Err("拒绝硬链接".into());
    };
    let allowed_root = prefix.join("node_modules");
    safe_path(&allowed_root)?;
    let links = hardlink_paths(&l.exe_path)?;
    let (id_after, links_after) = file_info(local)?;
    if id_after != id_before
        || links_after != links_before
        || links.len() != links_before as usize
        || !links.iter().any(|p| {
            p.to_string_lossy()
                .eq_ignore_ascii_case(&l.exe_path.to_string_lossy())
        })
    {
        return Err("本地文件硬链接状态已变化".into());
    }
    if !links.iter().all(|p| path_under_dir(p, &allowed_root)) {
        return Err("拒绝指向包目录之外的硬链接".into());
    }
    Ok(())
}
fn hash_file(f: &mut File, large: bool, cancel: &AtomicBool) -> Result<Vec<u8>> {
    f.rewind().map_err(io)?;
    let mut hash = trust::Hash::new(large)?;
    let mut buf = vec![0; BUFFER];
    loop {
        transport::check(cancel)?;
        let n = f.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        hash.add(&buf[..n])?;
    }
    hash.finish()
}
pub fn cache_root() -> Result<PathBuf> {
    let root = PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("缺少 LOCALAPPDATA")?)
        .join(r"AgentBox\updates");
    safe_path(&root)?;
    Ok(root)
}
fn cache(t: &Target, r: &Release) -> Result<PathBuf> {
    cache_path(&cache_root()?, t, r)
}
fn cache_path(root: &Path, t: &Target, r: &Release) -> Result<PathBuf> {
    let version = r.version.as_deref().unwrap_or("latest");
    if !component(t.id()) || !component(version) {
        return Err("非法缓存标识".into());
    }
    let name = match r.method {
        Method::Npm => "package.tgz",
        Method::Msix => "package.msix",
        Method::Archive => "package.zip",
        _ => "setup.exe",
    };
    let path = root.join(t.id()).join(version).join(name);
    safe_path(&path)?;
    Ok(path)
}

// Mark the exact checked object for deletion while its ancestors remain locked.
fn remove_exact_file(path: &Path) -> Result<bool> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | DELETE)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(io)?;
    let meta = file.metadata().map_err(io)?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Ok(false);
    }
    identity(&file)?;
    let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io(std::io::Error::last_os_error()));
    }
    Ok(true)
}

fn clear_under(dir: &Path, depth: usize) -> Result<usize> {
    let _locks = directories(dir, false)?;
    let mut removed = 0;
    for item in fs::read_dir(dir).map_err(io)? {
        let item = item.map_err(io)?;
        let meta = item.metadata().map_err(io)?;
        let name = item.file_name();
        let Some(name) = name.to_str() else { continue };
        if depth < 2 {
            let valid = if depth == 0 {
                atom(name) && !name.contains('.') && name.len() <= 48
            } else {
                name == "latest" || Version::parse(name).is_ok()
            };
            if valid && ordinary_dir(meta.file_attributes()) {
                removed += clear_under(&item.path(), depth + 1)?;
            }
        } else if matches!(
            name,
            "setup.exe" | "package.tgz" | "package.msix" | "package.zip"
        ) && meta.is_file()
            && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && remove_exact_file(&item.path())?
        {
            removed += 1;
        }
    }
    Ok(removed)
}

#[allow(dead_code, reason = "Stage 2 cache controls")]
pub fn clear_cache() -> Result<usize> {
    let root = cache_root()?;
    match fs::symlink_metadata(&root) {
        Ok(_) => clear_under(&root, 0),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(io(e)),
    }
}

pub struct Artifact {
    pub path: PathBuf,
    pub verification: Verification,
    pub subject: Option<String>,
    pub final_url: String,
    pub digest: Vec<u8>,
    pub identity: (u32, u32, u32),
}
impl Artifact {
    fn unchanged(&self, id: (u32, u32, u32), digest: &[u8]) -> bool {
        self.identity == id && self.digest == digest
    }
}
fn winget() -> Result<PathBuf> {
    detect::package_roots(detect::WINGET)?
        .into_iter()
        .map(|(_, root)| root.join("winget.exe"))
        .find(|p| p.is_file())
        .ok_or("找不到已注册的 WinGet".into())
}
fn manager(r: &Release) -> bool {
    matches!(r.method, Method::Store | Method::Winget(_))
}
fn verify(
    r: &Release,
    path: &Path,
    f: &File,
    actual: &[u8],
    same: bool,
) -> (Verification, Option<String>) {
    let expected = if manager(r) {
        Some("Microsoft Corporation")
    } else {
        r.publisher.as_deref()
    };
    let subject = if r.method == Method::Npm {
        None
    } else {
        trust::publisher(path, f)
    };
    (
        trust::verdict(
            r.digest.as_deref(),
            actual,
            expected,
            subject.as_deref(),
            same,
            r.method == Method::Npm,
        ),
        subject,
    )
}
fn cached(
    path: &Path,
    t: &Target,
    l: Option<&LocalInstall>,
    r: &Release,
    cancel: &AtomicBool,
) -> Result<Option<Artifact>> {
    let mut file = lock_file(path)?;
    let id = identity(&file)?;
    // Never reuse a cached installer without an expected cryptographic digest.
    if r.digest.is_none() {
        return Ok(None);
    }
    let large = r.digest.as_ref().is_some_and(|h| h.len() == 64);
    let digest = hash_file(&mut file, large, cancel)?;
    let (verification, subject) = verify(r, path, &file, &digest, r.identity(t, l, &r.url));
    if verification != Verification::Verified {
        return Ok(None);
    }
    Ok(Some(Artifact {
        path: path.into(),
        identity: id,
        digest,
        verification,
        subject,
        final_url: r.url.clone(),
    }))
}
pub fn prepare(
    t: &Target,
    l: Option<&LocalInstall>,
    r: &Release,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
) -> Result<Artifact> {
    if manager(r) {
        let path = winget()?;
        let mut f = lock_file(&path)?;
        let digest = hash_file(&mut f, false, cancel)?;
        let (verification, subject) = verify(r, &path, &f, &digest, true);
        return Ok(Artifact {
            identity: identity(&f)?,
            path,
            digest,
            verification,
            subject,
            final_url: String::new(),
        });
    }
    let path = cache(t, r)?;
    let _dirs = directories(path.parent().unwrap(), true)?;
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            if let Some(artifact) = cached(&path, t, l, r, cancel)? {
                return Ok(artifact);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io(e)),
    }
    let (tmp, mut f) = winapi::create_unique_temp_file(&path)?;
    let large = r.digest.as_ref().is_some_and(|d| d.len() == 64);
    let result = (|| {
        let id = identity(&f)?;
        let mut h = trust::Hash::new(large)?;
        let final_url = transport::get(
            &r.url,
            &r.hosts(t)?,
            transport::pin_public_dns(t),
            MAX_INSTALLER_BYTES,
            cancel,
            |bytes, p| {
                f.write_all(bytes).map_err(io)?;
                h.add(bytes)?;
                progress(p);
                Ok(())
            },
        )?;
        f.sync_all().map_err(io)?;
        drop(f);
        let digest = h.finish()?;
        transport::check(cancel)?;
        // A rejected redirect must never become a candidate for the next cache hit.
        let rejected = if r.digest.as_ref().is_some_and(|h| h != &digest) {
            Some(Verification::HashMismatch)
        } else if !r.identity(t, l, &final_url) {
            Some(Verification::ProductIdentityMismatch)
        } else {
            None
        };
        if let Some(verification) = rejected {
            fs::remove_file(&tmp).map_err(io)?;
            return Ok(Artifact {
                path,
                identity: id,
                digest,
                verification,
                subject: None,
                final_url,
            });
        }
        winapi::atomic_replace_file(&tmp, &path)?;
        let mut file = lock_file(&path)?;
        if identity(&file)? != id || hash_file(&mut file, large, cancel)? != digest {
            return Err("下载文件被替换".into());
        }
        let (verification, subject) = verify(r, &path, &file, &digest, true);
        Ok(Artifact {
            path,
            identity: id,
            digest,
            verification,
            subject,
            final_url,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub fn setup_args(kind: Installer, dir: &Path) -> Result<(Vec<String>, String)> {
    safe_path(dir)?;
    let s = dir.to_str().unwrap();
    if s[3..].split('\\').count() < 2
        || s.contains(['&', '^', '!', ';', '=', ','])
        || s.to_ascii_lowercase()
            .starts_with(&format!(r"{}windows\", s[..3].to_ascii_lowercase()))
    {
        return Err("拒绝危险安装目录".into());
    }
    match kind {
        Installer::Nsis => Ok((vec!["/S".into()], format!("/D={s}"))),
        Installer::Inno => Ok((
            [
                "/VERYSILENT",
                "/SUPPRESSMSGBOXES",
                "/NORESTART",
                "/NOCLOSEAPPLICATIONS",
                "/MERGETASKS=!runcode",
            ]
            .map(String::from)
            .into(),
            format!("/DIR=\"{s}\""),
        )),
        _ => Err("无效安装器".into()),
    }
}
fn wait(handle: std::os::windows::io::RawHandle) -> Status {
    unsafe {
        let mut exit = 0;
        if WaitForSingleObject(handle, 600_000) != 0 || GetExitCodeProcess(handle, &mut exit) == 0 {
            return Status::DeploymentUnknown;
        }
        if exit == 0 {
            Status::Updated
        } else {
            Status::Failed(format!("安装返回 {exit}"))
        }
    }
}
fn run(cmd: &mut Command) -> Result<Status> {
    let child = cmd.spawn().map_err(io)?;
    Ok(wait(child.as_raw_handle()))
}
fn launch_failure(code: u32) -> Status {
    if code == ERROR_CANCELLED {
        Status::Cancelled
    } else {
        Status::Failed(format!("启动失败 {code}"))
    }
}
// Only called after revalidation, with fixed flags and an official installer.
fn machine(path: &Path, args: &[String], last: &str) -> Status {
    let file: Vec<_> = path.to_str().unwrap().encode_utf16().chain([0]).collect();
    let params: Vec<_> = format!("{} {last}", args.join(" "))
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = windows_sys::core::w!("runas");
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = SW_SHOWNORMAL;
        if ShellExecuteExW(&mut info) == 0 {
            return launch_failure(GetLastError());
        }
        if info.hProcess.is_null() {
            return Status::DeploymentUnknown;
        }
        let process = std::os::windows::io::OwnedHandle::from_raw_handle(info.hProcess);
        wait(process.as_raw_handle())
    }
}

pub fn permitted(t: &Target, l: &LocalInstall, r: &Release) -> bool {
    let Ok(current) = Version::parse(&l.version) else {
        return false;
    };
    if !t.trusted {
        return false;
    }
    if !r
        .version
        .as_ref()
        .is_some_and(|v| Version::parse(v).is_ok_and(|n| n > current))
    {
        return false;
    }
    if l.scope == InstallScope::Machine
        && (t.custom.is_some()
            || r.publisher.is_none()
            || !matches!(t.id(), "ag_agent" | "ag_ide" | "cursor" | "windsurf"))
    {
        return false;
    }
    match (&r.method, &l.kind) {
        (Method::Store, InstallKind::Msix { package_family }) => package_family == detect::DESKTOP,
        (Method::Winget(id), InstallKind::Winget { package_id }) => id == package_id,
        (Method::Npm, InstallKind::NpmGlobal { package, .. }) => t.package() == Some(package),
        (Method::Setup(Installer::Portable), InstallKind::Portable) => {
            r.digest.is_some() && !shared_host(&l.exe_path)
        }
        (Method::Setup(k @ (Installer::Inno | Installer::Nsis)), InstallKind::Native) => {
            setup_args(*k, &l.install_dir).is_ok()
        }
        _ => false,
    }
}
fn npm_tools(prefix: &Path) -> Result<(PathBuf, PathBuf)> {
    let mut roots = vec![prefix.to_owned()];
    if let Some(programs) = env::var_os("ProgramFiles") {
        roots.push(PathBuf::from(programs).join("nodejs"))
    }
    if let Some(path) = env::var_os("PATH") {
        roots.extend(env::split_paths(&path).filter_map(|p| {
            let raw = p.to_string_lossy().replace('/', r"\");
            let trimmed = raw.trim();
            let norm = if trimmed.len() == 3
                && trimmed.as_bytes()[1] == b':'
                && trimmed.as_bytes()[2] == b'\\'
            {
                PathBuf::from(trimmed)
            } else {
                PathBuf::from(trimmed.trim_end_matches('\\'))
            };
            safe_path(&norm).is_ok().then_some(norm)
        }));
    }
    let mut found = None;
    for root in roots {
        let node = root.join("node.exe");
        let cli = root.join(r"node_modules\npm\bin\npm-cli.js");
        if node.is_file() && cli.is_file() {
            if root == prefix {
                return Ok((node, cli));
            }
            if let Some((previous, _)) = &found
                && !node.as_os_str().eq_ignore_ascii_case(previous)
            {
                return Err("存在多个 Node 安装，无法确定 npm 所属运行时".into());
            }
            found = Some((node.into_os_string(), cli));
        }
    }
    found
        .map(|(node, cli)| (node.into(), cli))
        .ok_or("无法绑定 Node 与 npm-cli.js".into())
}
fn create_exclusive_temp_file(dest: &Path) -> Result<(PathBuf, File)> {
    for _ in 0..32 {
        let candidate = winapi::unique_temp_path(dest);
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&candidate)
        {
            Ok(f) => return Ok((candidate, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io(e)),
        }
    }
    Err("无法创建唯一临时文件".into())
}

fn mark_delete_on_close(file: &File) {
    let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        );
    }
}

fn rename_open_handle_replace(file: &File, dest: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = dest.as_os_str().encode_wide().collect();
    if wide.is_empty() || wide.len() > 32760 {
        return Err("目标路径长度无效".into());
    }
    let header_size = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let name_bytes = wide.len() * size_of::<u16>();
    let total_bytes = header_size + name_bytes + size_of::<u16>();
    let words = total_bytes.div_ceil(size_of::<u64>());
    let mut storage = vec![0u64; words];
    let ptr = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    unsafe {
        (*ptr).Anonymous = FILE_RENAME_INFO_0 { ReplaceIfExists: 1 };
        (*ptr).RootDirectory = std::ptr::null_mut();
        (*ptr).FileNameLength = name_bytes as u32;
        let dst_name = std::ptr::addr_of_mut!((*ptr).FileName).cast::<u16>();
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dst_name, wide.len());
        *dst_name.add(wide.len()) = 0;
        if SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            storage.as_ptr().cast(),
            total_bytes as u32,
        ) == 0
        {
            return Err(io(std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

fn portable(
    source: &mut File,
    dest: &Path,
    expected: &[u8],
    cancel: &AtomicBool,
) -> Result<Status> {
    let (tmp, mut file) = create_exclusive_temp_file(dest)?;
    let mut renamed = false;
    let result = (|| {
        if file.metadata().map_err(io)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("临时文件为重解析点".into());
        }
        let id = identity(&file)?;
        source.rewind().map_err(io)?;
        std::io::copy(source, &mut file).map_err(io)?;
        file.sync_all().map_err(io)?;
        if identity(&file)? != id {
            return Err("临时文件身份已改变".into());
        }
        if hash_file(&mut file, expected.len() == 64, cancel)? != expected {
            return Err("副本摘要不符".into());
        }
        rename_open_handle_replace(&file, dest)?;
        renamed = true;
        Ok(id)
    })();
    match result {
        Ok(id) => {
            drop(file);
            if identity(&lock_file(dest)?)? != id {
                return Err("部署文件身份已改变".into());
            }
            Ok(Status::Updated)
        }
        Err(err) => {
            if !renamed {
                mark_delete_on_close(&file);
            }
            drop(file);
            if !renamed {
                let _ = fs::remove_file(tmp);
            }
            Err(err)
        }
    }
}
pub fn winget_args(method: &Method) -> Result<Vec<&str>> {
    let (id, source) = match method {
        Method::Store => ("9PLM9XGG6VKS", "msstore"),
        Method::Winget(id) => (id.as_str(), "winget"),
        _ => return Err("非 WinGet 通道".into()),
    };
    Ok(vec![
        "upgrade",
        "--id",
        id,
        "--exact",
        "--source",
        source,
        "--disable-interactivity",
    ])
}

// Match the exact identifier and two numeric version columns, independent of
// localized headings. Unknown or truncated output never authorizes an upgrade.
fn upgrade_version(text: &str, id: &str, installed: &str) -> Result<Option<String>> {
    let mut selected = None;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        if !fields.any(|s| s.eq_ignore_ascii_case(id)) {
            continue;
        }
        let (Some(local), Some(remote)) = (fields.next(), fields.next()) else {
            return Ok(None);
        };
        if remote.eq_ignore_ascii_case("winget") || remote.eq_ignore_ascii_case("msstore") {
            return Ok(None);
        }
        if selected.is_some() || Version::parse(local)? != Version::parse(installed)? {
            return Err("WinGet 安装证据冲突".into());
        }
        Version::parse(remote)?;
        selected = Some(remote.to_owned());
    }
    Ok(selected)
}

pub fn available_upgrade(
    method: &Method,
    installed: &str,
    cancel: &AtomicBool,
) -> Result<Option<String>> {
    let path = winget()?;
    let file = lock_file(&path)?;
    if trust::publisher(&path, &file).as_deref() != Some("Microsoft Corporation") {
        return Err("WinGet 签名不可信".into());
    }
    transport::check(cancel)?;
    let args = winget_args(method)?;
    let mut cmd = Command::new(path);
    cmd.args(["list", "--upgrade-available"])
        .args(&args[1..])
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let out = sandboxie::run_command_output_with_timeout(&mut cmd, 30_000, "WinGet")?;
    transport::check(cancel)?;
    if !out.status.success() {
        // 0x8A150014 (APPINSTALLER_CLI_ERROR_NO_APPLICATIONS_FOUND): treat as channel-managed
        // (no matching upgrade entry found, never falsely claiming up-to-date).
        if out.status.code() == Some(WINGET_NO_APPLICATIONS_FOUND) {
            return Ok(None);
        }
        return Err(format!("WinGet 查询未成功 {:?}", out.status.code()));
    }
    upgrade_version(&String::from_utf8_lossy(&out.stdout), args[2], installed)
}
fn publisher_mismatch(existing: Option<String>, installer: Option<&str>) -> bool {
    existing.as_deref().is_some_and(|p| {
        !installer.is_some_and(|inst| p.eq_ignore_ascii_case(inst))
    })
}
pub fn deploy(
    t: &Target,
    l: &LocalInstall,
    r: &Release,
    a: &Artifact,
    cancel: &AtomicBool,
) -> Result<Status> {
    if winapi::is_in_sandbox()
        || winapi::is_admin()
        || !permitted(t, l, r)
        || a.verification != Verification::Verified
    {
        return Err("拒绝部署".into());
    }
    let _cache = if manager(r) {
        if winget()? != a.path {
            return Err("WinGet 注册路径已变更".into());
        }
        vec![]
    } else {
        if cache(t, r)? != a.path {
            return Err("缓存位置变更".into());
        }
        directories(a.path.parent().unwrap(), false)?
    };
    let mut file = lock_file(&a.path)?;
    let digest = hash_file(&mut file, a.digest.len() == 64, cancel)?;
    if !a.unchanged(identity(&file)?, &digest) {
        return Ok(Status::Blocked(Verification::HashMismatch));
    }
    let (v, subject) = verify(
        r,
        &a.path,
        &file,
        &digest,
        r.identity(t, Some(l), &a.final_url),
    );
    if v != Verification::Verified {
        return Ok(Status::Blocked(v));
    }
    if subject != a.subject {
        return Ok(Status::Blocked(Verification::PublisherMismatch));
    }
    transport::check(cancel)?;
    if manager(r) {
        let mut cmd = Command::new(&a.path);
        cmd.args(winget_args(&r.method)?)
            .creation_flags(CREATE_NO_WINDOW);
        if matches!(r.method, Method::Winget(_)) {
            cmd.args([
                "--version",
                r.version.as_deref().ok_or("缺少部署版本")?,
                "--scope",
                "user",
            ]);
        }
        return run(&mut cmd);
    }
    let mut install = directories(&l.install_dir, false)?;
    safe_path(&l.exe_path)?;
    let exe_dirs = if let Some(parent) = l.exe_path.parent()
        && !parent
            .to_string_lossy()
            .eq_ignore_ascii_case(&l.install_dir.to_string_lossy())
    {
        directories(parent, false)?
    } else {
        vec![]
    };
    let local = lock_file(&l.exe_path)?;
    verify_local_install_file(l, &local)?;
    if l.scope == InstallScope::Machine
        && publisher_mismatch(trust::publisher(&l.exe_path, &local), subject.as_deref())
    {
        return Ok(Status::Blocked(Verification::PublisherMismatch));
    }
    drop(local);
    drop(exe_dirs);
    transport::check(cancel)?;
    match r.method {
        Method::Npm => {
            let InstallKind::NpmGlobal { prefix, .. } = &l.kind else {
                return Err("npm prefix 不匹配".into());
            };
            let (node, cli) = npm_tools(prefix)?;
            let _dirs = directories(cli.parent().unwrap(), false)?;
            let node_file = lock_file(&node)?;
            if !matches!(
                trust::publisher(&node, &node_file).as_deref(),
                Some("OpenJS Foundation" | "Node.js Foundation")
            ) {
                return Ok(Status::Blocked(Verification::PublisherMismatch));
            }
            let _cli = lock_file(&cli)?;
            // npm retires the old package by renaming the leaf directory.
            install.pop();
            run(Command::new(node)
                .arg(cli)
                .args(["install", "--global", "--prefix"])
                .arg(prefix)
                .args(["--no-audit", "--no-fund"])
                .arg(&a.path)
                .creation_flags(CREATE_NO_WINDOW))
        }
        Method::Setup(Installer::Portable) => portable(&mut file, &l.exe_path, &digest, cancel),
        Method::Setup(k) => {
            let (args, last) = setup_args(k, &l.install_dir)?;
            if l.scope == InstallScope::Machine {
                Ok(machine(&a.path, &args, &last))
            } else {
                run(Command::new(&a.path).args(args).raw_arg(last))
            }
        }
        _ => Err("仅下载".into()),
    }
}

pub(super) fn clean_copy(
    target: &Target,
    copy: &LocalInstall,
    method: &detect::CleanupMethod,
    cancel: &AtomicBool,
) -> Result<()> {
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    transport::check(cancel)?;
    match method {
        detect::CleanupMethod::DeletePortableFile => {
            if copy.kind != InstallKind::Portable || copy.scope != InstallScope::User {
                return Err("仅允许自动删除用户级便携单文件副本。".into());
            }
            safe_path(&copy.exe_path)?;
            if shared_host(&copy.exe_path)
                || !copy
                    .exe_path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            {
                return Err("安全保护：拒绝删除系统共享宿主或非可执行文件。".into());
            }
            let parent = copy.exe_path.parent().ok_or("无效副本路径")?;
            let dirs = directories(parent, false)?;
            let removed = remove_exact_file(&copy.exe_path)?;
            drop(dirs);
            if !removed {
                return Err("目标不是普通文件或含重解析点，已拒绝删除。".into());
            }
            // Gently remove dedicated legacy `.gemini\bin` directory ONLY if completely empty.
            if copy
                .install_dir
                .to_string_lossy()
                .replace('/', r"\")
                .trim_end_matches('\\')
                .to_ascii_lowercase()
                .ends_with(r"\.gemini\bin")
            {
                let _ = fs::remove_dir(&copy.install_dir);
            }
            Ok(())
        }
        detect::CleanupMethod::NpmUninstall { prefix, package } => {
            if copy.scope != InstallScope::User {
                return Err("仅允许自动卸载用户级 npm 全局副本，系统级副本请手动移除。".into());
            }
            if !matches!(&copy.kind, InstallKind::NpmGlobal { prefix: p, package: pkg } if p == prefix && pkg == package)
                || target.package() != Some(package.as_str())
            {
                return Err("npm 副本身份与卸载参数不匹配。".into());
            }
            safe_path(prefix)?;
            safe_path(&copy.install_dir)?;
            safe_path(&copy.exe_path)?;
            if !npm_name(package) {
                return Err("非法 npm 包名。".into());
            }
            // Verify target directory and entrypoint safety (no reparse points or external hardlinks).
            {
                let _install_locks = directories(&copy.install_dir, false)?;
                let local = lock_file(&copy.exe_path)?;
                verify_local_install_file(copy, &local)?;
            }
            let (node, cli) = npm_tools(prefix)?;
            let _dirs = directories(cli.parent().unwrap(), false)?;
            let node_file = lock_file(&node)?;
            if !matches!(
                trust::publisher(&node, &node_file).as_deref(),
                Some("OpenJS Foundation" | "Node.js Foundation")
            ) {
                return Err("Node 运行时数字签名不可信，已拒绝执行 npm 卸载。".into());
            }
            let _cli = lock_file(&cli)?;
            transport::check(cancel)?;
            let mut cmd = Command::new(node);
            cmd.arg(cli)
                .args(["uninstall", "--global", "--prefix"])
                .arg(prefix)
                .args(["--no-audit", "--no-fund"])
                .arg(package)
                .creation_flags(CREATE_NO_WINDOW);
            let out = sandboxie::run_command_output_with_timeout(&mut cmd, 120_000, "npm uninstall")?;
            transport::check(cancel)?;
            if !out.status.success() {
                let err_msg = String::from_utf8_lossy(&out.stderr);
                let brief = err_msg.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                return Err(format!(
                    "npm uninstall 失败 ({:?}){}",
                    out.status.code(),
                    if brief.is_empty() {
                        String::new()
                    } else {
                        format!(": {brief}")
                    }
                ));
            }
            if copy.exe_path.exists() {
                return Err(format!(
                    "npm uninstall 返回成功但目标入口仍存在：{}",
                    copy.exe_path.display()
                ));
            }
            Ok(())
        }
        detect::CleanupMethod::WingetUninstall { package_id } => {
            if copy.scope != InstallScope::User {
                return Err("仅允许自动卸载用户级 WinGet 副本，系统级副本请手动卸载。".into());
            }
            if !matches!(&copy.kind, InstallKind::Winget { package_id: id } if id == package_id)
                || !source::winget_package_allowed(target, package_id)
            {
                return Err("WinGet 副本身份与目标允许列表不匹配。".into());
            }
            if !atom(package_id) || !package_id.contains('.') {
                return Err("非法 WinGet 包 ID。".into());
            }
            if copy.version.is_empty() || Version::parse(&copy.version).is_err() {
                return Err("WinGet 副本缺少有效版本号，拒绝执行未绑定版本的卸载。".into());
            }
            let path = winget()?;
            let file = lock_file(&path)?;
            if trust::publisher(&path, &file).as_deref() != Some("Microsoft Corporation") {
                return Err("WinGet 数字签名不可信，已拒绝执行卸载。".into());
            }
            transport::check(cancel)?;
            let mut cmd = Command::new(&path);
            cmd.args([
                "uninstall",
                "--id",
                package_id,
                "--exact",
                "--source",
                "winget",
                "--scope",
                "user",
                "--version",
                &copy.version,
                "--disable-interactivity",
            ])
            .creation_flags(CREATE_NO_WINDOW);
            let out =
                sandboxie::run_command_output_with_timeout(&mut cmd, 120_000, "WinGet uninstall")?;
            transport::check(cancel)?;
            if !out.status.success() {
                return Err(format!("WinGet 卸载失败 ({:?})", out.status.code()));
            }
            if copy.exe_path.exists() {
                return Err(format!(
                    "WinGet 卸载返回成功但目标副本仍存在：{}",
                    copy.exe_path.display()
                ));
            }
            Ok(())
        }
        detect::CleanupMethod::ManualNativeUninstall => {
            Err("原生安装目录或系统级应用不支持自动删除，请通过 Windows 卸载程序或打开目录手动移除。".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_and_every_ancestor_must_be_plain_directories() {
        let mut path = [FILE_ATTRIBUTE_DIRECTORY; 5];
        assert!(path.into_iter().all(ordinary_dir));
        for i in 0..path.len() {
            path[i] |= FILE_ATTRIBUTE_REPARSE_POINT;
            assert!(!path.into_iter().all(ordinary_dir));
            path[i] = FILE_ATTRIBUTE_DIRECTORY;
        }
        assert!(!ordinary_dir(FILE_ATTRIBUTE_NORMAL));
    }

    #[test]
    fn same_bytes_do_not_authorize_replaced_file() {
        let a = Artifact {
            path: "test".into(),
            verification: Verification::Verified,
            subject: None,
            final_url: String::new(),
            digest: vec![1; 32],
            identity: (5, 6, 7),
        };
        assert!(a.unchanged((5, 6, 7), &[1; 32]));
        assert!(!a.unchanged((5, 6, 8), &[1; 32]));
        assert!(!a.unchanged((5, 6, 7), &[2; 32]));
    }

    #[test]
    fn cache_ignores_remote_filenames() {
        let t = Target {
            id: "cursor".into(),
            custom: None,
            trusted: true,
        };
        let root = Path::new(r"C:\Users\me\AppData\Local\AgentBox\updates");
        let mut r = Release {
            version: Some("2.10.0".into()),
            url: "https://downloads.cursor.com/../evil.bat".into(),
            method: Method::Setup(Installer::Inno),
            publisher: None,
            digest: None,
            notes: String::new(),
        };
        assert_eq!(
            cache_path(root, &t, &r).unwrap(),
            root.join(r"cursor\2.10.0\setup.exe")
        );
        for invalid in ["..", "evil:stream", r"..\other", "NUL", "foo."] {
            r.version = Some(invalid.into());
            assert!(cache_path(root, &t, &r).is_err());
        }
    }

    #[test]
    fn unsigned_local_executable_does_not_conflict_with_verified_installer() {
        let installer = Some("Google LLC");
        assert!(!publisher_mismatch(None, installer));
        assert!(!publisher_mismatch(Some("Google LLC".into()), installer));
        assert!(publisher_mismatch(Some("Other".into()), installer));
    }

    #[test]
    fn cache_cleanup_only_deletes_known_artifacts_at_exact_depth() {
        let root = winapi::unique_temp_path(&env::temp_dir().join("agentbox-cache"));
        let dir = root.join(r"cursor\2.0.0");
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(&dir).unwrap();
        let keep = [
            root.join("setup.exe"),
            dir.join("other.exe"),
            dir.join("setup.exe.tmp"),
        ];
        for p in &keep {
            fs::write(p, b"keep").unwrap();
        }
        let setup = dir.join("setup.exe");
        fs::write(&setup, b"cache").unwrap();
        assert_eq!(clear_under(&root, 0).unwrap(), 1);
        assert!(!setup.exists());
        assert_eq!(clear_under(&root, 0).unwrap(), 0);
        fs::hard_link(&keep[0], &setup).unwrap();
        assert!(clear_under(&root, 0).is_err());
        assert!(setup.exists());
        fs::remove_file(setup).unwrap();
        for p in keep {
            assert_eq!(fs::read(&p).unwrap(), b"keep");
            fs::remove_file(p).unwrap();
        }
        fs::remove_dir(&dir).unwrap();
        fs::remove_dir(dir.parent().unwrap()).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn cache_cleanup_never_crosses_a_directory_junction() {
        let root = winapi::unique_temp_path(&env::temp_dir().join("agentbox-junction"));
        let external = winapi::unique_temp_path(&env::temp_dir().join("agentbox-external"));
        let link = root.join("cursor");
        let version = external.join("2.0.0");
        let keep = version.join("setup.exe");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&external).unwrap();
        fs::create_dir(&version).unwrap();
        fs::write(&keep, b"outside").unwrap();
        let result = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(&external)
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .output()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(clear_under(&root, 0).unwrap(), 0);
        assert!(clear_under(&link, 0).is_err());
        assert_eq!(fs::read(&keep).unwrap(), b"outside");
        fs::remove_dir(link).unwrap();
        fs::remove_dir(root).unwrap();
        fs::remove_file(keep).unwrap();
        fs::remove_dir(version).unwrap();
        fs::remove_dir(external).unwrap();
    }

    #[test]
    fn cached_artifact_requires_current_digest_and_single_link() {
        let t = Target {
            id: "gemini_cli".into(),
            custom: None,
            trusted: true,
        };
        let path = winapi::unique_temp_path(&env::temp_dir().join("agentbox-package"));
        fs::write(&path, b"package").unwrap();
        let mut hash = trust::Hash::new(true).unwrap();
        hash.add(b"package").unwrap();
        let mut r = Release {
            version: Some("1.0.0".into()),
            url: "https://registry.npmjs.org/package.tgz".into(),
            method: Method::Npm,
            digest: Some(hash.finish().unwrap()),
            publisher: None,
            notes: String::new(),
        };
        let check = |r: &Release| cached(&path, &t, None, r, &AtomicBool::new(false));
        let a = check(&r).unwrap().unwrap();
        assert_eq!(a.verification, Verification::Verified);
        assert_eq!(a.digest, *r.digest.as_ref().unwrap());
        fs::write(&path, b"changed").unwrap();
        assert!(check(&r).unwrap().is_none());
        r.digest = None;
        assert!(check(&r).unwrap().is_none());
        let link = winapi::unique_temp_path(&path);
        fs::hard_link(&path, &link).unwrap();
        assert!(check(&r).is_err());
        fs::remove_file(link).unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn uac_cancel_is_not_install_timeout() {
        assert_eq!(launch_failure(1223), Status::Cancelled);
        assert!(matches!(launch_failure(5), Status::Failed(_)));
    }

    #[test]
    fn winget_requires_numeric_exact_identity() {
        let query = |text| upgrade_version(text, "9PLM9XGG6VKS", "2.9.0.0");
        assert_eq!(
            query("ChatGPT 9PLM9XGG6VKS 2.9.0 2.10.0.7 msstore")
                .unwrap()
                .as_deref(),
            Some("2.10.0.7")
        );
        // When Available column is absent, Source token ("msstore"/"winget") must map to Ok(None), not Err.
        assert_eq!(query("ChatGPT 9PLM9XGG6VKS 2.9.0 msstore").unwrap(), None);
        assert_eq!(query("ChatGPT 9PLM9XGG6VKS 2.9.0 winget").unwrap(), None);
        assert_eq!(WINGET_NO_APPLICATIONS_FOUND as u32, 0x8A15_0014);
        assert_eq!(query("ChatGPT X9PLM9XGG6VKS 2.9.0 2.10.0.7").unwrap(), None);
        assert!(query("ChatGPT 9PLM9XGG6VKS 2.8.0 2.10.0.7").is_err());
        assert!(query("ChatGPT 9PLM9XGG6VKS 2.9.0 Unknown").is_err());
        assert!(
            query("ChatGPT 9PLM9XGG6VKS 2.9.0 2.10.0.7\nChatGPT 9PLM9XGG6VKS 2.9.0 2.10.0.7")
                .is_err()
        );
    }

    #[test]
    fn portable_exclusive_handle_rename_replaces_target_atomically() {
        let root = winapi::unique_temp_path(&env::temp_dir().join("agentbox-portable-rename"));
        fs::create_dir(&root).unwrap();
        let src = root.join("src.exe");
        let dest = root.join("dest.exe");
        fs::write(&src, b"new-binary-payload-v2").unwrap();
        fs::write(&dest, b"old-binary-payload-v1").unwrap();
        let mut h = trust::Hash::new(false).unwrap();
        h.add(b"new-binary-payload-v2").unwrap();
        let expected = h.finish().unwrap();
        let mut src_file = File::open(&src).unwrap();
        let cancel = AtomicBool::new(false);
        assert_eq!(
            portable(&mut src_file, &dest, &expected, &cancel).unwrap(),
            Status::Updated
        );
        assert_eq!(fs::read(&dest).unwrap(), b"new-binary-payload-v2");
        // No leftover temp files in directory.
        let names: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2);
        drop(src_file);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clean_portable_copy_deletes_exact_file_and_rejects_hardlink_junction_and_shared_host() {
        let root = winapi::unique_temp_path(&env::temp_dir().join("agentbox-clean-copy"));
        let bin = root.join(r".gemini\bin");
        fs::create_dir_all(&bin).unwrap();
        let legacy = bin.join("agy.exe");
        let sibling = root.join("official_agy.exe");
        fs::write(&legacy, b"old-agy").unwrap();
        fs::write(&sibling, b"new-agy").unwrap();

        let target = Target {
            id: "agy_cli".into(),
            custom: None,
            trusted: true,
        };
        let copy = LocalInstall {
            exe_path: legacy.clone(),
            install_dir: bin.clone(),
            version: "1.5.24".into(),
            kind: InstallKind::Portable,
            scope: InstallScope::User,
        };
        let cancel = AtomicBool::new(false);
        clean_copy(&target, &copy, &detect::CleanupMethod::DeletePortableFile, &cancel).unwrap();
        assert!(!legacy.exists());
        // Empty `.gemini\bin` is tidied automatically, while sibling official file stays intact.
        assert!(!bin.exists());
        assert_eq!(fs::read(&sibling).unwrap(), b"new-agy");

        // Hardlink to official binary must be rejected without deleting either file.
        fs::create_dir_all(&bin).unwrap();
        fs::hard_link(&sibling, &legacy).unwrap();
        assert!(
            clean_copy(&target, &copy, &detect::CleanupMethod::DeletePortableFile, &cancel).is_err()
        );
        assert!(legacy.exists() && sibling.exists());
        fs::remove_file(&legacy).unwrap();

        // Shared host executable (e.g. node.exe) and Machine-scope portable must be rejected.
        let node = bin.join("node.exe");
        fs::write(&node, b"node").unwrap();
        let shared_copy = LocalInstall {
            exe_path: node.clone(),
            ..copy.clone()
        };
        assert!(
            clean_copy(&target, &shared_copy, &detect::CleanupMethod::DeletePortableFile, &cancel)
                .is_err()
        );
        assert!(node.exists());
        fs::remove_file(&node).unwrap();

        let machine_copy = LocalInstall {
            exe_path: sibling.clone(),
            install_dir: root.clone(),
            scope: InstallScope::Machine,
            ..copy
        };
        assert!(
            clean_copy(&target, &machine_copy, &detect::CleanupMethod::DeletePortableFile, &cancel)
                .is_err()
        );
        assert!(sibling.exists());

        // Junction ancestor must be rejected without touching the external target.
        let external = winapi::unique_temp_path(&env::temp_dir().join("agentbox-clean-ext"));
        fs::create_dir(&external).unwrap();
        let ext_exe = external.join("agy.exe");
        fs::write(&ext_exe, b"keep-external").unwrap();
        let link = root.join("junc");
        let mk = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(&external)
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .output()
            .unwrap();
        assert!(mk.status.success());
        let junc_copy = LocalInstall {
            exe_path: link.join("agy.exe"),
            install_dir: link.clone(),
            version: "1.5.24".into(),
            kind: InstallKind::Portable,
            scope: InstallScope::User,
        };
        assert!(
            clean_copy(&target, &junc_copy, &detect::CleanupMethod::DeletePortableFile, &cancel)
                .is_err()
        );
        assert_eq!(fs::read(&ext_exe).unwrap(), b"keep-external");

        fs::remove_dir(link).unwrap();
        fs::remove_file(ext_exe).unwrap();
        fs::remove_dir(external).unwrap();
        fs::remove_file(sibling).unwrap();
        fs::remove_dir(&bin).unwrap();
        fs::remove_dir(bin.parent().unwrap()).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn npm_intra_node_modules_hardlink_is_allowed_while_external_and_portable_hardlinks_are_blocked()
    {
        let root = winapi::unique_temp_path(&env::temp_dir().join("agentbox-npm-hardlink"));
        let prefix = root.join("nodejs");
        let pkg_dir = prefix.join(r"node_modules\@anthropic-ai\claude-code");
        let bin_dir = pkg_dir.join("bin");
        let opt_nested = pkg_dir.join(r"node_modules\@anthropic-ai\claude-code-win32-x64");
        let opt_hoisted = prefix.join(r"node_modules\@anthropic-ai\claude-code-win32-x64");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&opt_nested).unwrap();
        fs::create_dir_all(&opt_hoisted).unwrap();

        let nested_src = opt_nested.join("claude.exe");
        let bin_exe = bin_dir.join("claude.exe");
        fs::write(&nested_src, b"native-claude-binary").unwrap();
        fs::hard_link(&nested_src, &bin_exe).unwrap();

        let npm_local = LocalInstall {
            exe_path: bin_exe.clone(),
            install_dir: pkg_dir.clone(),
            version: "2.1.302".into(),
            kind: InstallKind::NpmGlobal {
                prefix: prefix.clone(),
                package: "@anthropic-ai/claude-code".into(),
            },
            scope: InstallScope::User,
        };

        // 1. Nested optionalDependency hardlink inside `<prefix>\node_modules\` passes.
        let file = lock_file(&bin_exe).unwrap();
        verify_local_install_file(&npm_local, &file).unwrap();

        // 2. Non-npm (Portable) install with the exact same hardlink is still rejected.
        let portable_local = LocalInstall {
            kind: InstallKind::Portable,
            ..npm_local.clone()
        };
        assert_eq!(
            verify_local_install_file(&portable_local, &file).unwrap_err(),
            "拒绝硬链接"
        );
        drop(file);

        // 3. Hoisted optionalDependency hardlink inside `<prefix>\node_modules\` also passes.
        let hoisted_link = opt_hoisted.join("claude.exe");
        fs::hard_link(&nested_src, &hoisted_link).unwrap();
        let file = lock_file(&bin_exe).unwrap();
        verify_local_install_file(&npm_local, &file).unwrap();
        drop(file);

        // 4. Any hardlink escaping `<prefix>\node_modules\` is rejected.
        let external = root.join("outside_victim.exe");
        fs::hard_link(&nested_src, &external).unwrap();
        let file = lock_file(&bin_exe).unwrap();
        let err = verify_local_install_file(&npm_local, &file).unwrap_err();
        assert!(err.contains("包目录之外"), "{err}");
        drop(file);

        fs::remove_dir_all(root).unwrap();
    }
}

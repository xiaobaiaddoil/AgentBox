use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const START_EXE_TIMEOUT_MS: u64 = 4000;

pub fn is_reparse_point_or_symlink(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

/// Checks whether `base` itself or any intermediate/leaf path component between `base` and `target`
/// is a symlink or NTFS reparse point (junction/mount point).
pub fn path_has_reparse_point_between(base: &Path, target: &Path) -> Result<bool, String> {
    if let Ok(meta) = fs::symlink_metadata(base) {
        if is_reparse_point_or_symlink(&meta) {
            return Ok(true);
        }
    }
    let rel = target.strip_prefix(base).map_err(|_| {
        format!(
            "路径越界：{} 不位于基准目录 {} 之下",
            target.display(),
            base.display()
        )
    })?;
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => {
                cur.push(part);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if is_reparse_point_or_symlink(&meta) {
                            return Ok(true);
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                    Err(e) => {
                        return Err(format!("检查路径重解析点失败 ({}): {e}", cur.display()));
                    }
                }
            }
            Component::CurDir => {}
            _ => {
                return Err(format!("检测到非法相对路径组件: {}", target.display()));
            }
        }
    }
    Ok(false)
}

pub(crate) fn path_has_any_reparse_point_from_root(path: &Path) -> bool {
    winapi::path_has_reparse_point_from_root_ex(path, false)
}

const MAX_COMMAND_PIPE_CAPTURE_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn run_command_output_with_timeout(
    cmd: &mut Command,
    timeout_ms: u64,
    label: &str,
) -> Result<Output, String> {
    run_command_output_with_timeout_cancel(cmd, timeout_ms, label, None)
}

pub(crate) fn run_command_output_with_timeout_cancel(
    cmd: &mut Command,
    timeout_ms: u64,
    label: &str,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Output, String> {
    if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
        return Err("查询已取消".to_string());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 {label} 失败: {e}"))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let (out_tx, out_rx) = std::sync::mpsc::channel();
    let (err_tx, err_rx) = std::sync::mpsc::channel();

    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = stdout_pipe {
            let _ = p.take(MAX_COMMAND_PIPE_CAPTURE_BYTES).read_to_end(&mut buf);
        }
        let _ = out_tx.send(buf);
    });
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = stderr_pipe {
            let _ = p.take(MAX_COMMAND_PIPE_CAPTURE_BYTES).read_to_end(&mut buf);
        }
        let _ = err_tx.send(buf);
    });

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100));
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
                    let _ = child.kill();
                    let _ = child.wait();
                    drop(out_thread);
                    drop(err_thread);
                    return Err("查询已取消".to_string());
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // Detach reader threads on timeout so an inherited pipe handle in a grandchild
                    // process cannot block timeout return indefinitely.
                    drop(out_thread);
                    drop(err_thread);
                    return Err(format!("执行 {label} 超时（超过 {timeout_ms}ms）"));
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(out_thread);
                drop(err_thread);
                return Err(format!("等待 {label} 退出失败: {e}"));
            }
        }
    };

    let wait_out = deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(2));
    let stdout = out_rx.recv_timeout(wait_out).unwrap_or_default();
    let wait_err = deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(2));
    let stderr = err_rx.recv_timeout(wait_err).unwrap_or_default();
    drop(out_thread);
    drop(err_thread);
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoxPidProbe {
    Stopped,
    Running { total_pids: usize, pids: Vec<u32> },
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopBoxOutcome {
    Stopped,
    StillRunning,
    ProbeFailed(String),
}

pub(crate) trait BoxRuntimeOps {
    fn probe_pids(&self, cfg: &AppConfig, box_name: &str) -> BoxPidProbe;
    fn terminate_box(&self, cfg: &AppConfig, box_name: &str) -> Result<(), String>;
    fn reload(&self, cfg: &AppConfig) -> Result<(), String>;
}

struct RealStartExeOps;

impl BoxRuntimeOps for RealStartExeOps {
    fn probe_pids(&self, cfg: &AppConfig, box_name: &str) -> BoxPidProbe {
        probe_box_pids(cfg, box_name)
    }

    fn terminate_box(&self, cfg: &AppConfig, box_name: &str) -> Result<(), String> {
        if !is_valid_box_name(box_name) {
            return Err(format!("非法沙盒名称: {box_name}"));
        }
        let start_exe = cfg.start_exe();
        if !start_exe.is_file() {
            return Err(format!("找不到 Start.exe: {}", start_exe.display()));
        }
        let mut cmd = Command::new(&start_exe);
        cmd.args([format!("/box:{box_name}"), "/terminate".to_string()])
            .creation_flags(CREATE_NO_WINDOW);
        let out = run_command_output_with_timeout(&mut cmd, START_EXE_TIMEOUT_MS, "Start.exe /terminate")?;
        if !out.status.success() {
            return Err(format!(
                "Start.exe /terminate 返回非零退出码: {:?}",
                out.status.code()
            ));
        }
        Ok(())
    }

    fn reload(&self, cfg: &AppConfig) -> Result<(), String> {
        reload_sandboxie(cfg)
    }
}

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::agents::{self, BUILTIN_PRESETS, TargetKind};
use crate::config::AppConfig;
use crate::winapi::{self, AntigravityIsolation};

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
    pub probe_error: Option<String>,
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
    pub probe_error: Option<String>,
    pub target_states: HashMap<String, TargetRunState>,
    pub shadow_count: usize,
    pub missing_count: usize,
    pub trailing_slash_count: usize,
    pub stale_removed_count: usize,
    pub quarantine_dir: Option<PathBuf>,
    pub chrome_profile: Option<String>,
    pub codex_auth_profile: Option<String>,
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
        if self.probe_error.is_some() {
            return "状态未知 (探测失败)".to_string();
        }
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
    pub ini_read_error: Option<String>,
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
pub struct BackfillFailure {
    pub box_name: String,
    pub rel_path: String,
    pub error: String,
    pub quarantine_root: PathBuf,
}

#[derive(Debug, Clone)]
pub struct SyncResult {
    pub box_count: usize,
    pub backup_path: Option<PathBuf>,
    pub locked_boxes: Vec<String>,
    pub rescued_files: usize,
    pub quarantined_conflicts: Vec<QuarantineConflict>,
    pub backfill_failures: Vec<BackfillFailure>,
    pub reload_error: Option<String>,
}

pub const CODEX_LOGIN_BOX: &str = "AgentBox_CodexLogin";
pub const CODEX_LOGIN_RULE_VERSION: u32 = 1;
const CODEX_LOGIN_OWNER_MARKER: &str = "# AgentBox managed internal Codex login box";
const CODEX_LOGIN_OWNER_ROLE: &str = "codex-login-v1";
const SANDBOX_CODEX_LOGIN_SESSION_VAL: &str = "CodexLoginSessionId";
const OAUTH_REQUEST_REL_DIR: &str = r".codex\.agentbox-login";
const OAUTH_REQUEST_FILE_NAME: &str = "oauth-request.json";
const MAX_OAUTH_REQUEST_BYTES: u64 = 16_384;
const MAX_CODEX_OAUTH_URL_LEN: usize = 8192;

pub fn is_internal_codex_login_box(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(CODEX_LOGIN_BOX)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CodexLoginBoxOwner {
    pub version: u32,
    pub role: String,
    pub box_name: String,
    pub sandbox_root: String,
    pub box_root: String,
    pub rule_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TempCodexLoginBoxStatus {
    Ready,
    Missing,
    Outdated(String),
    OwnershipConflict(String),
    Unsafe(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(tag = "mode", content = "profile", rename_all = "camelCase")]
pub enum CodexLoginBrowser {
    #[default]
    TemporaryChrome,
    SystemDefault,
    ChromeProfile(String),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TempLoginPhase {
    Preparing,
    Waiting,
    Importing,
    Imported,
    CleanupPending,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TempCodexLoginSession {
    pub version: u32,
    pub session_id: String,
    pub started_at: u64,
    pub phase: TempLoginPhase,
    pub browser: CodexLoginBrowser,
    pub imported_profile_id: Option<String>,
    #[serde(skip)]
    pub status_note: String,
}

pub type LegacyVaultCodexLoginSession = VaultCodexLoginSession;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingCodexLogin {
    Temporary(TempCodexLoginSession),
    LegacyBorrowed(LegacyVaultCodexLoginSession),
}

impl PendingCodexLogin {
    pub fn session_key(&self) -> String {
        match self {
            PendingCodexLogin::Temporary(s) => format!("v2:{}", s.session_id),
            PendingCodexLogin::LegacyBorrowed(s) => format!("v1:{}:{}", s.runner_box, s.started_at),
        }
    }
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
    if is_internal_codex_login_box(trimmed) {
        return Err(format!(
            "名称 [{trimmed}] 为 AgentBox 内部临时登录沙盒保留名，不能用于新建、纳管或重命名托管沙盒。"
        ));
    }
    Ok(())
}

/// Normalizes a Windows directory path by trimming whitespace and redundant trailing backslashes,
/// while preserving the single trailing backslash on drive roots like `E:\`.
pub fn normalize_windows_dir_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = trimmed.trim_end_matches('\\');
    if stripped.is_empty() && trimmed.starts_with('\\') {
        return "\\".to_string();
    }
    if stripped.len() == 2
        && stripped.as_bytes()[0].is_ascii_alphabetic()
        && stripped.as_bytes()[1] == b':'
        && trimmed.ends_with('\\')
    {
        return format!("{stripped}\\");
    }
    stripped.to_string()
}

pub fn normalize_rule_key(line: &str) -> String {
    let t = line.trim();
    if let Some((k, v)) = t.split_once('=') {
        let k_norm = k.trim().to_ascii_lowercase();
        let v_norm = normalize_windows_dir_path(v).to_ascii_lowercase();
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

pub fn is_safe_ini_line(line: &str) -> bool {
    !line.contains('\r') && !line.contains('\n') && !line.contains('\0')
}

fn norm_cmp_path_str(raw: &str) -> String {
    let slash = raw.replace('/', "\\");
    let stripped = slash.trim().trim_start_matches(r"\\?\");
    normalize_windows_dir_path(stripped).to_ascii_lowercase()
}

fn is_same_or_ancestor_norm(candidate: &str, target: &str) -> bool {
    if candidate.is_empty() || target.is_empty() {
        return false;
    }
    if candidate == target {
        return true;
    }
    if candidate.ends_with('\\') {
        target.starts_with(candidate)
    } else {
        target.starts_with(&format!("{candidate}\\"))
    }
}

/// Validates a user-configured directory path before writing it into `Sandboxie.ini`
/// to prevent INI newline/section injection, wildcard rules, or exposing sensitive roots.
pub fn is_safe_user_dir_for_ini_rule(path: &str, cfg: &AppConfig, is_open_rule: bool) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_control() || matches!(c, '*' | '?' | '%' | '[' | ']' | ',' | '|'))
        || Path::new(trimmed)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    if !is_open_rule {
        return true;
    }
    let cand = norm_cmp_path_str(trimmed);
    if cand.is_empty() || cand == "\\" {
        return false;
    }
    let mut protected_targets: Vec<String> = Vec::new();
    if !cfg.user_home.trim().is_empty() {
        protected_targets.push(norm_cmp_path_str(&cfg.user_home));
    }
    if !cfg.sandboxie_dir.trim().is_empty() {
        protected_targets.push(norm_cmp_path_str(&cfg.sandboxie_dir));
    }
    if let Ok(win_dir) = std::env::var("SystemRoot") {
        if !win_dir.trim().is_empty() {
            protected_targets.push(norm_cmp_path_str(&win_dir));
        }
    } else {
        protected_targets.push(r"c:\windows".to_string());
    }
    for prot in &protected_targets {
        if is_same_or_ancestor_norm(&cand, prot) {
            return false;
        }
    }
    if cand.ends_with(r":\windows") || cand.ends_with(r":\users") {
        return false;
    }
    true
}

pub const FULL_HOST_UNC_OPEN_PIPE_RULE: &str = r"\Device\Mup\*";

const FULL_HOST_POLICY_RULES: &[&str] = &[
    "DontOpenForBoxed=n",
    "BlockNetworkFiles=n",
    "OriginalToken=y",
];

pub fn all_drive_root_paths() -> Vec<String> {
    ('A'..='Z').map(|letter| format!(r"{letter}:\")).collect()
}

/// Returns `OpenPipePath` rules (`Open for All` in Sandboxie-Plus UI) that grant direct
/// host filesystem access to every drive root and UNC/WSL (`\Device\Mup\*`) for all
/// sandboxed processes, including executables created or installed inside the sandbox.
/// Intentionally does NOT emit `OpenPipePath=*` so `\Device\NamedPipe\*` stays isolated.
pub fn required_open_pipe_paths() -> Vec<String> {
    let mut out = all_drive_root_paths();
    out.push(FULL_HOST_UNC_OPEN_PIPE_RULE.to_string());
    out
}

pub fn required_full_host_policy_rules() -> &'static [&'static str] {
    FULL_HOST_POLICY_RULES
}

pub fn required_open_paths(cfg: &AppConfig) -> Vec<String> {
    let u = cfg.user_home.trim().trim_end_matches('\\');
    let home_safe = !u.is_empty() && !u.chars().any(|c| c.is_control());
    let mut list = Vec::new();
    let mut seen = HashSet::new();

    if home_safe {
        for preset in enabled_presets(cfg) {
            for rel in preset.shared_user_rel_paths {
                let full = format!(r"{u}\{rel}");
                if is_safe_ini_line(&full) && seen.insert(full.to_ascii_lowercase()) {
                    list.push(full);
                }
            }
        }
    }
    list
}

const CLI_BOOTSTRAP_WRITE_PATH: &str = r"%LocalAppData%\Temp\agentbox_cli_*.sh";
const PSTORE_PATH: &str = r"%SystemRoot%\SbiePst.dat*";
const CREDENTIAL_PATHS: &[&str] = &[
    PSTORE_PATH,
    r"%LocalAppData%\Microsoft\Credentials",
    r"%AppData%\Microsoft\Credentials",
    r"%LocalAppData%\Microsoft\Vault",
    r"%AppData%\Microsoft\Vault",
];

// Sandboxie opens the destination directory for rename. Keep that handle in the box
// even with drive passthrough. '|' suppresses the implicit '*' so shared children stay open.
fn antigravity_state_parent(user_home: &str) -> String {
    format!(r"|{user_home}\.gemini\antigravity")
}

fn codex_state_parent(user_home: &str) -> String {
    format!(r"|{user_home}\.codex")
}

pub fn required_write_paths(cfg: &AppConfig) -> Vec<String> {
    let u = cfg.user_home.trim().trim_end_matches('\\');
    let home_safe = !u.is_empty() && !u.chars().any(|c| c.is_control());
    let mut list = Vec::new();
    let mut seen = HashSet::new();

    let mut push_unique = |val: String| {
        if is_safe_ini_line(&val) && seen.insert(val.to_ascii_lowercase()) {
            list.push(val);
        }
    };

    for preset in enabled_presets(cfg) {
        if home_safe {
            if preset.id == "antigravity" {
                push_unique(antigravity_state_parent(u));
            }
            for rel in preset.isolated_user_rel_paths {
                push_unique(format!(r"{u}\{rel}"));
            }
        }
        for raw in preset.isolated_raw_paths {
            push_unique((*raw).to_string());
        }
    }

    for path in CREDENTIAL_PATHS {
        push_unique((*path).to_string());
    }
    // Keep AgentBox CLI bootstrap scripts inside each sandbox even with drive passthrough
    // (`OpenPipePath=C:\`), so host-written `box_user\AppData\Local\Temp\agentbox_cli_*.sh`
    // is visible to sandboxed zsh and self-deletes cleanly inside the sandbox.
    push_unique(CLI_BOOTSTRAP_WRITE_PATH.to_string());

    list
}

pub fn required_normal_paths(cfg: &AppConfig) -> Vec<String> {
    let u = cfg.user_home.trim().trim_end_matches('\\');
    let home_safe = !u.is_empty() && !u.chars().any(|c| c.is_control());
    let mut list = Vec::new();
    if home_safe && enabled_presets(cfg).iter().any(|p| p.id == "codex") {
        let parent = codex_state_parent(u);
        if is_safe_ini_line(&parent) {
            list.push(parent);
        }
    }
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

fn conflicting_rule_keys(
    req_open: &[String],
    req_write: &[String],
    req_read: &[String],
    req_normal: &[String],
) -> HashSet<String> {
    let mut keys = HashSet::with_capacity(
        req_open.len() + req_write.len() * 2 + req_read.len() * 3 + req_normal.len() * 7,
    );
    for p in req_open {
        keys.insert(normalize_rule_key(&format!("WriteFilePath={p}")));
    }
    for p in req_write {
        if let Some(base) = p.strip_suffix('*')
            && !base.contains('*')
            && !base.ends_with('.')
        {
            keys.insert(normalize_rule_key(&format!("OpenFilePath={base}")));
            keys.insert(normalize_rule_key(&format!("OpenPipePath={base}")));
        }
        keys.insert(normalize_rule_key(&format!("OpenFilePath={p}")));
        keys.insert(normalize_rule_key(&format!("OpenPipePath={p}")));
    }
    for p in req_read {
        keys.insert(normalize_rule_key(&format!("OpenFilePath={p}")));
        keys.insert(normalize_rule_key(&format!("OpenPipePath={p}")));
        keys.insert(normalize_rule_key(&format!("WriteFilePath={p}")));
    }
    for p in req_normal {
        keys.insert(normalize_rule_key(&format!("WriteFilePath={p}")));
        keys.insert(normalize_rule_key(&format!("OpenFilePath={p}")));
        keys.insert(normalize_rule_key(&format!("OpenPipePath={p}")));
        keys.insert(normalize_rule_key(&format!("ReadFilePath={p}")));
        if let Some(base) = p.strip_prefix('|') {
            keys.insert(normalize_rule_key(&format!("OpenFilePath={base}")));
            keys.insert(normalize_rule_key(&format!("OpenPipePath={base}")));
            keys.insert(normalize_rule_key(&format!("ReadFilePath={base}")));
        }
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
        || lower.ends_with(r"\windowsapps")
        || lower.contains(r"\windowsapps\")
    {
        return false;
    }
    true
}

/// ReadFilePath for preset read-only shared paths (e.g. theme-patch scripts),
/// host control-plane config files (`Sandboxie.ini`, `config.json`), and enabled
/// Electron GUI install dirs so sandboxed apps cannot overwrite host installations.
pub fn required_read_paths(cfg: &AppConfig) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let u = cfg.user_home.trim().trim_end_matches('\\');
    let home_safe = !u.is_empty() && !u.chars().any(|c| c.is_control());

    if home_safe {
        for preset in enabled_presets(cfg) {
            for rel in preset.readonly_user_rel_paths {
                let full = format!(r"{u}\{rel}");
                if is_safe_ini_line(&full) && seen.insert(full.to_ascii_lowercase()) {
                    out.push(full);
                }
            }
        }
    }

    if let Some(ini_read) = managed_sandboxie_ini_read_path(cfg)
        && is_safe_ini_line(&ini_read)
        && seen.insert(ini_read.to_ascii_lowercase())
    {
        out.push(ini_read);
    }
    if let Some(cfg_read) = managed_agentbox_config_read_path(cfg)
        && is_safe_ini_line(&cfg_read)
        && seen.insert(cfg_read.to_ascii_lowercase())
    {
        out.push(cfg_read);
    }

    for preset in enabled_presets(cfg) {
        for target in preset.targets {
            if !matches!(target.kind, TargetKind::ElectronGui { .. }) {
                continue;
            }
            if let Some(exe_path) = cfg.resolve_target_exe(target.id) {
                if let Some(parent) = exe_path.parent() {
                    if is_safe_install_dir(parent, &cfg.user_home) {
                        let s = parent.to_string_lossy().trim_end_matches('\\').to_string();
                        if is_safe_ini_line(&s) && seen.insert(s.to_ascii_lowercase()) {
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
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_control() || matches!(c, '*' | '?' | '%' | '[' | ']'))
    {
        None
    } else {
        Some(format!(r"{trimmed}\*"))
    }
}

pub const CODEX_AUTH_BIND_HOST: &str = "@host";
pub const AGENTBOX_LOCAL_DATA_CLOSED_RULE: &str = r"%LocalAppData%\AgentBox\*";
const LEGACY_CODEX_AUTH_VAULT_CLOSED_RULE: &str = r"%LocalAppData%\AgentBox\codex_auth_profiles\*";
const LEGACY_UPDATER_TRUST_CLOSED_RULE: &str = r"%LocalAppData%\AgentBox\updater_trust.json*";
const CODEX_AUTH_BINDING_MARKER_FILE: &str = r".codex\.agentbox_codex_profile";

pub fn is_valid_codex_profile_id(id: &str) -> bool {
    let trimmed = id.trim();
    let len = trimmed.len();
    (1..=48).contains(&len)
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn is_valid_codex_auth_binding(val: &str) -> bool {
    let trimmed = val.trim();
    trimmed == CODEX_AUTH_BIND_HOST || is_valid_codex_profile_id(trimmed)
}

fn managed_sandboxie_ini_read_path(cfg: &AppConfig) -> Option<String> {
    let sbie_dir = normalize_windows_dir_path(&cfg.sandboxie_dir);
    if sbie_dir.is_empty() || !is_safe_user_dir_for_ini_rule(&sbie_dir, cfg, false) {
        return None;
    }
    let ini = Path::new(&sbie_dir).join("Sandboxie.ini");
    let s = ini.to_string_lossy().into_owned();
    if is_safe_ini_line(&s) {
        Some(s)
    } else {
        None
    }
}

fn managed_agentbox_config_read_path(cfg: &AppConfig) -> Option<String> {
    let path = cfg.config_file_path.as_ref()?;
    if !path.is_absolute() {
        return None;
    }
    let s = strip_nt_object_prefix(&path.to_string_lossy().replace('/', "\\"))
        .trim()
        .trim_end_matches('\\')
        .to_string();
    if s.is_empty()
        || !Path::new(&s).is_absolute()
        || !is_safe_user_dir_for_ini_rule(&s, cfg, false)
        || !is_safe_ini_line(&s)
    {
        return None;
    }
    Some(s)
}

fn strip_nt_object_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix(r"\??\")
        .or_else(|| trimmed.strip_prefix(r"\\?\"))
        .unwrap_or(trimmed)
}

fn is_safe_closed_sandbox_root(dir: &str, cfg: &AppConfig) -> bool {
    if !is_safe_user_dir_for_ini_rule(dir, cfg, false) {
        return false;
    }
    let Some(_) = normalize_closed_dll_rule(dir) else {
        return false;
    };
    let cand = norm_cmp_path_str(dir);
    if cand.len() <= 3 {
        return false;
    }
    if cand.ends_with(r":\windows")
        || cand.ends_with(r":\users")
        || cand.ends_with(r":\program files")
        || cand.ends_with(r":\program files (x86)")
    {
        return false;
    }
    let mut protected_targets: Vec<String> = Vec::new();
    if !cfg.user_home.trim().is_empty() {
        protected_targets.push(norm_cmp_path_str(&cfg.user_home));
    }
    if !cfg.sandboxie_dir.trim().is_empty() {
        protected_targets.push(norm_cmp_path_str(&cfg.sandboxie_dir));
    }
    if let Ok(win_dir) = std::env::var("SystemRoot") {
        if !win_dir.trim().is_empty() {
            protected_targets.push(norm_cmp_path_str(&win_dir));
        }
    } else {
        protected_targets.push(r"c:\windows".to_string());
    }
    for prot in &protected_targets {
        if is_same_or_ancestor_norm(&cand, prot) {
            return false;
        }
    }
    true
}

fn expand_file_root_vars(cfg: &AppConfig, raw: &str, sandbox_var: Option<&str>) -> String {
    let mut expanded = strip_nt_object_prefix(raw).to_string();
    if let Some(sb) = sandbox_var {
        expanded = replace_case_insensitive(&expanded, "%SANDBOX%", sb);
    }
    let user_from_home = Path::new(cfg.user_home.trim().trim_end_matches('\\'))
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    if let Some(user) = user_from_home.or_else(|| std::env::var("USERNAME").ok()) {
        expanded = replace_case_insensitive(&expanded, "%USER%", &user);
    }
    if let Ok(sys_drive) = std::env::var("SystemDrive") {
        expanded = replace_case_insensitive(&expanded, "%SystemDrive%", &sys_drive);
    }
    expanded
}

fn extract_global_sandbox_root_dir(cfg: &AppConfig, lines: &[String]) -> Option<String> {
    let mut raw_root: Option<String> = None;
    for (start, end) in find_all_section_bounds(lines, "GlobalSettings") {
        for line in &lines[start + 1..end] {
            let t = line.trim();
            if let Some((k, v)) = t.split_once('=')
                && k.trim().eq_ignore_ascii_case("FileRootPath")
                && !v.trim().is_empty()
            {
                raw_root = Some(v.trim().to_string());
            }
        }
    }
    let template = raw_root?;
    let expanded = expand_file_root_vars(cfg, &template, None);
    let lower = expanded.to_ascii_lowercase();
    let base = if let Some(idx) = lower.find("%sandbox%") {
        &expanded[..idx]
    } else {
        expanded.as_str()
    };
    let normalized = normalize_windows_dir_path(base);
    if normalized.is_empty() || normalized.contains('%') {
        None
    } else {
        Some(normalized)
    }
}

fn collect_sandbox_root_closed_rules_with_status(
    cfg: &AppConfig,
    ini_lines: Option<&[String]>,
) -> (Vec<String>, Vec<String>) {
    let mut out = Vec::new();
    let mut unsafe_roots = Vec::new();
    let mut seen = HashSet::new();
    let mut seen_unsafe = HashSet::new();
    let mut push_root = |raw: &str| {
        if is_safe_closed_sandbox_root(raw, cfg)
            && let Some(rule) = normalize_closed_dll_rule(raw)
            && is_safe_ini_line(&rule)
        {
            if seen.insert(rule.to_ascii_lowercase()) {
                out.push(rule);
            }
        } else if !raw.trim().is_empty() && seen_unsafe.insert(raw.trim().to_ascii_lowercase()) {
            unsafe_roots.push(raw.trim().to_string());
        }
    };
    if let Some(lines) = ini_lines {
        if let Some(global_root) = extract_global_sandbox_root_dir(cfg, lines) {
            push_root(&global_root);
        }
        // Scan all non-system sections for per-box FileRootPath overrides so sibling sandboxes
        // stored outside the global root are also isolated under full_host_access.
        for sec in collect_all_non_system_sections(lines) {
            for (start, end) in find_all_section_bounds(lines, &sec) {
                for line in &lines[start + 1..end] {
                    let t = line.trim();
                    if let Some((k, v)) = t.split_once('=')
                        && k.trim().eq_ignore_ascii_case("FileRootPath")
                        && !v.trim().is_empty()
                    {
                        let raw_val = v.trim();
                        let expanded_no_sb = expand_file_root_vars(cfg, raw_val, None);
                        let lower = expanded_no_sb.to_ascii_lowercase();
                        if let Some(idx) = lower.find("%sandbox%") {
                            let parent_root = normalize_windows_dir_path(&expanded_no_sb[..idx]);
                            if !parent_root.is_empty()
                                && !parent_root.contains('%')
                                && is_safe_closed_sandbox_root(&parent_root, cfg)
                            {
                                push_root(&parent_root);
                                continue;
                            }
                        }
                        let concrete =
                            normalize_windows_dir_path(&expand_file_root_vars(cfg, raw_val, Some(&sec)));
                        // Skip the internal temp login box's own FileRootPath when it already sits
                        // directly under the already-closed global or configured sandbox root.
                        if is_internal_codex_login_box(&sec)
                            && !concrete.is_empty()
                            && !concrete.contains('%')
                        {
                            let concrete_norm = norm_cmp_path_str(&concrete);
                            let expected_under_global = extract_global_sandbox_root_dir(cfg, lines)
                                .map(|r| norm_cmp_path_str(&PathBuf::from(r).join(CODEX_LOGIN_BOX).to_string_lossy()));
                            let expected_under_cfg = (!cfg.sandbox_root_dir.trim().is_empty())
                                .then(|| norm_cmp_path_str(&PathBuf::from(cfg.sandbox_root_dir.trim()).join(CODEX_LOGIN_BOX).to_string_lossy()));
                            if expected_under_global.as_deref() == Some(concrete_norm.as_str())
                                || expected_under_cfg.as_deref() == Some(concrete_norm.as_str())
                            {
                                continue;
                            }
                        }
                        if !concrete.is_empty() && !concrete.contains('%') {
                            push_root(&concrete);
                        } else {
                            push_root(raw_val);
                        }
                    }
                }
            }
        }
    }
    if !cfg.sandbox_root_dir.trim().is_empty() {
        push_root(&cfg.sandbox_root_dir);
    }
    (out, unsafe_roots)
}

fn collect_sandbox_root_closed_rules(cfg: &AppConfig, ini_lines: Option<&[String]>) -> Vec<String> {
    collect_sandbox_root_closed_rules_with_status(cfg, ini_lines).0
}

#[cfg(test)]
pub fn required_closed_paths(cfg: &AppConfig) -> Vec<String> {
    required_closed_paths_with_ini(cfg, None)
}

fn required_closed_paths_with_ini(cfg: &AppConfig, ini_lines: Option<&[String]>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    // Silently block known host MacType DLL injector directories when present on disk.
    for dir in crate::config::detect_mactype_dll_dirs() {
        if let Some(rule) = normalize_closed_dll_rule(&dir)
            && is_safe_ini_line(&rule)
            && seen.insert(rule.to_ascii_lowercase())
        {
            out.push(rule);
        }
    }
    // Always protect AgentBox's entire local control-plane & vault directory
    // (codex_auth_profiles, pending_vault_codex_login.json, updates cache, etc.)
    if seen.insert(AGENTBOX_LOCAL_DATA_CLOSED_RULE.to_ascii_lowercase()) {
        out.push(AGENTBOX_LOCAL_DATA_CLOSED_RULE.to_string());
    }
    // Always protect all sandbox container roots from cross-box reads
    for rule in collect_sandbox_root_closed_rules(cfg, ini_lines) {
        if seen.insert(rule.to_ascii_lowercase()) {
            out.push(rule);
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn stale_managed_rule_keys(
    cfg: &AppConfig,
    req_open: &[String],
    req_write: &[String],
    req_read: &[String],
    req_normal: &[String],
    req_closed: &[String],
    req_linger: &[String],
) -> HashSet<String> {
    let req_open_pipe = required_open_pipe_paths();
    let req_policy = required_full_host_policy_rules();
    stale_managed_rule_keys_with_ini(
        cfg,
        req_open,
        &req_open_pipe,
        req_policy,
        req_write,
        req_read,
        req_normal,
        req_closed,
        req_linger,
    )
}

#[allow(clippy::too_many_arguments)]
fn stale_managed_rule_keys_with_ini(
    cfg: &AppConfig,
    req_open: &[String],
    req_open_pipe: &[String],
    req_policy: &[&str],
    req_write: &[String],
    req_read: &[String],
    req_normal: &[String],
    req_closed: &[String],
    req_linger: &[String],
) -> HashSet<String> {
    let mut active_keys = HashSet::new();
    for p in req_open {
        active_keys.insert(normalize_rule_key(&format!("OpenFilePath={p}")));
    }
    for p in req_open_pipe {
        active_keys.insert(normalize_rule_key(&format!("OpenPipePath={p}")));
    }
    for rule in req_policy {
        active_keys.insert(normalize_rule_key(rule));
    }
    for p in req_write {
        active_keys.insert(normalize_rule_key(&format!("WriteFilePath={p}")));
    }
    for p in req_read {
        active_keys.insert(normalize_rule_key(&format!("ReadFilePath={p}")));
    }
    for p in req_normal {
        active_keys.insert(normalize_rule_key(&format!("NormalFilePath={p}")));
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

    // Retire narrower legacy AgentBox ClosedFilePath rules superseded by AGENTBOX_LOCAL_DATA_CLOSED_RULE
    insert_if_inactive(format!("ClosedFilePath={LEGACY_CODEX_AUTH_VAULT_CLOSED_RULE}"));
    insert_if_inactive(format!("ClosedFilePath={LEGACY_UPDATER_TRUST_CLOSED_RULE}"));

    for dir in &cfg.managed_install_dir_history {
        if crate::updater::safe_path(Path::new(dir)).is_ok() && is_safe_ini_line(dir) {
            insert_if_inactive(format!("ReadFilePath={dir}"));
        }
    }
    for rp in &cfg.removed_project_dirs {
        let t = normalize_windows_dir_path(rp);
        if !t.is_empty() && is_safe_ini_line(&t) {
            insert_if_inactive(format!("OpenFilePath={t}"));
        }
    }
    for rc in &cfg.removed_conflict_dll_dirs {
        if let Some(rule) = normalize_closed_dll_rule(rc) {
            insert_if_inactive(format!("ClosedFilePath={rule}"));
        }
    }

    let u = cfg.user_home.trim().trim_end_matches('\\');
    if !u.is_empty() {
        insert_if_inactive(format!("WriteFilePath={}", antigravity_state_parent(u)));
        insert_if_inactive(format!("WriteFilePath={}", codex_state_parent(u)));
        insert_if_inactive(format!("NormalFilePath={}", codex_state_parent(u)));
    }
    let enabled_ids: HashSet<&str> = enabled_presets(cfg).into_iter().map(|p| p.id).collect();
    for preset in BUILTIN_PRESETS {
        // Retire only the old exact file paths replaced by atomic-write patterns.
        if !u.is_empty() {
            for rel in preset.isolated_user_rel_paths {
                if let Some(old) = rel.strip_suffix('*')
                    && !old.contains('*')
                    && !old.ends_with('.')
                {
                    insert_if_inactive(format!(r"WriteFilePath={u}\{old}"));
                }
            }
        }
        if enabled_ids.contains(preset.id) {
            continue;
        }
        if !u.is_empty() {
            for rel in preset.shared_user_rel_paths {
                insert_if_inactive(format!(r"OpenFilePath={u}\{rel}"));
            }
            for rel in preset.readonly_user_rel_paths {
                insert_if_inactive(format!(r"ReadFilePath={u}\{rel}"));
                insert_if_inactive(format!(r"OpenFilePath={u}\{rel}"));
            }
            for rel in preset.isolated_user_rel_paths {
                insert_if_inactive(format!(r"WriteFilePath={u}\{rel}"));
            }
        }
        for raw in preset.isolated_raw_paths {
            insert_if_inactive(format!("WriteFilePath={raw}"));
        }
        for lp in preset.linger_processes {
            insert_if_inactive(format!("LingerProcess={lp}"));
        }
    }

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

    stale
}

pub fn read_ini_lines_auto(ini_path: &Path) -> Result<Vec<String>, String> {
    let bytes =
        fs::read(ini_path).map_err(|e| format!("读取 {} 失败: {e}", ini_path.display()))?;
    let text = if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let payload = &bytes[2..];
        if payload.len() % 2 != 0 {
            return Err(format!(
                "读取 {} 失败：UTF-16LE 文件字节长度为奇数（可能已截断），已拒绝继续以避免损坏配置。",
                ini_path.display()
            ));
        }
        let u16s: Vec<u16> = payload
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&u16s).map_err(|e| {
            format!(
                "读取 {} 失败：UTF-16LE 文件包含非法代理项序列 ({e})，请先用编辑器修复编码。",
                ini_path.display()
            )
        })?
    } else if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let payload = &bytes[2..];
        if payload.len() % 2 != 0 {
            return Err(format!(
                "读取 {} 失败：UTF-16BE 文件字节长度为奇数（可能已截断），已拒绝继续以避免损坏配置。",
                ini_path.display()
            ));
        }
        let u16s: Vec<u16> = payload
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&u16s).map_err(|e| {
            format!(
                "读取 {} 失败：UTF-16BE 文件包含非法代理项序列 ({e})，请先用编辑器修复编码。",
                ini_path.display()
            )
        })?
    } else if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        std::str::from_utf8(&bytes[3..])
            .map_err(|e| {
                format!(
                    "读取 {} 失败：UTF-8 BOM 文件存在非法字节序列 ({e})，请先用编辑器修复编码。",
                    ini_path.display()
                )
            })?
            .to_string()
    } else {
        match std::str::from_utf8(&bytes) {
            Ok(s) => s.to_string(),
            Err(_) => winapi::decode_ansi_acp(&bytes).map_err(|e| {
                format!(
                    "读取 {} 失败：非 UTF-8 编码且按系统 ANSI 代码页解码失败 ({e})",
                    ini_path.display()
                )
            })?,
        }
    };
    Ok(text
        .split('\n')
        .map(|s| s.trim_end_matches('\r').to_string())
        .collect())
}

pub fn write_ini_lines_atomic(ini_path: &Path, lines: &[String]) -> Result<(), String> {
    for (idx, line) in lines.iter().enumerate() {
        if !is_safe_ini_line(line) {
            return Err(format!(
                "安全拦截：第 {} 行 INI 内容包含非法换行或空字符，已拒绝写入 {}。",
                idx + 1,
                ini_path.display()
            ));
        }
    }
    let mut out = Vec::with_capacity(lines.len() * 48 + 3);
    out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    let joined = lines.join("\r\n");
    out.extend_from_slice(joined.as_bytes());
    if !joined.ends_with("\r\n") {
        out.extend_from_slice(b"\r\n");
    }

    let (tmp_path, mut f) = winapi::create_unique_temp_file(ini_path)
        .map_err(|e| format!("创建临时 INI 失败 ({}): {e}", ini_path.display()))?;
    if let Err(e) = f.write_all(&out) {
        drop(f);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("写入临时 INI 失败 ({}): {e}", tmp_path.display()));
    }
    if let Err(e) = f.sync_all() {
        drop(f);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("刷新临时文件到磁盘失败: {e}"));
    }
    drop(f);

    if let Err(e) = winapi::atomic_replace_file(&tmp_path, ini_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("写入 {} 失败: {e}", ini_path.display()));
    }
    Ok(())
}

/// Strictly matches AgentBox's own timestamped backup filenames:
/// `<file_name>.YYYYMMDD-HHMMSS.bak` or `<file_name>.YYYYMMDD-HHMMSS-<digits>.bak`.
pub fn is_agentbox_timestamped_backup_name(candidate: &str, base_file_name: &str) -> bool {
    let prefix = format!("{base_file_name}.");
    let Some(rest) = candidate.strip_prefix(&prefix) else {
        return false;
    };
    let Some(ts_part) = rest.strip_suffix(".bak") else {
        return false;
    };
    let bytes = ts_part.as_bytes();
    if bytes.len() < 15 {
        return false;
    }
    let date_ok = bytes[0..8].iter().all(|b| b.is_ascii_digit());
    let dash_ok = bytes[8] == b'-';
    let time_ok = bytes[9..15].iter().all(|b| b.is_ascii_digit());
    if !(date_ok && dash_ok && time_ok) {
        return false;
    }
    if bytes.len() == 15 {
        return true;
    }
    bytes[15] == b'-' && bytes.len() > 16 && bytes[16..].iter().all(|b| b.is_ascii_digit())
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

    if let Ok(entries) = fs::read_dir(parent) {
        let mut backups: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| is_agentbox_timestamped_backup_name(n, file_name))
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

fn find_all_section_bounds(lines: &[String], section: &str) -> Vec<(usize, usize)> {
    let target = format!("[{section}]");
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        if lines[i].trim().eq_ignore_ascii_case(&target) {
            let start = i;
            let mut end = lines.len();
            for (j, line) in lines.iter().enumerate().skip(start + 1) {
                let t = line.trim();
                if t.starts_with('[') && t.ends_with(']') && t.len() >= 3 {
                    end = j;
                    break;
                }
            }
            out.push((start, end));
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

fn find_section_bounds(lines: &[String], section: &str) -> Option<(usize, usize)> {
    find_all_section_bounds(lines, section).into_iter().next()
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
        let existing: Vec<String> = collect_all_non_system_sections(lines)
            .into_iter()
            .filter(|sec| !is_internal_codex_login_box(sec))
            .collect();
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
    let mut from_global = false;

    for (start, end) in find_all_section_bounds(lines, section_name) {
        for line in &lines[start + 1..end] {
            let t = line.trim();
            if let Some((k, v)) = t.split_once('=') {
                if k.trim().eq_ignore_ascii_case("FileRootPath") && !v.trim().is_empty() {
                    raw_root = Some(v.trim().to_string());
                }
            }
        }
    }

    if raw_root.is_none() {
        for (start, end) in find_all_section_bounds(lines, "GlobalSettings") {
            for line in &lines[start + 1..end] {
                let t = line.trim();
                if let Some((k, v)) = t.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("FileRootPath") && !v.trim().is_empty() {
                        raw_root = Some(v.trim().to_string());
                        from_global = true;
                    }
                }
            }
        }
    }

    if let Some(template) = raw_root {
        let expanded = expand_file_root_vars(cfg, &template, Some(sandbox_var));
        if !expanded.contains('%') {
            let base = PathBuf::from(normalize_windows_dir_path(&expanded));
            if from_global && !template.to_ascii_lowercase().contains("%sandbox%") {
                return base.join(sandbox_var);
            }
            return base;
        }
    }

    Path::new(&cfg.sandbox_root_dir).join(sandbox_var)
}

pub fn resolve_box_data_dir(cfg: &AppConfig, lines: &[String], box_name: &str) -> PathBuf {
    resolve_box_data_dir_with_section(cfg, lines, box_name, box_name)
}

pub fn parse_listpids_output_strict(text: &str) -> Result<(usize, Vec<u32>), String> {
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return Err("Start.exe /listpids 返回空输出".to_string());
    };
    let count = first
        .trim()
        .parse::<usize>()
        .map_err(|_| format!("无法解析 Start.exe /listpids 输出首行: {:?}", first.trim()))?;
    let mut pids = Vec::new();
    let mut seen = HashSet::new();
    for line in lines.filter(|l| !l.trim().is_empty()) {
        let pid = line.trim().parse::<u32>().map_err(|_| "非法 PID")?;
        if pid == 0 || !seen.insert(pid) {
            return Err("无效或重复 PID".into());
        }
        pids.push(pid);
    }
    if pids.len() != count {
        return Err("沙盒 PID 数量与声明不符".into());
    }
    Ok((count, pids))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessOwner {
    Host,
    ManagedBox(String),
    UnmanagedBox(String),
    Unknown,
}

fn classify_pid(pid: u32, boxes: &[(String, BoxPidProbe)], managed: &[String]) -> ProcessOwner {
    let mut owner = ProcessOwner::Host;
    for (name, probe) in boxes {
        match probe {
            BoxPidProbe::Unknown(_) => return ProcessOwner::Unknown,
            BoxPidProbe::Running { total_pids, pids } => {
                if *total_pids != pids.len() {
                    return ProcessOwner::Unknown;
                }
                if pids.contains(&pid) {
                    if owner != ProcessOwner::Host {
                        return ProcessOwner::Unknown;
                    }
                    owner = if managed.iter().any(|m| m.eq_ignore_ascii_case(name)) {
                        ProcessOwner::ManagedBox(name.clone())
                    } else {
                        ProcessOwner::UnmanagedBox(name.clone())
                    };
                }
            }
            BoxPidProbe::Stopped => {}
        }
    }
    owner
}

pub fn process_owners(cfg: &AppConfig, pids: &[u32]) -> Result<Vec<ProcessOwner>, String> {
    if !winapi::is_trusted_elevated_sandboxie_dir(Path::new(&cfg.sandboxie_dir)) {
        return Err("无法验证 Sandboxie 目录".into());
    }
    let lines = read_ini_lines_auto(&cfg.ini_path())?;
    if !lines.iter().any(|s| s.trim().starts_with('[') && s.trim().ends_with(']')) {
        return Err("无法确认沙盒列表完整性".into());
    }
    let mut names = collect_all_non_system_sections(&lines);
    // DefaultBox is excluded from management but may still own a process.
    if lines.iter().any(|s| s.trim().eq_ignore_ascii_case("[DefaultBox]")) {
        names.push("DefaultBox".into());
    }
    // Internal temp login box is hidden from managed UI lists, but its PIDs must never look like Host.
    if lines
        .iter()
        .any(|s| s.trim().eq_ignore_ascii_case(&format!("[{CODEX_LOGIN_BOX}]")))
        && !names.iter().any(|n| is_internal_codex_login_box(n))
    {
        names.push(CODEX_LOGIN_BOX.into());
    }
    let boxes: Vec<_> = names.into_iter().map(|name| {
        let probe = probe_box_pids(cfg, &name);
        (name, probe)
    }).collect();
    let managed = cfg.managed_boxes.as_deref().unwrap_or_default();
    Ok(pids.iter().map(|&pid| classify_pid(pid, &boxes, managed)).collect())
}

pub fn probe_box_pids(cfg: &AppConfig, box_name: &str) -> BoxPidProbe {
    if !is_valid_box_name(box_name) {
        return BoxPidProbe::Unknown(format!("非法沙盒名称: {box_name}"));
    }
    let start_exe = cfg.start_exe();
    if !start_exe.is_file() {
        return BoxPidProbe::Unknown(format!("找不到 Start.exe: {}", start_exe.display()));
    }
    let mut cmd = Command::new(&start_exe);
    cmd.args([format!("/box:{box_name}"), "/listpids".to_string()])
        .creation_flags(CREATE_NO_WINDOW);
    let out = match run_command_output_with_timeout(&mut cmd, START_EXE_TIMEOUT_MS, "Start.exe /listpids") {
        Ok(o) => o,
        Err(e) => return BoxPidProbe::Unknown(e),
    };
    if !out.status.success() {
        return BoxPidProbe::Unknown(format!(
            "Start.exe /listpids 返回非零退出码: {:?}",
            out.status.code()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    match parse_listpids_output_strict(&text) {
        Ok((0, _)) => BoxPidProbe::Stopped,
        Ok((total_pids, pids)) => BoxPidProbe::Running { total_pids, pids },
        Err(e) => BoxPidProbe::Unknown(e),
    }
}

pub fn get_box_running_state(cfg: &AppConfig, box_name: &str) -> BoxRunningState {
    let (total_pids, pids) = match probe_box_pids(cfg, box_name) {
        BoxPidProbe::Stopped => return BoxRunningState::default(),
        BoxPidProbe::Unknown(err) => {
            return BoxRunningState {
                total_pids: 0,
                targets: HashMap::new(),
                probe_error: Some(err),
            };
        }
        BoxPidProbe::Running { total_pids, pids } => (total_pids, pids),
    };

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
        probe_error: None,
    }
}

pub(crate) fn stop_box_and_wait_with_ops(
    cfg: &AppConfig,
    box_name: &str,
    timeout_ms: u64,
    ops: &dyn BoxRuntimeOps,
) -> StopBoxOutcome {
    if !is_valid_box_name(box_name) {
        return StopBoxOutcome::ProbeFailed(format!("非法沙盒名称: {box_name}"));
    }
    match ops.probe_pids(cfg, box_name) {
        BoxPidProbe::Stopped => return StopBoxOutcome::Stopped,
        BoxPidProbe::Unknown(err) => return StopBoxOutcome::ProbeFailed(err),
        BoxPidProbe::Running { .. } => {}
    }

    if let Err(err) = ops.terminate_box(cfg, box_name) {
        return StopBoxOutcome::ProbeFailed(err);
    }

    let start = Instant::now();
    let mut last_probe_err: Option<String> = None;
    let mut stopped = false;
    while start.elapsed() < Duration::from_millis(timeout_ms) {
        match ops.probe_pids(cfg, box_name) {
            BoxPidProbe::Stopped => {
                stopped = true;
                break;
            }
            BoxPidProbe::Running { .. } => {
                last_probe_err = None;
            }
            BoxPidProbe::Unknown(err) => {
                last_probe_err = Some(err);
            }
        }
        thread::sleep(Duration::from_millis(200));
    }
    if !stopped {
        match ops.probe_pids(cfg, box_name) {
            BoxPidProbe::Stopped => stopped = true,
            BoxPidProbe::Running { .. } => last_probe_err = None,
            BoxPidProbe::Unknown(err) => last_probe_err = Some(err),
        }
    }
    if stopped {
        // Allow Sandboxie driver/SbieSvc to finish unloading RegHive and tearing down the kernel object dir
        thread::sleep(Duration::from_millis(300));
        StopBoxOutcome::Stopped
    } else if let Some(err) = last_probe_err {
        StopBoxOutcome::ProbeFailed(err)
    } else {
        StopBoxOutcome::StillRunning
    }
}

pub fn stop_box_and_wait(cfg: &AppConfig, box_name: &str, timeout_ms: u64) -> StopBoxOutcome {
    stop_box_and_wait_with_ops(cfg, box_name, timeout_ms, &RealStartExeOps)
}

pub fn reload_sandboxie(cfg: &AppConfig) -> Result<(), String> {
    let start_exe = cfg.start_exe();
    if !start_exe.is_file() {
        return Err(format!("找不到 Start.exe: {}", start_exe.display()));
    }
    let mut cmd = Command::new(&start_exe);
    cmd.arg("/reload").creation_flags(CREATE_NO_WINDOW);
    let out = run_command_output_with_timeout(&mut cmd, START_EXE_TIMEOUT_MS, "Start.exe /reload")?;
    if !out.status.success() {
        return Err(format!(
            "Start.exe /reload 返回非零退出码: {:?}",
            out.status.code()
        ));
    }
    Ok(())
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

const CORE_REQUIRED_BOX_RULES: &[&str] = &[
    "UseFileDeleteV2=y",
    "UseRegDeleteV2=y",
    "AutoRecover=y",
    "BoxNameTitle=y",
    "OpenWPADEndpoint=y",
];

const DISALLOWED_BOX_RULE_KEYS: &[&str] = &[
    "fakeadminrights=y",
    "dropadminrights=y",
    "autodelete=y",
    "autodeletesnapshottarget=current",
    "customcolor=y",
];

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) {
        let (head, tail) = s.split_at(prefix.len());
        if head.eq_ignore_ascii_case(prefix) {
            return Some(tail);
        }
    }
    None
}

fn is_truthy_ini_val(val: &str) -> bool {
    let t = val.trim();
    t.eq_ignore_ascii_case("y")
        || t.eq_ignore_ascii_case("yes")
        || t == "1"
        || t.eq_ignore_ascii_case("true")
}

fn is_falsy_ini_val(val: &str) -> bool {
    let t = val.trim();
    t.eq_ignore_ascii_case("n")
        || t.eq_ignore_ascii_case("no")
        || t == "0"
        || t.eq_ignore_ascii_case("false")
}

fn is_conflicting_full_host_policy_line(line: &str) -> bool {
    let Some((k, v)) = line.trim().split_once('=') else {
        return false;
    };
    let k = k.trim();
    (k.eq_ignore_ascii_case("BlockNetworkFiles") && is_truthy_ini_val(v))
        || (k.eq_ignore_ascii_case("DontOpenForBoxed") && is_truthy_ini_val(v))
        || (k.eq_ignore_ascii_case("OriginalToken") && is_falsy_ini_val(v))
}

fn is_unscoped_bare_drive_root(raw_val: &str) -> bool {
    let trimmed = raw_val.trim();
    let bytes = trimmed.as_bytes();
    bytes.len() == 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes[2] == b'\\'
}

fn is_truthy_open_credentials_line(line: &str) -> bool {
    if let Some((k, v)) = line.trim().split_once('=') {
        k.trim().eq_ignore_ascii_case("OpenCredentials") && is_truthy_ini_val(v)
    } else {
        false
    }
}

fn section_has_open_credentials(lines: &[String], section: &str) -> bool {
    find_all_section_bounds(lines, section)
        .into_iter()
        .any(|(start, end)| {
            lines[start + 1..end]
                .iter()
                .any(|l| is_truthy_open_credentials_line(l))
        })
}

fn section_referenced_templates(lines: &[String], section: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (start, end) in find_all_section_bounds(lines, section) {
        for l in &lines[start + 1..end] {
            if let Some((k, v)) = l.trim().split_once('=') {
                if k.trim().eq_ignore_ascii_case("Template") {
                    let tpl = v.trim();
                    if !tpl.is_empty() {
                        out.push(tpl.to_string());
                    }
                }
            }
        }
    }
    out
}

fn find_open_credentials_in_templates(lines: &[String], seed_sections: &[&str]) -> Option<String> {
    let mut queue: Vec<String> = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();

    if section_has_open_credentials(lines, "TemplateSettings") {
        return Some("TemplateSettings".to_string());
    }

    for &sec in seed_sections {
        for tpl in section_referenced_templates(lines, sec) {
            queue.push(tpl);
        }
    }

    while let Some(tpl) = queue.pop() {
        let key = tpl.to_ascii_lowercase();
        if !visited.insert(key) {
            continue;
        }
        let candidates = [
            format!("Template_{tpl}"),
            format!("Template_Local_{tpl}"),
            tpl.clone(),
        ];
        for cand in candidates {
            if find_section_bounds(lines, &cand).is_some() {
                if section_has_open_credentials(lines, &cand) {
                    return Some(cand);
                }
                for nested in section_referenced_templates(lines, &cand) {
                    queue.push(nested);
                }
            }
        }
    }
    None
}

#[cfg(test)]
fn check_open_credentials_error(cfg: &AppConfig, box_name: &str) -> Option<String> {
    let lines = match read_ini_lines_auto(&cfg.ini_path()) {
        Ok(l) => l,
        Err(e) => {
            return Some(format!(
                "安全保护：无法读取 Sandboxie.ini ({e})，无法确认 OpenCredentials 状态，已拒绝执行沙盒内 WinCred 凭据清理以防影响宿主机。"
            ));
        }
    };
    open_credentials_error(&lines, box_name)
}

fn open_credentials_error(lines: &[String], box_name: &str) -> Option<String> {
    let in_global = section_has_open_credentials(lines, "GlobalSettings");
    let in_box = section_has_open_credentials(lines, box_name);
    let in_template = find_open_credentials_in_templates(lines, &["GlobalSettings", box_name]);
    if let Some(tpl_sec) = in_template {
        return Some(format!(
            "安全保护：沙盒 [{box_name}] 引用的模板段 [{tpl_sec}] 配置了 OpenCredentials，沙盒内 CredDeleteW 会透传删除宿主机凭据！请手动检查并移除 [{tpl_sec}] 中的 OpenCredentials 后重试。"
        ));
    }
    match (in_global, in_box) {
        (true, true) => Some(format!(
            "安全保护：[GlobalSettings] 与沙盒 [{box_name}] 均配置了 OpenCredentials，沙盒内 CredDeleteW 会透传删除宿主机凭据！请手动从 Sandboxie.ini 的 [GlobalSettings] 移除该规则，并点击右上角「同步配置」清理 [{box_name}] 后重试。"
        )),
        (true, false) => Some(
            "安全保护：[GlobalSettings] 配置了 OpenCredentials，沙盒内 CredDeleteW 会透传删除宿主机凭据！请手动从 Sandboxie.ini 的 [GlobalSettings] 移除该规则并重载后重试。"
                .to_string(),
        ),
        (false, true) => Some(format!(
            "安全保护：沙盒 [{box_name}] 配置了 OpenCredentials，沙盒内 CredDeleteW 会透传删除宿主机凭据！请先点击右上角「同步配置」清理该规则后重试。"
        )),
        (false, false) => None,
    }
}

fn collect_inherited_sections(lines: &[String], seed_sections: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen_sec: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = Vec::new();
    let mut visited_tpl: HashSet<String> = HashSet::new();

    let mut push_sec = |name: &str, out: &mut Vec<String>, queue: &mut Vec<String>| {
        if find_section_bounds(lines, name).is_some()
            && seen_sec.insert(name.to_ascii_lowercase())
        {
            out.push(name.to_string());
            for tpl in section_referenced_templates(lines, name) {
                queue.push(tpl);
            }
        }
    };

    push_sec("TemplateSettings", &mut out, &mut queue);
    for &sec in seed_sections {
        push_sec(sec, &mut out, &mut queue);
    }

    while let Some(tpl) = queue.pop() {
        let key = tpl.to_ascii_lowercase();
        if !visited_tpl.insert(key) {
            continue;
        }
        let candidates = [
            format!("Template_{tpl}"),
            format!("Template_Local_{tpl}"),
            tpl.clone(),
        ];
        for cand in candidates {
            push_sec(&cand, &mut out, &mut queue);
        }
    }
    out
}

fn expand_sandboxie_path_for_check(raw_val: &str, u_norm: &str) -> String {
    let trimmed = raw_val.trim();
    // Handle optional Sandboxie process prefix such as `codex.exe,C:\...` or `C:\Tools\app.exe,C:\...`
    let path_part = match trimmed.split_once(',') {
        Some((lhs, rhs)) => {
            let lhs_clean = lhs.trim().trim_matches('"');
            let rhs_clean = rhs.trim();
            let lhs_is_proc = (!lhs_clean.contains('\\')
                && !lhs_clean.contains('/')
                && !lhs_clean.contains(':'))
                || lhs_clean.to_ascii_lowercase().ends_with(".exe")
                || lhs_clean.starts_with('<')
                || lhs_clean.starts_with('!');
            let rhs_bytes = rhs_clean.as_bytes();
            let rhs_looks_like_path = rhs_clean.starts_with('\\')
                || rhs_clean.starts_with('%')
                || rhs_clean.starts_with('|')
                || rhs_clean.starts_with('"')
                || (rhs_bytes.len() >= 2
                    && rhs_bytes[0].is_ascii_alphabetic()
                    && rhs_bytes[1] == b':')
                || rhs_clean.to_ascii_lowercase().starts_with("hk");
            if lhs_is_proc || rhs_looks_like_path {
                rhs_clean
            } else {
                trimmed
            }
        }
        None => trimmed,
    };
    let normalized = path_part.trim_matches('"').replace('/', "\\");
    let mut s = strip_nt_object_prefix(&normalized).to_ascii_lowercase();
    let appdata = format!(r"{u_norm}\appdata\roaming");
    let local_appdata = format!(r"{u_norm}\appdata\local");
    let temp_dir = format!(r"{u_norm}\appdata\local\temp");
    let desktop_dir = format!(r"{u_norm}\desktop");
    let personal_dir = format!(r"{u_norm}\documents");
    let favorites_dir = format!(r"{u_norm}\favorites");
    let windows = std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".into())
        .trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    let sys_drive = std::env::var("SystemDrive")
        .ok()
        .map(|d| d.trim().trim_end_matches('\\').to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| windows.get(..2).unwrap_or("c:").to_string());
    let prog_files = std::env::var("ProgramFiles")
        .unwrap_or_else(|_| format!(r"{sys_drive}\program files"))
        .trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    let prog_files_x86 = std::env::var("ProgramFiles(x86)")
        .unwrap_or_else(|_| format!(r"{sys_drive}\program files (x86)"))
        .trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    let prog_data = std::env::var("ProgramData")
        .unwrap_or_else(|_| format!(r"{sys_drive}\programdata"))
        .trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    let public_dir = std::env::var("PUBLIC")
        .unwrap_or_else(|_| format!(r"{sys_drive}\users\public"))
        .trim()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    s = s.replace("%systemroot%", &windows).replace("%windir%", &windows);
    s = s.replace("%systemdrive%", &sys_drive);
    s = s.replace("%userprofile%", u_norm);
    s = s.replace("%appdata%", &appdata);
    s = s.replace("%localappdata%", &local_appdata);
    s = s.replace("%temp%", &temp_dir).replace("%tmp%", &temp_dir);
    s = s.replace("%desktop%", &desktop_dir);
    s = s.replace("%personal%", &personal_dir);
    s = s.replace("%favorites%", &favorites_dir);
    s = s.replace("%programfiles(x86)%", &prog_files_x86);
    s = s.replace("%programfiles%", &prog_files);
    s = s.replace("%programdata%", &prog_data);
    s = s.replace("%public%", &public_dir);
    s
}

fn has_unexpanded_env_var(s: &str) -> bool {
    if let Some(first) = s.find('%') {
        s[first + 1..].contains('%')
    } else {
        false
    }
}

fn normalize_openkey_path_for_check(raw_val: &str, u_norm: &str) -> Option<String> {
    let mut path = expand_sandboxie_path_for_check(raw_val, u_norm);
    if let Some(rest) = path
        .strip_prefix(r"\registry\user\")
        .or_else(|| path.strip_prefix(r"hkey_users\"))
        .or_else(|| path.strip_prefix(r"hku\"))
    {
        let (sid, sub) = rest.split_once('\\')?;
        if sid.is_empty() || sid == "*" || sub.is_empty() {
            return None;
        }
        if sid.ends_with("_classes") {
            path = format!(r"hkcu\software\classes\{sub}");
        } else {
            path = format!(r"hkcu\{sub}");
        }
    } else {
        path = path
            .replace("hkey_current_user", "hkcu")
            .replace("hkey_classes_root", r"hkcu\software\classes")
            .replace("hkcr", r"hkcu\software\classes");
    }
    Some(path)
}

fn open_file_path_conflicts_with_gpt_auth(open_val_norm: &str, u_norm: &str) -> bool {
    if open_val_norm.is_empty() || open_val_norm == "*" || open_val_norm == r"\*" {
        return true;
    }

    let exact_targets = [
        format!(r"{u_norm}\.codex\auth.json"),
        format!(r"{u_norm}\.codex\auth.json.lock"),
        format!(r"{u_norm}\.codex\auth.lock"),
        format!(r"{u_norm}\.codex\.agentbox_codex_profile"),
        format!(r"{u_norm}\.codex\installation_id"),
        format!(r"{u_norm}\.codex\cap_sid"),
        format!(r"{u_norm}\.codex\models_cache.json"),
        format!(r"{u_norm}\.codex\sessions"),
        format!(r"{u_norm}\.codex\archived_sessions"),
        format!(r"{u_norm}\.codex\memories"),
        format!(r"{u_norm}\.codex\history.jsonl"),
        format!(r"{u_norm}\.codex\memories_1.sqlite"),
        format!(r"{u_norm}\.codex\.codex-global-state.json"),
        format!(r"{u_norm}\.codex\.codex-global-state.sqlite"),
        format!(r"{u_norm}\.codex\secrets"),
        format!(r"{u_norm}\.codex\.sandbox-secrets"),
        format!(r"{u_norm}\.codex\mcp-oauth-locks"),
        format!(r"{u_norm}\.codex\app-server-control"),
        format!(r"{u_norm}\.codex\app-server-daemon"),
        format!(r"{u_norm}\.codex\process_manager"),
        format!(r"{u_norm}\appdata\roaming\codex"),
        format!(r"{u_norm}\appdata\roaming\chatgpt"),
        format!(r"{u_norm}\appdata\roaming\openai"),
        format!(r"{u_norm}\appdata\local\openai\codex"),
    ];
    let pkg_prefixes = [
        format!(r"{u_norm}\appdata\local\packages\openai.codex_"),
        format!(r"{u_norm}\appdata\local\packages\openai.chatgpt_"),
    ];

    let trimmed = open_val_norm.trim_end_matches('\\');
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.len() == 2 && trimmed.ends_with(':') && u_norm.starts_with(trimmed) {
        return true;
    }

    if let Some(wild_pos) = trimmed.find(['*', '?']) {
        let prefix = trimmed[..wild_pos].trim_end_matches('\\');
        if prefix.is_empty() {
            return true;
        }
        if prefix.len() == 2 && prefix.ends_with(':') && u_norm.starts_with(prefix) {
            return true;
        }
        for t in &exact_targets {
            if t.starts_with(prefix) || is_same_or_ancestor_norm(t, prefix) {
                return true;
            }
        }
        for p in &pkg_prefixes {
            if p.starts_with(prefix) || prefix.starts_with(p) {
                return true;
            }
        }
        return false;
    }

    for t in &exact_targets {
        if is_same_or_ancestor_norm(trimmed, t) || is_same_or_ancestor_norm(t, trimmed) {
            return true;
        }
    }
    for p in &pkg_prefixes {
        if trimmed.starts_with(p) || is_same_or_ancestor_norm(trimmed, p) {
            return true;
        }
    }
    false
}

fn overlaps_isolated_path(rule: &str, target: &str) -> bool {
    let rule_norm = rule.trim().to_ascii_lowercase();
    let target_norm = target.trim().to_ascii_lowercase();
    let rule_exact = rule_norm.starts_with('|');
    let target_exact = target_norm.starts_with('|');
    let rule = rule_norm.trim_start_matches('|').trim_end_matches('\\');
    let target = target_norm.trim_start_matches('|').trim_end_matches('\\');
    let prefix = rule.split(['*', '?']).next().unwrap_or_default();
    let base = target.trim_end_matches('*');
    if prefix.is_empty() {
        return true;
    }
    if prefix == base {
        return true;
    }
    if prefix != rule && base.starts_with(prefix) {
        return true;
    }
    if target.ends_with('*') && !target_exact && prefix.starts_with(base) {
        return true;
    }
    if !rule_exact && is_same_or_ancestor_norm(prefix, base) {
        return true;
    }
    if !target_exact && is_same_or_ancestor_norm(base, prefix) {
        return true;
    }
    false
}

pub fn check_gpt_auth_isolation_error(cfg: &AppConfig, box_name: &str) -> Option<String> {
    check_preset_auth_isolation_error(cfg, box_name, "codex")
}

pub fn check_antigravity_auth_isolation_error(cfg: &AppConfig, box_name: &str) -> Option<String> {
    check_preset_auth_isolation_error(cfg, box_name, "antigravity")
}

pub fn check_preset_auth_isolation_error(
    cfg: &AppConfig,
    box_name: &str,
    preset_id: &str,
) -> Option<String> {
    let Some(preset) = agents::get_preset(preset_id) else {
        return Some(format!("安全保护：未知预设 {preset_id}，已中止操作。"));
    };
    let label = match preset.id {
        "antigravity" => "Antigravity",
        "codex" => "GPT/Codex",
        _ => preset.name,
    };
    let is_ag = preset.id == "antigravity";
    let is_codex = preset.id == "codex";
    let sync = "请先确认已启用对应预设，并点击右上角「同步配置」后重试。";
    let u = cfg.user_home.trim().trim_end_matches('\\');
    if u.is_empty() {
        return Some(format!("安全保护：用户目录为空，无法核验 {label} 隔离规则。{sync}"));
    }
    let u_norm = u.replace('/', "\\").to_ascii_lowercase();
    let lines = match read_ini_lines_auto(&cfg.ini_path()) {
        Ok(l) => l,
        Err(e) => return Some(format!("无法读取 Sandboxie.ini ({e})，已中止操作。{sync}")),
    };
    if is_system_section(box_name) || (cfg.managed_boxes.is_some() && !cfg.is_box_managed(box_name)) {
        return Some(format!("沙盒 [{box_name}] 不在托管名单内，已中止操作。{sync}"));
    }
    if let Some(err) = open_credentials_error(&lines, box_name) {
        return Some(if err.contains("同步配置") { err } else { format!("{err} {sync}") });
    }
    let box_bounds = find_all_section_bounds(&lines, box_name);
    if box_bounds.is_empty() {
        return Some(format!("Sandboxie.ini 中找不到沙盒 [{box_name}] 的配置段。{sync}"));
    }

    let mut box_norm_rules: HashSet<String> = HashSet::new();
    for (b_start, b_end) in &box_bounds {
        for l in &lines[*b_start + 1..*b_end] {
            box_norm_rules.insert(normalize_rule_key(l));
        }
    }

    let mut protected: Vec<String> = CREDENTIAL_PATHS.iter().map(|s| s.to_string()).collect();
    protected.extend(preset.isolated_user_rel_paths.iter().map(|p| format!(r"{u}\{p}")));
    protected.extend(preset.isolated_raw_paths.iter().map(|s| s.to_string()));
    if is_ag {
        protected.push(antigravity_state_parent(u));
    }

    let mut required: Vec<String> = protected
        .iter()
        .map(|p| format!("WriteFilePath={p}"))
        .collect();
    if is_codex {
        required.push(format!("NormalFilePath={}", codex_state_parent(u)));
    }
    required.push(format!("ClosedFilePath={AGENTBOX_LOCAL_DATA_CLOSED_RULE}"));

    let (closed_roots, unsafe_roots) =
        collect_sandbox_root_closed_rules_with_status(cfg, Some(&lines));
    if !unsafe_roots.is_empty() {
        return Some(format!(
            "安全保护：沙盒目录 ({}) 无法安全封闭（可能与用户目录或系统目录重合），已阻止启动以防跨沙盒凭据泄露。",
            unsafe_roots.join("、")
        ));
    }
    for rule in closed_roots {
        required.push(format!("ClosedFilePath={rule}"));
    }
    if let Some(ini_read) = managed_sandboxie_ini_read_path(cfg) {
        required.push(format!("ReadFilePath={ini_read}"));
    }
    if let Some(cfg_read) = managed_agentbox_config_read_path(cfg) {
        required.push(format!("ReadFilePath={cfg_read}"));
    }

    if let Some(missing) = required.iter().find(|r| !box_norm_rules.contains(&normalize_rule_key(r))) {
        return Some(format!(
            "安全保护：沙盒 [{box_name}] 尚未同步完整的 {label} 隔离规则（缺少 {missing}）。{sync}"
        ));
    }
    let protected: Vec<_> = protected
        .iter()
        .map(|p| expand_sandboxie_path_for_check(p, &u_norm))
        .collect();

    let mut key_targets: Vec<String> = vec![
        r"hkcu\software\agentbox".to_string(),
        r"hkcu\software\classes\antigravity".to_string(),
        r"hkcu\software\classes\http".to_string(),
        r"hkcu\software\classes\https".to_string(),
        r"hkcu\software\classes\chromehtml".to_string(),
    ];
    for pid in winapi::detect_url_progids() {
        let lower = format!(r"hkcu\software\classes\{}", pid.trim().to_ascii_lowercase());
        if !key_targets.contains(&lower) {
            key_targets.push(lower);
        }
    }

    let codex_parent_norm = format!(r"|{u_norm}\.codex");
    let expected_codex_normal_key =
        normalize_rule_key(&format!("NormalFilePath={}", codex_state_parent(u)));

    for sec in collect_inherited_sections(&lines, &["GlobalSettings", box_name]) {
        for (s_start, s_end) in find_all_section_bounds(&lines, &sec) {
            for l in &lines[s_start + 1..s_end] {
                let trimmed_line = l.trim();
                if let Some((key, rest)) = trimmed_line.split_once('=') {
                    let key_trimmed = key.trim();
                    let key = key_trimmed.to_ascii_lowercase();
                    let value = rest.trim();
                    if is_codex
                        && key == "writefilepath"
                        && expand_sandboxie_path_for_check(rest, &u_norm).trim_end_matches('\\')
                            == codex_parent_norm
                    {
                        return Some(format!(
                            "安全保护：[{sec}] 中的 {key_trimmed} 规则（{trimmed_line}）与 {label} 隔离冲突（残留精确 Write 父目录规则会在经典模式下压过 NormalFilePath），已中止操作。请移除冲突规则。{sync}"
                        ));
                    }
                    if (key == "template" && value.eq_ignore_ascii_case("OpenProtectedStorage"))
                        || (matches!(key.as_str(), "nosecurityisolation" | "openprotectedstorage")
                            && is_truthy_ini_val(value))
                        || (key == "openipcpath"
                            && overlaps_isolated_path(
                                &expand_sandboxie_path_for_check(value, &u_norm),
                                r"\rpc control\protected_storage",
                            ))
                    {
                        return Some(format!(
                            "安全保护：[{sec}] 的 {trimmed_line} 与凭据隔离冲突，请移除后重载。{sync}"
                        ));
                    }
                    if key == "openkeypath" {
                        let conflicts_key = match normalize_openkey_path_for_check(value, &u_norm) {
                            None => true,
                            Some(path) => {
                                has_unexpanded_env_var(&path)
                                    || key_targets
                                        .iter()
                                        .any(|target| overlaps_isolated_path(&path, target))
                            }
                        };
                        if conflicts_key {
                            return Some(format!(
                                "安全保护：[{sec}] 的 {trimmed_line} 与浏览器绑定或协议隔离冲突，请移除后重载。{sync}"
                            ));
                        }
                    }
                    if matches!(
                        key.as_str(),
                        "openfilepath" | "openpipepath" | "normalfilepath" | "readfilepath"
                    ) {
                        let path = expand_sandboxie_path_for_check(rest, &u_norm);
                        let drive_root = is_unscoped_bare_drive_root(
                            &normalize_windows_dir_path(path.trim_end_matches('*')),
                        );
                        // Once all required WriteFilePath/ClosedFilePath/ReadFilePath guards are
                        // verified present directly on `[box_name]` above, AgentBox's own unscoped
                        // bare drive-root `OpenPipePath=X:\` on `[box_name]` sits strictly below
                        // every `WriteFilePath` in both classical (`Write > Open`) and specificity evaluation.
                        if sec.eq_ignore_ascii_case(box_name)
                            && key == "openpipepath"
                            && is_unscoped_bare_drive_root(rest)
                        {
                            continue;
                        }
                        if is_codex
                            && sec.eq_ignore_ascii_case(box_name)
                            && normalize_rule_key(trimmed_line) == expected_codex_normal_key
                        {
                            continue;
                        }
                        if drive_root
                            || path.starts_with(r"\device\harddisk")
                            || has_unexpanded_env_var(&path)
                            || protected
                                .iter()
                                .any(|target| overlaps_isolated_path(&path, target))
                            || (is_codex && path.trim_end_matches('\\') == codex_parent_norm)
                            || (is_codex && open_file_path_conflicts_with_gpt_auth(&path, &u_norm))
                        {
                            return Some(format!(
                                "安全保护：[{sec}] 中的 {key_trimmed} 规则（{trimmed_line}）与 {label} 隔离冲突，已中止操作。请移除冲突规则。{sync}"
                            ));
                        }
                    }
                }
            }
        }
    }

    None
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
        Err(e) => {
            return SandboxSnapshot {
                ini_read_error: Some(e),
                host_accounts,
                managed: Vec::new(),
                unmanaged_names: Vec::new(),
            };
        }
    };

    let mut section_order: Vec<String> = Vec::new();
    let mut section_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut seen_lower: HashSet<String> = HashSet::new();
    let mut current: Option<String> = None;

    for raw in &lines {
        let t = raw.trim();
        if t.starts_with('[') && t.ends_with(']') && t.len() >= 3 {
            let sec = t[1..t.len() - 1].to_string();
            if seen_lower.insert(sec.to_ascii_lowercase()) {
                section_order.push(sec.clone());
                section_map.insert(sec.clone(), Vec::new());
                current = Some(sec);
            } else {
                current = None;
            }
        } else if let Some(ref sec) = current {
            if let Some(vec) = section_map.get_mut(sec) {
                vec.push(t.to_string());
            }
        }
    }

    let req_open = required_open_paths(cfg);
    let req_open_pipe = required_open_pipe_paths();
    let req_policy = required_full_host_policy_rules();
    let req_write = required_write_paths(cfg);
    let req_read = required_read_paths(cfg);
    let req_normal = required_normal_paths(cfg);
    let req_closed = required_closed_paths_with_ini(cfg, Some(&lines));
    let req_linger = required_linger_processes(cfg);
    let conflict_keys = conflicting_rule_keys(&req_open, &req_write, &req_read, &req_normal);
    let stale_keys = stale_managed_rule_keys_with_ini(
        cfg,
        &req_open,
        &req_open_pipe,
        req_policy,
        &req_write,
        &req_read,
        &req_normal,
        &req_closed,
        &req_linger,
    );
    let shadow_checks = shadow_check_rel_paths_for_cfg(cfg);

    let mut managed = Vec::new();
    let mut unmanaged_names = Vec::new();

    let hide_internal_login_box = is_owned_codex_login_box(cfg, &lines);
    for name in section_order {
        if is_system_section(&name) {
            continue;
        }
        if hide_internal_login_box && is_internal_codex_login_box(&name) {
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
            if let Some(rest) = strip_prefix_ascii_ci(bl, "BorderColor=") {
                if let Some(hex) = rest.get(..7) {
                    if is_valid_hex_color(hex) {
                        color = hex.to_string();
                    }
                }
            }
            if let Some(rest) = strip_prefix_ascii_ci(bl, "OpenFilePath=")
                .or_else(|| strip_prefix_ascii_ci(bl, "OpenPipePath="))
            {
                let trimmed_rest = rest.trim();
                if normalize_windows_dir_path(trimmed_rest) != trimmed_rest {
                    trailing_slash_count += 1;
                }
            }
            norm_set.insert(normalize_rule_key(bl));
        }

        let mut missing_count = 0usize;
        for rule in CORE_REQUIRED_BOX_RULES {
            if !norm_set.contains(&normalize_rule_key(rule)) {
                missing_count += 1;
            }
        }
        for rule in req_policy {
            if !norm_set.contains(&normalize_rule_key(rule)) {
                missing_count += 1;
            }
        }
        for p in &req_open {
            if !norm_set.contains(&normalize_rule_key(&format!("OpenFilePath={p}"))) {
                missing_count += 1;
            }
        }
        for p in &req_open_pipe {
            if !norm_set.contains(&normalize_rule_key(&format!("OpenPipePath={p}"))) {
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
        for p in &req_normal {
            if !norm_set.contains(&normalize_rule_key(&format!("NormalFilePath={p}"))) {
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
        for bad in DISALLOWED_BOX_RULE_KEYS {
            if norm_set.contains(*bad) {
                stale_removed_count += 1;
            }
        }
        for entry in &norm_set {
            if is_truthy_open_credentials_line(entry) || is_conflicting_full_host_policy_line(entry)
            {
                stale_removed_count += 1;
            }
        }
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
        let codex_auth_profile = cfg
            .get_box_codex_auth_profile(&name)
            .map(|s| s.to_string());

        managed.push(SandboxInfo {
            name,
            border_color: color,
            account_summary,
            preset_accounts,
            account_warning: None,
            running_pids: running_state.total_pids,
            probe_error: running_state.probe_error,
            target_states: running_state.targets,
            shadow_count,
            missing_count,
            trailing_slash_count,
            stale_removed_count,
            quarantine_dir,
            chrome_profile,
            codex_auth_profile,
        });
    }

    // Detect duplicate email/account across managed sandboxes, against host, and against bound Chrome Profile
    let mut pair_counts: HashMap<(String, String), usize> = HashMap::new();
    for info in &managed {
        for (pid, acc) in &info.preset_accounts {
            let Some(norm_id) = agents::normalize_account_identity_for_dedup(acc) else {
                continue;
            };
            *pair_counts.entry((pid.clone(), norm_id)).or_insert(0) += 1;
        }
    }

    let chrome_profiles = crate::config::list_chrome_profiles(&cfg.user_home);
    let profile_email_map: HashMap<String, String> = chrome_profiles
        .into_iter()
        .filter(|p| !p.user_email.trim().is_empty())
        .map(|p| {
            (
                p.dir_name.trim().to_ascii_lowercase(),
                p.user_email.trim().to_string(),
            )
        })
        .collect();

    for info in &mut managed {
        let mut warns: Vec<String> = Vec::new();
        for preset in BUILTIN_PRESETS {
            let pid = preset.id;
            let Some(acc) = info.preset_accounts.get(pid) else {
                continue;
            };
            let Some(acc_norm) = agents::normalize_account_identity_for_dedup(acc) else {
                continue;
            };
            let short = preset.short_name;
            let intentional_codex_host_share = pid == "codex"
                && (info.codex_auth_profile.as_deref() == Some(CODEX_AUTH_BIND_HOST)
                    || (info.codex_auth_profile.is_some()
                        && info.codex_auth_profile.as_deref().map(str::to_ascii_lowercase)
                            == cfg
                                .host_codex_auth_profile
                                .as_deref()
                                .map(str::to_ascii_lowercase)));
            if let Some(h_acc) = host_accounts.get(pid) {
                if agents::normalize_account_identity_for_dedup(h_acc).as_deref()
                    == Some(acc_norm.as_str())
                {
                    if intentional_codex_host_share {
                        warns.push(format!(
                            "{short} 与宿主机共用同一 Codex 认证（并发刷新 OAuth Token 可能互踢，建议多开改用独立档案）"
                        ));
                    } else if pid == "antigravity" {
                        warns.push("AG 与宿主机账号重复，请核对绑定的 Chrome Profile。若为误绑定，请同步配置后在「更多」中选择「重置 AG 登录态」".into());
                        continue;
                    } else {
                        warns.push(format!("{short} 与宿主机账号重复 / 未独立登录"));
                        continue;
                    }
                }
            }
            if pair_counts
                .get(&(pid.to_string(), acc_norm))
                .copied()
                .unwrap_or(0)
                > 1
            {
                if pid == "codex" && info.codex_auth_profile.is_some() {
                    warns.push(format!(
                        "{short} 与其他沙箱共用同一认证档案（并发刷新 OAuth Token 可能互踢）"
                    ));
                } else if pid == "codex" {
                    warns.push(format!(
                        "{short} 与其他沙箱账号重复（并发刷新 OAuth Token 可能互踢）"
                    ));
                } else {
                    warns.push(format!("{short} 与其他沙箱账号重复"));
                }
            }
        }
        if let Some(ag_email) = info.preset_accounts.get("antigravity") {
            if let Some(ref prof_dir) = info.chrome_profile {
                if let Some(prof_email) = profile_email_map.get(&prof_dir.trim().to_ascii_lowercase())
                {
                    if !ag_email.eq_ignore_ascii_case(prof_email) {
                        warns.push(format!(
                            "AG 账号 ({ag_email}) 与绑定 Chrome Profile 邮箱 ({prof_email}) 不一致"
                        ));
                    }
                }
            }
        }
        if !warns.is_empty() {
            info.account_warning = Some(warns.join("；"));
        }
    }

    SandboxSnapshot {
        ini_read_error: None,
        host_accounts,
        managed,
        unmanaged_names,
    }
}

fn split_grouping_tokens(rest: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                let tok = rest[start..idx].trim();
                if !tok.is_empty() {
                    tokens.push(tok);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = rest[start..].trim();
    if !tail.is_empty() {
        tokens.push(tail);
    }
    tokens
}

fn split_grouping_line(rest: &str) -> (Option<&str>, &str) {
    match rest.split_once(':') {
        Some((grp, mem)) if !grp.contains('(') && !grp.contains(',') => (Some(grp.trim()), mem),
        _ => (None, rest),
    }
}

fn format_grouping_prefix(group_prefix: Option<&str>) -> String {
    match group_prefix {
        Some(g) => format!("{g}:"),
        None => String::new(),
    }
}

fn ensure_box_in_grouping(lines: &mut Vec<String>, old_name: Option<&str>, new_name: &str) {
    let mut user_sections: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let t = lines[i].trim();
        if t.starts_with('[') && t.ends_with(']') && t.len() >= 3 {
            let sec_name = &t[1..t.len() - 1];
            if sec_name.to_ascii_lowercase().starts_with("usersettings_") {
                let mut end = lines.len();
                for (j, l) in lines.iter().enumerate().skip(i + 1) {
                    let jt = l.trim();
                    if jt.starts_with('[') && jt.ends_with(']') && jt.len() >= 3 {
                        end = j;
                        break;
                    }
                }
                user_sections.push((i + 1, end));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    if user_sections.is_empty() && !lines.is_empty() {
        user_sections.push((0, lines.len()));
    }

    for (sec_start, sec_end) in user_sections.into_iter().rev() {
        let mut found_or_replaced = false;
        let mut first_root_idx: Option<usize> = None;
        let mut last_grouping_idx: Option<usize> = None;

        for (idx, line_ref) in lines.iter_mut().enumerate().take(sec_end).skip(sec_start) {
            let trimmed = line_ref.trim().to_string();
            let Some(rest) = strip_prefix_ascii_ci(&trimmed, "BoxGrouping=") else {
                continue;
            };
            last_grouping_idx = Some(idx);
            let (group_prefix, members_str) = split_grouping_line(rest);
            let prefix = format_grouping_prefix(group_prefix);
            if (group_prefix.is_none() || group_prefix == Some("")) && first_root_idx.is_none() {
                first_root_idx = Some(idx);
            }

            let mut parts: Vec<String> = Vec::new();
            for tok in split_grouping_tokens(members_str) {
                if tok.starts_with('(') && tok.ends_with(')') {
                    let inner = &tok[1..tok.len() - 1];
                    if let Some((grp_name, grp_items)) = inner.split_once(':') {
                        let mut sub_parts = Vec::new();
                        for item in grp_items.split(',') {
                            let item = item.trim();
                            if item.is_empty() {
                                continue;
                            }
                            if let Some(old) = old_name {
                                if item.eq_ignore_ascii_case(old) {
                                    if !sub_parts
                                        .iter()
                                        .any(|s: &String| s.eq_ignore_ascii_case(new_name))
                                    {
                                        sub_parts.push(new_name.to_string());
                                    }
                                    found_or_replaced = true;
                                    continue;
                                }
                            }
                            if item.eq_ignore_ascii_case(new_name) {
                                found_or_replaced = true;
                            }
                            if !sub_parts
                                .iter()
                                .any(|s: &String| s.eq_ignore_ascii_case(item))
                            {
                                sub_parts.push(item.to_string());
                            }
                        }
                        if !sub_parts.is_empty() {
                            parts.push(format!("({grp_name}:{})", sub_parts.join(",")));
                        }
                        continue;
                    }
                }
                if let Some(old) = old_name {
                    if tok.eq_ignore_ascii_case(old) {
                        if !parts
                            .iter()
                            .any(|s: &String| s.eq_ignore_ascii_case(new_name))
                        {
                            parts.push(new_name.to_string());
                        }
                        found_or_replaced = true;
                        continue;
                    }
                }
                if tok.eq_ignore_ascii_case(new_name) {
                    found_or_replaced = true;
                }
                if !parts
                    .iter()
                    .any(|s: &String| s.eq_ignore_ascii_case(tok))
                {
                    parts.push(tok.to_string());
                }
            }
            *line_ref = format!("BoxGrouping={prefix}{}", parts.join(","));
        }

        if !found_or_replaced {
            if let Some(r_idx) = first_root_idx {
                if lines[r_idx].ends_with(':') || lines[r_idx].ends_with('=') {
                    lines[r_idx].push_str(new_name);
                } else {
                    lines[r_idx].push_str(&format!(",{new_name}"));
                }
            } else if let Some(last_idx) = last_grouping_idx {
                lines.insert(last_idx + 1, format!("BoxGrouping=:{new_name}"));
            }
        }
    }
}

fn remove_box_from_grouping(lines: &mut [String], target: &str) {
    for line in lines.iter_mut() {
        let trimmed = line.trim();
        if let Some(rest) = strip_prefix_ascii_ci(trimmed, "BoxGrouping=") {
            let (group_prefix, members_str) = split_grouping_line(rest);
            let prefix = format_grouping_prefix(group_prefix);
            let mut parts: Vec<String> = Vec::new();
            for tok in split_grouping_tokens(members_str) {
                if tok.starts_with('(') && tok.ends_with(')') {
                    let inner = &tok[1..tok.len() - 1];
                    if let Some((grp_name, grp_items)) = inner.split_once(':') {
                        let kept: Vec<&str> = grp_items
                            .split(',')
                            .map(str::trim)
                            .filter(|item| !item.is_empty() && !item.eq_ignore_ascii_case(target))
                            .collect();
                        if !kept.is_empty() {
                            parts.push(format!("({grp_name}:{})", kept.join(",")));
                        }
                        continue;
                    }
                }
                if !tok.eq_ignore_ascii_case(target) {
                    parts.push(tok.to_string());
                }
            }
            *line = format!("BoxGrouping={prefix}{}", parts.join(","));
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
    failures: &mut Vec<BackfillFailure>,
) {
    let mut stack = vec![q_path.to_path_buf()];
    while let Some(curr) = stack.pop() {
        let rel_display = curr
            .strip_prefix(quarantine_root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| curr.to_string_lossy().into_owned());
        let meta = match fs::symlink_metadata(&curr) {
            Ok(m) => m,
            Err(e) => {
                failures.push(BackfillFailure {
                    box_name: box_name.to_string(),
                    rel_path: rel_display,
                    error: format!("读取隔离区元数据失败: {e}"),
                    quarantine_root: quarantine_root.to_path_buf(),
                });
                continue;
            }
        };
        if is_reparse_point_or_symlink(&meta) {
            continue;
        }
        if meta.is_dir() {
            match fs::read_dir(&curr) {
                Ok(entries) => {
                    for entry_res in entries {
                        match entry_res {
                            Ok(entry) => stack.push(entry.path()),
                            Err(e) => failures.push(BackfillFailure {
                                box_name: box_name.to_string(),
                                rel_path: rel_display.clone(),
                                error: format!("枚举隔离区目录项失败: {e}"),
                                quarantine_root: quarantine_root.to_path_buf(),
                            }),
                        }
                    }
                }
                Err(e) => {
                    failures.push(BackfillFailure {
                        box_name: box_name.to_string(),
                        rel_path: rel_display,
                        error: format!("读取隔离区目录失败: {e}"),
                        quarantine_root: quarantine_root.to_path_buf(),
                    });
                }
            }
        } else if meta.is_file() {
            if is_transient_runtime_file(&curr) {
                continue;
            }
            let Ok(rel) = curr.strip_prefix(quarantine_root) else {
                continue;
            };
            let host_dst = host_root.join(rel);
            match path_has_reparse_point_between(host_root, &host_dst) {
                Ok(true) => {
                    failures.push(BackfillFailure {
                        box_name: box_name.to_string(),
                        rel_path: rel.to_string_lossy().into_owned(),
                        error: "安全拦截：宿主机目标路径含符号链接/重解析点，已跳过回补"
                            .to_string(),
                        quarantine_root: quarantine_root.to_path_buf(),
                    });
                    continue;
                }
                Err(e) => {
                    failures.push(BackfillFailure {
                        box_name: box_name.to_string(),
                        rel_path: rel.to_string_lossy().into_owned(),
                        error: e,
                        quarantine_root: quarantine_root.to_path_buf(),
                    });
                    continue;
                }
                Ok(false) => {}
            }

            if host_dst.symlink_metadata().is_ok() {
                conflicts.push(QuarantineConflict {
                    box_name: box_name.to_string(),
                    rel_path: rel.to_string_lossy().into_owned(),
                    quarantine_root: quarantine_root.to_path_buf(),
                });
            } else {
                if let Some(parent) = host_dst.parent() {
                    if let Err(e) = fs::create_dir_all(parent) {
                        failures.push(BackfillFailure {
                            box_name: box_name.to_string(),
                            rel_path: rel.to_string_lossy().into_owned(),
                            error: format!("创建宿主机目录失败: {e}"),
                            quarantine_root: quarantine_root.to_path_buf(),
                        });
                        continue;
                    }
                    if matches!(path_has_reparse_point_between(host_root, parent), Ok(true)) {
                        failures.push(BackfillFailure {
                            box_name: box_name.to_string(),
                            rel_path: rel.to_string_lossy().into_owned(),
                            error: "安全拦截：创建目录后检测到重解析点，已跳过回补".to_string(),
                            quarantine_root: quarantine_root.to_path_buf(),
                        });
                        continue;
                    }
                }
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&host_dst)
                {
                    Ok(mut dst_file) => match fs::File::open(&curr) {
                        Ok(mut src_file) => match io::copy(&mut src_file, &mut dst_file) {
                            Ok(_) => {
                                *rescued_files += 1;
                            }
                            Err(e) => {
                                drop(dst_file);
                                let _ = fs::remove_file(&host_dst);
                                failures.push(BackfillFailure {
                                    box_name: box_name.to_string(),
                                    rel_path: rel.to_string_lossy().into_owned(),
                                    error: format!("复制文件到宿主机失败: {e}"),
                                    quarantine_root: quarantine_root.to_path_buf(),
                                });
                            }
                        },
                        Err(e) => {
                            drop(dst_file);
                            let _ = fs::remove_file(&host_dst);
                            failures.push(BackfillFailure {
                                box_name: box_name.to_string(),
                                rel_path: rel.to_string_lossy().into_owned(),
                                error: format!("打开隔离区源文件失败: {e}"),
                                quarantine_root: quarantine_root.to_path_buf(),
                            });
                        }
                    },
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        conflicts.push(QuarantineConflict {
                            box_name: box_name.to_string(),
                            rel_path: rel.to_string_lossy().into_owned(),
                            quarantine_root: quarantine_root.to_path_buf(),
                        });
                    }
                    Err(e) => {
                        failures.push(BackfillFailure {
                            box_name: box_name.to_string(),
                            rel_path: rel.to_string_lossy().into_owned(),
                            error: format!("创建宿主机目标文件失败: {e}"),
                            quarantine_root: quarantine_root.to_path_buf(),
                        });
                    }
                }
            }
        }
    }
}

fn quarantine_and_rescue_shadows_with_ops(
    cfg: &AppConfig,
    lines: &[String],
    managed_names: &[String],
    terminate_if_needed: bool,
    ops: &dyn BoxRuntimeOps,
) -> (Vec<String>, usize, Vec<QuarantineConflict>, Vec<BackfillFailure>) {
    let shadow_all = shadow_check_rel_paths_for_cfg(cfg);
    let mut locked_boxes: Vec<String> = Vec::new();
    let mut rescued_files = 0usize;
    let mut conflicts: Vec<QuarantineConflict> = Vec::new();
    let mut failures: Vec<BackfillFailure> = Vec::new();
    let host_root = Path::new(&cfg.user_home);

    for box_name in managed_names {
        let box_data_dir = resolve_box_data_dir(cfg, lines, box_name);
        let box_user = box_data_dir.join(r"user\current");
        if !box_user.exists() {
            continue;
        }
        let has_any_shadow = shadow_all
            .iter()
            .any(|rel| box_user.join(rel).symlink_metadata().is_ok());
        if !has_any_shadow {
            continue;
        }

        match ops.probe_pids(cfg, box_name) {
            BoxPidProbe::Stopped => {}
            BoxPidProbe::Running { .. } => {
                if terminate_if_needed {
                    if stop_box_and_wait_with_ops(cfg, box_name, 3500, ops)
                        != StopBoxOutcome::Stopped
                    {
                        locked_boxes.push(box_name.clone());
                        continue;
                    }
                } else {
                    locked_boxes.push(box_name.clone());
                    continue;
                }
            }
            BoxPidProbe::Unknown(_) => {
                locked_boxes.push(format!("{box_name}(状态未知)"));
                continue;
            }
        }

        if matches!(
            path_has_reparse_point_between(&box_data_dir, &box_user),
            Ok(true) | Err(_)
        ) {
            failures.push(BackfillFailure {
                box_name: box_name.clone(),
                rel_path: r"user\current".to_string(),
                error: "安全拦截：沙盒 user\\current 路径含重解析点，已跳过影子迁移".to_string(),
                quarantine_root: box_data_dir.join("_agbm_quarantine"),
            });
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
            match path_has_reparse_point_between(&box_user, &sb_path) {
                Ok(true) => {
                    failures.push(BackfillFailure {
                        box_name: box_name.clone(),
                        rel_path: (*rel).to_string(),
                        error: "安全拦截：沙盒影子路径或其祖先目录含符号链接/Junction，已拒绝迁移"
                            .to_string(),
                        quarantine_root: q_root.clone(),
                    });
                    continue;
                }
                Err(e) => {
                    failures.push(BackfillFailure {
                        box_name: box_name.clone(),
                        rel_path: (*rel).to_string(),
                        error: e,
                        quarantine_root: q_root.clone(),
                    });
                    continue;
                }
                Ok(false) => {}
            }
            if sb_path.symlink_metadata().is_err() {
                continue;
            }
            let q_dst = q_root.join(rel);
            if let Some(parent) = q_dst.parent() {
                if let Err(e) = fs::create_dir_all(parent) {
                    failures.push(BackfillFailure {
                        box_name: box_name.clone(),
                        rel_path: (*rel).to_string(),
                        error: format!("创建隔离区目录失败: {e}"),
                        quarantine_root: q_root.clone(),
                    });
                    continue;
                }
                if matches!(
                    path_has_reparse_point_between(&box_data_dir, parent),
                    Ok(true) | Err(_)
                ) {
                    failures.push(BackfillFailure {
                        box_name: box_name.clone(),
                        rel_path: (*rel).to_string(),
                        error: "安全拦截：隔离区目标祖先目录含重解析点，已拒绝迁移".to_string(),
                        quarantine_root: q_root.clone(),
                    });
                    continue;
                }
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
                    &mut failures,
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

    (locked_boxes, rescued_files, conflicts, failures)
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
            .any(|l| strip_prefix_ascii_ci(l.trim(), "SbieCtrl_HideMessage=2205").is_some());
        let has_2189 = lines[u_start + 1..u_end]
            .iter()
            .any(|l| strip_prefix_ascii_ci(l.trim(), "SbieCtrl_HideMessage=2189").is_some());
        if !has_2205 {
            lines.insert(u_start + 1, "SbieCtrl_HideMessage=2205".to_string());
        }
        if !has_2189 {
            lines.insert(u_start + 1, "SbieCtrl_HideMessage=2189".to_string());
        }
    }

    let req_open = required_open_paths(cfg);
    let req_open_pipe = required_open_pipe_paths();
    let req_policy = required_full_host_policy_rules();
    let req_write = required_write_paths(cfg);
    let req_read = required_read_paths(cfg);
    let req_normal = required_normal_paths(cfg);
    let req_closed = required_closed_paths_with_ini(cfg, Some(lines));
    let req_linger = required_linger_processes(cfg);
    let conflict_keys = conflicting_rule_keys(&req_open, &req_write, &req_read, &req_normal);
    let stale_keys = stale_managed_rule_keys_with_ini(
        cfg,
        &req_open,
        &req_open_pipe,
        req_policy,
        &req_write,
        &req_read,
        &req_normal,
        &req_closed,
        &req_linger,
    );

    let mut req_entries: Vec<String> = CORE_REQUIRED_BOX_RULES
        .iter()
        .chain(req_policy.iter())
        .map(|s| (*s).to_string())
        .collect();
    for p in &req_open {
        req_entries.push(format!("OpenFilePath={p}"));
    }
    for p in &req_open_pipe {
        req_entries.push(format!("OpenPipePath={p}"));
    }
    for p in &req_write {
        req_entries.push(format!("WriteFilePath={p}"));
    }
    for p in &req_read {
        req_entries.push(format!("ReadFilePath={p}"));
    }
    for p in &req_normal {
        req_entries.push(format!("NormalFilePath={p}"));
    }
    for p in &req_closed {
        req_entries.push(format!("ClosedFilePath={p}"));
    }
    req_entries.push("BreakoutProcess=chrome.exe".to_string());
    for lp in &req_linger {
        req_entries.push(format!("LingerProcess={lp}"));
    }

    let bad_keys: HashSet<&str> = DISALLOWED_BOX_RULE_KEYS.iter().copied().collect();

    for box_name in managed_names {
        let Some((start_idx, mut end_idx)) = find_section_bounds(lines, box_name) else {
            continue;
        };

        let mut seen_in_box: HashSet<String> = HashSet::new();
        let mut i = end_idx;
        while i > start_idx + 1 {
            i -= 1;
            let mut raw = lines[i].trim().to_string();

            if let Some(rest) = strip_prefix_ascii_ci(&raw, "BorderColor=") {
                if let (Some(hex), Some(tail)) = (rest.get(..7), rest.get(7..)) {
                    if rest.len() > 11 && is_valid_hex_color(hex) && tail.to_ascii_lowercase().starts_with(",ttl,") {
                        let fixed = format!("BorderColor={hex},ttl");
                        lines[i] = fixed.clone();
                        raw = fixed;
                    }
                }
            } else if let Some(rest) = strip_prefix_ascii_ci(&raw, "OpenFilePath=") {
                let trimmed_rest = rest.trim();
                let fixed_path = normalize_windows_dir_path(trimmed_rest);
                if fixed_path != trimmed_rest {
                    let fixed = format!("OpenFilePath={fixed_path}");
                    lines[i] = fixed.clone();
                    raw = fixed;
                }
            } else if let Some(rest) = strip_prefix_ascii_ci(&raw, "OpenPipePath=") {
                let trimmed_rest = rest.trim();
                let fixed_path = normalize_windows_dir_path(trimmed_rest);
                if fixed_path != trimmed_rest {
                    let fixed = format!("OpenPipePath={fixed_path}");
                    lines[i] = fixed.clone();
                    raw = fixed;
                }
            }

            let nk = normalize_rule_key(&raw);
            let should_remove = bad_keys.contains(nk.as_str())
                || is_truthy_open_credentials_line(&raw)
                || is_conflicting_full_host_policy_line(&raw)
                || stale_keys.contains(&nk)
                || conflict_keys.contains(&nk)
                || (!raw.is_empty() && seen_in_box.contains(&nk));
            if should_remove {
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

pub(crate) fn sync_all_sandboxes_with_ops(
    cfg: &mut AppConfig,
    cfg_path: &Path,
    new_box_name: Option<&str>,
    new_box_color: &str,
    terminate_if_needed: bool,
    ops: &dyn BoxRuntimeOps,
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
            if find_section_bounds(&lines, new_name).is_some() {
                return Err(format!(
                    "沙盒 [{new_name}] 已存在于 Sandboxie.ini 中，不能重复新建；若需托管该沙盒，请在「编辑 / 新建与托管名单」点击「+ 纳入管理」。"
                ));
            }
        }
    }

    let backup_path = backup_ini_timestamped(&ini_path)?;

    if let Some(new_name) = new_box_name {
        let new_name = new_name.trim();
        if !new_name.is_empty() {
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
                "BlockNetworkFiles=n".to_string(),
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
            cfg.add_managed_box(new_name);
        }
    }

    let managed_names: Vec<String> = collect_all_non_system_sections(&lines)
        .into_iter()
        .filter(|sec| !is_internal_codex_login_box(sec) && cfg.is_box_managed(sec))
        .collect();

    apply_sync_rules_in_memory(&mut lines, cfg, &managed_names);

    let mut owner_to_write: Option<CodexLoginBoxOwner> = None;
    let mut remove_owner_after_write = false;
    if cfg.is_agent_enabled("codex") {
        let cur_status = inspect_temp_codex_login_box(cfg, Some(&lines));
        if !matches!(cur_status, TempCodexLoginBoxStatus::OwnershipConflict(_)) {
            if let Ok((spec_lines, owner)) = build_temp_codex_login_section_and_owner(cfg, &lines) {
                replace_temp_codex_login_section_in_lines(&mut lines, &spec_lines);
                owner_to_write = Some(owner);
            }
        }
    } else if is_owned_codex_login_box(cfg, &lines)
        && matches!(load_pending_login(cfg), Ok(None))
    {
        if let Ok((_, box_root)) = resolve_expected_temp_login_box_root(cfg, &lines) {
            if clear_temp_codex_login_box_with_ops(cfg, Some(&lines), &box_root, ops).is_ok() {
                remove_all_sections_by_name(&mut lines, CODEX_LOGIN_BOX);
                remove_box_from_grouping(&mut lines, CODEX_LOGIN_BOX);
                remove_owner_after_write = true;
            }
        }
    }

    write_ini_lines_atomic(&ini_path, &lines)?;
    if let Some(ref owner) = owner_to_write {
        let _ = write_codex_login_owner_record(cfg, owner);
    } else if remove_owner_after_write {
        let _ = fs::remove_file(cfg.codex_login_owner_path());
    }

    if !cfg.removed_project_dirs.is_empty()
        || !cfg.removed_conflict_dll_dirs.is_empty()
        || !cfg.managed_install_dir_history.is_empty()
        || new_box_name.is_some()
    {
        cfg.removed_project_dirs.clear();
        cfg.removed_conflict_dll_dirs.clear();
        cfg.managed_install_dir_history.clear();
        if cfg.load_error.is_none() {
            if let Err(e) = cfg.save(cfg_path) {
                let _ = ops.reload(cfg);
                return Err(format!(
                    "Sandboxie.ini 已更新（备份：{}），但保存 config.json 失败：{e}。请检查磁盘权限并重试。",
                    backup_path.display()
                ));
            }
        }
    }

    let (locked_boxes, rescued_files, quarantined_conflicts, backfill_failures) =
        quarantine_and_rescue_shadows_with_ops(cfg, &lines, &managed_names, terminate_if_needed, ops);

    let reload_error = ops.reload(cfg).err();

    Ok(SyncResult {
        box_count: managed_names.len(),
        backup_path: Some(backup_path),
        locked_boxes,
        rescued_files,
        quarantined_conflicts,
        backfill_failures,
        reload_error,
    })
}

pub fn sync_all_sandboxes(
    cfg: &mut AppConfig,
    cfg_path: &Path,
    new_box_name: Option<&str>,
    new_box_color: &str,
    terminate_if_needed: bool,
) -> Result<SyncResult, String> {
    sync_all_sandboxes_with_ops(
        cfg,
        cfg_path,
        new_box_name,
        new_box_color,
        terminate_if_needed,
        &RealStartExeOps,
    )
}

pub(crate) fn update_existing_sandbox_with_ops(
    cfg: &mut AppConfig,
    cfg_path: &Path,
    target_box: &str,
    renamed_box: &str,
    new_color: &str,
    ops: &dyn BoxRuntimeOps,
) -> Result<SyncResult, String> {
    let ini_path = cfg.ini_path();
    if !ini_path.exists() {
        return Err(format!("找不到 Sandboxie.ini: {}", ini_path.display()));
    }

    let mut lines = read_ini_lines_auto(&ini_path)?;
    ensure_managed_boxes_migrated(cfg, cfg_path, &lines);

    if is_internal_codex_login_box(target_box) {
        return Err("内部临时登录沙盒由 AgentBox 自动维护，不能通过常规管理入口编辑或重命名。".to_string());
    }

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

    if is_valid_hex_color(new_color) {
        let mut updated = false;
        for line in &mut lines[start_idx + 1..end_idx] {
            if strip_prefix_ascii_ci(line.trim(), "BorderColor=").is_some() {
                *line = format!("BorderColor={new_color},ttl");
                updated = true;
                break;
            }
        }
        if !updated {
            lines.insert(start_idx + 1, format!("BorderColor={new_color},ttl"));
        }
    }

    if do_rename {
        lines[start_idx] = format!("[{renamed}]");
        ensure_box_in_grouping(&mut lines, Some(target_box), renamed);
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
        match stop_box_and_wait_with_ops(cfg, target_box, 3500, ops) {
            StopBoxOutcome::Stopped => {}
            StopBoxOutcome::StillRunning => {
                return Err(format!(
                    "沙箱 [{target_box}] 仍有进程在运行，无法安全重命名。请先关闭该沙箱进程后重试。"
                ));
            }
            StopBoxOutcome::ProbeFailed(err) => {
                return Err(format!(
                    "无法确认沙箱 [{target_box}] 是否已停止（{err}），已中止重命名以防损坏数据。"
                ));
            }
        }
        retry_fs_op(|| fs::rename(&old_dir, &new_dir), 3, 200)
            .map_err(|e| format!("重命名沙箱目录失败 (请确认该沙箱进程已完全退出): {e}"))?;
        dir_was_renamed = true;
    }

    if let Err(write_err) = write_ini_lines_atomic(&ini_path, &lines) {
        if dir_was_renamed {
            if let Err(rb_err) = fs::rename(&new_dir, &old_dir) {
                return Err(format!(
                    "写入 Sandboxie.ini 失败 ({write_err})，且回滚沙盒目录 {} -> {} 也失败 ({rb_err})！原始 INI 备份位于 {}，请手动核查。",
                    new_dir.display(),
                    old_dir.display(),
                    backup_path.display()
                ));
            }
        }
        return Err(write_err);
    }

    *cfg = cfg_updated;
    cfg.removed_project_dirs.clear();
    cfg.removed_conflict_dll_dirs.clear();
    cfg.managed_install_dir_history.clear();
    if cfg.load_error.is_none() {
        if let Err(e) = cfg.save(cfg_path) {
            let _ = ops.reload(cfg);
            return Err(format!(
                "Sandboxie.ini 与目录已更新（INI 备份：{}），但保存 config.json 失败：{e}。",
                backup_path.display()
            ));
        }
    }

    let (locked_boxes, rescued_files, quarantined_conflicts, backfill_failures) =
        quarantine_and_rescue_shadows_with_ops(cfg, &lines, &managed_names, false, ops);

    let reload_error = ops.reload(cfg).err();

    Ok(SyncResult {
        box_count: managed_names.len(),
        backup_path: Some(backup_path),
        locked_boxes,
        rescued_files,
        quarantined_conflicts,
        backfill_failures,
        reload_error,
    })
}

pub fn update_existing_sandbox(
    cfg: &mut AppConfig,
    cfg_path: &Path,
    target_box: &str,
    renamed_box: &str,
    new_color: &str,
) -> Result<SyncResult, String> {
    update_existing_sandbox_with_ops(
        cfg,
        cfg_path,
        target_box,
        renamed_box,
        new_color,
        &RealStartExeOps,
    )
}

fn retry_fs_op<F>(mut op: F, attempts: usize, delay_ms: u64) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
{
    let tries = attempts.max(1);
    for idx in 0..tries {
        match op() {
            Ok(()) => return Ok(()),
            Err(_) if idx + 1 < tries => thread::sleep(Duration::from_millis(delay_ms)),
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn canonical_or_norm_lower(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    norm_cmp_path_str(&resolved.to_string_lossy())
}

pub fn is_safe_box_data_dir_to_delete(data_dir: &Path, target_box: &str, cfg: &AppConfig) -> bool {
    if data_dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    if path_has_any_reparse_point_from_root(data_dir) {
        return false;
    }
    let norm = canonical_or_norm_lower(data_dir);
    if norm.len() <= 3 || data_dir.file_name().is_none() {
        return false;
    }

    let sb_root_norm = if cfg.sandbox_root_dir.trim().is_empty() {
        String::new()
    } else {
        canonical_or_norm_lower(Path::new(&cfg.sandbox_root_dir))
    };

    if !sb_root_norm.is_empty() && is_same_or_ancestor_norm(&norm, &sb_root_norm) {
        return false;
    }

    let mut strict_protected: Vec<String> = Vec::new();
    for p in [&cfg.user_home, &cfg.sandboxie_dir] {
        if !p.trim().is_empty() {
            strict_protected.push(canonical_or_norm_lower(Path::new(p)));
        }
    }
    if let Ok(win_dir) = std::env::var("SystemRoot") {
        if !win_dir.trim().is_empty() {
            strict_protected.push(canonical_or_norm_lower(Path::new(&win_dir)));
        }
    }

    for prot in &strict_protected {
        if is_same_or_ancestor_norm(&norm, prot) || is_same_or_ancestor_norm(prot, &norm) {
            return false;
        }
    }

    let norm_tail = norm.get(2..).unwrap_or("");
    if norm_tail == r"\windows"
        || norm_tail.starts_with(r"\windows\")
        || norm_tail == r"\users"
        || norm_tail == r"\program files"
        || norm_tail == r"\program files (x86)"
    {
        return false;
    }

    let is_under_sb_root = !sb_root_norm.is_empty()
        && norm != sb_root_norm
        && is_same_or_ancestor_norm(&sb_root_norm, &norm);

    if (norm_tail.starts_with(r"\program files\")
        || norm_tail.starts_with(r"\program files (x86)\"))
        && !is_under_sb_root
    {
        return false;
    }

    let name_matches = data_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case(target_box.trim()))
        .unwrap_or(false);
    let has_sandbox_artifacts =
        data_dir.join("RegHive").is_file() || data_dir.join(r"user\current").is_dir();

    name_matches && (is_under_sb_root || has_sandbox_artifacts)
}

pub(crate) fn remove_existing_sandbox_with_ops(
    cfg: &mut AppConfig,
    cfg_path: &Path,
    target_box: &str,
    also_delete_files: bool,
    ops: &dyn BoxRuntimeOps,
) -> Result<Option<String>, String> {
    let target_box = target_box.trim();
    if is_internal_codex_login_box(target_box) {
        return Err("内部临时登录沙盒由 AgentBox 自动维护，不能通过常规管理入口删除。".to_string());
    }
    validate_box_name_for_manage(target_box)?;

    let ini_path = cfg.ini_path();
    if !ini_path.exists() {
        return Err(format!("找不到 Sandboxie.ini: {}", ini_path.display()));
    }

    let mut lines = read_ini_lines_auto(&ini_path)?;
    ensure_managed_boxes_migrated(cfg, cfg_path, &lines);
    let (start_idx, end_idx) = find_section_bounds(&lines, target_box)
        .ok_or_else(|| format!("未找到沙箱 [{target_box}]，已取消删除。"))?;
    let data_dir = resolve_box_data_dir(cfg, &lines, target_box);

    if also_delete_files
        && data_dir.exists()
        && !is_safe_box_data_dir_to_delete(&data_dir, target_box, cfg)
    {
        return Err(format!(
            "安全拦截：待删除目录 [{}] 疑似非独立沙盒目录或含重解析点，已拒绝清空文件。",
            data_dir.display()
        ));
    }

    if also_delete_files {
        match stop_box_and_wait_with_ops(cfg, target_box, 3500, ops) {
            StopBoxOutcome::Stopped => {}
            StopBoxOutcome::StillRunning => {
                return Err(format!(
                    "沙箱 [{target_box}] 仍有进程在运行，无法删除并清空数据，请先关闭该沙箱进程。"
                ));
            }
            StopBoxOutcome::ProbeFailed(err) => {
                return Err(format!(
                    "无法确认沙箱 [{target_box}] 是否已停止（{err}），已中止删除以防数据损坏。"
                ));
            }
        }
    } else {
        match ops.probe_pids(cfg, target_box) {
            BoxPidProbe::Stopped => {}
            BoxPidProbe::Running { total_pids, .. } => {
                return Err(format!(
                    "沙箱 [{target_box}] 当前仍有 {total_pids} 个进程在运行。「仅删配置」不会强行终止运行中的程序，请先手动关闭该沙盒进程后再删除配置。"
                ));
            }
            BoxPidProbe::Unknown(err) => {
                return Err(format!(
                    "无法确认沙箱 [{target_box}] 的运行状态（{err}），已取消删除配置。"
                ));
            }
        }
    }

    let backup_path = backup_ini_timestamped(&ini_path)?;

    lines.drain(start_idx..end_idx);
    remove_box_from_grouping(&mut lines, target_box);

    write_ini_lines_atomic(&ini_path, &lines)?;
    let reload_err = ops.reload(cfg).err();

    cfg.remove_managed_box(target_box);
    if cfg.load_error.is_none() {
        if let Err(e) = cfg.save(cfg_path) {
            return Err(format!(
                "Sandboxie.ini 已删除 [{target_box}]（备份：{}），但保存 config.json 失败：{e}。",
                backup_path.display()
            ));
        }
    }

    if also_delete_files && data_dir.exists() {
        retry_fs_op(|| fs::remove_dir_all(&data_dir), 3, 200).map_err(|e| {
            format!(
                "配置已删除，但数据目录仍有文件被占用未能完全删除 ({}): {e}",
                data_dir.display()
            )
        })?;
    }
    Ok(reload_err)
}

pub fn remove_existing_sandbox(
    cfg: &mut AppConfig,
    cfg_path: &Path,
    target_box: &str,
    also_delete_files: bool,
) -> Result<Option<String>, String> {
    remove_existing_sandbox_with_ops(cfg, cfg_path, target_box, also_delete_files, &RealStartExeOps)
}

pub fn is_valid_chrome_profile_dir(profile: &str) -> bool {
    let p = profile.trim();
    if p.is_empty() || p.len() > 128 || p.starts_with('-') || p.contains("..") {
        return false;
    }
    !p.chars()
        .any(|c| c.is_control() || matches!(c, '"' | '\\' | '/' | '%' | '<' | '>' | '|' | '?' | '*'))
}

pub fn is_valid_progid(progid: &str) -> bool {
    let p = progid.trim();
    !p.is_empty()
        && p.len() <= 128
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

pub fn is_safe_exe_path_str(exe: &str) -> bool {
    let s = exe.trim();
    !s.is_empty() && !s.contains('"') && !s.chars().any(|c| c.is_control())
}

pub fn chrome_profile_target_progids(extra_progids: &[String]) -> Vec<String> {
    let mut progids: Vec<String> = vec![
        "http".to_string(),
        "https".to_string(),
        "ChromeHTML".to_string(),
    ];
    for p in extra_progids {
        let t = p.trim();
        if is_valid_progid(t) && !progids.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            progids.push(t.to_string());
        }
    }
    progids
}

const AGENTBOX_REG_KEY: &str = r"Software\AgentBox";
const SANDBOX_BOUND_CHROME_EXE_VAL: &str = "BoundChromeExe";
const SANDBOX_BOUND_CHROME_PROFILE_VAL: &str = "BoundChromeProfile";

pub fn chrome_profile_command_value(chrome_exe: &str, profile_dir: Option<&str>) -> String {
    match profile_dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(prof) => format!("\"{chrome_exe}\" --profile-directory=\"{prof}\" -- \"%1\""),
        None => format!("\"{chrome_exe}\" -- \"%1\""),
    }
}

/// Command template using AgentBox.exe itself as an in-sandbox URL handler.
/// Critical for Rust `webbrowser-rs` (`codex login`), which calls
/// `AssocQueryStringW(ASSOCSTR_EXECUTABLE)` — stripping `--profile-directory=...`
/// if `chrome.exe` is registered directly. Registering `AgentBox.exe` as `arg0`
/// ensures BOTH `ShellExecuteW` (`ASSOCSTR_COMMAND`) and `webbrowser-rs`
/// (`ASSOCSTR_EXECUTABLE`) invoke `AgentBox.exe "<url>"` inside the sandbox,
/// which then reads that sandbox's own `HKCU\Software\AgentBox\BoundChromeProfile`
/// and spawns `chrome.exe --profile-directory="<profile>" -- "<url>"`.
pub fn sandbox_url_handler_command_value(handler_exe: &str) -> String {
    format!("\"{handler_exe}\" \"%1\"")
}

/// Validates an `http://` or `https://` URL for direct `CreateProcessW` browser launch
/// (`chrome.exe --profile-directory=... -- <url>`). Unlike `is_safe_http_url` (which blocks
/// `cmd.exe` metacharacters like `&` and `%`), OAuth URLs routinely contain `&` query separators
/// and `%XX` percent-encoding (e.g. `redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback`).
pub fn is_safe_browser_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://"))
        || trimmed.len() <= 8
        || trimmed.len() > 16384
    {
        return false;
    }
    !trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\'))
}

pub fn build_bound_chrome_launch_args(
    profile_dir: Option<&str>,
    url: &str,
) -> Result<Vec<String>, String> {
    let clean_url = url.trim();
    if !is_safe_browser_http_url(clean_url) {
        return Err(format!("拒绝打开非 http/https 或含非法字符的 URL: {url}"));
    }
    let mut args = Vec::with_capacity(3);
    if let Some(prof) = profile_dir.map(str::trim).filter(|s| !s.is_empty()) {
        if !is_valid_chrome_profile_dir(prof) {
            return Err(format!("非法 Chrome Profile 目录名: {prof}"));
        }
        args.push(format!("--profile-directory={prof}"));
    }
    args.push("--".to_string());
    args.push(clean_url.to_string());
    Ok(args)
}

pub fn open_url_in_bound_chrome_from_sandbox(url: &str) -> Result<(), String> {
    if !winapi::is_in_sandbox() {
        return Err(
            "安全保护：沙盒 URL 转发仅允许在沙盒内部进程执行。".to_string(),
        );
    }
    let chrome = winapi::read_hkcu_named_str(AGENTBOX_REG_KEY, SANDBOX_BOUND_CHROME_EXE_VAL)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(winapi::detect_chrome_exe)
        .ok_or_else(|| "未找到绑定或本机安装的 Chrome 可执行文件。".to_string())?;
    if !is_safe_exe_path_str(&chrome) || !Path::new(&chrome).is_file() {
        return Err(format!("无效或找不到 Chrome 可执行文件: {chrome}"));
    }
    let profile = winapi::read_hkcu_named_str(AGENTBOX_REG_KEY, SANDBOX_BOUND_CHROME_PROFILE_VAL)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let args = build_bound_chrome_launch_args(profile.as_deref(), url)?;
    Command::new(&chrome)
        .args(&args)
        .spawn()
        .map_err(|e| format!("拉起绑定 Chrome Profile 失败: {e}"))?;
    Ok(())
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
    if !is_safe_exe_path_str(chrome) || !Path::new(chrome).is_file() {
        return Err(format!("无效或找不到 Chrome 可执行文件: {chrome}"));
    }
    let clean_profile = match profile_dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(prof) => {
            if !is_valid_chrome_profile_dir(prof) {
                return Err(format!("非法 Chrome Profile 目录名: {prof}"));
            }
            Some(prof)
        }
        None => None,
    };

    // Persist exact Chrome path & bound Profile inside this sandbox's isolated HKCU\Software\AgentBox
    winapi::set_hkcu_named_str(AGENTBOX_REG_KEY, SANDBOX_BOUND_CHROME_EXE_VAL, chrome)?;
    winapi::set_hkcu_named_str(
        AGENTBOX_REG_KEY,
        SANDBOX_BOUND_CHROME_PROFILE_VAL,
        clean_profile.unwrap_or(""),
    )?;

    // Register AgentBox.exe as the sandbox URL handler so both ShellExecuteW (ASSOCSTR_COMMAND)
    // and Rust webbrowser-rs / codex login (ASSOCSTR_EXECUTABLE) route through this sandbox's
    // bound Chrome Profile without stripping `--profile-directory=...`.
    let handler_exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(|s| s.trim().to_string()))
        .filter(|s| is_safe_exe_path_str(s) && Path::new(s).is_file());
    let cmd_val = match handler_exe {
        Some(ref self_path) => sandbox_url_handler_command_value(self_path),
        None => chrome_profile_command_value(chrome, clean_profile),
    };
    let targets = chrome_profile_target_progids(progids);
    for pid in targets {
        let subkey = format!(r"{pid}\shell\open\command");
        winapi::set_sandbox_classes_default_str(&subkey, &cmd_val)?;
    }
    Ok(())
}

fn wait_for_in_box_worker_code(
    child: &mut std::process::Child,
    box_name: &str,
    task_label: &str,
    timeout_ms: u64,
) -> Result<Option<i32>, String> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status.code().unwrap_or(-1))),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("等待沙箱 [{box_name}] {task_label}超时。"));
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return Err(format!("等待沙箱 [{box_name}] {task_label}状态失败: {e}"));
            }
        }
    }
}

const WINCRED_TOMBSTONE_MARKER_FILE: &str = ".agentbox_wincred_tombstoned";
const UNIFIED_MARKER: &str = ".agentbox_antigravity_unified_tombstoned";
const UNIFIED_SESSION: &str = r".gemini\antigravity-unified-session";
const AG_USER_SCOPE: &str = r"AppData\Roaming\Antigravity\credential-user-scope";
const OPENAI_WINCRED_TOMBSTONE_MARKER_FILE: &str = ".agentbox_openai_wincred_tombstoned";
const OPENAI_AUTH_FILES_TOMBSTONE_MARKER_FILE: &str = ".agentbox_openai_auth_files_tombstoned";

fn write_wincred_marker_file(box_user: &Path, marker_name: &str) {
    let marker = box_user.join(marker_name);
    if matches!(path_has_reparse_point_between(box_user, &marker), Ok(false)) {
        let _ = fs::create_dir_all(box_user);
        if matches!(path_has_reparse_point_between(box_user, &marker), Ok(false)) {
            let _ = fs::write(&marker, b"1");
        }
    }
}

fn remove_wincred_marker_file(box_user: &Path, marker_name: &str) {
    let marker = box_user.join(marker_name);
    if matches!(path_has_reparse_point_between(box_user, &marker), Ok(false)) {
        let _ = fs::remove_file(&marker);
    }
}

fn record_antigravity_isolation(box_user: &Path, scope: AntigravityIsolation) -> Result<(), String> {
    if scope == AntigravityIsolation::Full {
        write_file_atomic_checked(box_user, &box_user.join(WINCRED_TOMBSTONE_MARKER_FILE), b"1")?;
    }
    write_file_atomic_checked(box_user, &box_user.join(UNIFIED_MARKER), b"1")
}

pub(crate) fn antigravity_launch_isolation(
    cfg: &AppConfig,
    box_name: &str,
    target: &str,
    box_user: &Path,
) -> Result<Option<AntigravityIsolation>, String> {
    if !matches!(target, "ag_agent" | "ag_ide" | "agy_cli")
        && !enabled_presets(cfg).iter().any(|p| p.id == "antigravity")
    {
        return Ok(None);
    }
    if let Some(err) = check_antigravity_auth_isolation_error(cfg, box_name) {
        return Err(err);
    }
    if path_has_any_reparse_point_from_root(box_user) {
        return Err("无法安全确认沙盒用户目录，已中止启动。".into());
    }
    let present = |rel: &str| -> Result<bool, String> {
        let path = box_user.join(rel);
        if path_has_reparse_point_between(box_user, &path)? {
            return Err(format!("安全拦截：{rel} 含重解析点。"));
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => Ok(true),
            Ok(_) => Err(format!("登录状态路径不是普通文件：{rel}")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("无法核验 {rel}：{e}")),
        }
    };
    if present(UNIFIED_SESSION)? || present(UNIFIED_MARKER)? {
        return Ok(None);
    }
    // An existing box may have a legacy login even if its display name cannot be parsed.
    let root = box_user.ancestors().nth(2).ok_or("无法定位沙盒根目录")?;
    let windows = std::env::var("SystemRoot").map_err(|_| "无法定位系统目录")?;
    let (drive, dir) = windows.split_once(r":\").ok_or("无法核验系统目录")?;
    let store = root.join("drive").join(drive).join(dir).join("SbiePst.dat");
    if path_has_reparse_point_between(root, &store)? {
        return Err("安全拦截：沙盒凭据存储路径含重解析点。".into());
    }
    // Require an Antigravity/Gemini-specific artifact before treating the box as a legacy
    // Antigravity login (bare SbiePst.dat can be created by unrelated apps like Codex/Claude).
    let legacy = present(WINCRED_TOMBSTONE_MARKER_FILE)?
        || present(AG_USER_SCOPE)?
        || present(r"AppData\Roaming\Antigravity\app_storage.json")?
        || present(r".gemini\google_accounts.json")?
        || present(r".gemini\oauth_creds.json")?
        || present(r".gemini\antigravity\antigravity_state.pbtxt")?;
    Ok(Some(if legacy {
        AntigravityIsolation::UnifiedOnly
    } else {
        AntigravityIsolation::Full
    }))
}

fn write_openai_wincred_tombstone_marker(box_user: &Path) {
    write_wincred_marker_file(box_user, OPENAI_WINCRED_TOMBSTONE_MARKER_FILE);
}

fn write_openai_auth_files_tombstone_marker(box_user: &Path) {
    write_wincred_marker_file(box_user, OPENAI_AUTH_FILES_TOMBSTONE_MARKER_FILE);
}

pub fn resolve_box_data_dir_best_effort(cfg: &AppConfig, box_name: &str) -> PathBuf {
    if let Ok(lines) = read_ini_lines_auto(&cfg.ini_path()) {
        resolve_box_data_dir(cfg, &lines, box_name)
    } else {
        Path::new(&cfg.sandbox_root_dir).join(box_name)
    }
}

pub(crate) fn resolve_box_data_dir_authoritative(
    cfg: &AppConfig,
    box_name: &str,
) -> Result<PathBuf, String> {
    let lines = read_ini_lines_auto(&cfg.ini_path())?;
    Ok(resolve_box_data_dir(cfg, &lines, box_name))
}

pub(crate) fn resolve_box_data_dir_with_lines(
    cfg: &AppConfig,
    lines: &[String],
    box_name: &str,
) -> PathBuf {
    resolve_box_data_dir(cfg, lines, box_name)
}

/// Cleans Antigravity & Gemini CLI account state files strictly inside `<box_data_dir>\user\current`.
/// Checks every ancestor component for NTFS junctions/reparse points and quarantines corrupt JSON instead of deleting it.
pub fn clean_sandbox_antigravity_auth_files(box_user: &Path) -> Result<Vec<String>, String> {
    if path_has_any_reparse_point_from_root(box_user) {
        return Err("安全拦截：无法确认沙盒用户目录或其上级目录安全。".into());
    }
    let checked = |path: &Path| -> Result<(), String> {
        if path_has_reparse_point_between(box_user, path)? {
            return Err(format!("安全拦截：{} 含符号链接/Junction。", path.display()));
        }
        Ok(())
    };
    let mut files = vec![
        box_user.join(AG_USER_SCOPE),
        box_user.join(WINCRED_TOMBSTONE_MARKER_FILE),
        box_user.join(UNIFIED_MARKER),
    ];
    let gemini = box_user.join(".gemini");
    checked(&gemini)?;
    if gemini.try_exists().map_err(|e| e.to_string())? {
        for entry in fs::read_dir(&gemini).map_err(|e| format!("读取 .gemini 失败：{e}"))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if ["antigravity-unified-session", "google_accounts.json", "oauth_creds.json"]
                .iter().any(|prefix| name.starts_with(prefix))
            {
                files.push(entry.path());
            }
        }
    }
    for path in &files {
        checked(path)?;
    }

    let mut notes = Vec::new();
    let storage = box_user.join(r"AppData\Roaming\Antigravity\app_storage.json");
    checked(&storage)?;
    if storage.try_exists().map_err(|e| e.to_string())? {
        let raw = fs::read_to_string(&storage).map_err(|e| format!("读取 app_storage.json 失败：{e}"))?;
        match serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')) {
            Ok(serde_json::Value::Object(mut obj)) => {
                if obj.remove("agy.onboarding.lastLoginUsername").is_some() {
                    let json = serde_json::to_vec_pretty(&obj).map_err(|e| e.to_string())?;
                    write_file_atomic_checked(box_user, &storage, &json)?;
                }
            }
            _ => {
                let ts = winapi::local_timestamp_compact();
                let mut backup = storage.with_file_name(format!("app_storage.json.corrupt-{ts}"));
                let mut seq = 0;
                while backup.try_exists().map_err(|e| e.to_string())? {
                    seq += 1;
                    backup = storage.with_file_name(format!("app_storage.json.corrupt-{ts}-{seq}"));
                }
                fs::rename(&storage, &backup).map_err(|e| format!("隔离损坏的 app_storage.json 失败：{e}"))?;
                notes.push(format!("检测到损坏的 app_storage.json，已安全移出至 {}", backup.display()));
            }
        }
    }

    for path in files {
        checked(&path)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("删除 {} 失败：{e}", path.display())),
        }
    }
    Ok(notes)
}

pub fn reset_box_antigravity_auth_isolation(
    cfg: &AppConfig,
    box_name: &str,
) -> Result<String, String> {
    if !is_valid_box_name(box_name) {
        return Err(format!("非法沙盒名称: {box_name}"));
    }
    if cfg.is_agent_enabled("antigravity") {
        if let Some(err) = check_antigravity_auth_isolation_error(cfg, box_name) {
            return Err(err);
        }
    } else if cfg.is_agent_enabled("gemini_cli") {
        if let Some(err) = check_preset_auth_isolation_error(cfg, box_name, "gemini_cli") {
            return Err(err);
        }
    } else {
        return Err(
            "安全保护：请先启用 Antigravity 或 Gemini CLI 预设并点击右上角「同步配置」后重试。"
                .to_string(),
        );
    }
    let start_exe = cfg.start_exe();
    if !start_exe.is_file() {
        return Err(format!("找不到 Start.exe: {}", start_exe.display()));
    }
    match stop_box_and_wait(cfg, box_name, 3500) {
        StopBoxOutcome::Stopped => {}
        StopBoxOutcome::StillRunning => {
            return Err(format!(
                "沙箱 [{box_name}] 仍有进程在运行，无法安全重置登录态，请先关闭该沙盒进程。"
            ));
        }
        StopBoxOutcome::ProbeFailed(err) => {
            return Err(format!(
                "无法确认沙箱 [{box_name}] 运行状态（{err}），已中止重置登录态。"
            ));
        }
    }

    let lines = read_ini_lines_auto(&cfg.ini_path())?;
    let box_data_dir = resolve_box_data_dir(cfg, &lines, box_name);
    let box_user = box_data_dir.join(r"user\current");
    let mut notes = if box_data_dir.exists() {
        if !is_safe_box_data_dir_to_delete(&box_data_dir, box_name, cfg) {
            return Err(format!(
                "安全拦截：无法核验沙盒 [{box_name}] 的数据目录，已中止重置。"
            ));
        }
        clean_sandbox_antigravity_auth_files(&box_user)?
    } else {
        if path_has_any_reparse_point_from_root(&box_data_dir) {
            return Err(format!(
                "安全拦截：沙盒 [{box_name}] 的数据目录上级路径含重解析点，已中止重置。"
            ));
        }
        Vec::new()
    };

    let chrome = cfg.chrome_exe.trim();
    let apply_chrome = is_safe_exe_path_str(chrome) && Path::new(chrome).is_file();
    let progids = if apply_chrome {
        chrome_profile_target_progids(&winapi::detect_url_progids())
    } else {
        Vec::new()
    };

    let req = PrepareBoxRequest {
        apply_chrome,
        chrome_exe: chrome.to_string(),
        chrome_profile: cfg.get_box_chrome_profile(box_name).map(|s| s.to_string()),
        progids,
        clear_wincred: Some(AntigravityIsolation::Full),
        clear_openai_wincred: false,
        clear_openai_auth_files: false,
        launch_exe: None,
        launch_args: Vec::new(),
        theme_vbs: None,
    };

    let warn_bits = spawn_in_box_prepare(cfg, box_name, &req, 6000)?;
    if (warn_bits & PREPARE_BIT_WINCRED_FAILED) != 0 {
        return Err(format!(
            "沙箱 [{box_name}] 内写入 WinCred 凭据隔断标记失败。"
        ));
    }
    record_antigravity_isolation(&box_user, AntigravityIsolation::Full)?;

    if apply_chrome && (warn_bits & PREPARE_BIT_CHROME_FAILED) != 0 {
        notes.push("重写入 Chrome Profile 失败".to_string());
    }

    let note_suffix = if notes.is_empty() {
        String::new()
    } else {
        format!("（注意：{}）", notes.join("；"))
    };

    Ok(format!(
        "已重置沙盒 [{box_name}] 的 Antigravity / Gemini 本地登录态并写入凭据隔断标记（不影响宿主机及其他沙盒）。下次启动该沙盒时请使用绑定的 Chrome Profile 重新登录。{note_suffix}"
    ))
}

fn safe_remove_sandbox_path(box_user: &Path, target: &Path, label: &str, notes: &mut Vec<String>) {
    match path_has_reparse_point_between(box_user, target) {
        Ok(true) => {
            notes.push(format!(
                "安全拦截：{label} 或其上级目录含符号链接/Junction，已跳过清理"
            ));
        }
        Err(e) => notes.push(e),
        Ok(false) => {
            if let Ok(meta) = fs::symlink_metadata(target) {
                if is_reparse_point_or_symlink(&meta) {
                    notes.push(format!("安全拦截：{label} 为重解析点，已跳过清理"));
                    return;
                }
                if meta.is_file() {
                    if let Err(e) = fs::remove_file(target) {
                        notes.push(format!("删除 {label} 失败: {e}"));
                    }
                } else if meta.is_dir() {
                    if let Err(e) = fs::remove_dir_all(target) {
                        notes.push(format!("清理目录 {label} 失败: {e}"));
                    }
                }
            }
        }
    }
}

fn clean_codex_auth_temp_files(user_root: &Path, notes: &mut Vec<String>) {
    let codex_dir = user_root.join(".codex");
    match path_has_reparse_point_between(user_root, &codex_dir) {
        Ok(true) => {
            notes.push("安全拦截：.codex 或其上级目录含符号链接/Junction，已跳过 .auth-* 清理".to_string());
            return;
        }
        Err(e) => {
            notes.push(e);
            return;
        }
        Ok(false) => {}
    }
    let entries = match fs::read_dir(&codex_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => {
            notes.push(format!("枚举 .codex 目录失败: {e}"));
            return;
        }
    };
    for entry_res in entries {
        let entry = match entry_res {
            Ok(e) => e,
            Err(e) => {
                notes.push(format!("读取 .codex 目录项失败: {e}"));
                continue;
            }
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.to_ascii_lowercase().starts_with(".auth-") {
            continue;
        }
        let target = entry.path();
        let label = format!(r".codex\{name}");
        match fs::symlink_metadata(&target) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                notes.push(format!("读取 {label} 元数据失败: {e}"));
                continue;
            }
            Ok(meta) => {
                if is_reparse_point_or_symlink(&meta) {
                    notes.push(format!("安全拦截：{label} 为重解析点，已跳过清理"));
                    continue;
                }
                if meta.is_file() {
                    if let Err(e) = fs::remove_file(&target)
                        && e.kind() != io::ErrorKind::NotFound
                    {
                        notes.push(format!("删除 {label} 失败: {e}"));
                    }
                }
            }
        }
    }
}

/// Cleans OpenAI GPT / Codex Desktop & CLI account auth and per-instance runtime state strictly under
/// `user_root` (either `<box_data_dir>\user\current` in offline tests or `%USERPROFILE%` strictly inside
/// an active Sandboxie sandbox so SbieDrv writes native deletion tombstones blocking host account bleed).
/// Preserves shared `AGENTS.md`, `config.toml`, `skills`, `rules`, `plugins`, `sessions`, and
/// `AppData\Local\OpenAI\Codex` helper binaries (`bin`/`runtimes`).
pub fn clean_sandbox_gpt_auth_files(user_root: &Path) -> Vec<String> {
    let mut notes = Vec::new();

    let codex_auth_rel_targets = [
        r".codex\auth.json",
        r".codex\auth.json.lock",
        r".codex\auth.lock",
        r".codex\installation_id",
        r".codex\cap_sid",
        r".codex\models_cache.json",
        r".codex\.codex-global-state.json",
        r".codex\.codex-global-state.json.bak",
        r".codex\.codex-global-state.sqlite",
        r".codex\.codex-global-state.sqlite-shm",
        r".codex\.codex-global-state.sqlite-wal",
        r".codex\secrets",
        r".codex\.sandbox-secrets",
        r".codex\mcp-oauth-locks",
        r".codex\app-server-control",
        r".codex\app-server-daemon",
        r".codex\process_manager",
    ];
    for rel in codex_auth_rel_targets {
        let p = user_root.join(rel);
        safe_remove_sandbox_path(user_root, &p, rel, &mut notes);
    }

    clean_codex_auth_temp_files(user_root, &mut notes);

    let desktop_state_dirs = [
        r"AppData\Roaming\Codex",
        r"AppData\Roaming\ChatGPT",
        r"AppData\Roaming\OpenAI",
    ];
    for rel in desktop_state_dirs {
        let p = user_root.join(rel);
        safe_remove_sandbox_path(user_root, &p, rel, &mut notes);
    }

    let msix_session_subdirs = [
        r"LocalCache\Roaming\Codex",
        r"LocalCache\Roaming\ChatGPT",
        r"LocalCache\Local\Codex",
        r"LocalCache\Local\ChatGPT",
        r"AC\INetCookies",
        r"AC\INetCache",
    ];
    let packages_dir = user_root.join(r"AppData\Local\Packages");
    if matches!(
        path_has_reparse_point_between(user_root, &packages_dir),
        Ok(false)
    ) {
        if let Ok(entries) = fs::read_dir(&packages_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let lower = name.to_ascii_lowercase();
                if lower.starts_with("openai.codex_") || lower.starts_with("openai.chatgpt_") {
                    let pkg_root = entry.path();
                    for sub in msix_session_subdirs {
                        let target = pkg_root.join(sub);
                        let label = format!(r"AppData\Local\Packages\{name}\{sub}");
                        safe_remove_sandbox_path(user_root, &target, &label, &mut notes);
                    }
                }
            }
        }
    }

    notes
}

/// Runs strictly inside an active Sandboxie sandbox so Sandboxie's kernel driver writes native
/// deletion tombstones over host `.codex\auth.json` and desktop session directories, preventing
/// host account copy-on-write bleed into fresh or reset sandboxes.
pub fn tombstone_openai_auth_files_with_guard(
    in_sandbox: bool,
    user_home: &Path,
) -> Result<(), String> {
    if !in_sandbox {
        return Err("安全保护：拒绝在宿主机执行 GPT/Codex 登录态文件隔断。".to_string());
    }
    let notes = clean_sandbox_gpt_auth_files(user_home);
    if notes.is_empty() {
        Ok(())
    } else {
        Err(notes.join("；"))
    }
}

pub fn reset_box_gpt_auth_isolation(cfg: &AppConfig, box_name: &str) -> Result<String, String> {
    if !is_valid_box_name(box_name) {
        return Err(format!("非法沙盒名称: {box_name}"));
    }
    if let Some(err) = check_gpt_auth_isolation_error(cfg, box_name) {
        return Err(err);
    }
    let start_exe = cfg.start_exe();
    if !start_exe.is_file() {
        return Err(format!("找不到 Start.exe: {}", start_exe.display()));
    }
    match stop_box_and_wait(cfg, box_name, 3500) {
        StopBoxOutcome::Stopped => {}
        StopBoxOutcome::StillRunning => {
            return Err(format!(
                "沙箱 [{box_name}] 仍有进程在运行，无法安全重置 GPT/Codex 登录态，请先关闭该沙盒进程。"
            ));
        }
        StopBoxOutcome::ProbeFailed(err) => {
            return Err(format!(
                "无法确认沙箱 [{box_name}] 运行状态（{err}），已中止重置 GPT/Codex 登录态。"
            ));
        }
    }

    let box_data_dir = resolve_box_data_dir_best_effort(cfg, box_name);
    let box_user = box_data_dir.join(r"user\current");
    let mut notes: Vec<String> = Vec::new();

    let chrome = cfg.chrome_exe.trim();
    let apply_chrome = is_safe_exe_path_str(chrome) && Path::new(chrome).is_file();
    let progids = if apply_chrome {
        chrome_profile_target_progids(&winapi::detect_url_progids())
    } else {
        Vec::new()
    };

    let req = PrepareBoxRequest {
        apply_chrome,
        chrome_exe: chrome.to_string(),
        chrome_profile: cfg.get_box_chrome_profile(box_name).map(|s| s.to_string()),
        progids,
        clear_wincred: None,
        clear_openai_wincred: true,
        clear_openai_auth_files: true,
        launch_exe: None,
        launch_args: Vec::new(),
        theme_vbs: None,
    };

    let warn_bits = spawn_in_box_prepare(cfg, box_name, &req, 6000)?;
    if (warn_bits & PREPARE_BIT_WINCRED_FAILED) != 0 {
        return Err(format!(
            "沙箱 [{box_name}] 内写入 OpenAI/GPT 凭据与登录态文件隔断标记失败。"
        ));
    }
    write_openai_wincred_tombstone_marker(&box_user);
    write_openai_auth_files_tombstone_marker(&box_user);
    remove_codex_auth_binding_marker(&box_user)?;

    if apply_chrome && (warn_bits & PREPARE_BIT_CHROME_FAILED) != 0 {
        notes.push("重写入 Chrome Profile 失败".to_string());
    }

    let note_suffix = if notes.is_empty() {
        String::new()
    } else {
        format!("（注意：{}）", notes.join("；"))
    };

    Ok(format!(
        "已重置沙盒 [{box_name}] 的 GPT / Codex 桌面端与 CLI 本地登录态并写入凭据与文件隔断标记（不影响宿主机及其他沙盒）。请点击「GPT 独立登录」或启动桌面端重新登录目标账号。{note_suffix}"
    ))
}

fn codex_profile_file_path(cfg: &AppConfig, profile_id: &str) -> Result<PathBuf, String> {
    let trimmed = profile_id.trim();
    if !is_valid_codex_profile_id(trimmed) {
        return Err(format!(
            "非法 Codex 认证档案名 \"{trimmed}\"：仅支持 1-48 位英文字母、数字、下划线或短横线。"
        ));
    }
    Ok(cfg.codex_auth_profiles_dir().join(format!("{trimmed}.json")))
}

fn validate_codex_auth_json_bytes(bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() {
        return Err("Codex 认证文件为空（或为 Sandboxie 删除墓碑），不包含有效登录态。".to_string());
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "Codex 认证文件不是合法的 UTF-8 JSON 文本。".to_string())?;
    if text.trim().is_empty() || !agents::has_valid_codex_auth_credentials(text) {
        return Err(
            "文件不是有效的 Codex auth.json（需要合法的 JSON 对象，包含非空 tokens 或 OPENAI_API_KEY）。"
                .to_string(),
        );
    }
    agents::probe_codex_auth_json_display(text).ok_or_else(|| {
        "文件不是有效的 Codex auth.json（需要合法的 JSON 对象，包含非空 tokens 或 OPENAI_API_KEY）。"
            .to_string()
    })
}

pub(crate) fn extract_codex_last_refresh(raw: &str) -> Option<String> {
    let v = serde_json::from_str::<serde_json::Value>(raw.trim_start_matches('\u{feff}')).ok()?;
    v.get("last_refresh")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn write_file_atomic_checked(
    base_root: &Path,
    target_path: &Path,
    bytes: &[u8],
) -> Result<(), String> {
    if path_has_reparse_point_between(base_root, target_path)? {
        return Err(format!(
            "安全中止：检测到路径包含符号链接或 NTFS 重解析点 ({})",
            target_path.display()
        ));
    }
    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建目标目录失败 ({}): {e}", parent.display()))?;
    }
    if path_has_reparse_point_between(base_root, target_path)? {
        return Err(format!(
            "安全中止：目标目录包含符号链接或 NTFS 重解析点 ({})",
            target_path.display()
        ));
    }
    let (tmp_path, mut f) = winapi::create_unique_temp_file(target_path)
        .map_err(|e| format!("创建临时文件失败 ({}): {e}", target_path.display()))?;
    if let Err(e) = f.write_all(bytes) {
        drop(f);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("写入临时文件失败: {e}"));
    }
    if let Err(e) = f.sync_all() {
        drop(f);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("刷新临时文件到磁盘失败: {e}"));
    }
    drop(f);
    if let Err(e) = winapi::atomic_replace_file(&tmp_path, target_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("原子替换文件失败 ({}): {e}", target_path.display()));
    }
    Ok(())
}

pub(crate) fn read_codex_auth_binding_marker(box_user: &Path) -> Option<String> {
    let marker = box_user.join(CODEX_AUTH_BINDING_MARKER_FILE);
    if path_has_reparse_point_between(box_user, &marker).unwrap_or(true) {
        return None;
    }
    let raw = fs::read_to_string(marker).ok()?;
    let trimmed = raw.trim();
    if is_valid_codex_auth_binding(trimmed) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn write_codex_auth_binding_marker(box_user: &Path, binding: &str) -> Result<(), String> {
    let marker = box_user.join(CODEX_AUTH_BINDING_MARKER_FILE);
    write_file_atomic_checked(box_user, &marker, binding.as_bytes())
}

fn remove_codex_auth_binding_marker(box_user: &Path) -> Result<(), String> {
    let marker = box_user.join(CODEX_AUTH_BINDING_MARKER_FILE);
    if !marker.exists() {
        return Ok(());
    }
    if path_has_reparse_point_between(box_user, &marker)? {
        return Err("安全中止：绑定标记路径包含重解析点。".to_string());
    }
    fs::remove_file(&marker).map_err(|e| format!("移除 Codex 绑定标记失败: {e}"))
}

/// Checks if a live `auth.json` (in a sandbox or on host) is a legitimately newer token refresh
/// of the same account stored in `vault_path`, so switching away preserves refreshed OAuth tokens.
fn check_live_auth_newer_than_vault(live_path: &Path, vault_path: &Path) -> Option<Vec<u8>> {
    let live_bytes = fs::read(live_path).ok()?;
    let vault_bytes = fs::read(vault_path).ok()?;
    if live_bytes.is_empty() || live_bytes == vault_bytes {
        return None;
    }
    let live_str = std::str::from_utf8(&live_bytes).ok()?;
    let vault_str = std::str::from_utf8(&vault_bytes).ok()?;
    let live_disp = agents::probe_codex_auth_json_display(live_str)?;
    let vault_disp = agents::probe_codex_auth_json_display(vault_str)?;

    match (
        agents::normalize_account_identity_for_dedup(&live_disp),
        agents::normalize_account_identity_for_dedup(&vault_disp),
    ) {
        (Some(live_id), Some(vault_id)) if live_id == vault_id => {}
        _ => return None,
    }

    match (
        extract_codex_last_refresh(live_str),
        extract_codex_last_refresh(vault_str),
    ) {
        (Some(lr), Some(vr)) => {
            if lr > vr {
                return Some(live_bytes);
            }
            return None;
        }
        (Some(_), None) => return Some(live_bytes),
        (None, Some(_)) => return None,
        (None, None) => {}
    }

    let live_mtime = fs::metadata(live_path).ok()?.modified().ok()?;
    let vault_mtime = fs::metadata(vault_path).ok()?.modified().ok()?;
    if live_mtime > vault_mtime {
        Some(live_bytes)
    } else {
        None
    }
}

fn sync_back_live_auth_to_vault_profile(
    cfg: &AppConfig,
    live_base: &Path,
    live_auth_path: &Path,
    profile_id: &str,
) -> bool {
    if !is_valid_codex_profile_id(profile_id) {
        return false;
    }
    if path_has_reparse_point_between(live_base, live_auth_path).unwrap_or(true) {
        return false;
    }
    let vault_dir = cfg.codex_auth_profiles_dir();
    let Ok(vault_path) = codex_profile_file_path(cfg, profile_id) else {
        return false;
    };
    if !vault_path.is_file() || path_has_reparse_point_between(&vault_dir, &vault_path).unwrap_or(true)
    {
        return false;
    }
    let Some(newer_bytes) = check_live_auth_newer_than_vault(live_auth_path, &vault_path) else {
        return false;
    };
    write_file_atomic_checked(&vault_dir, &vault_path, &newer_bytes).is_ok()
}

pub fn list_codex_auth_profiles(cfg: &AppConfig) -> Vec<crate::config::CodexAuthProfileInfo> {
    let vault_dir = cfg.codex_auth_profiles_dir();
    let Ok(entries) = fs::read_dir(&vault_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse_point_or_symlink(&meta) || !meta.is_file() {
            continue;
        }
        if !path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_valid_codex_profile_id(stem) {
            continue;
        }
        let account_display = match fs::read_to_string(&path) {
            Ok(raw) if !raw.trim().is_empty() => agents::probe_codex_auth_json_display(&raw)
                .unwrap_or_else(|| "无效 JSON 认证".to_string()),
            _ => "空认证文件".to_string(),
        };
        out.push(crate::config::CodexAuthProfileInfo {
            id: stem.to_string(),
            account_display,
            file_path: path,
        });
    }
    out.sort_by_key(|a| a.id.to_ascii_lowercase());
    out
}

pub fn suggest_codex_profile_id(
    fallback_prefix: &str,
    account_display: &str,
    existing_ids: &[String],
) -> String {
    let sanitize = |raw: &str| -> String {
        let mut out = String::new();
        let mut prev_sep = false;
        for ch in raw.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch.to_ascii_lowercase());
                prev_sep = false;
            } else if (ch == '_' || ch == '-' || ch == '.' || ch == ' ') && !prev_sep && !out.is_empty()
            {
                out.push('_');
                prev_sep = true;
            }
        }
        out.trim_matches('_').to_string()
    };

    let mut base = String::new();
    let trimmed = account_display.trim();
    if let Some((identity_raw, plan_tail)) = trimmed.rsplit_once(" (") {
        let plan = plan_tail.trim_end_matches(')').trim();
        let id_part = identity_raw
            .split('@')
            .next()
            .unwrap_or(identity_raw)
            .trim();
        let s_id = sanitize(id_part);
        let s_plan = sanitize(plan);
        if !s_id.is_empty() && !matches!(identity_raw.trim(), "已配置认证" | "API Key 认证") {
            base = if s_plan.is_empty() {
                s_id
            } else {
                format!("{s_id}_{s_plan}")
            };
        }
    } else if !trimmed.is_empty() && !matches!(trimmed, "已配置认证" | "API Key 认证") {
        let id_part = trimmed.split('@').next().unwrap_or(trimmed).trim();
        base = sanitize(id_part);
    }

    if base.is_empty() {
        base = sanitize(fallback_prefix);
    }
    if base.is_empty() {
        base = "codex_profile".to_string();
    }
    if base.len() > 40 {
        base.truncate(40);
        base = base.trim_end_matches('_').to_string();
        if base.is_empty() {
            base = "codex_profile".to_string();
        }
    }

    let exists = |cand: &str| existing_ids.iter().any(|e| e.eq_ignore_ascii_case(cand));
    if !exists(&base) {
        return base;
    }
    for n in 2..=999usize {
        let cand = format!("{base}_{n}");
        if cand.len() <= 48 && !exists(&cand) {
            return cand;
        }
    }
    if base.len() > 32 {
        base.truncate(32);
        base = base.trim_end_matches('_').to_string();
        if base.is_empty() {
            base = "codex_profile".to_string();
        }
    }
    format!("{base}_{}", winapi::local_timestamp_compact())
}

pub fn import_codex_auth_profile_from_file(
    cfg: &AppConfig,
    profile_id: &str,
    src_path: &Path,
) -> Result<crate::config::CodexAuthProfileInfo, String> {
    let bytes = fs::read(src_path)
        .map_err(|e| format!("读取 Codex 认证源文件失败 ({}): {e}", src_path.display()))?;
    let account_display = validate_codex_auth_json_bytes(&bytes)?;
    let trimmed_id = profile_id.trim();
    let final_id = if trimmed_id.is_empty() {
        let existing: Vec<String> = list_codex_auth_profiles(cfg)
            .into_iter()
            .map(|p| p.id)
            .collect();
        let fallback = src_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.eq_ignore_ascii_case("auth"))
            .unwrap_or("codex_auth");
        suggest_codex_profile_id(fallback, &account_display, &existing)
    } else {
        trimmed_id.to_string()
    };
    let dst_path = codex_profile_file_path(cfg, &final_id)?;
    let vault_dir = cfg.codex_auth_profiles_dir();
    write_file_atomic_checked(&vault_dir, &dst_path, &bytes)?;
    Ok(crate::config::CodexAuthProfileInfo {
        id: final_id,
        account_display,
        file_path: dst_path,
    })
}

pub fn import_codex_auth_profile_from_host(
    cfg: &AppConfig,
    profile_id: &str,
) -> Result<crate::config::CodexAuthProfileInfo, String> {
    let home = Path::new(cfg.user_home.trim());
    if home.as_os_str().is_empty() {
        return Err("用户目录 (user_home) 为空，无法定位宿主机 .codex\\auth.json。".to_string());
    }
    let src = home.join(r".codex\auth.json");
    if !src.is_file() {
        return Err(format!(
            "宿主机未找到 Codex 认证文件：{}",
            src.display()
        ));
    }
    if path_has_reparse_point_between(home, &src)? {
        return Err("安全中止：宿主机 .codex\\auth.json 路径包含符号链接或重解析点。".to_string());
    }
    import_codex_auth_profile_from_file(cfg, profile_id, &src)
}

pub fn import_codex_auth_profile_from_box(
    cfg: &AppConfig,
    box_name: &str,
    profile_id: &str,
) -> Result<crate::config::CodexAuthProfileInfo, String> {
    if !is_valid_box_name(box_name) {
        return Err(format!("非法沙盒名称: {box_name}"));
    }
    let box_user = resolve_box_data_dir_best_effort(cfg, box_name).join(r"user\current");
    let src = box_user.join(r".codex\auth.json");
    if !src.is_file() {
        return Err(format!(
            "沙盒 [{box_name}] 当前尚未存在独立的 .codex\\auth.json，请先在该沙盒内完成登录。"
        ));
    }
    if path_has_reparse_point_between(&box_user, &src)? {
        return Err(format!(
            "安全中止：沙盒 [{box_name}] 的 .codex\\auth.json 路径包含符号链接或重解析点。"
        ));
    }
    import_codex_auth_profile_from_file(cfg, profile_id, &src)
}

pub fn delete_codex_auth_profile(cfg: &AppConfig, profile_id: &str) -> Result<(), String> {
    let trimmed_id = profile_id.trim();
    let target = codex_profile_file_path(cfg, trimmed_id)?;
    let vault_dir = cfg.codex_auth_profiles_dir();
    if !target.exists() {
        return Err(format!("找不到 Codex 认证档案 [{trimmed_id}]。"));
    }
    if path_has_reparse_point_between(&vault_dir, &target)? {
        return Err("安全中止：认证档案路径包含符号链接或重解析点。".to_string());
    }
    fs::remove_file(&target).map_err(|e| format!("删除认证档案 [{trimmed_id}] 失败: {e}"))
}

fn box_has_codex_auth_write_isolation_rule(cfg: &AppConfig, box_name: &str) -> bool {
    let u = cfg.user_home.trim().trim_end_matches('\\');
    if u.is_empty() {
        return false;
    }
    let Ok(lines) = read_ini_lines_auto(&cfg.ini_path()) else {
        return false;
    };
    let bounds = find_all_section_bounds(&lines, box_name);
    if bounds.is_empty() {
        return false;
    }
    let required_keys = [
        normalize_rule_key(&format!(r"WriteFilePath={u}\.codex\auth.json")),
        normalize_rule_key(&format!(r"WriteFilePath={u}\.codex\.auth-*")),
        normalize_rule_key(&format!("NormalFilePath={}", codex_state_parent(u))),
    ];
    let forbidden_key = normalize_rule_key(&format!("WriteFilePath={}", codex_state_parent(u)));
    let mut box_keys: HashSet<String> = HashSet::new();
    for (b_start, b_end) in bounds {
        for l in &lines[b_start + 1..b_end] {
            box_keys.insert(normalize_rule_key(l));
        }
    }
    required_keys.iter().all(|k| box_keys.contains(k)) && !box_keys.contains(&forbidden_key)
}

/// Before injecting `profile_id` into a sandbox or host, scan other managed sandboxes and host
/// currently tracking the same profile so any fresher rotated OAuth refresh token is written back
/// to the Vault first.
fn sync_back_freshest_codex_profile_across_targets(
    cfg: &AppConfig,
    profile_id: &str,
    skip_box: Option<&str>,
    skip_host: bool,
) -> Vec<String> {
    if !is_valid_codex_profile_id(profile_id) {
        return Vec::new();
    }
    let mut updated_from = Vec::new();
    if !skip_host
        && cfg
            .host_codex_auth_profile
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case(profile_id))
    {
        let host_home = Path::new(cfg.user_home.trim());
        if !host_home.as_os_str().is_empty() {
            let host_auth = host_home.join(r".codex\auth.json");
            if sync_back_live_auth_to_vault_profile(cfg, host_home, &host_auth, profile_id) {
                updated_from.push("宿主机".to_string());
            }
        }
    }
    if let Some(ref managed) = cfg.managed_boxes {
        for bn in managed {
            if skip_box.is_some_and(|s| s.eq_ignore_ascii_case(bn)) {
                continue;
            }
            let box_user = resolve_box_data_dir_best_effort(cfg, bn).join(r"user\current");
            let tracks_profile = cfg
                .get_box_codex_auth_profile(bn)
                .is_some_and(|b| b.eq_ignore_ascii_case(profile_id))
                || read_codex_auth_binding_marker(&box_user)
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case(profile_id));
            if !tracks_profile {
                continue;
            }
            let box_auth = box_user.join(r".codex\auth.json");
            if sync_back_live_auth_to_vault_profile(cfg, &box_user, &box_auth, profile_id) {
                updated_from.push(format!("沙盒 [{bn}]"));
            }
        }
    }
    updated_from
}

/// Finds other managed sandboxes or host that are configured to use the same Codex auth profile
/// (or `@host`), which risks OAuth refresh-token rotation kickout when run concurrently.
fn find_codex_profile_shared_peers(
    cfg: &AppConfig,
    target_binding: &str,
    skip_box: Option<&str>,
    skip_host: bool,
) -> Vec<String> {
    let mut peers = Vec::new();
    let host_profile = cfg.host_codex_auth_profile.as_deref();
    if target_binding == CODEX_AUTH_BIND_HOST {
        if !skip_host {
            peers.push("宿主机".to_string());
        }
        if let Some(ref managed) = cfg.managed_boxes {
            for bn in managed {
                if skip_box.is_some_and(|s| s.eq_ignore_ascii_case(bn)) {
                    continue;
                }
                let bound = cfg.get_box_codex_auth_profile(bn);
                let shares_host = bound == Some(CODEX_AUTH_BIND_HOST)
                    || (host_profile.is_some()
                        && bound.is_some_and(|b| {
                            host_profile.is_some_and(|h| b.eq_ignore_ascii_case(h))
                        }));
                if shares_host {
                    peers.push(format!("沙盒 [{bn}]"));
                }
            }
        }
        return peers;
    }

    if !skip_host && host_profile.is_some_and(|h| h.eq_ignore_ascii_case(target_binding)) {
        peers.push("宿主机".to_string());
    }
    if let Some(ref managed) = cfg.managed_boxes {
        for bn in managed {
            if skip_box.is_some_and(|s| s.eq_ignore_ascii_case(bn)) {
                continue;
            }
            let bound = cfg.get_box_codex_auth_profile(bn);
            let matches_named = bound.is_some_and(|b| b.eq_ignore_ascii_case(target_binding));
            let matches_via_host = bound == Some(CODEX_AUTH_BIND_HOST)
                && host_profile.is_some_and(|h| h.eq_ignore_ascii_case(target_binding));
            if matches_named || matches_via_host {
                peers.push(format!("沙盒 [{bn}]"));
            }
        }
    }
    peers
}

/// Applies (or unbinds) a Codex auth profile for a single sandbox by atomically updating
/// `<box>\user\current\.codex\auth.json` on the host side. Works while the sandbox is running
/// (hot-switch, no restart or UAC needed) as well as when stopped (zero SBIE2308).
pub fn apply_codex_auth_profile_to_box(
    cfg: &AppConfig,
    box_name: &str,
    binding: Option<&str>,
) -> Result<String, String> {
    if !is_valid_box_name(box_name) {
        return Err(format!("非法沙盒名称: {box_name}"));
    }
    let normalized_binding = binding.map(str::trim).filter(|s| !s.is_empty());
    if let Some(b) = normalized_binding {
        if !is_valid_codex_auth_binding(b) {
            return Err(format!("非法 Codex 认证绑定值: {b}"));
        }
    }

    let box_data_dir = resolve_box_data_dir_best_effort(cfg, box_name);
    let box_user = box_data_dir.join(r"user\current");
    let box_auth = box_user.join(r".codex\auth.json");

    let mut notes: Vec<String> = Vec::new();
    if let Some(prev_binding) = read_codex_auth_binding_marker(&box_user) {
        if prev_binding != CODEX_AUTH_BIND_HOST
            && normalized_binding
                .map(|b| !b.eq_ignore_ascii_case(&prev_binding))
                .unwrap_or(true)
        {
            if sync_back_live_auth_to_vault_profile(cfg, &box_user, &box_auth, &prev_binding) {
                notes.push(format!("已回写原档案 [{prev_binding}] 刷新后的 Token"));
            }
        }
    }

    let Some(target_binding) = normalized_binding else {
        remove_codex_auth_binding_marker(&box_user)?;
        let note_suffix = if notes.is_empty() {
            String::new()
        } else {
            format!("（{}）", notes.join("；"))
        };
        return Ok(format!(
            "已取消沙盒 [{box_name}] 的 Codex 认证档案绑定，恢复为沙盒独立管理（现有沙盒内登录态已保留；如需清空请点「重置 GPT 登录态」）。{note_suffix}"
        ));
    };

    if target_binding == CODEX_AUTH_BIND_HOST {
        let host_home = Path::new(cfg.user_home.trim());
        if host_home.as_os_str().is_empty() {
            return Err("用户目录 (user_home) 为空，无法读取宿主机 .codex\\auth.json。".to_string());
        }
        let host_auth = host_home.join(r".codex\auth.json");
        if !host_auth.is_file() {
            return Err(format!(
                "宿主机尚未登录 Codex（找不到 {}），无法同步宿主机认证。",
                host_auth.display()
            ));
        }
        if path_has_reparse_point_between(host_home, &host_auth)? {
            return Err("安全中止：宿主机 .codex\\auth.json 路径包含符号链接或重解析点。".to_string());
        }
        let bytes = fs::read(&host_auth)
            .map_err(|e| format!("读取宿主机 .codex\\auth.json 失败: {e}"))?;
        let display = validate_codex_auth_json_bytes(&bytes)?;
        write_file_atomic_checked(&box_user, &box_auth, &bytes)?;
        write_codex_auth_binding_marker(&box_user, CODEX_AUTH_BIND_HOST)?;
        if !box_has_codex_auth_write_isolation_rule(cfg, box_name) {
            notes.push("提示：请先点一次右上角「同步配置」补齐 WriteFilePath 隔离规则".to_string());
        }
        let shared_peers = find_codex_profile_shared_peers(cfg, CODEX_AUTH_BIND_HOST, Some(box_name), false);
        if !shared_peers.is_empty() {
            notes.push(format!(
                "注意：与 {} 共用此 Codex 认证，并发触发 OAuth Token 刷新可能互踢，多开建议分配独立档案",
                shared_peers.join("、")
            ));
        }
        let note_suffix = if notes.is_empty() {
            String::new()
        } else {
            format!("（{}）", notes.join("；"))
        };
        return Ok(format!(
            "已将宿主机当前 Codex 认证 ({display}) 快照注入沙盒 [{box_name}]（运行中沙盒即时生效，不改宿主机）。{note_suffix}"
        ));
    }

    let vault_dir = cfg.codex_auth_profiles_dir();
    let vault_path = codex_profile_file_path(cfg, target_binding)?;
    if !vault_path.is_file() {
        return Err(format!(
            "找不到 Codex 认证档案 [{target_binding}]（预期路径：{}）。",
            vault_path.display()
        ));
    }
    if path_has_reparse_point_between(&vault_dir, &vault_path)? {
        return Err("安全中止：认证档案路径包含符号链接或重解析点。".to_string());
    }

    let fresher_sources = sync_back_freshest_codex_profile_across_targets(
        cfg,
        target_binding,
        Some(box_name),
        false,
    );
    if !fresher_sources.is_empty() {
        notes.push(format!(
            "已先从 {} 同步更新的 Token 回档案 [{target_binding}]",
            fresher_sources.join("、")
        ));
    }
    let shared_peers = find_codex_profile_shared_peers(cfg, target_binding, Some(box_name), false);
    if !shared_peers.is_empty() {
        notes.push(format!(
            "注意：与 {} 共用此 Codex 档案，并发触发 OAuth Token 刷新可能互踢，多开建议分配不同档案",
            shared_peers.join("、")
        ));
    }

    let already_same_binding = read_codex_auth_binding_marker(&box_user)
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case(target_binding));
    if already_same_binding
        && sync_back_live_auth_to_vault_profile(cfg, &box_user, &box_auth, target_binding)
    {
        notes.push(format!("已保留沙盒内更新的 Token 并同步回档案 [{target_binding}]"));
    } else {
        let bytes = fs::read(&vault_path)
            .map_err(|e| format!("读取 Codex 认证档案 [{target_binding}] 失败: {e}"))?;
        let display = validate_codex_auth_json_bytes(&bytes)?;
        write_file_atomic_checked(&box_user, &box_auth, &bytes)?;
        write_codex_auth_binding_marker(&box_user, target_binding)?;
        if !box_has_codex_auth_write_isolation_rule(cfg, box_name) {
            notes.push("提示：请先点一次右上角「同步配置」补齐 WriteFilePath 隔离规则".to_string());
        }
        let note_suffix = if notes.is_empty() {
            String::new()
        } else {
            format!("（{}）", notes.join("；"))
        };
        return Ok(format!(
            "已为沙盒 [{box_name}] 启用 Codex 认证档案 [{target_binding}] ({display})（运行中沙盒即时生效）。{note_suffix}"
        ));
    }

    let display = fs::read(&vault_path)
        .ok()
        .and_then(|b| validate_codex_auth_json_bytes(&b).ok())
        .unwrap_or_else(|| "已配置认证".to_string());
    let note_suffix = if notes.is_empty() {
        String::new()
    } else {
        format!("（{}）", notes.join("；"))
    };
    Ok(format!(
        "沙盒 [{box_name}] 已保持启用 Codex 认证档案 [{target_binding}] ({display})。{note_suffix}"
    ))
}

/// Applies a Codex auth profile from the managed vault to the HOST (`%USERPROFILE%\.codex\auth.json`),
/// automatically backing up any untracked existing host auth into the vault or writing back refreshed
/// tokens to the previously tracked host profile so credentials are never lost.
pub fn apply_codex_auth_profile_to_host(
    cfg: &AppConfig,
    profile_id: &str,
) -> Result<(String, Option<String>), String> {
    let trimmed_id = profile_id.trim();
    let vault_dir = cfg.codex_auth_profiles_dir();
    let vault_path = codex_profile_file_path(cfg, trimmed_id)?;
    if !vault_path.is_file() {
        return Err(format!("找不到 Codex 认证档案 [{trimmed_id}]。"));
    }
    if path_has_reparse_point_between(&vault_dir, &vault_path)? {
        return Err("安全中止：认证档案路径包含符号链接或重解析点。".to_string());
    }
    let mut notes: Vec<String> = Vec::new();
    let mut auto_backup_id: Option<String> = None;

    let fresher_sources = sync_back_freshest_codex_profile_across_targets(
        cfg,
        trimmed_id,
        None,
        true,
    );
    if !fresher_sources.is_empty() {
        notes.push(format!(
            "已先从 {} 同步更新的 Token 回档案 [{trimmed_id}]",
            fresher_sources.join("、")
        ));
    }

    let target_bytes = fs::read(&vault_path)
        .map_err(|e| format!("读取 Codex 认证档案 [{trimmed_id}] 失败: {e}"))?;
    let target_display = validate_codex_auth_json_bytes(&target_bytes)?;

    let host_home = Path::new(cfg.user_home.trim());
    if host_home.as_os_str().is_empty() {
        return Err("用户目录 (user_home) 为空，无法写入宿主机 .codex\\auth.json。".to_string());
    }
    let host_auth = host_home.join(r".codex\auth.json");

    if host_auth.is_file() && !path_has_reparse_point_between(host_home, &host_auth)? {
        if let Ok(cur_bytes) = fs::read(&host_auth) {
            if let Ok(cur_display) = validate_codex_auth_json_bytes(&cur_bytes) {
                let mut handled_by_prev_profile = false;
                if let Some(prev_id) = cfg.host_codex_auth_profile.as_deref() {
                    if let Ok(prev_path) = codex_profile_file_path(cfg, prev_id) {
                        if let Ok(prev_bytes) = fs::read(&prev_path) {
                            if let Ok(prev_display) = validate_codex_auth_json_bytes(&prev_bytes) {
                                let same_identity = match (
                                    agents::normalize_account_identity_for_dedup(&cur_display),
                                    agents::normalize_account_identity_for_dedup(&prev_display),
                                ) {
                                    (Some(a), Some(b)) => a == b,
                                    _ => cur_bytes == prev_bytes,
                                };
                                if same_identity {
                                    handled_by_prev_profile = true;
                                    if !prev_id.eq_ignore_ascii_case(trimmed_id)
                                        && sync_back_live_auth_to_vault_profile(
                                            cfg, host_home, &host_auth, prev_id,
                                        )
                                    {
                                        notes.push(format!(
                                            "已将宿主机原档案 [{prev_id}] 的最新 Token 回写档案库"
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                if !handled_by_prev_profile {
                    let already_in_vault = list_codex_auth_profiles(cfg).iter().any(|p| {
                        fs::read(&p.file_path)
                            .map(|b| b == cur_bytes)
                            .unwrap_or(false)
                    });
                    if !already_in_vault {
                        let ts = winapi::local_timestamp_compact();
                        let mut cand_id = format!("host_backup_{ts}");
                        let mut seq = 1usize;
                        while vault_dir.join(format!("{cand_id}.json")).exists() {
                            cand_id = format!("host_backup_{ts}_{seq}");
                            seq += 1;
                        }
                        let bak_path = vault_dir.join(format!("{cand_id}.json"));
                        write_file_atomic_checked(&vault_dir, &bak_path, &cur_bytes)?;
                        notes.push(format!("已自动将宿主机原登录态备份为档案 [{cand_id}]"));
                        auto_backup_id = Some(cand_id);
                    }
                }
            }
        }
    }

    if cfg
        .host_codex_auth_profile
        .as_deref()
        .is_some_and(|h| h.eq_ignore_ascii_case(trimmed_id))
        && sync_back_live_auth_to_vault_profile(cfg, host_home, &host_auth, trimmed_id)
    {
        notes.push(format!("已保留宿主机更新的 Token 并同步回档案 [{trimmed_id}]"));
    } else {
        write_file_atomic_checked(host_home, &host_auth, &target_bytes)?;
    }

    let shared_peers = find_codex_profile_shared_peers(cfg, trimmed_id, None, true);
    if !shared_peers.is_empty() {
        notes.push(format!(
            "注意：与 {} 共用此 Codex 档案，并发触发 OAuth Token 刷新可能互踢，多开建议分配不同档案",
            shared_peers.join("、")
        ));
    }

    let note_suffix = if notes.is_empty() {
        String::new()
    } else {
        format!("（{}）", notes.join("；"))
    };
    Ok((
        format!(
            "已将宿主机 Codex 认证切换为档案 [{trimmed_id}] ({target_display})。{note_suffix}"
        ),
        auto_backup_id,
    ))
}

pub(crate) fn apply_box_chrome_profile_smart_with_ops(
    cfg: &AppConfig,
    box_name: &str,
    profile_dir: Option<&str>,
    ops: &dyn BoxRuntimeOps,
) -> Result<String, String> {
    if !is_valid_box_name(box_name) {
        return Err(format!("非法沙盒名称: {box_name}"));
    }
    let chrome = cfg.chrome_exe.trim();
    if !is_safe_exe_path_str(chrome) || !Path::new(chrome).is_file() {
        return Err(format!("无效或找不到 Chrome 可执行文件: {chrome}"));
    }

    let prof_clean = match profile_dir.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => {
            if !is_valid_chrome_profile_dir(p) {
                return Err(format!("非法 Chrome Profile 目录名: {p}"));
            }
            Some(p)
        }
        None => None,
    };

    match ops.probe_pids(cfg, box_name) {
        BoxPidProbe::Running { .. } => {
            let targets = chrome_profile_target_progids(&winapi::detect_url_progids());
            let req = PrepareBoxRequest {
                apply_chrome: true,
                chrome_exe: chrome.to_string(),
                chrome_profile: prof_clean.map(|s| s.to_string()),
                progids: targets.clone(),
                clear_wincred: None,
                clear_openai_wincred: false,
                clear_openai_auth_files: false,
                launch_exe: None,
                launch_args: Vec::new(),
                theme_vbs: None,
            };
            let bits = spawn_in_box_prepare(cfg, box_name, &req, 4000)?;
            if bits & PREPARE_BIT_CHROME_FAILED != 0 {
                return Err(format!("沙箱 [{box_name}] 内 Chrome Profile 绑定写入失败。"));
            }
            let targets_str = targets.join(", ");
            match prof_clean {
                Some(prof) => Ok(format!(
                    "已保存并在运行中的沙箱 [{box_name}] 即时应用 Chrome Profile [{prof}]（原生 Win32 覆盖 {targets_str}，不影响宿主机）。"
                )),
                None => Ok(format!(
                    "已清除绑定并在运行中的沙箱 [{box_name}] 即时恢复默认 Chrome（覆盖 {targets_str}）。"
                )),
            }
        }
        BoxPidProbe::Stopped => match prof_clean {
            Some(prof) => Ok(format!(
                "已保存沙箱 [{box_name}] → Chrome Profile [{prof}]。该沙盒当前未运行，将在下次启动任意 Agent 时自动生效（零冷启弹窗）。"
            )),
            None => Ok(format!(
                "已清除沙箱 [{box_name}] 的 Chrome Profile 绑定配置；下次启动时将使用默认 Chrome。"
            )),
        },
        BoxPidProbe::Unknown(err) => Err(format!("无法确认沙盒运行状态（{err}），未应用 Chrome 绑定。")),
    }
}

pub fn apply_box_chrome_profile_smart(
    cfg: &AppConfig,
    box_name: &str,
    profile_dir: Option<&str>,
) -> Result<String, String> {
    apply_box_chrome_profile_smart_with_ops(cfg, box_name, profile_dir, &RealStartExeOps)
}

pub fn is_safe_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) || trimmed.len() <= 8 {
        return false;
    }
    !trimmed.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || matches!(
                c,
                '&' | '|' | '^' | '<' | '>' | '%' | '"' | '!' | '(' | ')' | ';' | '`' | '\'' | '\\'
            )
    })
}

pub fn test_box_chrome_breakout(cfg: &AppConfig, box_name: &str, url: &str) -> Result<(), String> {
    if !is_valid_box_name(box_name) {
        return Err(format!("非法沙盒名称: {box_name}"));
    }
    let trimmed_url = url.trim();
    if !is_safe_http_url(trimmed_url) {
        return Err("测试链接必须是合法的 http:// 或 https:// URL，且不能包含控制字符或命令行元字符。".to_string());
    }
    let start_exe = cfg.start_exe();
    if !start_exe.is_file() {
        return Err(format!("找不到 Start.exe: {}", start_exe.display()));
    }
    match probe_box_pids(cfg, box_name) {
        BoxPidProbe::Running { .. } => {}
        BoxPidProbe::Stopped => {
            return Err(format!(
                "沙箱 [{box_name}] 当前未运行。请先在首页启动该沙箱中的任意工具（启动时会自动应用 Chrome Profile 绑定），再点击测试。"
            ));
        }
        BoxPidProbe::Unknown(err) => {
            return Err(format!(
                "无法确认沙箱 [{box_name}] 运行状态（{err}），无法触发测试链接。"
            ));
        }
    }
    let self_exe =
        std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;
    Command::new(&start_exe)
        .args([
            format!("/box:{box_name}"),
            self_exe.to_string_lossy().into_owned(),
            "--action".to_string(),
            "open-url-in-box".to_string(),
            "--url".to_string(),
            trimmed_url.to_string(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("触发沙箱内测试链接失败: {e}"))?;
    Ok(())
}

pub(crate) fn encode_base64(bytes: &[u8]) -> String {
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

pub fn decode_base64_utf8(input: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b' ' | b'\r' | b'\n' | b'\t' => continue,
            _ => return None,
        } as u32;
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    String::from_utf8(bytes).ok()
}

/// Escapes all 5 PowerShell single-quote string delimiters (`'`, `‘`, `’`, `‚`, `‛`)
/// and strips NUL bytes so arbitrary directory/file paths cannot break out of `'...'`.
pub fn escape_ps_single_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\0' => {}
            '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => {
                out.push(ch);
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
fn build_powershell_encoded_command(
    box_name: &str,
    short_tag: &str,
    workdir: &Path,
    cli_exe: &Path,
) -> String {
    build_powershell_cli_command(box_name, short_tag, workdir, cli_exe, None)
}

fn build_powershell_cli_command(
    box_name: &str,
    short_tag: &str,
    workdir: &Path,
    cli_exe: &Path,
    codex_home: Option<&str>,
) -> String {
    let box_esc = escape_ps_single_quoted(box_name);
    let tag_esc = escape_ps_single_quoted(short_tag);
    let workdir_esc = escape_ps_single_quoted(&workdir.to_string_lossy());
    let cli_esc = escape_ps_single_quoted(&cli_exe.to_string_lossy());
    let mut ps_cmd = format!(
        "$Host.UI.RawUI.WindowTitle = '[{box_esc}] {tag_esc}'; Set-Location -LiteralPath '{workdir_esc}' -ErrorAction Stop; "
    );
    if let Some(home) = codex_home {
        let home_esc = escape_ps_single_quoted(home);
        ps_cmd.push_str(&format!(
            "$env:CODEX_HOME = '{home_esc}'; $cliHelp = & '{cli_esc}' --help 2>$null; if ($LASTEXITCODE -eq 0 -and ($cliHelp -cmatch '(^|\\s)--no-daemon(\\s|$)')) {{ & '{cli_esc}' --no-daemon }} else {{ & '{cli_esc}' }}"
        ));
    } else {
        ps_cmd.push_str(&format!("& '{cli_esc}'"));
    }
    let mut utf16le = Vec::with_capacity(ps_cmd.len() * 2);
    for unit in ps_cmd.encode_utf16() {
        utf16le.extend_from_slice(&unit.to_le_bytes());
    }
    encode_base64(&utf16le)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZshLaunchSpec {
    pub exe: PathBuf,
    pub prefix_args: Vec<String>,
    pub zsh_bin: String,
}

fn escape_sh_single_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\0' => {}
            '\'' => out.push_str(r"'\''"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn win_to_msys_posix_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\0', "");
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw
    };
    let slash = stripped.replace('\\', "/");
    let bytes = slash.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        if bytes.len() == 2 {
            return format!("/{drive}");
        }
        if bytes[2] == b'/' {
            let rest = slash[3..].trim_end_matches('/');
            return if rest.is_empty() {
                format!("/{drive}")
            } else {
                format!("/{drive}/{rest}")
            };
        }
    }
    slash
}

fn is_env_assignment(token: &str) -> bool {
    let Some((key, _)) = token.split_once('=') else {
        return false;
    };
    !key.is_empty()
        && key
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_zsh_basename(token: &str) -> bool {
    if is_env_assignment(token) {
        return false;
    }
    let base = token
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(token)
        .trim_matches('"');
    base.eq_ignore_ascii_case("zsh") || base.eq_ignore_ascii_case("zsh.exe")
}

fn split_win_cmdline(cmd: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut chars = cmd.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_whitespace() {
            chars.next();
            continue;
        }
        let mut arg = String::new();
        let mut in_quotes = false;
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                let mut slashes = 1usize;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    slashes += 1;
                }
                if chars.peek() == Some(&'"') {
                    for _ in 0..(slashes / 2) {
                        arg.push('\\');
                    }
                    if slashes % 2 == 1 {
                        arg.push('"');
                        chars.next();
                    } else {
                        in_quotes = !in_quotes;
                    }
                } else {
                    for _ in 0..slashes {
                        arg.push('\\');
                    }
                }
            } else if ch == '"' {
                in_quotes = !in_quotes;
            } else if ch.is_ascii_whitespace() && !in_quotes {
                break;
            } else if ch != '\0' {
                arg.push(ch);
            }
        }
        if !arg.is_empty() {
            args.push(arg);
        }
    }
    args
}

fn has_short_flag(args: &[String], flag: char) -> bool {
    args.iter().any(|a| {
        a.starts_with('-')
            && !a.starts_with("--")
            && a.len() >= 2
            && a[1..].bytes().all(|b| b.is_ascii_alphabetic())
            && a[1..].contains(flag)
    })
}

pub fn parse_zsh_commandline(cmdline: &str) -> Option<ZshLaunchSpec> {
    if cmdline.contains('\0') {
        return None;
    }
    let tokens = split_win_cmdline(cmdline);
    let (first, rest) = tokens.split_first()?;
    let mut prefix_args = Vec::new();
    let (zsh_bin, flags) = if is_zsh_basename(first) {
        (win_to_msys_posix_path(Path::new(first)), rest)
    } else {
        let base = first.rsplit(['/', '\\']).next()?;
        if !base.eq_ignore_ascii_case("env.exe") && !base.eq_ignore_ascii_case("env") {
            return None;
        }
        let mut args = rest;
        if args.first().is_some_and(|s| s == "--") {
            args = &args[1..];
        }
        while let Some(arg) = args.first().filter(|arg| is_env_assignment(arg)) {
            let (key, _) = arg.split_once('=')?;
            if matches!(
                key,
                "MSYSTEM" | "MSYS2_PATH_TYPE" | "CHERE_INVOKING" | "ZDOTDIR" | "MSYS"
                    | "LANG" | "LC_ALL" | "LC_CTYPE" | "TERM" | "COLORTERM"
            ) {
                prefix_args.push(arg.clone());
            }
            args = &args[1..];
        }
        let (bin, flags) = args.split_first()?;
        if bin.starts_with('-') || !is_zsh_basename(bin) {
            return None;
        }
        prefix_args.push(bin.clone());
        (bin.clone(), flags)
    };

    let flag_slice_start = prefix_args.len();
    for (i, flag) in flags.iter().enumerate() {
        match flag.as_str() {
            "--" | "%*" if i + 1 == flags.len() => break,
            "--login" => prefix_args.push("-l".into()),
            "--interactive" => prefix_args.push("-i".into()),
            // Only reuse interactive profiles, never a command (-c, -lic, --command) or script.
            s if s.strip_prefix('-').is_some_and(|opts| {
                !opts.is_empty() && opts.bytes().all(|b| matches!(b, b'l' | b'i' | b'f'))
            }) => prefix_args.push(flag.clone()),
            _ => return None,
        }
    }
    let flags_view = &prefix_args[flag_slice_start..];
    let need_l = !has_short_flag(flags_view, 'l');
    let need_i = !has_short_flag(flags_view, 'i');
    if need_l {
        prefix_args.push("-l".to_string());
    }
    if need_i {
        prefix_args.push("-i".to_string());
    }

    Some(ZshLaunchSpec {
        exe: PathBuf::from(first),
        prefix_args,
        zsh_bin,
    })
}

fn parse_wt_settings_zsh_profile(val: &serde_json::Value) -> Option<ZshLaunchSpec> {
    let default_guid = val
        .get("defaultProfile")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let profiles = val
        .get("profiles")
        .and_then(|p| p.get("list"))
        .and_then(|l| l.as_array())?;
    let prof = profiles.iter().find(|p| {
        p.get("guid")
            .and_then(|g| g.as_str())
            .is_some_and(|g| g.eq_ignore_ascii_case(default_guid))
    })?;
    // Intentionally ignore `elevate: true` so sandboxed terminals never request UAC elevation.
    let cmdline = prof.get("commandline").and_then(|c| c.as_str())?;
    parse_zsh_commandline(cmdline)
}

fn normalize_relative_win_path(base: &Path, raw: &str) -> PathBuf {
    let expanded = raw.replace('/', "\\");
    let mut out = base.to_path_buf();
    for comp in Path::new(&expanded).components() {
        match comp {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn parse_zsh_cmd_wrapper(zsh_cmd_path: &Path, content: &str) -> Option<ZshLaunchSpec> {
    let base_dir = zsh_cmd_path.parent()?;
    for line in content.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.contains("zsh") || lower.starts_with('@') || lower.starts_with("rem ") {
            continue;
        }
        let tokens = split_win_cmdline(trimmed);
        let Some((first, rest)) = tokens.split_first() else {
            continue;
        };
        let resolved_exe = if first.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("%~dp0")) {
            normalize_relative_win_path(base_dir, &first[5..])
        } else {
            PathBuf::from(first)
        };
        let mut rebuilt = String::new();
        rebuilt.push('"');
        rebuilt.push_str(&resolved_exe.to_string_lossy());
        rebuilt.push('"');
        for tok in rest {
            if tok == "%*" {
                continue;
            }
            rebuilt.push(' ');
            if tok.contains(' ') {
                rebuilt.push('"');
                rebuilt.push_str(tok);
                rebuilt.push('"');
            } else {
                rebuilt.push_str(tok);
            }
        }
        if let Some(spec) = parse_zsh_commandline(&rebuilt) {
            return Some(spec);
        }
    }
    None
}

fn is_wt_profile_guid(guid: &str) -> bool {
    let Some(id) = guid.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return false;
    };
    id.len() == 36 && id.bytes().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

fn wt_profile_has_blocked_env(obj: &serde_json::Value) -> bool {
    let Some(env) = obj.get("environment").and_then(|v| v.as_object()) else {
        return false;
    };
    env.keys().any(|k| {
        matches!(
            k.to_ascii_uppercase().as_str(),
            "CODEX_HOME" | "USERPROFILE" | "HOME" | "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "NO_PROXY"
        )
    })
}

fn parse_non_elevated_wt_profile_guid(val: &serde_json::Value) -> Option<String> {
    if let Some(defaults) = val.pointer("/profiles/defaults")
        && wt_profile_has_blocked_env(defaults)
    {
        return None;
    }
    let default_elevate = match val.pointer("/profiles/defaults/elevate") {
        Some(value) => value.as_bool()?,
        None => false,
    };
    let profiles = val
        .get("profiles")
        .and_then(|p| p.get("list"))
        .and_then(|l| l.as_array())?;
    // Track duplicate GUIDs case-insensitively: never pick a GUID if ANY duplicate entry
    // is elevated or carries blocked environment overrides.
    let mut unsafe_guids: HashSet<String> = HashSet::new();
    for prof in profiles {
        let Some(guid) = prof
            .get("guid")
            .and_then(|g| g.as_str())
            .map(str::trim)
            .filter(|s| is_wt_profile_guid(s))
        else {
            continue;
        };
        let is_elevated = match prof.get("elevate") {
            Some(value) => value.as_bool().unwrap_or(true),
            None => default_elevate,
        };
        if is_elevated || wt_profile_has_blocked_env(prof) {
            unsafe_guids.insert(guid.to_ascii_lowercase());
        }
    }
    let mut fallback: Option<String> = None;
    for prof in profiles {
        let Some(guid) = prof
            .get("guid")
            .and_then(|g| g.as_str())
            .map(str::trim)
            .filter(|s| is_wt_profile_guid(s))
        else {
            continue;
        };
        if unsafe_guids.contains(&guid.to_ascii_lowercase()) {
            continue;
        }
        let is_cmd = prof
            .get("commandline")
            .and_then(|c| c.as_str())
            .is_some_and(|c| {
                let lower = c.trim().trim_matches('"').to_ascii_lowercase();
                lower.ends_with(r"\cmd.exe") || lower == "cmd.exe"
            });
        if is_cmd {
            return Some(guid.to_string());
        }
        if fallback.is_none() {
            fallback = Some(guid.to_string());
        }
    }
    fallback
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliTerminalLaunch {
    WtZsh {
        wt_exe: PathBuf,
        profile_guid: String,
        zsh: ZshLaunchSpec,
    },
    DirectZsh(ZshLaunchSpec),
}

fn is_windowsapps_path(path: &Path) -> bool {
    path.to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase()
        .contains(r"\windowsapps\")
}

fn find_unpackaged_wt_in_paths<I, P>(dirs: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    for dir in dirs {
        let full = dir.as_ref().join("wt.exe");
        if !is_windowsapps_path(&full) && agents::is_launchable_file(&full) {
            return Some(full);
        }
    }
    None
}

fn real_local_app_data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

fn resolve_wt_settings_for_exe(wt_exe: &Path, local_app_data: Option<&Path>) -> Option<PathBuf> {
    let dir = wt_exe.parent()?;
    if dir.join(".portable").is_file() {
        return Some(dir.join(r"settings\settings.json"));
    }
    let lad = local_app_data?;
    Some(lad.join(if is_windowsapps_path(wt_exe) {
        r"Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json"
    } else {
        r"Microsoft\Windows Terminal\settings.json"
    }))
}

fn read_wt_settings_json(path: &Path) -> Option<serde_json::Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()
}

fn inner_zsh_exists(spec: &ZshLaunchSpec) -> bool {
    if is_zsh_basename(&spec.exe.to_string_lossy()) {
        return agents::is_launchable_file(&spec.exe);
    }
    if spec.zsh_bin.contains(':') || spec.zsh_bin.starts_with(r"\\") {
        let p = Path::new(&spec.zsh_bin);
        return !is_windowsapps_path(p) && agents::is_launchable_file(p);
    }
    if spec.zsh_bin.starts_with('/')
        && let Some(bin_dir) = spec.exe.parent()
        && let Some(usr_dir) = bin_dir.parent()
        && let Some(msys_root) = usr_dir.parent()
    {
        let rel = spec.zsh_bin.trim_start_matches('/').replace('/', "\\");
        let candidate = msys_root.join(&rel);
        let candidate_exe = if candidate.extension().is_none() {
            candidate.with_extension("exe")
        } else {
            candidate.clone()
        };
        return agents::is_launchable_file(&candidate_exe)
            || agents::is_launchable_file(&candidate);
    }
    // Bare or relative zsh executable: verify next to env.exe instead of assuming it exists.
    if let Some(bin_dir) = spec.exe.parent() {
        let rel = spec.zsh_bin.replace('/', "\\");
        let candidate = bin_dir.join(&rel);
        let candidate_exe = if candidate.extension().is_none() {
            candidate.with_extension("exe")
        } else {
            candidate.clone()
        };
        return agents::is_launchable_file(&candidate_exe)
            || agents::is_launchable_file(&candidate);
    }
    false
}

fn resolve_zsh_launcher(
    settings_candidates: &[&serde_json::Value],
    path: &std::ffi::OsStr,
) -> Option<ZshLaunchSpec> {
    let usable = |spec: &ZshLaunchSpec| {
        !is_windowsapps_path(&spec.exe)
            && agents::is_launchable_file(&spec.exe)
            && inner_zsh_exists(spec)
    };
    for settings in settings_candidates {
        if let Some(spec) = parse_wt_settings_zsh_profile(settings).filter(usable) {
            return Some(spec);
        }
    }
    for dir in std::env::split_paths(path) {
        let wrapper = dir.join("zsh.cmd");
        if is_windowsapps_path(&wrapper) {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&wrapper)
            && let Some(spec) = parse_zsh_cmd_wrapper(&wrapper, &raw).filter(usable)
        {
            return Some(spec);
        }
        let exe = dir.join("zsh.exe");
        if agents::is_launchable_file(&exe) {
            return Some(ZshLaunchSpec {
                zsh_bin: win_to_msys_posix_path(&exe),
                exe,
                prefix_args: vec!["-l".into(), "-i".into()],
            });
        }
    }
    None
}

fn resolve_cli_terminal_launcher(
    local_app_data: Option<&Path>,
    path: &std::ffi::OsStr,
) -> Option<CliTerminalLaunch> {
    let wt_exe = find_unpackaged_wt_in_paths(std::env::split_paths(path));
    // Non-elevated WT profile GUID MUST come strictly from this WT installation's own settings.
    let wt_settings = wt_exe
        .as_deref()
        .and_then(|exe| resolve_wt_settings_for_exe(exe, local_app_data))
        .and_then(|file| read_wt_settings_json(&file));
    // Store WT settings may supply the Zsh launch spec for DirectZsh fallback only — NEVER its GUID.
    let store_settings = wt_settings
        .is_none()
        .then_some(local_app_data)
        .flatten()
        .map(|d| {
            d.join(r"Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json")
        })
        .and_then(|p| read_wt_settings_json(&p));
    let mut candidates: Vec<&serde_json::Value> = Vec::new();
    if let Some(ref s) = wt_settings {
        candidates.push(s);
    }
    if let Some(ref s) = store_settings {
        candidates.push(s);
    }
    let zsh = resolve_zsh_launcher(&candidates, path)?;
    if let Some(wt_exe) = wt_exe
        && let Some(profile_guid) = wt_settings.as_ref().and_then(parse_non_elevated_wt_profile_guid)
    {
        Some(CliTerminalLaunch::WtZsh {
            wt_exe,
            profile_guid,
            zsh,
        })
    } else {
        Some(CliTerminalLaunch::DirectZsh(zsh))
    }
}

fn bootstrap_prefix_args(zsh: &ZshLaunchSpec) -> Vec<String> {
    let mut out = Vec::with_capacity(zsh.prefix_args.len());
    let mut after_zsh = is_zsh_basename(&zsh.exe.to_string_lossy());
    for arg in &zsh.prefix_args {
        if !after_zsh {
            out.push(arg.clone());
            if is_zsh_basename(arg) {
                after_zsh = true;
            }
            continue;
        }
        // Drop `-i` for the bootstrap runner so `.zshrc` is only loaded once when
        // `exec '<zsh_bin>' -l -i` drops into the interactive shell after the CLI exits.
        if arg.starts_with('-')
            && !arg.starts_with("--")
            && arg.len() >= 2
            && arg[1..].bytes().all(|b| b.is_ascii_alphabetic())
            && arg[1..].contains('i')
        {
            let filtered: String = arg[1..].chars().filter(|&c| c != 'i').collect();
            if !filtered.is_empty() {
                out.push(format!("-{filtered}"));
            }
            continue;
        }
        out.push(arg.clone());
    }
    out
}

fn build_zsh_bootstrap_script(
    script_posix: &str,
    title: &str,
    workdir: &Path,
    cli_exe: &Path,
    zsh: &ZshLaunchSpec,
    emit_osc_title: bool,
    codex_home_posix: Option<&str>,
) -> String {
    let workdir_posix = win_to_msys_posix_path(workdir);
    let cli_posix = win_to_msys_posix_path(cli_exe);
    let cli_esc = escape_sh_single_quoted(&cli_posix);
    let mut script = format!(
        "rm -f -- '{}' 2>/dev/null || true\n",
        escape_sh_single_quoted(script_posix)
    );
    if emit_osc_title {
        script.push_str(&format!(
            "printf '\\033]0;%s\\007' '{}'\n",
            escape_sh_single_quoted(title)
        ));
    }
    if let Some(codex_home) = codex_home_posix {
        script.push_str(&format!(
            "export CODEX_HOME='{}' || exit 1\n",
            escape_sh_single_quoted(codex_home)
        ));
    }
    let zsh_esc = escape_sh_single_quoted(&zsh.zsh_bin);
    let workdir_esc = escape_sh_single_quoted(&workdir_posix);
    script.push_str(&format!(
        "if ! cd -- '{workdir_esc}' 2>/dev/null; then\n\
         printf '\\033[31m[WARN] 无法进入工作目录 %s，已取消启动 CLI。\\033[0m\\n' '{workdir_esc}' >&2\n\
         exec '{zsh_esc}' -l -i || exit 1\nfi\n"
    ));
    if codex_home_posix.is_some() {
        // Codex CLI 0.180+ checks that `.codex\app-server-daemon` has no extra inherited ACEs
        // (e.g., CodexSandboxUsers:(OI)(CI)(RX)). Use `--no-daemon` when supported so sandboxed
        // multi-account CLI sessions work cleanly without mutating host ACLs.
        script.push_str(&format!(
            "if command -v grep >/dev/null && cli_help=$('{cli_esc}' --help 2>/dev/null) && printf '%s\\n' \"$cli_help\" | command grep -qE '(^|[[:space:]])--no-daemon([[:space:]]|$)'; then\n  '{cli_esc}' --no-daemon\nelse\n  '{cli_esc}'\nfi\n"
        ));
    } else {
        script.push_str(&format!("'{cli_esc}'\n"));
    }
    script.push_str(&format!("exec '{zsh_esc}' -l -i\n"));
    script
}

fn check_cli_bootstrap_rule(cfg: &AppConfig, box_name: &str) -> Result<(), String> {
    let lines = read_ini_lines_auto(&cfg.ini_path())?;
    let required = normalize_rule_key(&format!("WriteFilePath={CLI_BOOTSTRAP_WRITE_PATH}"));
    for (start, end) in find_all_section_bounds(&lines, box_name) {
        if lines[start + 1..end].iter().any(|line| normalize_rule_key(line) == required) {
            return Ok(());
        }
    }
    Err("请先点击右上角「同步配置」，使 CLI 引导脚本隔离规则生效后再启动终端。".into())
}

#[derive(Default)]
struct PendingCliScript(Option<PathBuf>, #[allow(dead_code)] Vec<fs::File>);

impl Drop for PendingCliScript {
    fn drop(&mut self) {
        if let Some(host_script_path) = self.0.take() {
            let _ = fs::remove_file(&host_script_path);
        }
    }
}

fn is_generated_cli_script_name(name: &str) -> bool {
    name.strip_prefix("agentbox_cli_")
        .and_then(|s| s.strip_suffix(".sh"))
        .is_some_and(|hex| hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn cleanup_stale_cli_scripts(temp_dir: &Path) {
    use std::os::windows::fs::MetadataExt;
    let Ok(entries) = fs::read_dir(temp_dir) else {
        return;
    };
    let cutoff = std::time::Duration::from_secs(3600);
    let now = std::time::SystemTime::now();
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !is_generated_cli_script_name(&name_str) {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.is_file()
            && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && meta
                .modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age > cutoff)
        {
            let _ = fs::remove_file(&path);
            removed += 1;
            if removed >= 64 {
                break;
            }
        }
    }
}

fn lock_cli_temp_dir(box_user: &Path, temp_dir: &Path) -> Result<Vec<fs::File>, String> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let mut locks = Vec::new();
    let rel = temp_dir
        .strip_prefix(box_user)
        .map_err(|_| "安全拦截：沙盒临时目录越界。".to_string())?;
    let mut cur = box_user.to_path_buf();
    let mut parts = vec![cur.clone()];
    for comp in rel.components() {
        cur.push(comp);
        parts.push(cur.clone());
    }
    for part in parts {
        let f = OpenOptions::new()
            // `FILE_LIST_DIRECTORY` (data access) makes NTFS actually enforce the omission of
            // `FILE_SHARE_DELETE`, blocking delete/rename of the directory while locks are held.
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&part)
            .map_err(|e| format!("无法锁定沙盒临时目录：{e}"))?;
        let meta = f
            .metadata()
            .map_err(|e| format!("无法核验沙盒临时目录属性：{e}"))?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("安全拦截：沙盒临时目录含重解析点，已中止启动 CLI 终端。".to_string());
        }
        locks.push(f);
    }
    Ok(locks)
}

fn write_cli_bootstrap_script(
    box_user: &Path,
    user_home: &str,
    make_content: impl FnOnce(&str) -> String,
) -> Result<(String, PendingCliScript), String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

    let temp_rel = Path::new(r"AppData\Local\Temp");
    let temp_dir = box_user.join(temp_rel);
    let check_dir = || {
        if path_has_any_reparse_point_from_root(box_user)
            || path_has_reparse_point_between(box_user, &temp_dir)?
        {
            return Err("安全拦截：沙盒临时目录含重解析点，已中止启动 CLI 终端。".to_string());
        }
        Ok(())
    };
    check_dir()?;
    fs::create_dir_all(&temp_dir).map_err(|e| format!("无法创建沙盒 CLI 引导脚本目录: {e}"))?;
    let dir_locks = lock_cli_temp_dir(box_user, &temp_dir)?;
    cleanup_stale_cli_scripts(&temp_dir);
    let mut random = [0u8; 16];
    // SAFETY: the system RNG writes exactly the length of this stack buffer.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            random.as_mut_ptr(),
            random.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(format!("无法生成 CLI 引导脚本随机文件名：{status:#x}"));
    }
    let file_name = format!("agentbox_cli_{:032x}.sh", u128::from_le_bytes(random));
    let host_path = temp_dir.join(&file_name);
    let sandbox_win_path = Path::new(user_home).join(temp_rel).join(&file_name);
    let sandbox_posix_path = win_to_msys_posix_path(&sandbox_win_path);
    let content = make_content(&sandbox_posix_path);
    check_dir()?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&host_path)
        .map_err(|e| format!("创建沙盒 CLI 引导脚本失败: {e}"))?;
    // Keep ancestor directory locks held until launch submission completes in `launch_target_in_box`.
    let pending = PendingCliScript(Some(host_path), dir_locks);
    file.write_all(content.as_bytes())
        .map_err(|e| format!("写入沙盒 CLI 引导脚本失败: {e}"))?;
    let _ = file.sync_all();
    Ok((sandbox_posix_path, pending))
}

pub fn build_wt_zsh_target_args(
    box_name: &str,
    short_tag: &str,
    workdir: &Path,
    profile_guid: &str,
    script_posix: &str,
    zsh: &ZshLaunchSpec,
) -> Option<Vec<String>> {
    let title = format!("[{box_name}] {short_tag}");
    if workdir.to_string_lossy().contains([';', '\r', '\n', '\0']) {
        return None;
    }
    let workdir_win = normalize_windows_dir_path(&workdir.to_string_lossy());
    let mut args = vec![
        // Force a new WT window so global `windowingBehavior: "useExisting"` never attaches to host WT.
        "-w".to_string(),
        "new".to_string(),
        "new-tab".to_string(),
        // Bind a non-elevated profile explicitly so WT never prefix-matches an `elevate: true`
        // Zsh profile and never re-quotes the command via `elevate-shim.exe` (WT #12597).
        "-p".to_string(),
        profile_guid.to_string(),
        "-d".to_string(),
        workdir_win,
        "--title".to_string(),
        title,
        "--suppressApplicationTitle".to_string(),
        // End WT option parsing explicitly and pass a plain script path with no `-c`/quotes/`<`.
        "--".to_string(),
        zsh.exe.to_string_lossy().into_owned(),
    ];
    args.extend(bootstrap_prefix_args(zsh));
    args.push(script_posix.to_string());
    (!args.iter().any(|arg| arg.contains([';', '\r', '\n', '\0']))).then_some(args)
}

pub fn build_direct_zsh_target_args(script_posix: &str, zsh: &ZshLaunchSpec) -> Vec<String> {
    let mut args = bootstrap_prefix_args(zsh);
    args.push(script_posix.to_string());
    args
}

#[cfg(test)]
pub fn build_powershell_codex_login_command(
    box_name: &str,
    workdir: &Path,
    cli_exe: &Path,
    chrome_profile: Option<&str>,
) -> String {
    let box_esc = escape_ps_single_quoted(box_name);
    let workdir_esc = escape_ps_single_quoted(&workdir.to_string_lossy());
    let cli_esc = escape_ps_single_quoted(&cli_exe.to_string_lossy());
    let chrome_note = match chrome_profile.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => format!("绑定浏览器: Chrome ({})", escape_ps_single_quoted(p)),
        None => "绑定浏览器: 系统默认 Chrome".to_string(),
    };
    let ps_cmd = format!(
        "$Host.UI.RawUI.WindowTitle = '[{box_esc}] GPT 独立登录 (codex login)'; Set-Location -LiteralPath '{workdir_esc}'; Write-Host '正在沙盒 [{box_esc}] 内发起独立 GPT/Codex OAuth 登录（{chrome_note}）' -ForegroundColor Cyan; Write-Host '提示：若需使用其他账号/无痕窗口登录，可直接复制下方 auth.openai.com 链接到目标浏览器打开，回调 localhost:1455 仍会自动写入本沙盒。' -ForegroundColor DarkGray; & '{cli_esc}' login"
    );
    let mut utf16le = Vec::with_capacity(ps_cmd.len() * 2);
    for unit in ps_cmd.encode_utf16() {
        utf16le.extend_from_slice(&unit.to_le_bytes());
    }
    encode_base64(&utf16le)
}

pub const PREPARE_EXIT_OK: u8 = 0;
pub const PREPARE_PARTIAL_BASE: u8 = 100;
pub const PREPARE_BIT_CHROME_FAILED: u8 = 1 << 1;
pub const PREPARE_BIT_WINCRED_FAILED: u8 = 1 << 2;
pub const PREPARE_EXIT_LAUNCH_FAILED: u8 = 108;
pub const PREPARE_EXIT_NOT_IN_SANDBOX: u8 = 109;

#[derive(Debug, Clone, Default)]
pub struct PrepareBoxRequest {
    pub apply_chrome: bool,
    pub chrome_exe: String,
    pub chrome_profile: Option<String>,
    pub progids: Vec<String>,
    pub clear_wincred: Option<AntigravityIsolation>,
    pub clear_openai_wincred: bool,
    pub clear_openai_auth_files: bool,
    pub launch_exe: Option<String>,
    pub launch_args: Vec<String>,
    pub theme_vbs: Option<String>,
}

fn prepare_launch_error(req: &PrepareBoxRequest, bits: u8) -> Option<&'static str> {
    req.launch_exe.as_ref()?;
    if bits & PREPARE_BIT_WINCRED_FAILED != 0 {
        return Some("账号隔断失败，已阻止启动。请先点击右上角「同步配置」后重试。");
    }
    if req.chrome_profile.is_some() && bits & PREPARE_BIT_CHROME_FAILED != 0 {
        return Some("绑定 Chrome Profile 写入失败，已阻止启动。");
    }
    None
}

pub fn prepare_box_with_guard(in_sandbox: bool, req: &PrepareBoxRequest) -> u8 {
    if !in_sandbox {
        return PREPARE_EXIT_NOT_IN_SANDBOX;
    }

    let mut warn_bits: u8 = 0;
    if req.apply_chrome
        && apply_chrome_profile_in_current_process(
            &req.chrome_exe,
            req.chrome_profile.as_deref(),
            &req.progids,
        )
        .is_err()
    {
        warn_bits |= PREPARE_BIT_CHROME_FAILED;
    }

    if let Some(scope) = req.clear_wincred
        && winapi::tombstone_antigravity_wincred_in_sandbox(scope).is_err()
    {
        warn_bits |= PREPARE_BIT_WINCRED_FAILED;
    }
    if req.clear_openai_wincred && winapi::tombstone_openai_wincred_in_sandbox().is_err() {
        warn_bits |= PREPARE_BIT_WINCRED_FAILED;
    }

    if req.clear_openai_auth_files {
        let user_home = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty());
        match user_home {
            Some(home) => {
                if tombstone_openai_auth_files_with_guard(true, &home).is_err() {
                    warn_bits |= PREPARE_BIT_WINCRED_FAILED;
                }
            }
            None => {
                warn_bits |= PREPARE_BIT_WINCRED_FAILED;
            }
        }
    }

    if prepare_launch_error(req, warn_bits).is_some() {
        return PREPARE_PARTIAL_BASE + warn_bits;
    }
    if let Some(ref launch_exe) = req.launch_exe {
        let exe_trimmed = launch_exe.trim();
        if !exe_trimmed.is_empty() {
            let mut cmd = Command::new(exe_trimmed);
            cmd.args(&req.launch_args);
            if cmd.spawn().is_err() {
                return PREPARE_EXIT_LAUNCH_FAILED;
            }
            if let Some(ref vbs) = req.theme_vbs {
                let vbs_trimmed = vbs.trim();
                if !vbs_trimmed.is_empty() && Path::new(vbs_trimmed).exists() {
                    let _ = Command::new("wscript.exe")
                        .arg(vbs_trimmed)
                        .creation_flags(CREATE_NO_WINDOW)
                        .spawn();
                }
            }
        }
    }

    if warn_bits == 0 {
        PREPARE_EXIT_OK
    } else {
        PREPARE_PARTIAL_BASE + warn_bits
    }
}

pub fn prepare_box_in_current_process(req: &PrepareBoxRequest) -> u8 {
    prepare_box_with_guard(winapi::is_in_sandbox(), req)
}

fn spawn_in_box_prepare(
    cfg: &AppConfig,
    box_name: &str,
    req: &PrepareBoxRequest,
    timeout_ms: u64,
) -> Result<u8, String> {
    if !is_valid_box_name(box_name) {
        return Err(format!("非法沙盒名称: {box_name}"));
    }
    let start_exe = cfg.start_exe();
    if !start_exe.is_file() {
        return Err(format!("找不到 Start.exe: {}", start_exe.display()));
    }
    let self_exe =
        std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;

    let mut args = vec![
        format!("/box:{box_name}"),
        "/wait".to_string(),
        self_exe.to_string_lossy().into_owned(),
        "--action".to_string(),
        "prepare-box-in-box".to_string(),
    ];

    if req.apply_chrome {
        args.push("--apply-chrome".to_string());
        args.push("--chrome-b64".to_string());
        args.push(encode_base64(req.chrome_exe.as_bytes()));
        if let Some(ref prof) = req.chrome_profile {
            let p = prof.trim();
            if !p.is_empty() {
                args.push("--profile-b64".to_string());
                args.push(encode_base64(p.as_bytes()));
            }
        }
        if !req.progids.is_empty() {
            args.push("--progids".to_string());
            args.push(req.progids.join(","));
        }
    }

    if let Some(scope) = req.clear_wincred {
        args.push(match scope {
            AntigravityIsolation::Full => "--clear-wincred",
            AntigravityIsolation::UnifiedOnly => "--isolate-ag-unified",
        }.to_string());
    }
    if req.clear_openai_wincred {
        args.push("--clear-openai-wincred".to_string());
    }
    if req.clear_openai_auth_files {
        args.push("--clear-openai-auth-files".to_string());
    }

    if let Some(ref launch_exe) = req.launch_exe {
        let exe_trimmed = launch_exe.trim();
        if !exe_trimmed.is_empty() {
            args.push("--launch-exe".to_string());
            args.push(exe_trimmed.to_string());
            if let Some(ref vbs) = req.theme_vbs {
                let v = vbs.trim();
                if !v.is_empty() {
                    args.push("--theme-vbs".to_string());
                    args.push(v.to_string());
                }
            }
            if !req.launch_args.is_empty() {
                args.push("--".to_string());
                args.extend(req.launch_args.iter().cloned());
            }
        }
    }

    let mut child = Command::new(&start_exe)
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("在沙箱 [{box_name}] 内拉起预置启动器失败: {e}"))?;

    let code = wait_for_in_box_worker_code(&mut child, box_name, "沙盒预置启动器", timeout_ms)?
        .unwrap_or(-1);

    if code == PREPARE_EXIT_OK as i32 {
        Ok(0)
    } else if code >= PREPARE_PARTIAL_BASE as i32 && code <= (PREPARE_PARTIAL_BASE + 7) as i32 {
        let bits = (code - PREPARE_PARTIAL_BASE as i32) as u8;
        if let Some(err) = prepare_launch_error(req, bits) {
            return Err(err.into());
        }
        Ok(bits)
    } else if code == PREPARE_EXIT_LAUNCH_FAILED as i32 {
        Err(format!("在沙箱 [{box_name}] 内启动目标程序失败。"))
    } else if code == PREPARE_EXIT_NOT_IN_SANDBOX as i32 {
        Err(format!("安全保护：沙箱 [{box_name}] 预置启动器未处于沙盒环境，已中止。"))
    } else {
        Err(format!(
            "沙箱 [{box_name}] 内预置启动器执行失败 (退出码: {code})。"
        ))
    }
}

pub fn build_electron_gui_target_args(use_cdp: bool) -> Vec<String> {
    let mut args = vec!["--no-sandbox".to_string()];
    if use_cdp {
        args.push("--remote-debugging-port=0".to_string());
    }
    args
}

pub fn build_electron_gui_start_args(
    box_name: &str,
    exe_path: &Path,
    use_cdp: bool,
) -> Vec<String> {
    let mut args = vec![
        format!("/box:{box_name}"),
        exe_path.to_string_lossy().into_owned(),
    ];
    args.extend(build_electron_gui_target_args(use_cdp));
    args
}

/// Launches any configured target (`ag_agent`, `ag_ide`, `cursor`, `windsurf`, `claude_cli`, `codex_cli`, `gemini_cli`)
/// inside `box_name` via Sandboxie `Start.exe`.
fn should_clear_openai_wincred_on_launch(
    cfg: &AppConfig,
    box_name: &str,
    box_user: &Path,
    is_gpt_target: bool,
    bound_codex_profile: Option<&str>,
) -> bool {
    if box_user.join(OPENAI_WINCRED_TOMBSTONE_MARKER_FILE).is_file() {
        return false;
    }
    if is_gpt_target {
        return bound_codex_profile.is_some()
            || agents::probe_preset_account("codex", box_user).is_none();
    }
    cfg.is_agent_enabled("codex")
        && check_gpt_auth_isolation_error(cfg, box_name).is_none()
        && (bound_codex_profile.is_some()
            || agents::probe_preset_account("codex", box_user).is_none())
}

fn should_clear_openai_auth_files_on_launch(
    box_user: &Path,
    is_gpt_target: bool,
    bound_codex_profile: Option<&str>,
) -> bool {
    is_gpt_target
        && bound_codex_profile.is_none()
        && !box_user.join(OPENAI_AUTH_FILES_TOMBSTONE_MARKER_FILE).is_file()
        && agents::probe_preset_account("codex", box_user).is_none()
}

fn prepare_zsh_launch(
    cfg: &AppConfig,
    box_name: &str,
    box_user: &Path,
    spec: &agents::LaunchTargetSpec,
    cli_exe: &Path,
    workdir: &Path,
    launcher: CliTerminalLaunch,
) -> Result<(String, Vec<String>, PendingCliScript), String> {
    check_cli_bootstrap_rule(cfg, box_name)?;
    let (zsh, wt) = match launcher {
        CliTerminalLaunch::WtZsh { wt_exe, profile_guid, zsh } => (zsh, Some((wt_exe, profile_guid))),
        CliTerminalLaunch::DirectZsh(zsh) => (zsh, None),
    };
    let mut wt_target = None;
    let codex_home_posix = (spec.id == "codex_cli")
        .then(|| win_to_msys_posix_path(&Path::new(&cfg.user_home).join(".codex")));
    let (script, pending) = write_cli_bootstrap_script(box_user, &cfg.user_home, |path| {
        if let Some((exe, guid)) = wt
            && let Some(args) = build_wt_zsh_target_args(
                box_name, spec.short_tag, workdir, &guid, path, &zsh,
            )
        {
            wt_target = Some((exe, args));
        }
        let title = format!("[{box_name}] {}", spec.short_tag).replace([';', '\r', '\n'], " ");
        build_zsh_bootstrap_script(
            path,
            &title,
            workdir,
            cli_exe,
            &zsh,
            wt_target.is_none(),
            codex_home_posix.as_deref(),
        )
    })?;
    let (exe, args) = wt_target.unwrap_or_else(|| {
        let args = build_direct_zsh_target_args(&script, &zsh);
        (zsh.exe, args)
    });
    Ok((exe.to_string_lossy().into_owned(), args, pending))
}

pub fn launch_target_in_box(
    cfg: &AppConfig,
    box_name: &str,
    target_id: &str,
) -> Result<(String, bool), String> {
    if !is_valid_box_name(box_name) {
        return Err(format!("非法沙盒名称: {box_name}"));
    }
    let box_user = resolve_box_data_dir_best_effort(cfg, box_name).join(r"user\current");
    let clear_wincred = antigravity_launch_isolation(cfg, box_name, target_id, &box_user)?;
    let owning_preset = agents::preset_id_for_target(target_id);
    if let Some(pid) = owning_preset
        && pid != "antigravity"
        && let Some(err) = check_preset_auth_isolation_error(cfg, box_name, pid)
    {
        return Err(err);
    }
    let is_gpt_target = matches!(target_id, "gpt_desktop" | "codex_cli");
    let bound_codex_profile = cfg
        .get_box_codex_auth_profile(box_name)
        .map(|s| s.to_string());
    if !is_gpt_target
        && (cfg.is_agent_enabled("codex") || bound_codex_profile.is_some())
        && let Some(err) = check_gpt_auth_isolation_error(cfg, box_name)
    {
        return Err(err);
    }
    let start_exe = cfg.start_exe();
    if !start_exe.is_file() {
        return Err(format!("找不到 Start.exe: {}", start_exe.display()));
    }

    let spec = agents::get_target_spec(target_id)
        .ok_or_else(|| format!("未知启动目标: {target_id}"))?;
    let exe_path = cfg.resolve_target_exe(target_id).ok_or_else(|| {
        format!(
            "未在本机检测到 {} 的可执行文件，请前往「管理」页手动指定路径。",
            spec.label
        )
    })?;

    if matches!(spec.kind, TargetKind::ElectronGui { .. }) {
        let running = get_box_running_state(cfg, box_name);
        if let Some(err) = running.probe_error {
            return Err(format!(
                "无法确认沙箱 [{box_name}] 的运行状态（{err}），已阻止启动以防意外双开。"
            ));
        }
        if running.get(target_id).running {
            return Err(format!(
                "沙箱 [{box_name}] 中已在运行 {}，无需重复启动。",
                spec.label
            ));
        }
    }

    let chrome = cfg.chrome_exe.trim();
    let apply_chrome = is_safe_exe_path_str(chrome) && Path::new(chrome).is_file();

    if !apply_chrome && cfg.get_box_chrome_profile(box_name).is_some() {
        return Err("无法应用已绑定的 Chrome Profile，已阻止启动。请在「管理」核对 Chrome 路径。".into());
    }
    let mut preflight_warns: Vec<String> = Vec::new();
    if let Some(ref binding) = bound_codex_profile {
        if let Err(err) = apply_codex_auth_profile_to_box(cfg, box_name, Some(binding)) {
            return Err(format!("应用沙盒绑定的 Codex 认证档案失败：{err}"));
        }
        let shared_peers = find_codex_profile_shared_peers(cfg, binding, Some(box_name), false);
        if !shared_peers.is_empty() {
            preflight_warns.push(format!(
                "Codex 认证 [{binding}] 与 {} 共用，并发刷新 OAuth Token 可能互踢",
                shared_peers.join("、")
            ));
        }
    }

    let clear_openai_wincred = should_clear_openai_wincred_on_launch(
        cfg,
        box_name,
        &box_user,
        is_gpt_target,
        bound_codex_profile.as_deref(),
    );
    let clear_openai_auth_files = should_clear_openai_auth_files_on_launch(
        &box_user,
        is_gpt_target,
        bound_codex_profile.as_deref(),
    );

    let mut pending_script = PendingCliScript::default();
    let (launch_exe, launch_args, theme_vbs, is_gui) = match spec.kind {
        TargetKind::ElectronGui { supports_cdp_theme } => {
            let use_cdp = supports_cdp_theme && cfg.enable_cdp_theme_daemon;
            let theme_vbs = if use_cdp {
                let p = Path::new(&cfg.user_home)
                    .join(r".gemini\antigravity\theme-patch\AntigravityThemeDaemon.vbs");
                if p.exists() {
                    Some(p.to_string_lossy().into_owned())
                } else {
                    None
                }
            } else {
                None
            };
            (
                exe_path.to_string_lossy().into_owned(),
                build_electron_gui_target_args(use_cdp),
                theme_vbs,
                true,
            )
        }
        TargetKind::TerminalCli => {
            let workdir = cfg.cli_workdir_for_box(box_name);
            let lad = real_local_app_data_dir();
            let launcher = std::env::var_os("PATH")
                .and_then(|path| resolve_cli_terminal_launcher(lad.as_deref(), &path));
            match launcher {
                Some(launcher) => {
                    let (exe, args, pending) = prepare_zsh_launch(
                        cfg, box_name, &box_user, spec, &exe_path, &workdir, launcher,
                    )?;
                    pending_script = pending;
                    (exe, args, None, false)
                }
                None => {
                    let codex_home_win = (spec.id == "codex_cli")
                        .then(|| Path::new(&cfg.user_home).join(".codex").to_string_lossy().into_owned());
                    let encoded = build_powershell_cli_command(
                        box_name,
                        spec.short_tag,
                        &workdir,
                        &exe_path,
                        codex_home_win.as_deref(),
                    );
                    (
                        "powershell.exe".to_string(),
                        vec![
                            "-NoExit".to_string(),
                            "-EncodedCommand".to_string(),
                            encoded,
                        ],
                        None,
                        false,
                    )
                }
            }
        }
    };

    if apply_chrome || clear_wincred.is_some() || clear_openai_wincred || clear_openai_auth_files {
        let progids = if apply_chrome {
            chrome_profile_target_progids(&winapi::detect_url_progids())
        } else {
            Vec::new()
        };

        let req = PrepareBoxRequest {
            apply_chrome,
            chrome_exe: chrome.to_string(),
            chrome_profile: cfg.get_box_chrome_profile(box_name).map(|s| s.to_string()),
            progids,
            clear_wincred,
            clear_openai_wincred,
            clear_openai_auth_files,
            launch_exe: Some(launch_exe),
            launch_args,
            theme_vbs,
        };

        let warn_bits = spawn_in_box_prepare(cfg, box_name, &req, 6000)?;
        if (warn_bits & PREPARE_BIT_CHROME_FAILED) != 0 {
            preflight_warns.push("Chrome Profile 预写入失败".to_string());
        }
        if let Some(scope) = clear_wincred {
            if let Err(e) = record_antigravity_isolation(&box_user, scope) {
                preflight_warns.push(format!("隔断已完成，但保存本地标记失败：{e}"));
            }
        }
        if clear_openai_wincred {
            write_openai_wincred_tombstone_marker(&box_user);
        }
        if clear_openai_auth_files {
            write_openai_auth_files_tombstone_marker(&box_user);
        }
    } else if is_gui {
        let mut cmd = Command::new(&start_exe);
        cmd.arg(format!("/box:{box_name}"))
            .arg(&launch_exe)
            .args(&launch_args)
            .creation_flags(CREATE_NO_WINDOW);
        cmd.spawn()
            .map_err(|e| format!("启动 {} 失败: {e}", spec.label))?;

        if let Some(ref vbs) = theme_vbs {
            let _ = Command::new(&start_exe)
                .args([
                    format!("/box:{box_name}"),
                    "wscript.exe".to_string(),
                    vbs.clone(),
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
    } else {
        let mut cmd = Command::new(&start_exe);
        cmd.arg(format!("/box:{box_name}"))
            .arg(&launch_exe)
            .args(&launch_args);
        cmd.spawn()
            .map_err(|e| format!("在沙箱终端中启动 {} 失败: {e}", spec.label))?;
    }

    // After successful submission the bootstrap script deletes itself inside the sandbox.
    pending_script.0.take();
    let mut msg = if is_gui {
        format!("已在沙箱 [{box_name}] 中启动 {}。", spec.label)
    } else {
        format!("已向沙箱 [{box_name}] 提交 {} 终端启动请求。", spec.label)
    };
    if !preflight_warns.is_empty() {
        msg.push_str(&format!("（{}）", preflight_warns.join("；")));
    }
    Ok((msg, false))
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VaultCodexLoginSession {
    pub runner_box: String,
    pub login_chrome_profile: Option<String>,
    pub box_user_dir: PathBuf,
    pub auth_file_path: PathBuf,
    pub prev_auth_backup_path: Option<PathBuf>,
    pub started_at: u64,
    #[serde(skip)]
    pub status_note: String,
    #[serde(skip)]
    pub isolation_failed: bool,
}

pub fn login_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn remove_all_sections_by_name(lines: &mut Vec<String>, section: &str) {
    let mut bounds = find_all_section_bounds(lines, section);
    bounds.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
    for (start, end) in bounds {
        lines.drain(start..end);
    }
}

fn replace_temp_codex_login_section_in_lines(lines: &mut Vec<String>, spec_lines: &[String]) {
    remove_all_sections_by_name(lines, CODEX_LOGIN_BOX);
    remove_box_from_grouping(lines, CODEX_LOGIN_BOX);
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if !lines.is_empty() {
        lines.push(String::new());
    }
    lines.extend(spec_lines.iter().cloned());
    lines.push(String::new());
}

fn resolve_expected_temp_login_box_root(
    cfg: &AppConfig,
    ini_lines: &[String],
) -> Result<(String, PathBuf), String> {
    let u = cfg.user_home.trim().trim_end_matches('\\');
    if u.is_empty() || u.chars().any(|c| c.is_control()) {
        return Err("用户目录 (user_home) 为空或含非法字符，无法解析临时登录沙盒路径。".into());
    }
    let root_raw = extract_global_sandbox_root_dir(cfg, ini_lines)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| cfg.sandbox_root_dir.trim().to_string());
    let root_norm = normalize_windows_dir_path(&root_raw);
    if root_norm.is_empty() || !is_safe_closed_sandbox_root(&root_norm, cfg) {
        return Err(format!(
            "安全保护：沙盒根目录 ({root_raw}) 无法安全使用（可能为空、盘符根或与用户/系统目录重合）。"
        ));
    }
    let box_root = PathBuf::from(&root_norm).join(CODEX_LOGIN_BOX);
    Ok((root_norm, box_root))
}

fn read_codex_login_owner_record(cfg: &AppConfig) -> Option<CodexLoginBoxOwner> {
    let path = cfg.codex_login_owner_path();
    if path_has_any_reparse_point_from_root(&path) {
        return None;
    }
    let raw = fs::read(&path).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn write_codex_login_owner_record(
    cfg: &AppConfig,
    owner: &CodexLoginBoxOwner,
) -> Result<(), String> {
    let home = Path::new(cfg.user_home.trim());
    let bytes = serde_json::to_vec_pretty(owner)
        .map_err(|e| format!("序列化临时登录沙盒所有权记录失败: {e}"))?;
    write_file_atomic_checked(home, &cfg.codex_login_owner_path(), &bytes)
}

fn is_owned_codex_login_box(cfg: &AppConfig, lines: &[String]) -> bool {
    if cfg
        .managed_boxes
        .as_deref()
        .is_some_and(|list| list.iter().any(|b| is_internal_codex_login_box(b)))
        || cfg.get_box_chrome_profile(CODEX_LOGIN_BOX).is_some()
        || cfg.get_box_codex_auth_profile(CODEX_LOGIN_BOX).is_some()
    {
        return false;
    }
    let bounds = find_all_section_bounds(lines, CODEX_LOGIN_BOX);
    if bounds.len() != 1 {
        return false;
    }
    let (start, end) = bounds[0];
    let has_marker = lines[start + 1..end]
        .iter()
        .any(|l| l.trim().eq_ignore_ascii_case(CODEX_LOGIN_OWNER_MARKER));
    if !has_marker {
        return false;
    }
    let Ok((expected_root, expected_box_root)) = resolve_expected_temp_login_box_root(cfg, lines)
    else {
        return false;
    };
    let Some(owner) = read_codex_login_owner_record(cfg) else {
        return false;
    };
    owner.version == 1
        && owner.role == CODEX_LOGIN_OWNER_ROLE
        && owner.box_name.eq_ignore_ascii_case(CODEX_LOGIN_BOX)
        && owner.rule_version >= 1
        && norm_cmp_path_str(&owner.sandbox_root) == norm_cmp_path_str(&expected_root)
        && norm_cmp_path_str(&owner.box_root)
            == norm_cmp_path_str(&expected_box_root.to_string_lossy())
        && !path_has_any_reparse_point_from_root(&expected_box_root)
}

fn build_temp_codex_login_section_and_owner(
    cfg: &AppConfig,
    ini_lines: &[String],
) -> Result<(Vec<String>, CodexLoginBoxOwner), String> {
    let u = cfg.user_home.trim().trim_end_matches('\\');
    if u.is_empty() || u.chars().any(|c| c.is_control()) {
        return Err("用户目录 (user_home) 为空或含非法字符。".into());
    }
    let (sandbox_root, box_root) = resolve_expected_temp_login_box_root(cfg, ini_lines)?;
    let (closed_roots, unsafe_roots) =
        collect_sandbox_root_closed_rules_with_status(cfg, Some(ini_lines));
    if !unsafe_roots.is_empty() {
        return Err(format!(
            "安全保护：沙盒目录 ({}) 无法安全封闭，已拒绝创建临时登录沙盒。",
            unsafe_roots.join("、")
        ));
    }
    let box_root_str = box_root.to_string_lossy().into_owned();
    if !is_safe_ini_line(&box_root_str) {
        return Err("临时登录沙盒目录包含非法字符。".into());
    }
    let mut lines = vec![
        format!("[{CODEX_LOGIN_BOX}]"),
        CODEX_LOGIN_OWNER_MARKER.to_string(),
        "Enabled=y".to_string(),
        "ConfigLevel=10".to_string(),
        "BoxNameTitle=y".to_string(),
        format!("FileRootPath={box_root_str}"),
        "SeparateUserFolders=y".to_string(),
        "UseFileDeleteV2=y".to_string(),
        "UseRegDeleteV2=y".to_string(),
        "AutoRecover=n".to_string(),
        "AutoDelete=n".to_string(),
        "OriginalToken=n".to_string(),
        "DontOpenForBoxed=y".to_string(),
        "BlockNetworkFiles=y".to_string(),
        format!(r"WriteFilePath={u}\.codex"),
    ];
    for p in CREDENTIAL_PATHS {
        lines.push(format!("WriteFilePath={p}"));
    }
    for p in [
        r"%AppData%\Codex",
        r"%AppData%\ChatGPT",
        r"%AppData%\OpenAI",
        r"%LocalAppData%\OpenAI\Codex",
        r"%LocalAppData%\Packages\OpenAI.*",
    ] {
        lines.push(format!("WriteFilePath={p}"));
    }
    let mut seen_closed = HashSet::new();
    let mut push_closed = |rule: &str| {
        if is_safe_ini_line(rule) && seen_closed.insert(rule.to_ascii_lowercase()) {
            lines.push(format!("ClosedFilePath={rule}"));
        }
    };
    push_closed(AGENTBOX_LOCAL_DATA_CLOSED_RULE);
    for rule in &closed_roots {
        push_closed(rule);
    }
    for dir in crate::config::detect_mactype_dll_dirs() {
        if let Some(rule) = normalize_closed_dll_rule(&dir) {
            push_closed(&rule);
        }
    }
    if let Some(ini_read) = managed_sandboxie_ini_read_path(cfg) {
        if is_safe_ini_line(&ini_read) {
            lines.push(format!("ReadFilePath={ini_read}"));
        }
    }
    if let Some(cfg_read) = managed_agentbox_config_read_path(cfg) {
        if is_safe_ini_line(&cfg_read) {
            lines.push(format!("ReadFilePath={cfg_read}"));
        }
    }
    let owner = CodexLoginBoxOwner {
        version: 1,
        role: CODEX_LOGIN_OWNER_ROLE.to_string(),
        box_name: CODEX_LOGIN_BOX.to_string(),
        sandbox_root,
        box_root: box_root_str,
        rule_version: CODEX_LOGIN_RULE_VERSION,
    };
    Ok((lines, owner))
}

#[cfg(test)]
pub(crate) fn build_temp_codex_login_section_lines(
    cfg: &AppConfig,
    ini_lines: &[String],
) -> Result<Vec<String>, String> {
    build_temp_codex_login_section_and_owner(cfg, ini_lines).map(|(l, _)| l)
}

fn collect_inherited_sections_with_source(
    ini_lines: &[String],
    tpl_lines: &[String],
    seed_sections: &[&str],
) -> Vec<(String, bool)> {
    // Returns `(section_name, from_official_templates_ini)`
    let mut out = Vec::new();
    let mut seen_sec: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = Vec::new();
    let mut visited_tpl: HashSet<String> = HashSet::new();

    let mut push_from = |src: &[String], from_tpl: bool, name: &str, out: &mut Vec<(String, bool)>, queue: &mut Vec<String>| {
        if find_section_bounds(src, name).is_some()
            && seen_sec.insert(format!("{from_tpl}:{}", name.to_ascii_lowercase()))
        {
            out.push((name.to_string(), from_tpl));
            for tpl in section_referenced_templates(src, name) {
                queue.push(tpl);
            }
        }
    };

    push_from(ini_lines, false, "TemplateSettings", &mut out, &mut queue);
    push_from(tpl_lines, true, "DefaultTemplates", &mut out, &mut queue);
    for &sec in seed_sections {
        push_from(ini_lines, false, sec, &mut out, &mut queue);
    }

    while let Some(tpl) = queue.pop() {
        let key = tpl.to_ascii_lowercase();
        if !visited_tpl.insert(key) {
            continue;
        }
        let candidates = [
            format!("Template_{tpl}"),
            format!("Template_Local_{tpl}"),
            tpl.clone(),
        ];
        for cand in &candidates {
            push_from(ini_lines, false, cand, &mut out, &mut queue);
            if !tpl_lines.is_empty() {
                push_from(tpl_lines, true, cand, &mut out, &mut queue);
            }
        }
    }
    out
}

fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn ipc_rule_matches_protected_storage(raw_rule: &str) -> bool {
    let target = r"\rpc control\protected_storage";
    let norm = raw_rule
        .trim()
        .trim_start_matches('|')
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    if norm.is_empty() {
        return true;
    }
    if norm.contains('*') || norm.contains('?') {
        let trimmed_star = norm.trim_end_matches('*').trim_end_matches('\\');
        wildcard_matches(&norm, target)
            || (!trimmed_star.is_empty()
                && !trimmed_star.contains(['*', '?'])
                && is_same_or_ancestor_norm(trimmed_star, target))
    } else {
        overlaps_isolated_path(&norm, target)
    }
}

fn normalize_temp_login_key_path(raw_val: &str, u_norm: &str) -> Option<String> {
    let mut path = normalize_openkey_path_for_check(raw_val, u_norm)?;
    if let Some(rest) = path.strip_prefix(r"hkcr\") {
        path = format!(r"hkcu\software\classes\{rest}");
    } else if path == "hkcr" {
        path = r"hkcu\software\classes".to_string();
    } else if let Some(rest) = path.strip_prefix(r"hklm\software\classes\") {
        path = format!(r"hkcu\software\classes\{rest}");
    } else if path == r"hklm\software\classes" {
        path = r"hkcu\software\classes".to_string();
    }
    Some(path)
}

pub fn check_temp_codex_login_box_isolation_error(
    cfg: &AppConfig,
    lines: &[String],
) -> Option<String> {
    let u = cfg.user_home.trim().trim_end_matches('\\');
    if u.is_empty() || u.chars().any(|c| c.is_control()) {
        return Some("安全保护：用户目录 (user_home) 为空或含非法字符。".to_string());
    }
    let u_norm = u.replace('/', "\\").to_ascii_lowercase();
    let bounds = find_all_section_bounds(lines, CODEX_LOGIN_BOX);
    if bounds.len() != 1 {
        return Some("安全保护：临时登录沙盒配置段缺失或重复。".to_string());
    }
    let (b_start, b_end) = bounds[0];
    let box_slice = &lines[b_start + 1..b_end];

    let exact_codex_pipe = format!(r"|{u_norm}\.codex");
    for raw in box_slice {
        let trimmed = raw.trim();
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        let val_expanded = expand_sandboxie_path_for_check(val, &u_norm);
        let val_no_slash = val_expanded.trim_end_matches('\\');
        if matches!(
            key.as_str(),
            "breakoutprocess" | "openfilepath" | "openpipepath" | "normalfilepath" | "recoverfolder"
        ) {
            return Some(format!(
                "安全保护：临时登录沙盒禁止出现规则 {trimmed}。"
            ));
        }
        if key == "writefilepath" && val_no_slash == exact_codex_pipe {
            return Some(format!(
                "安全保护：临时登录沙盒禁止使用精确父目录规则 {trimmed}，必须整目录 Box-Only。"
            ));
        }
        if (matches!(
            key.as_str(),
            "autodelete"
                | "autorecover"
                | "originaltoken"
                | "userulespecificity"
                | "nosecurityisolation"
                | "opencredentials"
                | "openprotectedstorage"
        ) && is_truthy_ini_val(val))
        {
            return Some(format!("安全保护：临时登录沙盒禁止启用 {trimmed}。"));
        }
    }

    let protected_raw: Vec<String> = {
        let mut v = vec![format!(r"{u}\.codex")];
        v.extend(CREDENTIAL_PATHS.iter().map(|s| (*s).to_string()));
        v.extend(
            [
                r"%AppData%\Codex",
                r"%AppData%\ChatGPT",
                r"%AppData%\OpenAI",
                r"%LocalAppData%\OpenAI\Codex",
                r"%LocalAppData%\Packages\OpenAI.*",
            ]
            .into_iter()
            .map(String::from),
        );
        v
    };
    let protected_norm: Vec<String> = protected_raw
        .iter()
        .map(|p| expand_sandboxie_path_for_check(p, &u_norm))
        .collect();

    let mut key_targets: Vec<String> = vec![
        r"hkcu\software\agentbox".to_string(),
        r"hkcu\software\classes\http".to_string(),
        r"hkcu\software\classes\https".to_string(),
        r"hkcu\software\classes\chromehtml".to_string(),
    ];
    for pid in winapi::detect_url_progids() {
        let lower = format!(r"hkcu\software\classes\{}", pid.trim().to_ascii_lowercase());
        if !key_targets.contains(&lower) {
            key_targets.push(lower);
        }
    }

    let tpl_path = Path::new(cfg.sandboxie_dir.trim()).join("Templates.ini");
    let tpl_lines = read_ini_lines_auto(&tpl_path).unwrap_or_default();

    for (sec, from_tpl) in
        collect_inherited_sections_with_source(lines, &tpl_lines, &["GlobalSettings", CODEX_LOGIN_BOX])
    {
        let src = if from_tpl { &tpl_lines } else { lines };
        for (s_start, s_end) in find_all_section_bounds(src, &sec) {
            for l in &src[s_start + 1..s_end] {
                let trimmed = l.trim();
                let Some((k, rest)) = trimmed.split_once('=') else {
                    continue;
                };
                let key_trimmed = k.trim();
                let key = key_trimmed.to_ascii_lowercase();
                let value = rest.trim();
                let scope_tag = if from_tpl {
                    format!("Templates.ini:{sec}")
                } else {
                    sec.clone()
                };
                if (key == "template" && value.eq_ignore_ascii_case("OpenProtectedStorage"))
                    || (matches!(
                        key.as_str(),
                        "nosecurityisolation"
                            | "openprotectedstorage"
                            | "opencredentials"
                            | "userulespecificity"
                    ) && is_truthy_ini_val(value))
                    || (key == "openipcpath"
                        && ipc_rule_matches_protected_storage(&expand_sandboxie_path_for_check(
                            value, &u_norm,
                        )))
                {
                    return Some(format!(
                        "安全保护：[{scope_tag}] 中的 {trimmed} 与临时登录沙盒隔离冲突。"
                    ));
                }
                if key == "openkeypath" {
                    let conflicts = match normalize_temp_login_key_path(value, &u_norm) {
                        None => !from_tpl,
                        Some(path) => {
                            (!from_tpl && has_unexpanded_env_var(&path))
                                || key_targets
                                    .iter()
                                    .any(|target| overlaps_isolated_path(&path, target))
                        }
                    };
                    if conflicts {
                        return Some(format!(
                            "安全保护：[{scope_tag}] 中的 {trimmed} 与临时登录沙盒注册表/URL 路由冲突。"
                        ));
                    }
                }
                if matches!(
                    key.as_str(),
                    "openfilepath" | "openpipepath" | "normalfilepath" | "readfilepath"
                ) {
                    let path = expand_sandboxie_path_for_check(rest, &u_norm);
                    let drive_root = is_unscoped_bare_drive_root(
                        &normalize_windows_dir_path(path.trim_end_matches('*')),
                    );
                    let is_wildcard_all = path == "*" || path == r"\*";
                    let is_mup = path.starts_with(r"\device\mup");
                    let is_harddisk = path.starts_with(r"\device\harddisk");
                    let bad_env = !from_tpl && has_unexpanded_env_var(&path);
                    let overlaps_prot = protected_norm
                        .iter()
                        .any(|target| overlaps_isolated_path(&path, target));
                    if drive_root
                        || is_wildcard_all
                        || is_mup
                        || is_harddisk
                        || bad_env
                        || overlaps_prot
                    {
                        return Some(format!(
                            "安全保护：[{scope_tag}] 中的 {key_trimmed} 规则（{trimmed}）破坏临时登录沙盒隔离。"
                        ));
                    }
                }
            }
        }
    }
    None
}

pub fn inspect_temp_codex_login_box(
    cfg: &AppConfig,
    ini_lines_opt: Option<&[String]>,
) -> TempCodexLoginBoxStatus {
    let owned_lines;
    let lines = match ini_lines_opt {
        Some(l) => l,
        None => match read_ini_lines_auto(&cfg.ini_path()) {
            Ok(l) => {
                owned_lines = l;
                &owned_lines
            }
            Err(e) => {
                return TempCodexLoginBoxStatus::Unsafe(format!("无法读取 Sandboxie.ini: {e}"));
            }
        },
    };
    let bounds = find_all_section_bounds(lines, CODEX_LOGIN_BOX);
    let in_managed_or_bound = cfg
        .managed_boxes
        .as_deref()
        .is_some_and(|list| list.iter().any(|b| is_internal_codex_login_box(b)))
        || cfg.get_box_chrome_profile(CODEX_LOGIN_BOX).is_some()
        || cfg.get_box_codex_auth_profile(CODEX_LOGIN_BOX).is_some();
    if in_managed_or_bound {
        return TempCodexLoginBoxStatus::OwnershipConflict(
            "内部保留名 AgentBox_CodexLogin 被写入托管名单或绑定配置，已拒绝接管。".to_string(),
        );
    }
    if bounds.len() > 1 {
        return TempCodexLoginBoxStatus::OwnershipConflict(
            "Sandboxie.ini 中存在重复的 [AgentBox_CodexLogin] 配置段，请人工排查。".to_string(),
        );
    }
    let expected_root_res = resolve_expected_temp_login_box_root(cfg, lines);
    if bounds.is_empty() {
        if let Ok((_, ref box_root)) = expected_root_res {
            if box_root.exists() {
                return TempCodexLoginBoxStatus::OwnershipConflict(format!(
                    "物理目录 {} 已存在但缺少受管配置段与所有权记录，已拒绝自动接管或清空。",
                    box_root.display()
                ));
            }
        }
        return TempCodexLoginBoxStatus::Missing;
    }
    if !is_owned_codex_login_box(cfg, lines) {
        return TempCodexLoginBoxStatus::OwnershipConflict(
            "检测到同名的 [AgentBox_CodexLogin] 段但缺少有效 AgentBox 所有权证明，已拒绝接管或覆盖。"
                .to_string(),
        );
    }
    let (expected_lines, _) = match build_temp_codex_login_section_and_owner(cfg, lines) {
        Ok(pair) => pair,
        Err(e) => return TempCodexLoginBoxStatus::Unsafe(e),
    };
    if let Some(err) = check_temp_codex_login_box_isolation_error(cfg, lines) {
        return TempCodexLoginBoxStatus::Unsafe(err);
    }
    let (start, end) = bounds[0];
    let present: HashSet<String> = lines[start + 1..end]
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(normalize_rule_key)
        .collect();
    for req in &expected_lines[1..] {
        let t = req.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if !present.contains(&normalize_rule_key(t)) {
            return TempCodexLoginBoxStatus::Outdated(format!("缺少或已变更规则：{t}"));
        }
    }
    if let Some(owner) = read_codex_login_owner_record(cfg) {
        if owner.rule_version < CODEX_LOGIN_RULE_VERSION {
            return TempCodexLoginBoxStatus::Outdated("临时登录沙盒规则版本已升级。".to_string());
        }
    }
    TempCodexLoginBoxStatus::Ready
}

pub(crate) fn ensure_temp_codex_login_box_with_ops(
    cfg: &AppConfig,
    ops: &dyn BoxRuntimeOps,
) -> Result<Option<String>, String> {
    let ini_path = cfg.ini_path();
    if !ini_path.exists() {
        return Err(format!("找不到 Sandboxie.ini: {}", ini_path.display()));
    }
    let mut lines = read_ini_lines_auto(&ini_path)?;
    if let TempCodexLoginBoxStatus::OwnershipConflict(msg) =
        inspect_temp_codex_login_box(cfg, Some(&lines))
    {
        return Err(msg);
    }
    let (spec_lines, owner) = build_temp_codex_login_section_and_owner(cfg, &lines)?;
    let _backup = backup_ini_timestamped(&ini_path)?;
    replace_temp_codex_login_section_in_lines(&mut lines, &spec_lines);
    write_ini_lines_atomic(&ini_path, &lines)?;
    write_codex_login_owner_record(cfg, &owner)?;
    Ok(ops.reload(cfg).err())
}

pub fn ensure_temp_codex_login_box(cfg: &AppConfig) -> Result<Option<String>, String> {
    ensure_temp_codex_login_box_with_ops(cfg, &RealStartExeOps)
}

fn remove_dir_tree_no_follow(root: &Path, expected_exact_dir: &Path) -> Result<(), String> {
    if norm_cmp_path_str(&root.to_string_lossy())
        != norm_cmp_path_str(&expected_exact_dir.to_string_lossy())
    {
        return Err("安全拦截：待清理目录与预期精确路径不一致。".to_string());
    }
    // Check existing ancestors and root for reparse points BEFORE treating NotFound as success.
    if path_has_any_reparse_point_from_root(root) {
        return Err(format!(
            "安全拦截：待清理目录或其祖先目录含重解析点 ({})",
            root.display()
        ));
    }
    match fs::symlink_metadata(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("读取目录元数据失败 ({}): {e}", root.display())),
        Ok(meta) => {
            if is_reparse_point_or_symlink(&meta) {
                return Err(format!("安全拦截：待清理根目录含重解析点 ({})", root.display()));
            }
            if !meta.is_dir() {
                return Err(format!("安全拦截：待清理路径不是目录 ({})", root.display()));
            }
        }
    }

    const RETRY_BACKOFF_MS: [u64; 4] = [100, 200, 400, 800];
    let deadline = Instant::now() + Duration::from_millis(4000);

    fn delete_entry_with_retry(
        path: &Path,
        expect_dir: bool,
        deadline: Instant,
    ) -> Result<(), String> {
        let mut re_enumerated = false;
        let mut attempt = 0usize;
        loop {
            match winapi::delete_file_or_empty_dir_no_follow(path, expect_dir) {
                Ok(()) => return Ok(()),
                Err(winapi::SafeDeleteError::NotFound) => {
                    if path_has_any_reparse_point_from_root(path) {
                        return Err(format!(
                            "安全拦截：目标路径或其祖先目录出现重解析点 ({})",
                            path.display()
                        ));
                    }
                    return Ok(());
                }
                Err(winapi::SafeDeleteError::Security(msg)) => return Err(msg),
                Err(winapi::SafeDeleteError::Io(e)) => {
                    let raw = e.raw_os_error();
                    if expect_dir && raw == Some(145) && !re_enumerated {
                        re_enumerated = true;
                        if path_has_any_reparse_point_from_root(path) {
                            return Err(format!(
                                "安全拦截：目录或其祖先目录含重解析点 ({})",
                                path.display()
                            ));
                        }
                        walk_delete_children(path, deadline)?;
                        continue;
                    }
                    let transient = matches!(raw, Some(5 | 32 | 33));
                    if transient && attempt < RETRY_BACKOFF_MS.len() {
                        let now = Instant::now();
                        if now < deadline {
                            let rem = deadline.duration_since(now);
                            let wait = Duration::from_millis(RETRY_BACKOFF_MS[attempt]).min(rem);
                            thread::sleep(wait);
                            attempt += 1;
                            continue;
                        }
                    }
                    let kind = if expect_dir { "目录" } else { "文件" };
                    return Err(format!("删除{kind}失败 ({}): {e}", path.display()));
                }
            }
        }
    }

    fn walk_delete_children(dir: &Path, deadline: Instant) -> Result<(), String> {
        // Collect paths inside a scoped block so the directory enumeration handle is dropped
        // before deleting any child or the directory itself.
        let children: Vec<(PathBuf, bool)> = {
            let entries = fs::read_dir(dir)
                .map_err(|e| format!("枚举目录失败 ({}): {e}", dir.display()))?;
            let mut out = Vec::new();
            for entry_res in entries {
                let entry = entry_res.map_err(|e| format!("读取目录项失败: {e}"))?;
                let path = entry.path();
                let meta = match fs::symlink_metadata(&path) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(format!("读取路径元数据失败 ({}): {e}", path.display())),
                    Ok(m) => m,
                };
                if is_reparse_point_or_symlink(&meta) {
                    return Err(format!(
                        "安全拦截：目录树内包含符号链接/Junction ({})，已中止清理。",
                        path.display()
                    ));
                }
                out.push((path, meta.is_dir()));
            }
            out
        };

        for (path, is_dir) in children {
            if is_dir {
                walk_delete(&path, deadline)?;
            } else {
                delete_entry_with_retry(&path, false, deadline)?;
            }
        }
        Ok(())
    }

    fn walk_delete(dir: &Path, deadline: Instant) -> Result<(), String> {
        walk_delete_children(dir, deadline)?;
        delete_entry_with_retry(dir, true, deadline)
    }

    walk_delete(root, deadline)?;

    let verify_deadline = deadline.min(Instant::now() + Duration::from_millis(500));
    loop {
        match fs::symlink_metadata(root) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(format!(
                    "验证目录清理结果失败 ({}): {e}",
                    root.display()
                ));
            }
            Ok(_) => {
                if Instant::now() < verify_deadline {
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
                return Err(format!("清理后目录仍然存在：{}", root.display()));
            }
        }
    }
}

pub(crate) fn clear_temp_codex_login_box_with_ops(
    cfg: &AppConfig,
    ini_lines_opt: Option<&[String]>,
    expected_box_root: &Path,
    ops: &dyn BoxRuntimeOps,
) -> Result<(), String> {
    let owned_lines;
    let lines = match ini_lines_opt {
        Some(l) => l,
        None => {
            owned_lines = read_ini_lines_auto(&cfg.ini_path())?;
            &owned_lines
        }
    };
    if !is_owned_codex_login_box(cfg, lines) {
        return Err("安全拦截：临时登录沙盒缺少有效所有权证明，已拒绝销毁物理目录。".to_string());
    }
    let (_, actual_box_root) = resolve_expected_temp_login_box_root(cfg, lines)?;
    if norm_cmp_path_str(&actual_box_root.to_string_lossy())
        != norm_cmp_path_str(&expected_box_root.to_string_lossy())
    {
        return Err("安全拦截：临时登录沙盒物理目录与当前配置不一致，已拒绝销毁。".to_string());
    }
    match ops.probe_pids(cfg, CODEX_LOGIN_BOX) {
        BoxPidProbe::Stopped => {}
        BoxPidProbe::Running { .. } => {
            match stop_box_and_wait_with_ops(cfg, CODEX_LOGIN_BOX, 4000, ops) {
                StopBoxOutcome::Stopped => {}
                StopBoxOutcome::StillRunning => {
                    return Err(
                        "临时登录沙盒仍有进程在运行，请关闭登录终端后重试清理。".to_string(),
                    );
                }
                StopBoxOutcome::ProbeFailed(err) => {
                    return Err(format!("停止临时登录沙盒后无法确认状态：{err}"));
                }
            }
        }
        BoxPidProbe::Unknown(err) => {
            return Err(format!(
                "无法确认临时登录沙盒运行状态（{err}），已中止清理。"
            ));
        }
    }
    remove_dir_tree_no_follow(&actual_box_root, &actual_box_root)
}

pub fn is_valid_login_session_id(id: &str) -> bool {
    (8..=80).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn generate_login_session_id() -> String {
    let ts = login_timestamp();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    let pid = std::process::id();
    let seq = winapi::unique_temp_path(Path::new("s"))
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|s| s.rsplit('.').next())
        .unwrap_or("0")
        .to_string();
    format!("{ts}-{pid}-{nanos:08x}-{seq}")
}

pub fn clean_temp_codex_login_browser_dir(
    cfg: &AppConfig,
    session_id: &str,
) -> Result<(), String> {
    if !is_valid_login_session_id(session_id) {
        return Err(format!("非法登录会话 ID: {session_id}"));
    }
    let root = cfg.codex_login_browser_root();
    if path_has_any_reparse_point_from_root(&root) {
        return Err(format!(
            "安全拦截：临时浏览器根目录包含重解析点 ({})",
            root.display()
        ));
    }
    let dir = root.join(session_id);
    remove_dir_tree_no_follow(&dir, &dir)
}

/// Best-effort cleanup of stale temporary Chrome directories under `codex_login_browser\`.
/// Skips `keep_session_id`, directories still locked by an open browser window, and any entry
/// containing reparse points (never follows symlinks/junctions).
pub fn sweep_stale_temp_login_browser_dirs(cfg: &AppConfig, keep_session_id: Option<&str>) {
    let root = cfg.codex_login_browser_root();
    if path_has_any_reparse_point_from_root(&root) {
        return;
    }
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_valid_login_session_id(&name) {
            continue;
        }
        if keep_session_id.is_some_and(|k| k.eq_ignore_ascii_case(&name)) {
            continue;
        }
        let dir = entry.path();
        if fs::symlink_metadata(&dir)
            .map(|m| m.is_dir() && !is_reparse_point_or_symlink(&m))
            .unwrap_or(false)
        {
            let _ = remove_dir_tree_no_follow(&dir, &dir);
        }
    }
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16)?;
                let lo = (bytes[i + 2] as char).to_digit(16)?;
                out.push(((hi << 4) | lo) as u8);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Strict allowlist check for OpenAI Codex OAuth browser authorization URLs forwarded out of
/// `AgentBox_CodexLogin`.
pub fn validate_codex_oauth_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_CODEX_OAUTH_URL_LEN
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\'))
    {
        return Err("拒绝无效或含非法字符的 OAuth 授权 URL。".to_string());
    }
    let Some(after_scheme) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("HTTPS://"))
    else {
        return Err("OAuth 授权链接必须使用 HTTPS。".to_string());
    };
    let auth_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..auth_end];
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return Err("OAuth 授权链接域名格式不安全。".to_string());
    }
    let host_lower = authority.to_ascii_lowercase();
    if !matches!(host_lower.as_str(), "auth.openai.com" | "chatgpt.com") {
        return Err(format!("拒绝非 OpenAI 官方授权域名: {authority}"));
    }
    let rest = &after_scheme[auth_end..];
    let Some((_, query_with_frag)) = rest.split_once('?') else {
        return Err("OAuth 授权链接缺少查询参数。".to_string());
    };
    let query = query_with_frag.split('#').next().unwrap_or("");
    let mut redirect_uri: Option<String> = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "redirect_uri"
        {
            redirect_uri = percent_decode_utf8(v);
            break;
        }
    }
    let Some(redir) = redirect_uri else {
        return Err("OAuth 授权链接缺少有效的 redirect_uri。".to_string());
    };
    let redir_lower = redir.to_ascii_lowercase();
    let Some(after_cb) = redir_lower
        .strip_prefix("http://localhost:")
        .or_else(|| redir_lower.strip_prefix("http://127.0.0.1:"))
    else {
        return Err("OAuth redirect_uri 必须指向本机 localhost/127.0.0.1 回调。".to_string());
    };
    let Some((port_str, path)) = after_cb.split_once('/') else {
        return Err("OAuth redirect_uri 缺少回调路径。".to_string());
    };
    let port: u16 = port_str
        .parse()
        .map_err(|_| "OAuth redirect_uri 回调端口无效。".to_string())?;
    if port < 1024 || !path.eq_ignore_ascii_case("auth/callback") {
        return Err("OAuth redirect_uri 回调路径或端口不符合预期。".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn build_temp_codex_login_command(cli_exe: &Path, codex_home: &Path) -> String {
    let home_esc = escape_ps_single_quoted(&codex_home.to_string_lossy());
    let cli_esc = escape_ps_single_quoted(&cli_exe.to_string_lossy());
    let ps_cmd = format!(
        "$Host.UI.RawUI.WindowTitle = '[临时隔离登录] Codex OAuth 登录'; \
         $env:CODEX_HOME = '{home_esc}'; \
         Remove-Item Env:OPENAI_API_KEY,Env:CODEX_ACCESS_TOKEN,Env:OPENAI_FEDERATION_RULE_ID,Env:OPENAI_IDENTITY_TOKEN_FILE -ErrorAction SilentlyContinue; \
         New-Item -ItemType Directory -Force -Path '{home_esc}' | Out-Null; \
         Set-Location -LiteralPath '{home_esc}'; \
         Write-Host '正在独立临时沙盒 [{CODEX_LOGIN_BOX}] 中执行 Codex 登录（不绑定已有工作沙盒或 Chrome Profile）。' -ForegroundColor Cyan; \
         Write-Host '授权链接将自动交由宿主机打开；也可直接复制下方 auth.openai.com 链接手动打开。' -ForegroundColor DarkGray; \
         & '{cli_esc}' -c 'cli_auth_credentials_store=file' login"
    );
    let mut utf16le = Vec::with_capacity(ps_cmd.len() * 2);
    for unit in ps_cmd.encode_utf16() {
        utf16le.extend_from_slice(&unit.to_le_bytes());
    }
    encode_base64(&utf16le)
}

pub fn prepare_temp_codex_login_with_guard(
    current_box: Option<&str>,
    session_id: &str,
    progids: &[String],
    launch_exe: &str,
    launch_args: &[String],
) -> u8 {
    if !current_box.is_some_and(is_internal_codex_login_box) {
        return PREPARE_EXIT_NOT_IN_SANDBOX;
    }
    if !is_valid_login_session_id(session_id) {
        return PREPARE_EXIT_LAUNCH_FAILED;
    }
    if winapi::set_hkcu_named_str(AGENTBOX_REG_KEY, SANDBOX_CODEX_LOGIN_SESSION_VAL, session_id)
        .is_err()
    {
        return PREPARE_PARTIAL_BASE | PREPARE_BIT_CHROME_FAILED;
    }
    let handler_exe = match std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(|s| s.trim().to_string()))
        .filter(|s| is_safe_exe_path_str(s) && Path::new(s).is_file())
    {
        Some(p) => p,
        None => return PREPARE_PARTIAL_BASE | PREPARE_BIT_CHROME_FAILED,
    };
    let cmd_val = sandbox_url_handler_command_value(&handler_exe);
    for pid in chrome_profile_target_progids(progids) {
        let subkey = format!(r"{pid}\shell\open\command");
        if winapi::set_sandbox_classes_default_str(&subkey, &cmd_val).is_err() {
            return PREPARE_PARTIAL_BASE | PREPARE_BIT_CHROME_FAILED;
        }
    }
    if let Some(user_profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        let _ = fs::create_dir_all(user_profile.join(".codex"));
    }
    let exe_trimmed = launch_exe.trim();
    if exe_trimmed.is_empty() {
        return PREPARE_EXIT_LAUNCH_FAILED;
    }
    let mut cmd = Command::new(exe_trimmed);
    cmd.args(launch_args);
    if cmd.spawn().is_err() {
        return PREPARE_EXIT_LAUNCH_FAILED;
    }
    PREPARE_EXIT_OK
}

pub fn prepare_temp_codex_login_in_current_process(
    session_id: &str,
    progids: &[String],
    launch_exe: &str,
    launch_args: &[String],
) -> u8 {
    let cur_box = winapi::current_sandbox_name();
    prepare_temp_codex_login_with_guard(
        cur_box.as_deref(),
        session_id,
        progids,
        launch_exe,
        launch_args,
    )
}

pub fn handle_temp_codex_login_url_with_guard(
    current_box: Option<&str>,
    user_root: &Path,
    session_id: &str,
    url: &str,
) -> Result<(), String> {
    if !current_box.is_some_and(is_internal_codex_login_box) {
        return Err("安全保护：临时登录 URL 路由仅允许在 AgentBox_CodexLogin 内执行。".to_string());
    }
    if !is_valid_login_session_id(session_id) {
        return Err("安全保护：临时登录会话 ID 无效。".to_string());
    }
    let clean_url = validate_codex_oauth_url(url)?;
    let target = user_root
        .join(OAUTH_REQUEST_REL_DIR)
        .join(session_id)
        .join(OAUTH_REQUEST_FILE_NAME);
    let payload = serde_json::json!({
        "version": 1,
        "sessionId": session_id,
        "url": clean_url,
    });
    let bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    write_file_atomic_checked(user_root, &target, &bytes)
}

pub fn handle_temp_codex_login_url_in_sandbox(url: &str) -> Result<(), String> {
    let cur_box = winapi::current_sandbox_name();
    let session_id = winapi::read_hkcu_named_str(AGENTBOX_REG_KEY, SANDBOX_CODEX_LOGIN_SESSION_VAL)
        .ok_or_else(|| "找不到临时登录会话 ID。".to_string())?;
    let user_root = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .ok_or_else(|| "找不到 USERPROFILE 环境变量。".to_string())?;
    handle_temp_codex_login_url_with_guard(cur_box.as_deref(), &user_root, session_id.trim(), url)
}

pub fn read_temp_codex_login_oauth_url(
    cfg: &AppConfig,
    session: &TempCodexLoginSession,
) -> Result<Option<String>, String> {
    if !is_valid_login_session_id(&session.session_id) {
        return Err("非法临时登录会话 ID。".to_string());
    }
    let lines = read_ini_lines_auto(&cfg.ini_path())?;
    let (_, box_root) = resolve_expected_temp_login_box_root(cfg, &lines)?;
    let box_user = box_root.join("user").join("current");
    let path = box_user
        .join(OAUTH_REQUEST_REL_DIR)
        .join(&session.session_id)
        .join(OAUTH_REQUEST_FILE_NAME);
    if path_has_reparse_point_between(&box_user, &path)? {
        return Err("安全拦截：oauth-request.json 路径含重解析点。".to_string());
    }
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("读取 OAuth 请求元数据失败：{e}")),
        Ok(m) => m,
    };
    if !meta.is_file() || is_reparse_point_or_symlink(&meta) || meta.len() > MAX_OAUTH_REQUEST_BYTES
    {
        return Err("安全拦截：oauth-request.json 文件类型或大小异常。".to_string());
    }
    let raw = fs::read(&path).map_err(|e| format!("读取 OAuth 请求失败：{e}"))?;
    let v: serde_json::Value =
        serde_json::from_slice(&raw).map_err(|e| format!("解析 OAuth 请求失败：{e}"))?;
    let version = v.get("version").and_then(|x| x.as_u64()).unwrap_or(0);
    let sid = v.get("sessionId").and_then(|x| x.as_str()).unwrap_or("");
    let url = v.get("url").and_then(|x| x.as_str()).unwrap_or("");
    if version != 1 || sid != session.session_id {
        return Err("OAuth 请求会话不匹配。".to_string());
    }
    validate_codex_oauth_url(url).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserLaunchPlan {
    Chrome { exe: String, args: Vec<String> },
    SystemDefault { url: String },
}

pub fn build_temp_login_browser_launch(
    cfg: &AppConfig,
    session_id: &str,
    browser: &CodexLoginBrowser,
    url: &str,
) -> Result<BrowserLaunchPlan, String> {
    if !is_valid_login_session_id(session_id) {
        return Err("非法临时登录会话 ID。".to_string());
    }
    let clean_url = validate_codex_oauth_url(url)?;
    match browser {
        CodexLoginBrowser::SystemDefault => Ok(BrowserLaunchPlan::SystemDefault { url: clean_url }),
        CodexLoginBrowser::TemporaryChrome => {
            let chrome = cfg.chrome_exe.trim();
            if !is_safe_exe_path_str(chrome) || !Path::new(chrome).is_file() {
                return Err(
                    "未检测到 Chrome 可执行文件，无法启动「独立临时窗口」。请在「管理」页指定 Chrome 路径，或改选「系统默认浏览器」。"
                        .to_string(),
                );
            }
            let root = cfg.codex_login_browser_root();
            if path_has_any_reparse_point_from_root(&root) {
                return Err("安全拦截：临时浏览器目录包含重解析点。".to_string());
            }
            let dir = root.join(session_id);
            Ok(BrowserLaunchPlan::Chrome {
                exe: chrome.to_string(),
                args: vec![
                    format!("--user-data-dir={}", dir.display()),
                    "--incognito".to_string(),
                    "--no-first-run".to_string(),
                    "--no-default-browser-check".to_string(),
                    "--new-window".to_string(),
                    "--".to_string(),
                    clean_url,
                ],
            })
        }
        CodexLoginBrowser::ChromeProfile(prof) => {
            let chrome = cfg.chrome_exe.trim();
            if !is_safe_exe_path_str(chrome) || !Path::new(chrome).is_file() {
                return Err(
                    "未检测到 Chrome 可执行文件，无法打开指定 Profile。请在「管理」页指定 Chrome 路径。"
                        .to_string(),
                );
            }
            let p = prof.trim();
            if !is_valid_chrome_profile_dir(p) {
                return Err(format!("非法 Chrome Profile 目录名: {p}"));
            }
            Ok(BrowserLaunchPlan::Chrome {
                exe: chrome.to_string(),
                args: vec![
                    format!("--profile-directory={p}"),
                    "--new-window".to_string(),
                    "--".to_string(),
                    clean_url,
                ],
            })
        }
    }
}

pub fn launch_temp_login_browser(
    cfg: &AppConfig,
    session_id: &str,
    browser: &CodexLoginBrowser,
    url: &str,
) -> Result<(), String> {
    let plan = build_temp_login_browser_launch(cfg, session_id, browser, url)?;
    match plan {
        BrowserLaunchPlan::SystemDefault { url } => winapi::open_http_url_via_shell(&url),
        BrowserLaunchPlan::Chrome { exe, args } => {
            if matches!(browser, CodexLoginBrowser::TemporaryChrome) {
                let root = cfg.codex_login_browser_root();
                let dir = root.join(session_id);
                fs::create_dir_all(&dir)
                    .map_err(|e| format!("创建临时 Chrome 数据目录失败：{e}"))?;
                if path_has_any_reparse_point_from_root(&dir) {
                    return Err("安全拦截：临时 Chrome 数据目录含重解析点。".to_string());
                }
            }
            Command::new(&exe)
                .args(&args)
                .spawn()
                .map_err(|e| format!("启动登录浏览器失败：{e}"))?;
            Ok(())
        }
    }
}

fn pending_login_path(cfg: &AppConfig) -> PathBuf {
    cfg.pending_vault_codex_login_path()
}

fn login_backup_path(cfg: &AppConfig) -> PathBuf {
    cfg.codex_auth_profiles_dir().join("pending_login.bak")
}

fn validate_login_session(cfg: &AppConfig, session: &VaultCodexLoginSession) -> Result<(), String> {
    if cfg.user_home.trim().is_empty()
        || !is_valid_box_name(&session.runner_box)
        || !cfg.is_box_managed(&session.runner_box)
        || session.box_user_dir != resolve_box_data_dir_best_effort(cfg, &session.runner_box).join("user").join("current")
        || session.auth_file_path != session.box_user_dir.join(".codex").join("auth.json")
        || session.prev_auth_backup_path.as_ref().is_some_and(|p| p != &login_backup_path(cfg))
        || path_has_any_reparse_point_from_root(&session.auth_file_path)
        || path_has_any_reparse_point_from_root(&login_backup_path(cfg))
        || path_has_any_reparse_point_from_root(&pending_login_path(cfg))
    {
        return Err("登录恢复记录与当前托管沙盒或本地路径不符，已停止操作。".into());
    }
    Ok(())
}

fn validate_temp_login_session(
    cfg: &AppConfig,
    session: &TempCodexLoginSession,
) -> Result<(), String> {
    if cfg.user_home.trim().is_empty()
        || session.version != 2
        || !is_valid_login_session_id(&session.session_id)
        || path_has_any_reparse_point_from_root(&pending_login_path(cfg))
    {
        return Err("临时登录恢复记录无效或包含重解析点。".into());
    }
    if let CodexLoginBrowser::ChromeProfile(ref prof) = session.browser
        && !is_valid_chrome_profile_dir(prof)
    {
        return Err("临时登录恢复记录中的 Chrome Profile 目录名非法。".into());
    }
    Ok(())
}

pub fn load_pending_login(cfg: &AppConfig) -> Result<Option<PendingCodexLogin>, String> {
    let raw = match fs::read(pending_login_path(cfg)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("无法读取登录恢复记录：{e}")),
    };
    let val: serde_json::Value =
        serde_json::from_slice(&raw).map_err(|e| format!("登录恢复记录损坏：{e}"))?;
    let Some(obj) = val.as_object() else {
        return Err("登录恢复记录格式错误：根节点必须是 JSON 对象。".into());
    };
    match obj.get("version") {
        Some(v) if v.as_u64() == Some(2) => {
            let session: TempCodexLoginSession =
                serde_json::from_value(val).map_err(|e| format!("V2 登录恢复记录损坏：{e}"))?;
            validate_temp_login_session(cfg, &session)?;
            Ok(Some(PendingCodexLogin::Temporary(session)))
        }
        Some(v) => Err(format!("不支持的登录恢复记录版本：{v}")),
        None => {
            let session: LegacyVaultCodexLoginSession =
                serde_json::from_value(val).map_err(|e| format!("V1 登录恢复记录损坏：{e}"))?;
            validate_login_session(cfg, &session)?;
            Ok(Some(PendingCodexLogin::LegacyBorrowed(session)))
        }
    }
}

/// Clears a corrupted `pending_vault_codex_login.json` while NEVER deleting `pending_login.bak`.
/// Returns `Ok(true)` if an existing backup file was preserved on disk.
pub fn clear_invalid_pending_login(cfg: &AppConfig) -> Result<bool, String> {
    if cfg.user_home.trim().is_empty() {
        return Err("用户目录 (user_home) 为空，无法清理登录恢复记录。".into());
    }
    let pending = pending_login_path(cfg);
    let backup = login_backup_path(cfg);
    if path_has_any_reparse_point_from_root(&pending) {
        return Err("安全拦截：登录恢复记录路径包含重解析点，已拒绝自动清理。".into());
    }
    if let Err(e) = fs::remove_file(&pending) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(format!("清理登录恢复记录失败：{e}"));
        }
    }
    Ok(backup.is_file())
}

fn save_temp_pending_login(
    cfg: &AppConfig,
    session: &TempCodexLoginSession,
    allow_overwrite: bool,
) -> Result<(), String> {
    validate_temp_login_session(cfg, session)?;
    let path = pending_login_path(cfg);
    if !allow_overwrite && path.try_exists().map_err(|e| e.to_string())? {
        return Err("存在未完成的登录，请先处理顶部恢复提示。".into());
    }
    let data = serde_json::to_vec(session).map_err(|e| e.to_string())?;
    write_file_atomic_checked(Path::new(&cfg.user_home), &path, &data)
}

#[cfg(test)]
fn save_pending_login(
    cfg: &AppConfig,
    session: &VaultCodexLoginSession,
    previous: Option<&[u8]>,
) -> Result<(), String> {
    validate_login_session(cfg, session)?;
    let path = pending_login_path(cfg);
    if path.try_exists().map_err(|e| e.to_string())? {
        return Err("存在未完成的登录，请先处理顶部恢复提示。".into());
    }
    let data = serde_json::to_vec(session).map_err(|e| e.to_string())?;
    let home = Path::new(&cfg.user_home);
    let backup_path = login_backup_path(cfg);
    if let Some(bytes) = previous {
        write_file_atomic_checked(home, &backup_path, bytes)?;
    } else if let Err(e) = fs::remove_file(&backup_path) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(format!("清理残留登录备份失败：{e}"));
        }
    }
    if let Err(e) = write_file_atomic_checked(home, &path, &data) {
        if let Some(backup) = &session.prev_auth_backup_path {
            let _ = fs::remove_file(backup);
        }
        return Err(e);
    }
    Ok(())
}

/// Checks whether a valid OAuth `.codex\auth.json` has appeared in the temporary login sandbox.
pub fn is_temp_codex_login_auth_ready(cfg: &AppConfig, session: &TempCodexLoginSession) -> bool {
    if !is_valid_login_session_id(&session.session_id) {
        return false;
    }
    let Ok(lines) = read_ini_lines_auto(&cfg.ini_path()) else {
        return false;
    };
    let Ok((_, box_root)) = resolve_expected_temp_login_box_root(cfg, &lines) else {
        return false;
    };
    let box_user = box_root.join("user").join("current");
    let auth_path = box_user.join(r".codex\auth.json");
    if !matches!(
        path_has_reparse_point_between(&box_user, &auth_path),
        Ok(false)
    ) {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(&auth_path) else {
        return false;
    };
    if !meta.is_file() || is_reparse_point_or_symlink(&meta) || meta.len() < 20 {
        return false;
    }
    let Ok(raw) = fs::read_to_string(&auth_path) else {
        return false;
    };
    agents::has_valid_codex_oauth_credentials(&raw)
}

/// Legacy V1 auth readiness helper kept strictly for recovering existing `LegacyBorrowed` pending records.
pub fn is_vault_codex_login_auth_ready(session: &VaultCodexLoginSession) -> bool {
    if !matches!(
        path_has_reparse_point_between(&session.box_user_dir, &session.auth_file_path),
        Ok(false)
    ) {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(&session.auth_file_path) else {
        return false;
    };
    if !meta.is_file() || is_reparse_point_or_symlink(&meta) || meta.len() < 20 {
        return false;
    }
    let Ok(raw) = fs::read_to_string(&session.auth_file_path) else {
        return false;
    };
    agents::has_valid_codex_oauth_credentials(&raw)
}

/// Restores a legacy V1 borrowed runner sandbox (NEVER deletes the whole working box).
pub fn restore_codex_login_runner_box(
    cfg: &AppConfig,
    session: &VaultCodexLoginSession,
) -> Result<(), String> {
    if !cfg.start_exe().is_file() {
        return Err(format!(
            "找不到 Start.exe ({})，无法确认登录沙盒 [{}] 已停止，已中止还原。",
            cfg.start_exe().display(),
            session.runner_box
        ));
    }
    restore_codex_login_runner_box_with_ops(cfg, session, &RealStartExeOps)
}

pub(crate) fn restore_codex_login_runner_box_with_ops(
    cfg: &AppConfig,
    session: &VaultCodexLoginSession,
    ops: &dyn BoxRuntimeOps,
) -> Result<(), String> {
    if path_has_reparse_point_between(&session.box_user_dir, &session.auth_file_path)? {
        return Err(format!(
            "安全拦截：还原沙盒 [{}] 的 auth.json 路径包含重解析点。",
            session.runner_box
        ));
    }
    validate_login_session(cfg, session)?;
    match ops.probe_pids(cfg, &session.runner_box) {
        BoxPidProbe::Stopped => {}
        BoxPidProbe::Running { .. } => {
            match stop_box_and_wait_with_ops(cfg, &session.runner_box, 4000, ops) {
                StopBoxOutcome::Stopped => {}
                StopBoxOutcome::StillRunning => {
                    return Err(format!(
                        "无法停止登录沙盒 [{}] 内的运行进程，请先手动关闭该沙盒窗口后点击「重试还原」。",
                        session.runner_box
                    ));
                }
                StopBoxOutcome::ProbeFailed(err) => {
                    return Err(format!(
                        "停止登录沙盒 [{}] 后无法确认状态（{err}），请重试还原。",
                        session.runner_box
                    ));
                }
            }
        }
        BoxPidProbe::Unknown(err) => {
            return Err(format!(
                "无法确认登录沙盒 [{}] 运行状态（{err}），已中止还原以避免竞争覆盖。",
                session.runner_box
            ));
        }
    }
    let previous = session.prev_auth_backup_path.as_ref()
        .map(fs::read)
        .transpose()
        .map_err(|e| format!("读取登录备份失败：{e}"))?;
    if let Some(bytes) = &previous {
        write_file_atomic_checked(&session.box_user_dir, &session.auth_file_path, bytes)?;
    } else {
        if let Err(e) = fs::remove_file(&session.auth_file_path) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(format!("清理临时登录文件失败：{e}"));
            }
        }
        remove_wincred_marker_file(&session.box_user_dir, OPENAI_AUTH_FILES_TOMBSTONE_MARKER_FILE);
    }
    let mut cleanup_notes = Vec::new();
    clean_codex_auth_temp_files(&session.box_user_dir, &mut cleanup_notes);
    if !cleanup_notes.is_empty() {
        return Err(format!(
            "清理登录沙盒 [{}] 残留临时认证文件失败：{}",
            session.runner_box,
            cleanup_notes.join("；")
        ));
    }
    let original_prof = cfg.get_box_chrome_profile(&session.runner_box);
    let chrome = cfg.chrome_exe.trim();
    let has_valid_chrome = is_safe_exe_path_str(chrome) && Path::new(chrome).is_file();
    if has_valid_chrome
        && session.login_chrome_profile.as_deref().is_some_and(|p| {
            !original_prof.is_some_and(|original| original.eq_ignore_ascii_case(p))
        })
    {
        apply_box_chrome_profile_smart(cfg, &session.runner_box, original_prof)?;
    }
    let path = pending_login_path(cfg);
    if let Err(e) = fs::remove_file(&path) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(format!("清理登录恢复记录失败：{e}"));
        }
    }
    if let Some(ref backup) = session.prev_auth_backup_path {
        if let Err(e) = fs::remove_file(backup) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(format!("清理登录备份失败：{e}"));
            }
        }
    }
    Ok(())
}

pub struct TempCodexLoginFinalizeResult {
    pub imported_profile_id: Option<String>,
    pub cleanup_error: Option<String>,
    pub deferred_browser_note: Option<String>,
    pub updated_session: Option<TempCodexLoginSession>,
}

fn cleanup_temp_login_artifacts(
    cfg: &AppConfig,
    session: &TempCodexLoginSession,
    ini_lines: &[String],
    ops: &dyn BoxRuntimeOps,
) -> (Option<String>, Option<String>) {
    let mut fatal_errs = Vec::new();
    let mut deferred_browser_note = None;
    match resolve_expected_temp_login_box_root(cfg, ini_lines) {
        Ok((_, box_root)) => {
            if let Err(e) =
                clear_temp_codex_login_box_with_ops(cfg, Some(ini_lines), &box_root, ops)
            {
                fatal_errs.push(e);
            }
        }
        Err(e) => fatal_errs.push(e),
    }
    if let Err(e) = clean_temp_codex_login_browser_dir(cfg, &session.session_id) {
        if e.contains("安全拦截") || e.contains("非法") {
            fatal_errs.push(e);
        } else {
            deferred_browser_note = Some(
                "临时浏览器窗口仍打开，关闭后下次启动登录将自动清理其临时目录".to_string(),
            );
        }
    }
    sweep_stale_temp_login_browser_dirs(cfg, Some(&session.session_id));
    let fatal = if fatal_errs.is_empty() {
        None
    } else {
        Some(fatal_errs.join("；"))
    };
    (fatal, deferred_browser_note)
}

pub fn finalize_temp_codex_login(
    cfg: &AppConfig,
    session: &TempCodexLoginSession,
) -> Result<TempCodexLoginFinalizeResult, String> {
    finalize_temp_codex_login_with_ops(cfg, session, &RealStartExeOps)
}

pub(crate) fn finalize_temp_codex_login_with_ops(
    cfg: &AppConfig,
    session: &TempCodexLoginSession,
    ops: &dyn BoxRuntimeOps,
) -> Result<TempCodexLoginFinalizeResult, String> {
    validate_temp_login_session(cfg, session)?;
    let ini_lines = read_ini_lines_auto(&cfg.ini_path())?;
    let mut current = session.clone();

    // Already imported: NEVER re-import, only retry cleanup!
    if matches!(
        current.phase,
        TempLoginPhase::Imported | TempLoginPhase::CleanupPending
    ) {
        let (cleanup_error, deferred_browser_note) =
            cleanup_temp_login_artifacts(cfg, &current, &ini_lines, ops);
        if cleanup_error.is_none() {
            if let Err(e) = fs::remove_file(pending_login_path(cfg))
                && e.kind() != io::ErrorKind::NotFound
            {
                return Ok(TempCodexLoginFinalizeResult {
                    imported_profile_id: current.imported_profile_id.clone(),
                    cleanup_error: Some(format!("清理登录恢复记录失败：{e}")),
                    deferred_browser_note,
                    updated_session: Some(current),
                });
            }
            return Ok(TempCodexLoginFinalizeResult {
                imported_profile_id: current.imported_profile_id,
                cleanup_error: None,
                deferred_browser_note,
                updated_session: None,
            });
        }
        return Ok(TempCodexLoginFinalizeResult {
            imported_profile_id: current.imported_profile_id.clone(),
            cleanup_error,
            deferred_browser_note,
            updated_session: Some(current),
        });
    }

    // Wait briefly so Codex finishes serving the localhost success response page before stop.
    if matches!(ops.probe_pids(cfg, CODEX_LOGIN_BOX), BoxPidProbe::Running { .. }) {
        let grace_deadline = Instant::now() + Duration::from_millis(1200);
        while Instant::now() < grace_deadline {
            if matches!(ops.probe_pids(cfg, CODEX_LOGIN_BOX), BoxPidProbe::Stopped) {
                break;
            }
            thread::sleep(Duration::from_millis(150));
        }
    }
    match ops.probe_pids(cfg, CODEX_LOGIN_BOX) {
        BoxPidProbe::Stopped => {}
        BoxPidProbe::Running { .. } => {
            match stop_box_and_wait_with_ops(cfg, CODEX_LOGIN_BOX, 4000, ops) {
                StopBoxOutcome::Stopped => {}
                StopBoxOutcome::StillRunning => {
                    return Err(
                        "无法停止临时登录沙盒，请关闭登录窗口后重试入库（认证文件尚未销毁）。"
                            .to_string(),
                    );
                }
                StopBoxOutcome::ProbeFailed(err) => {
                    return Err(format!("停止临时登录沙盒后无法确认状态：{err}"));
                }
            }
        }
        BoxPidProbe::Unknown(err) => {
            return Err(format!(
                "无法确认临时登录沙盒状态（{err}），已中止入库以防竞争读取。"
            ));
        }
    }

    let (_, box_root) = resolve_expected_temp_login_box_root(cfg, &ini_lines)?;
    let box_user = box_root.join("user").join("current");
    let auth_path = box_user.join(r".codex\auth.json");
    if path_has_reparse_point_between(&box_user, &auth_path)? {
        return Err("安全拦截：临时登录沙盒 auth.json 路径包含重解析点。".to_string());
    }
    let meta = fs::symlink_metadata(&auth_path)
        .map_err(|e| format!("读取临时登录沙盒 auth.json 失败：{e}"))?;
    if !meta.is_file() || is_reparse_point_or_symlink(&meta) {
        return Err("安全拦截：auth.json 不是普通文件。".to_string());
    }
    let raw_bytes = fs::read(&auth_path).map_err(|e| format!("读取 auth.json 失败：{e}"))?;
    let raw_str =
        std::str::from_utf8(&raw_bytes).map_err(|_| "auth.json 不是有效 UTF-8。".to_string())?;
    if !agents::has_valid_codex_oauth_credentials(raw_str) {
        return Err("未检测到有效的 Codex OAuth 令牌（拒绝导入占位文件或纯 API Key）。".to_string());
    }

    let display = agents::probe_codex_auth_json_display(raw_str).unwrap_or_default();
    let existing = list_codex_auth_profiles(cfg);
    let existing_ids: Vec<String> = existing.iter().map(|p| p.id.clone()).collect();
    let target_id = suggest_codex_profile_id("codex", &display, &existing_ids);

    current.phase = TempLoginPhase::Importing;
    current.imported_profile_id = Some(target_id.clone());
    save_temp_pending_login(cfg, &current, true)?;

    let vault_dir = cfg.codex_auth_profiles_dir();
    let target_file = codex_profile_file_path(cfg, &target_id)?;
    write_file_atomic_checked(&vault_dir, &target_file, &raw_bytes)?;

    current.phase = TempLoginPhase::CleanupPending;
    save_temp_pending_login(cfg, &current, true)?;

    let (cleanup_error, deferred_browser_note) =
        cleanup_temp_login_artifacts(cfg, &current, &ini_lines, ops);
    if cleanup_error.is_none() {
        if let Err(e) = fs::remove_file(pending_login_path(cfg))
            && e.kind() != io::ErrorKind::NotFound
        {
            return Ok(TempCodexLoginFinalizeResult {
                imported_profile_id: Some(target_id),
                cleanup_error: Some(format!("清理登录恢复记录失败：{e}")),
                deferred_browser_note,
                updated_session: Some(current),
            });
        }
        Ok(TempCodexLoginFinalizeResult {
            imported_profile_id: Some(target_id),
            cleanup_error: None,
            deferred_browser_note,
            updated_session: None,
        })
    } else {
        Ok(TempCodexLoginFinalizeResult {
            imported_profile_id: Some(target_id),
            cleanup_error,
            deferred_browser_note,
            updated_session: Some(current),
        })
    }
}

pub fn cancel_temp_codex_login(
    cfg: &AppConfig,
    session: &TempCodexLoginSession,
) -> Result<(), String> {
    cancel_temp_codex_login_with_ops(cfg, session, &RealStartExeOps)
}

pub(crate) fn cancel_temp_codex_login_with_ops(
    cfg: &AppConfig,
    session: &TempCodexLoginSession,
    ops: &dyn BoxRuntimeOps,
) -> Result<(), String> {
    validate_temp_login_session(cfg, session)?;
    let ini_lines = read_ini_lines_auto(&cfg.ini_path())?;
    let (fatal_err, _deferred_note) = cleanup_temp_login_artifacts(cfg, session, &ini_lines, ops);
    if let Some(err) = fatal_err {
        let mut pending = session.clone();
        pending.phase = TempLoginPhase::CleanupPending;
        let _ = save_temp_pending_login(cfg, &pending, true);
        return Err(err);
    }
    if let Err(e) = fs::remove_file(pending_login_path(cfg))
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(format!("清理登录恢复记录失败：{e}"));
    }
    Ok(())
}

pub struct VaultCodexLoginFinalizeResult {
    pub imported: crate::config::CodexAuthProfileInfo,
    pub restore_error: Option<String>,
}

/// Legacy V1 finalize helper kept strictly for recovering existing `LegacyBorrowed` pending records.
pub fn finalize_vault_codex_login(
    cfg: &AppConfig,
    session: &VaultCodexLoginSession,
) -> Result<VaultCodexLoginFinalizeResult, String> {
    validate_login_session(cfg, session)?;
    let imported = import_codex_auth_profile_from_file(cfg, "", &session.auth_file_path)?;
    let restore_error = restore_codex_login_runner_box(cfg, session).err();
    Ok(VaultCodexLoginFinalizeResult { imported, restore_error })
}

#[cfg(test)]
pub(crate) fn finalize_vault_codex_login_with_ops(
    cfg: &AppConfig,
    session: &VaultCodexLoginSession,
    ops: &dyn BoxRuntimeOps,
) -> Result<VaultCodexLoginFinalizeResult, String> {
    validate_login_session(cfg, session)?;
    let imported = import_codex_auth_profile_from_file(cfg, "", &session.auth_file_path)?;
    let restore_error = restore_codex_login_runner_box_with_ops(cfg, session, ops).err();
    Ok(VaultCodexLoginFinalizeResult { imported, restore_error })
}

/// Starts an isolated `codex login` in the dedicated internal temporary sandbox `AgentBox_CodexLogin`.
/// Does not depend on any managed working sandbox or existing Chrome Profile binding.
pub fn start_vault_codex_login(
    cfg: &AppConfig,
    browser: CodexLoginBrowser,
) -> Result<TempCodexLoginSession, String> {
    if winapi::is_in_sandbox() {
        return Err("安全保护：不能在沙盒内发起临时登录。".to_string());
    }
    if !cfg.start_exe().is_file() {
        return Err(format!("找不到 Start.exe: {}", cfg.start_exe().display()));
    }
    let cli_exe = cfg.resolve_target_exe("codex_cli").ok_or_else(|| {
        "未在本机检测到 Codex CLI (codex.exe / codex.cmd)，请先在「管理」页手动指定路径。"
            .to_string()
    })?;
    if !is_safe_exe_path_str(&cli_exe.to_string_lossy()) {
        return Err("Codex CLI 路径包含非法字符。".to_string());
    }
    let cli_norm = cli_exe.to_string_lossy().to_ascii_lowercase();
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let isolated_desktop_dir = format!(r"{}\openai\codex", local_app.trim_end_matches('\\'))
            .to_ascii_lowercase();
        if cli_norm.starts_with(&isolated_desktop_dir) {
            return Err(
                "Codex CLI 路径位于临时登录盒隔离目录 %LocalAppData%\\OpenAI\\Codex 内，请改用 npm/独立安装的 codex.exe。"
                    .to_string(),
            );
        }
    }
    match &browser {
        CodexLoginBrowser::TemporaryChrome => {
            let chrome = cfg.chrome_exe.trim();
            if !is_safe_exe_path_str(chrome) || !Path::new(chrome).is_file() {
                return Err(
                    "未检测到 Chrome 可执行文件，无法使用「独立临时窗口」。请在「管理」页指定 Chrome 路径，或改选「系统默认浏览器」。"
                        .to_string(),
                );
            }
        }
        CodexLoginBrowser::ChromeProfile(prof) => {
            let chrome = cfg.chrome_exe.trim();
            if !is_safe_exe_path_str(chrome) || !Path::new(chrome).is_file() {
                return Err("未检测到 Chrome 可执行文件，请在「管理」页指定路径。".to_string());
            }
            if !is_valid_chrome_profile_dir(prof.trim()) {
                return Err(format!("非法 Chrome Profile 目录名: {prof}"));
            }
        }
        CodexLoginBrowser::SystemDefault => {}
    }

    if load_pending_login(cfg)?.is_some() {
        return Err("存在未完成的登录记录，请先处理顶部恢复栏。".to_string());
    }

    let ini_lines = read_ini_lines_auto(&cfg.ini_path())?;
    match inspect_temp_codex_login_box(cfg, Some(&ini_lines)) {
        TempCodexLoginBoxStatus::Ready => {}
        TempCodexLoginBoxStatus::Missing => {
            return Err("临时登录环境尚未初始化，请先点击「初始化登录环境」。".to_string());
        }
        TempCodexLoginBoxStatus::Outdated(why) => {
            return Err(format!("临时登录环境规则需要更新（{why}），请点击「初始化登录环境」。"));
        }
        TempCodexLoginBoxStatus::OwnershipConflict(why) => return Err(why),
        TempCodexLoginBoxStatus::Unsafe(why) => return Err(why),
    }

    // Non-destructively check that callback port 1455 is free before starting login.
    if let Err(e) = std::net::TcpListener::bind("127.0.0.1:1455") {
        if e.kind() == io::ErrorKind::AddrInUse {
            return Err(
                "检测到本机 1455 登录回调端口已被占用，请先关闭其他正在进行的 Codex 登录。"
                    .to_string(),
            );
        }
    }

    let (_, box_root) = resolve_expected_temp_login_box_root(cfg, &ini_lines)?;
    let session_id = generate_login_session_id();
    let mut session = TempCodexLoginSession {
        version: 2,
        session_id: session_id.clone(),
        started_at: login_timestamp(),
        phase: TempLoginPhase::Preparing,
        browser,
        imported_profile_id: None,
        status_note: String::new(),
    };
    save_temp_pending_login(cfg, &session, false)?;

    if let Err(e) = clear_temp_codex_login_box_with_ops(cfg, Some(&ini_lines), &box_root, &RealStartExeOps) {
        let _ = fs::remove_file(pending_login_path(cfg));
        return Err(e);
    }
    sweep_stale_temp_login_browser_dirs(cfg, Some(&session_id));

    let self_exe = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径: {e}"))?;
    let codex_home = Path::new(cfg.user_home.trim()).join(".codex");
    let encoded = build_temp_codex_login_command(&cli_exe, &codex_home);
    let progids = chrome_profile_target_progids(&winapi::detect_url_progids());
    let mut args = vec![
        format!("/box:{CODEX_LOGIN_BOX}"),
        "/wait".to_string(),
        self_exe.to_string_lossy().into_owned(),
        "--action".to_string(),
        "prepare-codex-login-in-box".to_string(),
        "--session-id".to_string(),
        session_id,
    ];
    if !progids.is_empty() {
        args.push("--progids".to_string());
        args.push(progids.join(","));
    }
    args.extend([
        "--launch-exe".to_string(),
        "powershell.exe".to_string(),
        "--".to_string(),
        "-NoLogo".to_string(),
        "-NoProfile".to_string(),
        "-NoExit".to_string(),
        "-EncodedCommand".to_string(),
        encoded,
    ]);

    let spawn_res = Command::new(cfg.start_exe())
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("在临时登录沙盒内拉起登录终端失败：{e}"))
        .and_then(|mut child| {
            let code =
                wait_for_in_box_worker_code(&mut child, CODEX_LOGIN_BOX, "临时登录启动器", 8000)?
                    .unwrap_or(-1);
            if code == PREPARE_EXIT_OK as i32 {
                Ok(())
            } else if code == PREPARE_EXIT_NOT_IN_SANDBOX as i32 {
                Err("安全保护：临时登录启动器未处于 AgentBox_CodexLogin 沙盒内。".to_string())
            } else {
                Err(format!("临时登录启动器返回错误码：{code}"))
            }
        });

    if let Err(e) = spawn_res {
        let _ = cancel_temp_codex_login_with_ops(cfg, &session, &RealStartExeOps);
        return Err(e);
    }

    session.phase = TempLoginPhase::Waiting;
    session.status_note =
        "已在独立临时沙盒启动 Codex 登录，授权完成后将自动校验、入库并销毁临时目录。"
            .to_string();
    save_temp_pending_login(cfg, &session, true)?;
    Ok(session)
}

pub fn wake_target_in_box(
    cfg: &AppConfig,
    box_name: &str,
    target_id: &str,
) -> Result<String, String> {
    if !is_valid_box_name(box_name) {
        return Err(format!("非法沙盒名称: {box_name}"));
    }
    let spec = agents::get_target_spec(target_id)
        .ok_or_else(|| format!("未知目标: {target_id}"))?;
    let running = get_box_running_state(cfg, box_name);
    if let Some(err) = running.probe_error {
        return Err(format!(
            "无法确认沙箱 [{box_name}] 运行状态（{err}），请先刷新后重试。"
        ));
    }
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

    if !matches!(spec.kind, TargetKind::ElectronGui { .. }) {
        return Err(format!(
            "沙箱 [{box_name}] 中的 {} 为终端进程，请直接切换对应控制台窗口。",
            spec.label
        ));
    }

    let box_user = resolve_box_data_dir_best_effort(cfg, box_name).join(r"user\current");
    let clear_wincred = antigravity_launch_isolation(cfg, box_name, target_id, &box_user)?;
    let owning_preset = agents::preset_id_for_target(target_id);
    if let Some(pid) = owning_preset
        && pid != "antigravity"
        && let Some(err) = check_preset_auth_isolation_error(cfg, box_name, pid)
    {
        return Err(err);
    }
    let is_gpt_target = matches!(target_id, "gpt_desktop" | "codex_cli");
    let bound_codex_profile = cfg
        .get_box_codex_auth_profile(box_name)
        .map(|s| s.to_string());
    if !is_gpt_target
        && (cfg.is_agent_enabled("codex") || bound_codex_profile.is_some())
        && let Some(err) = check_gpt_auth_isolation_error(cfg, box_name)
    {
        return Err(err);
    }

    let start_exe = cfg.start_exe();
    let Some(exe_path) = cfg.resolve_target_exe(target_id) else {
        return Err(format!("找不到 {} 可执行文件。", spec.label));
    };
    if !start_exe.is_file() {
        return Err("找不到 Start.exe。".to_string());
    }

    let chrome = cfg.chrome_exe.trim();
    let apply_chrome = is_safe_exe_path_str(chrome) && Path::new(chrome).is_file();
    if !apply_chrome && cfg.get_box_chrome_profile(box_name).is_some() {
        return Err("无法应用已绑定的 Chrome Profile，已阻止唤起。请在「管理」核对 Chrome 路径。".into());
    }
    if let Some(ref binding) = bound_codex_profile {
        if let Err(err) = apply_codex_auth_profile_to_box(cfg, box_name, Some(binding)) {
            return Err(format!("应用沙盒绑定的 Codex 认证档案失败：{err}"));
        }
    }

    let clear_openai_wincred = should_clear_openai_wincred_on_launch(
        cfg,
        box_name,
        &box_user,
        is_gpt_target,
        bound_codex_profile.as_deref(),
    );
    let clear_openai_auth_files = should_clear_openai_auth_files_on_launch(
        &box_user,
        is_gpt_target,
        bound_codex_profile.as_deref(),
    );

    let use_cdp = matches!(
        spec.kind,
        TargetKind::ElectronGui {
            supports_cdp_theme: true
        }
    ) && cfg.enable_cdp_theme_daemon;

    if apply_chrome || clear_wincred.is_some() || clear_openai_wincred || clear_openai_auth_files {
        let progids = if apply_chrome {
            chrome_profile_target_progids(&winapi::detect_url_progids())
        } else {
            Vec::new()
        };
        let req = PrepareBoxRequest {
            apply_chrome,
            chrome_exe: chrome.to_string(),
            chrome_profile: cfg.get_box_chrome_profile(box_name).map(|s| s.to_string()),
            progids,
            clear_wincred,
            clear_openai_wincred,
            clear_openai_auth_files,
            launch_exe: Some(exe_path.to_string_lossy().into_owned()),
            launch_args: build_electron_gui_target_args(use_cdp),
            theme_vbs: None,
        };
        let _warn_bits = spawn_in_box_prepare(cfg, box_name, &req, 6000)?;
        if let Some(scope) = clear_wincred {
            let _ = record_antigravity_isolation(&box_user, scope);
        }
        if clear_openai_wincred {
            write_openai_wincred_tombstone_marker(&box_user);
        }
        if clear_openai_auth_files {
            write_openai_auth_files_tombstone_marker(&box_user);
        }
    } else {
        let args = build_electron_gui_start_args(box_name, &exe_path, use_cdp);
        let mut cmd = Command::new(&start_exe);
        cmd.args(&args).creation_flags(CREATE_NO_WINDOW);
        cmd.spawn()
            .map_err(|e| format!("唤起后台 {} 失败: {e}", spec.label))?;
    }

    Ok(format!(
        "已向沙箱 [{box_name}] 的后台 {} 发送唤起指令。",
        spec.label
    ))
}

#[derive(Debug, Clone, Default)]
pub struct ChromeExtDataSyncResult {
    pub profiles: Vec<(String, ProfileSyncStatus)>,
    pub registration_error: Option<String>,
    pub extensions_registered: usize,
    pub target_profiles_synced: usize,
    pub extensions_synced: usize,
    pub dirs_copied: usize,
    pub files_copied: usize,
    pub backup_root: Option<PathBuf>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum ProfileSyncStatus {
    Completed,
    Failed { error: String, completed_dirs: usize, rollback: Option<Result<(), String>> },
    NotRun(String),
}

fn selected_store_ids(extensions: &[crate::config::ChromeExtensionInfo], ids: &[String]) -> Vec<String> {
    extensions.iter()
        .filter(|ext| ext.is_web_store() && ids.iter().any(|id| id.eq_ignore_ascii_case(&ext.id)))
        .map(|ext| ext.id.clone())
        .collect()
}

/// Fail-closed check whether any `chrome.exe` process is currently running.
pub fn is_chrome_process_running() -> Result<bool, String> {
    let mut cmd = Command::new("tasklist");
    cmd.args(["/FI", "IMAGENAME eq chrome.exe", "/NH", "/FO", "CSV"])
        .creation_flags(CREATE_NO_WINDOW);
    let out = run_command_output_with_timeout(&mut cmd, 2500, "检测 Chrome 进程")?;
    if !out.status.success() {
        return Err("检测 Chrome 运行状态失败（tasklist 返回非零退出码）。".to_string());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let running = stdout.lines().any(|line| {
        let trimmed = line.trim().to_ascii_lowercase();
        trimmed.starts_with("\"chrome.exe\",")
    });
    Ok(running)
}

fn chrome_extension_data_rel_paths(ext_id: &str) -> [PathBuf; 4] {
    [
        PathBuf::from("Local Extension Settings").join(ext_id),
        PathBuf::from("Sync Extension Settings").join(ext_id),
        PathBuf::from("IndexedDB").join(format!("chrome-extension_{ext_id}_0.indexeddb.leveldb")),
        PathBuf::from("IndexedDB").join(format!("chrome-extension_{ext_id}_0.indexeddb.blob")),
    ]
}

fn is_path_reparse_or_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| is_reparse_point_or_symlink(&m))
}

fn copy_ext_data_dir_recursive(src: &Path, dst: &Path) -> Result<usize, String> {
    if is_path_reparse_or_symlink(src) {
        return Err(format!("拒绝跟随源路径重解析点: {}", src.display()));
    }
    fs::create_dir_all(dst)
        .map_err(|e| format!("创建目标扩展数据目录失败 ({}): {e}", dst.display()))?;
    let mut files = 0usize;
    let entries = fs::read_dir(src)
        .map_err(|e| format!("读取源扩展数据目录失败 ({}): {e}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("遍历源扩展数据目录失败: {e}"))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.eq_ignore_ascii_case("LOCK") {
            continue;
        }
        let sp = entry.path();
        let meta = fs::symlink_metadata(&sp)
            .map_err(|e| format!("读取扩展文件信息失败 ({}): {e}", sp.display()))?;
        if is_reparse_point_or_symlink(&meta) {
            continue;
        }
        let dp = dst.join(&name);
        if meta.is_dir() {
            files += copy_ext_data_dir_recursive(&sp, &dp)?;
        } else if meta.is_file() {
            fs::copy(&sp, &dp)
                .map_err(|e| format!("复制扩展数据文件失败 ({}): {e}", dp.display()))?;
            files += 1;
        }
    }
    Ok(files)
}

fn is_ext_sync_backup_dir_name(name: &str) -> bool {
    // Matches `YYYYMMDD-HHMMSS` or `YYYYMMDD-HHMMSS-<digits>`
    let (base, seq_ok) = match name.split_once('-') {
        Some((date, rest)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => {
            match rest.split_once('-') {
                Some((time, seq)) => (
                    time,
                    !seq.is_empty() && seq.bytes().all(|b| b.is_ascii_digit()),
                ),
                None => (rest, true),
            }
        }
        _ => return false,
    };
    seq_ok && base.len() == 6 && base.bytes().all(|b| b.is_ascii_digit())
}

fn rotate_ext_sync_backups(backup_container: &Path, keep: usize) {
    if is_path_reparse_or_symlink(backup_container) {
        return;
    }
    let Ok(entries) = fs::read_dir(backup_container) else {
        return;
    };
    let mut dirs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if is_path_reparse_or_symlink(&p) || !p.is_dir() {
                return None;
            }
            let name = e.file_name().to_string_lossy().to_string();
            if !is_ext_sync_backup_dir_name(&name) {
                return None;
            }
            Some((name, p))
        })
        .collect();
    dirs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old_dir) in dirs.into_iter().skip(keep) {
        let _ = fs::remove_dir_all(&old_dir);
    }
}

/// Strict whitelist sync of Chrome extension data ONLY (`Local Extension Settings`, `Sync Extension Settings`,
/// and `IndexedDB/chrome-extension_<id>_0.indexeddb.{leveldb,blob}`).
/// Structurally never touches Cookies, Login Data, Web Data, Local/Session Storage, Preferences, or Bookmarks.
pub fn sync_chrome_extension_data_in_root(
    user_data_dir: &Path,
    source_profile: &str,
    target_profiles: &[String],
    extension_ids: &[String],
) -> Result<ChromeExtDataSyncResult, String> {
    sync_extension_data_with_copy(
        user_data_dir, source_profile, target_profiles, extension_ids, copy_ext_data_dir_recursive,
    )
}

fn sync_extension_data_with_copy(
    user_data_dir: &Path,
    source_profile: &str,
    target_profiles: &[String],
    extension_ids: &[String],
    copy: impl Fn(&Path, &Path) -> Result<usize, String>,
) -> Result<ChromeExtDataSyncResult, String> {
    let src_prof = source_profile.trim();
    if !is_valid_chrome_profile_dir(src_prof) {
        return Err(format!("非法源 Chrome Profile 名称: {source_profile}"));
    }
    if !user_data_dir.is_dir() || is_path_reparse_or_symlink(user_data_dir) {
        return Err(format!(
            "Chrome User Data 目录无效或为重解析点: {}",
            user_data_dir.display()
        ));
    }

    let mut clean_exts = Vec::new();
    let mut seen_exts = HashSet::new();
    for raw in extension_ids {
        let id = raw.trim().to_ascii_lowercase();
        if id.is_empty() {
            continue;
        }
        if !crate::config::is_valid_chrome_extension_id(&id) {
            return Err(format!("非法 Chrome 扩展 ID: {raw}"));
        }
        if seen_exts.insert(id.clone()) {
            clean_exts.push(id);
        }
    }
    if clean_exts.is_empty() {
        return Err("请至少勾选 1 个需要复用数据的 Chrome 扩展。".to_string());
    }

    let mut clean_targets = Vec::new();
    let mut seen_targets = HashSet::new();
    let mut result = ChromeExtDataSyncResult::default();
    for raw in target_profiles {
        let tp = raw.trim();
        if tp.is_empty() {
            continue;
        }
        if !is_valid_chrome_profile_dir(tp) {
            return Err(format!("非法目标 Chrome Profile 名称: {raw}"));
        }
        if tp.eq_ignore_ascii_case(src_prof) {
            result.profiles.push((tp.into(), ProfileSyncStatus::NotRun("与源相同".into())));
            continue;
        }
        let key = tp.to_ascii_lowercase();
        if seen_targets.insert(key) {
            clean_targets.push(tp.to_string());
        }
    }
    if clean_targets.is_empty() {
        return Err(format!(
            "没有可同步的目标 Chrome Profile（请先为沙盒绑定不同于 [{src_prof}] 的 Chrome Profile）。"
        ));
    }

    let source_dir = user_data_dir.join(src_prof);
    if !source_dir.is_dir() || is_path_reparse_or_symlink(&source_dir) {
        return Err(format!(
            "找不到源 Chrome Profile 目录或包含重解析点: {}",
            source_dir.display()
        ));
    }

    let backup_container = user_data_dir.join("AgentBoxExtSyncBackup");
    let ts_base = winapi::local_timestamp_compact();
    let mut run_backup_root = backup_container.join(&ts_base);
    let mut seq = 1usize;
    while run_backup_root.exists() {
        run_backup_root = backup_container.join(format!("{ts_base}-{seq}"));
        seq += 1;
    }
    let mut synced_ext_ids: HashSet<String> = HashSet::new();

    let mut failed = false;
    for target_prof in clean_targets {
        let target_dir = user_data_dir.join(&target_prof);
        if failed || !target_dir.is_dir() {
            let reason = if failed { "前一目标失败" } else { "目标目录不存在" };
            result.profiles.push((target_prof, ProfileSyncStatus::NotRun(reason.into())));
            continue;
        }
        let before = result.dirs_copied;
        let mut rollback = None;
        let outcome = (|| -> Result<(), String> {
            if is_path_reparse_or_symlink(&target_dir) {
                return Err("目标 Profile 目录为重解析点".into());
            }
            for ext_id in &clean_exts {
                let mut ext_replaced: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
                let mut ext_copied_dirs = 0usize;
                let mut ext_copied_files = 0usize;
                for rel in chrome_extension_data_rel_paths(ext_id) {
                    let src_sub = source_dir.join(&rel);
                    if !src_sub.try_exists().map_err(|e| e.to_string())? {
                        continue;
                    }
                    if path_has_reparse_point_between(&source_dir, &src_sub)? || !src_sub.is_dir() {
                        if !ext_replaced.is_empty() {
                            rollback = Some(rollback_extension_dirs(&target_dir, &ext_replaced));
                        }
                        return Err(format!("源扩展数据路径异常或为重解析点：{}", rel.display()));
                    }
                    let dst_sub = target_dir.join(&rel);
                    if path_has_reparse_point_between(&target_dir, &dst_sub)? {
                        if !ext_replaced.is_empty() {
                            rollback = Some(rollback_extension_dirs(&target_dir, &ext_replaced));
                        }
                        return Err(format!("目标扩展数据路径含重解析点：{}", rel.display()));
                    }
                    let backup = run_backup_root.join(&target_prof).join(&rel);
                    let existed = dst_sub.try_exists().map_err(|e| e.to_string())?;
                    if existed {
                        if path_has_reparse_point_between(user_data_dir, &backup)? {
                            if !ext_replaced.is_empty() {
                                rollback = Some(rollback_extension_dirs(&target_dir, &ext_replaced));
                            }
                            return Err("扩展备份目录含重解析点".into());
                        }
                        let backup_parent = backup
                            .parent()
                            .ok_or_else(|| "扩展备份路径缺少父目录".to_string())?;
                        fs::create_dir_all(backup_parent)
                            .map_err(|e| format!("创建扩展备份目录失败：{e}"))?;
                        fs::rename(&dst_sub, &backup)
                            .map_err(|e| format!("备份 {} 失败：{e}", dst_sub.display()))?;
                        result.backup_root = Some(run_backup_root.clone());
                    }
                    let backup_opt = existed.then_some(backup);
                    match copy(&src_sub, &dst_sub) {
                        Ok(count) => {
                            ext_replaced.push((dst_sub, backup_opt));
                            ext_copied_dirs += 1;
                            ext_copied_files += count;
                        }
                        Err(e) => {
                            ext_replaced.push((dst_sub, backup_opt));
                            rollback = Some(rollback_extension_dirs(&target_dir, &ext_replaced));
                            return Err(format!("复制 {} 失败：{e}", rel.display()));
                        }
                    }
                }
                if ext_copied_dirs > 0 {
                    result.dirs_copied += ext_copied_dirs;
                    result.files_copied += ext_copied_files;
                    synced_ext_ids.insert(ext_id.clone());
                }
            }
            Ok(())
        })();
        let status = match outcome {
            Ok(()) => {
                result.target_profiles_synced += 1;
                ProfileSyncStatus::Completed
            }
            Err(error) => {
                failed = true;
                ProfileSyncStatus::Failed {
                    error,
                    completed_dirs: result.dirs_copied - before,
                    rollback,
                }
            }
        };
        result.profiles.push((target_prof, status));
    }

    result.extensions_synced = synced_ext_ids.len();
    if !failed && result.backup_root.is_some() {
        rotate_ext_sync_backups(&backup_container, 3);
    }
    Ok(result)
}

fn rollback_extension_dirs(
    root: &Path,
    replaced: &[(PathBuf, Option<PathBuf>)],
) -> Result<(), String> {
    let mut errs = Vec::new();
    for (dst, backup) in replaced.iter().rev() {
        if let Err(e) = restore_extension_dir(root, dst, backup.as_deref()) {
            errs.push(e);
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("；"))
    }
}

fn restore_extension_dir(root: &Path, dst: &Path, backup: Option<&Path>) -> Result<(), String> {
    if path_has_reparse_point_between(root, dst)? {
        return Err("目标目录已变为重解析点，无法自动清理".into());
    }
    if dst.try_exists().map_err(|e| e.to_string())? {
        fs::remove_dir_all(dst).map_err(|e| format!("清理残缺目录失败：{e}"))?;
    }
    if let Some(old) = backup {
        fs::rename(old, dst).map_err(|e| format!("移回备份 {} 失败：{e}", old.display()))?;
    }
    Ok(())
}

pub fn sync_chrome_extensions_and_data(
    cfg: &AppConfig,
    target_profiles: &[String],
) -> Result<ChromeExtDataSyncResult, String> {
    if winapi::is_in_sandbox() {
        return Err(
            "安全保护：当前运行在沙盒内，拒绝修改宿主机 Chrome Profile 数据。请从宿主机运行 AgentBox.exe。"
                .to_string(),
        );
    }
    if is_chrome_process_running()? {
        return Err(
            "检测到 Chrome 正在运行。为防止扩展数据库（LevelDB）锁冲突或损坏，请先完全关闭所有 Chrome 窗口（含系统托盘后台图标）后再重试。"
                .to_string(),
        );
    }
    let user_data = crate::config::chrome_user_data_dir(&cfg.user_home);
    let mut res = sync_chrome_extension_data_in_root(
        &user_data,
        &cfg.chrome_ext_source_profile,
        target_profiles,
        &cfg.chrome_shared_extension_ids,
    )?;
    if res.profiles.iter().any(|(_, s)| matches!(s, ProfileSyncStatus::Failed { .. }))
        || res.target_profiles_synced == 0
    {
        res.warnings.push("未执行商店扩展注册。".into());
        return Ok(res);
    }
    let extensions = crate::config::list_chrome_extensions_in_root(&user_data, &cfg.chrome_ext_source_profile);
    for id in selected_store_ids(&extensions, &cfg.chrome_shared_extension_ids) {
        match winapi::register_chrome_external_extensions_additive(std::slice::from_ref(&id)) {
            Ok(count) => res.extensions_registered += count,
            Err(e) => {
                res.registration_error = Some(format!("注册 [{id}] 失败，后续未注册：{e}"));
                break;
            }
        }
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updater_rejects_partial_pid_snapshots() {
        for raw in ["0\n1", "2\n5", "2\n5\n5", "1\n0", "1\nbad", "1\n5\nbad"] {
            assert!(parse_listpids_output_strict(raw).is_err(), "{raw}");
        }
        assert_eq!(parse_listpids_output_strict("0\r\n").unwrap(), (0, vec![]));
    }

    #[test]
    fn updater_ownership_requires_complete_unambiguous_evidence() {
        let mut boxes = vec![("box1".into(), BoxPidProbe::Running { total_pids: 1, pids: vec![5] })];
        assert_eq!(classify_pid(6, &boxes, &[]), ProcessOwner::Host);
        assert_eq!(classify_pid(5, &boxes, &[]), ProcessOwner::UnmanagedBox("box1".into()));
        assert_eq!(classify_pid(5, &boxes, &["BOX1".into()]), ProcessOwner::ManagedBox("box1".into()));
        boxes.push(("box2".into(), BoxPidProbe::Running { total_pids: 1, pids: vec![5] }));
        assert_eq!(classify_pid(5, &boxes, &[]), ProcessOwner::Unknown);
        boxes.push(("box3".into(), BoxPidProbe::Unknown("timeout".into())));
        assert_eq!(classify_pid(6, &boxes, &[]), ProcessOwner::Unknown);
    }

    #[test]
    fn updater_stale_history_preserves_still_active_read_rules() {
        let mut cfg = AppConfig::default();
        cfg.managed_install_dir_history = vec![r"D:\Apps\Old".into(), r"D:\Apps\Shared".into()];
        let stale = stale_managed_rule_keys(&cfg, &[], &[], &[r"D:\Apps\Shared".into()], &[], &[], &[]);
        assert!(stale.contains(&normalize_rule_key(r"ReadFilePath=D:\Apps\Old")));
        assert!(!stale.contains(&normalize_rule_key(r"ReadFilePath=D:\Apps\Shared")));
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockRuntimeOps {
        probe: BoxPidProbe,
        reload_err: Option<String>,
        terminate_calls: AtomicUsize,
    }

    impl MockRuntimeOps {
        fn stopped() -> Self {
            Self {
                probe: BoxPidProbe::Stopped,
                reload_err: None,
                terminate_calls: AtomicUsize::new(0),
            }
        }

        fn running(pids: Vec<u32>) -> Self {
            let n = pids.len();
            Self {
                probe: BoxPidProbe::Running {
                    total_pids: n,
                    pids,
                },
                reload_err: None,
                terminate_calls: AtomicUsize::new(0),
            }
        }

        fn unknown(msg: &str) -> Self {
            Self {
                probe: BoxPidProbe::Unknown(msg.to_string()),
                reload_err: None,
                terminate_calls: AtomicUsize::new(0),
            }
        }

        fn with_reload_err(mut self, msg: &str) -> Self {
            self.reload_err = Some(msg.to_string());
            self
        }

        fn terminate_count(&self) -> usize {
            self.terminate_calls.load(Ordering::SeqCst)
        }
    }

    impl BoxRuntimeOps for MockRuntimeOps {
        fn probe_pids(&self, _cfg: &AppConfig, _box_name: &str) -> BoxPidProbe {
            self.probe.clone()
        }

        fn terminate_box(&self, _cfg: &AppConfig, _box_name: &str) -> Result<(), String> {
            self.terminate_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn reload(&self, _cfg: &AppConfig) -> Result<(), String> {
            match &self.reload_err {
                Some(e) => Err(e.clone()),
                None => Ok(()),
            }
        }
    }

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
    fn only_existing_legacy_config_adopts_existing_boxes() {
        let tmp = make_temp_test_dir("fresh_whitelist");
        let path = tmp.join("config.json");
        let lines = vec!["[GlobalSettings]".into(), "[ThirdParty]".into()];
        let mut cfg = AppConfig::load(&path, None);
        ensure_managed_boxes_migrated(&mut cfg, &path, &lines);
        assert_eq!(cfg.managed_boxes, Some(Vec::new()));
        assert!(!path.exists());

        fs::write(&path, "{}").unwrap();
        let mut legacy = AppConfig::load(&path, None);
        assert!(legacy.managed_boxes.is_none() && legacy.load_error.is_none());
        ensure_managed_boxes_migrated(&mut legacy, &path, &lines);
        assert!(AppConfig::load(&path, None).is_box_managed("ThirdParty"));
        fs::remove_dir_all(tmp).unwrap();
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
            removed_project_dirs: vec![r"E:\OldRemoved".to_string()],
            managed_boxes: Some(vec!["box1".to_string()]),
            enable_cdp_theme_daemon: true,
            enabled_agents: vec![
                "antigravity".to_string(),
                "cursor".to_string(),
                "claude_code".to_string(),
                "codex".to_string(),
            ],
            ..AppConfig::default()
        };

        let mock_ops = MockRuntimeOps::stopped();
        let res = sync_all_sandboxes_with_ops(
            &mut cfg,
            &cfg_file,
            Some("box2"),
            "#3399ff",
            false,
            &mock_ops,
        )
        .unwrap();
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
            .any(|l| l.ends_with(r"\.claude.json*") && l.starts_with("WriteFilePath=")));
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

        update_existing_sandbox_with_ops(
            &mut cfg,
            &cfg_file,
            "box2",
            "Box2_New",
            "#ff9900",
            &mock_ops,
        )
        .unwrap();
        let lines2 = read_ini_lines_auto(&ini).unwrap();
        assert!(lines2.iter().any(|l| l == "[Box2_New]"));

        remove_existing_sandbox_with_ops(&mut cfg, &cfg_file, "Box2_New", false, &mock_ops)
            .unwrap();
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
            managed_boxes: Some(vec!["box1".to_string()]),
            enabled_agents: vec!["antigravity".to_string()],
            ..AppConfig::default()
        };

        let mock_ops = MockRuntimeOps::stopped();
        let res = sync_all_sandboxes_with_ops(
            &mut cfg,
            &cfg_file,
            None,
            "#00cc66",
            false,
            &mock_ops,
        )
        .unwrap();
        assert!(res.backfill_failures.is_empty());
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

        for home in [&host_home, &b1] {
            let ag = home.join(r"AppData\Roaming\Antigravity");
            fs::create_dir_all(&ag).unwrap();
            fs::write(ag.join("app_storage.json"),
                r#"{"agy.onboarding.lastLoginUsername":"same@example.test"}"#).unwrap();
        }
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
            managed_boxes: Some(vec!["box1".into(), "box2".into()]),
            enable_cdp_theme_daemon: true,
            enabled_agents: vec!["claude_code".into(), "antigravity".into()],
            ..AppConfig::default()
        };

        let snap = get_sandbox_snapshot(&cfg);
        let warn = snap.managed[0].account_warning.as_deref().unwrap();
        assert!(warn.contains("AG 与宿主机账号重复") && warn.contains("重置 AG 登录态"));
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
        let mock_ops = MockRuntimeOps::stopped();
        let msg = apply_box_chrome_profile_smart_with_ops(
            &cfg,
            "wwcc671",
            Some("Default"),
            &mock_ops,
        )
        .unwrap();
        assert!(msg.contains("下次启动任意 Agent 时自动生效"));
        let unknown_msg = apply_box_chrome_profile_smart(&cfg, "wwcc671", Some("Default")).unwrap_err();
        assert!(unknown_msg.contains("无法确认沙盒运行状态"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn snapshot_reports_ini_read_failure() {
        let tmp = make_temp_test_dir("ini_error");
        let cfg = AppConfig {
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            user_home: String::new(),
            ..AppConfig::default()
        };
        assert!(get_sandbox_snapshot(&cfg).ini_read_error.is_some());
        fs::write(cfg.ini_path(), "[GlobalSettings]").unwrap();
        assert!(get_sandbox_snapshot(&cfg).ini_read_error.is_none());
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn test_parse_listpids_and_multi_target_status_text() {
        assert_eq!(
            parse_listpids_output_strict("2\r\n10976\r\n13612\r\n").unwrap(),
            (2, vec![10976, 13612])
        );
        assert!(parse_listpids_output_strict("").is_err());
        assert!(parse_listpids_output_strict("not_a_number\r\n").is_err());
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
            probe_error: None,
            target_states: states,
            shadow_count: 0,
            missing_count: 0,
            trailing_slash_count: 0,
            stale_removed_count: 0,
            quarantine_dir: None,
            chrome_profile: None,
            codex_auth_profile: None,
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
            managed_boxes: Some(vec!["box1".to_string()]),
            enable_cdp_theme_daemon: true,
            enabled_agents: vec!["antigravity".to_string()],
            ..AppConfig::default()
        };

        let snap_before = get_sandbox_snapshot(&cfg);
        assert!(snap_before.managed[0].stale_removed_count >= 6);
        assert_eq!(snap_before.managed[0].shadow_count, 1);

        let mock_ops = MockRuntimeOps::stopped();
        let res = sync_all_sandboxes_with_ops(
            &mut cfg,
            &cfg_file,
            None,
            "#00cc66",
            false,
            &mock_ops,
        )
        .unwrap();
        assert_eq!(res.quarantined_conflicts.len(), 0);
        assert_eq!(res.rescued_files, 0);
        assert!(res.backfill_failures.is_empty());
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
            managed_boxes: Some(vec!["box1".to_string()]),
            enabled_agents: vec!["antigravity".to_string()],
            ..AppConfig::default()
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
            managed_boxes: Some(vec!["box1".to_string()]),
            enabled_agents: vec!["antigravity".to_string()],
            ..AppConfig::default()
        };

        let mock_ops = MockRuntimeOps::stopped();
        assert!(sync_all_sandboxes_with_ops(&mut cfg, &cfg_file, Some("DefaultBox"), "#00cc66", false, &mock_ops).is_err());
        assert!(update_existing_sandbox_with_ops(&mut cfg, &cfg_file, "box1", "GlobalSettings", "#00cc66", &mock_ops).is_err());

        update_existing_sandbox_with_ops(&mut cfg, &cfg_file, "box1", "box1_renamed", "#3399ff", &mock_ops).unwrap();
        assert!(!section_root.join("box1").exists());
        assert!(section_root.join("box1_renamed").join("data").exists());
        assert!(!global_root.join("box1_renamed").exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_cli_command_has_no_proxy_environment_injection() {
        let workdir = Path::new(r"E:\Projects\My 'App' (v2)\src");
        let cli = Path::new(r"C:\Program Files\NodeJS\claude.cmd");
        let encoded = build_powershell_encoded_command("box'1", "Claude", workdir, cli);
        assert!(!encoded.contains(' '));
        assert!(!encoded.contains('"'));
        let decoded = decode_base64_utf16le(&encoded);
        assert!(!decoded.to_ascii_lowercase().contains("$env:"));
        assert!(!decoded.contains("代理"));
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
            managed_boxes: Some(vec!["box1".to_string()]),
            removed_conflict_dll_dirs: vec![r"D:\OS\MacType".to_string()],
            enabled_agents: vec!["antigravity".to_string()],
            ..AppConfig::default()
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

    #[test]
    fn test_legacy_relay_fields_ignored_without_data_loss() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{
                "enableLocalRelay": true,
                "localRelayPort": "invalid",
                "managedBoxes": ["box1"],
                "enabledAgents": ["codex"],
                "boxChromeProfiles": {"box1": "Profile 14"},
                "boxCodexAuthProfiles": {"box1": "work"},
                "enableCdpThemeDaemon": true,
                "protectInstallDirs": false
            }"#,
        )
        .unwrap();
        assert!(cfg.is_box_managed("box1"));
        assert_eq!(cfg.enabled_agents, ["codex"]);
        assert_eq!(cfg.get_box_chrome_profile("box1"), Some("Profile 14"));
        assert_eq!(cfg.get_box_codex_auth_profile("box1"), Some("work"));
        assert!(cfg.enable_cdp_theme_daemon);
    }

    #[test]
    fn test_saved_config_omits_legacy_relay_fields() {
        let tmp = make_temp_test_dir("legacy_relay_cfg");
        let path = tmp.join("config.json");
        fs::write(
            &path,
            r#"{"enableLocalRelay":false,"localRelayPort":17890,"projectDirs":["E:\\Projects"]}"#,
        )
        .unwrap();
        let cfg = AppConfig::load(&path, None);
        assert!(cfg.load_error.is_none());
        cfg.save(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(saved.get("enableLocalRelay").is_none());
        assert!(saved.get("localRelayPort").is_none());
        assert!(saved.get("projectDirs").is_none());
        assert_eq!(saved["removedProjectDirs"][0], r"E:\Projects");
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn test_chrome_breakout_rule_preserved_after_sync() {
        let cfg = AppConfig::default();
        let mut lines = vec!["[box1]".to_string(), "Enabled=y".to_string()];
        for _ in 0..2 {
            apply_sync_rules_in_memory(&mut lines, &cfg, &["box1".to_string()]);
            let (start, end) = find_section_bounds(&lines, "box1").unwrap();
            let count = lines[start + 1..end]
                .iter()
                .filter(|line| line.eq_ignore_ascii_case("BreakoutProcess=chrome.exe"))
                .count();
            assert_eq!(count, 1);
        }
    }

    #[test]
    fn test_gui_launch_and_wake_have_no_proxy_args() {
        let exe = Path::new(r"C:\Apps\Antigravity\Antigravity.exe");
        assert_eq!(build_electron_gui_target_args(false), ["--no-sandbox"]);
        assert_eq!(
            build_electron_gui_target_args(true),
            ["--no-sandbox", "--remote-debugging-port=0"]
        );
        assert_eq!(
            build_electron_gui_start_args("runaanis06", exe, true),
            vec![
                "/box:runaanis06",
                r"C:\Apps\Antigravity\Antigravity.exe",
                "--no-sandbox",
                "--remote-debugging-port=0",
            ]
        );

        let plain = build_electron_gui_start_args("wwcc671", exe, false);
        assert_eq!(
            plain,
            vec![
                "/box:wwcc671",
                r"C:\Apps\Antigravity\Antigravity.exe",
                "--no-sandbox",
            ]
        );
    }

    #[test]
    fn test_antigravity_preset_isolates_theme_daemon_temp_files() {
        let cfg = AppConfig {
            enabled_agents: vec!["antigravity".to_string()],
            ..AppConfig::default()
        };
        let writes = required_write_paths(&cfg);
        assert!(writes.iter().any(|p| p == r"%LocalAppData%\Temp\ag-theme-daemon.log"));
        assert!(writes.iter().any(|p| p == r"%LocalAppData%\Temp\ag-cdp-relaunch-guard.json"));
        assert!(writes.iter().any(|p| p == r"%LocalAppData%\Temp\ag-win32-lnk-sig.json"));
    }

    #[test]
    fn test_wincred_target_matcher_and_host_guard() {
        assert!(winapi::is_antigravity_wincred_target("gemini:antigravity"));
        assert!(winapi::is_antigravity_wincred_target("gemini:antigravity-cli"));
        assert!(winapi::is_antigravity_wincred_target("Antigravity"));
        assert!(winapi::is_antigravity_wincred_target("jetski_oauth_token"));
        assert!(!winapi::is_antigravity_wincred_target("WindowsLive:target=virtualapp/didlogical"));
        assert!(!winapi::is_antigravity_wincred_target("GitHub - https://github.com"));

        let res = winapi::tombstone_antigravity_wincred_with_guard(false, AntigravityIsolation::Full);
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("宿主机"));
    }

    #[test]
    fn test_account_chrome_profile_mismatch_warning() {
        let tmp = make_temp_test_dir("chrome_acc_mismatch");
        let ini = tmp.join("Sandboxie.ini");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");

        let chrome_dir = host_home.join(r"AppData\Local\Google\Chrome\User Data");
        fs::create_dir_all(&chrome_dir).unwrap();
        fs::write(
            chrome_dir.join("Local State"),
            r#"{"profile":{"info_cache":{"Profile 14":{"name":"Box1","user_name":"expected@gmail.com"}}}}"#,
        )
        .unwrap();

        let box_ag_dir = sb_root
            .join("box1")
            .join(r"user\current\AppData\Roaming\Antigravity");
        fs::create_dir_all(&box_ag_dir).unwrap();
        fs::write(
            box_ag_dir.join("app_storage.json"),
            r#"{"agy.onboarding.lastLoginUsername":"other@gmail.com"}"#,
        )
        .unwrap();

        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        let mut profiles = HashMap::new();
        profiles.insert("box1".to_string(), "Profile 14".to_string());

        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            enable_cdp_theme_daemon: true,
            box_chrome_profiles: profiles,
            enabled_agents: vec!["antigravity".to_string()],
            ..AppConfig::default()
        };

        let snap = get_sandbox_snapshot(&cfg);
        let warn = snap.managed[0].account_warning.as_deref().unwrap();
        assert!(warn.contains("不一致"));
        assert!(warn.contains("other@gmail.com"));
        assert!(warn.contains("expected@gmail.com"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_remove_existing_sandbox_rejects_empty_and_protects_root() {
        let tmp = make_temp_test_dir("remove_guard");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let sb_root = tmp.join("Sandboxes");
        let sentinel = sb_root.join("other_box").join("important.txt");
        fs::create_dir_all(sentinel.parent().unwrap()).unwrap();
        fs::write(&sentinel, b"KEEP_ME").unwrap();
        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        let mut cfg = AppConfig {
            user_home: tmp.join("home").to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            ..AppConfig::default()
        };

        assert!(remove_existing_sandbox(&mut cfg, &cfg_file, "", true).is_err());
        assert!(remove_existing_sandbox(&mut cfg, &cfg_file, "DefaultBox", true).is_err());
        assert!(remove_existing_sandbox(&mut cfg, &cfg_file, "nonexistent_box", true).is_err());
        assert!(!is_safe_box_data_dir_to_delete(&sb_root, "box1", &cfg));
        assert!(!is_safe_box_data_dir_to_delete(Path::new(r"C:\"), "box1", &cfg));
        assert!(sentinel.exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_create_box_refuses_hijacking_existing_unmanaged_box() {
        let tmp = make_temp_test_dir("no_hijack_unmanaged");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&sb_root).unwrap();
        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[BrowserThrowaway]\r\nEnabled=y\r\nAutoDelete=y\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        let mut cfg = AppConfig {
            user_home: tmp.join("home").to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec![]),
            ..AppConfig::default()
        };

        let res = sync_all_sandboxes(&mut cfg, &cfg_file, Some("browserthrowaway"), "#00cc66", false);
        assert!(res.is_err());
        assert!(!cfg.is_box_managed("BrowserThrowaway"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_claude_credentials_isolated_and_disabled_gui_read_path_cleaned() {
        let tmp = make_temp_test_dir("claude_cred_and_readpath");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");
        let fake_cursor_dir = tmp.join("Apps").join("Cursor");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&fake_cursor_dir).unwrap();
        let fake_cursor_exe = fake_cursor_dir.join("Cursor.exe");
        fs::write(&fake_cursor_exe, b"stub").unwrap();

        let mut custom = HashMap::new();
        custom.insert("cursor".to_string(), fake_cursor_exe.to_string_lossy().into_owned());

        let mut cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            enabled_agents: vec!["claude_code".to_string(), "antigravity".to_string()],
            custom_tool_paths: custom,
            ..AppConfig::default()
        };

        let writes = required_write_paths(&cfg);
        assert!(writes
            .iter()
            .any(|p| p.ends_with(r"\.claude\.credentials.json*")));

        let u = host_home.to_string_lossy().into_owned();
        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nReadFilePath={}\r\nOpenCredentials=y\r\nOpenFilePath={u}\\.agents\r\n",
                sb_root.display(),
                fake_cursor_dir.display()
            ),
        )
        .unwrap();

        let snap_before = get_sandbox_snapshot(&cfg);
        assert!(snap_before.managed[0].stale_removed_count >= 2);
        assert!(check_open_credentials_error(&cfg, "box1").is_some());

        sync_all_sandboxes(&mut cfg, &cfg_file, None, "#00cc66", false).unwrap();
        let lines = read_ini_lines_auto(&ini).unwrap();
        let (s, e) = find_section_bounds(&lines, "box1").unwrap();
        let sec = &lines[s..e];
        assert!(!sec
            .iter()
            .any(|l| l.eq_ignore_ascii_case(&format!("ReadFilePath={}", fake_cursor_dir.display()))));
        assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case("OpenCredentials=y")));
        assert!(check_open_credentials_error(&cfg, "box1").is_none());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_case_insensitive_ini_grouping_and_user_home_expansion() {
        let tmp = make_temp_test_dir("grouping_ci_user");
        let ini = tmp.join("Sandboxie.ini");
        let host_home = tmp.join("CustomHomeUser");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();

        let mut lines = vec![
            "[GlobalSettings]".to_string(),
            format!("FileRootPath={}\\%USER%\\%SANDBOX%", sb_root.display()),
            "[UserSettings_1234]".to_string(),
            "boxgrouping=:DefaultBox,(WorkGroup:box1,box2)".to_string(),
            "[box1]".to_string(),
            "Enabled=y".to_string(),
            "bordercolor=#3399ff,ttl".to_string(),
        ];

        ensure_box_in_grouping(&mut lines, Some("box1"), "box1_v2");
        assert!(lines
            .iter()
            .any(|l| l == "BoxGrouping=:DefaultBox,(WorkGroup:box1_v2,box2)"));
        remove_box_from_grouping(&mut lines, "box1_v2");
        assert!(lines
            .iter()
            .any(|l| l == "BoxGrouping=:DefaultBox,(WorkGroup:box2)"));
        remove_box_from_grouping(&mut lines, "box2");
        assert!(lines.iter().any(|l| l == "BoxGrouping=:DefaultBox"));

        fs::write(&ini, lines.join("\r\n")).unwrap();
        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: tmp.join("Fallback").to_string_lossy().into_owned(),
            ..AppConfig::default()
        };
        let resolved = resolve_box_data_dir(&cfg, &lines, "box1");
        assert_eq!(resolved, sb_root.join("CustomHomeUser").join("box1"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_corrupt_config_no_duplicate_backup_when_disabled() {
        let tmp = make_temp_test_dir("corrupt_no_dup");
        let cfg_file = tmp.join("config.json");
        fs::write(&cfg_file, "{ broken").unwrap();

        let c1 = AppConfig::load(&cfg_file, None);
        assert!(c1.load_error.is_some());
        let c2 = AppConfig::load_with_backup(&cfg_file, None, false);
        assert!(c2.load_error.is_some());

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
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn failed_isolation_or_bound_browser_prevents_launch() {
        let mut req = PrepareBoxRequest {
            launch_exe: Some("never-run.exe".into()),
            ..Default::default()
        };
        assert!(prepare_launch_error(&req, PREPARE_BIT_WINCRED_FAILED).is_some());
        assert!(prepare_launch_error(&req, PREPARE_BIT_CHROME_FAILED).is_none());
        req.chrome_profile = Some("Profile 1".into());
        assert!(prepare_launch_error(&req, PREPARE_BIT_CHROME_FAILED).is_some());
        assert!(prepare_launch_error(&req, 0).is_none());
    }

    #[test]
    fn test_prepare_box_with_guard_refuses_host() {
        let req = PrepareBoxRequest {
            apply_chrome: true,
            chrome_exe: r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_string(),
            clear_wincred: Some(AntigravityIsolation::Full),
            launch_exe: Some("notepad.exe".to_string()),
            ..PrepareBoxRequest::default()
        };
        assert_eq!(prepare_box_with_guard(false, &req), PREPARE_EXIT_NOT_IN_SANDBOX);
    }

    #[test]
    fn test_multiline_box_grouping_rename_create_remove() {
        // Subgroup line appearing BEFORE root line must still update in-place without duplicating to root
        let mut lines = vec![
            "[GlobalSettings]".to_string(),
            "[UserSettings_1234]".to_string(),
            "BoxGrouping=Work:box1,box2".to_string(),
            "BoxGrouping=:DefaultBox,Work".to_string(),
            "[box1]".to_string(),
            "Enabled=y".to_string(),
        ];

        ensure_box_in_grouping(&mut lines, Some("box1"), "box1_v2");
        assert_eq!(lines[2], "BoxGrouping=Work:box1_v2,box2");
        assert_eq!(lines[3], "BoxGrouping=:DefaultBox,Work");

        // Creating a new box appends to root line
        ensure_box_in_grouping(&mut lines, None, "box3");
        assert_eq!(lines[2], "BoxGrouping=Work:box1_v2,box2");
        assert_eq!(lines[3], "BoxGrouping=:DefaultBox,Work,box3");

        // Removing a box from subgroup removes it without touching root
        remove_box_from_grouping(&mut lines, "box1_v2");
        assert_eq!(lines[2], "BoxGrouping=Work:box2");
        assert_eq!(lines[3], "BoxGrouping=:DefaultBox,Work,box3");

        // When no root line exists, creating a new box inserts a root BoxGrouping=: line
        let mut no_root = vec![
            "[UserSettings_1234]".to_string(),
            "BoxGrouping=Work:box1".to_string(),
            "[box1]".to_string(),
        ];
        ensure_box_in_grouping(&mut no_root, None, "box_new");
        assert_eq!(no_root[1], "BoxGrouping=Work:box1");
        assert_eq!(no_root[2], "BoxGrouping=:box_new");
    }

    #[test]
    fn test_open_credentials_truthy_variants_and_global_vs_box_error() {
        let tmp = make_temp_test_dir("open_cred_variants");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();

        let mut cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string(), "box2".to_string()]),
            ..AppConfig::default()
        };

        // Case 1: GlobalSettings has OpenCredentials=yes -> must tell user to edit [GlobalSettings] manually
        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nOpenCredentials=yes\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nOpenCredentials=true\r\n\r\n[box2]\r\nEnabled=y\r\nOpenCredentials=1\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        let snap = get_sandbox_snapshot(&cfg);
        assert!(snap.managed.iter().all(|b| b.stale_removed_count >= 1));

        let err_global_and_box = check_open_credentials_error(&cfg, "box1").unwrap();
        assert!(err_global_and_box.contains("[GlobalSettings]"));
        assert!(err_global_and_box.contains("手动"));

        // Sync cleans box1/box2, leaving only GlobalSettings
        sync_all_sandboxes(&mut cfg, &cfg_file, None, "#00cc66", false).unwrap();
        let lines = read_ini_lines_auto(&ini).unwrap();
        let (s1, e1) = find_section_bounds(&lines, "box1").unwrap();
        assert!(!lines[s1..e1].iter().any(|l| is_truthy_open_credentials_line(l)));
        let (s2, e2) = find_section_bounds(&lines, "box2").unwrap();
        assert!(!lines[s2..e2].iter().any(|l| is_truthy_open_credentials_line(l)));

        let err_global_only = check_open_credentials_error(&cfg, "box1").unwrap();
        assert!(err_global_only.contains("[GlobalSettings]"));
        assert!(err_global_only.contains("手动"));

        // Case 2: Only box1 has OpenCredentials=yes -> must suggest sync
        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nOpenCredentials=yes\r\n",
                sb_root.display()
            ),
        )
        .unwrap();
        let err_box_only = check_open_credentials_error(&cfg, "box1").unwrap();
        assert!(err_box_only.contains("同步配置"));
        assert!(!err_box_only.contains("[GlobalSettings]"));

        sync_all_sandboxes(&mut cfg, &cfg_file, None, "#00cc66", false).unwrap();
        assert!(check_open_credentials_error(&cfg, "box1").is_none());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_clean_sandbox_antigravity_auth_files_corrupt_and_gemini() {
        let tmp = make_temp_test_dir("clean_auth_files");
        let box_user = tmp.join(r"box1\user\current");
        let ag_dir = box_user.join(r"AppData\Roaming\Antigravity");
        let gemini_dir = box_user.join(".gemini");
        fs::create_dir_all(&ag_dir).unwrap();
        fs::create_dir_all(&gemini_dir).unwrap();

        let app_storage = ag_dir.join("app_storage.json");
        let g_accounts = gemini_dir.join("google_accounts.json");
        let oauth_creds = gemini_dir.join("oauth_creds.json");

        // Valid app_storage.json + Gemini files
        fs::write(
            &app_storage,
            r#"{"agy.onboarding.lastLoginUsername":"alice@example.com","other":1}"#,
        )
        .unwrap();
        fs::write(&g_accounts, r#"{"active":"alice@example.com"}"#).unwrap();
        fs::write(&oauth_creds, r#"{"token":"secret"}"#).unwrap();

        let extras = [
            AG_USER_SCOPE, UNIFIED_SESSION, WINCRED_TOMBSTONE_MARKER_FILE, UNIFIED_MARKER,
            r".gemini\antigravity-unified-session.123.tmp",
            r".gemini\google_accounts.json.bak", r".gemini\OAUTH_CREDS.JSON.tmp",
        ];
        for rel in extras {
            fs::write(box_user.join(rel), b"test").unwrap();
        }
        let settings = gemini_dir.join("settings.json");
        fs::write(&settings, b"shared").unwrap();
        let notes = clean_sandbox_antigravity_auth_files(&box_user).unwrap();
        for rel in extras {
            assert!(!box_user.join(rel).exists(), "left behind {rel}");
        }
        assert_eq!(fs::read(settings).unwrap(), b"shared");
        assert!(notes.is_empty());
        let updated: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&app_storage).unwrap()).unwrap();
        assert!(updated.get("agy.onboarding.lastLoginUsername").is_none());
        assert_eq!(updated.get("other").and_then(|v| v.as_i64()), Some(1));
        assert!(!g_accounts.exists());
        assert!(!oauth_creds.exists());

        // Corrupt app_storage.json must be quarantined to `.corrupt-*` with a warning note instead of deleted
        fs::write(&app_storage, "{truncated json").unwrap();
        let notes2 = clean_sandbox_antigravity_auth_files(&box_user).unwrap();
        assert_eq!(notes2.len(), 1);
        assert!(notes2[0].contains(".corrupt-"));
        assert!(!app_storage.exists());
        let corrupt_backups: Vec<_> = fs::read_dir(&ag_dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("app_storage.json.corrupt-")
            })
            .collect();
        assert_eq!(corrupt_backups.len(), 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_normalize_windows_dir_path_preserves_drive_root() {
        assert_eq!(normalize_windows_dir_path(r"E:\"), r"E:\");
        assert_eq!(normalize_windows_dir_path(r"E:\\"), r"E:\");
        assert_eq!(normalize_windows_dir_path(r" C:\ "), r"C:\");
        assert_eq!(normalize_windows_dir_path(r"E:\Projects\"), r"E:\Projects");
        assert_eq!(normalize_windows_dir_path(r"E:\Projects\\"), r"E:\Projects");
        assert_eq!(normalize_rule_key(r"OpenFilePath=E:\"), r"openfilepath=e:\");

        let tmp = make_temp_test_dir("drive_root_path");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();

        let test_drive = if host_home
            .to_string_lossy()
            .to_ascii_lowercase()
            .starts_with("e:")
        {
            r"Z:\"
        } else {
            r"E:\"
        };
        let mut cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            ..AppConfig::default()
        };
        assert_eq!(normalize_windows_dir_path(test_drive), test_drive);
        assert!(required_open_pipe_paths().iter().any(|p| p == test_drive));

        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nOpenFilePath={test_drive}\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        let snap = get_sandbox_snapshot(&cfg);
        assert_eq!(snap.managed[0].trailing_slash_count, 0);

        sync_all_sandboxes(&mut cfg, &cfg_file, None, "#00cc66", false).unwrap();
        let lines = read_ini_lines_auto(&ini).unwrap();
        assert!(lines.iter().any(|l| l == &format!("OpenFilePath={test_drive}")));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_hide_message_case_insensitive_sync() {
        let tmp = make_temp_test_dir("hide_msg_ci");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();

        let mut cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            ..AppConfig::default()
        };

        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[UserSettings_1234]\r\nsbiectrl_hidemessage=2205,foo\r\nsbiectrl_hidemessage=2189,bar\r\n\r\n[box1]\r\nEnabled=y\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        sync_all_sandboxes(&mut cfg, &cfg_file, None, "#00cc66", false).unwrap();
        let lines = read_ini_lines_auto(&ini).unwrap();
        let (us, ue) = find_section_bounds(&lines, "UserSettings_1234").unwrap();
        let count_2205 = lines[us + 1..ue]
            .iter()
            .filter(|l| strip_prefix_ascii_ci(l.trim(), "SbieCtrl_HideMessage=2205").is_some())
            .count();
        let count_2189 = lines[us + 1..ue]
            .iter()
            .filter(|l| strip_prefix_ascii_ci(l.trim(), "SbieCtrl_HideMessage=2189").is_some())
            .count();
        assert_eq!(count_2205, 1);
        assert_eq!(count_2189, 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_backfill_skips_ntfs_directory_junction() {
        let tmp = make_temp_test_dir("junction_skip");
        let external = tmp.join("external_cache");
        let q_root = tmp.join("quarantine");
        let q_nm = q_root.join(".gemini").join("config").join("node_modules");
        let junction_path = q_nm.join("linked_pkg");
        let host_root = tmp.join("host_home");
        fs::create_dir_all(&external).unwrap();
        fs::create_dir_all(&q_nm).unwrap();
        fs::create_dir_all(&host_root).unwrap();
        fs::write(external.join("secret.txt"), b"DO_NOT_COPY").unwrap();
        fs::write(q_nm.join("local.txt"), b"SAFE_LOCAL").unwrap();

        let status = Command::new("cmd.exe")
            .args([
                "/c",
                "mklink",
                "/J",
                &junction_path.to_string_lossy(),
                &external.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .expect("failed to run mklink /J");
        assert!(status.success(), "mklink /J should succeed on local NTFS");

        let meta = fs::symlink_metadata(&junction_path).unwrap();
        assert!(
            is_reparse_point_or_symlink(&meta),
            "NTFS junction must be detected as a reparse point"
        );

        let mut rescued = 0usize;
        let mut conflicts = Vec::new();
        let mut failures = Vec::new();
        backfill_missing_only_from_quarantine(
            "box1",
            &q_root,
            &q_nm,
            &host_root,
            &mut rescued,
            &mut conflicts,
            &mut failures,
        );
        assert!(failures.is_empty());

        assert_eq!(rescued, 1);
        assert!(host_root
            .join(".gemini")
            .join("config")
            .join("node_modules")
            .join("local.txt")
            .is_file());
        assert!(!host_root
            .join(".gemini")
            .join("config")
            .join("node_modules")
            .join("linked_pkg")
            .join("secret.txt")
            .exists());

        let _ = fs::remove_dir(&junction_path);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_global_file_root_without_sandbox_var_and_safe_delete_guards() {
        let tmp = make_temp_test_dir("safe_delete_guards");
        let sb_root = tmp.join("Sandboxes");
        let host_home = tmp.join("Users").join("alice");
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&host_home).unwrap();

        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.join("Sbie").to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            ..AppConfig::default()
        };

        let lines = vec![
            "[GlobalSettings]".to_string(),
            format!("FileRootPath={}\\%USER%", sb_root.display()),
            "[box1]".to_string(),
            "Enabled=y".to_string(),
        ];
        let resolved = resolve_box_data_dir(&cfg, &lines, "box1");
        assert_eq!(resolved, sb_root.join("alice").join("box1"));

        // Must block parent traversal, forward-slash system dirs, and unrelated dirs
        assert!(!is_safe_box_data_dir_to_delete(
            &tmp.join("Sandboxes").join("..").join("box1"),
            "box1",
            &cfg
        ));
        assert!(!is_safe_box_data_dir_to_delete(
            Path::new("C:/Windows"),
            "Windows",
            &cfg
        ));
        assert!(!is_safe_box_data_dir_to_delete(
            &tmp.join("RandomFolder"),
            "box1",
            &cfg
        ));
        assert!(is_safe_box_data_dir_to_delete(
            &sb_root.join("alice").join("box1"),
            "box1",
            &cfg
        ));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_read_ini_lines_auto_decodes_ansi_and_rejects_corrupt_utf8_bom() {
        let tmp = make_temp_test_dir("ini_encoding");
        let bom_bad = tmp.join("bad_bom.ini");
        fs::write(&bom_bad, [0xEF, 0xBB, 0xBF, 0xFF, 0xFE, b'a']).unwrap();
        assert!(read_ini_lines_auto(&bom_bad).is_err());

        let ansi_ini = tmp.join("ansi.ini");
        // "Open=中文" in GBK (CP936)
        fs::write(&ansi_ini, [b'O', b'p', b'e', b'n', b'=', 0xD6, 0xD0, 0xCE, 0xC4]).unwrap();
        match read_ini_lines_auto(&ansi_ini) {
            Ok(lines) => {
                assert!(!lines[0].contains('\u{FFFD}'));
                assert!(lines[0].starts_with("Open="));
            }
            Err(_) => {
                // On non-GBK ANSI code pages with strict MB_ERR_INVALID_CHARS, rejecting invalid bytes is also safe (no U+FFFD corruption)
            }
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_is_safe_http_url_and_duplicate_section_snapshot() {
        assert!(is_safe_http_url("https://accounts.google.com"));
        assert!(is_safe_http_url("http://127.0.0.1:8080/callback"));
        assert!(!is_safe_http_url("javascript:alert(1)"));
        assert!(!is_safe_http_url("https://example.com & calc.exe"));
        assert!(!is_safe_http_url("https://example.com%TEMP%"));
        assert!(!is_safe_http_url("https://example.com\ncalc"));

        let tmp = make_temp_test_dir("dup_section");
        let ini = tmp.join("Sandboxie.ini");
        let sb_root = tmp.join("Sandboxes");
        let host_home = tmp.join("home");
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&host_home).unwrap();
        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nBorderColor=#00cc66,ttl\r\n\r\n[BOX1]\r\nFakeAdminRights=y\r\nBorderColor=#ef4444,ttl\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            ..AppConfig::default()
        };

        let snap = get_sandbox_snapshot(&cfg);
        assert_eq!(snap.managed.len(), 1);
        assert_eq!(snap.managed[0].border_color, "#00cc66");
        assert_eq!(snap.managed[0].stale_removed_count, 0);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_s01_safe_delete_blocks_protected_subdirs_and_junctions() {
        let tmp = make_temp_test_dir("s01_safe_delete");
        let prog_files_sb_root = tmp.join("Program Files").join("Sandbox");
        let valid_box = prog_files_sb_root.join("box1");
        let unrelated_pf = tmp.join("Program Files").join("SomeApp");
        let host_home = tmp.join("Users").join("alice");
        let home_subdir = host_home.join("box1");
        let external_target = tmp.join("ExternalVictim");
        let junction_box = prog_files_sb_root.join("junc_box");

        fs::create_dir_all(&valid_box).unwrap();
        fs::create_dir_all(&unrelated_pf).unwrap();
        fs::create_dir_all(&home_subdir).unwrap();
        fs::create_dir_all(&external_target).unwrap();

        let status = Command::new("cmd.exe")
            .args([
                "/c",
                "mklink",
                "/J",
                &junction_box.to_string_lossy(),
                &external_target.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(status.success());

        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.join("Sbie").to_string_lossy().into_owned(),
            sandbox_root_dir: prog_files_sb_root.to_string_lossy().into_owned(),
            ..AppConfig::default()
        };

        assert!(is_safe_box_data_dir_to_delete(&valid_box, "box1", &cfg));
        assert!(!is_safe_box_data_dir_to_delete(&home_subdir, "box1", &cfg));
        assert!(!is_safe_box_data_dir_to_delete(&unrelated_pf, "SomeApp", &cfg));
        assert!(!is_safe_box_data_dir_to_delete(
            Path::new(r"C:\Program Files\box1"),
            "box1",
            &cfg
        ));
        assert!(!is_safe_box_data_dir_to_delete(
            Path::new(r"C:\Windows\System32"),
            "System32",
            &cfg
        ));
        assert!(!is_safe_box_data_dir_to_delete(&junction_box, "junc_box", &cfg));

        assert_eq!(
            winapi::parse_service_image_exe_path(r#""D:\Program Files\Sandboxie-Plus\SbieSvc.exe""#),
            Some(PathBuf::from(r"D:\Program Files\Sandboxie-Plus\SbieSvc.exe"))
        );
        assert_eq!(
            winapi::parse_service_image_exe_path(r"\??\C:\Program Files\Sandboxie-Plus\SbieSvc.exe /svc"),
            Some(PathBuf::from(r"C:\Program Files\Sandboxie-Plus\SbieSvc.exe"))
        );

        let _ = fs::remove_dir(&junction_box);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_s02_ini_injection_and_dangerous_open_paths_rejected() {
        let tmp = make_temp_test_dir("s02_ini_inj");
        let ini = tmp.join("Sandboxie.ini");
        let cfg = AppConfig {
            user_home: r"C:\Users\alice".to_string(),
            sandboxie_dir: r"D:\Program Files\Sandboxie-Plus".to_string(),
            ..AppConfig::default()
        };

        assert!(is_safe_user_dir_for_ini_rule(r"E:\SafeProjects", &cfg, true));
        assert!(!is_safe_user_dir_for_ini_rule("E:\\Bad\r\nOpenCredentials=y", &cfg, true));
        assert!(!is_safe_user_dir_for_ini_rule(r"E:\Wild\*", &cfg, true));
        assert!(!is_safe_user_dir_for_ini_rule(r"%AppData%\Evil", &cfg, true));
        assert!(!is_safe_user_dir_for_ini_rule(r"C:\", &cfg, true));
        assert!(!is_safe_user_dir_for_ini_rule(r"C:\Users\alice", &cfg, true));
        assert_eq!(normalize_closed_dll_rule(r"D:\OS\MacType").as_deref(), Some(r"D:\OS\MacType\*"));
        assert!(normalize_closed_dll_rule("D:\\Bad\n[GlobalSettings]").is_none());

        let closed = required_closed_paths(&cfg);
        assert!(closed
            .iter()
            .any(|p| p.eq_ignore_ascii_case(AGENTBOX_LOCAL_DATA_CLOSED_RULE)));
        assert!(!closed.iter().any(|p| p.contains("[GlobalSettings]")));

        assert!(write_ini_lines_atomic(&ini, &["[box1]".to_string(), "OpenFilePath=E:\\x\r\nOpenCredentials=y".to_string()]).is_err());
        assert!(!ini.exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_s03_intermediate_ntfs_junction_blocked_in_quarantine_and_auth_clean() {
        let tmp = make_temp_test_dir("s03_mid_junction");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("host_home");
        let sb_root = tmp.join("Sandboxes");
        let external_host_dir = tmp.join("VictimHostGemini");
        let victim_conv = external_host_dir.join("antigravity").join("conversations");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&victim_conv).unwrap();
        fs::write(victim_conv.join("important.pb"), b"HOST_DATA").unwrap();
        fs::write(external_host_dir.join("google_accounts.json"), b"{\"active\":\"host@example.com\"}").unwrap();

        let box_user = sb_root.join("box1").join(r"user\current");
        fs::create_dir_all(&box_user).unwrap();
        let mid_junction = box_user.join(".gemini");
        let status = Command::new("cmd.exe")
            .args([
                "/c",
                "mklink",
                "/J",
                &mid_junction.to_string_lossy(),
                &external_host_dir.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(status.success());

        // 1) clean_sandbox_antigravity_auth_files must NOT delete host google_accounts.json through `.gemini` junction
        let err = clean_sandbox_antigravity_auth_files(&box_user).unwrap_err();
        assert!(err.contains("安全拦截"));
        assert!(external_host_dir.join("google_accounts.json").is_file());

        // 2) quarantine_and_rescue_shadows must NOT rename host conversations through `.gemini` junction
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
            managed_boxes: Some(vec!["box1".to_string()]),
            enabled_agents: vec!["antigravity".to_string()],
            ..AppConfig::default()
        };
        let mock_ops = MockRuntimeOps::stopped();
        let res = sync_all_sandboxes_with_ops(&mut cfg, &cfg_file, None, "#00cc66", false, &mock_ops).unwrap();
        assert!(!res.backfill_failures.is_empty());
        assert!(victim_conv.join("important.pb").is_file());

        let _ = fs::remove_dir(&mid_junction);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_s04_chrome_profile_and_progid_validators_reject_injection() {
        assert!(is_valid_chrome_profile_dir("Default"));
        assert!(is_valid_chrome_profile_dir("Profile 16"));
        assert!(!is_valid_chrome_profile_dir(r#"Profile 1" --gpu-launcher="calc"#));
        assert!(!is_valid_chrome_profile_dir(r"..\Evil"));
        assert!(!is_valid_chrome_profile_dir("--flag"));
        assert!(!is_valid_chrome_profile_dir("a\\b"));

        assert!(is_valid_progid("MSEdgeHTM"));
        assert!(is_valid_progid("ChromeHTML.ABC_1-2"));
        assert!(!is_valid_progid(r"ChromeHTML\..\..\Evil"));
        assert!(!is_valid_progid("Bad ProgId"));

        let filtered = chrome_profile_target_progids(&[
            "MSEdgeHTM".to_string(),
            r"Bad\Traversal".to_string(),
        ]);
        assert_eq!(filtered, vec!["http", "https", "ChromeHTML", "MSEdgeHTM"]);
    }

    #[test]
    fn test_s05_powershell_escapes_unicode_smart_single_quotes() {
        let workdir = Path::new("E:\\Projects\\Alice\u{2019}s;Write-Host PWN");
        let cli = Path::new("E:\\Bin\\tool\u{2018}v1\u{201A}\u{201B}.cmd");
        let encoded = build_powershell_encoded_command("box1", "Codex", workdir, cli);
        let decoded = decode_base64_utf16le(&encoded);
        assert!(decoded.contains("Alice\u{2019}\u{2019}s;Write-Host PWN"));
        assert!(decoded.contains("tool\u{2018}\u{2018}v1\u{201A}\u{201A}\u{201B}\u{201B}.cmd"));
    }

    #[test]
    fn test_s06_open_credentials_fail_closed_and_template_inheritance() {
        let tmp = make_temp_test_dir("s06_opencred_tpl");
        let ini = tmp.join("Sandboxie.ini");
        let cfg = AppConfig {
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            ..AppConfig::default()
        };
        // Missing INI -> Fail-Closed (must return Some error)
        assert!(check_open_credentials_error(&cfg, "box1").is_some());

        // Template inheritance -> must detect OpenCredentials=y inside referenced template
        fs::write(
            &ini,
            "[GlobalSettings]\r\n\r\n[Template_Local_CustomCred]\r\nOpenCredentials=y\r\n\r\n[box1]\r\nEnabled=y\r\nTemplate=CustomCred\r\n",
        )
        .unwrap();
        let err = check_open_credentials_error(&cfg, "box1").unwrap();
        assert!(err.contains("Template_Local_CustomCred"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_s07_theme_patch_migrated_to_readonly_and_cdp_default_false() {
        assert!(!AppConfig::default().enable_cdp_theme_daemon);

        let tmp = make_temp_test_dir("s07_theme_ro");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        let u = host_home.to_string_lossy().into_owned();

        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nOpenFilePath={u}\\.gemini\\antigravity\\theme-patch\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        let mut cfg = AppConfig {
            user_home: u.clone(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            enabled_agents: vec!["antigravity".to_string()],
            ..AppConfig::default()
        };
        let mock_ops = MockRuntimeOps::stopped();
        sync_all_sandboxes_with_ops(&mut cfg, &cfg_file, None, "#00cc66", false, &mock_ops).unwrap();

        let lines = read_ini_lines_auto(&ini).unwrap();
        let (s, e) = find_section_bounds(&lines, "box1").unwrap();
        let sec = &lines[s..e];
        assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(
            r"OpenFilePath={u}\.gemini\antigravity\theme-patch"
        ))));
        assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(
            r"ReadFilePath={u}\.gemini\antigravity\theme-patch"
        ))));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_s08_url_and_box_name_validation() {
        assert!(!is_safe_http_url("https://example.com/a!b"));
        assert!(!is_safe_http_url("https://example.com/(test)"));
        assert!(!is_safe_http_url("https://example.com;calc"));
        let cfg = AppConfig::default();
        assert!(matches!(probe_box_pids(&cfg, "bad box"), BoxPidProbe::Unknown(_)));
        assert!(test_box_chrome_breakout(&cfg, "bad box", "https://accounts.google.com").is_err());
        assert!(launch_target_in_box(&cfg, "bad box", "ag_agent").is_err());
    }

    #[test]
    fn test_b01_corrupt_config_safe_reset_creates_backup_before_overwrite() {
        let tmp = make_temp_test_dir("b01_safe_reset");
        let cfg_file = tmp.join("config.json");
        fs::write(&cfg_file, "{ runtime corruption").unwrap();

        let loaded = AppConfig::load_with_backup(&cfg_file, None, false);
        assert!(loaded.load_error.is_some());
        assert!(loaded.load_backup_path.is_none());

        let (fresh, bak) =
            AppConfig::reset_corrupt_config_safely(&cfg_file, loaded.load_backup_path.as_deref())
                .unwrap();
        assert!(fresh.load_error.is_none());
        assert_eq!(AppConfig::load(&cfg_file, None).managed_boxes, Some(Vec::new()));
        let bak_path = bak.expect("must create backup before overwriting");
        assert_eq!(fs::read_to_string(&bak_path).unwrap(), "{ runtime corruption");
        let reloaded = AppConfig::load(&cfg_file, None);
        assert!(reloaded.load_error.is_none());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_b03_backfill_records_copy_and_reparse_failures() {
        let tmp = make_temp_test_dir("b03_backfill_fail");
        let q_root = tmp.join("quarantine");
        let host_root = tmp.join("host_home");
        let q_sub = q_root.join(".gemini").join("config");
        fs::create_dir_all(&q_sub).unwrap();
        fs::write(q_sub.join("good.json"), b"OK").unwrap();

        // Plant a directory where a file expects a parent that is actually a regular file on host
        fs::create_dir_all(host_root.join(".gemini")).unwrap();
        fs::write(host_root.join(".gemini").join("config"), b"FILE_NOT_DIR").unwrap();

        let mut rescued = 0usize;
        let mut conflicts = Vec::new();
        let mut failures = Vec::new();
        backfill_missing_only_from_quarantine(
            "box1",
            &q_root,
            &q_sub,
            &host_root,
            &mut rescued,
            &mut conflicts,
            &mut failures,
        );
        assert_eq!(rescued, 0);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].rel_path.contains("good.json"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_b04_i02_i06_three_state_probe_no_kill_on_config_only_and_reload_error() {
        let tmp = make_temp_test_dir("b04_i02_i06");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let sb_root = tmp.join("Sandboxes");
        fs::create_dir_all(&sb_root).unwrap();
        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        let mut cfg = AppConfig {
            user_home: tmp.join("home").to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            ..AppConfig::default()
        };

        // I-02: config-only delete on a running box must refuse WITHOUT calling terminate
        let running_ops = MockRuntimeOps::running(vec![1234]);
        let err = remove_existing_sandbox_with_ops(&mut cfg, &cfg_file, "box1", false, &running_ops)
            .unwrap_err();
        assert!(err.contains("不会强行终止"));
        assert_eq!(running_ops.terminate_count(), 0);

        // B-04: unknown probe state must refuse delete and rename
        let unknown_ops = MockRuntimeOps::unknown("probe timeout");
        assert!(remove_existing_sandbox_with_ops(&mut cfg, &cfg_file, "box1", false, &unknown_ops).is_err());
        assert!(matches!(
            stop_box_and_wait_with_ops(&cfg, "box1", 500, &unknown_ops),
            StopBoxOutcome::ProbeFailed(_)
        ));

        // I-06: reload failure must be surfaced in SyncResult
        let reload_fail_ops = MockRuntimeOps::stopped().with_reload_err("reload exit 1");
        let res = sync_all_sandboxes_with_ops(&mut cfg, &cfg_file, None, "#00cc66", false, &reload_fail_ops)
            .unwrap();
        assert_eq!(res.reload_error.as_deref(), Some("reload exit 1"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_i04_utf16_strict_decoding_rejects_odd_bytes_and_unpaired_surrogates() {
        let tmp = make_temp_test_dir("i04_utf16");

        // Valid UTF-16LE
        let valid_le = tmp.join("valid_le.ini");
        let mut bytes = vec![0xFF, 0xFE];
        for u in "[box1]\r\nOpen=中文".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(&valid_le, &bytes).unwrap();
        let lines = read_ini_lines_auto(&valid_le).unwrap();
        assert_eq!(lines, vec!["[box1]", "Open=中文"]);

        // Valid UTF-16BE
        let valid_be = tmp.join("valid_be.ini");
        let mut bytes_be = vec![0xFE, 0xFF];
        for u in "[box1]".encode_utf16() {
            bytes_be.extend_from_slice(&u.to_be_bytes());
        }
        fs::write(&valid_be, &bytes_be).unwrap();
        assert_eq!(read_ini_lines_auto(&valid_be).unwrap(), vec!["[box1]"]);

        // Odd byte count UTF-16LE -> Err
        let odd_le = tmp.join("odd_le.ini");
        fs::write(&odd_le, [0xFF, 0xFE, b'a', 0x00, 0x41]).unwrap();
        assert!(read_ini_lines_auto(&odd_le).is_err());

        // Unpaired surrogate UTF-16LE (0xD800) -> Err
        let bad_surrogate = tmp.join("bad_surr.ini");
        fs::write(&bad_surrogate, [0xFF, 0xFE, 0x00, 0xD8]).unwrap();
        assert!(read_ini_lines_auto(&bad_surrogate).is_err());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_i07_backup_rotation_preserves_manual_user_backups() {
        let tmp = make_temp_test_dir("i07_bak_rotate");
        let ini = tmp.join("Sandboxie.ini");
        fs::write(&ini, "[GlobalSettings]\r\n").unwrap();

        let manual = tmp.join("Sandboxie.ini.manual.bak");
        let custom = tmp.join("Sandboxie.ini.before_upgrade.bak");
        fs::write(&manual, "MANUAL_KEEP").unwrap();
        fs::write(&custom, "CUSTOM_KEEP").unwrap();

        for i in 1..=12 {
            let p = tmp.join(format!("Sandboxie.ini.20260101-1200{:02}.bak", i));
            fs::write(&p, format!("auto {i}")).unwrap();
        }

        assert!(is_agentbox_timestamped_backup_name(
            "Sandboxie.ini.20260101-120001.bak",
            "Sandboxie.ini"
        ));
        assert!(is_agentbox_timestamped_backup_name(
            "Sandboxie.ini.20260101-120001-2.bak",
            "Sandboxie.ini"
        ));
        assert!(!is_agentbox_timestamped_backup_name(
            "Sandboxie.ini.manual.bak",
            "Sandboxie.ini"
        ));

        backup_ini_timestamped(&ini).unwrap();
        assert!(manual.is_file());
        assert!(custom.is_file());

        let auto_count = fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .map(|n| is_agentbox_timestamped_backup_name(n, "Sandboxie.ini"))
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(auto_count, 10);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_i05_command_timeout_kills_hung_process() {
        let mut cmd = Command::new("ping.exe");
        cmd.args(["-n", "6", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW);
        let started = Instant::now();
        let err = run_command_output_with_timeout(&mut cmd, 200, "test_ping").unwrap_err();
        assert!(err.contains("超时"));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    fn encode_base64url_nopad(data: &[u8]) -> String {
        encode_base64(data)
            .replace('+', "-")
            .replace('/', "_")
            .trim_end_matches('=')
            .to_string()
    }

    fn make_synthetic_jwt(payload_json: &str) -> String {
        let header = encode_base64url_nopad(br#"{"alg":"RS256","typ":"JWT"}"#);
        let payload = encode_base64url_nopad(payload_json.as_bytes());
        format!("{header}.{payload}.synthetic_sig_not_secret")
    }

    #[test]
    fn test_gpt_jwt_probe_extracts_email_and_plan_without_leaking_tokens() {
        let jwt_pro = make_synthetic_jwt(
            r#"{"email":"alice@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"pro"}}"#,
        );
        let raw_pro = format!(
            r#"{{"OPENAI_API_KEY":"sk-test-secret-999","tokens":{{"id_token":"{jwt_pro}","access_token":"SECRET_ACCESS_TOKEN_XYZ","refresh_token":"SECRET_REFRESH_TOKEN_XYZ"}}}}"#
        );
        let disp = agents::probe_codex_auth_json_display(&raw_pro).unwrap();
        assert_eq!(disp, "alice@example.com (Pro)");
        assert!(!disp.contains("SECRET_"));
        assert!(!disp.contains("sk-test-secret"));

        let jwt_no_plan = make_synthetic_jwt(r#"{"email":"bob@example.com"}"#);
        let raw_no_plan = format!(r#"{{"tokens":{{"id_token":"{jwt_no_plan}"}}}}"#);
        assert_eq!(
            agents::probe_codex_auth_json_display(&raw_no_plan).as_deref(),
            Some("bob@example.com")
        );

        assert_eq!(
            agents::probe_codex_auth_json_display(r#"{"OPENAI_API_KEY":"sk-live-xxx"}"#).as_deref(),
            Some("API Key 认证")
        );
        // 0-byte Sandboxie deletion tombstone or corrupt JSON must yield None
        assert_eq!(agents::probe_codex_auth_json_display(""), None);
        assert_eq!(agents::probe_codex_auth_json_display("{bad"), None);

        // Verify 0-byte Sandboxie deletion tombstone on disk is treated as logged-out (None)
        let tmp = make_temp_test_dir("gpt_tombstone_probe");
        fs::create_dir_all(tmp.join(".codex")).unwrap();
        fs::write(tmp.join(r".codex\auth.json"), b"").unwrap();
        assert_eq!(agents::probe_preset_account("codex", &tmp), None);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_gpt_duplicate_account_detection_normalizes_plan_suffix() {
        assert_eq!(
            agents::normalize_account_identity_for_dedup("Alice@Example.com (Pro)").as_deref(),
            Some("alice@example.com")
        );
        assert_eq!(
            agents::normalize_account_identity_for_dedup("API Key 认证"),
            None
        );

        let tmp = make_temp_test_dir("gpt_dedup");
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let sbie_dir = tmp.join("Sbie");
        fs::create_dir_all(host_home.join(".codex")).unwrap();
        fs::create_dir_all(&sbie_dir).unwrap();

        let jwt_alice_pro = make_synthetic_jwt(
            r#"{"email":"alice@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"pro"}}"#,
        );
        let jwt_alice_plus = make_synthetic_jwt(
            r#"{"email":"ALICE@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"plus"}}"#,
        );
        let jwt_bob_plus = make_synthetic_jwt(
            r#"{"email":"bob@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"plus"}}"#,
        );

        fs::write(
            host_home.join(r".codex\auth.json"),
            format!(r#"{{"tokens":{{"id_token":"{jwt_alice_pro}"}}}}"#),
        )
        .unwrap();

        for (bname, jwt) in [
            ("gpt1", &jwt_alice_plus),
            ("gpt2", &jwt_bob_plus),
            ("gpt3", &jwt_bob_plus),
        ] {
            let u = sb_root.join(bname).join(r"user\current\.codex");
            fs::create_dir_all(&u).unwrap();
            fs::write(
                u.join("auth.json"),
                format!(r#"{{"tokens":{{"id_token":"{jwt}"}}}}"#),
            )
            .unwrap();
        }

        fs::write(
            sbie_dir.join("Sandboxie.ini"),
            "[GlobalSettings]\r\n[gpt1]\r\nEnabled=y\r\n[gpt2]\r\nEnabled=y\r\n[gpt3]\r\nEnabled=y\r\n",
        )
        .unwrap();

        let mut cfg = AppConfig::default();
        cfg.sandboxie_dir = sbie_dir.to_string_lossy().into_owned();
        cfg.sandbox_root_dir = sb_root.to_string_lossy().into_owned();
        cfg.user_home = host_home.to_string_lossy().into_owned();
        cfg.enabled_agents = vec!["codex".to_string()];
        cfg.managed_boxes = Some(vec![
            "gpt1".to_string(),
            "gpt2".to_string(),
            "gpt3".to_string(),
        ]);

        let snap = get_sandbox_snapshot(&cfg);
        assert_eq!(
            snap.host_accounts.get("codex").map(String::as_str),
            Some("alice@example.com (Pro)")
        );
        let b1 = snap.managed.iter().find(|b| b.name == "gpt1").unwrap();
        let b2 = snap.managed.iter().find(|b| b.name == "gpt2").unwrap();
        let b3 = snap.managed.iter().find(|b| b.name == "gpt3").unwrap();
        assert!(b1
            .account_warning
            .as_deref()
            .unwrap_or("")
            .contains("GPT 与宿主机账号重复"));
        assert!(b2
            .account_warning
            .as_deref()
            .unwrap_or("")
            .contains("GPT 与其他沙箱账号重复"));
        assert!(b3
            .account_warning
            .as_deref()
            .unwrap_or("")
            .contains("GPT 与其他沙箱账号重复"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_codex_preset_isolates_desktop_and_cli_runtime_state() {
        let tmp = make_temp_test_dir("codex_preset_rules");
        let winapps_dir = tmp.join(r"AppData\Local\Microsoft\WindowsApps\OpenAI.Codex_2p2nqsd0c76g0");
        fs::create_dir_all(&winapps_dir).unwrap();
        assert!(!is_safe_install_dir(
            &winapps_dir,
            &tmp.to_string_lossy()
        ));
        assert!(!is_safe_install_dir(
            winapps_dir.parent().unwrap(),
            &tmp.to_string_lossy()
        ));

        let mut cfg = AppConfig::default();
        cfg.user_home = r"C:\Users\demo".to_string();
        cfg.enabled_agents = vec!["codex".to_string()];

        let opens = required_open_paths(&cfg);
        let writes = required_write_paths(&cfg);

        for shared in [
            r"C:\Users\demo\.codex\AGENTS.md",
            r"C:\Users\demo\.codex\config.toml",
            r"C:\Users\demo\.codex\skills",
            r"C:\Users\demo\.codex\rules",
            r"C:\Users\demo\.codex\plugins",
        ] {
            assert!(
                opens.iter().any(|p| p.eq_ignore_ascii_case(shared)),
                "missing shared OpenFilePath: {shared}"
            );
        }
        for must_not_share in [
            r"C:\Users\demo\.codex\sessions",
            r"C:\Users\demo\.codex\archived_sessions",
            r"C:\Users\demo\.codex\memories",
            r"C:\Users\demo\.codex\history.jsonl",
        ] {
            assert!(
                !opens.iter().any(|p| p.eq_ignore_ascii_case(must_not_share)),
                "multi-sandbox conflicting path must not be OpenFilePath: {must_not_share}"
            );
        }

        for isolated in [
            r"C:\Users\demo\.codex\auth.json",
            r"C:\Users\demo\.codex\auth.json.*",
            r"C:\Users\demo\.codex\.agentbox_codex_profile",
            r"C:\Users\demo\.codex\sessions",
            r"C:\Users\demo\.codex\archived_sessions",
            r"C:\Users\demo\.codex\memories",
            r"C:\Users\demo\.codex\history.jsonl",
            r"C:\Users\demo\.codex\models_cache.json*",
            r"C:\Users\demo\.codex\app-server-daemon",
            r"C:\Users\demo\.codex\.codex-global-state.json*",
            r"C:\Users\demo\.codex\*.sqlite*",
            r"C:\Users\demo\.codex\.sqlite-maintenance.lock",
            r"C:\Users\demo\.codex\memories_*.sqlite*",
            r"C:\Users\demo\.codex\state_*.sqlite*",
            r"C:\Users\demo\.codex\slash_command_usage.lock",
            r"C:\Users\demo\.codex\tui-thread-reference-capabilities",
            r"C:\Users\demo\.codex\node_repl",
            r"C:\Users\demo\.codex\.sandbox",
            r"%AppData%\Codex",
            r"%AppData%\ChatGPT",
            r"%AppData%\OpenAI",
            r"%LocalAppData%\OpenAI\Codex",
            r"%LocalAppData%\Packages\OpenAI.Codex_*",
            r"%LocalAppData%\Packages\OpenAI.ChatGPT_*",
        ] {
            assert!(
                writes.iter().any(|p| p.eq_ignore_ascii_case(isolated)),
                "missing isolated WriteFilePath: {isolated}"
            );
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn atomic_write_rules_upgrade_and_roll_back_without_touching_shared_files() {
        let tmp = make_temp_test_dir("atomic_rules");
        let mut cfg = AppConfig {
            user_home: tmp.join("home").display().to_string(),
            sandboxie_dir: tmp.display().to_string(),
            sandbox_root_dir: tmp.join("boxes").display().to_string(),
            enabled_agents: BUILTIN_PRESETS.iter().map(|p| p.id.into()).collect(),
            ..AppConfig::default()
        };
        let u = &cfg.user_home;
        let mut lines = vec!["[box1]".to_string()];
        let expected = [
            r".gemini\google_accounts.json", r".gemini\oauth_creds.json",
            r".gemini\antigravity-unified-session", r".gemini\installation_id",
            r".gemini\antigravity\installation_id", r".gemini\antigravity-cli\installation_id",
            r".gemini\antigravity\agyhub_summaries_proto.pb",
            r".gemini\antigravity-cli\jetbox_summaries_proto.pb",
            r".gemini\antigravity\antigravity_state.pbtxt",
            r".gemini\antigravity-cli\jetski_state.pbtxt",
            r".cursor\ide_state.json", r".codeium\windsurf\user_settings.pb",
            r".claude.json", r".claude\.credentials.json", r".codex\models_cache.json",
            r".gemini\state.json",
        ];
        for rel in expected {
            lines.push(format!(r"WriteFilePath={u}\{rel}"));
            lines.push(format!(r"OpenFilePath={u}\{rel}"));
        }
        let custom = format!(r"WriteFilePath={u}\.gemini\custom.json");
        lines.push(custom.clone());
        let boxes = ["box1".into()];
        apply_sync_rules_in_memory(&mut lines, &cfg, &boxes);
        let synced = lines.clone();
        apply_sync_rules_in_memory(&mut lines, &cfg, &boxes);
        assert_eq!(lines, synced);
        for rel in expected {
            let exact = format!(r"WriteFilePath={u}\{rel}");
            assert!(!lines.contains(&exact));
            assert!(!lines.contains(&format!(r"OpenFilePath={u}\{rel}")));
            assert!(lines.contains(&format!("{exact}*")), "{rel}");
            assert!(overlaps_isolated_path(&format!("{exact}.uuid.tmp"), &format!("{exact}*")));
        }
        for shared in required_open_paths(&cfg) {
            assert!(!required_write_paths(&cfg).iter().any(|p| overlaps_isolated_path(&shared, p)),
                "shared path covered: {shared}");
        }
        cfg.enabled_agents = vec!["gemini_cli".into()];
        apply_sync_rules_in_memory(&mut lines, &cfg, &boxes);
        assert!(lines.contains(&custom));
        assert!(lines.contains(&format!("WriteFilePath={PSTORE_PATH}")));
        assert!(lines.contains(&format!(r"WriteFilePath={u}\.gemini\google_accounts.json*")));
        assert!(!lines.iter().any(|s| s.contains("antigravity-unified")));
        assert!(lines.iter().any(|s| s == r"OpenPipePath=C:\"));
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn antigravity_atomic_rename_uses_only_the_exact_parent_under_full_host_access() {
        let tmp = make_temp_test_dir("ag_rename");
        let mut cfg = AppConfig {
            user_home: r"C:\Users\demo".into(),
            sandboxie_dir: tmp.display().to_string(),
            sandbox_root_dir: tmp.join("boxes").display().to_string(),
            managed_boxes: Some(vec!["box1".into()]),
            enabled_agents: vec!["antigravity".into()],
            ..AppConfig::default()
        };
        let boxes = ["box1".into()];
        let mut lines = vec!["[box1]".into(), "Enabled=y".into()];
        let parent = r"WriteFilePath=|C:\Users\demo\.gemini\antigravity";
        apply_sync_rules_in_memory(&mut lines, &cfg, &boxes);
        assert!(lines.iter().any(|l| l == parent));
        assert!(lines.iter().any(|l| l == r"OpenPipePath=C:\"));
        assert!(!lines.iter().any(|l| l == r"WriteFilePath=C:\Users\demo\.gemini\antigravity"));
        assert!(lines.iter().any(|l| l == r"OpenFilePath=C:\Users\demo\.gemini\antigravity\presence"));

        // An older synchronized box has the file patterns but lacks the parent handle rule.
        let synced = lines.clone();
        lines.retain(|l| l != parent);
        fs::write(cfg.ini_path(), lines.join("\r\n")).unwrap();
        assert_eq!(get_sandbox_snapshot(&cfg).managed[0].missing_count, 1);
        assert!(check_antigravity_auth_isolation_error(&cfg, "box1").unwrap().contains(parent));
        apply_sync_rules_in_memory(&mut lines, &cfg, &boxes);
        assert_eq!(lines.iter().filter(|l| *l == parent).count(), 1);
        fs::write(cfg.ini_path(), lines.join("\r\n")).unwrap();
        assert_eq!(check_antigravity_auth_isolation_error(&cfg, "box1"), None);

        cfg.enabled_agents = vec!["codex".into()];
        let mut lines = synced;
        apply_sync_rules_in_memory(&mut lines, &cfg, &boxes);
        assert!(!lines.iter().any(|l| l == parent));
        let _ = fs::remove_dir_all(&tmp);
    }

    fn make_codex_sync_fixture(tag: &str, enabled_agents: &[&str]) -> (PathBuf, AppConfig, Vec<String>, Vec<String>) {
        let tmp = make_temp_test_dir(tag);
        let cfg = AppConfig {
            user_home: r"C:\Users\demo".into(),
            sandboxie_dir: tmp.display().to_string(),
            sandbox_root_dir: tmp.join("boxes").display().to_string(),
            managed_boxes: Some(vec!["box1".into()]),
            enabled_agents: enabled_agents.iter().map(|s| (*s).into()).collect(),
            ..AppConfig::default()
        };
        let boxes = vec!["box1".into()];
        let mut lines = vec!["[box1]".into(), "Enabled=y".into()];
        apply_sync_rules_in_memory(&mut lines, &cfg, &boxes);
        fs::write(cfg.ini_path(), lines.join("\r\n")).unwrap();
        (tmp, cfg, boxes, lines)
    }

    #[test]
    fn codex_auth_temp_prefix_is_isolated() {
        let (tmp, cfg, _boxes, lines) = make_codex_sync_fixture("codex_auth_tmp", &["codex"]);
        let temp_pat = r"WriteFilePath=C:\Users\demo\.codex\.auth-*";
        assert!(required_write_paths(&cfg).iter().any(|p| p == r"C:\Users\demo\.codex\.auth-*"));
        assert!(lines.iter().any(|l| l == temp_pat));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_parent_uses_exact_normal_rule() {
        let (tmp, cfg, _boxes, lines) = make_codex_sync_fixture("codex_normal_parent", &["codex"]);
        let normal_parent = r"NormalFilePath=|C:\Users\demo\.codex";
        let write_parent = r"WriteFilePath=|C:\Users\demo\.codex";
        assert_eq!(required_normal_paths(&cfg), vec![r"|C:\Users\demo\.codex".to_string()]);
        assert!(!required_write_paths(&cfg).iter().any(|p| p.eq_ignore_ascii_case(r"|C:\Users\demo\.codex")));
        assert!(lines.iter().any(|l| l == normal_parent));
        assert!(!lines.iter().any(|l| l == write_parent));
        assert!(!lines.iter().any(|l| l == r"WriteFilePath=C:\Users\demo\.codex"));
        assert!(lines.iter().any(|l| l == r"OpenPipePath=C:\"));
        assert_eq!(check_gpt_auth_isolation_error(&cfg, "box1"), None);
        assert!(box_has_codex_auth_write_isolation_rule(&cfg, "box1"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_shared_paths_remain_open() {
        let (tmp, cfg, _boxes, lines) = make_codex_sync_fixture("codex_shared_open", &["codex"]);
        for shared in [
            r"OpenFilePath=C:\Users\demo\.codex\AGENTS.md",
            r"OpenFilePath=C:\Users\demo\.codex\config.toml",
            r"OpenFilePath=C:\Users\demo\.codex\skills",
            r"OpenFilePath=C:\Users\demo\.codex\rules",
            r"OpenFilePath=C:\Users\demo\.codex\plugins",
        ] {
            assert!(lines.iter().any(|l| l == shared), "missing shared rule {shared}");
        }
        for shared in required_open_paths(&cfg) {
            assert!(
                !required_write_paths(&cfg)
                    .iter()
                    .any(|p| overlaps_isolated_path(&shared, p)),
                "shared path covered by WriteFilePath: {shared}"
            );
        }
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_and_antigravity_coexist_in_preflight() {
        let (tmp, cfg, _boxes, lines) =
            make_codex_sync_fixture("codex_ag_coexist", &["antigravity", "codex"]);
        assert!(lines.iter().any(|l| l == r"NormalFilePath=|C:\Users\demo\.codex"));
        assert!(lines.iter().any(|l| l == r"WriteFilePath=|C:\Users\demo\.gemini\antigravity"));
        assert!(!lines.iter().any(|l| l == r"WriteFilePath=|C:\Users\demo\.codex"));
        assert_eq!(check_gpt_auth_isolation_error(&cfg, "box1"), None);
        assert_eq!(check_antigravity_auth_isolation_error(&cfg, "box1"), None);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_missing_normal_parent_and_auth_temp_block_preflight() {
        let (tmp, cfg, _boxes, synced) = make_codex_sync_fixture("codex_missing_rules", &["codex"]);
        for missing in [
            r"NormalFilePath=|C:\Users\demo\.codex",
            r"WriteFilePath=C:\Users\demo\.codex\.auth-*",
        ] {
            let mut stale_lines = synced.clone();
            stale_lines.retain(|l| l != missing);
            fs::write(cfg.ini_path(), stale_lines.join("\r\n")).unwrap();
            assert_eq!(get_sandbox_snapshot(&cfg).managed[0].missing_count, 1);
            assert!(
                check_gpt_auth_isolation_error(&cfg, "box1")
                    .unwrap()
                    .contains(missing),
                "preflight must report missing {missing}"
            );
            assert!(!box_has_codex_auth_write_isolation_rule(&cfg, "box1"));
        }
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_legacy_write_parent_is_retired() {
        let (tmp, cfg, boxes, synced) = make_codex_sync_fixture("codex_retire_legacy", &["codex"]);
        let legacy = r"WriteFilePath=|C:\Users\demo\.codex";
        let mut with_legacy = synced.clone();
        with_legacy.push(legacy.into());
        fs::write(cfg.ini_path(), with_legacy.join("\r\n")).unwrap();
        assert!(
            check_gpt_auth_isolation_error(&cfg, "box1").is_some(),
            "legacy WriteFilePath=|.codex must fail preflight"
        );
        assert!(!box_has_codex_auth_write_isolation_rule(&cfg, "box1"));

        apply_sync_rules_in_memory(&mut with_legacy, &cfg, &boxes);
        assert!(!with_legacy.iter().any(|l| l == legacy));
        assert_eq!(
            with_legacy
                .iter()
                .filter(|l| *l == r"NormalFilePath=|C:\Users\demo\.codex")
                .count(),
            1
        );
        fs::write(cfg.ini_path(), with_legacy.join("\r\n")).unwrap();
        assert_eq!(check_gpt_auth_isolation_error(&cfg, "box1"), None);
        assert!(box_has_codex_auth_write_isolation_rule(&cfg, "box1"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_sync_is_idempotent_and_disabled_retires_managed_rules() {
        let (tmp, mut cfg, boxes, synced) =
            make_codex_sync_fixture("codex_idempotent_retire", &["codex"]);
        let parent = r"NormalFilePath=|C:\Users\demo\.codex";
        let temp_pat = r"WriteFilePath=C:\Users\demo\.codex\.auth-*";
        let mut resynced = synced.clone();
        resynced.retain(|l| l != parent && l != temp_pat);
        apply_sync_rules_in_memory(&mut resynced, &cfg, &boxes);
        assert_eq!(resynced.iter().filter(|l| *l == parent).count(), 1);
        assert_eq!(resynced.iter().filter(|l| *l == temp_pat).count(), 1);
        let once = resynced.clone();
        apply_sync_rules_in_memory(&mut resynced, &cfg, &boxes);
        assert_eq!(resynced, once);

        cfg.enabled_agents = vec!["antigravity".into()];
        let mut retired = synced;
        apply_sync_rules_in_memory(&mut retired, &cfg, &boxes);
        assert!(!retired.iter().any(|l| l == parent));
        assert!(!retired.iter().any(|l| l == temp_pat));
        assert!(required_normal_paths(&cfg).is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_inherited_and_process_scoped_conflicts_fail_closed() {
        let (tmp, cfg, _boxes, synced) = make_codex_sync_fixture("codex_conflicts", &["codex"]);

        // Direct conflicts in [box1]
        for bad in [
            r"OpenFilePath=|C:\Users\demo\.codex",
            r"OpenFilePath=|C:\Users\demo\.codex\",
            r"OpenPipePath=|C:\Users\demo\.codex",
            r"ReadFilePath=|C:\Users\demo\.codex",
            r"NormalFilePath=codex.exe,|C:\Users\demo\.codex",
            r"WriteFilePath=|C:\Users\demo\.codex",
            r"WriteFilePath=|C:\Users\demo\.codex\",
            r"OpenFilePath=C:\Users\demo\.codex\.auth-abc123",
        ] {
            let mut bad_lines = synced.clone();
            bad_lines.push(bad.into());
            fs::write(cfg.ini_path(), bad_lines.join("\r\n")).unwrap();
            assert!(
                check_gpt_auth_isolation_error(&cfg, "box1").is_some(),
                "must reject conflicting rule: {bad}"
            );
        }

        // GlobalSettings inheritance conflict
        let mut global_lines = vec![
            "[GlobalSettings]".into(),
            r"NormalFilePath=|C:\Users\demo\.codex".into(),
        ];
        global_lines.extend(synced.clone());
        fs::write(cfg.ini_path(), global_lines.join("\r\n")).unwrap();
        assert!(
            check_gpt_auth_isolation_error(&cfg, "box1").is_some(),
            "must reject GlobalSettings NormalFilePath=|.codex"
        );

        // Recursive Template inheritance conflict
        let mut tpl_lines = vec![
            "[Template_Outer]".into(),
            "Template=Inner".into(),
            "[Template_Inner]".into(),
            r"NormalFilePath=|C:\Users\demo\.codex".into(),
        ];
        tpl_lines.extend(synced);
        tpl_lines.push("Template=Outer".into());
        fs::write(cfg.ini_path(), tpl_lines.join("\r\n")).unwrap();
        assert!(
            check_gpt_auth_isolation_error(&cfg, "box1").is_some(),
            "must reject recursive Template NormalFilePath=|.codex"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_auth_temp_cleanup_preserves_directories_and_rejects_reparse_points() {
        let tmp = make_temp_test_dir("codex_auth_cleanup");
        let root = tmp.join("clean_root");
        let codex_dir = root.join(".codex");
        let auth_dir = codex_dir.join(".auth-backup");
        let auth_dir_file = auth_dir.join("keep.txt");
        let victim = tmp.join("external_victim");
        let victim_file = victim.join("secret.txt");
        fs::create_dir_all(&auth_dir).unwrap();
        fs::create_dir_all(&victim).unwrap();
        fs::write(codex_dir.join(".auth-stale01"), b"secret").unwrap();
        fs::write(&auth_dir_file, b"keep-dir").unwrap();
        fs::write(codex_dir.join("config.toml"), b"model = \"gpt\"").unwrap();
        fs::write(&victim_file, b"victim").unwrap();

        let junction = codex_dir.join(".auth-linkdir");
        let status = Command::new("cmd.exe")
            .args([
                "/c",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &victim.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(status.success());

        let notes = clean_sandbox_gpt_auth_files(&root);
        assert!(
            notes.iter().any(|n| n.contains("安全拦截") && n.contains(".auth-linkdir")),
            "expected reparse point intercept note, got: {notes:?}"
        );
        assert!(!codex_dir.join(".auth-stale01").exists());
        assert!(auth_dir.is_dir(), ".auth-* directory must be preserved");
        assert!(auth_dir_file.is_file());
        assert!(codex_dir.join("config.toml").is_file());
        assert!(victim_file.is_file(), "reparse target must not be deleted");

        let _ = fs::remove_dir(&junction);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_temp_login_box_rules_isolation_and_ownership() {
        let tmp = make_temp_test_dir("codex_temp_rules");
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let sbie_dir = tmp.join("Sbie");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&sbie_dir).unwrap();
        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: sbie_dir.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec![]),
            enabled_agents: vec!["codex".into()],
            ..AppConfig::default()
        };
        let ini_path = cfg.ini_path();
        fs::write(&ini_path, "[GlobalSettings]\r\n").unwrap();
        assert_eq!(
            inspect_temp_codex_login_box(&cfg, None),
            TempCodexLoginBoxStatus::Missing
        );
        // Reserved name cannot be used for managed boxes
        assert!(validate_box_name_for_manage(CODEX_LOGIN_BOX).is_err());

        // Official ensure writes minimal standard-isolation section and owner record
        let mock = MockRuntimeOps::stopped();
        assert!(ensure_temp_codex_login_box_with_ops(&cfg, &mock).unwrap().is_none());
        assert_eq!(
            inspect_temp_codex_login_box(&cfg, None),
            TempCodexLoginBoxStatus::Ready
        );
        let lines = read_ini_lines_auto(&ini_path).unwrap();
        let spec = build_temp_codex_login_section_lines(&cfg, &lines).unwrap();
        assert!(!spec.iter().any(|l| l.starts_with("OpenPipePath=")));
        assert!(!spec.iter().any(|l| l.starts_with("OpenFilePath=")));
        assert!(!spec.iter().any(|l| l.starts_with("NormalFilePath=")));
        assert!(!spec.iter().any(|l| l.starts_with("BreakoutProcess=")));
        assert!(!spec.iter().any(|l| l.starts_with("RecoverFolder=")));
        assert!(spec.iter().any(|l| l == "OriginalToken=n"));
        assert!(spec.iter().any(|l| l == "DontOpenForBoxed=y"));
        assert!(spec.iter().any(|l| l == "BlockNetworkFiles=y"));
        assert!(spec.iter().any(|l| l == "AutoRecover=n"));
        assert!(spec.iter().any(|l| l == "AutoDelete=n"));
        assert!(spec.iter().any(|l| l == &format!(r"WriteFilePath={}\.codex", host_home.display())));
        assert!(!spec.iter().any(|l| l == &format!(r"WriteFilePath=|{}\.codex", host_home.display())));
        assert!(spec.iter().any(|l| l == &format!("ClosedFilePath={AGENTBOX_LOCAL_DATA_CLOSED_RULE}")));

        // Hidden from managed & unmanaged snapshot lists once owned
        let snap = get_sandbox_snapshot(&cfg);
        assert!(snap.managed.is_empty());
        assert!(!snap.unmanaged_names.iter().any(|n| is_internal_codex_login_box(n)));

        // Legacy edit/remove must reject internal box
        let mut cfg_mut = cfg.clone();
        let cfg_path = tmp.join("config.json");
        assert!(update_existing_sandbox_with_ops(&mut cfg_mut, &cfg_path, CODEX_LOGIN_BOX, "Other", "#00cc66", &mock).is_err());
        assert!(remove_existing_sandbox_with_ops(&mut cfg_mut, &cfg_path, CODEX_LOGIN_BOX, false, &mock).is_err());

        // Inheritance / process-scoped / OpenCredentials / OpenKeyPath conflicts fail closed
        for bad_line in [
            "OpenCredentials=y",
            "OpenProtectedStorage=y",
            "UseRuleSpecificity=y",
            "NoSecurityIsolation=y",
            r"OpenPipePath=C:\",
            r"OpenPipePath=codex.exe,C:\",
            r"OpenPipePath=\Device\Mup\*",
            r"OpenFilePath=%USERPROFILE%\.codex",
            r"OpenIpcPath=\RPC Control\protected_storage",
            r"OpenKeyPath=HKCR\http",
            r"OpenKeyPath=HKCU\Software\AgentBox",
        ] {
            let mut bad_ini = vec!["[GlobalSettings]".to_string(), bad_line.to_string()];
            bad_ini.extend(lines[1..].iter().cloned());
            assert!(
                check_temp_codex_login_box_isolation_error(&cfg, &bad_ini).is_some(),
                "expected conflict for {bad_line}"
            );
        }

        // Realistic Sandboxie-Plus Templates.ini (including BaseNamedObjects OpenIpcPath wildcards)
        // must NOT trigger false-positive Unsafe on \RPC Control\protected_storage.
        fs::write(
            sbie_dir.join("Templates.ini"),
            concat!(
                "[DefaultTemplates]\r\n",
                "Template=OpenWinInetCache\r\n",
                "Template=OnScreenKeyboard\r\n",
                "Template=WeTypeIME\r\n",
                "Template=Edge_Fix\r\n",
                "Template=OfficeClickToRun\r\n",
                "Template=WindowsLive\r\n",
                "[Template_OpenWinInetCache]\r\n",
                "OpenIpcPath=*\\BaseNamedObjects\\windows_webcache_counters_*\r\n",
                "[Template_OnScreenKeyboard]\r\n",
                "OpenIpcPath=*\\BaseNamedObjects*\\UIA_CONNECT_EVENT_*\r\n",
                "[Template_WeTypeIME]\r\n",
                "OpenFilePath=%LocalAppData%\\WeType\\cache\r\n",
                "[Template_Edge_Fix]\r\n",
                "OpenFilePath=%LocalAppData%\\Microsoft\\Edge\\User Data\\Crashpad\r\n",
                "[Template_OfficeClickToRun]\r\n",
                "OpenIpcPath=*\\BaseNamedObjects\\ClickToRun_*\r\n",
                "[Template_WindowsLive]\r\n",
                "OpenFilePath=%LocalAppData%\\Microsoft\\Windows Live\\cache\r\n",
            ),
        )
        .unwrap();
        assert_eq!(
            inspect_temp_codex_login_box(&cfg, Some(&lines)),
            TempCodexLoginBoxStatus::Ready
        );
        assert!(!ipc_rule_matches_protected_storage(
            r"*\BaseNamedObjects\windows_webcache_counters_*"
        ));
        assert!(!ipc_rule_matches_protected_storage(
            r"*\BaseNamedObjects*\UIA_CONNECT_EVENT_*"
        ));
        for bad_ipc in [
            "*",
            r"*\*",
            r"*\protected_storage",
            r"*\protected*",
            r"\RPC Control\*",
            r"\RPC Control\protected_storage",
        ] {
            assert!(
                ipc_rule_matches_protected_storage(bad_ipc),
                "expected IPC rule to match protected_storage: {bad_ipc}"
            );
            let mut bad_ini = vec!["[GlobalSettings]".to_string(), format!("OpenIpcPath={bad_ipc}")];
            bad_ini.extend(lines[1..].iter().cloned());
            assert!(
                matches!(
                    inspect_temp_codex_login_box(&cfg, Some(&bad_ini)),
                    TempCodexLoginBoxStatus::Unsafe(_)
                ),
                "expected Unsafe for OpenIpcPath={bad_ipc}"
            );
        }

        // Removing owner file turns section into OwnershipConflict (never auto-adopted)
        fs::remove_file(cfg.codex_login_owner_path()).unwrap();
        assert!(matches!(
            inspect_temp_codex_login_box(&cfg, None),
            TempCodexLoginBoxStatus::OwnershipConflict(_)
        ));
        let snap2 = get_sandbox_snapshot(&cfg);
        assert!(snap2.unmanaged_names.iter().any(|n| is_internal_codex_login_box(n)));

        // Re-ensure refuses to overwrite OwnershipConflict
        assert!(ensure_temp_codex_login_box_with_ops(&cfg, &mock).is_err());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_temp_login_oauth_url_and_browser_plans() {
        let valid = "https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_123&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback&scope=openid";
        assert_eq!(validate_codex_oauth_url(valid).as_deref(), Ok(valid));
        for bad in [
            "http://auth.openai.com/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback",
            "https://evil.example/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback",
            "https://auth.openai.com/oauth/authorize?redirect_uri=https%3A%2F%2Fevil.example%2Fauth%2Fcallback",
            "https://auth.openai.com/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A80%2Fauth%2Fcallback",
            "https://auth.openai.com/oauth/authorize?a=\"b&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback",
            "https://user@auth.openai.com/oauth/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback",
        ] {
            assert!(validate_codex_oauth_url(bad).is_err(), "should reject {bad}");
        }

        let tmp = make_temp_test_dir("codex_browser_plan");
        let fake_chrome = tmp.join("chrome.exe");
        fs::write(&fake_chrome, b"MZ").unwrap();
        let mut cfg = AppConfig {
            user_home: tmp.join("Home").to_string_lossy().into_owned(),
            chrome_exe: fake_chrome.to_string_lossy().into_owned(),
            ..AppConfig::default()
        };
        let sid = "1700000000-1234-abcdef01";

        // TemporaryChrome uses isolated --user-data-dir + --incognito and NO --profile-directory
        match build_temp_login_browser_launch(&cfg, sid, &CodexLoginBrowser::TemporaryChrome, valid)
            .unwrap()
        {
            BrowserLaunchPlan::Chrome { args, .. } => {
                assert!(args.iter().any(|a| a.starts_with("--user-data-dir=")));
                assert!(args.iter().any(|a| a == "--incognito"));
                assert!(!args.iter().any(|a| a.starts_with("--profile-directory=")));
                assert!(!args.iter().any(|a| a == "--no-sandbox"));
            }
            _ => panic!("expected Chrome launch plan"),
        }

        // SystemDefault works even when Chrome is missing
        cfg.chrome_exe.clear();
        assert!(matches!(
            build_temp_login_browser_launch(&cfg, sid, &CodexLoginBrowser::SystemDefault, valid),
            Ok(BrowserLaunchPlan::SystemDefault { .. })
        ));
        // Missing Chrome MUST NOT silently downgrade TemporaryChrome
        assert!(
            build_temp_login_browser_launch(&cfg, sid, &CodexLoginBrowser::TemporaryChrome, valid)
                .is_err()
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_temp_login_finalize_cleanup_and_v2_pending() {
        let tmp = make_temp_test_dir("codex_temp_finalize");
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let sbie_dir = tmp.join("Sbie");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&sbie_dir).unwrap();
        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: sbie_dir.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec![]),
            enabled_agents: vec!["codex".into()],
            ..AppConfig::default()
        };
        fs::write(cfg.ini_path(), "[GlobalSettings]\r\n").unwrap();
        let mock_stopped = MockRuntimeOps::stopped();
        ensure_temp_codex_login_box_with_ops(&cfg, &mock_stopped).unwrap();

        let box_root = sb_root.join(CODEX_LOGIN_BOX);
        let auth_path = box_root.join(r"user\current\.codex\auth.json");
        fs::create_dir_all(auth_path.parent().unwrap()).unwrap();
        let make_jwt = |email: &str, plan: &str| {
            let hdr = encode_base64(br#"{"alg":"none"}"#).replace('=', "");
            let pay = encode_base64(
                format!(
                    r#"{{"email":"{email}","https://api.openai.com/auth":{{"chatgpt_plan_type":"{plan}"}}}}"#
                )
                .as_bytes(),
            )
            .replace('=', "");
            format!("{hdr}.{pay}.sig")
        };
        let oauth_bytes = format!(
            r#"{{"tokens":{{"id_token":"{}","access_token":"tok_abc"}}}}"#,
            make_jwt("temp@example.com", "plus")
        )
        .into_bytes();
        // API-key-only file MUST NOT satisfy OAuth login readiness
        fs::write(&auth_path, br#"{"OPENAI_API_KEY":"sk-test-only-1234567890"}"#).unwrap();
        let session = TempCodexLoginSession {
            version: 2,
            session_id: "1700000000-4242-deadbeef".into(),
            started_at: 1700000000,
            phase: TempLoginPhase::Waiting,
            browser: CodexLoginBrowser::TemporaryChrome,
            imported_profile_id: None,
            status_note: String::new(),
        };
        save_temp_pending_login(&cfg, &session, false).unwrap();
        assert!(!is_temp_codex_login_auth_ready(&cfg, &session));

        // Valid OAuth tokens succeed and finalize imports + wipes box_root while keeping owner.json
        fs::write(&auth_path, &oauth_bytes).unwrap();
        assert!(is_temp_codex_login_auth_ready(&cfg, &session));
        // PID unknown must fail closed before import/cleanup
        assert!(
            finalize_temp_codex_login_with_ops(&cfg, &session, &MockRuntimeOps::unknown("boom"))
                .is_err()
        );
        assert!(auth_path.is_file());

        // Create a temporary browser dir to verify cleanup
        let bdir = cfg.codex_login_browser_root().join(&session.session_id);
        fs::create_dir_all(&bdir).unwrap();
        fs::write(bdir.join("prefs"), b"x").unwrap();

        let res = finalize_temp_codex_login_with_ops(&cfg, &session, &mock_stopped).unwrap();
        assert!(res.cleanup_error.is_none());
        assert!(res.imported_profile_id.is_some());
        assert!(res.updated_session.is_none());
        assert!(!box_root.exists());
        assert!(!bdir.exists());
        assert!(cfg.codex_login_owner_path().is_file());
        assert!(load_pending_login(&cfg).unwrap().is_none());
        assert_eq!(list_codex_auth_profiles(&cfg).len(), 1);

        // CleanupPending retry MUST NOT re-import!
        let cleanup_pending = TempCodexLoginSession {
            phase: TempLoginPhase::CleanupPending,
            imported_profile_id: res.imported_profile_id.clone(),
            ..session.clone()
        };
        save_temp_pending_login(&cfg, &cleanup_pending, false).unwrap();
        let retry = finalize_temp_codex_login_with_ops(&cfg, &cleanup_pending, &mock_stopped).unwrap();
        assert!(retry.cleanup_error.is_none());
        assert_eq!(list_codex_auth_profiles(&cfg).len(), 1);

        // Unknown version fails closed; clear_invalid_pending_login preserves pending_login.bak!
        let bak = login_backup_path(&cfg);
        fs::create_dir_all(bak.parent().unwrap()).unwrap();
        fs::write(&bak, b"precious-backup").unwrap();
        fs::write(pending_login_path(&cfg), r#"{"version":99}"#).unwrap();
        assert!(load_pending_login(&cfg).is_err());
        assert!(clear_invalid_pending_login(&cfg).unwrap());
        assert!(bak.is_file());
        assert_eq!(fs::read(&bak).unwrap(), b"precious-backup");

        // Reparse point inside box_root stops cleanup without deleting external target
        let victim = tmp.join("ExternalVictim");
        let victim_file = victim.join("keep.txt");
        fs::create_dir_all(&victim).unwrap();
        fs::write(&victim_file, b"keep").unwrap();
        fs::create_dir_all(&box_root).unwrap();
        let junc = box_root.join("linked");
        let status = Command::new("cmd.exe")
            .args(["/c", "mklink", "/J", &junc.to_string_lossy(), &victim.to_string_lossy()])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(clear_temp_codex_login_box_with_ops(&cfg, None, &box_root, &mock_stopped).is_err());
        assert!(victim_file.is_file());
        let _ = fs::remove_dir(&junc);

        // Sweep removes stale browser dirs, preserves current session dir, and skips junctions
        let keep_dir = cfg.codex_login_browser_root().join("20261220-keep-0001");
        let stale_dir = cfg.codex_login_browser_root().join("20261219-old-0002");
        let junc_dir = cfg.codex_login_browser_root().join("20261219-junc-0003");
        fs::create_dir_all(&keep_dir).unwrap();
        fs::create_dir_all(&stale_dir).unwrap();
        fs::write(keep_dir.join("lock"), b"1").unwrap();
        fs::write(stale_dir.join("old"), b"2").unwrap();
        let st = Command::new("cmd.exe")
            .args(["/c", "mklink", "/J", &junc_dir.to_string_lossy(), &victim.to_string_lossy()])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(st.success());
        sweep_stale_temp_login_browser_dirs(&cfg, Some("20261220-keep-0001"));
        assert!(keep_dir.is_dir());
        assert!(!stale_dir.exists());
        assert!(victim_file.is_file());
        let _ = fs::remove_dir(&junc_dir);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn remove_dir_tree_handles_real_ntfs_readonly_rhs_hardlinks_and_junctions() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
            GetFileAttributesW, SetFileAttributesW,
        };
        let get_attrs = |p: &Path| -> u32 {
            let mut w: Vec<u16> = p.as_os_str().encode_wide().collect();
            w.push(0);
            unsafe { GetFileAttributesW(w.as_ptr()) }
        };
        let set_attrs = |p: &Path, attrs: u32| {
            let mut w: Vec<u16> = p.as_os_str().encode_wide().collect();
            w.push(0);
            let ok = unsafe { SetFileAttributesW(w.as_ptr(), attrs) };
            assert_ne!(ok, 0, "SetFileAttributesW failed for {}", p.display());
        };
        let clear_attrs_for_cleanup = |p: &Path| {
            if p.exists() {
                let mut w: Vec<u16> = p.as_os_str().encode_wide().collect();
                w.push(0);
                unsafe {
                    SetFileAttributesW(w.as_ptr(), windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL);
                }
            }
        };

        let tmp = make_temp_test_dir("ntfs_readonly_del");

        // 1. Empty root directory with FILE_ATTRIBUTE_READONLY
        let ro_empty = tmp.join("ro_empty");
        fs::create_dir_all(&ro_empty).unwrap();
        set_attrs(&ro_empty, FILE_ATTRIBUTE_READONLY);
        assert_ne!(get_attrs(&ro_empty) & FILE_ATTRIBUTE_READONLY, 0);
        remove_dir_tree_no_follow(&ro_empty, &ro_empty).unwrap();
        assert!(matches!(
            fs::symlink_metadata(&ro_empty),
            Err(e) if e.kind() == io::ErrorKind::NotFound
        ));

        // 2. Root directory with READONLY | SYSTEM | HIDDEN
        let rhs_empty = tmp.join("rhs_empty");
        fs::create_dir_all(&rhs_empty).unwrap();
        set_attrs(
            &rhs_empty,
            FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_HIDDEN,
        );
        remove_dir_tree_no_follow(&rhs_empty, &rhs_empty).unwrap();
        assert!(matches!(
            fs::symlink_metadata(&rhs_empty),
            Err(e) if e.kind() == io::ErrorKind::NotFound
        ));

        // 3. Nested read-only dirs + read-only files + RHS desktop.ini and DONT-USE.TXT
        let tree = tmp.join("rhs_tree");
        let sub = tree.join("sub_ro").join("leaf_ro");
        let desktop_ini = tree.join("desktop.ini");
        let dont_use = tree.join("DONT-USE.TXT");
        let ro_file = sub.join("secret.dat");
        fs::create_dir_all(&sub).unwrap();
        fs::write(&desktop_ini, b"[.ShellClassInfo]\r\n").unwrap();
        fs::write(&dont_use, b"sandboxie").unwrap();
        fs::write(&ro_file, b"payload").unwrap();
        set_attrs(
            &desktop_ini,
            FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM,
        );
        set_attrs(
            &dont_use,
            FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM,
        );
        set_attrs(&ro_file, FILE_ATTRIBUTE_READONLY);
        set_attrs(&sub, FILE_ATTRIBUTE_READONLY);
        set_attrs(tree.join("sub_ro").as_path(), FILE_ATTRIBUTE_READONLY);
        set_attrs(&tree, FILE_ATTRIBUTE_READONLY);
        remove_dir_tree_no_follow(&tree, &tree).unwrap();
        assert!(matches!(
            fs::symlink_metadata(&tree),
            Err(e) if e.kind() == io::ErrorKind::NotFound
        ));

        // 4. In-box junction pointing to external READONLY dir containing READONLY file
        let ext_dir = tmp.join("ext_ro_dir");
        let ext_file = ext_dir.join("keep.txt");
        fs::create_dir_all(&ext_dir).unwrap();
        fs::write(&ext_file, b"external-data").unwrap();
        set_attrs(&ext_file, FILE_ATTRIBUTE_READONLY);
        set_attrs(&ext_dir, FILE_ATTRIBUTE_READONLY);

        let box_with_junc = tmp.join("box_with_junc");
        fs::create_dir_all(&box_with_junc).unwrap();
        let inner_junc = box_with_junc.join("junc");
        let st = Command::new("cmd.exe")
            .args([
                "/c",
                "mklink",
                "/J",
                &inner_junc.to_string_lossy(),
                &ext_dir.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(st.success());
        set_attrs(&box_with_junc, FILE_ATTRIBUTE_READONLY);

        let err = remove_dir_tree_no_follow(&box_with_junc, &box_with_junc).unwrap_err();
        assert!(err.contains("安全拦截"), "unexpected err: {err}");
        assert!(ext_dir.is_dir());
        assert_ne!(get_attrs(&ext_dir) & FILE_ATTRIBUTE_READONLY, 0);
        assert_eq!(fs::read(&ext_file).unwrap(), b"external-data");
        assert_ne!(get_attrs(&ext_file) & FILE_ATTRIBUTE_READONLY, 0);
        let _ = fs::remove_dir(&inner_junc);
        clear_attrs_for_cleanup(&box_with_junc);

        // 5. Root itself as junction & ancestor as junction are immediately rejected
        let root_junc = tmp.join("root_junc");
        let st = Command::new("cmd.exe")
            .args([
                "/c",
                "mklink",
                "/J",
                &root_junc.to_string_lossy(),
                &ext_dir.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(st.success());
        assert!(
            remove_dir_tree_no_follow(&root_junc, &root_junc)
                .unwrap_err()
                .contains("安全拦截")
        );
        let child_under_junc = root_junc.join("child");
        assert!(
            remove_dir_tree_no_follow(&child_under_junc, &child_under_junc)
                .unwrap_err()
                .contains("安全拦截")
        );
        assert_ne!(get_attrs(&ext_dir) & FILE_ATTRIBUTE_READONLY, 0);
        assert_ne!(get_attrs(&ext_file) & FILE_ATTRIBUTE_READONLY, 0);
        let _ = fs::remove_dir(&root_junc);

        // 6. Hard link inside box pointing to external READONLY file:
        //    FileDispositionInfoEx deletes only the link while preserving external READONLY bit.
        let hl_box = tmp.join("hl_box");
        fs::create_dir_all(&hl_box).unwrap();
        let hl_path = hl_box.join("linked_secret.txt");
        fs::hard_link(&ext_file, &hl_path).unwrap();
        remove_dir_tree_no_follow(&hl_box, &hl_box).unwrap();
        assert!(matches!(
            fs::symlink_metadata(&hl_box),
            Err(e) if e.kind() == io::ErrorKind::NotFound
        ));
        assert!(ext_file.is_file());
        assert_eq!(fs::read(&ext_file).unwrap(), b"external-data");
        assert_ne!(get_attrs(&ext_file) & FILE_ATTRIBUTE_READONLY, 0);

        // 7. Cancel login entering CleanupPending (imported_profile_id: None) retry creates no profile
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let sbie_dir = tmp.join("Sbie");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&sbie_dir).unwrap();
        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: sbie_dir.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec![]),
            enabled_agents: vec!["codex".into()],
            ..AppConfig::default()
        };
        fs::write(cfg.ini_path(), "[GlobalSettings]\r\n").unwrap();
        let mock_stopped = MockRuntimeOps::stopped();
        ensure_temp_codex_login_box_with_ops(&cfg, &mock_stopped).unwrap();
        let box_root = sb_root.join(CODEX_LOGIN_BOX);
        fs::create_dir_all(&box_root).unwrap();
        set_attrs(&box_root, FILE_ATTRIBUTE_READONLY);
        let canceled = TempCodexLoginSession {
            version: 2,
            session_id: "1700000001-cancel-abcd1234".into(),
            started_at: 1700000001,
            phase: TempLoginPhase::CleanupPending,
            browser: CodexLoginBrowser::TemporaryChrome,
            imported_profile_id: None,
            status_note: String::new(),
        };
        save_temp_pending_login(&cfg, &canceled, false).unwrap();
        let res = finalize_temp_codex_login_with_ops(&cfg, &canceled, &mock_stopped).unwrap();
        assert!(res.cleanup_error.is_none());
        assert!(res.imported_profile_id.is_none());
        assert!(res.updated_session.is_none());
        assert!(matches!(
            fs::symlink_metadata(&box_root),
            Err(e) if e.kind() == io::ErrorKind::NotFound
        ));
        assert!(list_codex_auth_profiles(&cfg).is_empty());
        assert!(load_pending_login(&cfg).unwrap().is_none());

        clear_attrs_for_cleanup(&ext_file);
        clear_attrs_for_cleanup(&ext_dir);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_restore_cleans_auth_temp_files_and_preserves_directories() {
        let tmp = make_temp_test_dir("codex_restore_tmp");
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let box_user = sb_root.join(r"box_runner\user\current");
        let codex_dir = box_user.join(".codex");
        let auth_path = codex_dir.join("auth.json");
        let auth_dir = codex_dir.join(".auth-history");
        let auth_dir_file = auth_dir.join("keep.txt");
        let stale_tmp = codex_dir.join(".auth-leftover");
        fs::create_dir_all(&auth_dir).unwrap();
        fs::write(&auth_dir_file, b"keep").unwrap();
        fs::write(&stale_tmp, b"temp-secret").unwrap();
        fs::write(&auth_path, br#"{"tokens":{"id_token":"x"}}"#).unwrap();

        let mut cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.join("Sbie").to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            ..AppConfig::default()
        };
        cfg.add_managed_box("box_runner");
        let session = VaultCodexLoginSession {
            runner_box: "box_runner".into(),
            login_chrome_profile: None,
            box_user_dir: box_user,
            auth_file_path: auth_path.clone(),
            prev_auth_backup_path: None,
            started_at: login_timestamp(),
            status_note: String::new(),
            isolation_failed: false,
        };
        save_pending_login(&cfg, &session, None).unwrap();
        restore_codex_login_runner_box_with_ops(&cfg, &session, &MockRuntimeOps::stopped())
            .unwrap();
        assert!(!auth_path.exists());
        assert!(!stale_tmp.exists());
        assert!(auth_dir.is_dir());
        assert!(auth_dir_file.is_file());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_login_rejects_placeholder_auth() {
        let tmp = make_temp_test_dir("codex_placeholder_auth");
        let box_user = tmp.join("user");
        let codex_dir = box_user.join(".codex");
        let auth_path = codex_dir.join("auth.json");
        fs::create_dir_all(&codex_dir).unwrap();
        let session = VaultCodexLoginSession {
            runner_box: "box1".into(),
            login_chrome_profile: None,
            box_user_dir: box_user,
            auth_file_path: auth_path.clone(),
            prev_auth_backup_path: None,
            started_at: login_timestamp(),
            status_note: String::new(),
            isolation_failed: false,
        };
        for placeholder in [
            b"".as_slice(),
            b"{}".as_slice(),
            br#"{"status":"initializing"}"#.as_slice(),
            br#"{"tokens":{}}"#.as_slice(),
        ] {
            fs::write(&auth_path, placeholder).unwrap();
            assert!(!is_vault_codex_login_auth_ready(&session));
        }
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn antigravity_preflight_and_migration_are_independent_of_launch_target() {
        let tmp = make_temp_test_dir("ag_preflight");
        let cfg = AppConfig {
            user_home: tmp.join("home").display().to_string(),
            sandboxie_dir: tmp.display().to_string(),
            sandbox_root_dir: tmp.join("boxes").display().to_string(),
            managed_boxes: Some(vec!["box1".into()]),
            enabled_agents: vec!["antigravity".into(), "codex".into()],
            ..AppConfig::default()
        };
        let user = tmp.join(r"boxes\box1\user\current");
        let ini = cfg.ini_path();
        let mut lines = vec!["[GlobalSettings]".into(), "[box1]".into(), "Enabled=y".into()];
        apply_sync_rules_in_memory(&mut lines, &cfg, &["box1".into()]);
        let full = lines.join("\r\n");
        fs::write(&ini, &full).unwrap();
        // With full_host_access=true and ALL required WriteFilePath guards (including SbiePst.dat*
        // and antigravity-unified-session*) synced on [box1], both AG and GPT pass preflight.
        assert_eq!(check_antigravity_auth_isolation_error(&cfg, "box1"), None);
        assert_eq!(check_gpt_auth_isolation_error(&cfg, "box1"), None);
        // Removing SbiePst.dat* while full_host_access=true MUST block both AG and GPT.
        let full_no_pstore = lines
            .iter()
            .filter(|l| **l != format!("WriteFilePath={PSTORE_PATH}"))
            .cloned()
            .collect::<Vec<_>>()
            .join("\r\n");
        fs::write(&ini, &full_no_pstore).unwrap();
        assert!(check_antigravity_auth_isolation_error(&cfg, "box1").unwrap().contains("SbiePst"));
        assert!(check_gpt_auth_isolation_error(&cfg, "box1").unwrap().contains("SbiePst"));
        // Unsafe OpenPipePath variants MUST still be blocked even when full_host_access=true.
        for bad_full in [
            r"OpenPipePath=agy.exe,C:\",
            r"OpenPipePath=Z:\*",
            r"OpenFilePath=C:\",
            "Template=One\r\n[Template_One]\r\nOpenPipePath=C:\\",
        ] {
            fs::write(&ini, format!("{full}\r\n{bad_full}\r\n")).unwrap();
            assert!(check_antigravity_auth_isolation_error(&cfg, "box1").is_some(), "{bad_full}");
        }
        // Baseline synced config under always-ON full host access
        let good = full.clone();
        fs::write(&ini, &good).unwrap();
        assert_eq!(check_antigravity_auth_isolation_error(&cfg, "box1"), None);
        assert_eq!(check_gpt_auth_isolation_error(&cfg, "box1"), None);
        for bad in [
            "OpenCredentials=y", "Template=OpenProtectedStorage",
            r"OpenIpcPath=\RPC Control\protected_storage", "NoSecurityIsolation=y",
            r"OpenPipePath=agy.exe,C:\", r"OpenFilePath=%WinDir%\SbiePst.dat",
            r"OpenPipePath=Z:\*", r"OpenKeyPath=HKCU\Software\AgentBox",
            r"OpenKeyPath=chrome.exe,HKEY_CURRENT_USER\Software\Classes\antigravity",
            r"OpenFilePath=%UserProfile%\.gemini\antigravity-unified-session.tmp",
            r"OpenFilePath=%AppData%\Antigravity\credential-user-scope",
            r"OpenFilePath=%LocalAppData%\Microsoft\Vault",
            "Template=One\r\n[Template_One]\r\nTemplate=Two\r\n[Template_Two]\r\nOpenCredentials=yes",
            "Template=One\r\n[Template_One]\r\nOpenPipePath=C:\\",
        ] {
            fs::write(&ini, format!("{good}\r\n{bad}\r\n")).unwrap();
            let err = check_antigravity_auth_isolation_error(&cfg, "box1");
            assert!(err.is_some_and(|e| e.contains("同步配置")), "{bad}");
        }
        for missing in [PSTORE_PATH, r"%AppData%\Antigravity", r"%AppData%\Antigravity IDE",
            &format!(r"{}\{UNIFIED_SESSION}*", cfg.user_home)] {
            let bad = lines.iter().filter(|l| **l != format!("WriteFilePath={missing}"))
                .cloned().collect::<Vec<_>>().join("\r\n");
            fs::write(&ini, bad).unwrap();
            if missing == PSTORE_PATH {
                assert!(check_gpt_auth_isolation_error(&cfg, "box1").unwrap().contains("SbiePst"));
            }
            for target in ["ag_agent", "ag_ide", "codex_cli"] {
                assert!(launch_target_in_box(&cfg, "box1", target).unwrap_err().contains("同步配置"));
            }
            assert!(reset_box_antigravity_auth_isolation(&cfg, "box1").unwrap_err().contains("同步配置"));
            assert!(!user.exists());
        }

        fs::write(&ini, &good).unwrap();
        let plan = |target| antigravity_launch_isolation(&cfg, "box1", target, &user).unwrap();
        assert_eq!(plan("ag_agent"), Some(AntigravityIsolation::Full));
        let windows = std::env::var("SystemRoot").unwrap();
        let (drive, dir) = windows.split_once(r":\").unwrap();
        let store = tmp.join(r"boxes\box1\drive").join(drive).join(dir).join("SbiePst.dat");
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        fs::write(&store, b"existing").unwrap();
        // Bare SbiePst.dat (e.g. created by Codex/Claude) must NOT downgrade AG isolation to UnifiedOnly!
        assert_eq!(plan("ag_agent"), Some(AntigravityIsolation::Full));
        fs::remove_file(store).unwrap();
        let state_pb = user.join(r".gemini\antigravity\antigravity_state.pbtxt");
        fs::create_dir_all(state_pb.parent().unwrap()).unwrap();
        fs::write(&state_pb, b"state").unwrap();
        assert_eq!(plan("ag_agent"), Some(AntigravityIsolation::UnifiedOnly));
        fs::remove_file(state_pb).unwrap();
        fs::create_dir_all(user.join(".gemini")).unwrap();
        fs::write(user.join(WINCRED_TOMBSTONE_MARKER_FILE), b"1").unwrap();
        assert_eq!(plan("ag_ide"), Some(AntigravityIsolation::UnifiedOnly));
        assert_eq!(plan("codex_cli"), Some(AntigravityIsolation::UnifiedOnly));
        fs::remove_file(user.join(WINCRED_TOMBSTONE_MARKER_FILE)).unwrap();
        let storage = user.join(r"AppData\Roaming\Antigravity\app_storage.json");
        fs::create_dir_all(storage.parent().unwrap()).unwrap();
        fs::write(&storage, r#"{"agy.onboarding.lastLoginUsername":"box@example.test"}"#).unwrap();
        assert_eq!(plan("claude_cli"), Some(AntigravityIsolation::UnifiedOnly));
        fs::write(user.join(UNIFIED_SESSION), b"local").unwrap();
        assert_eq!(plan("ag_ide"), None);
        fs::remove_file(user.join(UNIFIED_SESSION)).unwrap();
        record_antigravity_isolation(&user, AntigravityIsolation::UnifiedOnly).unwrap();
        assert!(!user.join(WINCRED_TOMBSTONE_MARKER_FILE).exists());
        assert_eq!(plan("ag_agent"), None);
        assert_eq!(agents::probe_preset_account("antigravity", &user).as_deref(), Some("box@example.test"));
        record_antigravity_isolation(&user, AntigravityIsolation::Full).unwrap();
        assert!(user.join(WINCRED_TOMBSTONE_MARKER_FILE).is_file());
        assert!(user.join(UNIFIED_MARKER).is_file());
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn test_gpt_auth_isolation_preflight_fail_closed() {
        let tmp = make_temp_test_dir("gpt_preflight");
        let ini_path = tmp.join("Sandboxie.ini");
        let mut cfg = AppConfig::default();
        cfg.sandboxie_dir = tmp.to_string_lossy().into_owned();
        cfg.user_home = r"C:\Users\demo".to_string();

        // 1. Missing GPT WriteFilePath rules -> Fail-Closed
        fs::write(&ini_path, "[GlobalSettings]\r\n[gpt1]\r\nEnabled=y\r\n").unwrap();
        let err = check_gpt_auth_isolation_error(&cfg, "gpt1").unwrap();
        assert!(err.contains("尚未同步完整的 GPT/Codex"));

        // 2. Properly synced rules with legitimate shared OpenFilePath -> Allowed (None)
        let mut cfg_synced = cfg.clone();
        cfg_synced.enabled_agents = vec!["codex".into()];
        let mut synced_lines = vec!["[GlobalSettings]".into(), "[gpt1]".into(), "Enabled=y".into()];
        apply_sync_rules_in_memory(&mut synced_lines, &cfg_synced, &["gpt1".into()]);
        let valid_box = format!("{}\r\n", synced_lines.join("\r\n"));
        fs::write(&ini_path, &valid_box).unwrap();
        assert_eq!(check_gpt_auth_isolation_error(&cfg, "gpt1"), None);

        // 2b. Legacy shared OpenFilePath on .codex\sessions or memories -> Blocked until re-synced
        fs::write(
            &ini_path,
            format!("{valid_box}OpenFilePath=C:\\Users\\demo\\.codex\\sessions\r\n"),
        )
        .unwrap();
        assert!(check_gpt_auth_isolation_error(&cfg, "gpt1")
            .unwrap()
            .contains("OpenFilePath"));

        // 3. Conflicting OpenFilePath on whole .codex directory -> Blocked
        fs::write(
            &ini_path,
            format!("{valid_box}OpenFilePath=C:\\Users\\demo\\.codex\r\n"),
        )
        .unwrap();
        assert!(check_gpt_auth_isolation_error(&cfg, "gpt1")
            .unwrap()
            .contains("OpenFilePath"));

        // 4. Conflicting process-scoped OpenFilePath inherited from referenced Template -> Blocked
        fs::write(
            &ini_path,
            format!(
                "{valid_box}Template=CustomGpt\r\n[Template_CustomGpt]\r\nOpenFilePath=codex.exe,%LocalAppData%\\Packages\\OpenAI.Codex_*\r\n"
            ),
        )
        .unwrap();
        assert!(check_gpt_auth_isolation_error(&cfg, "gpt1")
            .unwrap()
            .contains("Template_CustomGpt"));

        // 5. OpenCredentials=y -> Blocked
        fs::write(&ini_path, format!("{valid_box}OpenCredentials=y\r\n")).unwrap();
        assert!(check_gpt_auth_isolation_error(&cfg, "gpt1")
            .unwrap()
            .contains("OpenCredentials"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_clean_and_tombstone_gpt_auth_files_preserves_shared_and_blocks_junction() {
        let tmp = make_temp_test_dir("gpt_clean_auth");
        let root = tmp.join("user_current");
        let victim = tmp.join("ExternalVictim");
        fs::create_dir_all(&victim).unwrap();
        let victim_file = victim.join("keep_me.txt");
        fs::write(&victim_file, "DO_NOT_DELETE").unwrap();

        // Populate auth/session files that SHOULD be removed
        fs::create_dir_all(root.join(r".codex\app-server-daemon")).unwrap();
        fs::create_dir_all(root.join(r"AppData\Roaming\Codex")).unwrap();
        fs::create_dir_all(
            root.join(r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\LocalCache\Roaming\Codex"),
        )
        .unwrap();
        fs::create_dir_all(
            root.join(r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\AC\INetCookies"),
        )
        .unwrap();
        fs::write(root.join(r".codex\auth.json"), r#"{"tokens":{}}"#).unwrap();
        fs::write(root.join(r".codex\models_cache.json"), "{}").unwrap();
        fs::write(root.join(r".codex\.codex-global-state.json"), "{}").unwrap();
        fs::write(root.join(r".codex\app-server-daemon\pid"), "1234").unwrap();
        fs::write(root.join(r"AppData\Roaming\Codex\Local State"), "{}").unwrap();
        fs::write(
            root.join(
                r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\LocalCache\Roaming\Codex\Cookies",
            ),
            "cookie",
        )
        .unwrap();
        fs::write(
            root.join(r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\AC\INetCookies\c.dat"),
            "c",
        )
        .unwrap();

        // Populate shared/runtime files that MUST be preserved
        fs::create_dir_all(root.join(r".codex\skills\demo")).unwrap();
        fs::create_dir_all(root.join(r".codex\sessions")).unwrap();
        fs::create_dir_all(root.join(r"AppData\Local\OpenAI\Codex\bin")).unwrap();
        fs::create_dir_all(
            root.join(r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\LocalCache\Local\node"),
        )
        .unwrap();
        fs::create_dir_all(
            root.join(r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\Settings"),
        )
        .unwrap();
        fs::write(root.join(r".codex\AGENTS.md"), "# rules").unwrap();
        fs::write(root.join(r".codex\config.toml"), "model = 'gpt'").unwrap();
        fs::write(root.join(r".codex\skills\demo\SKILL.md"), "skill").unwrap();
        fs::write(root.join(r".codex\sessions\s1.jsonl"), "{}").unwrap();
        fs::write(root.join(r"AppData\Local\OpenAI\Codex\bin\codex.exe"), "bin").unwrap();
        fs::write(
            root.join(
                r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\LocalCache\Local\node\keep.txt",
            ),
            "ok",
        )
        .unwrap();
        fs::write(
            root.join(r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\Settings\settings.dat"),
            "ok",
        )
        .unwrap();

        // Host guard must refuse when in_sandbox == false
        assert!(tombstone_openai_auth_files_with_guard(false, &root).is_err());
        assert!(root.join(r".codex\auth.json").is_file());

        // In-sandbox clean removes auth/session files and preserves shared/helper files
        tombstone_openai_auth_files_with_guard(true, &root).unwrap();
        assert!(!root.join(r".codex\auth.json").exists());
        assert!(!root.join(r".codex\models_cache.json").exists());
        assert!(!root.join(r".codex\.codex-global-state.json").exists());
        assert!(!root.join(r".codex\app-server-daemon").exists());
        assert!(!root.join(r"AppData\Roaming\Codex").exists());
        assert!(!root
            .join(r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\LocalCache\Roaming\Codex")
            .exists());
        assert!(!root
            .join(r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\AC\INetCookies")
            .exists());

        assert!(root.join(r".codex\AGENTS.md").is_file());
        assert!(root.join(r".codex\config.toml").is_file());
        assert!(root.join(r".codex\skills\demo\SKILL.md").is_file());
        assert!(root.join(r".codex\sessions\s1.jsonl").is_file());
        assert!(root.join(r"AppData\Local\OpenAI\Codex\bin\codex.exe").is_file());
        assert!(root
            .join(
                r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\LocalCache\Local\node\keep.txt"
            )
            .is_file());
        assert!(root
            .join(r"AppData\Local\Packages\OpenAI.Codex_2p2nqsd0c76g0\Settings\settings.dat")
            .is_file());

        // NTFS junction placed at .codex\secrets must be intercepted without touching external victim
        let junction_path = root.join(r".codex\secrets");
        let status = Command::new("cmd.exe")
            .args([
                "/c",
                "mklink",
                "/J",
                &junction_path.to_string_lossy(),
                &victim.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(status.success());

        let notes = clean_sandbox_gpt_auth_files(&root);
        assert!(notes.iter().any(|n| n.contains("安全拦截")));
        assert!(victim_file.is_file());

        let _ = fs::remove_dir(&junction_path);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_codex_login_has_no_proxy_environment_injection() {
        let encoded = build_powershell_codex_login_command(
            "gpt'1\u{2019}box",
            Path::new(r"E:\Proj's\Demo"),
            Path::new(r"C:\Users\cc\codex.exe"),
            Some("Profile 14"),
        );
        let decoded = decode_base64_utf16le(&encoded);
        assert!(!decoded.to_ascii_lowercase().contains("$env:"));
        assert!(!decoded.contains("代理"));
        assert!(decoded.contains("Chrome (Profile 14)"));
        assert!(decoded.contains("& 'C:\\Users\\cc\\codex.exe' login"));
        assert!(decoded.contains("gpt''1\u{2019}\u{2019}box"));
        assert!(decoded.contains("E:\\Proj''s\\Demo"));
    }

    #[test]
    fn test_openai_wincred_guard_and_chrome_profile_encoding() {
        assert!(winapi::is_openai_wincred_target("Codex Auth"));
        assert!(winapi::is_openai_wincred_target("ChatGPT Desktop Session"));
        assert!(winapi::is_openai_wincred_target("https://auth.openai.com/oauth"));
        assert!(!winapi::is_openai_wincred_target("Antigravity"));
        assert!(!winapi::is_openai_wincred_target("WindowsLive:target=virtualapp"));

        assert!(winapi::tombstone_openai_wincred_with_guard(false).is_err());

        // Verify base64 UTF-8 roundtrip for spaced Chrome path & Profile name (Start.exe safety)
        let chrome_path = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let prof_name = "Profile 14";
        assert_eq!(
            decode_base64_utf8(&encode_base64(chrome_path.as_bytes())).as_deref(),
            Some(chrome_path)
        );
        assert_eq!(
            decode_base64_utf8(&encode_base64(prof_name.as_bytes())).as_deref(),
            Some(prof_name)
        );
    }

    #[test]
    fn test_codex_auth_vault_crud_validation_and_config_refs() {
        let tmp = make_temp_test_dir("codex_vault_crud");
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let sbie_dir = tmp.join("Sbie");
        fs::create_dir_all(host_home.join(".codex")).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&sbie_dir).unwrap();

        let jwt_host = make_synthetic_jwt(
            r#"{"email":"host_codex@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"pro"}}"#,
        );
        let raw_host = format!(
            r#"{{"tokens":{{"id_token":"{jwt_host}"}},"last_refresh":"2026-12-14T10:00:00Z"}}"#
        );
        fs::write(host_home.join(r".codex\auth.json"), &raw_host).unwrap();

        let box1_codex = sb_root.join(r"box1\user\current\.codex");
        fs::create_dir_all(&box1_codex).unwrap();
        let jwt_box1 = make_synthetic_jwt(
            r#"{"email":"box1_codex@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"plus"}}"#,
        );
        let raw_box1 = format!(
            r#"{{"tokens":{{"id_token":"{jwt_box1}"}},"last_refresh":"2026-12-14T11:00:00Z"}}"#
        );
        fs::write(box1_codex.join("auth.json"), &raw_box1).unwrap();

        let mut cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: sbie_dir.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            enabled_agents: vec!["antigravity".to_string(), "codex".to_string()],
            ..AppConfig::default()
        };

        // Invalid profile IDs & empty/corrupt source files must be rejected
        assert!(!is_valid_codex_profile_id(""));
        assert!(!is_valid_codex_profile_id("../escape"));
        assert!(!is_valid_codex_profile_id("@host"));
        assert!(is_valid_codex_auth_binding("@host"));
        assert!(is_valid_codex_auth_binding("work_pro-1"));

        let bad_file = tmp.join("bad.json");
        fs::write(&bad_file, b"").unwrap();
        assert!(import_codex_auth_profile_from_file(&cfg, "empty_one", &bad_file).is_err());
        fs::write(&bad_file, b"{not json").unwrap();
        assert!(import_codex_auth_profile_from_file(&cfg, "bad_one", &bad_file).is_err());

        // Import from host & sandbox
        let p_host = import_codex_auth_profile_from_host(&cfg, "host_main").unwrap();
        assert_eq!(p_host.id, "host_main");
        assert_eq!(p_host.account_display, "host_codex@example.com (Pro)");

        let p_box = import_codex_auth_profile_from_box(&cfg, "box1", "box1_plus").unwrap();
        assert_eq!(p_box.id, "box1_plus");
        assert_eq!(p_box.account_display, "box1_codex@example.com (Plus)");

        let listed = list_codex_auth_profiles(&cfg);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "box1_plus");
        assert_eq!(listed[1].id, "host_main");

        // Independent Google x Codex composition survives box rename & delete
        cfg.set_box_chrome_profile("box1", Some("Profile 14"));
        cfg.set_box_codex_auth_profile("box1", Some("box1_plus"));
        cfg.host_codex_auth_profile = Some("box1_plus".to_string());
        cfg.rename_managed_box("box1", "box1_renamed");
        assert_eq!(cfg.get_box_chrome_profile("box1_renamed"), Some("Profile 14"));
        assert_eq!(
            cfg.get_box_codex_auth_profile("box1_renamed"),
            Some("box1_plus")
        );

        delete_codex_auth_profile(&cfg, "box1_plus").unwrap();
        cfg.remove_codex_auth_profile_refs("box1_plus");
        assert_eq!(cfg.get_box_codex_auth_profile("box1_renamed"), None);
        assert_eq!(cfg.host_codex_auth_profile, None);
        // Chrome profile binding remains untouched
        assert_eq!(cfg.get_box_chrome_profile("box1_renamed"), Some("Profile 14"));

        // Auto-suggest profile ID when omitted, deduplicating cleanly
        assert_eq!(
            suggest_codex_profile_id("host", "Alice.Smith@Example.com (Pro)", &[]),
            "alice_smith_pro"
        );
        assert_eq!(
            suggest_codex_profile_id(
                "host",
                "Alice.Smith@Example.com (Pro)",
                &["alice_smith_pro".to_string()]
            ),
            "alice_smith_pro_2"
        );
        assert_eq!(
            suggest_codex_profile_id("box1_codex", "API Key 认证", &[]),
            "box1_codex"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_codex_auth_box_switch_writeback_and_host_share_snapshot() {
        let tmp = make_temp_test_dir("codex_box_switch");
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let sbie_dir = tmp.join("Sbie");
        fs::create_dir_all(host_home.join(".codex")).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&sbie_dir).unwrap();

        let ini_path = sbie_dir.join("Sandboxie.ini");
        fs::write(
            &ini_path,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nWriteFilePath={}\\.codex\\auth.json\r\n",
                sb_root.display(),
                host_home.display()
            ),
        )
        .unwrap();

        let jwt_a = make_synthetic_jwt(
            r#"{"email":"alpha@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"pro"}}"#,
        );
        let jwt_b = make_synthetic_jwt(
            r#"{"email":"beta@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"team"}}"#,
        );
        let jwt_host = make_synthetic_jwt(
            r#"{"email":"host@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"plus"}}"#,
        );

        let raw_a_v1 = format!(
            r#"{{"tokens":{{"id_token":"{jwt_a}","refresh_token":"v1"}},"last_refresh":"2026-12-14T10:00:00Z"}}"#
        );
        let raw_a_v2 = format!(
            r#"{{"tokens":{{"id_token":"{jwt_a}","refresh_token":"v2_refreshed"}},"last_refresh":"2026-12-15T12:00:00Z"}}"#
        );
        let raw_b = format!(
            r#"{{"tokens":{{"id_token":"{jwt_b}","refresh_token":"b1"}},"last_refresh":"2026-12-14T09:00:00Z"}}"#
        );
        let raw_host = format!(
            r#"{{"tokens":{{"id_token":"{jwt_host}","refresh_token":"h1"}},"last_refresh":"2026-12-14T08:00:00Z"}}"#
        );

        let src_a = tmp.join("a.json");
        let src_b = tmp.join("b.json");
        fs::write(&src_a, &raw_a_v1).unwrap();
        fs::write(&src_b, &raw_b).unwrap();
        fs::write(host_home.join(r".codex\auth.json"), &raw_host).unwrap();

        let mut cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: sbie_dir.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            enabled_agents: vec!["codex".to_string()],
            ..AppConfig::default()
        };

        import_codex_auth_profile_from_file(&cfg, "prof_a", &src_a).unwrap();
        import_codex_auth_profile_from_file(&cfg, "prof_b", &src_b).unwrap();

        // 1) Apply prof_a to box1
        let msg = apply_codex_auth_profile_to_box(&cfg, "box1", Some("prof_a")).unwrap();
        assert!(msg.contains("prof_a"));
        let box_auth = sb_root.join(r"box1\user\current\.codex\auth.json");
        assert_eq!(fs::read_to_string(&box_auth).unwrap(), raw_a_v1);

        // 2) Simulate in-sandbox OAuth token refresh for alpha@example.com
        fs::write(&box_auth, &raw_a_v2).unwrap();

        // 3) Switching box1 from prof_a -> prof_b must write back v2_refreshed to prof_a in vault
        let msg2 = apply_codex_auth_profile_to_box(&cfg, "box1", Some("prof_b")).unwrap();
        assert!(msg2.contains("回写原档案 [prof_a]"));
        assert_eq!(fs::read_to_string(&box_auth).unwrap(), raw_b);
        let vault_a = cfg.codex_auth_profiles_dir().join("prof_a.json");
        assert_eq!(fs::read_to_string(&vault_a).unwrap(), raw_a_v2);

        // 4) If box1 manually logged into a different account (alpha) while marked prof_b, switching away must NOT overwrite prof_b
        fs::write(&box_auth, &raw_a_v2).unwrap();
        apply_codex_auth_profile_to_box(&cfg, "box1", Some(CODEX_AUTH_BIND_HOST)).unwrap();
        let vault_b = cfg.codex_auth_profiles_dir().join("prof_b.json");
        assert_eq!(fs::read_to_string(&vault_b).unwrap(), raw_b);
        assert_eq!(fs::read_to_string(&box_auth).unwrap(), raw_host);

        // 5) Intentional @host binding must NOT trigger false "与宿主机账号重复" warning
        cfg.set_box_codex_auth_profile("box1", Some(CODEX_AUTH_BIND_HOST));
        let snap = get_sandbox_snapshot(&cfg);
        assert_eq!(snap.managed.len(), 1);
        assert_eq!(
            snap.managed[0].codex_auth_profile.as_deref(),
            Some(CODEX_AUTH_BIND_HOST)
        );
        assert!(snap.managed[0]
            .account_warning
            .as_deref()
            .map(|w| !w.contains("与宿主机账号重复"))
            .unwrap_or(true));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_codex_auth_apply_to_host_auto_backup_and_writeback() {
        let tmp = make_temp_test_dir("codex_host_switch");
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let sbie_dir = tmp.join("Sbie");
        fs::create_dir_all(host_home.join(".codex")).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&sbie_dir).unwrap();

        let jwt_orig = make_synthetic_jwt(r#"{"email":"orig_host@example.com"}"#);
        let jwt_sb = make_synthetic_jwt(r#"{"email":"sandbox_acct@example.com"}"#);
        let jwt_alt = make_synthetic_jwt(r#"{"email":"alt_acct@example.com"}"#);

        let raw_orig = format!(
            r#"{{"tokens":{{"id_token":"{jwt_orig}","refresh_token":"orig"}},"last_refresh":"2026-12-14T08:00:00Z"}}"#
        );
        let raw_sb_v1 = format!(
            r#"{{"tokens":{{"id_token":"{jwt_sb}","refresh_token":"sb_v1"}},"last_refresh":"2026-12-14T09:00:00Z"}}"#
        );
        let raw_sb_v2 = format!(
            r#"{{"tokens":{{"id_token":"{jwt_sb}","refresh_token":"sb_v2"}},"last_refresh":"2026-12-15T12:30:00Z"}}"#
        );
        let raw_alt = format!(
            r#"{{"tokens":{{"id_token":"{jwt_alt}","refresh_token":"alt"}},"last_refresh":"2026-12-14T09:30:00Z"}}"#
        );

        let host_auth = host_home.join(r".codex\auth.json");
        fs::write(&host_auth, &raw_orig).unwrap();

        let box_codex = sb_root.join(r"box1\user\current\.codex");
        fs::create_dir_all(&box_codex).unwrap();
        fs::write(box_codex.join("auth.json"), &raw_sb_v1).unwrap();

        let alt_src = tmp.join("alt.json");
        fs::write(&alt_src, &raw_alt).unwrap();

        let mut cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: sbie_dir.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            enabled_agents: vec!["codex".to_string()],
            ..AppConfig::default()
        };

        // Export sandbox auth to vault, plus import alt
        import_codex_auth_profile_from_box(&cfg, "box1", "from_box1").unwrap();
        import_codex_auth_profile_from_file(&cfg, "alt_prof", &alt_src).unwrap();

        // First switch on host: must auto-backup orig_host into vault before replacing
        let (msg1, bak_id) = apply_codex_auth_profile_to_host(&cfg, "from_box1").unwrap();
        assert!(msg1.contains("from_box1"));
        let bak_id = bak_id.expect("untracked host auth must be auto-backed up");
        assert!(bak_id.starts_with("host_backup_"));
        assert_eq!(
            fs::read_to_string(cfg.codex_auth_profiles_dir().join(format!("{bak_id}.json")))
                .unwrap(),
            raw_orig
        );
        assert_eq!(fs::read_to_string(&host_auth).unwrap(), raw_sb_v1);
        cfg.host_codex_auth_profile = Some("from_box1".to_string());

        // Host refreshes token while running on from_box1, then switches to alt_prof -> must write back sb_v2
        fs::write(&host_auth, &raw_sb_v2).unwrap();
        let (msg2, bak2) = apply_codex_auth_profile_to_host(&cfg, "alt_prof").unwrap();
        assert!(bak2.is_none());
        assert!(msg2.contains("回写档案库"));
        assert_eq!(fs::read_to_string(&host_auth).unwrap(), raw_alt);
        assert_eq!(
            fs::read_to_string(cfg.codex_auth_profiles_dir().join("from_box1.json")).unwrap(),
            raw_sb_v2
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_codex_auth_apply_blocks_ntfs_junction_and_sync_cleans_unsafe_home_open_rule() {
        let tmp = make_temp_test_dir("codex_junction_and_stale");
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let sbie_dir = tmp.join("Sbie");
        let victim = tmp.join("VictimExternal");
        fs::create_dir_all(host_home.join(".codex")).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&sbie_dir).unwrap();
        fs::create_dir_all(&victim).unwrap();

        let jwt = make_synthetic_jwt(r#"{"email":"safe@example.com"}"#);
        let raw = format!(r#"{{"tokens":{{"id_token":"{jwt}"}}}}"#);
        let src = tmp.join("safe.json");
        fs::write(&src, &raw).unwrap();

        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: sbie_dir.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            removed_project_dirs: vec![host_home.to_string_lossy().into_owned()],
            managed_boxes: Some(vec!["box1".to_string()]),
            enabled_agents: vec!["codex".to_string()],
            ..AppConfig::default()
        };
        import_codex_auth_profile_from_file(&cfg, "safe_p", &src).unwrap();

        // Place an NTFS junction at box1\user\current\.codex -> VictimExternal
        let box_user = sb_root.join(r"box1\user\current");
        fs::create_dir_all(&box_user).unwrap();
        let junction_codex = box_user.join(".codex");
        let status = Command::new("cmd.exe")
            .args([
                "/c",
                "mklink",
                "/J",
                &junction_codex.to_string_lossy(),
                &victim.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(status.success());

        let err = apply_codex_auth_profile_to_box(&cfg, "box1", Some("safe_p")).unwrap_err();
        assert!(err.contains("重解析点"));
        assert!(!victim.join("auth.json").exists());

        // Verify stale_managed_rule_keys marks legacy unsafe OpenFilePath=<user_home> for removal
        let req_open = required_open_paths(&cfg);
        let req_write = required_write_paths(&cfg);
        let req_read = required_read_paths(&cfg);
        let req_normal = required_normal_paths(&cfg);
        let req_closed = required_closed_paths(&cfg);
        let req_linger = required_linger_processes(&cfg);
        let stale = stale_managed_rule_keys(
            &cfg,
            &req_open,
            &req_write,
            &req_read,
            &req_normal,
            &req_closed,
            &req_linger,
        );
        assert!(stale.contains(&normalize_rule_key(&format!(
            "OpenFilePath={}",
            host_home.display()
        ))));

        let _ = fs::remove_dir(&junction_codex);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_chrome_extension_scanner_and_forcelist_policy_merge() {
        let tmp = std::env::temp_dir().join(format!(
            "agent_box_test_chrome_ext_scan_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let prof = tmp.join("Default");

        // 1. Valid extension with localized name and multiple versions
        let ext_ok = "pfnededegaaopdmhkdmcofjmoldfiped";
        let old_ver = prof.join("Extensions").join(ext_ok).join("3.4.0_0");
        let new_ver = prof.join("Extensions").join(ext_ok).join("3.10.2_0");
        fs::create_dir_all(old_ver.join("_locales/zh_CN")).unwrap();
        fs::create_dir_all(new_ver.join("_locales/zh_CN")).unwrap();
        fs::write(
            old_ver.join("manifest.json"),
            r#"{"name":"OldName","update_url":"https://clients2.google.com/service/update2/crx"}"#,
        )
        .unwrap();
        fs::write(
            new_ver.join("manifest.json"),
            r#"{"name":"__MSG_extName__","default_locale":"en","update_url":"https://clients2.google.com/service/update2/crx"}"#,
        )
        .unwrap();
        fs::write(
            new_ver.join("_locales/zh_CN/messages.json"),
            r#"{"extname":{"message":"ZeroOmega 中文名"}}"#,
        )
        .unwrap();
        fs::create_dir_all(prof.join("Local Extension Settings").join(ext_ok)).unwrap();
        fs::create_dir_all(
            prof.join("IndexedDB")
                .join(format!("chrome-extension_{ext_ok}_0.indexeddb.leveldb")),
        )
        .unwrap();

        // 2. Built-in Chrome payments helper should be skipped automatically
        let builtin = prof
            .join("Extensions")
            .join("nmmhkkegccagdldgiimedpiccmgmieda")
            .join("1.0.0.6_0");
        fs::create_dir_all(&builtin).unwrap();
        fs::write(builtin.join("manifest.json"), r#"{"name":"Payments"}"#).unwrap();

        // 3. Invalid Temp folder should be skipped
        fs::create_dir_all(prof.join("Extensions").join("Temp")).unwrap();

        let exts = crate::config::list_chrome_extensions_in_root(&tmp, "Default");
        assert_eq!(exts.len(), 1);
        assert_eq!(exts[0].id, ext_ok);
        assert_eq!(exts[0].name, "ZeroOmega 中文名");
        assert_eq!(exts[0].version, "3.10.2_0");
        assert!(exts[0].is_web_store());
        let mut local = exts[0].clone();
        local.id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
        local.update_url.clear();
        let mut unchecked = exts[0].clone();
        unchecked.id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into();
        let selected = vec![ext_ok.to_string(), local.id.clone()];
        assert_eq!(selected_store_ids(&[local, unchecked, exts[0].clone()], &selected), [ext_ok]);
        assert!(exts[0].has_local_settings);
        assert!(!exts[0].has_sync_settings);
        assert!(exts[0].has_indexed_db);

        // Additive-only ID validation & deduplication (never removes existing keys)
        let it_ext = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let normalized = winapi::normalize_chrome_extension_ids(&[
            ext_ok.to_string(),
            ext_ok.to_uppercase(),
            it_ext.to_string(),
        ])
        .unwrap();
        assert_eq!(normalized, vec![ext_ok.to_string(), it_ext.to_string()]);
        assert!(
            winapi::normalize_chrome_extension_ids(&["not-an-id;http://evil".into()]).is_err()
        );
        assert!(
            winapi::normalize_chrome_extension_ids(&["zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz".into()])
                .is_err()
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn extension_copy_failure_restores_only_failed_directory() {
        let tmp = make_temp_test_dir("ext_rollback");
        let id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let rel = chrome_extension_data_rel_paths(id)[0].clone();
        for name in ["Default", "Profile 1", "Profile 2", "Profile 3"] {
            let dir = tmp.join(name).join(&rel);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("data"), name).unwrap();
        }
        let res = sync_extension_data_with_copy(
            &tmp, "Default",
            &["Profile 1".into(), "Profile 2".into(), "Profile 3".into()],
            &[id.into()],
            |src, dst| {
                if dst.starts_with(tmp.join("Profile 2")) {
                    fs::create_dir_all(dst).unwrap();
                    fs::write(dst.join("partial"), "incomplete").unwrap();
                    return Err("injected failure".into());
                }
                copy_ext_data_dir_recursive(src, dst)
            },
        ).unwrap();
        assert_eq!(res.target_profiles_synced, 1);
        assert!(matches!(res.profiles[0].1, ProfileSyncStatus::Completed));
        assert!(matches!(res.profiles[1].1, ProfileSyncStatus::Failed { rollback: Some(Ok(())), .. }));
        assert!(matches!(res.profiles[2].1, ProfileSyncStatus::NotRun(_)));
        let data = |name: &str| fs::read_to_string(tmp.join(name).join(&rel).join("data")).unwrap();
        assert_eq!(data("Profile 1"), "Default");
        assert_eq!(data("Profile 2"), "Profile 2");
        assert!(!tmp.join("Profile 2").join(&rel).join("partial").exists());
        assert_eq!(data("Profile 3"), "Profile 3");
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn test_chrome_extension_data_whitelist_sync_excludes_login_state_and_blocks_junction() {
        let tmp = std::env::temp_dir().join(format!(
            "agent_box_test_chrome_ext_sync_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let user_data = tmp.join("User Data");
        let victim = tmp.join("ExternalVictim");
        fs::create_dir_all(&victim).unwrap();

        let ext_id = "dhdgffkkebhmkfjojejmpbldmpobfkfo";
        let src_prof = user_data.join("Default");
        let dst_prof = user_data.join("Profile 14");

        // Populate source extension data + LOCK file + sensitive login state & Bookmarks (must NOT be copied)
        let src_local = src_prof.join("Local Extension Settings").join(ext_id);
        let src_sync = src_prof.join("Sync Extension Settings").join(ext_id);
        let src_idb = src_prof
            .join("IndexedDB")
            .join(format!("chrome-extension_{ext_id}_0.indexeddb.leveldb"));
        fs::create_dir_all(&src_local).unwrap();
        fs::create_dir_all(&src_sync).unwrap();
        fs::create_dir_all(&src_idb).unwrap();
        fs::write(src_local.join("000005.ldb"), b"source-local-db").unwrap();
        fs::write(src_local.join("LOCK"), b"lock").unwrap();
        fs::write(src_sync.join("000003.ldb"), b"source-sync-db").unwrap();
        fs::write(src_idb.join("000009.ldb"), b"source-idb-db").unwrap();

        fs::create_dir_all(src_prof.join("Network")).unwrap();
        fs::write(src_prof.join("Network/Cookies"), b"HOST_SECRET_COOKIE").unwrap();
        fs::write(src_prof.join("Login Data"), b"HOST_PASSWORDS").unwrap();
        fs::write(src_prof.join("Preferences"), b"HOST_PREFS").unwrap();
        fs::write(src_prof.join("Secure Preferences"), b"HOST_SEC_PREFS").unwrap();
        fs::write(src_prof.join("Bookmarks"), b"HOST_BOOKMARKS").unwrap();

        // Populate target Profile 14 with existing target login state & old extension data
        let dst_local = dst_prof.join("Local Extension Settings").join(ext_id);
        fs::create_dir_all(&dst_local).unwrap();
        fs::write(dst_local.join("old.ldb"), b"target-old-ext").unwrap();
        fs::create_dir_all(dst_prof.join("Network")).unwrap();
        fs::write(dst_prof.join("Network/Cookies"), b"PROFILE14_COOKIE").unwrap();
        fs::write(dst_prof.join("Preferences"), b"PROFILE14_PREFS").unwrap();

        let res = sync_chrome_extension_data_in_root(
            &user_data,
            "Default",
            &["Default".to_string(), "Profile 14".to_string()],
            &[ext_id.to_string()],
        )
        .unwrap();

        assert_eq!(res.target_profiles_synced, 1);
        assert_eq!(res.extensions_synced, 1);
        assert_eq!(res.dirs_copied, 3);
        assert_eq!(res.files_copied, 3); // LOCK skipped
        assert!(res.backup_root.is_some());
        assert_eq!(
            fs::read(dst_local.join("000005.ldb")).unwrap(),
            b"source-local-db"
        );
        assert!(!dst_local.join("LOCK").exists());
        assert!(!dst_local.join("old.ldb").exists());
        assert_eq!(
            fs::read(
                dst_prof
                    .join("Sync Extension Settings")
                    .join(ext_id)
                    .join("000003.ldb")
            )
            .unwrap(),
            b"source-sync-db"
        );
        assert_eq!(
            fs::read(
                dst_prof
                    .join("IndexedDB")
                    .join(format!("chrome-extension_{ext_id}_0.indexeddb.leveldb"))
                    .join("000009.ldb")
            )
            .unwrap(),
            b"source-idb-db"
        );

        // Old target data safely backed up
        let backup_old = res
            .backup_root
            .unwrap()
            .join("Profile 14")
            .join("Local Extension Settings")
            .join(ext_id)
            .join("old.ldb");
        assert_eq!(fs::read(backup_old).unwrap(), b"target-old-ext");

        // Login state & non-extension files strictly untouched / never copied
        assert_eq!(
            fs::read(dst_prof.join("Network/Cookies")).unwrap(),
            b"PROFILE14_COOKIE"
        );
        assert_eq!(
            fs::read(dst_prof.join("Preferences")).unwrap(),
            b"PROFILE14_PREFS"
        );
        assert!(!dst_prof.join("Login Data").exists());
        assert!(!dst_prof.join("Secure Preferences").exists());
        assert!(!dst_prof.join("Bookmarks").exists());

        // NTFS junction at target extension data path must be blocked
        let _ = fs::remove_dir_all(&dst_local);
        let status = Command::new("cmd.exe")
            .args([
                "/c",
                "mklink",
                "/J",
                &dst_local.to_string_lossy(),
                &victim.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .unwrap();
        assert!(status.success());
        let err = sync_chrome_extension_data_in_root(
            &user_data,
            "Default",
            &["Profile 14".to_string()],
            &[ext_id.to_string()],
        )
        .unwrap();
        assert!(matches!(&err.profiles[0].1, ProfileSyncStatus::Failed { error, .. } if error.contains("重解析点")));
        assert!(!victim.join("000005.ldb").exists());

        let _ = fs::remove_dir(&dst_local);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_bound_chrome_args_contain_only_profile_separator_and_url() {
        assert_eq!(AGENTBOX_REG_KEY, r"Software\AgentBox");
        assert_eq!(SANDBOX_BOUND_CHROME_EXE_VAL, "BoundChromeExe");
        assert_eq!(SANDBOX_BOUND_CHROME_PROFILE_VAL, "BoundChromeProfile");
        assert_eq!(
            sandbox_url_handler_command_value(r"E:\Projects\AgentBox\AgentBox.exe"),
            r#""E:\Projects\AgentBox\AgentBox.exe" "%1""#
        );
        let with_prof = build_bound_chrome_launch_args(
            Some("Profile 16"),
            "https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_EMoamEEZ73f0CkXaXp7hrann&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback&scope=openid%20profile%20email",
        )
        .unwrap();
        assert_eq!(
            with_prof,
            vec![
                "--profile-directory=Profile 16",
                "--",
                "https://auth.openai.com/oauth/authorize?response_type=code&client_id=app_EMoamEEZ73f0CkXaXp7hrann&redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback&scope=openid%20profile%20email"
            ]
        );
        let no_prof =
            build_bound_chrome_launch_args(None, "https://auth.openai.com/login").unwrap();
        assert_eq!(no_prof, vec!["--", "https://auth.openai.com/login"]);
        assert!(build_bound_chrome_launch_args(Some("Profile 16"), "file:///C:/a.exe").is_err());
        assert!(
            build_bound_chrome_launch_args(Some("Profile 16"), "https://auth.openai.com/a\"b")
                .is_err()
        );
        assert!(
            build_bound_chrome_launch_args(Some(r#"Profile "bad""#), "https://auth.openai.com")
                .is_err()
        );
    }

    #[test]
    fn test_vault_codex_login_runner_selection_and_non_polluting_finalize() {
        let make_box = |name: &str, pids: usize, has_codex: bool| -> SandboxInfo {
            let mut preset_accounts = HashMap::new();
            if has_codex {
                preset_accounts.insert("codex".to_string(), "old@example.com (Plus)".to_string());
            }
            SandboxInfo {
                name: name.to_string(),
                border_color: "#00cc66".to_string(),
                account_summary: String::new(),
                preset_accounts,
                account_warning: None,
                running_pids: pids,
                probe_error: None,
                target_states: HashMap::new(),
                shadow_count: 0,
                missing_count: 0,
                trailing_slash_count: 0,
                stale_removed_count: 0,
                quarantine_dir: None,
                chrome_profile: None,
                codex_auth_profile: None,
            }
        };

        let _ = make_box;
        // Legacy V1 non-polluting finalize: imports new login into vault AND restores runner box's prior auth.json
        let tmp = std::env::temp_dir().join(format!(
            "agent_box_test_vault_login_finalize_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let box_user = sb_root.join(r"box_runner\user\current");
        let auth_path = box_user.join(r".codex\auth.json");
        fs::create_dir_all(auth_path.parent().unwrap()).unwrap();
        let cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.join("Sbie").to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            ..AppConfig::default()
        };

        let make_jwt = |email: &str, plan: &str| {
            let hdr = encode_base64(br#"{"alg":"none"}"#).replace('=', "");
            let pay = encode_base64(
                format!(
                    r#"{{"email":"{email}","https://api.openai.com/auth":{{"chatgpt_plan_type":"{plan}"}}}}"#
                )
                .as_bytes(),
            )
            .replace('=', "");
            format!("{hdr}.{pay}.sig")
        };
        let prev_bytes = format!(
            r#"{{"tokens":{{"id_token":"{}"}}}}"#,
            make_jwt("existing@example.com", "pro")
        )
        .into_bytes();
        let new_bytes = format!(
            r#"{{"tokens":{{"id_token":"{}","access_token":"tok_new"}}}}"#,
            make_jwt("fresh_login@example.com", "plus")
        )
        .into_bytes();

        let mut cfg = cfg;
        cfg.add_managed_box("box_runner");
        let session = VaultCodexLoginSession {
            runner_box: "box_runner".to_string(),
            login_chrome_profile: None,
            box_user_dir: box_user,
            auth_file_path: auth_path.clone(),
            prev_auth_backup_path: Some(login_backup_path(&cfg)),
            started_at: login_timestamp(),
            status_note: "not persisted".into(),
            isolation_failed: false,
        };
        save_pending_login(&cfg, &session, Some(&prev_bytes)).unwrap();
        let json = fs::read_to_string(pending_login_path(&cfg)).unwrap();
        assert!(!json.contains("id_token") && !json.contains("not persisted"));
        let session = match load_pending_login(&cfg).unwrap().unwrap() {
            PendingCodexLogin::LegacyBorrowed(s) => s,
            other => panic!("expected legacy pending session, got {other:?}"),
        };
        assert_eq!(session.runner_box, "box_runner");
        assert_eq!(fs::read(login_backup_path(&cfg)).unwrap(), prev_bytes);
        assert!(!is_vault_codex_login_auth_ready(&session));

        // Simulate codex login finishing and writing new auth.json
        fs::write(&auth_path, &new_bytes).unwrap();
        assert!(is_vault_codex_login_auth_ready(&session));

        // Simulate a missing backup after a successful import.
        let mock_stopped = MockRuntimeOps::stopped();
        fs::remove_file(login_backup_path(&cfg)).unwrap();
        let result = finalize_vault_codex_login_with_ops(&cfg, &session, &mock_stopped).unwrap();
        assert!(result.restore_error.is_some());
        assert!(load_pending_login(&cfg).unwrap().is_some());
        fs::write(login_backup_path(&cfg), &prev_bytes).unwrap();
        // Fail closed when Start.exe is missing or box status is unknown!
        assert!(restore_codex_login_runner_box(&cfg, &session).is_err());
        assert!(
            restore_codex_login_runner_box_with_ops(
                &cfg,
                &session,
                &MockRuntimeOps::unknown("probe failed")
            )
            .is_err()
        );
        assert!(load_pending_login(&cfg).unwrap().is_some());
        restore_codex_login_runner_box_with_ops(&cfg, &session, &mock_stopped).unwrap();
        assert!(load_pending_login(&cfg).unwrap().is_none());
        assert!(!login_backup_path(&cfg).exists());
        assert_eq!(
            result.imported.account_display,
            "fresh_login@example.com (Plus)"
        );
        // Vault contains the new account, while runner box's original auth.json is 100% restored!
        assert_eq!(list_codex_auth_profiles(&cfg).len(), 1);
        assert_eq!(fs::read(&auth_path).unwrap(), prev_bytes);

        let session = VaultCodexLoginSession { prev_auth_backup_path: None, ..session };
        save_pending_login(&cfg, &session, None).unwrap();
        fs::write(&auth_path, new_bytes).unwrap();
        let result = finalize_vault_codex_login_with_ops(&cfg, &session, &mock_stopped).unwrap();
        assert!(result.restore_error.is_none());
        assert!(!auth_path.exists());
        assert!(load_pending_login(&cfg).unwrap().is_none());

        // Corrupted pending record can be cleared safely via clear_invalid_pending_login
        fs::write(pending_login_path(&cfg), "{corrupt").unwrap();
        assert!(load_pending_login(&cfg).is_err());
        clear_invalid_pending_login(&cfg).unwrap();
        assert!(load_pending_login(&cfg).unwrap().is_none());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_multi_sandbox_codex_wincred_and_cross_target_writeback_and_conflict_warnings() {
        let tmp = make_temp_test_dir("codex_multi_box");
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let sbie_dir = tmp.join("Sbie");
        fs::create_dir_all(host_home.join(".codex")).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&sbie_dir).unwrap();

        let u = host_home.to_string_lossy().into_owned();
        let ini_path = sbie_dir.join("Sandboxie.ini");
        fs::write(
            &ini_path,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[boxA]\r\nEnabled=y\r\nWriteFilePath={u}\\.codex\\auth.json\r\n\r\n[boxB]\r\nEnabled=y\r\nWriteFilePath={u}\\.codex\\auth.json\r\n",
                sb_root.display()
            ),
        )
        .unwrap();

        let jwt_a = make_synthetic_jwt(
            r#"{"email":"alpha@example.com","https://api.openai.com/auth":{"chatgpt_plan_type":"pro"}}"#,
        );
        let raw_v1 = format!(
            r#"{{"tokens":{{"id_token":"{jwt_a}","refresh_token":"v1"}},"last_refresh":"2026-12-15T08:00:00Z"}}"#
        );
        let raw_v2 = format!(
            r#"{{"tokens":{{"id_token":"{jwt_a}","refresh_token":"v2_rotated"}},"last_refresh":"2026-12-16T09:00:00Z"}}"#
        );
        let src = tmp.join("prof_shared.json");
        fs::write(&src, &raw_v1).unwrap();

        let mut cfg = AppConfig {
            user_home: u,
            sandboxie_dir: sbie_dir.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["boxA".into(), "boxB".into()]),
            enabled_agents: vec!["antigravity".into(), "codex".into()],
            ..AppConfig::default()
        };
        import_codex_auth_profile_from_file(&cfg, "prof_shared", &src).unwrap();

        // 1) Non-GPT target (Antigravity) still triggers OpenAI WinCred tombstoning when Codex is enabled
        let box_a_user = sb_root.join(r"boxA\user\current");
        fs::create_dir_all(&box_a_user).unwrap();
        assert!(!should_clear_openai_wincred_on_launch(
            &cfg, "boxA", &box_a_user, false, Some("prof_shared")
        ));
        let mut lines = read_ini_lines_auto(&ini_path).unwrap();
        apply_sync_rules_in_memory(&mut lines, &cfg, &["boxA".into(), "boxB".into()]);
        fs::write(&ini_path, lines.join("\r\n")).unwrap();
        assert!(should_clear_openai_wincred_on_launch(
            &cfg,
            "boxA",
            &box_a_user,
            false,
            Some("prof_shared")
        ));
        write_openai_wincred_tombstone_marker(&box_a_user);
        assert!(!should_clear_openai_wincred_on_launch(
            &cfg,
            "boxA",
            &box_a_user,
            false,
            Some("prof_shared")
        ));

        // 2) boxA binds prof_shared and refreshes its token in-sandbox to v2_rotated
        apply_codex_auth_profile_to_box(&cfg, "boxA", Some("prof_shared")).unwrap();
        cfg.set_box_codex_auth_profile("boxA", Some("prof_shared"));
        let box_a_auth = box_a_user.join(r".codex\auth.json");
        fs::write(&box_a_auth, &raw_v2).unwrap();

        // 3) Assigning prof_shared to boxB must first write back boxA's fresher v2_rotated to vault
        //    AND warn about concurrent OAuth refresh token kickout with boxA!
        let msg_b = apply_codex_auth_profile_to_box(&cfg, "boxB", Some("prof_shared")).unwrap();
        assert!(msg_b.contains("同步更新的 Token"), "msg_b={msg_b}");
        assert!(msg_b.contains("沙盒 [boxA]") && msg_b.contains("互踢"), "msg_b={msg_b}");
        let box_b_auth = sb_root.join(r"boxB\user\current\.codex\auth.json");
        assert_eq!(fs::read_to_string(&box_b_auth).unwrap(), raw_v2);
        assert_eq!(
            fs::read_to_string(cfg.codex_auth_profiles_dir().join("prof_shared.json")).unwrap(),
            raw_v2
        );

        // 4) Snapshot reports OAuth concurrent sharing warning when boxA and boxB share prof_shared
        cfg.set_box_codex_auth_profile("boxB", Some("prof_shared"));
        let snap = get_sandbox_snapshot(&cfg);
        assert!(snap
            .managed
            .iter()
            .all(|b| b.account_warning.as_deref().is_some_and(|w| w.contains("互踢"))));

        // 5) Applying prof_shared to host also warns about sandbox peers
        let (host_msg, _) = apply_codex_auth_profile_to_host(&cfg, "prof_shared").unwrap();
        assert!(host_msg.contains("互踢"), "host_msg={host_msg}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_review_hardening_markers_vault_identity_preflight_and_ext_rollback() {
        let tmp = make_temp_test_dir("review_hardening");
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let sbie_dir = tmp.join("Sbie");
        fs::create_dir_all(host_home.join(".codex")).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&sbie_dir).unwrap();

        let u = host_home.to_string_lossy().into_owned();
        let ini_path = sbie_dir.join("Sandboxie.ini");
        let mut cfg = AppConfig {
            user_home: u.clone(),
            sandboxie_dir: sbie_dir.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".into()]),
            enabled_agents: vec!["antigravity".into(), "codex".into()],
            ..AppConfig::default()
        };
        let mut synced_lines = vec![
            "[GlobalSettings]".to_string(),
            format!("FileRootPath={}\\%SANDBOX%", sb_root.display()),
            "[box1]".to_string(),
            "Enabled=y".to_string(),
        ];
        apply_sync_rules_in_memory(&mut synced_lines, &cfg, &["box1".into()]);
        let base_ini = format!("{}\r\n", synced_lines.join("\r\n"));
        fs::write(&ini_path, &base_ini).unwrap();

        // 1) Split WinCred vs auth-files markers: launching Antigravity writes WinCred marker only,
        //    so subsequent first GPT launch STILL requests clear_openai_auth_files!
        let box_user = sb_root.join(r"box1\user\current");
        fs::create_dir_all(box_user.join(".codex")).unwrap();
        assert!(should_clear_openai_wincred_on_launch(&cfg, "box1", &box_user, false, None));
        write_openai_wincred_tombstone_marker(&box_user);
        assert!(should_clear_openai_auth_files_on_launch(&box_user, true, None));
        write_openai_auth_files_tombstone_marker(&box_user);
        assert!(!should_clear_openai_auth_files_on_launch(&box_user, true, None));

        // Non-GPT launch must NOT clear WinCred when box already has an independent Codex login
        let box2_user = sb_root.join(r"box2\user\current");
        fs::create_dir_all(box2_user.join(".codex")).unwrap();
        let jwt_indep = make_synthetic_jwt(r#"{"email":"indep@example.com"}"#);
        fs::write(
            box2_user.join(r".codex\auth.json"),
            format!(r#"{{"tokens":{{"id_token":"{jwt_indep}"}}}}"#),
        )
        .unwrap();
        assert!(!should_clear_openai_wincred_on_launch(&cfg, "box1", &box2_user, false, None));

        // 2) check_live_auth_newer_than_vault must reject API Key / {} vs OAuth cross-overwrites
        let api_key_file = tmp.join("api_key.json");
        let oauth_file = tmp.join("oauth.json");
        let empty_obj = tmp.join("empty_obj.json");
        fs::write(&api_key_file, r#"{"OPENAI_API_KEY":"sk-test-synthetic"}"#).unwrap();
        fs::write(
            &oauth_file,
            format!(r#"{{"tokens":{{"id_token":"{jwt_indep}"}},"last_refresh":"2026-12-16T01:00:00Z"}}"#),
        )
        .unwrap();
        fs::write(&empty_obj, r#"{}"#).unwrap();
        assert!(check_live_auth_newer_than_vault(&oauth_file, &api_key_file).is_none());
        assert!(check_live_auth_newer_than_vault(&api_key_file, &oauth_file).is_none());
        assert!(check_live_auth_newer_than_vault(&empty_obj, &oauth_file).is_none());

        // 3) apply_codex_auth_profile_to_host must auto-backup unbacked-up host login even when
        //    host_codex_auth_profile points to a different profile
        let jwt_new = make_synthetic_jwt(r#"{"email":"manual_host@example.com"}"#);
        let raw_manual = format!(r#"{{"tokens":{{"id_token":"{jwt_new}"}}}}"#);
        import_codex_auth_profile_from_file(&cfg, "prof_a", &oauth_file).unwrap();
        cfg.host_codex_auth_profile = Some("prof_a".into());
        fs::write(host_home.join(r".codex\auth.json"), &raw_manual).unwrap();
        let (_, bak_id) = apply_codex_auth_profile_to_host(&cfg, "prof_a").unwrap();
        assert!(bak_id.is_some(), "manual host login must be backed up before overwrite");

        // 4) GPT preflight blocks partial wildcards, spaces before '=', OpenPipePath, and comma/.. INI injection
        assert!(!is_safe_user_dir_for_ini_rule(r"cmd.exe,C:\Windows", &cfg, true));
        assert!(!is_safe_user_dir_for_ini_rule(r"E:\Projects\..\Windows", &cfg, true));
        for bad_rule in [
            format!("OpenFilePath={u}\\.codex\\auth*\r\n"),
            "OpenFilePath=%AppData%\\Cod*\r\n".to_string(),
            format!("OpenFilePath = {u}\\.codex\\sessions\r\n"),
            format!("OpenPipePath={u}\\.codex\\auth.json\r\n"),
        ] {
            fs::write(&ini_path, format!("{base_ini}{bad_rule}")).unwrap();
            assert!(
                check_gpt_auth_isolation_error(&cfg, "box1").is_some(),
                "must block conflicting rule: {bad_rule}"
            );
        }

        // 5) Paired IndexedDB (.leveldb + .blob) failure rolls back BOTH dirs, and rotation keeps manual dirs
        let ext_root = tmp.join("ChromeUserData");
        let ext_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let rels = chrome_extension_data_rel_paths(ext_id);
        for prof in ["Default", "Profile 1"] {
            for rel in [&rels[2], &rels[3]] {
                let d = ext_root.join(prof).join(rel);
                fs::create_dir_all(&d).unwrap();
                fs::write(d.join("v.txt"), prof).unwrap();
            }
        }
        let res = sync_extension_data_with_copy(
            &ext_root,
            "Default",
            &["Profile 1".into()],
            &[ext_id.into()],
            |src, dst| {
                if dst.to_string_lossy().ends_with(".blob") {
                    return Err("blob copy failed".into());
                }
                copy_ext_data_dir_recursive(src, dst)
            },
        )
        .unwrap();
        assert!(matches!(res.profiles[0].1, ProfileSyncStatus::Failed { rollback: Some(Ok(())), .. }));
        assert_eq!(
            fs::read_to_string(ext_root.join("Profile 1").join(&rels[2]).join("v.txt")).unwrap(),
            "Profile 1"
        );
        assert_eq!(
            fs::read_to_string(ext_root.join("Profile 1").join(&rels[3]).join("v.txt")).unwrap(),
            "Profile 1"
        );
        let manual_keep = ext_root.join("AgentBoxExtSyncBackup").join("my_manual_backup");
        fs::create_dir_all(&manual_keep).unwrap();
        for ts_dir in ["20261201-010101", "20261202-010101", "20261203-010101", "20261204-010101"] {
            fs::create_dir_all(ext_root.join("AgentBoxExtSyncBackup").join(ts_dir)).unwrap();
        }
        rotate_ext_sync_backups(&ext_root.join("AgentBoxExtSyncBackup"), 3);
        assert!(manual_keep.is_dir());
        assert!(!ext_root.join("AgentBoxExtSyncBackup").join("20261201-010101").exists());
        assert!(ext_root.join("AgentBoxExtSyncBackup").join("20261204-010101").is_dir());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_full_host_access_always_on_and_legacy_cleanup_sync() {
        // Legacy JSON fields `fullHostAccess:false` / `protectInstallDirs:false` are ignored
        // and omitted on serialization because both invariants are permanently always-ON.
        let legacy: AppConfig = serde_json::from_str(
            r#"{"managedBoxes":["box1"],"fullHostAccess":false,"protectInstallDirs":false}"#,
        )
        .unwrap();
        let saved: serde_json::Value = serde_json::to_value(&legacy).unwrap();
        assert!(saved.get("fullHostAccess").is_none());
        assert!(saved.get("protectInstallDirs").is_none());

        let tmp = make_temp_test_dir("full_host_access_always_on");
        let ini = tmp.join("Sandboxie.ini");
        let cfg_file = tmp.join("config.json");
        let host_home = tmp.join("home");
        let sb_root = tmp.join("Sandboxes");
        let custom_global_root = tmp.join("GlobalBoxes");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&custom_global_root).unwrap();

        fs::write(
            &ini,
            format!(
                "[GlobalSettings]\r\nFileRootPath={}\\%SANDBOX%\r\n\r\n[box1]\r\nEnabled=y\r\nBlockNetworkFiles=y\r\nDontOpenForBoxed=y\r\nOriginalToken=n\r\nOpenPipePath=C:\\\\\r\nClosedFilePath={LEGACY_CODEX_AUTH_VAULT_CLOSED_RULE}\r\nClosedFilePath={LEGACY_UPDATER_TRUST_CLOSED_RULE}\r\nOpenFilePath=E:\\OldProj\r\nClosedFilePath=D:\\OS\\MacType\\*\r\n",
                custom_global_root.display()
            ),
        )
        .unwrap();

        let mut cfg = AppConfig {
            user_home: host_home.to_string_lossy().into_owned(),
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".to_string()]),
            removed_project_dirs: vec![r"E:\OldProj".to_string()],
            removed_conflict_dll_dirs: vec![r"D:\OS\MacType".to_string()],
            managed_install_dir_history: vec![r"D:\Apps\OldTool".to_string()],
            enabled_agents: vec!["antigravity".to_string(), "codex".to_string()],
            ..AppConfig::default()
        };

        let snap_before = get_sandbox_snapshot(&cfg);
        assert!(snap_before.managed[0].stale_removed_count >= 5);
        assert_eq!(snap_before.managed[0].trailing_slash_count, 1);

        let mock_ops = MockRuntimeOps::stopped();
        sync_all_sandboxes_with_ops(&mut cfg, &cfg_file, Some("box2"), "#3399ff", false, &mock_ops)
            .unwrap();

        assert!(cfg.removed_project_dirs.is_empty());
        assert!(cfg.removed_conflict_dll_dirs.is_empty());
        assert!(cfg.managed_install_dir_history.is_empty());

        let lines = read_ini_lines_auto(&ini).unwrap();
        for box_name in ["box1", "box2"] {
            let (s, e) = find_section_bounds(&lines, box_name).unwrap();
            let sec = &lines[s + 1..e];
            assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(r"OpenPipePath=A:\")));
            assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(r"OpenPipePath=C:\")));
            assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(r"OpenPipePath=Z:\")));
            assert!(sec
                .iter()
                .any(|l| l.eq_ignore_ascii_case(r"OpenPipePath=\Device\Mup\*")));
            assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case("OpenPipePath=*")));
            assert!(sec.iter().any(|l| l.eq_ignore_ascii_case("DontOpenForBoxed=n")));
            assert!(sec.iter().any(|l| l.eq_ignore_ascii_case("BlockNetworkFiles=n")));
            assert!(sec.iter().any(|l| l.eq_ignore_ascii_case("OriginalToken=y")));
            assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case("BlockNetworkFiles=y")));
            assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case("DontOpenForBoxed=y")));
            assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case("OriginalToken=n")));
            assert!(sec
                .iter()
                .any(|l| l.eq_ignore_ascii_case(r"WriteFilePath=%LocalAppData%\Microsoft\Vault")));
            assert!(sec
                .iter()
                .any(|l| l.eq_ignore_ascii_case(r"WriteFilePath=%AppData%\Microsoft\Vault")));
            assert!(sec
                .iter()
                .any(|l| l.eq_ignore_ascii_case(r"WriteFilePath=%LocalAppData%\antigravity-updater")));
            assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(
                "ClosedFilePath={AGENTBOX_LOCAL_DATA_CLOSED_RULE}"
            ))));
            assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(
                "ClosedFilePath={LEGACY_CODEX_AUTH_VAULT_CLOSED_RULE}"
            ))));
            assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(
                "ClosedFilePath={LEGACY_UPDATER_TRUST_CLOSED_RULE}"
            ))));
            assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case(r"OpenFilePath=E:\OldProj")));
            assert!(!sec.iter().any(|l| l.eq_ignore_ascii_case(r"ClosedFilePath=D:\OS\MacType\*")));
            assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(
                r"ClosedFilePath={}\*",
                sb_root.display()
            ))));
            assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(
                r"ClosedFilePath={}\*",
                custom_global_root.display()
            ))));
            assert!(sec.iter().any(|l| l.eq_ignore_ascii_case(&format!(
                "ReadFilePath={}",
                ini.display()
            ))));
            assert_eq!(check_gpt_auth_isolation_error(&cfg, box_name), None);
        }

        let snap_after = get_sandbox_snapshot(&cfg);
        assert_eq!(snap_after.managed.len(), 2);
        for info in &snap_after.managed {
            assert_eq!(info.issue_count(), 0, "unexpected issues for {}", info.name);
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_gpt_preflight_allows_unscoped_box_drive_openpipe_but_blocks_unsafe_variants() {
        let tmp = make_temp_test_dir("gpt_full_host_preflight");
        let ini_path = tmp.join("Sandboxie.ini");
        let cfg = AppConfig {
            sandboxie_dir: tmp.to_string_lossy().into_owned(),
            user_home: r"C:\Users\demo".to_string(),
            enabled_agents: vec!["codex".into()],
            ..AppConfig::default()
        };

        let mut synced_lines = vec![
            "[GlobalSettings]".to_string(),
            "[gpt1]".to_string(),
            "Enabled=y".to_string(),
        ];
        apply_sync_rules_in_memory(&mut synced_lines, &cfg, &["gpt1".into()]);
        synced_lines.retain(|l| !l.to_ascii_lowercase().starts_with("openpipepath="));
        let valid_box = format!("{}\r\n", synced_lines.join("\r\n"));

        // Allowed: unscoped bare drive-root OpenPipePath + \Device\Mup\* directly on [gpt1]
        fs::write(
            &ini_path,
            format!("{valid_box}OpenPipePath=C:\\\r\nOpenPipePath=E:\\\r\nOpenPipePath=\\Device\\Mup\\*\r\n"),
        )
        .unwrap();
        assert_eq!(check_gpt_auth_isolation_error(&cfg, "gpt1"), None);

        // Blocked: wildcard, process-scoped drive root, OpenFilePath=C:\, user profile, .codex, or GlobalSettings/Template
        for bad_ini in [
            format!("{valid_box}OpenPipePath=*\r\n"),
            format!("{valid_box}OpenPipePath=C:\\*\r\n"),
            format!("{valid_box}OpenPipePath=codex.exe,C:\\\r\n"),
            format!("{valid_box}OpenFilePath=C:\\\r\n"),
            format!("{valid_box}OpenPipePath=C:\\Users\\demo\r\n"),
            format!("{valid_box}OpenPipePath=C:\\Users\\demo\\.codex\r\n"),
            format!(
                "[GlobalSettings]\r\nOpenPipePath=C:\\\r\n{}",
                valid_box.strip_prefix("[GlobalSettings]\r\n").unwrap()
            ),
            format!(
                "{valid_box}Template=BroadOpen\r\n[Template_BroadOpen]\r\nOpenPipePath=C:\\\r\n"
            ),
        ] {
            fs::write(&ini_path, &bad_ini).unwrap();
            assert!(
                check_gpt_auth_isolation_error(&cfg, "gpt1").is_some(),
                "must fail-closed on unsafe INI:\n{bad_ini}"
            );
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_closed_sandbox_root_rejects_unsafe_paths_and_honors_global_file_root() {
        let cfg = AppConfig {
            user_home: r"C:\Users\alice".to_string(),
            sandboxie_dir: r"D:\Program Files\Sandboxie-Plus".to_string(),
            sandbox_root_dir: r"D:\Program Files\Sandbox".to_string(),
            ..AppConfig::default()
        };

        assert!(is_safe_closed_sandbox_root(r"D:\Program Files\Sandbox", &cfg));
        assert!(is_safe_closed_sandbox_root(r"F:\MyBoxes\alice", &cfg));
        for unsafe_dir in [
            r"C:\",
            r"D:\",
            r"C:\Users",
            r"C:\Users\alice",
            r"C:\Windows",
            r"D:\Program Files",
            r"D:\Program Files\Sandboxie-Plus",
            r"D:\Sandbox\*",
            r"D:\Sandbox\..\Other",
        ] {
            assert!(
                !is_safe_closed_sandbox_root(unsafe_dir, &cfg),
                "must reject unsafe sandbox root: {unsafe_dir}"
            );
        }

        let ini_lines = vec![
            "[GlobalSettings]".to_string(),
            r"FileRootPath=F:\MyBoxes\%USER%\%SANDBOX%".to_string(),
        ];
        let closed = required_closed_paths_with_ini(&cfg, Some(&ini_lines));
        assert!(closed.iter().any(|p| p.eq_ignore_ascii_case(r"F:\MyBoxes\alice\*")));
        assert!(closed.iter().any(|p| p.eq_ignore_ascii_case(r"D:\Program Files\Sandbox\*")));
        assert!(closed.iter().any(|p| p.eq_ignore_ascii_case(AGENTBOX_LOCAL_DATA_CLOSED_RULE)));
    }

    #[test]
    fn test_comprehensive_review_sandbox_isolation_hardening() {
        let tmp = make_temp_test_dir("review_sandbox_hardening");
        let host_home = tmp.join("HostHome");
        let sb_root = tmp.join("Sandboxes");
        let custom_box_root = tmp.join("IsolatedPerBoxRoot");
        let sbie_dir = tmp.join("Sbie");
        let cfg_file = tmp.join("config.json");
        fs::create_dir_all(&host_home).unwrap();
        fs::create_dir_all(&sb_root).unwrap();
        fs::create_dir_all(&custom_box_root).unwrap();
        fs::create_dir_all(&sbie_dir).unwrap();

        let u = host_home.to_string_lossy().into_owned();
        let ini_path = sbie_dir.join("Sandboxie.ini");
        let mut cfg = AppConfig {
            user_home: u.clone(),
            sandboxie_dir: sbie_dir.to_string_lossy().into_owned(),
            sandbox_root_dir: sb_root.to_string_lossy().into_owned(),
            managed_boxes: Some(vec!["box1".into(), "box2".into()]),
            enabled_agents: vec![
                "antigravity".into(),
                "codex".into(),
                "cursor".into(),
                "gemini_cli".into(),
            ],
            config_file_path: Some(cfg_file.clone()),
            ..AppConfig::default()
        };

        // 1. Per-box FileRootPath with \??\ prefix generates ClosedFilePath + config.json ReadFilePath
        let mut lines = vec![
            "[GlobalSettings]".to_string(),
            format!(r"FileRootPath=\??\{}\%SANDBOX%", sb_root.display()),
            "[box1]".to_string(),
            "Enabled=y".to_string(),
            "[box2]".to_string(),
            "Enabled=y".to_string(),
            format!(r"FileRootPath=\??\{}\%SANDBOX%", custom_box_root.display()),
        ];
        apply_sync_rules_in_memory(&mut lines, &cfg, &["box1".into(), "box2".into()]);
        fs::write(&ini_path, lines.join("\r\n")).unwrap();
        assert_eq!(
            resolve_box_data_dir(&cfg, &lines, "box2"),
            custom_box_root.join("box2")
        );
        let (b1s, b1e) = find_section_bounds(&lines, "box1").unwrap();
        let b1_slice = &lines[b1s + 1..b1e];
        assert!(b1_slice.iter().any(|l| l.eq_ignore_ascii_case(&format!(
            r"ClosedFilePath={}\*",
            custom_box_root.display()
        ))));
        assert!(b1_slice
            .iter()
            .any(|l| l.eq_ignore_ascii_case(&format!("ClosedFilePath={AGENTBOX_LOCAL_DATA_CLOSED_RULE}"))));
        assert!(b1_slice
            .iter()
            .any(|l| l.eq_ignore_ascii_case(&format!("ReadFilePath={}", cfg_file.display()))));
        assert_eq!(check_gpt_auth_isolation_error(&cfg, "box1"), None);
        assert_eq!(check_preset_auth_isolation_error(&cfg, "box1", "cursor"), None);

        // 2. B-01: Removing ANY codex preset isolated path (e.g. .codex\secrets or %LocalAppData%\OpenAI\Codex) blocks preflight
        for missing_rule in [
            format!(r"WriteFilePath={u}\.codex\secrets"),
            format!(r"WriteFilePath={u}\.codex\process_manager"),
            format!(r"WriteFilePath={u}\.codex\app-server-control"),
            format!(r"WriteFilePath={u}\.codex\.codex-global-state.json*"),
            r"WriteFilePath=%LocalAppData%\OpenAI\Codex".to_string(),
            format!("ClosedFilePath={AGENTBOX_LOCAL_DATA_CLOSED_RULE}"),
        ] {
            let trimmed: Vec<String> = lines
                .iter()
                .filter(|l| !l.eq_ignore_ascii_case(&missing_rule))
                .cloned()
                .collect();
            fs::write(&ini_path, trimmed.join("\r\n")).unwrap();
            assert!(
                check_gpt_auth_isolation_error(&cfg, "box1").is_some(),
                "must fail-closed when missing: {missing_rule}"
            );
        }

        // 3. Sandbox B-2: Full-path process prefix, \Device\Harddisk*, unexpanded %VAR%, \Registry\User\..., duplicate section
        let good_ini = lines.join("\r\n");
        for bad_append in [
            format!("[box1]\r\nOpenFilePath=C:\\Tools\\app.exe,{u}\\.codex\\auth.json"),
            "[box1]\r\nOpenFilePath=\\Device\\HarddiskVolume3\\Users\\demo\\.codex\\auth.json".to_string(),
            "[box1]\r\nOpenFilePath=%CUSTOM_UNKNOWN_VAR%\\.codex\\auth.json".to_string(),
            "[box1]\r\nOpenKeyPath=\\Registry\\User\\S-1-5-21-1000\\Software\\AgentBox".to_string(),
            "[GlobalSettings]\r\nOpenCredentials=y".to_string(),
            format!("[box1]\r\nOpenFilePath={u}\\.codex\\secrets"),
        ] {
            fs::write(&ini_path, format!("{good_ini}\r\n{bad_append}\r\n")).unwrap();
            assert!(
                check_gpt_auth_isolation_error(&cfg, "box1").is_some(),
                "must block bypass: {bad_append}"
            );
        }

        // 4. Pipe '|' rejected in user project dir validator
        assert!(!is_safe_user_dir_for_ini_rule(r"|E:\Projects", &cfg, true));

        // 5. Codex auth JSON strictness rejects {} and {"status":"initializing"}
        assert!(!agents::has_valid_codex_auth_credentials(r"{}"));
        assert!(!agents::has_valid_codex_auth_credentials(
            r#"{"status":"initializing"}"#
        ));
        assert!(agents::has_valid_codex_auth_credentials(
            r#"{"OPENAI_API_KEY":"sk-live-123"}"#
        ));
        assert!(agents::has_valid_codex_auth_credentials(
            r#"{"tokens":{"access_token":"tok"}}"#
        ));
        assert!(validate_codex_auth_json_bytes(br#"{"status":"initializing"}"#).is_err());

        // 6. Gemini-CLI-only preset check succeeds without Antigravity preset rules
        cfg.enabled_agents = vec!["gemini_cli".into()];
        let mut gem_lines = vec![
            "[GlobalSettings]".to_string(),
            format!(r"FileRootPath={}\%SANDBOX%", sb_root.display()),
            "[box1]".to_string(),
            "Enabled=y".to_string(),
        ];
        apply_sync_rules_in_memory(&mut gem_lines, &cfg, &["box1".into()]);
        fs::write(&ini_path, gem_lines.join("\r\n")).unwrap();
        assert_eq!(check_preset_auth_isolation_error(&cfg, "box1", "gemini_cli"), None);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn agy_cli_preset_target_detection_and_isolation_plan() {
        let spec = agents::get_target_spec("agy_cli").expect("agy_cli target must exist");
        assert_eq!(spec.kind, TargetKind::TerminalCli);
        assert_eq!(spec.process_names, &["agy.exe"]);
        assert_eq!(agents::preset_id_for_target("agy_cli"), Some("antigravity"));

        let tmp = winapi::unique_temp_path(&std::env::temp_dir().join("agent_box_test_agy_cli"));
        let agy_bin = tmp.join(r"AppData\Local\agy\bin\agy.exe");
        fs::create_dir_all(agy_bin.parent().unwrap()).unwrap();
        fs::write(&agy_bin, b"stub").unwrap();
        assert_eq!(
            agents::auto_detect_target_path("agy_cli", &tmp.to_string_lossy()),
            Some(agy_bin)
        );

        let cfg = AppConfig {
            user_home: tmp.join("home").display().to_string(),
            sandboxie_dir: tmp.display().to_string(),
            sandbox_root_dir: tmp.join("boxes").display().to_string(),
            managed_boxes: Some(vec!["box1".into()]),
            enabled_agents: vec!["antigravity".into()],
            ..AppConfig::default()
        };
        let user = tmp.join(r"boxes\box1\user\current");
        let plan = || antigravity_launch_isolation(&cfg, "box1", "agy_cli", &user);
        let mut lines = vec!["[box1]".into(), "Enabled=y".into()];
        apply_sync_rules_in_memory(&mut lines, &cfg, &["box1".into()]);
        let good = lines.join("\r\n");
        let missing = good.replace(&format!("WriteFilePath={PSTORE_PATH}"), "");
        fs::write(cfg.ini_path(), missing).unwrap();
        assert!(plan().unwrap_err().contains("同步配置"));
        fs::write(cfg.ini_path(), good).unwrap();
        assert_eq!(plan().unwrap(), Some(AntigravityIsolation::Full));
        fs::create_dir_all(user.join(".gemini")).unwrap();
        fs::write(user.join(WINCRED_TOMBSTONE_MARKER_FILE), b"1").unwrap();
        assert_eq!(plan().unwrap(), Some(AntigravityIsolation::UnifiedOnly));
        fs::write(user.join(UNIFIED_SESSION), b"existing").unwrap();
        assert_eq!(plan().unwrap(), None);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn zsh_launcher_allows_only_setup_env_and_interactive_profiles() {
        let cmd = r"env.exe -- CODEX_HOME=/host HTTP_PROXY=a HTTPS_PROXY=b ALL_PROXY=c NO_PROXY=d PATH=/tmp MSYSTEM=UCRT64 ZDOTDIR=/x/zsh CHERE_INVOKING=1 MSYS2_PATH_TYPE=inherit /usr/bin/zsh -li --";
        let spec = parse_zsh_commandline(cmd).unwrap();
        assert_eq!(spec.prefix_args, [
            "MSYSTEM=UCRT64", "ZDOTDIR=/x/zsh", "CHERE_INVOKING=1",
            "MSYS2_PATH_TYPE=inherit", "/usr/bin/zsh", "-li",
        ]);
        assert_eq!(bootstrap_prefix_args(&spec).last().unwrap(), "-l");
        for flag in ["-c", "--command", "--command=echo", "-lic", "-cl"] {
            assert!(parse_zsh_commandline(&format!("zsh {flag} echo")).is_none());
        }
        assert!(parse_zsh_commandline("other.exe /usr/bin/zsh").is_none());
        assert!(parse_zsh_commandline("env.exe --split-string=/usr/bin/zsh").is_none());
        let wrapper = Path::new(r"C:\中文工具\zsh.cmd");
        for line in [r"C:\中文工具\zsh.exe -l", r"%~Dp0zsh.exe -l %*"] {
            let spec = parse_zsh_cmd_wrapper(wrapper, line).unwrap();
            assert_eq!(spec.exe, wrapper.with_extension("exe"));
        }
    }

    #[test]
    fn wt_zsh_portable_profile_is_local_and_path_search_skips_bad_candidates() {
        let root = make_temp_test_dir("cli_wt_settings");
        let portable = root.join("portable");
        let alias = root.join("WindowsApps");
        let bin = root.join("bin");
        for dir in [&portable, &alias, &bin] {
            fs::create_dir_all(dir).unwrap();
        }
        let path = std::env::join_paths([&alias, &portable, &bin]).unwrap();
        fs::write(alias.join("zsh.exe"), b"alias").unwrap();
        fs::write(portable.join("zsh.cmd"), "echo zsh").unwrap();
        fs::write(bin.join("zsh.cmd"), r"%~dp0missing\zsh.exe").unwrap();
        fs::write(bin.join("zsh.exe"), b"zsh").unwrap();
        let wt = portable.join("wt.exe");
        fs::write(&wt, b"wt").unwrap();
        let lad = root.join("AppData").join("Local");
        let unpackaged = resolve_wt_settings_for_exe(&wt, Some(&lad)).unwrap();
        let store = resolve_wt_settings_for_exe(&alias.join("wt.exe"), Some(&lad)).unwrap();
        assert_ne!(store, unpackaged);
        let guid = "{12345678-1234-1234-1234-123456789abc}";
        assert!(!is_wt_profile_guid("{invalid}"));
        let mut settings = serde_json::json!({
            "defaultProfile": guid,
            "profiles":{"list":[{"guid":guid, "commandline":"powershell.exe"}]}
        });
        for file in [unpackaged, store.clone()] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, settings.to_string()).unwrap();
        }
        // Duplicate GUID where one copy elevates must be rejected.
        let dup = serde_json::json!({
            "profiles":{"list":[
                {"guid":guid, "elevate":false, "commandline":"cmd.exe"},
                {"guid":guid.to_ascii_uppercase(), "elevate":true, "commandline":"cmd.exe"}
            ]}
        });
        assert_eq!(parse_non_elevated_wt_profile_guid(&dup), None);
        // Profile with blocked environment override (CODEX_HOME / proxy) must be rejected.
        let bad_env = serde_json::json!({
            "profiles":{"list":[
                {"guid":guid, "elevate":false, "commandline":"cmd.exe", "environment":{"CODEX_HOME":"X:\\other"}}
            ]}
        });
        assert_eq!(parse_non_elevated_wt_profile_guid(&bad_env), None);
        // Store-only Zsh spec must still supply DirectZsh fallback without lending its GUID.
        let mut store_zsh = settings.clone();
        store_zsh["profiles"]["list"][0]["commandline"] =
            format!(r#""{}" -li"#, bin.join("zsh.exe").display()).into();
        fs::write(&store, store_zsh.to_string()).unwrap();
        fs::write(portable.join(".portable"), b"").unwrap();
        let local = portable.join(r"settings\settings.json");
        assert_eq!(resolve_wt_settings_for_exe(&wt, Some(&lad)).unwrap(), local);
        fs::create_dir_all(local.parent().unwrap()).unwrap();
        let resolve = || resolve_cli_terminal_launcher(Some(&lad), &path).unwrap();
        let direct_from_store = resolve();
        assert!(matches!(
            &direct_from_store,
            CliTerminalLaunch::DirectZsh(z)
                if z.exe == bin.join("zsh.exe") && z.prefix_args == ["-li"]
        ));
        let direct = CliTerminalLaunch::DirectZsh(resolve_zsh_launcher(&[], &path).unwrap());
        assert!(matches!(
            &direct,
            CliTerminalLaunch::DirectZsh(z)
                if z.exe == bin.join("zsh.exe") && z.prefix_args == ["-l", "-i"]
        ));
        fs::write(&local, "invalid").unwrap();
        assert_eq!(resolve(), direct_from_store);
        settings["profiles"]["list"][0]["elevate"] = true.into();
        fs::write(&local, settings.to_string()).unwrap();
        assert_eq!(resolve(), direct);
        settings["profiles"]["list"][0]["elevate"] = false.into();
        settings["profiles"]["list"][0]["commandline"] =
            format!(r#""{}" -li"#, bin.join("zsh.exe").display()).into();
        fs::write(&local, settings.to_string()).unwrap();
        assert!(matches!(resolve(), CliTerminalLaunch::WtZsh { profile_guid, zsh, .. }
            if profile_guid == guid && zsh.prefix_args == ["-li"]));
        // env.exe pointing at a missing inner zsh must not block later valid candidates.
        let bad_env_dir = root.join("bad_env").join("usr").join("bin");
        fs::create_dir_all(&bad_env_dir).unwrap();
        let bad_env_exe = bad_env_dir.join("env.exe");
        fs::write(&bad_env_exe, b"env").unwrap();
        let bad_spec = ZshLaunchSpec {
            exe: bad_env_exe,
            prefix_args: vec!["/usr/bin/zsh".into(), "-l".into()],
            zsh_bin: "/usr/bin/zsh".into(),
        };
        assert!(!inner_zsh_exists(&bad_spec));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn wt_zsh_rejects_unsafe_args_and_preserves_direct_workdir() {
        let root = make_temp_test_dir("wt_unsafe");
        let cfg = AppConfig {
            sandboxie_dir: root.display().to_string(),
            user_home: root.join("home").display().to_string(),
            ..AppConfig::default()
        };
        let user = root.join("user");
        let zsh = parse_zsh_commandline(r"C:\bin\zsh.exe -li").unwrap();
        let work = Path::new(r"C:\项目;备份");
        let launch = |zsh| prepare_zsh_launch(
            &cfg, "Work", &user, agents::get_target_spec("agy_cli").unwrap(),
            Path::new(r"C:\bin\agy.exe"), work,
            CliTerminalLaunch::WtZsh {
                wt_exe: "wt.exe".into(), profile_guid: "{cmd}".into(), zsh,
            },
        );
        let rule = format!("writefilepath = {}", CLI_BOOTSTRAP_WRITE_PATH.to_ascii_uppercase());
        fs::write(cfg.ini_path(), format!("[Work]\n[Other]\n{rule}")).unwrap();
        assert_eq!(launch(zsh.clone()).err().unwrap(),
            "请先点击右上角「同步配置」，使 CLI 引导脚本隔离规则生效后再启动终端。");
        assert!(!user.exists());
        fs::write(cfg.ini_path(), format!("[work]\n{rule}")).unwrap();
        let (exe, args, pending) = launch(zsh.clone()).unwrap();
        assert_eq!(Path::new(&exe), zsh.exe);
        assert!(!args.iter().any(|arg| arg == "-w"));
        let host_path = pending.0.clone().unwrap();
        let content = fs::read_to_string(&host_path).unwrap();
        assert!(content.contains("if ! cd -- '/c/项目;备份'"));
        assert!(content.contains("无法进入工作目录"));
        assert!(content.contains("exec '/c/bin/zsh.exe' -l -i || exit 1"));
        assert!(content.contains(r"\033]0;"));

        // Simulate the early return on spawn failure before handing off cleanup to Zsh.
        let submit = |mut script: PendingCliScript| -> io::Result<()> {
            Command::new(root.join("missing.exe")).spawn()?.wait()?;
            script.0.take();
            Ok(())
        };
        assert_eq!(submit(pending).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(!host_path.exists());

        for bad in ["a;b", "a\rb", "a\nb", "a\0b"] {
            let unsafe_args = |title, dir: &str, guid, script, spec: &ZshLaunchSpec| {
                build_wt_zsh_target_args("Work", title, Path::new(dir), guid, script, spec).is_none()
            };
            assert!(unsafe_args(bad, "dir", "guid", "script", &zsh));
            assert!(unsafe_args("title", bad, "guid", "script", &zsh));
            assert!(unsafe_args("title", "dir", bad, "script", &zsh));
            assert!(unsafe_args("title", "dir", "guid", bad, &zsh));
            let mut unsafe_zsh = zsh.clone();
            unsafe_zsh.exe = bad.into();
            assert!(unsafe_args("title", "dir", "guid", "script", &unsafe_zsh));
            let mut unsafe_zsh = zsh.clone();
            unsafe_zsh.prefix_args.push(bad.into());
            assert!(unsafe_args("title", "dir", "guid", "script", &unsafe_zsh));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_bootstrap_script_exclusive_creation_and_reparse_checks() {
        let root = make_temp_test_dir("cli_bootstrap");
        let home = root.to_str().unwrap();
        let temp = root.join(r"AppData\Local\Temp");
        let write = || write_cli_bootstrap_script(&root, home, |_| "script".into()).unwrap();
        let (first, pending) = write();
        let (second, _) = write();
        assert_ne!(first, second);
        let name = first.rsplit('/').next().unwrap();
        let suffix = name.strip_prefix("agentbox_cli_").unwrap().strip_suffix(".sh").unwrap();
        assert_eq!(suffix.len(), 32);
        assert!(suffix.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(fs::read_to_string(temp.join(name)).unwrap(), "script");
        drop(pending);
        assert!(!temp.join(name).exists());

        let victim = root.join("victim");
        fs::write(&victim, "unchanged").unwrap();
        let result = write_cli_bootstrap_script(&root, home, |posix| {
            fs::hard_link(&victim, temp.join(posix.rsplit('/').next().unwrap())).unwrap();
            "overwrite".into()
        });
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&victim).unwrap(), "unchanged");
        // Remove the hard link left by the previous check so `temp` is empty, then verify
        // NTFS denies deletion specifically with ERROR_SHARING_VIOLATION (32) while locked.
        fs::remove_dir_all(&temp).unwrap();
        fs::create_dir_all(&temp).unwrap();
        let mut delete_err: Option<i32> = None;
        let (_posix, pending) = write_cli_bootstrap_script(&root, home, |_| {
            delete_err = fs::remove_dir(&temp).err().and_then(|e| e.raw_os_error());
            "ok".into()
        })
        .unwrap();
        assert_eq!(delete_err, Some(32), "expected ERROR_SHARING_VIOLATION (32)");
        drop(pending);
        fs::remove_dir_all(&temp).unwrap();
        let external = root.join("external");
        fs::create_dir(&external).unwrap();
        assert!(Command::new("cmd.exe").args(["/c", "mklink", "/J"])
            .arg(&temp).arg(&external).creation_flags(CREATE_NO_WINDOW)
            .status().unwrap().success());
        let result = write_cli_bootstrap_script(&root, home, |_| unreachable!());
        assert!(result.err().unwrap().contains("重解析点"));
        assert_eq!(fs::read_dir(&external).unwrap().count(), 0);
        fs::remove_dir(temp).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_powershell_probes_whole_no_daemon_option_only_for_codex() {
        let command = |codex: Option<&str>| decode_base64_utf16le(&build_powershell_cli_command(
            "Work", "CLI", Path::new(r"C:\work"), Path::new("cli.exe"), codex,
        ));
        let codex = command(Some(r"C:\Users\cc\.codex"));
        assert!(codex.contains(r"$env:CODEX_HOME = 'C:\Users\cc\.codex'"));
        assert!(codex.contains("$LASTEXITCODE -eq 0"));
        assert!(codex.contains(r"-cmatch '(^|\s)--no-daemon(\s|$)'"));
        assert!(codex.contains("& 'cli.exe' --no-daemon } else { & 'cli.exe' }"));
        let agy = command(None);
        assert!(!agy.contains("--help"));
        assert!(!agy.contains("--no-daemon"));
        assert!(!agy.contains("CODEX_HOME"));
    }

    #[test]
    fn wt_zsh_profile_wrapper_parsing_and_safe_args() {
        assert_eq!(
            win_to_msys_posix_path(Path::new(r"C:\Users\cc\AppData\Local\agy\bin\agy.exe")),
            "/c/Users/cc/AppData/Local/agy/bin/agy.exe"
        );
        assert_eq!(
            win_to_msys_posix_path(Path::new(r"\\?\E:\Projects\My App")),
            "/e/Projects/My App"
        );
        assert_eq!(win_to_msys_posix_path(Path::new(r"D:\")), "/d");

        let wt_json = r#"{
            "defaultProfile": "{c8e7b1a0-9d2f-4b5a-8e3c-1f2a3b4c5d6e}",
            "profiles": {
                "list": [
                    {
                        "guid": "{C8E7B1A0-9D2F-4B5A-8E3C-1F2A3B4C5D6E}",
                        "name": "Zsh (MSYS2 UCRT64)",
                        "elevate": true,
                        "commandline": "X:\\Env\\msys64\\usr\\bin\\env.exe MSYSTEM=UCRT64 MSYS2_PATH_TYPE=inherit CHERE_INVOKING=1 ZDOTDIR=/x/config/zsh /usr/bin/zsh -l"
                    }
                ]
            }
        }"#;
        let spec = parse_wt_settings_zsh_profile(&serde_json::from_str(wt_json).unwrap()).expect("must parse default zsh profile");
        assert_eq!(spec.exe, PathBuf::from(r"X:\Env\msys64\usr\bin\env.exe"));
        assert_eq!(spec.zsh_bin, "/usr/bin/zsh");
        assert!(spec.prefix_args.iter().any(|a| a == "MSYSTEM=UCRT64"));
        assert!(spec.prefix_args.iter().any(|a| a == "ZDOTDIR=/x/config/zsh"));
        assert!(spec.prefix_args.iter().any(|a| a == "-l"));
        assert!(spec.prefix_args.iter().any(|a| a == "-i"));

        // Non-zsh defaultProfile must NOT hijack to an unrelated profile
        let ps_json = r#"{
            "defaultProfile": "{ps}",
            "profiles": {
                "list": [
                    {"guid": "{ps}", "commandline": "powershell.exe"},
                    {"guid": "{zsh}", "commandline": "X:\\msys64\\usr\\bin\\zsh.exe -l"}
                ]
            }
        }"#;
        assert!(parse_wt_settings_zsh_profile(&serde_json::from_str(ps_json).unwrap()).is_none());

        // Wrapper zsh.cmd parsing resolves %~dp0 cleanly and drops %* (and ignores env setter lines).
        let wrapper = "@echo off\r\nset ZDOTDIR=/x/zsh\r\n\"%~dp0..\\..\\usr\\bin\\env.exe\" MSYSTEM=UCRT64 ZDOTDIR=/x/zsh /usr/bin/zsh -l %*\r\nexit /b %ERRORLEVEL%\r\n";
        let wrapped = parse_zsh_cmd_wrapper(Path::new(r"X:\Env\msys64\ucrt64\bin\zsh.cmd"), wrapper)
            .expect("must parse zsh.cmd");
        assert_eq!(wrapped.exe, PathBuf::from(r"X:\Env\msys64\usr\bin\env.exe"));
        assert_eq!(wrapped.zsh_bin, "/usr/bin/zsh");
        assert!(!wrapped.prefix_args.iter().any(|a| a == "%*"));
        assert!(wrapped.prefix_args.iter().any(|a| a == "ZDOTDIR=/x/zsh"));
        assert!(wrapped.prefix_args.iter().any(|a| a == "-l"));
        assert!(wrapped.prefix_args.iter().any(|a| a == "-i"));

        // Non-elevated WT profile lookup avoids WT #12597 (`elevate-shim.exe` double-quoting)
        let profile_settings = r#"{
            "profiles": {
                "defaults": { "elevate": false },
                "list": [
                    { "guid": "{zsh-elev}", "elevate": true, "commandline": "X:\\Env\\msys64\\usr\\bin\\env.exe /usr/bin/zsh -l" },
                    { "guid": "{10000000-0000-0000-0000-000000000001}", "commandline": "powershell.exe" },
                    { "guid": "{10000000-0000-0000-0000-000000000002}", "commandline": "%SystemRoot%\\System32\\cmd.exe" }
                ]
            }
        }"#;
        assert_eq!(
            parse_non_elevated_wt_profile_guid(&serde_json::from_str(profile_settings).unwrap()).as_deref(),
            Some("{10000000-0000-0000-0000-000000000002}")
        );
        let default_elev_settings = r#"{
            "profiles": {
                "defaults": { "elevate": true },
                "list": [
                    { "guid": "{10000000-0000-0000-0000-000000000003}", "commandline": "cmd.exe" }
                ]
            }
        }"#;
        assert_eq!(
            parse_non_elevated_wt_profile_guid(&serde_json::from_str(default_elev_settings).unwrap()),
            None
        );

        // WT args isolate into new window, bind a non-elevated profile via `-p`, separate options
        // with `--`, and pass a plain script path (zero `-c`, zero quotes, zero `<`, zero `;`).
        let script_posix = "/c/Users/cc/AppData/Local/Temp/agentbox_cli_1_2.sh";
        let args = build_wt_zsh_target_args(
            "runaanis06",
            "AGY",
            Path::new(r"C:\Users\o'brien"),
            "{cmd-ok}",
            script_posix,
            &spec,
        ).unwrap();
        assert_eq!(
            &args[..11],
            &[
                "-w",
                "new",
                "new-tab",
                "-p",
                "{cmd-ok}",
                "-d",
                r"C:\Users\o'brien",
                "--title",
                "[runaanis06] AGY",
                "--suppressApplicationTitle",
                "--",
            ]
        );
        assert_eq!(args[11], r"X:\Env\msys64\usr\bin\env.exe");
        assert!(!args.iter().any(|a| a == "-c" || a == "-i"));
        assert!(args.iter().any(|a| a == "-l"));
        assert_eq!(args.last().map(String::as_str), Some(script_posix));
        assert!(!args.last().unwrap().contains(' '));
        assert!(!args.last().unwrap().contains(';'));
        assert!(!args.last().unwrap().contains('<'));
        assert!(!args.last().unwrap().contains('"'));
        assert!(!args.last().unwrap().contains('\''));

        // CLI bootstrap scripts must be included in required WriteFilePath rules so OpenPipePath=C:\
        // never hides host-written `box_user\AppData\Local\Temp\agentbox_cli_*.sh` from zsh.
        assert!(
            required_write_paths(&AppConfig::default())
                .iter()
                .any(|p| p.eq_ignore_ascii_case(CLI_BOOTSTRAP_WRITE_PATH))
        );

        let script_wt = build_zsh_bootstrap_script(
            script_posix,
            "[runaanis06] AGY",
            Path::new(r"C:\Users\o'brien"),
            Path::new(r"C:\Users\cc\AppData\Local\agy\bin\agy.exe"),
            &spec,
            false,
            None,
        );
        assert!(script_wt.starts_with(&format!("rm -f -- '{script_posix}'")));
        assert!(script_wt.contains("cd -- '/c/Users/o'\\''brien'"));
        assert!(script_wt.contains("'/c/Users/cc/AppData/Local/agy/bin/agy.exe'"));
        assert!(script_wt.contains("exec '/usr/bin/zsh' -l -i"));
        assert!(!script_wt.contains("\\033]0;"));
        assert!(!script_wt.contains("--no-daemon"));

        let script_codex = build_zsh_bootstrap_script(
            script_posix,
            "[runaanis06] CODEX",
            Path::new(r"C:\Users\cc"),
            Path::new(r"X:\Env\nodejs\codex.cmd"),
            &spec,
            false,
            Some("/c/Users/cc/.codex"),
        );
        assert!(script_codex.contains("export CODEX_HOME='/c/Users/cc/.codex'"));
        assert!(script_codex.contains("command -v grep"));
        assert!(script_codex.contains("command grep -qE '(^|[[:space:]])--no-daemon([[:space:]]|$)'"));
        assert!(script_codex.contains("'/x/Env/nodejs/codex.cmd' --no-daemon"));
        assert!(script_codex.contains("else\n  '/x/Env/nodejs/codex.cmd'\nfi"));

        // Strict generated script name matcher must ignore user files like `agentbox_cli_backup.sh`.
        assert!(is_generated_cli_script_name(
            "agentbox_cli_0123456789abcdef0123456789abcdef.sh"
        ));
        assert!(!is_generated_cli_script_name("agentbox_cli_backup.sh"));
        assert!(!is_generated_cli_script_name("agentbox_cli_1234.sh"));

        // Direct Zsh fallback args (used when only MSIX WindowsApps\wt.exe exists)
        let direct_args = build_direct_zsh_target_args(script_posix, &spec);
        assert!(!direct_args.iter().any(|a| a == "-w" || a == "-d" || a == "--title" || a == "-c" || a == "-i"));
        assert!(direct_args.iter().any(|a| a == "ZDOTDIR=/x/config/zsh"));
        assert!(direct_args.iter().any(|a| a == "-l"));
        assert_eq!(direct_args.last().map(String::as_str), Some(script_posix));

        let script_direct = build_zsh_bootstrap_script(
            script_posix,
            "[runaanis06] AGY",
            Path::new(r"C:\Users\o'brien"),
            Path::new(r"C:\Users\cc\AppData\Local\agy\bin\agy.exe"),
            &spec,
            true,
            None,
        );
        assert!(script_direct.contains("printf '\\033]0;%s\\007' '[runaanis06] AGY'"));
        assert!(script_direct.contains("cd -- '/c/Users/o'\\''brien'"));
        assert!(script_direct.contains("'/c/Users/cc/AppData/Local/agy/bin/agy.exe'"));
        assert!(script_direct.contains("exec '/usr/bin/zsh' -l -i"));

        // MSIX WindowsApps paths must be skipped when selecting wt.exe
        assert!(is_windowsapps_path(Path::new(
            r"C:\Users\cc\AppData\Local\Microsoft\WindowsApps\wt.exe"
        )));
        assert!(is_windowsapps_path(Path::new(
            r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal_1.0\wt.exe"
        )));
        assert!(!is_windowsapps_path(Path::new(
            r"X:\Tools\WindowsTerminal\wt.exe"
        )));

        let tmp = winapi::unique_temp_path(&std::env::temp_dir().join("agent_box_test_wt_filter"));
        let msix_dir = tmp.join(r"Microsoft\WindowsApps");
        let portable_dir = tmp.join("PortableWT");
        fs::create_dir_all(&msix_dir).unwrap();
        fs::create_dir_all(&portable_dir).unwrap();
        fs::write(msix_dir.join("wt.exe"), b"alias").unwrap();
        assert_eq!(find_unpackaged_wt_in_paths([&msix_dir]), None);
        let portable_wt = portable_dir.join("wt.exe");
        fs::write(&portable_wt, b"portable").unwrap();
        assert_eq!(
            find_unpackaged_wt_in_paths([&msix_dir, &portable_dir]),
            Some(portable_wt)
        );
        let _ = fs::remove_dir_all(&tmp);
    }
}

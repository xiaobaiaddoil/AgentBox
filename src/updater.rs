//! Frozen update batches. Stage 2 owns cancellation, prompts and configuration saves.

mod detect;
mod engine;
pub(crate) use engine::safe_path;
mod source;
#[cfg(test)]
mod tests;
mod transport;
mod trust;

use crate::{config::AppConfig, sandboxie, winapi};
use sandboxie::ProcessOwner;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use winapi::ProcessIdentity;

const BUILTINS: [&str; 9] = [
    "ag_agent",
    "ag_ide",
    "agy_cli",
    "codex_cli",
    "gpt_desktop",
    "claude_cli",
    "gemini_cli",
    "cursor",
    "windsurf",
];
type Result<T> = std::result::Result<T, String>;
const LIMIT: usize = 4 * 1024 * 1024;
const BUFFER: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Identifier {
    Number(u64),
    Text(String),
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Channel {
    Preview(Vec<Identifier>),
    Stable,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 4], Channel);

impl Version {
    pub fn parse(raw: &str) -> Result<Self> {
        let bad = || format!("无效版本 {raw}");
        let text = raw.strip_prefix('v').unwrap_or(raw);
        if text.len() > 96 {
            return Err(bad());
        }
        let identifiers = |s: &str| {
            s.split('.')
                .all(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        };
        let text = if let Some((s, b)) = text.split_once('+') {
            if !identifiers(b) {
                return Err(bad());
            }
            s
        } else {
            text
        };
        let (numbers, channel) = if let Some((n, p)) = text.split_once('-') {
            if !identifiers(p) {
                return Err(bad());
            }
            let mut ids = vec![];
            for t in p.split('.') {
                ids.push(if t.bytes().all(|b| b.is_ascii_digit()) {
                    Identifier::Number(t.parse().map_err(|_| bad())?)
                } else {
                    Identifier::Text(t.into())
                });
            }
            (n, Channel::Preview(ids))
        } else {
            (text, Channel::Stable)
        };
        let mut parts = [0; 4];
        for (i, s) in numbers.split('.').enumerate() {
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad());
            }
            *parts.get_mut(i).ok_or_else(bad)? = s.parse().map_err(|_| bad())?;
        }
        Ok(Self(parts, channel))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallKind {
    Native,
    NpmGlobal { prefix: PathBuf, package: String },
    Winget { package_id: String },
    Msix { package_family: String },
    Portable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallScope {
    User,
    Machine,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalInstall {
    pub exe_path: PathBuf,
    pub install_dir: PathBuf,
    pub version: String,
    pub kind: InstallKind,
    pub scope: InstallScope,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Detection {
    Missing,
    Single(LocalInstall),
    Conflict(Vec<LocalInstall>),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Installer {
    Nsis,
    Inno,
    Portable,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CustomSpec {
    pub id: String,
    pub package: Option<String>,
    pub package_id: Option<String>,
    pub repo: Option<String>,
    pub asset_pattern: Option<String>,
    pub url: Option<String>,
    pub exe_path: Option<String>,
    pub installer: Option<Installer>,
    pub sha256: Option<String>,
    pub publisher: Option<String>,
    pub version: Option<String>,
    pub trusted_fingerprint: Option<String>,
}

fn atom(s: &str) -> bool {
    s.len() <= 128
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !s.contains("..")
        && !s.ends_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}
fn pair(s: &str) -> bool {
    s.split_once('/').is_some_and(|(a, b)| atom(a) && atom(b))
}
fn npm_name(s: &str) -> bool {
    s.len() <= 214
        && s == s.to_ascii_lowercase()
        && (atom(s) || s.strip_prefix('@').is_some_and(pair))
}
impl CustomSpec {
    pub fn parse(raw: &Value) -> Result<Self> {
        let s: Self = serde_json::from_value(raw.clone()).map_err(|e| e.to_string())?;
        let id = &s.id;
        if !atom(id)
            || id.len() > 48
            || id.contains('.')
            || id != &id.to_ascii_lowercase()
            || BUILTINS.contains(&id.as_str())
            || !engine::component(id)
        {
            return Err("更新 ID 无效或与内置项冲突".into());
        }
        let binary = s.url.is_some() || s.repo.is_some();
        if [
            s.package.is_some(),
            s.package_id.is_some(),
            s.url.is_some(),
            s.repo.is_some(),
        ]
        .into_iter()
        .filter(|x| *x)
        .count()
            != 1
            || s.package.as_deref().is_some_and(|p| !npm_name(p))
            || s.package_id
                .as_deref()
                .is_some_and(|p| !atom(p) || !p.contains('.'))
            || s.repo.as_deref().is_some_and(|p| !pair(p))
            || s.repo.is_some() != s.asset_pattern.is_some()
            || s.asset_pattern.as_ref().is_some_and(|p| {
                p.len() > 128
                    || !p.ends_with(".exe")
                    || p.matches('*').count() > 1
                    || !atom(&p.replace('*', "x"))
            })
            || binary != s.installer.is_some()
            || (s.package.is_none() && s.exe_path.is_none())
            || (!binary && (s.publisher.is_some() || s.sha256.is_some()))
            || (s.version.is_some() && s.url.is_none())
        {
            return Err("来源、安装方式或包标识不匹配".into());
        }
        if let Some(p) = &s.exe_path {
            engine::safe_path(Path::new(p))?;
            if !p.to_ascii_lowercase().ends_with(".exe") || engine::shared_host(Path::new(p)) {
                return Err("非法应用路径".into());
            }
        }
        if let Some(url) = &s.url {
            transport::parse(url)?;
        }
        if let Some(v) = &s.version {
            Version::parse(v)?;
        }
        for hash in [&s.sha256, &s.trusted_fingerprint].into_iter().flatten() {
            trust::hex(hash, 32)?;
        }
        if s.publisher.as_ref().is_some_and(|p| {
            p.trim() != p
                || p.is_empty()
                || p.len() > 200
                || p.chars().any(|c| c.is_control() || "*?<>".contains(c))
        }) {
            return Err("发布者无效".into());
        }
        Ok(s)
    }
    pub fn fingerprint(&self) -> Result<String> {
        let mut spec = self.clone();
        spec.trusted_fingerprint = None;
        let bytes = serde_json::to_vec(&spec).map_err(|e| e.to_string())?;
        let mut hash = trust::Hash::new(false)?;
        hash.add(&bytes)?;
        Ok(hash.finish()?.iter().map(|b| format!("{b:02x}")).collect())
    }
}

#[derive(Debug, Clone)]
pub struct Target {
    id: String,
    custom: Option<CustomSpec>,
    trusted: bool,
}
impl Target {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn needs_trust(&self) -> bool {
        !self.trusted
    }
    pub fn detect(&self, cfg: &AppConfig) -> Result<Detection> {
        detect::probe(cfg, self)
    }
    fn package(&self) -> Option<&str> {
        match self.id.as_str() {
            "codex_cli" => Some("@openai/codex"),
            "claude_cli" => Some("@anthropic-ai/claude-code"),
            "gemini_cli" => Some("@google/gemini-cli"),
            _ => self.custom.as_ref()?.package.as_deref(),
        }
    }
}

impl Target {
    pub fn display_name(&self) -> String {
        if self.id() == "agy_cli" {
            return "Antigravity CLI (agy)".into();
        }
        crate::agents::get_target_spec(self.id())
            .map_or(self.id(), |s| s.label)
            .into()
    }
    pub fn is_builtin(&self) -> bool {
        self.custom.is_none()
    }
    pub fn custom_spec(&self) -> Option<&CustomSpec> {
        self.custom.as_ref()
    }
    pub fn source_label(&self) -> &'static str {
        if let Some(spec) = self.custom_spec() {
            return if spec.package.is_some() {
                "npm"
            } else if spec.package_id.is_some() {
                "WinGet"
            } else if spec.repo.is_some() {
                "GitHub"
            } else {
                "HTTPS 直链"
            };
        }
        match self.id() {
            "agy_cli" => "官方 CLI",
            "codex_cli" | "claude_cli" => "npm / 原生",
            "gemini_cli" => "npm",
            "gpt_desktop" => "Store / MSIX",
            _ => "官方安装器",
        }
    }
}

/// Initial UI snapshot: skip CLI execution and online certificate checks.
pub fn probe_catalog(cfg: &AppConfig) -> Vec<(Target, Result<Detection>)> {
    UpdateCatalog::new(cfg)
        .targets
        .into_iter()
        .map(|t| {
            let detected = detect::probe_inner(cfg, &t, false);
            (t, detected)
        })
        .collect()
}

#[derive(Debug)]
pub struct UpdateCatalog {
    pub targets: Vec<Target>,
    pub disabled: Vec<(usize, String)>,
}
impl UpdateCatalog {
    pub fn new(cfg: &AppConfig) -> Self {
        let host_trust = cfg.load_updater_trust_map();
        let mut targets: Vec<_> = BUILTINS
            .iter()
            .map(|id| Target {
                id: id.to_string(),
                custom: None,
                trusted: true,
            })
            .collect();
        let mut disabled = vec![];
        for (i, item) in cfg.custom_updater_items.iter().enumerate() {
            match &item.parsed {
                Err(e) => disabled.push((i, e.clone())),
                Ok(s) if targets.iter().any(|t| t.id == s.id) => {
                    disabled.push((i, "重复 ID".into()))
                }
                Ok(s) => targets.push(Target {
                    id: s.id.clone(),
                    trusted: s.fingerprint().ok().is_some_and(|fp| {
                        host_trust
                            .get(&s.id)
                            .is_some_and(|stored| stored.eq_ignore_ascii_case(&fp))
                    }),
                    custom: Some(s.clone()),
                }),
            }
        }
        Self { targets, disabled }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verification {
    Verified,
    HashMismatch,
    SignatureInvalid,
    PublisherMismatch,
    ProductIdentityMismatch,
    Unverifiable,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub downloaded: u64,
    pub total: Option<u64>,
    pub bytes_per_second: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub process: ProcessIdentity,
    pub owner: ProcessOwner,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Check,
    Download,
    Deploy,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    Missing,
    InstallConflict,
    NeedsTrust,
    Current,
    ChannelManaged,
    Available,
    Downloaded,
    Blocked(Verification),
    Ready,
    AwaitingConfirmation,
    AwaitingForce,
    Occupied,
    Cancelled,
    DeploymentUnknown,
    Updated,
    Failed(String),
}

pub use detect::{CleanupMethod, ConflictDiagnosis, CopyDiagnosis, CopyRole, diagnose_conflict};
pub use engine::{Artifact, cache_root, clear_cache};
pub use source::{Method, Release};

static DEPLOYMENT: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrozenCleanCopy {
    pub exe_path: PathBuf,
    pub install_dir: PathBuf,
    pub version: String,
    pub kind: InstallKind,
    pub scope: InstallScope,
    pub method: CleanupMethod,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanPlan {
    pub remove: Vec<FrozenCleanCopy>,
    pub keep: Vec<LocalInstall>,
}

impl CleanPlan {
    pub fn from_diagnosis(diag: &ConflictDiagnosis, selected_exes: &[PathBuf]) -> Result<Self> {
        let mut remove = Vec::new();
        let mut selected_keys = HashSet::new();
        for raw in selected_exes {
            let key = canonical_lex_norm(raw);
            if !selected_keys.insert(key.clone()) {
                continue;
            }
            let Some(copy_diag) = diag
                .copies
                .iter()
                .find(|c| canonical_lex_norm(&c.install.exe_path) == key)
            else {
                return Err(format!("待清理副本已不存在或路径不匹配：{}", raw.display()));
            };
            if copy_diag.role != CopyRole::RemovableDuplicate {
                return Err(format!(
                    "安全保护：仅允许自动清理已确认的冗余副本，拒绝清理 {}",
                    copy_diag.install.exe_path.display()
                ));
            }
            let Some(method) = copy_diag.cleanup.clone().filter(CleanupMethod::is_automated) else {
                return Err(format!(
                    "该副本不支持自动删除，请手动卸载或打开目录移除：{}",
                    copy_diag.install.exe_path.display()
                ));
            };
            remove.push(FrozenCleanCopy {
                exe_path: copy_diag.install.exe_path.clone(),
                install_dir: copy_diag.install.install_dir.clone(),
                version: copy_diag.install.version.clone(),
                kind: copy_diag.install.kind.clone(),
                scope: copy_diag.install.scope,
                method,
            });
        }
        if remove.is_empty() {
            return Err("未选择需要清理的副本。".into());
        }
        let keep: Vec<LocalInstall> = diag
            .copies
            .iter()
            .filter(|c| !selected_keys.contains(&canonical_lex_norm(&c.install.exe_path)))
            .map(|c| c.install.clone())
            .collect();
        if keep.is_empty() {
            return Err("安全保护：至少必须保留 1 份有效副本，拒绝清理全部副本。".into());
        }
        Ok(Self { remove, keep })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanOutcome {
    pub removed: Vec<PathBuf>,
    pub after: Detection,
}

fn canonical_lex_norm(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('/', r"\");
    let mut collapsed = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch == '\\' {
            if !prev_sep || (collapsed.len() == 1 && raw.starts_with(r"\\")) {
                collapsed.push('\\');
            }
            prev_sep = true;
        } else {
            collapsed.push(ch);
            prev_sep = false;
        }
    }
    collapsed.trim_end_matches('\\').to_ascii_lowercase()
}

fn install_identity_matches(a: &LocalInstall, b: &LocalInstall) -> bool {
    canonical_lex_norm(&a.exe_path) == canonical_lex_norm(&b.exe_path)
        && canonical_lex_norm(&a.install_dir) == canonical_lex_norm(&b.install_dir)
        && a.version == b.version
        && a.kind == b.kind
        && a.scope == b.scope
}

#[allow(clippy::too_many_arguments)]
fn clean_duplicate_copies_with(
    cfg: &AppConfig,
    target_id: &str,
    plan: &CleanPlan,
    cancel: &AtomicBool,
    mut detect_fn: impl FnMut(&Target) -> Result<Detection>,
    diagnose_fn: impl Fn(&AppConfig, &Target, &[LocalInstall]) -> ConflictDiagnosis,
    mut conflicts_fn: impl FnMut(&LocalInstall) -> Result<Vec<Conflict>>,
    mut clean_fn: impl FnMut(&Target, &LocalInstall, &CleanupMethod, &AtomicBool) -> Result<()>,
) -> Result<CleanOutcome> {
    let target = UpdateCatalog::new(cfg)
        .targets
        .into_iter()
        .find(|t| t.id() == target_id)
        .ok_or_else(|| format!("未知或已禁用的目标：{target_id}"))?;
    if target.needs_trust() {
        return Err("自定义条目尚未确认信任，拒绝清理副本。".into());
    }
    if plan.keep.is_empty() {
        return Err("安全保护：至少必须保留 1 份有效副本，拒绝清理全部副本。".into());
    }
    let Detection::Conflict(copies) = detect_fn(&target)? else {
        return Err("当前未检测到多副本冲突，无需清理。".into());
    };
    let distinct_copy_keys: HashSet<String> = copies
        .iter()
        .map(|c| canonical_lex_norm(&c.exe_path))
        .collect();
    if distinct_copy_keys.len() < 2 {
        return Err("当前仅存在单个有效副本，拒绝清理。".into());
    }
    let diag = diagnose_fn(cfg, &target, &copies);
    // Verify every preserved copy confirmed by the user is still present and unchanged.
    for kept in &plan.keep {
        let Some(fresh_kept) = copies
            .iter()
            .find(|c| canonical_lex_norm(&c.exe_path) == canonical_lex_norm(&kept.exe_path))
        else {
            return Err(format!(
                "安全中止：原定保留的副本在确认后已消失（{}），请重新检查。",
                kept.exe_path.display()
            ));
        };
        if !install_identity_matches(fresh_kept, kept) {
            return Err(format!(
                "安全中止：原定保留的副本在确认后发生变更（{}），请重新检查并确认。",
                kept.exe_path.display()
            ));
        }
    }

    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    for frozen in &plan.remove {
        let key = canonical_lex_norm(&frozen.exe_path);
        if !seen.insert(key.clone()) {
            continue;
        }
        let Some(copy_diag) = diag
            .copies
            .iter()
            .find(|c| canonical_lex_norm(&c.install.exe_path) == key)
        else {
            return Err(format!(
                "待清理副本已不存在或路径不匹配：{}",
                frozen.exe_path.display()
            ));
        };
        if copy_diag.role == CopyRole::OfficialCanonical {
            return Err(format!(
                "安全保护：拒绝删除官方标准保留副本 {}",
                copy_diag.install.exe_path.display()
            ));
        }
        if copy_diag.role != CopyRole::RemovableDuplicate {
            return Err(format!(
                "安全保护：副本状态已变为需人工核对，拒绝自动清理 {}",
                copy_diag.install.exe_path.display()
            ));
        }
        let expected_local = LocalInstall {
            exe_path: frozen.exe_path.clone(),
            install_dir: frozen.install_dir.clone(),
            version: frozen.version.clone(),
            kind: frozen.kind.clone(),
            scope: frozen.scope,
        };
        if !install_identity_matches(&copy_diag.install, &expected_local) {
            return Err(format!(
                "安全中止：副本 {} 的版本、路径或安装方式在确认后已变化，请重新检查并确认。",
                frozen.exe_path.display()
            ));
        }
        let method = copy_diag
            .cleanup
            .clone()
            .unwrap_or_else(|| detect::cleanup_method_for(&target, &copy_diag.install));
        if method != frozen.method || !method.is_automated() {
            return Err(format!(
                "安全中止：副本 {} 的清理方式已变化或不支持自动清理，请重新检查。",
                copy_diag.install.exe_path.display()
            ));
        }
        selected.push((copy_diag.install.clone(), method));
    }
    if selected.is_empty() {
        return Err("未选择需要清理的副本。".into());
    }
    if selected.len() >= distinct_copy_keys.len() {
        return Err("安全保护：至少必须保留 1 份有效副本，拒绝清理全部副本。".into());
    }
    for (copy, _) in &selected {
        let running = conflicts_fn(copy)?;
        if !running.is_empty() {
            let pids: Vec<String> = running
                .iter()
                .map(|c| {
                    let owner = match &c.owner {
                        ProcessOwner::Host => "宿主机".to_string(),
                        ProcessOwner::ManagedBox(name) => format!("沙盒 {name}"),
                        ProcessOwner::UnmanagedBox(name) => format!("未托管沙盒 {name}"),
                        ProcessOwner::Unknown => "未知来源".to_string(),
                    };
                    format!("PID {} ({owner})", c.process.pid)
                })
                .collect();
            return Err(format!(
                "待清理副本正在运行中（{}），请先关闭对应程序后再清理：{}",
                pids.join("、"),
                copy.exe_path.display()
            ));
        }
    }
    let mut removed = Vec::with_capacity(selected.len());
    for (copy, method) in &selected {
        if let Err(err) = clean_fn(&target, copy, method, cancel) {
            if removed.is_empty() {
                return Err(err);
            }
            let _ = detect_fn(&target);
            return Err(format!(
                "已清理 {} 份副本，但继续清理 {} 时失败：{err}（请检查刷新后的剩余副本状态）",
                removed.len(),
                copy.exe_path.display()
            ));
        }
        removed.push(copy.exe_path.clone());
    }
    let after = detect_fn(&target)?;
    Ok(CleanOutcome { removed, after })
}

/// Checks whether any detected local installation of `target_id` currently has running processes.
/// Returns `true` conservatively if probing processes fails while a local install exists.
pub fn target_has_running_conflicts(cfg: &AppConfig, target_id: &str) -> bool {
    let Some(target) = UpdateCatalog::new(cfg)
        .targets
        .into_iter()
        .find(|t| t.id() == target_id)
    else {
        return false;
    };
    let copies = match detect::probe_inner(cfg, &target, false) {
        Ok(Detection::Single(l)) => vec![l],
        Ok(Detection::Conflict(list)) => list,
        Ok(Detection::Missing) => return false,
        Err(_) => return false,
    };
    let win = Windows(cfg);
    copies
        .iter()
        .any(|copy| match win.conflicts(copy) {
            Ok(list) => !list.is_empty(),
            Err(_) => true,
        })
}

/// Safely removes/uninstalls verified duplicate non-official copies of `target_id`.
/// Guarantees at least 1 valid copy stays untouched and checks running process locks first.
pub fn clean_duplicate_copies(
    cfg: &AppConfig,
    target_id: &str,
    plan: &CleanPlan,
    cancel: &AtomicBool,
) -> Result<CleanOutcome> {
    if winapi::is_in_sandbox() || winapi::is_admin() || cfg.load_error.is_some() {
        return Err("请在普通权限宿主机中检查配置后再清理冲突副本。".into());
    }
    let _guard = DEPLOYMENT.lock().unwrap_or_else(|e| e.into_inner());
    let win = Windows(cfg);
    clean_duplicate_copies_with(
        cfg,
        target_id,
        plan,
        cancel,
        |t| t.detect(cfg),
        diagnose_conflict,
        |l| win.conflicts(l),
        engine::clean_copy,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirmation {
    Graceful,
    ForceAfterTimeout,
}

pub struct Entry {
    target: Target,
    action: Action,
    detection: Detection,
    status: Status,
    release: Option<Release>,
    artifact: Option<Artifact>,
    conflicts: Vec<Conflict>,
    after: Option<Detection>,
}
impl Entry {
    pub fn id(&self) -> &str {
        self.target.id()
    }
    pub fn action(&self) -> Action {
        self.action
    }
    pub fn target(&self) -> &Target {
        &self.target
    }
    pub fn status(&self) -> &Status {
        &self.status
    }
    pub fn local(&self) -> &Detection {
        &self.detection
    }
    pub fn after(&self) -> Option<&Detection> {
        self.after.as_ref()
    }
    pub fn release(&self) -> Option<&Release> {
        self.release.as_ref()
    }
    pub fn conflicts(&self) -> &[Conflict] {
        &self.conflicts
    }
    pub fn artifact(&self) -> Option<&Artifact> {
        self.artifact.as_ref()
    }
}

trait UpdateOps {
    fn detect(&self, t: &Target) -> Result<Detection>;
    fn resolve(
        &self,
        t: &Target,
        l: Option<&LocalInstall>,
        action: Action,
        cancel: &AtomicBool,
    ) -> Result<Release>;
    fn prepare(
        &self,
        t: &Target,
        l: Option<&LocalInstall>,
        r: &Release,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Artifact>;
    fn conflicts(&self, l: &LocalInstall) -> Result<Vec<Conflict>>;
    fn close(&self, c: &Conflict, force: bool) -> Result<bool>;
    fn close_batch(&self, conflicts: &[Conflict], force: bool) -> Result<Vec<Conflict>> {
        let mut remaining = Vec::new();
        for c in conflicts {
            if !self.close(c, force)? {
                remaining.push(c.clone());
            }
        }
        Ok(remaining)
    }
    fn deploy(
        &self,
        t: &Target,
        l: &LocalInstall,
        r: &Release,
        a: &Artifact,
        cancel: &AtomicBool,
    ) -> Result<Status>;
    fn read_paths(&self) -> Vec<String>;
}
struct Windows<'a>(&'a AppConfig);

fn matches_install(l: &LocalInstall, path: &Path) -> bool {
    if engine::shared_host(path) {
        return false;
    }
    let path = path.to_string_lossy().to_ascii_lowercase();
    let dir = l.install_dir.to_string_lossy().to_ascii_lowercase();
    path.eq_ignore_ascii_case(&l.exe_path.to_string_lossy())
        || matches!(
            l.kind,
            InstallKind::NpmGlobal { .. } | InstallKind::Msix { .. }
        ) && Path::new(&path).starts_with(dir)
}

fn node_matches(l: &LocalInstall, script: &Path) -> bool {
    matches!(l.kind, InstallKind::NpmGlobal { .. })
        && canonical_lex_norm(script) == canonical_lex_norm(&l.exe_path)
}

impl UpdateOps for Windows<'_> {
    fn detect(&self, t: &Target) -> Result<Detection> {
        t.detect(self.0)
    }
    fn resolve(
        &self,
        t: &Target,
        l: Option<&LocalInstall>,
        action: Action,
        cancel: &AtomicBool,
    ) -> Result<Release> {
        let mut release = source::resolve(t, l, action, cancel)?;
        if let Some(l) = l
            && matches!(release.method, Method::Store | Method::Winget(_))
        {
            release.version = engine::available_upgrade(&release.method, &l.version, cancel)?;
        }
        Ok(release)
    }
    fn prepare(
        &self,
        t: &Target,
        l: Option<&LocalInstall>,
        r: &Release,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Artifact> {
        engine::prepare(t, l, r, cancel, progress)
    }
    fn conflicts(&self, l: &LocalInstall) -> Result<Vec<Conflict>> {
        let snap = winapi::process_snapshot()?;
        let npm = matches!(l.kind, InstallKind::NpmGlobal { .. });
        if snap.inaccessible.iter().any(|s| {
            npm && s.eq_ignore_ascii_case("node.exe")
                || l.exe_path
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case(s))
        }) {
            return Err("无法核实同名进程身份".into());
        }
        let mut processes = Vec::new();
        for p in snap.processes {
            let matched = if npm
                && p.image_path
                    .file_name()
                    .is_some_and(|s| s.eq_ignore_ascii_case("node.exe"))
            {
                let script = winapi::node_entry_script(&p).ok_or("无法核实 Node 入口脚本")?;
                node_matches(l, &script)
            } else {
                matches_install(l, &p.image_path)
            };
            if matched {
                processes.push(p)
            }
        }
        if processes.is_empty() {
            return Ok(vec![]);
        }
        let pids: Vec<_> = processes.iter().map(|p| p.pid).collect();
        let owners = sandboxie::process_owners(self.0, &pids)?;
        Ok(processes
            .into_iter()
            .zip(owners)
            .map(|(process, owner)| Conflict { process, owner })
            .collect())
    }
    fn close(&self, c: &Conflict, force: bool) -> Result<bool> {
        winapi::close_update_process(&c.process, force)
    }
    fn close_batch(&self, conflicts: &[Conflict], force: bool) -> Result<Vec<Conflict>> {
        let ids: Vec<ProcessIdentity> = conflicts.iter().map(|c| c.process.clone()).collect();
        let remaining_indices = winapi::close_update_processes_batch(&ids, force)?;
        Ok(remaining_indices
            .into_iter()
            .filter_map(|i| conflicts.get(i).cloned())
            .collect())
    }
    fn deploy(
        &self,
        t: &Target,
        l: &LocalInstall,
        r: &Release,
        a: &Artifact,
        cancel: &AtomicBool,
    ) -> Result<Status> {
        engine::deploy(t, l, r, a, cancel)
    }
    fn read_paths(&self) -> Vec<String> {
        sandboxie::required_read_paths(self.0)
    }
}

fn conflict_status(conflicts: &[Conflict]) -> Status {
    if conflicts.iter().any(|c| {
        matches!(
            c.owner,
            ProcessOwner::Unknown | ProcessOwner::UnmanagedBox(_)
        )
    }) {
        Status::Occupied
    } else if conflicts.is_empty() {
        Status::Ready
    } else {
        Status::AwaitingConfirmation
    }
}
fn stage(
    e: &mut Entry,
    ops: &impl UpdateOps,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&str, Progress),
) -> Result<Status> {
    transport::check(cancel)?;
    if e.target.needs_trust() {
        return Ok(Status::NeedsTrust);
    }
    e.detection = ops.detect(&e.target)?;
    let l = match &e.detection {
        Detection::Missing if e.target.is_builtin() && e.action != Action::Deploy => None,
        Detection::Missing => return Ok(Status::Missing),
        Detection::Conflict(_) => return Ok(Status::InstallConflict),
        Detection::Single(l) => Some(l),
    };
    let r = ops.resolve(&e.target, l, e.action, cancel)?;
    e.release = Some(r);
    let r = e.release.as_ref().unwrap();
    if !r.url.is_empty() {
        transport::allowed(&r.url, &r.hosts(&e.target)?)?;
    }
    if e.action != Action::Download && !r.identity(&e.target, l, &r.url) {
        return Ok(Status::Blocked(Verification::ProductIdentityMismatch));
    }
    if let Some(v) = &r.version {
        let remote = Version::parse(v)?;
        if let Some(l) = l
            && e.action != Action::Download
            && remote <= Version::parse(&l.version)?
        {
            return Ok(Status::Current);
        }
    }
    if e.action == Action::Check {
        return Ok(if l.is_none() {
            Status::Missing
        } else if r.version.is_some() {
            Status::Available
        } else {
            Status::ChannelManaged
        });
    }
    if e.action == Action::Deploy {
        if r.version.is_none() || !l.is_some_and(|l| engine::permitted(&e.target, l, r)) {
            return Ok(Status::Blocked(Verification::Unverifiable));
        }
    }
    let a = ops.prepare(&e.target, l, r, cancel, &mut |p| progress(e.target.id(), p))?;
    let verification = a.verification;
    if matches!(
        verification,
        Verification::HashMismatch | Verification::ProductIdentityMismatch
    ) {
        return Ok(Status::Blocked(verification));
    }
    e.artifact = Some(a);
    transport::check(cancel)?;
    if e.action == Action::Download {
        return Ok(match verification {
            Verification::Verified | Verification::Unverifiable => Status::Downloaded,
            _ => Status::Blocked(verification),
        });
    }
    if verification != Verification::Verified {
        return Ok(Status::Blocked(verification));
    }
    Ok(Status::Ready)
}

pub struct Batch {
    cfg: AppConfig,
    entries: Vec<Entry>,
    before: Vec<String>,
    pub sync_required: bool,
    history: Vec<String>,
}
impl Batch {
    /// Freeze selection and settings together. Run prepare, confirm and deploy on the UI worker.
    pub fn freeze(cfg: &AppConfig, selection: &[(&str, Action)]) -> Result<Self> {
        let mut catalog = UpdateCatalog::new(cfg);
        let mut entries = vec![];
        for &(id, action) in selection {
            let i = catalog
                .targets
                .iter()
                .position(|t| t.id() == id)
                .ok_or_else(|| {
                    format!(
                        "未知、禁用或重复目标 {id}，已禁用 {} 项",
                        catalog.disabled.len()
                    )
                })?;
            entries.push(Entry {
                target: catalog.targets.remove(i),
                action,
                detection: Detection::Missing,
                status: Status::Pending,
                release: None,
                artifact: None,
                conflicts: vec![],
                after: None,
            });
        }
        Ok(Self {
            cfg: cfg.clone(),
            entries,
            before: vec![],
            sync_required: false,
            history: vec![],
        })
    }
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    /// Return the completed batch to the UI without sharing any native handles.
    #[expect(dead_code, reason = "UI worker calls prepare directly under its own panic guard")]
    pub fn prepare_background(
        mut self,
        cancel: std::sync::Arc<AtomicBool>,
        mut progress: impl FnMut(&str, Progress) + Send + 'static,
    ) -> std::thread::JoinHandle<Result<Self>> {
        std::thread::spawn(move || {
            self.prepare(&cancel, &mut progress)?;
            Ok(self)
        })
    }
    pub fn prepare(
        &mut self,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(&str, Progress),
    ) -> Result<()> {
        if winapi::is_in_sandbox() || winapi::is_admin() || self.cfg.load_error.is_some() {
            return Err("请在普通权限宿主机中检查配置后更新".into());
        }
        let cfg = self.cfg.clone();
        self.prepare_with(&Windows(&cfg), cancel, progress);
        Ok(())
    }
    fn prepare_with(
        &mut self,
        ops: &impl UpdateOps,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(&str, Progress),
    ) {
        if self.entries.iter().any(|e| e.status != Status::Pending) {
            return;
        }
        self.before = ops.read_paths();
        for e in &mut self.entries {
            e.status = stage(e, ops, cancel, progress).unwrap_or_else(|err| {
                if cancel.load(Ordering::Relaxed) {
                    Status::Cancelled
                } else {
                    Status::Failed(err)
                }
            });
        }
        for e in &mut self.entries {
            if e.status == Status::Ready {
                if cancel.load(Ordering::Relaxed) {
                    e.status = Status::Cancelled;
                    continue;
                }
                if let Detection::Single(l) = &e.detection {
                    e.status = match ops.conflicts(l) {
                        Ok(list) => {
                            e.conflicts = list;
                            conflict_status(&e.conflicts)
                        }
                        Err(err) => Status::Failed(err),
                    }
                }
            }
        }
    }

    pub fn confirm(&mut self, id: &str, confirmation: Confirmation) -> Result<()> {
        let cfg = self.cfg.clone();
        self.confirm_with(&Windows(&cfg), id, confirmation)
    }
    fn confirm_with(
        &mut self,
        ops: &impl UpdateOps,
        id: &str,
        confirmation: Confirmation,
    ) -> Result<()> {
        let e = self
            .entries
            .iter_mut()
            .find(|e| e.id() == id)
            .ok_or("无此目标")?;
        let required = match e.status {
            Status::AwaitingConfirmation => Confirmation::Graceful,
            Status::AwaitingForce => Confirmation::ForceAfterTimeout,
            _ => return Err("没有待确认的进程".into()),
        };
        if confirmation != required {
            return Err("确认阶段不匹配".into());
        }
        let force = confirmation == Confirmation::ForceAfterTimeout;
        let Detection::Single(l) = &e.detection else {
            return Err("缺少安装身份".into());
        };
        if ops.detect(&e.target)? != e.detection {
            e.status = Status::InstallConflict;
            return Err("安装身份已变更".into());
        }
        let current = ops.conflicts(l)?;
        if current.iter().any(|c| !e.conflicts.contains(c)) {
            e.status = Status::Occupied;
            return Err("占用进程或归属已改变".into());
        }
        let remaining = ops.close_batch(&current, force)?;
        e.conflicts = remaining;
        e.status = if e.conflicts.is_empty() {
            Status::Ready
        } else if force {
            Status::Occupied
        } else {
            Status::AwaitingForce
        };
        Ok(())
    }
    pub fn deploy(&mut self, cancel: &AtomicBool) {
        // Even distinct UI batches and conflict cleanups cannot run npm/installer work concurrently.
        let _guard = DEPLOYMENT.lock().unwrap_or_else(|e| e.into_inner());
        let cfg = self.cfg.clone();
        self.deploy_with(&Windows(&cfg), cancel)
    }
    fn deploy_with(&mut self, ops: &impl UpdateOps, cancel: &AtomicBool) {
        if self
            .entries
            .iter()
            .any(|e| matches!(e.status, Status::DeploymentUnknown | Status::Pending))
        {
            return;
        }
        for e in &mut self.entries {
            if e.status != Status::Ready {
                continue;
            }
            if cancel.load(Ordering::Relaxed) {
                e.status = Status::Cancelled;
                continue;
            }
            e.status = install(e, ops, cancel).unwrap_or_else(|err| {
                if cancel.load(Ordering::Relaxed) {
                    Status::Cancelled
                } else {
                    Status::Failed(err)
                }
            });
            if e.status == Status::DeploymentUnknown {
                break;
            }
        }
        let after = ops.read_paths();
        self.history = self
            .before
            .iter()
            .filter(|p| !after.iter().any(|n| n.eq_ignore_ascii_case(p)))
            .cloned()
            .collect();
        self.sync_required = !self.history.is_empty()
            || after
                .iter()
                .any(|p| !self.before.iter().any(|n| n.eq_ignore_ascii_case(p)));
    }
    /// Merge only the stale rule keys. The UI saves its current config under its epoch guard.
    pub fn apply_history(&self, cfg: &mut AppConfig) {
        for path in &self.history {
            if !cfg
                .managed_install_dir_history
                .iter()
                .any(|p| p.eq_ignore_ascii_case(path))
            {
                cfg.managed_install_dir_history.push(path.clone())
            }
        }
    }
}
fn install(e: &mut Entry, ops: &impl UpdateOps, cancel: &AtomicBool) -> Result<Status> {
    let Detection::Single(l) = &e.detection else {
        return Err("缺少安装身份".into());
    };
    let r = e.release.as_ref().ok_or("缺少发布信息")?;
    let a = e.artifact.as_ref().ok_or("缺少校验证据")?;
    if a.verification != Verification::Verified {
        return Ok(Status::Blocked(a.verification));
    }
    if !engine::permitted(&e.target, l, r) {
        return Ok(Status::Blocked(Verification::Unverifiable));
    }
    if ops.detect(&e.target)? != e.detection {
        return Ok(Status::InstallConflict);
    }
    e.conflicts = ops.conflicts(l)?;
    if !e.conflicts.is_empty() {
        return Ok(Status::Occupied);
    }
    let status = ops.deploy(&e.target, l, r, a, cancel)?;
    if status != Status::Updated {
        return Ok(status);
    }
    let after = ops.detect(&e.target)?;
    e.after = Some(after.clone());
    let Detection::Single(new) = after else {
        return Err("更新后无法唯一定位安装".into());
    };
    let v = Version::parse(&new.version)?;
    if v <= Version::parse(&l.version)?
        || r.version
            .as_ref()
            .is_some_and(|want| Version::parse(want).is_ok_and(|w| v < w))
        || new.kind != l.kind
        || new.scope != l.scope
    {
        return Err("更新后版本或安装身份不符".into());
    }
    Ok(Status::Updated)
}

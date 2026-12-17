use super::*;
use serde_json::json;
use std::cell::{Cell, RefCell};

fn local(id: &str) -> LocalInstall {
    let dir = PathBuf::from(format!(r"D:\Apps\{id}"));
    LocalInstall {
        exe_path: dir.join(format!("{id}.exe")),
        install_dir: dir,
        version: "2.9.0".into(),
        kind: InstallKind::Native,
        scope: InstallScope::User,
    }
}
fn target(id: &str) -> Target {
    Target {
        id: id.into(),
        custom: None,
        trusted: true,
    }
}
fn release() -> Release {
    Release {
        version: Some("2.10.0".into()),
        url: "https://downloads.cursor.com/setup.exe".into(),
        digest: Some(vec![0; 32]),
        publisher: Some("Vendor".into()),
        method: Method::Setup(Installer::Inno),
        notes: String::new(),
    }
}
fn conflict(owner: ProcessOwner) -> Conflict {
    Conflict {
        process: ProcessIdentity {
            pid: 8,
            creation_time: 1,
            image_path: local("cursor").exe_path,
        },
        owner,
    }
}

#[test]
fn independent_nine_item_catalog() {
    let c = UpdateCatalog::new(&AppConfig::default());
    assert_eq!(
        c.targets.iter().map(Target::id).collect::<Vec<_>>(),
        BUILTINS
    );
    assert_eq!(
        crate::agents::BUILTIN_PRESETS
            .iter()
            .map(|p| p.targets.len())
            .sum::<usize>(),
        8
    );
    assert!(crate::agents::get_target_spec("agy_cli").is_none());
}
#[test]
fn editor_validates_specs_and_catalog_exposes_product_labels() {
    use crate::config::CustomUpdaterItem;
    let mut cfg = AppConfig::default();
    let mut spec = CustomSpec::parse(&json!({"id":"sample","package":"@test/tool"})).unwrap();
    let item = CustomUpdaterItem::from_spec(spec.clone()).unwrap();
    assert_eq!(item.raw()["package"], "@test/tool");
    spec.id = "cursor".into();
    assert!(CustomUpdaterItem::from_spec(spec).is_err());
    cfg.custom_updater_items.push(item);
    let catalog = UpdateCatalog::new(&cfg);
    for target in &catalog.targets[..9] {
        assert!(target.is_builtin());
        assert!(target.custom_spec().is_none());
        assert_ne!(target.display_name(), target.id());
        assert!(!target.source_label().is_empty());
    }
    let custom = &catalog.targets[9];
    assert_eq!(custom.display_name(), "sample");
    assert_eq!(custom.source_label(), "npm");
    assert!(!custom.is_builtin());
    assert_eq!(custom.custom_spec().unwrap().id, custom.id());
    assert!(custom.needs_trust());
}
#[test]
fn numeric_versions_and_prereleases() {
    let v = |s| Version::parse(s).unwrap();
    assert!(v("2.10.0") > v("2.9.0"));
    assert!(v("2.10.0.11") > v("2.10.0.2"));
    assert_eq!(v("v1.2.0+abc"), v("1.2.0.0"));
    assert!(v("1.0.0-rc.10") > v("1.0.0-rc.2"));
    assert!(v("1.0.0-rc.10") < v("1.0.0"));
    for bad in [
        "",
        "x",
        "1..2",
        "1.2.3.4.5",
        "-1",
        "2.3-",
        "1.0+",
        "1/2",
        "4294967296",
    ] {
        assert!(Version::parse(bad).is_err(), "{bad}")
    }
}
#[test]
fn custom_item_validation() {
    let ok = json!({"id":"my_editor","repo":"vendor/tool","assetPattern":"setup-*.exe","exePath":r"D:\Apps\Tool\Tool.exe","installer":"inno","publisher":"Vendor","sha256":"ab".repeat(32)});
    assert!(CustomSpec::parse(&ok).is_ok());
    for (k, v) in [
        ("id", "cursor"),
        ("id", "nul"),
        ("id", "../foo"),
        ("repo", "a/b/c"),
        ("repo", "a/.."),
        ("assetPattern", "*/*.exe"),
        ("assetPattern", "**.exe"),
        ("exePath", r"C:\WindowsApps\foo.exe"),
        ("exePath", r"C:\App\cmd.exe"),
        ("installer", "shell"),
        ("sha256", "123"),
        ("publisher", "*"),
        ("publisher", "bad\n"),
        ("url", "https://example.org/tool.exe"),
    ] {
        let mut bad = ok.clone();
        bad[k] = json!(v);
        assert!(CustomSpec::parse(&bad).is_err(), "{k}={v}");
    }
    for name in [
        "--global",
        "pkg@latest",
        "../foo",
        "@a/b/c",
        "https://test.com/a",
        "A;cmd",
    ] {
        assert!(CustomSpec::parse(&json!({"id":"x","package":name})).is_err());
    }
    for name in ["--source", "vendor.*", "test.pkg -e", "../tool"] {
        assert!(
            CustomSpec::parse(&json!({"id":"x","packageId":name,"exePath":r"D:\Apps\Tool.exe"}))
                .is_err()
        );
    }
}
#[test]
fn windows_paths_and_install_arguments() {
    for bad in [
        r"\\?\C:\app",
        r"\\.\C:\app",
        r"\\server\share",
        r"C:app",
        r"C:\app\..\x",
        r"C:\app\.\x",
        r"C:\app:ads",
        r"C:\app\con.txt",
        r"C:\x\COM1",
        r"C:\x\foo.",
        r"C:\x\foo ",
        r"C:\x\WindowsApps\tool.exe",
        "C:\\a\nb",
        "C:\\foo\\bar\" /S",
    ] {
        assert!(engine::safe_path(Path::new(bad)).is_err(), "{bad}");
    }
    let dir = Path::new(r"D:\Program Files\My App");
    let (args, last) = engine::setup_args(Installer::Nsis, dir).unwrap();
    assert_eq!(args, ["/S"]);
    assert_eq!(last, r"/D=D:\Program Files\My App");
    let (args, last) = engine::setup_args(Installer::Inno, dir).unwrap();
    assert_eq!(
        args,
        [
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/NOCLOSEAPPLICATIONS",
            "/MERGETASKS=!runcode"
        ]
    );
    assert_eq!(last, r#"/DIR="D:\Program Files\My App""#);
    for p in [
        r"C:\Windows\Temp",
        r"C:\Program Files",
        r"C:\app\test & echo",
    ] {
        assert!(engine::setup_args(Installer::Nsis, Path::new(p)).is_err())
    }
}
#[test]
fn bcrypt_streaming_known_vectors() {
    for (large, digest) in [
        (
            false,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            true,
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        ),
    ] {
        let mut h = trust::Hash::new(large).unwrap();
        h.add(b"a").unwrap();
        h.add(b"bc").unwrap();
        assert_eq!(
            h.finish().unwrap(),
            trust::hex(digest, digest.len() / 2).unwrap()
        )
    }
}
#[test]
fn hash_signature_subject_and_identity_are_independent_gates() {
    use Verification::*;
    let h = [1; 32];
    let verdict = |digest: &[u8], p, s, same| trust::verdict(Some(&h), digest, p, s, same, false);
    assert_eq!(verdict(&h, Some("Vendor"), Some("vendor"), true), Verified);
    assert_eq!(
        verdict(&[0; 32], Some("Vendor"), Some("Vendor"), true),
        HashMismatch
    );
    assert_eq!(verdict(&h, Some("Vendor"), None, true), SignatureInvalid);
    assert_eq!(
        verdict(&h, Some("Vendor"), Some("Vendor Inc"), true),
        PublisherMismatch
    );
    assert_eq!(verdict(&h, None, None, true), Unverifiable);
    assert_eq!(verdict(&h, None, None, false), ProductIdentityMismatch);
    assert_eq!(
        trust::verdict(Some(&[4; 64]), &[4; 64], None, None, true, true),
        Verified
    );
    assert_eq!(
        trust::verdict(Some(&[4; 64]), &[5; 64], None, None, true, true),
        HashMismatch
    );
}
#[test]
fn windsurf_rename_blocks_even_after_redirect() {
    let mut r = release();
    r.url = "https://windsurf-stable.codeiumdata.com/WindsurfUserSetup-x64-3.exe".into();
    let t = target("windsurf");
    let l = local("windsurf");
    assert!(r.identity(&t, Some(&l), &r.url));
    let changed = "https://windsurf-stable.codeiumdata.com/DevinUserSetup-x64-3.exe";
    assert!(!r.identity(&t, Some(&l), changed));
    r.url = changed.into();
    assert!(!r.identity(&t, Some(&l), &r.url))
}
#[test]
fn store_upgrade_and_msix_are_separate() {
    let mut l = local("gpt_desktop");
    l.kind = InstallKind::Msix {
        package_family: detect::DESKTOP.into(),
    };
    let t = target("gpt_desktop");
    let c = AtomicBool::new(false);
    let msix = source::resolve(&t, Some(&l), Action::Download, &c).unwrap();
    assert_eq!(msix.method, Method::Msix);
    assert!(msix.url.ends_with(".msix"));
    assert!(!engine::permitted(&t, &l, &msix));
    let r = source::resolve(&t, Some(&l), Action::Deploy, &c).unwrap();
    assert_eq!(r.method, Method::Store);
    assert!(r.url.is_empty());
    assert_eq!(
        engine::winget_args(&r.method).unwrap(),
        [
            "upgrade",
            "--id",
            "9PLM9XGG6VKS",
            "--exact",
            "--source",
            "msstore",
            "--disable-interactivity"
        ]
    );
}
#[test]
fn missing_targets_use_user_download_identity() {
    let c = AtomicBool::new(false);
    for action in [Action::Check, Action::Download] {
        let msix = source::resolve(&target("gpt_desktop"), None, action, &c).unwrap();
        assert_eq!(msix.method, Method::Msix);
        assert!(msix.url.ends_with(".msix"));
    }
    let t = target("windsurf");
    let mut r = release();
    r.url = "https://windsurf-stable.codeiumdata.com/WindsurfUserSetup-x64-3.exe".into();
    assert!(r.identity(&t, None, &r.url));
    assert!(!r.identity(&t, None, &r.url.replace("UserSetup", "Setup")));
}
#[test]
fn machine_scope_requires_builtin_publisher_and_checks_optional_hash() {
    let mut l = local("cursor");
    l.scope = InstallScope::Machine;
    let mut r = release();
    let mut t = target("cursor");
    assert!(engine::permitted(&t, &l, &r));
    r.digest = None;
    r.publisher = Some("Anysphere, Inc.".into());
    assert!(engine::permitted(&t, &l, &r));
    let check =
        |subject| trust::verdict(None, &[0; 32], r.publisher.as_deref(), subject, true, false);
    assert_eq!(check(Some("Anysphere, Inc.")), Verification::Verified);
    assert_eq!(check(None), Verification::SignatureInvalid);
    assert_eq!(check(Some("Other")), Verification::PublisherMismatch);
    r = release();
    r.publisher = None;
    assert!(!engine::permitted(&t, &l, &r));
    t.custom = Some(CustomSpec::parse(&json!({"id":"test","package":"pkg"})).unwrap());
    assert!(!engine::permitted(&t, &l, &release()));
}
#[test]
fn no_shared_host_or_basename_match() {
    let l = local("cursor");
    assert!(matches_install(&l, Path::new(r"d:\apps\cursor\Cursor.EXE")));
    for p in [
        r"C:\other\cursor.exe",
        r"D:\Apps\cursor\node.exe",
        r"D:\Apps\cursor\cmd.exe",
        r"D:\Apps\cursor\powershell.exe",
    ] {
        assert!(!matches_install(&l, Path::new(p)))
    }
}

#[derive(Default)]
struct Fake {
    installed: RefCell<Vec<String>>,
    conflicts: RefCell<Vec<Conflict>>,
    closes: RefCell<Vec<bool>>,
    fail: Option<String>,
    verification: Option<Verification>,
    result: Option<Status>,
    local_version: Option<String>,
    changed: Cell<bool>,
    stale: bool,
    missing: bool,
}
impl UpdateOps for Fake {
    fn detect(&self, t: &Target) -> Result<Detection> {
        if self.missing {
            return Ok(Detection::Missing);
        }
        let mut l = local(t.id());
        if self.changed.get() {
            return Ok(Detection::Conflict(vec![l.clone(), local("other")]));
        }
        if self.installed.borrow().contains(&t.id) && !self.stale {
            l.version = "2.10.0".into();
            l.install_dir = r"D:\Apps\New".into();
            l.exe_path = l.install_dir.join(format!("{}.exe", t.id()));
        } else if let Some(v) = &self.local_version {
            l.version = v.clone()
        }
        Ok(Detection::Single(l))
    }
    fn resolve(
        &self,
        t: &Target,
        l: Option<&LocalInstall>,
        _: Action,
        _: &AtomicBool,
    ) -> Result<Release> {
        assert_eq!(l.is_none(), self.missing);
        if self.fail.as_ref() == Some(&t.id) {
            return Err("metadata".into());
        }
        let mut r = release();
        if t.id().starts_with("ag_") {
            r.url = "https://dl.google.com/setup.exe".into()
        }
        Ok(r)
    }
    fn prepare(
        &self,
        _: &Target,
        _: Option<&LocalInstall>,
        _: &Release,
        _: &AtomicBool,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Artifact> {
        progress(Progress {
            downloaded: 5,
            total: Some(5),
            bytes_per_second: 5,
        });
        Ok(Artifact {
            path: "cache".into(),
            verification: self.verification.unwrap_or(Verification::Verified),
            subject: None,
            final_url: String::new(),
            digest: vec![],
            identity: (0, 0, 0),
        })
    }
    fn conflicts(&self, _: &LocalInstall) -> Result<Vec<Conflict>> {
        Ok(self.conflicts.borrow().clone())
    }
    fn close(&self, _: &Conflict, force: bool) -> Result<bool> {
        self.closes.borrow_mut().push(force);
        if force {
            self.conflicts.borrow_mut().clear()
        }
        Ok(force)
    }
    fn deploy(
        &self,
        t: &Target,
        _: &LocalInstall,
        _: &Release,
        _: &Artifact,
        _: &AtomicBool,
    ) -> Result<Status> {
        self.installed.borrow_mut().push(t.id.clone());
        Ok(self.result.clone().unwrap_or(Status::Updated))
    }
    fn read_paths(&self) -> Vec<String> {
        vec![if self.installed.borrow().is_empty() {
            r"D:\Apps\Old".into()
        } else {
            r"D:\Apps\New".into()
        }]
    }
}
fn batch(f: &Fake) -> Batch {
    let mut batch = Batch::freeze(&AppConfig::default(), &[("cursor", Action::Deploy)]).unwrap();
    batch.prepare_with(f, &AtomicBool::new(false), &mut |_, _| {});
    batch
}
#[test]
fn missing_builtins_can_check_and_download_but_never_deploy() {
    let tmp = winapi::unique_temp_path(&std::env::temp_dir().join("agentbox-missing-builtins"));
    std::fs::create_dir_all(&tmp).unwrap();
    let cfg: AppConfig = serde_json::from_value(json!({
        "userHome": tmp.to_string_lossy(),
        "customUpdaterItems":[{"id":"sample","package":"test"}]
    }))
    .unwrap();
    cfg.confirm_custom_updater_trust_with_guard(false, 0)
        .unwrap();
    let mut b = Batch::freeze(
        &cfg,
        &[
            ("cursor", Action::Check),
            ("ag_ide", Action::Download),
            ("ag_agent", Action::Deploy),
            ("sample", Action::Download),
        ],
    )
    .unwrap();
    let f = Fake {
        missing: true,
        ..Default::default()
    };
    let c = AtomicBool::new(false);
    let mut downloads = vec![];
    b.prepare_with(&f, &c, &mut |id, _| downloads.push(id.to_owned()));
    b.deploy_with(&f, &c);
    assert!(f.installed.borrow().is_empty());
    assert_eq!(downloads, ["ag_ide"]);
    let entries = b.entries();
    assert!(entries.iter().all(|e| e.local() == &Detection::Missing));
    let check = &entries[0];
    assert_eq!(check.target().id(), "cursor");
    assert_eq!(check.action(), Action::Check);
    assert_eq!(check.status(), &Status::Missing);
    assert_eq!(check.release().unwrap().version.as_deref(), Some("2.10.0"));
    assert!(check.artifact().is_none());
    assert_eq!(entries[1].status(), &Status::Downloaded);
    assert!(entries[1].artifact().is_some());
    for e in &entries[2..] {
        assert_eq!(e.status(), &Status::Missing);
        assert!(e.release().is_none() && e.artifact().is_none());
    }
    let _ = std::fs::remove_dir_all(&tmp);
}
#[test]
fn partial_failure_serial_install_and_rule_history() {
    let f = Fake {
        fail: Some("ag_agent".into()),
        ..Default::default()
    };
    let mut cfg = AppConfig::default();
    let mut b = Batch::freeze(
        &cfg,
        &[
            ("cursor", Action::Deploy),
            ("ag_agent", Action::Deploy),
            ("ag_ide", Action::Deploy),
        ],
    )
    .unwrap();
    let mut events = vec![];
    let c = AtomicBool::new(false);
    b.prepare_with(&f, &c, &mut |id, p| {
        events.push((id.to_owned(), p.downloaded))
    });
    assert_eq!(events.len(), 2);
    assert!(matches!(b.entries()[1].status(), Status::Failed(_)));
    b.deploy_with(&f, &c);
    assert_eq!(*f.installed.borrow(), ["cursor", "ag_ide"]);
    assert_eq!(b.entries()[0].status(), &Status::Updated);
    assert!(b.entries()[0].after().is_some());
    assert!(b.sync_required);
    b.apply_history(&mut cfg);
    b.apply_history(&mut cfg);
    assert_eq!(cfg.managed_install_dir_history, [r"D:\Apps\Old"]);
}
#[test]
fn unverified_items_never_reach_install() {
    use Verification::*;
    for verification in [
        HashMismatch,
        SignatureInvalid,
        PublisherMismatch,
        ProductIdentityMismatch,
        Unverifiable,
    ] {
        let f = Fake {
            verification: Some(verification),
            ..Default::default()
        };
        let mut b = batch(&f);
        b.deploy_with(&f, &AtomicBool::new(false));
        assert_eq!(b.entries[0].status, Status::Blocked(verification));
        assert!(f.installed.borrow().is_empty())
    }
}
#[test]
fn rollback_equal_version_and_unknown_local_block() {
    for version in ["2.11.0", "2.10.0", "bad"] {
        let f = Fake {
            local_version: Some(version.into()),
            ..Default::default()
        };
        let mut b = batch(&f);
        b.deploy_with(&f, &AtomicBool::new(false));
        assert!(f.installed.borrow().is_empty());
        assert!(b.entries[0].artifact().is_none());
    }
}
#[test]
fn close_timeout_requires_second_confirmation() {
    let f = Fake::default();
    f.conflicts
        .borrow_mut()
        .push(conflict(ProcessOwner::ManagedBox("one".into())));
    let mut b = batch(&f);
    assert_eq!(b.entries[0].status, Status::AwaitingConfirmation);
    assert!(
        b.confirm_with(&f, "cursor", Confirmation::ForceAfterTimeout)
            .is_err()
    );
    b.confirm_with(&f, "cursor", Confirmation::Graceful)
        .unwrap();
    assert_eq!(b.entries[0].status, Status::AwaitingForce);
    b.deploy_with(&f, &AtomicBool::new(false));
    assert!(f.installed.borrow().is_empty());
    b.confirm_with(&f, "cursor", Confirmation::ForceAfterTimeout)
        .unwrap();
    assert_eq!(*f.closes.borrow(), [false, true]);
    assert_eq!(b.entries[0].status, Status::Ready);
}
#[test]
fn unknown_unmanaged_and_reused_pids_are_never_closed() {
    for owner in [
        ProcessOwner::Unknown,
        ProcessOwner::UnmanagedBox("other".into()),
        ProcessOwner::Host,
    ] {
        let f = Fake::default();
        f.conflicts.borrow_mut().push(conflict(owner));
        let mut b = batch(&f);
        f.conflicts.borrow_mut()[0].process.creation_time += 1;
        assert!(
            b.confirm_with(&f, "cursor", Confirmation::Graceful)
                .is_err()
        );
        assert!(f.closes.borrow().is_empty());
    }
}
#[test]
fn fresh_conflicts_and_install_changes_stop_deploy() {
    for changed in [false, true] {
        let f = Fake::default();
        let mut b = batch(&f);
        if changed {
            f.changed.set(true)
        } else {
            f.conflicts.borrow_mut().push(conflict(ProcessOwner::Host))
        }
        b.deploy_with(&f, &AtomicBool::new(false));
        assert!(f.installed.borrow().is_empty())
    }
}
#[test]
fn cancellation_and_timeout_are_distinct() {
    let f = Fake::default();
    let mut b = batch(&f);
    b.deploy_with(&f, &AtomicBool::new(true));
    assert_eq!(b.entries[0].status, Status::Cancelled);
    assert!(f.installed.borrow().is_empty());
    let f = Fake {
        result: Some(Status::DeploymentUnknown),
        ..Default::default()
    };
    let mut b = Batch::freeze(
        &AppConfig::default(),
        &[("cursor", Action::Deploy), ("ag_agent", Action::Deploy)],
    )
    .unwrap();
    let c = AtomicBool::new(false);
    b.prepare_with(&f, &c, &mut |_, _| {});
    b.deploy_with(&f, &c);
    assert_eq!(b.entries[0].status, Status::DeploymentUnknown);
    b.deploy_with(&f, &c);
    assert_eq!(*f.installed.borrow(), ["cursor"]);
}
#[test]
fn success_exit_requires_post_install_version_change() {
    let f = Fake {
        stale: true,
        ..Default::default()
    };
    let mut b = batch(&f);
    b.deploy_with(&f, &AtomicBool::new(false));
    assert!(matches!(b.entries[0].status, Status::Failed(_)));
}

#[test]
fn node_requires_exact_package_script() {
    let mut l = local("codex_cli");
    l.kind = InstallKind::NpmGlobal {
        prefix: r"E:\Env\nodejs".into(),
        package: "@openai/codex".into(),
    };
    l.exe_path = r"E:\Env\nodejs\node_modules\@openai\codex\bin\codex.js".into();
    assert!(node_matches(
        &l,
        Path::new("e:/Env/nodejs/node_modules/@openai/codex/bin/codex.js")
    ));
    assert!(node_matches(
        &l,
        Path::new(r"E:\Env\nodejs\\node_modules\@openai\codex\bin\codex.js")
    ));
    for path in [
        r"E:\Other\codex.js",
        r".\bin\codex.js",
        "-e",
        "",
        r"E:\Env\nodejs\node.exe",
    ] {
        assert!(!node_matches(&l, Path::new(path)));
    }
}

#[test]
fn check_download_and_untrusted_never_deploy() {
    let cfg: AppConfig =
        serde_json::from_value(json!({"customUpdaterItems":[{"id":"new","package":"pkg"}]}))
            .unwrap();
    let mut b = Batch::freeze(
        &cfg,
        &[
            ("cursor", Action::Check),
            ("ag_ide", Action::Download),
            ("new", Action::Deploy),
        ],
    )
    .unwrap();
    let f = Fake::default();
    let c = AtomicBool::new(false);
    b.prepare_with(&f, &c, &mut |_, _| {});
    b.deploy_with(&f, &c);
    assert_eq!(b.entries[0].status, Status::Available);
    assert_eq!(b.entries[1].status, Status::Downloaded);
    assert_eq!(b.entries[2].status, Status::NeedsTrust);
    assert!(f.installed.borrow().is_empty());
    assert!(
        Batch::freeze(
            &cfg,
            &[("cursor", Action::Check), ("cursor", Action::Deploy)]
        )
        .is_err()
    );
}
#[test]
fn cancellation_during_preparation_skips_conflict_resolution() {
    let mut b = Batch::freeze(
        &AppConfig::default(),
        &[("cursor", Action::Deploy), ("ag_agent", Action::Deploy)],
    )
    .unwrap();
    let f = Fake::default();
    let c = AtomicBool::new(false);
    b.prepare_with(&f, &c, &mut |_, _| c.store(true, Ordering::Relaxed));
    assert!(b.entries.iter().all(|e| e.status == Status::Cancelled));
    assert!(f.closes.borrow().is_empty());
}

#[test]
fn clean_duplicate_copies_enforces_official_keep_running_guard_and_reprobe() {
    let cfg = AppConfig {
        user_home: r"C:\Users\cc".into(),
        ..Default::default()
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
    let path_dirs = vec![r"c:\users\cc\appdata\local\agy\bin".to_string()];
    let diag_fn = |c: &AppConfig, t: &Target, copies: &[LocalInstall]| {
        detect::diagnose_conflict_with(c, t, copies, &path_dirs, |_| false)
    };
    let cancel = AtomicBool::new(false);

    // 1. Refuses deleting official canonical copy.
    let freeze = |copy: &LocalInstall, keep: Vec<LocalInstall>| CleanPlan {
        remove: vec![FrozenCleanCopy {
            exe_path: copy.exe_path.clone(),
            install_dir: copy.install_dir.clone(),
            version: copy.version.clone(),
            kind: copy.kind.clone(),
            scope: copy.scope,
            method: CleanupMethod::DeletePortableFile,
        }],
        keep,
    };
    let err = clean_duplicate_copies_with(
        &cfg,
        "agy_cli",
        &freeze(&official, vec![legacy.clone()]),
        &cancel,
        |_| Ok(Detection::Conflict(vec![official.clone(), legacy.clone()])),
        diag_fn,
        |_| Ok(vec![]),
        |_, _, _, _| unreachable!(),
    )
    .unwrap_err();
    assert!(err.contains("官方标准保留副本"), "{err}");

    // 2. Refuses deleting all copies (empty keep or ManualReview).
    let extra_a = LocalInstall {
        exe_path: PathBuf::from(r"C:\Temp\a\agy.exe"),
        install_dir: PathBuf::from(r"C:\Temp\a"),
        version: "1.5.20".into(),
        kind: InstallKind::Portable,
        scope: InstallScope::User,
    };
    let extra_b = LocalInstall {
        exe_path: PathBuf::from(r"C:\Temp\b\agy.exe"),
        install_dir: PathBuf::from(r"C:\Temp\b"),
        version: "1.5.21".into(),
        kind: InstallKind::Portable,
        scope: InstallScope::User,
    };
    let all_plan = CleanPlan {
        remove: vec![
            FrozenCleanCopy {
                exe_path: extra_a.exe_path.clone(),
                install_dir: extra_a.install_dir.clone(),
                version: extra_a.version.clone(),
                kind: extra_a.kind.clone(),
                scope: extra_a.scope,
                method: CleanupMethod::DeletePortableFile,
            },
            FrozenCleanCopy {
                exe_path: extra_b.exe_path.clone(),
                install_dir: extra_b.install_dir.clone(),
                version: extra_b.version.clone(),
                kind: extra_b.kind.clone(),
                scope: extra_b.scope,
                method: CleanupMethod::DeletePortableFile,
            },
        ],
        keep: vec![],
    };
    let err = clean_duplicate_copies_with(
        &cfg,
        "agy_cli",
        &all_plan,
        &cancel,
        |_| Ok(Detection::Conflict(vec![extra_a.clone(), extra_b.clone()])),
        diag_fn,
        |_| Ok(vec![]),
        |_, _, _, _| unreachable!(),
    )
    .unwrap_err();
    assert!(err.contains("至少必须保留 1 份"), "{err}");

    // 2b. Refuses ManualReview copy (when no official canonical copy exists) AND aborts on version drift.
    let err = clean_duplicate_copies_with(
        &cfg,
        "agy_cli",
        &freeze(&extra_a, vec![extra_b.clone()]),
        &cancel,
        |_| Ok(Detection::Conflict(vec![extra_a.clone(), extra_b.clone()])),
        diag_fn,
        |_| Ok(vec![]),
        |_, _, _, _| unreachable!(),
    )
    .unwrap_err();
    assert!(err.contains("需人工核对"), "{err}");

    let drifted_legacy = LocalInstall {
        version: "1.5.25".into(),
        ..legacy.clone()
    };
    let err = clean_duplicate_copies_with(
        &cfg,
        "agy_cli",
        &freeze(&legacy, vec![official.clone()]),
        &cancel,
        |_| Ok(Detection::Conflict(vec![official.clone(), drifted_legacy.clone()])),
        diag_fn,
        |_| Ok(vec![]),
        |_, _, _, _| unreachable!(),
    )
    .unwrap_err();
    assert!(err.contains("已变化"), "{err}");

    // 3. Refuses when target duplicate is currently running.
    let running_conflict = Conflict {
        process: ProcessIdentity {
            pid: 999,
            creation_time: 1,
            image_path: legacy.exe_path.clone(),
        },
        owner: ProcessOwner::Host,
    };
    let err = clean_duplicate_copies_with(
        &cfg,
        "agy_cli",
        &freeze(&legacy, vec![official.clone()]),
        &cancel,
        |_| Ok(Detection::Conflict(vec![official.clone(), legacy.clone()])),
        diag_fn,
        |_| Ok(vec![running_conflict.clone()]),
        |_, _, _, _| unreachable!(),
    )
    .unwrap_err();
    assert!(err.contains("正在运行中") && err.contains("999"), "{err}");

    // 4. Succeeds cleanly on legacy copy and returns re-probed Single official copy.
    let mut cleaned = Vec::new();
    let mut calls = 0usize;
    let outcome = clean_duplicate_copies_with(
        &cfg,
        "agy_cli",
        &freeze(&legacy, vec![official.clone()]),
        &cancel,
        |_| {
            calls += 1;
            if calls == 1 {
                Ok(Detection::Conflict(vec![official.clone(), legacy.clone()]))
            } else {
                Ok(Detection::Single(official.clone()))
            }
        },
        diag_fn,
        |_| Ok(vec![]),
        |_, copy, method, _| {
            assert_eq!(*method, CleanupMethod::DeletePortableFile);
            cleaned.push(copy.exe_path.clone());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(cleaned, vec![legacy.exe_path.clone()]);
    assert_eq!(outcome.removed, vec![legacy.exe_path]);
    assert_eq!(outcome.after, Detection::Single(official));
}

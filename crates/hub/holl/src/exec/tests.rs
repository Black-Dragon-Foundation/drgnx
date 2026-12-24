//! The `exec/*` handlers' rows that need a front (the rest are `leidangr`'s, in `leidangr::exec`).

use super::*;
use serde_json::json;

fn params(extra: serde_json::Value) -> Ask {
    let mut v = json!({"argv": ["true"], "cwd": "/"});
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let p: StartParams = serde_json::from_value(v).unwrap();
    Ask::from(&p)
}

fn spec(starter: Starter, cwd: &Path, script: &str, timebox: Duration) -> ExecSpec {
    ExecSpec {
        worktree: matches!(starter, Starter::Session(_) | Starter::Sealed(_))
            .then(|| cwd.to_path_buf()),
        starter,
        cwd: cwd.to_path_buf(),
        argv: vec!["sh".into(), "-c".into(), script.into()],
        timebox,
        kind: CheckKind::Other,
        container: None,
        user: UserJob::default(),
        place: Placement::default(),
    }
}

/// [D] A project's own runner settings (the set the editor sends for it: your W2 file's `runners.shared-overlay`)
/// reach its jobs' placement, under the project's slug or id; another project's job keeps the global value.
#[test]
fn a_projects_own_runner_settings_reach_its_jobs_only() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let f = crate::runner::graph_plan_tests::front(d.path()).await;
        for p in ["alpha", "beta"] {
            let at = d.path().join(p);
            eitri::fs::create_dir_async(&at).await.unwrap();
            let ok = crate::proc::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&at)
                .status_async()
                .await
                .unwrap();
            assert!(ok.success());
        }
        f.settings
            .set_overrides(
                Some("alpha"),
                vec![crate::settings::overrides::Override {
                    name: "runners.shared-overlay".into(),
                    value: json!(true),
                    source: "workspace".into(),
                }],
            )
            .await
            .unwrap();
        let c = Caller {
            class: runstav::registry::Class::User,
            sid: None,
            job: None,
            conn_id: 0,
        };
        let overlay = async |p: &str| {
            let cwd = d.path().join(p).join("");
            let p = params(json!({"cwd": cwd.to_str().unwrap()}));
            placement(
                &f,
                &crate::call::Open::new(&c),
                &c,
                &p,
                Machine::Auto,
                false,
            )
            .await
            .unwrap()
            .shared_overlay
        };
        assert!(overlay("alpha").await);
        assert!(!overlay("beta").await);
        f.end_now().await;
    })
}

/// [D] A Mac job (`os: macos`) needs the Command Line Tools, its project's Homebrew packages
/// (`runners.mac-tools`) and its toolchains (`runners.mac-toolchains`) as features, and counts as heavy (it can't run here); a Linux job needs none of them.
/// The spec the queue places carries both.
#[test]
fn a_mac_job_needs_its_projects_homebrew_packages() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let f = crate::runner::graph_plan_tests::front(d.path()).await;
        let at = d.path().join("alpha");
        eitri::fs::create_dir_async(&at).await.unwrap();
        let ok = crate::proc::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&at)
            .status_async()
            .await
            .unwrap();
        assert!(ok.success());
        f.settings
            .set_overrides(
                Some("alpha"),
                vec![
                    crate::settings::overrides::Override {
                        name: "runners.mac-tools".into(),
                        value: json!(["cmake", "ninja"]),
                        source: "workspace".into(),
                    },
                    crate::settings::overrides::Override {
                        name: "runners.mac-toolchains".into(),
                        value: json!(["rust@1.95"]),
                        source: "workspace".into(),
                    },
                ],
            )
            .await
            .unwrap();
        let c = Caller {
            class: runstav::registry::Class::User,
            sid: None,
            job: None,
            conn_id: 0,
        };
        let cwd = at.join("");
        let call = crate::call::Open::new(&c);
        let mac = placement(
            &f,
            &call,
            &c,
            &params(json!({"cwd": cwd.to_str().unwrap(), "os": "macos"})),
            Machine::Auto,
            true,
        )
        .await
        .unwrap();
        assert_eq!(mac.os, forseti::Os::Macos);
        assert_eq!(
            mac.features,
            ["xcode-clt", "brew:cmake", "brew:ninja", "tool:rust@1.95"]
        );
        assert!(mac.heavy);
        let mut job = spec(Starter::User, &at, "true", Duration::from_secs(5));
        job.place = mac;
        let s = job.forseti_spec("x1", "1G", &Default::default());
        assert_eq!(s.os, forseti::Os::Macos);
        assert_eq!(
            s.features,
            ["xcode-clt", "brew:cmake", "brew:ninja", "tool:rust@1.95"]
        );

        let linux = placement(
            &f,
            &call,
            &c,
            &params(json!({"cwd": cwd.to_str().unwrap()})),
            Machine::Auto,
            true,
        )
        .await
        .unwrap();
        assert_eq!(linux.os, forseti::Os::Linux);
        assert!(linux.features.is_empty());
        assert!(!linux.heavy);
        f.end_now().await;
    })
}

/// [14a] an `exec/log` answer stays inside the reply budget after JSON escaping: bytes of log that escape to six bytes
/// each (a control byte) are read again for half as many until the line fits, and the answer's `next_at` is where the
/// next read starts (a cut loses nothing)
#[test]
fn an_exec_log_answer_stays_inside_the_budget_after_escaping() {
    saman::block_on_current(async move {
        let asked = std::cell::RefCell::new(Vec::new());
        let slice = within_budget(runstav::methods::exec::LOG_TAIL_MAX, |max| {
            asked.borrow_mut().push(max);
            async move {
                LogSlice {
                    id: "j".into(),
                    from: None,
                    lines: vec![],
                    next: None,
                    running: false,
                    at: Some(0),
                    next_at: Some(max),
                    first: Some(0),
                    text: Some("\u{1}".repeat(max as usize)),
                    times: vec![],
                }
            }
        })
        .await;
        let line = serde_json::to_string(&slice).unwrap();
        assert!(
            line.len() <= runstav::line::REPLY_BUDGET,
            "{} bytes of line",
            line.len()
        );
        let text = slice.text.as_deref().unwrap();
        assert!(
            text.len() * 6 > runstav::line::REPLY_BUDGET / 4,
            "cut once too far: {} bytes",
            text.len()
        );
        assert_eq!(
            slice.next_at,
            Some(text.len() as u64),
            "the next read starts after what was read"
        );
        // a read that fits at once is asked once
        let asked_small = std::cell::Cell::new(0);
        let small = within_budget(1000, |max| {
            asked_small.set(asked_small.get() + 1);
            async move {
                LogSlice {
                    id: "j".into(),
                    from: None,
                    lines: vec![],
                    next: None,
                    running: false,
                    at: Some(0),
                    next_at: Some(max),
                    first: Some(0),
                    text: Some("a".repeat(max as usize)),
                    times: vec![],
                }
            }
        })
        .await;
        assert_eq!(asked_small.get(), 1);
        assert_eq!(small.text.as_deref().map(str::len), Some(1000));
    })
}

//! Your config files closed by their true paths, the write roots' settings files pinned, and what the reduced tier
//! says. Fixtures live under /tmp/glp-XXXXXX and never reach `~`.

use super::*;
use gleipnir::check::Check;
use gleipnir::{Context, Layers, Net, Rule, Spec, Target, validate};
use std::fs;
use std::os::unix::fs::symlink;

struct Fx {
    _dir: tempfile::TempDir,
    b: PathBuf,
}

impl Fx {
    /// `home`, `config` (with `config-link` → `config`), `dot` (a dotfiles folder), `w` and `w2` (write roots),
    /// `outside`, `bin/ratatoskr`.
    fn new(b2: &saman::Blocking) -> Fx {
        let dir = tempfile::Builder::new()
            .prefix("glp-")
            .tempdir_in("/tmp")
            .unwrap();
        let b = eitri::fs::canonicalize(b2, dir.path()).unwrap();
        for d in ["home", "config", "dot", "w", "w2", "outside", "bin"] {
            eitri::fs::create_dir_all(b2, b.join(d)).unwrap();
        }
        eitri::fs::symlink(b2, b.join("config"), b.join("config-link")).unwrap();
        eitri::fs::write(b2, b.join("bin/ratatoskr"), "x").unwrap();
        Fx { _dir: dir, b }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.b.join(rel)
    }

    fn file(&self, b: &saman::Blocking, rel: &str) {
        let p = self.p(rel);
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::fs::write(b, &p, "x").unwrap();
    }

    fn link(&self, b: &saman::Blocking, rel: &str, target: &str) {
        eitri::fs::symlink(b, target, self.p(rel)).unwrap();
    }

    fn ctx(&self, closed: Vec<PathBuf>) -> Context {
        Context {
            home: self.p("home"),
            closed,
            ..Context::default()
        }
    }
}

fn spec(write: Vec<PathBuf>, binds: Vec<Bind>, target: Target) -> Spec {
    Spec {
        read: vec![],
        chdir: write[0].clone(),
        write,
        hide: vec![],
        sockets: vec![],
        binds,
        home: None,
        run: None,
        env: vec![],
        net: Net::Shared,
        tmp: None,
        layers: Layers::for_target(target),
        extra_tcp_ports: vec![],
        rlimits: None,
        trace: Default::default(),
        browser: None,
    }
}

/// Step 5's mutation: without link resolution the stow targets are not closed, and this goes red.
#[test]
fn a_stow_link_target_is_closed() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        fx.file(b, "dot/settings.toml");
        fx.file(b, "config/config.el");
        fx.file(b, "dot/sub/m.toml");
        // A relative stow link, a dangling one and a self-loop.
        fx.link(b, "config/settings.toml", "../dot/settings.toml");
        fx.link(b, "config/custom.el", "../dot/not-yet-custom.el");
        fx.link(b, "config/described.el", "described.el");
        // Inside a link's target, `..` is the kernel's: from the true folder (`lnk` is `sub/deeper`, so `lnk/..` is `sub`).
        eitri::fs::create_dir(b, fx.p("dot/sub/deeper")).unwrap();
        fx.link(b, "dot/lnk", "sub/deeper");
        fx.link(b, "config/machine.toml", "../dot/lnk/../m.toml");
        let got = closed_config_targets(b, &fx.p("config-link"));
        let mut want = vec![
            fx.p("dot/settings.toml"),
            fx.p("dot/sub/m.toml"),
            fx.p("config/projects"),
            fx.p("config/config.el"),
            fx.p("dot/not-yet-custom.el"),
            fx.p("config/workspaces"),
        ];
        want.sort();
        assert_eq!(got, want);
        // Each is a name the context takes: gleipnir accepts it as a closed entry.
        validate(
            b,
            spec(vec![fx.p("w")], vec![], Target::LinuxBwrap),
            &fx.ctx(got),
            Target::LinuxBwrap,
        )
        .expect("the targets are true names");
    })
    .unwrap();
}

/// The kernel's limit: 40 links are followed, a 41st is a loop.
#[test]
fn forty_links_are_followed_and_no_more() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        fx.file(b, "end");
        for n in [40, 41] {
            let d = fx.p(&format!("chain{n}"));
            eitri::fs::create_dir(b, &d).unwrap();
            for i in 1..n {
                eitri::fs::symlink(b, d.join((i + 1).to_string()), d.join(i.to_string())).unwrap();
            }
            eitri::fs::symlink(b, fx.p("end"), d.join(n.to_string())).unwrap();
            let got = followed(b, &d.join("1"), &mut 0);
            assert_eq!(got, (n == 40).then(|| fx.p("end")), "{n} links");
        }
        assert_eq!(followed(b, Path::new("relative/x"), &mut 0), None);
        assert_eq!(lexical(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
    })
    .unwrap();
}

/// R1: an unfolded stow tree links `workspaces/proj.el` alone; the folder holding its target is refused.
#[test]
fn a_per_file_workspace_link_is_closed() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        fx.file(b, "dot/ws/proj.el");
        fx.file(b, "config/workspaces/plain.el");
        fx.link(b, "config/workspaces/proj.el", "../../dot/ws/proj.el");
        // the project-local file of a project, linked alone: `projects/<id>/settings.toml`, two levels down
        fx.file(b, "dot/p/settings.toml");
        eitri::fs::create_dir_all(b, fx.p("config/projects/abc")).unwrap();
        fx.link(
            b,
            "config/projects/abc/settings.toml",
            "../../../dot/p/settings.toml",
        );
        let got = closed_config_targets(b, &fx.p("config"));
        assert!(got.contains(&fx.p("dot/p/settings.toml")), "{got:?}");
        assert!(got.contains(&fx.p("dot/ws/proj.el")), "{got:?}");
        assert!(
            !got.contains(&fx.p("config/workspaces/plain.el")),
            "{got:?}"
        );
        let ctx = fx.ctx(got);
        let r = validate(
            b,
            spec(vec![fx.p("dot")], vec![], Target::LinuxBwrap),
            &ctx,
            Target::LinuxBwrap,
        )
        .unwrap_err();
        assert_eq!(r.rule, Rule::ExposesUser, "{}", r.message);
    })
    .unwrap();
}

#[test]
fn a_write_root_holding_a_target_is_refused() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        fx.file(b, "dot/settings.toml");
        fx.link(b, "config/settings.toml", "../dot/settings.toml");
        let ctx = fx.ctx(closed_config_targets(b, &fx.p("config")));
        for target in [Target::LinuxBwrap, Target::LinuxReduced, Target::Macos] {
            let r = validate(b, spec(vec![fx.p("dot")], vec![], target), &ctx, target).unwrap_err();
            assert_eq!(r.rule, Rule::ExposesUser, "{target:?}: {}", r.message);
            assert!(r.message.contains("dot/settings.toml"), "{}", r.message);
        }
        // the folder of the project-local files is closed too: a job may not be given it as a write root
        let r = validate(
            b,
            spec(vec![fx.p("config")], vec![], Target::LinuxBwrap),
            &ctx,
            Target::LinuxBwrap,
        )
        .unwrap_err();
        assert_eq!(r.rule, Rule::ExposesUser, "{}", r.message);
        validate(
            b,
            spec(vec![fx.p("w")], vec![], Target::LinuxBwrap),
            &ctx,
            Target::LinuxBwrap,
        )
        .expect("a folder that holds none of them passes");
    })
    .unwrap();
}

#[test]
fn pins_only_existing_files() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        // Emacs's folder settings are not drgnx's: never pinned.
        fx.file(b, "w/.dir-locals.el");
        eitri::fs::create_dir(b, fx.p("w/.drgnx")).unwrap();
        fx.file(b, "w/target.el");
        fx.file(b, "outside/x.el");
        // w2's `.drgnx` is a link into a write root (pinned at its target), w3's one out of them (not writable: not
        // pinned).
        fx.link(b, "w2/.drgnx", &fx.p("w/target.el").to_string_lossy());
        eitri::fs::create_dir(b, fx.p("w3")).unwrap();
        fx.link(b, "w3/.drgnx", &fx.p("outside/x.el").to_string_lossy());
        let roots = [fx.p("w"), fx.p("w2"), fx.p("w3"), fx.p("w")];
        let ro = |p: PathBuf| Bind {
            mode: Mode::Ro,
            source: p.clone(),
            dest: p,
        };
        assert_eq!(
            settings_pins(b, &roots),
            [ro(fx.p("w/.drgnx")), ro(fx.p("w/target.el"))]
        );
        assert!(settings_pins(b, &[fx.p("outside")]).is_empty());
    })
    .unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn the_bwrap_argv_has_the_ro_binds() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        fx.file(b, "w/.dir-locals.el");
        eitri::fs::create_dir(b, fx.p("w/.drgnx")).unwrap();
        let roots = vec![fx.p("w")];
        let s = spec(roots.clone(), settings_pins(b, &roots), Target::LinuxBwrap);
        let valid = validate(b, s, &fx.ctx(vec![]), Target::LinuxBwrap).expect("valid");
        let helper = crate::helper_at(&fx.p("bin/ratatoskr"));
        let opened =
            gleipnir::backend::linux::bwrap::open_sources(b, &valid, &helper).expect("opened");
        let (argv, _fds) = gleipnir::bwrap::argv(&valid, opened, &["/bin/true".into()]);
        let argv: Vec<String> = argv.into_iter().map(|a| a.into_string().unwrap()).collect();
        let at = |flag: &str, dest: &Path| {
            argv.windows(3)
                .position(|x| x[0] == flag && x[2] == dest.to_str().unwrap())
                .unwrap_or_else(|| panic!("{flag} … {dest:?} in {argv:?}"))
        };
        let root = at("--bind-fd", &fx.p("w"));
        // Each pin after its root, so it covers it.
        assert!(at("--ro-bind-fd", &fx.p("w/.drgnx")) > root);
        assert!(
            !argv.iter().any(|a| a.ends_with(".dir-locals.el")),
            "{argv:?}"
        );
    })
    .unwrap();
}

#[test]
fn the_seatbelt_profile_denies_case_insensitively() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        eitri::fs::create_dir(b, fx.p("w/.drgnx")).unwrap();
        let roots = vec![fx.p("w")];
        let s = spec(roots.clone(), settings_pins(b, &roots), Target::Macos);
        let valid = validate(b, s, &fx.ctx(vec![]), Target::Macos).expect("valid");
        let profile =
            gleipnir::sbpl::profile(&valid, &gleipnir::sbpl::MacContext::default()).unwrap();
        let pin = fx.p("w/.drgnx");
        let deny = format!(
            "(deny file-write*\n  (subpath {})\n  (regex ",
            gleipnir::sbpl::quote(pin.to_str().unwrap()).unwrap()
        );
        let at = profile
            .find(&deny)
            .unwrap_or_else(|| panic!("{deny} in {profile}"));
        // The regex after it takes every case of the name (`s` also as U+017F, as APFS folds it).
        let regex = &profile[at + deny.len()..];
        let regex = &regex[..regex.find('\n').unwrap_or(regex.len())];
        assert!(regex.contains(r"\\.[Dd][Rr][Gg][Nn][Xx]"), "{regex}");
        // After the write root's allow: SBPL's last match decides.
        let allow = profile.find("(allow file-write*").expect("an allow");
        assert!(at > allow, "{profile}");
    })
    .unwrap();
}

#[test]
fn reduced_tier_says_it_cannot_pin() {
    let check = |backend| Check {
        backend,
        ok: true,
        ..Check::failed(String::new(), None)
    };
    for b in [BackendKind::Bwrap, BackendKind::Seatbelt, BackendKind::None] {
        assert_eq!(pins_note(b), None, "{b:?}");
        assert!(!crate::check_text(&check(b)).contains("cannot pin"));
        assert!(crate::check_json(&check(b))["pins_note"].is_null());
    }
    let c = check(BackendKind::Reduced);
    assert_eq!(pins_note(BackendKind::Reduced), Some(REDUCED_CANNOT_PIN));
    assert!(REDUCED_CANNOT_PIN.contains("the review gate guards it"));
    // GL-T8-2, GL-T5-3: the reduced tier's two accepted gaps are named in the same note
    assert!(
        REDUCED_CANNOT_PIN.contains("not isolated"),
        "{REDUCED_CANNOT_PIN}"
    );
    assert!(
        REDUCED_CANNOT_PIN.contains("command lines"),
        "{REDUCED_CANNOT_PIN}"
    );
    assert_eq!(
        crate::check_text(&c),
        format!("{}\n{REDUCED_CANNOT_PIN}", c.text())
    );
    assert_eq!(crate::check_json(&c)["pins_note"], REDUCED_CANNOT_PIN);
}

//! The bubblewrap argv of a spec with pins, which only Linux builds.

use super::*;

#[test]
fn the_bwrap_argv_has_the_ro_binds() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        fx.file(b, "w/.dir-locals.el");
        eitri::fs::create_dir(b, fx.p("w/.drgnx")).unwrap();
        let roots = vec![fx.p("w")];
        let s = spec(roots.clone(), settings_pins(b, &roots), Target::LinuxBwrap);
        let valid = validate(b, s, &fx.ctx(vec![]), Target::LinuxBwrap).expect("valid");
        let helper = crate::helper_at(&fx.p("bin/drgnx"));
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

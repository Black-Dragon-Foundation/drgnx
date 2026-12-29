//! A pinned toolchain in a job's own Seatbelt profile, on a real Mac.

use super::*;
use jord::darwin::tools::{find_mise, install, parse_pin, records_for};

/// [C] macOS CI (`--ignored`, after `brew install mise`): a pinned Rust (`SLEIPNIR_TOOLS_PIN`, default
/// `rust@1.95`) installed by the user's mise into a root, then a job's Seatbelt profile with that pin finds
/// `cargo --version` from the root, at the pinned version; and in the same job `brew --prefix --installed` answers
/// (the runner's brew shim, `SLEIPNIR_BIN`: a built sleipnir), as a configure asks it, and `brew install` fails
/// naming the shim; and the account's real home can't be listed. A `/bin/sh` here-document works in a job that
/// doesn't write its tree (Gleipnir's `BUILD_HEREDOCS`), and no other file can be made in /tmp or /var/tmp.
#[test]
#[ignore = "macos-tools"]
fn a_pinned_rust_runs_in_a_job() {
    saman::entry(pinned_rust_in_a_job).unwrap();
}

/// [`a_pinned_rust_runs_in_a_job`]'s body, with the test thread's token.
fn pinned_rust_in_a_job(b: &saman::Blocking) {
    let pin = stig::var("SLEIPNIR_TOOLS_PIN").unwrap_or_else(|| "rust@1.95".into());
    let ver = parse_pin(&pin).expect("a pin").1.to_string();
    let t = tempfile::tempdir().unwrap();
    let root = eitri::fs::canonicalize(b, t.path()).unwrap();
    let mise = find_mise(b).expect("mise: brew install mise");
    let out = install(b, &mise, &root, PATH, std::slice::from_ref(&pin));
    assert_eq!(out[0].failed, None, "{out:?}");
    let records = records_for(b, &root, &[format!("tool:{pin}")]).unwrap();
    let (dir, src) = (root.join("jobs/j1.1"), root.join("slots/s1"));
    let (home, tmp) = home_tmp(&dir);
    for d in [&src, &home, &tmp] {
        eitri::fs::create_dir_all(b, d).unwrap();
    }
    let tools_dir = root.join("tools");
    // the brew shim links to the runner's sleipnir, inside the root's bin (the bundle, as staging puts it)
    let exe = PathBuf::from(stig::var("SLEIPNIR_BIN").expect("SLEIPNIR_BIN: a built sleipnir"));
    let staged = root.join("bin/b1/sleipnir");
    eitri::fs::create_dir_all(b, staged.parent().unwrap()).unwrap();
    hlaup::copy(b, &exe, &staged).unwrap();
    let shim = jord::darwin::brew::ensure_shim(b, &root, &staged).unwrap();
    let spec = spec(&Job {
        dir: &dir,
        src: &src,
        cwd: Path::new("."),
        writes_tree: false,
        marker: "hub/j1/1",
        tools_dir: &tools_dir,
        tools: &records,
        bin: &root.join("bin"),
        proxy_port: None,
    });
    let ctx = gleipnir::Context {
        home: stig::var_os(stig::HOME_VAR)
            .map(PathBuf::from)
            .unwrap_or_default(),
        closed: vec![],
        open_inside_closed: vec![],
        user_sockets: vec![],
        run_parents: vec![],
        program_dirs: PATH
            .split(':')
            .map(PathBuf::from)
            .chain([shim])
            .chain(
                records
                    .iter()
                    .flat_map(|r| r.path.iter().map(PathBuf::from)),
            )
            .collect(),
        env_deny: vec![],
    };
    let valid = gleipnir::validate(b, spec, &ctx, gleipnir::spec::Target::Macos).unwrap();
    let tool = |program: &str, args: &[&str]| {
        jord::linux::run::limited(
            b,
            Path::new(program),
            args,
            &[],
            std::time::Duration::from_secs(30),
        )
        .unwrap()
    };
    let dev = String::from_utf8_lossy(&tool("/usr/bin/xcode-select", &["-p"]).stdout).to_string();
    let user = tool("/usr/bin/getconf", &["DARWIN_USER_DIR"]);
    let mac = mac_context(b, &dev, &String::from_utf8_lossy(&user.stdout)).unwrap();
    let profile = gleipnir::sbpl::profile(&valid, &mac).unwrap();
    let sb = dir.join("job.sb");
    eitri::replace_file(b, &sb, AsRef::<[u8]>::as_ref(&profile)).unwrap();
    // a command inside the job's profile, with exactly the job's environment, in its working directory
    let in_job = |args: &[&str]| {
        let mut a: Vec<std::ffi::OsString> = vec!["-f".into(), sb.clone().into()];
        a.extend(args.iter().map(std::ffi::OsString::from));
        draugr::run(
            b,
            draugr::Spec {
                program: "/usr/bin/sandbox-exec".into(),
                args: a,
                env: valid
                    .spec()
                    .env
                    .iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .collect(),
                cwd: Some(PathBuf::from(&valid.spec().chdir)),
                stdin_null: true,
                pass_fds: vec![],
                new_session: false,
            },
            std::time::Duration::from_secs(300),
        )
        .unwrap()
    };
    let run = in_job(&["cargo", "--version"]);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        run.stderr_text()
    );
    assert!(run.status.success(), "{said}");
    assert!(said.starts_with(&format!("cargo {ver}")), "{said}");

    // a configure asks brew where a package is: brew runs in the job, read-only (mise is installed, from Homebrew)
    let brew = in_job(&["brew", "--prefix", "--installed", "mise"]);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&brew.stdout),
        brew.stderr_text()
    );
    assert!(brew.status.success(), "{said}");
    assert!(said.trim().ends_with("/opt/mise"), "{said}");

    // what needs the network or writes Homebrew fails loudly, naming the shim
    let install = in_job(&["brew", "install", "gmp"]);
    let said = install.stderr_text();
    assert!(
        !install.status.success() && said.contains("brew shim"),
        "{said}"
    );

    // the account's real home is out of reach: listing it fails (read only; nothing is written there)
    let real_home = stig::var(stig::HOME_VAR).expect("the home variable");
    let ls = in_job(&["/bin/ls", &real_home]);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&ls.stdout),
        ls.stderr_text()
    );
    assert!(
        !ls.status.success() && said.contains("Operation not permitted"),
        "{said}"
    );

    // a job that doesn't write its tree: /bin/sh's here-document (bash 3.2 makes it in /tmp, whatever TMPDIR
    // says) works, and the job still can't make any other file in /tmp or /var/tmp, nor one inside an `sh-thd`
    // folder
    let sh = |script: &str| {
        let o = in_job(&["/bin/sh", "-c", script]);
        (
            o.status.success(),
            format!("{}{}", String::from_utf8_lossy(&o.stdout), o.stderr_text()),
        )
    };
    // from `/`, which nobody writes: this row's root is in the account's per-user folder, which a build writes, so
    // bash's last resort (the working directory) would hide a /tmp that doesn't work
    let (_, dirs) = sh("for d in /tmp /var/tmp /private/tmp /private/var/tmp; do \
                        if [ -w $d ]; then echo \"$d w\"; else echo \"$d not-w\"; fi; done");
    let (ok, said) = sh("cd / && cat <<EOF\nfrom a here-document\nEOF");
    assert!(
        ok && said == "from a here-document\n",
        "{said} (access: {dirs})"
    );
    let tag = std::process::id();
    for path in [
        format!("/private/tmp/drgnx-job-{tag}"),
        format!("/private/var/tmp/drgnx-job-{tag}"),
        format!("/tmp/drgnx-job-{tag}"),
        format!("/private/tmp/sh-thd-dir-{tag}/inside"),
    ] {
        let (ok, said) = sh(&format!(
            "mkdir -p \"$(dirname '{path}')\" 2>/dev/null; : > '{path}'"
        ));
        assert!(
            !ok && said.contains("Operation not permitted"),
            "{path}: {said}"
        );
        assert!(!eitri::fs::present(b, &path), "{path}");
    }
    // the folder may never have been made (the job could not): nothing to clean up then
    drop(eitri::fs::remove_dir(
        b,
        format!("/private/tmp/sh-thd-dir-{tag}"),
    ));
}

//! `serve`'s command line: `Config::parse` and what its options reach.

use super::*;

/// [D] `--allow-own-account` and `--allow-admin` reach the config (none given: neither allowed).
#[test]
fn the_allowances_are_parsed() {
    saman::entry(|b| {
        let base = [
            "--root",
            "/r",
            "--prefix",
            "p",
            "--hub-id",
            "h",
            "--profile",
            "dedicated",
        ];
        assert_eq!(Config::parse(b, &base).unwrap().allow, Default::default());
        let mut args = base.to_vec();
        args.extend(["--allow-own-account", "--allow-admin"]);
        let a = Config::parse(b, &args).unwrap().allow;
        assert!(a.own_account && a.admin);
    })
    .unwrap();
}

/// [D] `--reserve-mib N` and `--reserve-threads N` set the reserve for the user on any profile (none given: the
/// profile's); a memory reserve below 1024 (but not 0) `serve` refuses to start with. The reserve lowers the limits
/// `serve` admits under by exactly that much, memory and cores.
#[test]
fn the_reserve_is_parsed_and_checked() {
    saman::entry(|b| {
        let with = |profile: &str, extra: &[&str]| {
            let mut a = vec![
                "--root",
                "/r",
                "--prefix",
                "p",
                "--hub-id",
                "h",
                "--profile",
                profile,
            ];
            a.extend(extra);
            a.iter().map(|s| s.to_string()).collect::<Vec<_>>()
        };
        let parse =
            |a: Vec<String>| Config::parse(b, &a.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(parse(with("workstation", &[])).unwrap().reserve_mib, None);
        assert_eq!(
            parse(with("workstation", &["--reserve-mib", "1024"]))
                .unwrap()
                .reserve_mib,
            Some(1024)
        );
        for bad in [
            with("workstation", &["--reserve-mib", "1023"]),
            with("workstation", &["--reserve-mib", "lots"]),
            with("dedicated", &["--reserve-mib", "1"]),
            with("dedicated", &["--reserve-threads", "two"]),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad:?}");
        }
        // a dedicated machine keeps one when it is told to; the limits are lowered by exactly that
        let c = parse(with(
            "dedicated",
            &["--reserve-mib", "2048", "--reserve-threads", "2"],
        ))
        .unwrap();
        assert_eq!((c.reserve_mib, c.reserve_threads), (Some(2048), Some(2)));
        let base = forseti::Limits::for_profile(forseti::Profile::Dedicated, 0, 24);
        let l = c.limits(base).unwrap();
        assert_eq!((l.reserve_user_mib, l.reserve_user_threads), (2048, 2));
        assert_eq!(l.cores_usable, base.cores_usable - 2);
        // the same command line reads back (the hub's own runner is a process)
        let line = c.to_args();
        let refs: Vec<&str> = line.iter().map(String::as_str).collect();
        assert_eq!(Config::parse(b, &refs).ok(), Some(c));
    })
    .unwrap();
}

/// [D] (hub supervisor, S5) the hub's own runner is a process: `--name`, `--scheduler` and `--light` reach the config, and
/// the config's own command line ([`Config::to_args`]) reads back to the same config.
#[test]
fn the_local_runners_flags_are_parsed_and_the_config_reads_back() {
    saman::entry(|b| {
        let args = [
            "--root",
            "/r",
            "--prefix",
            "local",
            "--hub-id",
            "h",
            "--profile",
            "workstation",
            "--name",
            "local",
            "--scheduler",
            "drgnx-hub-runner",
            "--light",
        ];
        let parsed = Config::parse(b, &args);
        assert!(parsed.is_ok(), "the flags parse: {parsed:?}");
        let c = parsed.unwrap();
        assert_eq!(c.name, "local");
        assert_eq!(c.scheduler.as_deref(), Some("drgnx-hub-runner"));
        assert!(c.light);
        // without them: the default scheduler, not light
        let plain = Config::parse(b, &args[..8]).unwrap();
        assert!(!plain.light && plain.scheduler.is_none());

        let mut cfg = c.clone();
        cfg.reserve_mib = Some(2048);
        cfg.io_pct = Some(40);
        cfg.island = Some("0-3".into());
        cfg.features = vec!["p:podman".into()];
        cfg.allow.admin = true;
        let line = cfg.to_args();
        let refs: Vec<&str> = line.iter().map(String::as_str).collect();
        assert_eq!(Config::parse(b, &refs).ok(), Some(cfg));
    })
    .unwrap();
}

/// [D] (Task 23) `--io-pct N` is the IO gate's limit, 1 to 100: it reaches the limits `serve` admits under; none
/// given keeps the profile's; 0, 101 and words are refused at the start
#[test]
fn the_io_limit_is_parsed_checked_and_reaches_admission() {
    saman::entry(|b| {
        let with = |extra: &[&str]| {
            let mut a = vec![
                "--root",
                "/r",
                "--prefix",
                "p",
                "--hub-id",
                "h",
                "--profile",
                "dedicated",
            ];
            a.extend(extra);
            Config::parse(b, &a)
        };
        let base = Limits::for_profile(Profile::Dedicated, 0, 1);
        let none = with(&[]).unwrap();
        assert_eq!(none.io_pct, None);
        assert_eq!(none.limits(base).unwrap().psi.io_full10, base.psi.io_full10);
        let c = with(&["--io-pct", "35"]).unwrap();
        assert_eq!(c.io_pct, Some(35));
        assert_eq!(c.limits(base).unwrap().psi.io_full10, 35.0);
        for bad in ["0", "101", "lots", "-3"] {
            assert!(with(&["--io-pct", bad]).is_err(), "{bad}");
        }
    })
    .unwrap();
}

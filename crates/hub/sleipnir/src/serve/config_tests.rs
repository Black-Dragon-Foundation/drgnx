//! `serve`'s command line: `Config::parse` and what its options reach.

use super::*;

/// The flags every start needs.
const BASE: [&str; 6] = ["--root", "/r", "--prefix", "p", "--hub-id", "h"];

/// [D] `--allow-own-account` and `--allow-admin` reach the config (none given: neither allowed).
#[test]
fn the_allowances_are_parsed() {
    saman::entry(|b| {
        assert_eq!(Config::parse(b, &BASE).unwrap().allow, Default::default());
        let mut args = BASE.to_vec();
        args.extend(["--allow-own-account", "--allow-admin"]);
        let a = Config::parse(b, &args).unwrap().allow;
        assert!(a.own_account && a.admin);
    })
    .unwrap();
}

/// [D] (allocator Task 6) the role and the reserves are no flags: the hub sends them in the `machine` frame. `serve`
/// refuses `--profile`, `--reserve-mib` and `--reserve-threads`.
#[test]
fn serve_refuses_the_profile_flag() {
    saman::entry(|b| {
        for flag in [
            ["--profile", "dedicated"],
            ["--reserve-mib", "2048"],
            ["--reserve-threads", "2"],
        ] {
            let mut args = BASE.to_vec();
            args.extend(flag);
            assert!(Config::parse(b, &args).is_err(), "{flag:?}");
        }
    })
    .unwrap();
}

/// [D] The reserve for the user comes from the sizing keys of the role: `reserve-mib` and `reserve-threads` of a shared
/// machine, `dedicated-reserve-mib` and `dedicated-reserve-threads` of a dedicated one; a memory reserve below 1024 (but
/// not 0) is refused. The memory reserve lowers the limits `serve` admits under by exactly that much; the reserve threads
/// leave `cores_usable` whole (the token total takes them off: the allocator design 5.3.4).
#[test]
fn the_reserve_comes_from_the_sizing_keys_of_the_role() {
    saman::entry(|b| {
        let c = Config::parse(b, &BASE).unwrap();
        let keys = forseti::SizingSettings {
            reserve_mib: Some(3072),
            reserve_threads: Some(1),
            dedicated_reserve_mib: 2048,
            dedicated_reserve_threads: 2,
            ..Default::default()
        };
        let base = forseti::Limits::for_role(MachineRole::Dedicated, 0, 24);
        let l = c.limits(base, &keys).unwrap();
        assert_eq!((l.reserve_user_mib, l.reserve_user_threads), (2048, 2));
        assert_eq!(l.cores_usable, base.cores_usable);
        let shared = forseti::Limits::for_role(MachineRole::Shared, 0, 24);
        let l = c.limits(shared, &keys).unwrap();
        assert_eq!((l.reserve_user_mib, l.reserve_user_threads), (3072, 1));
        // a reserve below the least is refused, whatever the role
        let bad = forseti::SizingSettings {
            reserve_mib: Some(1023),
            dedicated_reserve_mib: 1,
            ..Default::default()
        };
        assert!(c.limits(shared, &bad).is_err());
        assert!(c.limits(base, &bad).is_err());
    })
    .unwrap();
}

/// [D] (hub supervisor, S5) the hub's own runner is a process: `--name` and `--light` reach the config, and the config's
/// own command line ([`Config::to_args`]) reads back to the same config. `--scheduler` named the reservation files, which
/// are gone (the allocator, Task 15): it is an unknown option now.
#[test]
fn the_local_runners_flags_are_parsed_and_the_config_reads_back() {
    saman::entry(|b| {
        let mut args = BASE.to_vec();
        args.extend(["--name", "local", "--light"]);
        let parsed = Config::parse(b, &args);
        assert!(parsed.is_ok(), "the flags parse: {parsed:?}");
        let c = parsed.unwrap();
        assert_eq!(c.name, "local");
        assert!(c.light);
        // without them: not light
        let plain = Config::parse(b, &BASE).unwrap();
        assert!(!plain.light);
        let mut old = BASE.to_vec();
        old.extend(["--scheduler", "drgnx-hub-runner"]);
        assert!(Config::parse(b, &old).is_err());

        let mut cfg = c.clone();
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

/// [D] (Task 23) `--io-pct N` is the controller's IO hold target, 1 to 100: it reaches the limits `serve` holds the
/// controller to; none given keeps the control table's; 0, 101 and words are refused at the start
#[test]
fn the_io_limit_is_parsed_checked_and_reaches_admission() {
    saman::entry(|b| {
        let with = |extra: &[&str]| {
            let mut a = BASE.to_vec();
            a.extend(extra);
            Config::parse(b, &a)
        };
        let base = Limits::for_role(MachineRole::Dedicated, 0, 1);
        let keys = forseti::SizingSettings::default();
        let none = with(&[]).unwrap();
        assert_eq!(none.io_pct, None);
        assert_eq!(
            none.limits(base, &keys).unwrap().io_full_pct,
            base.io_full_pct
        );
        let c = with(&["--io-pct", "35"]).unwrap();
        assert_eq!(c.io_pct, Some(35));
        assert_eq!(c.limits(base, &keys).unwrap().io_full_pct, Some(35.0));
        for bad in ["0", "101", "lots", "-3"] {
            assert!(with(&["--io-pct", bad]).is_err(), "{bad}");
        }
    })
    .unwrap();
}

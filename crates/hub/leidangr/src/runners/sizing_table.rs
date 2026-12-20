//! The `jobs.sizing` setting as the hub reads it (job-sizing design §5.9): the user's table (JSON, as the settings stack
//! hands it) decoded into [`forseti::SizingSettings`], per machine. `forseti` is pure and takes no JSON, so the decode
//! lives here, beside the queue that asks for it.

use forseti::control::Targets;
use forseti::{RerunMode, SizingSettings, WarmReserve};
use serde_json::Value;

/// A span in seconds: a number, or a text like `15s`, `10m`, `2h`, `30d`.
fn span_s(v: &Value) -> Result<u64, String> {
    if let Some(n) = v.as_u64() {
        return Ok(n);
    }
    let t = v
        .as_str()
        .ok_or("a span: a number of seconds or a text like \"15s\"")?;
    let bad = || format!("{t:?} is not a span (\"15s\", \"10m\", \"2h\", \"30d\")");
    let (digits, unit) = t.split_at(t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len()));
    let n: u64 = digits.parse().map_err(|_| bad())?;
    let by = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => return Err(bad()),
    };
    Ok(n.saturating_mul(by))
}

/// A share in percent: a number, or a text like `25%`.
fn percent(v: &Value) -> Result<f64, String> {
    if let Some(n) = v.as_f64() {
        return Ok(n);
    }
    v.as_str()
        .and_then(|t| t.strip_suffix('%'))
        .and_then(|t| t.trim().parse().ok())
        .ok_or_else(|| "a share: a number of percent or a text like \"25%\"".to_string())
}

fn whole(v: &Value) -> Result<u64, String> {
    v.as_u64().ok_or_else(|| "a whole number".to_string())
}

/// A whole number that fits 32 bits (a count of tries or threads): a larger one is refused, never wrapped.
fn count(v: &Value) -> Result<u32, String> {
    u32::try_from(whole(v)?).map_err(|_| format!("a whole number of at most {}", u32::MAX))
}

fn number(v: &Value) -> Result<f64, String> {
    v.as_f64().ok_or_else(|| "a number".to_string())
}

/// Puts the keys of table OVER into BASE, table by table: a key OVER leaves out keeps BASE's value.
fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                merge(b.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// The controller's targets of TABLE (`[jobs.sizing.control]`: `dedicated`, `away` and `present`, each with its stages
/// `hold`, `slow`, `shed` and `freeze` of signal names and percents, and `runner-weight`) put over BASE.
fn control_from(base: &Targets, table: &Value) -> Result<Targets, String> {
    if !table.is_object() {
        return Err("a table".into());
    }
    let mut v = serde_json::to_value(base).map_err(|e| e.to_string())?;
    merge(&mut v, table);
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// BASE with the keys of the `jobs.sizing` table V put over it (the keys of §5.9; `machine` is [`for_machine`]'s). An
/// error names the key.
fn from_value(base: &SizingSettings, v: &Value) -> Result<SizingSettings, String> {
    let mut s = base.clone();
    let obj = v.as_object().ok_or("`jobs.sizing` is a table")?;
    for (k, v) in obj {
        let at = |e: String| format!("jobs.sizing.{k}: {e}");
        match k.as_str() {
            "cap-margin" => s.cap_margin = number(v).map_err(at)?,
            "reserve-margin" => s.reserve_margin = number(v).map_err(at)?,
            "warm-reserve" => {
                s.warm_reserve = match v.as_str() {
                    Some("cold") => WarmReserve::Cold,
                    Some("typical") => WarmReserve::Typical,
                    Some("auto") => WarmReserve::Auto,
                    _ => return Err(at("\"cold\", \"typical\" or \"auto\"".into())),
                }
            }
            "warm-hits" => s.warm_hits = whole(v).map_err(at)? as usize,
            "oom-rerun" => {
                s.oom_rerun = match v.as_str() {
                    Some("off") => RerunMode::Off,
                    Some("once") => RerunMode::Once,
                    Some("smart") => RerunMode::Smart,
                    _ => return Err(at("\"off\", \"once\" or \"smart\"".into())),
                }
            }
            "oom-rerun-max" => s.oom_rerun_max = count(v).map_err(at)?,
            "oom-bump" => s.oom_bump = number(v).map_err(at)?,
            "cold-runs" => s.cold_runs = whole(v).map_err(at)?.max(1) as usize,
            "heavy-units" => s.heavy_units = whole(v).map_err(at)? as usize,
            "keep-warm" => s.keep_warm = whole(v).map_err(at)? as usize,
            "keep-for" => s.keep_for_s = span_s(v).map_err(at)?,
            "probes" => s.probes = count(v).map_err(at)?,
            "hold-margin" => s.hold_margin = number(v).map_err(at)?,
            "hold-floor" => s.hold_floor_mib = whole(v).map_err(at)?,
            "probe-start" => s.probe_start_mib = whole(v).map_err(at)?.max(1),
            "heavy-share" => s.heavy_share_pct = percent(v).map_err(at)? as u64,
            "unit-mib" => s.unit_mib = whole(v).map_err(at)?.max(1),
            "light-cap" => s.light_cap_mib = whole(v).map_err(at)?.max(1),
            "settle" => s.settle_s = span_s(v).map_err(at)?,
            "danger-settle" => s.danger_settle_s = span_s(v).map_err(at)?,
            "free-share" => s.free_share_pct = percent(v).map_err(at)? as u64,
            "evict-max" => s.evict_max = count(v).map_err(at)?,
            "infra-setup-max" => s.infra_setup_max = count(v).map_err(at)?,
            "stall-max" => s.stall_max = count(v).map_err(at)?,
            "strikes-to-bench" => s.strikes_to_bench = count(v).map_err(at)?.max(1),
            "unknown-checks" => s.unknown_checks = count(v).map_err(at)?.max(1),
            "bundle-tries" => s.bundle_tries = count(v).map_err(at)?.max(1),
            "reserve-mib" => s.reserve_mib = Some(whole(v).map_err(at)?),
            "reserve-threads" => s.reserve_threads = Some(count(v).map_err(at)?),
            "away-reserve-mib" => s.away_reserve_mib = whole(v).map_err(at)?,
            "dedicated-reserve-mib" => s.dedicated_reserve_mib = whole(v).map_err(at)?,
            "dedicated-reserve-threads" => s.dedicated_reserve_threads = count(v).map_err(at)?,
            "max-job-mib" => s.max_job_mib = Some(whole(v).map_err(at)?.max(1)),
            "runaway-margin-mib" => s.runaway_margin_mib = whole(v).map_err(at)?,
            "control" => s.control = control_from(&s.control, v).map_err(at)?,
            "near-end" => s.near_end = number(v).map_err(at)?,
            "cache-margin-mib" => s.cache_margin_mib = whole(v).map_err(at)?,
            "head-wait-windows" => s.head_wait_windows = count(v).map_err(at)?.max(1),
            "owed-share" => s.owed_share = number(v).map_err(at)?,
            "freeze-max" => s.freeze_max_s = span_s(v).map_err(at)?,
            "machine" => {}
            other => return Err(format!("jobs.sizing.{other}: not a sizing setting")),
        }
    }
    Ok(s)
}

/// The keys that are a machine's own: the whole table never sets them, only `machine.<NAME>`.
const MACHINE_KEYS: [&str; 7] = [
    "reserve-mib",
    "reserve-threads",
    "away-reserve-mib",
    "dedicated-reserve-mib",
    "dedicated-reserve-threads",
    "max-job-mib",
    "runaway-margin-mib",
];

/// The settings of MACHINE from V, the `jobs.sizing` table: its own keys over the defaults, then `machine.<MACHINE>`'s
/// over those. A null table (nothing set) is the defaults.
pub fn for_machine(v: &Value, machine: &str) -> villa::Result<SizingSettings> {
    if v.is_null() {
        return Ok(SizingSettings::default());
    }
    // the reserve for the user is a machine's own: the whole table never sets it
    for key in MACHINE_KEYS {
        if v.get(key).is_some() {
            return Err(villa::Error::invalid(format!(
                "jobs.sizing.{key}: a machine's own key (jobs.sizing.machine.NAME.{key})"
            )));
        }
    }
    let base = from_value(&SizingSettings::default(), v).map_err(villa::Error::invalid)?;
    match v.get("machine").and_then(|m| m.get(machine)) {
        Some(own) => from_value(&base, own).map_err(villa::Error::invalid),
        None => Ok(base),
    }
}

/// The settings of MACHINE from the user's table USER, then a project's table PROJECT (its own settings file) for what
/// makes the rules safer only ([`SizingSettings::only_safer`]): the project's keys are read over the machine's settings,
/// so a key it leaves out stays, and a key that is less safe is refused. The names of the refused keys come back.
pub fn resolve(
    user: &Value,
    project: Option<&Value>,
    machine: &str,
) -> villa::Result<(SizingSettings, Vec<&'static str>)> {
    let base = for_machine(user, machine)?;
    let Some(project) = project.filter(|p| !p.is_null()) else {
        return Ok((base, vec![]));
    };
    with_project(&base, project)
}

/// BASE (a machine's settings) with a project's table PROJECT put over it for what makes the rules safer only. A project
/// table that does not decode is an error here, and BASE is the caller's to keep: a project's typo never loosens the
/// user's or the machine's own values.
pub fn with_project(
    base: &SizingSettings,
    project: &Value,
) -> villa::Result<(SizingSettings, Vec<&'static str>)> {
    let asked = from_value(base, project).map_err(villa::Error::invalid)?;
    Ok(base.only_safer(&asked))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // [D] pure (the allocator design, spec step 9): a key of the old sizing rules, which the controller replaced, is
    // refused with its name, in the whole table and in a machine's own
    #[test]
    fn a_dead_key_is_refused_with_its_name() {
        for key in [
            "cap-margin",
            "reserve-margin",
            "warm-reserve",
            "hold-margin",
            "hold-floor",
            "probe-start",
            "unit-mib",
            "light-cap",
            "oom-bump",
            "free-share",
            "settle",
            "danger-settle",
        ] {
            let whole = for_machine(&json!({ key: 1 }), "laptop");
            assert!(
                whole.as_ref().is_err_and(|e| e.to_string().contains(key)),
                "{key}: {whole:?}"
            );
            let own = for_machine(&json!({"machine": {"laptop": { key: 1 }}}), "laptop");
            assert!(
                own.as_ref().is_err_and(|e| e.to_string().contains(key)),
                "{key}: {own:?}"
            );
        }
    }

    // [D] pure: the table of §5.9 decodes; a machine's own keys go over the user's; a wrong key or value names itself
    #[test]
    fn the_sizing_table_decodes_per_machine() {
        let v = json!({
            "cap-margin": 1.3,
            "keep-for": "7d",
            "heavy-share": "30%",
            "oom-rerun": "once",
            "control": {"away": {"slow": {"mem-some-system": 7.0}}},
            "freeze-max": "15m",
            "machine": {"desktop": {"probes": 2, "control": {"dedicated": {"shed": {"mem-full-work": 30.0}}}}},
        });
        let user = for_machine(&v, "laptop").unwrap();
        assert_eq!(user.cap_margin, 1.3);
        assert_eq!(user.keep_for_s, 7 * 86_400);
        assert_eq!(user.heavy_share_pct, 30);
        assert_eq!(user.oom_rerun, RerunMode::Once);
        assert_eq!(
            user.probes, 4,
            "the default: an upper bound of the probes that fit"
        );
        use forseti::control::Signal;
        assert_eq!(user.control.away.slow[&Signal::MemSomeSystem], 7.0);
        assert_eq!(
            user.control.away.hold,
            Targets::default().away.hold,
            "a stage the table leaves out keeps the design's"
        );
        assert_eq!(user.freeze_max_s, 900);
        let desk = for_machine(&v, "desktop").unwrap();
        assert_eq!(desk.probes, 2);
        assert_eq!(desk.cap_margin, 1.3);
        assert_eq!(desk.control.dedicated.shed[&Signal::MemFullWork], 30.0);
        assert_eq!(
            desk.control.away.slow[&Signal::MemSomeSystem],
            7.0,
            "the user's table holds under the machine's"
        );
        let e =
            for_machine(&json!({"control": {"away": {"slow": {"mem-sum": 1}}}}), "x").unwrap_err();
        assert!(e.to_string().contains("control"), "{e}");
        assert_eq!(
            for_machine(&Value::Null, "x").unwrap(),
            SizingSettings::default()
        );
        let e = for_machine(&json!({"cap-margn": 1}), "x").unwrap_err();
        assert!(e.to_string().contains("cap-margn"), "{e}");
        let e = for_machine(&json!({"oom-rerun": "often"}), "x").unwrap_err();
        assert!(e.to_string().contains("oom-rerun"), "{e}");
    }

    // [D] pure: the retry counts decode per machine (the machine's own key wins), a project may only lower one, and the
    // reserve is the machine's own: a project's `reserve-mib` is refused whatever it says
    #[test]
    fn retry_counts_decode_per_machine_and_a_project_only_lowers_them() {
        let user = json!({
            "infra-setup-max": 3, "stall-max": 2, "unknown-checks": 3,
            "machine": {"desktop": {"bundle-tries": 5, "strikes-to-bench": 4,
                "reserve-mib": 2048, "reserve-threads": 2}},
        });
        let d = for_machine(&user, "desktop").unwrap();
        assert_eq!(
            (
                d.infra_setup_max,
                d.stall_max,
                d.strikes_to_bench,
                d.bundle_tries
            ),
            (3, 2, 4, 5)
        );
        assert_eq!((d.reserve_mib, d.reserve_threads), (Some(2048), Some(2)));
        let l = for_machine(&user, "laptop").unwrap();
        assert_eq!((l.strikes_to_bench, l.bundle_tries), (2, 3), "the defaults");
        assert_eq!((l.reserve_mib, l.reserve_threads), (None, None));
        let project = json!({
            "infra-setup-max": 1, "stall-max": 5, "strikes-to-bench": 1,
            "unknown-checks": 9, "bundle-tries": 2, "reserve-mib": 4096,
        });
        let (s, refused) = resolve(&user, Some(&project), "desktop").unwrap();
        assert_eq!(
            (
                s.infra_setup_max,
                s.stall_max,
                s.strikes_to_bench,
                s.unknown_checks,
                s.bundle_tries
            ),
            (1, 2, 1, 3, 2),
            "lower: taken; higher: the machine's own"
        );
        assert_eq!(s.reserve_mib, Some(2048), "the machine's own reserve holds");
        assert_eq!(refused, ["stall-max", "unknown-checks", "reserve-mib"]);
        let e = for_machine(&json!({"stall-max": -1}), "x").unwrap_err();
        assert!(e.to_string().contains("stall-max"), "{e}");
    }

    // [D] pure: the reserve is a machine's own key: the whole table refuses it; a count past 32 bits is refused, never
    // wrapped to a small one
    #[test]
    fn the_reserve_is_machine_only_and_a_count_never_wraps() {
        for key in ["reserve-mib", "reserve-threads"] {
            let e = for_machine(&json!({ key: 2048 }), "desktop").unwrap_err();
            assert!(e.to_string().contains(key), "{e}");
        }
        let own = json!({"machine": {"desktop": {"reserve-mib": 2048}}});
        assert_eq!(
            for_machine(&own, "desktop").unwrap().reserve_mib,
            Some(2048)
        );
        let wrap = 1u64 << 32;
        for key in ["stall-max", "bundle-tries", "oom-rerun-max", "probes"] {
            let e = for_machine(&json!({ key: wrap }), "x").unwrap_err();
            assert!(e.to_string().contains(key), "{e}");
        }
        let e = for_machine(
            &json!({"machine": {"x": {"reserve-threads": wrap + 2}}}),
            "x",
        )
        .unwrap_err();
        assert!(e.to_string().contains("reserve-threads"), "{e}");
        assert_eq!(
            for_machine(&json!({"stall-max": u32::MAX}), "x")
                .unwrap()
                .stall_max,
            u32::MAX
        );
    }

    // [D] pure: a project's table may make the rules safer and never looser than the user's or the machine's own
    // (design §5.9): a lower `cap-margin`, fewer `cold-runs`, a shorter `settle` and more `probes` are refused by name; a
    // higher `cap-margin` and more `cold-runs` hold; a key the project leaves out is the machine's
    #[test]
    fn a_project_table_cannot_loosen_the_machines() {
        let user = json!({
            "cap-margin": 1.3,
            "machine": {"desktop": {"cap-margin": 1.5, "settle": "30s", "probes": 1}},
        });
        // the desktop asks 1.5; the project asks less, and a shorter settle, and more probes: all refused
        let loose = json!({"cap-margin": 1.2, "settle": "10s", "probes": 4, "cold-runs": 5});
        let (s, refused) = resolve(&user, Some(&loose), "desktop").unwrap();
        assert_eq!(s.cap_margin, 1.5, "the machine's own value holds");
        assert_eq!(s.settle_s, 30);
        assert_eq!(s.probes, 1);
        assert_eq!(s.cold_runs, 5, "more cold runs is safer: taken");
        assert_eq!(refused, ["cap-margin", "settle", "probes"]);
        // the same table on another machine: the user's 1.3 is the bar
        let (s, refused) = resolve(&user, Some(&json!({"cap-margin": 1.4})), "laptop").unwrap();
        assert_eq!(s.cap_margin, 1.4);
        assert!(refused.is_empty(), "{refused:?}");
        // no project table, or a null one: the machine's own
        for none in [None, Some(&Value::Null)] {
            let (s, refused) = resolve(&user, none, "desktop").unwrap();
            assert_eq!(s.cap_margin, 1.5);
            assert!(refused.is_empty());
        }
        // a table that does not read is an error naming its key
        let e = resolve(&user, Some(&json!({"oom-rerun": "often"})), "desktop").unwrap_err();
        assert!(e.to_string().contains("oom-rerun"), "{e}");
    }
}

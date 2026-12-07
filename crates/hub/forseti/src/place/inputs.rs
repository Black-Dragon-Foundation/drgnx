//! The cost of making a job's inputs present on a machine (artifact placement spec §5.3 step 2): for each artifact the
//! job uses, nothing when a copy is there, the time left of a way in flight, a copy from the best source through the
//! hub, or a rebuild there, whichever is cheaper; never, with a typed reason, when none of these is possible. The
//! queue costs every candidate machine this way and holds the job on the one it chooses.

use std::collections::BTreeMap;

use crate::learn::{Dir, Learned};
use crate::model::{Unreach, Way};

/// The hub's own machine: a copy to or from it is one hop.
pub const HUB: &str = "local";

/// The rate of a link nothing has measured yet, bytes per second (100 Mbit/s).
pub const STATIC_BPS: f64 = 12_500_000.0;

/// What a copy costs before its first byte, seconds (the export's open, the target's part answer).
pub const COPY_START_S: f64 = 5.0;

/// One input as the cost reads it: its name, its size, whether its content digest is known (a copy needs it), and
/// each machine's copy of it.
#[derive(Clone, Debug, PartialEq)]
pub struct InputView {
    pub name: String,
    pub bytes: u64,
    pub digest_known: bool,
    pub copies: Vec<(String, CopyView)>,
}

/// One machine's copy of an input, as the cost reads it.
#[derive(Clone, Debug, PartialEq)]
pub enum CopyView {
    Present,
    /// Built there, ETA_S seconds left.
    Building {
        eta_s: f64,
    },
    /// Copied there from FROM, ETA_S seconds left.
    Copying {
        from: String,
        eta_s: f64,
    },
}

/// What making one input present on a machine costs.
#[derive(Clone, Debug, PartialEq)]
pub enum Cost {
    /// It is there.
    Ready,
    /// This way, this many seconds.
    Way(Way, f64),
    /// No way: why.
    Never(Unreach),
}

/// What the cost reads besides the inputs: the learned link rates, what each machine may keep (bytes: its quota or
/// total, less its active pins), what is reserved there already (queued pins, copies and builds in flight), whether
/// a build of an input may run on a machine (none: it may; else why not), and a build's expected time there.
pub struct InputCtx<'a> {
    pub learned: &'a Learned,
    pub room: &'a BTreeMap<String, u64>,
    pub reserved: &'a BTreeMap<String, u64>,
    pub may_build: &'a dyn Fn(&InputView, &str) -> Option<Unreach>,
    pub build_s: &'a dyn Fn(&InputView, &str) -> f64,
}

/// What making input I present on machine M costs (spec §5.3 step 2).
pub fn make(i: &InputView, m: &str, ctx: &InputCtx) -> Cost {
    // stub (red run): never
    let _stub = (i, m, ctx);
    Cost::Never(Unreach::NoSource)
}

/// What making every input present on machine M costs, seconds: the sum inside a group of ways that share one link
/// (every relayed copy to M), the most over independent groups (one per build slot); the first reason when one can't
/// be made, or when they do not fit on M together.
pub fn make_all(inputs: &[InputView], m: &str, ctx: &InputCtx) -> Result<f64, Unreach> {
    // stub (red run): never
    let _stub = (inputs, m, ctx);
    Err(Unreach::NoSource)
}

/// The relay rate of a copy from S to M, bytes per second: the slower of `S → hub` and `hub → M`; the hub's own end is
/// no hop.
pub fn relay_bps(learned: &Learned, s: &str, m: &str) -> f64 {
    let hop = |machine: &str, dir: Dir| {
        if machine == HUB {
            f64::INFINITY
        } else {
            learned.link_dir(machine, dir).unwrap_or(STATIC_BPS)
        }
    };
    hop(s, Dir::FromRunner).min(hop(m, Dir::ToRunner))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learn::Ewma;

    const GB: u64 = 1_000_000_000;
    const MB: f64 = 1_000_000.0;

    fn learned(rates: &[(&str, Dir, f64)]) -> Learned {
        let mut l = Learned::default();
        for (m, d, bps) in rates {
            l.link_bps
                .insert((m.to_string(), *d), Ewma { value: Some(*bps) });
        }
        l
    }

    fn input(name: &str, bytes: u64, copies: &[(&str, CopyView)]) -> InputView {
        InputView {
            name: name.into(),
            bytes,
            digest_known: true,
            copies: copies
                .iter()
                .map(|(m, c)| (m.to_string(), c.clone()))
                .collect(),
        }
    }

    /// A machine with room for everything and nothing reserved, where every build may run and takes BUILD_S.
    struct Fleet {
        room: BTreeMap<String, u64>,
        reserved: BTreeMap<String, u64>,
    }

    fn fleet() -> Fleet {
        Fleet {
            room: [("m".to_string(), 100 * GB), ("s".to_string(), 100 * GB)].into(),
            reserved: BTreeMap::new(),
        }
    }

    fn yes(_: &InputView, _: &str) -> Option<Unreach> {
        None
    }

    fn no_grant(_: &InputView, m: &str) -> Option<Unreach> {
        Some(Unreach::NoGrant {
            feature: "build-net".into(),
            machines: vec![m.into()],
            command: "ratatoskr jobs allow p build-net".into(),
        })
    }

    fn secs(c: &Cost) -> f64 {
        match c {
            Cost::Ready => 0.0,
            Cost::Way(_, s) => *s,
            Cost::Never(u) => panic!("never: {u:?}"),
        }
    }

    // [D] pure (spec §5.3 step 2): a copy that is there costs nothing, on its own and with the others
    #[test]
    fn present_costs_nothing() {
        let f = fleet();
        let l = Learned::default();
        let ctx = InputCtx {
            learned: &l,
            room: &f.room,
            reserved: &f.reserved,
            may_build: &yes,
            build_s: &|_, _| 300.0,
        };
        let i = input("tool", GB, &[("m", CopyView::Present)]);
        assert_eq!(make(&i, "m", &ctx), Cost::Ready);
        assert_eq!(make_all(&[i], "m", &ctx), Ok(0.0));
    }

    // [D] pure (spec §5.3 step 2): 1 GB held on S, a build of 300 s: over a 1 MB/s link to M the rebuild there is
    // cheaper; over 100 MB/s the copy is
    #[test]
    fn a_slow_link_picks_a_rebuild_and_a_fast_one_a_copy() {
        let f = fleet();
        let i = input("img", GB, &[("s", CopyView::Present)]);
        let slow = learned(&[("s", Dir::FromRunner, 100.0 * MB), ("m", Dir::ToRunner, MB)]);
        let ctx = |l| InputCtx {
            learned: l,
            room: &f.room,
            reserved: &f.reserved,
            may_build: &yes,
            build_s: &|_, _| 300.0,
        };
        let c = make(&i, "m", &ctx(&slow));
        assert!(
            matches!(&c, Cost::Way(Way::Building { .. }, s) if (*s - 300.0).abs() < 1e-6),
            "{c:?}"
        );
        let fast = learned(&[
            ("s", Dir::FromRunner, 100.0 * MB),
            ("m", Dir::ToRunner, 100.0 * MB),
        ]);
        let c = make(&i, "m", &ctx(&fast));
        assert!(
            matches!(&c, Cost::Way(Way::Copying { from, .. }, s)
                if from == "s" && (*s - (10.0 + COPY_START_S)).abs() < 1e-6),
            "{c:?}"
        );
    }

    // [D] pure (spec §5.3 step 2, review finding 6): a source still building is a source only as "wait for the build,
    // then copy": its time left and the copy's; no copy starts before its digest exists
    #[test]
    fn a_building_source_is_wait_then_copy() {
        let f = fleet();
        let l = learned(&[
            ("s", Dir::FromRunner, 100.0 * MB),
            ("m", Dir::ToRunner, 100.0 * MB),
        ]);
        let ctx = InputCtx {
            learned: &l,
            room: &f.room,
            reserved: &f.reserved,
            may_build: &no_grant,
            build_s: &|_, _| 300.0,
        };
        let mut i = input("pull", GB, &[("s", CopyView::Building { eta_s: 100.0 })]);
        i.digest_known = false;
        let c = make(&i, "m", &ctx);
        assert!(
            matches!(&c, Cost::Way(Way::Waiting { on, .. }, s)
                if on == "s" && (*s - (100.0 + 10.0 + COPY_START_S)).abs() < 1e-6),
            "{c:?}"
        );
    }

    // [D] pure (spec §5.3 step 3): two copies to M share M's link through the hub: their times add up; a copy and a
    // build there are independent: the longer counts
    #[test]
    fn copies_on_one_link_add_up_and_independent_ones_take_the_max() {
        let f = fleet();
        let l = learned(&[
            ("s", Dir::FromRunner, 100.0 * MB),
            ("m", Dir::ToRunner, 100.0 * MB),
        ]);
        let ctx = InputCtx {
            learned: &l,
            room: &f.room,
            reserved: &f.reserved,
            may_build: &yes,
            build_s: &|_, _| 20.0,
        };
        let one = 10.0 + COPY_START_S;
        let a = input("a", GB, &[("s", CopyView::Present)]);
        let b = input("b", GB, &[("s", CopyView::Present)]);
        // each alone is a copy (15 s), cheaper than its build (20 s)
        assert!((secs(&make(&a, "m", &ctx)) - one).abs() < 1e-6);
        let both = make_all(&[a.clone(), b], "m", &ctx).unwrap();
        assert!((both - 2.0 * one).abs() < 1e-6, "{both}");
        let built = input("c", GB, &[]);
        let mixed = make_all(&[a, built], "m", &ctx).unwrap();
        assert!((mixed - 20.0).abs() < 1e-6, "{mixed}");
    }

    // [D] pure (spec §6.4): a relayed copy goes at the slower of its two hops; the hub's own machine is one hop
    #[test]
    fn the_relay_rate_is_the_slower_hop() {
        let f = fleet();
        let l = learned(&[
            ("s", Dir::FromRunner, 10.0 * MB),
            ("m", Dir::ToRunner, 100.0 * MB),
            ("t", Dir::FromRunner, 100.0 * MB),
            ("n", Dir::ToRunner, 10.0 * MB),
        ]);
        assert_eq!(relay_bps(&l, "s", "m"), 10.0 * MB);
        assert_eq!(relay_bps(&l, "t", "n"), 10.0 * MB);
        assert_eq!(relay_bps(&l, HUB, "m"), 100.0 * MB);
        let ctx = InputCtx {
            learned: &l,
            room: &f.room,
            reserved: &f.reserved,
            may_build: &no_grant,
            build_s: &|_, _| 300.0,
        };
        let i = input("x", GB, &[("s", CopyView::Present)]);
        assert!((secs(&make(&i, "m", &ctx)) - (100.0 + COPY_START_S)).abs() < 1e-6);
        let here = input("x", GB, &[(HUB, CopyView::Present)]);
        assert!((secs(&make(&here, "m", &ctx)) - (10.0 + COPY_START_S)).abs() < 1e-6);
    }

    // [D] pure (spec §5.3 step 2, Review Focus 3): an input that does not fit beside what M has reserved is never made
    // there, and two that fit alone but not together are never made there together (no copy loop)
    #[test]
    fn a_copy_that_does_not_fit_is_never_started() {
        let l = learned(&[
            ("s", Dir::FromRunner, 100.0 * MB),
            ("m", Dir::ToRunner, 100.0 * MB),
        ]);
        let room: BTreeMap<String, u64> = [("m".to_string(), 3 * GB / 2)].into();
        let reserved: BTreeMap<String, u64> = [("m".to_string(), GB)].into();
        let ctx = InputCtx {
            learned: &l,
            room: &room,
            reserved: &reserved,
            may_build: &yes,
            build_s: &|_, _| 300.0,
        };
        let i = input("big", GB, &[("s", CopyView::Present)]);
        assert_eq!(
            make(&i, "m", &ctx),
            Cost::Never(Unreach::NoRoom {
                machine: "m".into(),
                need: 2 * GB,
                free: 3 * GB / 2,
            })
        );
        let none = BTreeMap::new();
        let ctx = InputCtx {
            reserved: &none,
            ..ctx
        };
        let a = input("a", GB, &[("s", CopyView::Present)]);
        let b = input("b", GB, &[("s", CopyView::Present)]);
        assert!(matches!(make(&a, "m", &ctx), Cost::Way(..)));
        assert!(matches!(
            make_all(&[a, b], "m", &ctx),
            Err(Unreach::NoRoom { .. })
        ));
    }

    // [D] pure (spec §5.3 step 2, §10): where a build of the input may not run (no grant there), a rebuild there is no
    // choice; with no copy anywhere the input can't be made there, and the reason names the grant
    #[test]
    fn no_grant_means_no_rebuild_there() {
        let f = fleet();
        let l = Learned::default();
        let ctx = InputCtx {
            learned: &l,
            room: &f.room,
            reserved: &f.reserved,
            may_build: &no_grant,
            build_s: &|_, _| 300.0,
        };
        let i = input("pull", GB, &[]);
        let want = no_grant(&i, "m").unwrap();
        assert_eq!(make(&i, "m", &ctx), Cost::Never(want.clone()));
        assert_eq!(make_all(&[i], "m", &ctx), Err(want));
    }
}

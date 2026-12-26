//! The job store's door and its one publish point (runners rebuild, item 9; data-flow design §3, §8):
//!
//! - **Commands.** Every command that changes a job carries `(actor, req)` ([`Cmd`]): a duplicate (a replayed frame, a
//!   resent request) returns the first outcome and changes nothing. A command that names the version of the job it read
//!   is refused as stale when the job has moved ([`Store::apply_as`]); staleness is per entity, never per store.
//! - **One publish point.** Each commit goes through one place, which bumps the store's durable version, writes the
//!   effects the change causes to the outbox ([`urdr::outbox`]) in the same transaction, and after the commit sends the
//!   store's new version on the one door ([`Store::publish_to`]). Nothing is queued: the change bus connects there.
//! - **The instance.** `instance_id` is kept in the database (`meta`), made when the file is made: a copy or a restore
//!   that keeps it is detected by the bus's cursors, not here.

use super::phase::Site;
use super::store::{Store, db, decode, encode};
use super::transition::{Ctx, Effect, Event};
use serde::{Deserialize, Serialize};

/// The store's name in the outbox.
pub const STORE: &str = "jobs";

/// The end of a job that its record in the work graph has not taken yet: delivered at least once, until it is answered.
const WORK_END: &str = "work-end";

/// Who asks, and which request: a duplicate of `(actor, req)` returns the first outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cmd<'a> {
    pub actor: &'a str,
    pub req: &'a str,
}

/// A request to make a job that may come again (its answer was lost): `req` names it, `what` is the fingerprint of
/// what it asks, so a name that is used again for something else is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub req: String,
    pub what: String,
}

/// What a command did, kept with its `(actor, req)` for a duplicate: the effects it caused and the store's version
/// after it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub effects: Vec<(String, Effect)>,
    pub version: u64,
    /// The job that a [`Request`] made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made: Option<Made>,
}

/// What a [`Request`] made: the job, and the fingerprint that it came with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Made {
    pub job: String,
    pub what: String,
}

/// The actor of a [`Request`]: the hub starts these jobs.
pub const HUB: &str = "hub";

/// What a start of the store finds in its outbox ([`Store::replay`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Replay {
    /// The effects written and never acknowledged: carried out again, each idempotent.
    pub effects: Vec<(String, Effect)>,
    /// The starts (job, attempt, site) written and never acknowledged: they may have run, and are never run again.
    pub lost: Vec<(String, u32, String)>,
}

/// The door the commits of an inline store (the tests of the store itself) are heard by: the hub's change bus, once the
/// store is connected to it ([`Store::publish_to`]). The writer thread has its own ([`super::writer`]).
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct Changes {
    bus: Option<straumr::Bus>,
}

#[cfg(any(test, feature = "test-support"))]
impl Changes {
    /// The bus the changes go to, when it is connected.
    pub(super) fn bus(&self) -> Option<&straumr::Bus> {
        self.bus.as_ref()
    }

    pub(super) fn set(&mut self, bus: straumr::Bus) {
        self.bus = Some(bus);
    }
}

/// The payload of effect E as a T; one that does not decode is said and not carried out.
pub(super) fn effect_of<T: for<'de> Deserialize<'de>>(e: &urdr::outbox::Effect) -> Option<T> {
    decode(&e.payload)
        .inspect_err(|why| {
            super::rows::BadRow {
                table: "outbox",
                keys: vec![e.kind.clone(), e.id.to_string()],
                why: why.message().to_string(),
                then: "the effect is not carried out",
            }
            .warn();
        })
        .ok()
}

/// What an effect is called in the outbox.
fn kind_of(e: &Effect) -> &'static str {
    match e {
        Effect::Cancel { .. } => "cancel",
        Effect::Kill => "kill",
        Effect::Freeze { .. } => "freeze",
        Effect::FreezeAsk { .. } => "freeze-ask",
        Effect::Thaw { .. } => "thaw",
        Effect::Ended(_) => "ended",
        Effect::Forget { .. } => "forget",
    }
}

/// Writes effect E of job JOB in the outbox, in the transaction that causes it: delivered at least once (every one is
/// idempotent: cancel an attempt, kill a unit, tell an end, forget a map's keys).
pub(super) fn effect_row(
    tx: &urdr::Connection,
    job: &str,
    e: &Effect,
    at: u64,
) -> villa::Result<()> {
    urdr::outbox::put(
        tx,
        STORE,
        kind_of(e),
        &encode(&(job, e))?,
        urdr::outbox::Delivery::AtLeastOnce,
        at,
    )
    .map_err(db)?;
    Ok(())
}

/// Writes the start of attempt ATTEMPT of job JOB on SITE (its launch here, its offer to a runner): at most once. One
/// found without an ack after a restart is lost, never run twice.
pub(super) fn start_row(
    tx: &urdr::Connection,
    job: &str,
    attempt: u32,
    site: &Site,
    at: u64,
) -> villa::Result<()> {
    urdr::outbox::put(
        tx,
        STORE,
        "start",
        &encode(&(job, attempt, site.name()))?,
        urdr::outbox::Delivery::AtMostOnce,
        at,
    )
    .map_err(db)?;
    Ok(())
}

/// Keeps the outcome OUT of command CMD at AT, for a duplicate (`urdr::req`).
pub(super) fn keep_outcome(
    tx: &urdr::Connection,
    cmd: &Cmd,
    out: &Outcome,
    at: u64,
) -> villa::Result<()> {
    urdr::req::keep(tx, STORE, cmd.actor, cmd.req, &encode(out)?, at).map_err(db)
}

/// The row operation that acknowledges the effect of KIND with PAYLOAD that has no ack.
pub(super) fn settle_op(kind: &str, payload: String) -> super::writer::RowOp {
    let kind = kind.to_string();
    super::store::row_op(move |tx| {
        let ids: Vec<i64> = {
            let mut st = tx
                .prepare(
                    "select effect_id from outbox where store = ?1 and kind = ?2 and payload = ?3 \
                     and state = 'pending'",
                )
                .map_err(db)?;
            st.query_map((STORE, &kind, &payload), |r| r.get(0))
                .map_err(db)?
                .collect::<Result<_, _>>()
                .map_err(db)?
        };
        for id in ids {
            urdr::outbox::ack(tx, id).map_err(db)?;
        }
        Ok(())
    })
}

impl Store {
    /// The store is the owner of `jobs` on BUS: registered at the instance and version it holds (a subscriber of
    /// the same place resumes, any other resyncs once), and every commit from now on publishes its change there, once it
    /// is made (data-flow design §3, §8.5).
    pub fn publish_to(&mut self, bus: straumr::Bus) {
        bus.register(
            straumr::StoreId::from(STORE),
            &self.instance_id(),
            self.version(),
        );
        self.bus_to(bus);
    }

    /// EV happens to job ID, as the command CMD. A duplicate of `(actor, req)` returns the first outcome. With EXPECT (the
    /// job's version the asker read), a job that has moved since is refused as a conflict. Anything else is
    /// [`Store::apply`].
    pub fn apply_as(
        &mut self,
        cmd: &Cmd,
        id: &str,
        expect: Option<u64>,
        ev: Event,
        ctx: &Ctx,
    ) -> villa::Result<Outcome> {
        self.apply_cmd(id, ev, ctx, Some(cmd), expect, None)
    }

    /// The effect E of job JOB was carried out: acknowledged. A second call changes nothing.
    pub fn settle(&mut self, job: &str, e: &Effect) -> villa::Result<()> {
        self.settle_row(kind_of(e), &encode(&(job, e))?)
    }

    /// The start of attempt ATTEMPT of job JOB on SITE was carried out (launched, or offered): acknowledged.
    pub fn settle_start(&mut self, job: &str, attempt: u32, site: &Site) -> villa::Result<()> {
        self.settle_row("start", &encode(&(job, attempt, site.name()))?)
    }

    /// The effect of KIND with PAYLOAD that has no ack, acknowledged.
    pub(super) fn settle_row(&mut self, kind: &str, payload: &str) -> villa::Result<()> {
        self.stage_op(settle_op(kind, payload.to_string()));
        Ok(())
    }

    /// The end of job ID is the work graph's to take, from AT on.
    pub fn keep_work_end(&mut self, id: &str, at: u64) -> villa::Result<()> {
        let payload = encode(&id)?;
        self.stage_op(super::store::row_op(move |tx| {
            urdr::outbox::put(
                tx,
                STORE,
                WORK_END,
                &payload,
                urdr::outbox::Delivery::AtLeastOnce,
                at,
            )
            .map_err(db)?;
            Ok(())
        }));
        Ok(())
    }

    /// The work graph answered for the end of job ID. A second call changes nothing.
    pub fn work_end_told(&mut self, id: &str) -> villa::Result<()> {
        self.settle_row(WORK_END, &encode(&id)?)
    }

    /// The jobs whose end the work graph has not answered for, oldest first.
    pub fn work_ends(&mut self) -> super::store::Later<Vec<String>> {
        self.later(|c| {
            urdr::outbox::pending(c, STORE)
                .unwrap_or_default()
                .iter()
                .filter(|e| e.kind == WORK_END)
                .filter_map(effect_of::<String>)
                .collect()
        })
    }

    /// The effects written and not yet acknowledged, oldest first.
    #[cfg(any(test, feature = "test-support"))]
    pub fn pending_effects(&self) -> Vec<urdr::outbox::Effect> {
        self.read_sync(|c| urdr::outbox::pending(c, STORE).unwrap_or_default())
    }

    /// What the last open found in the outbox: the at-least-once effects to hand out again and the at-most-once ones that
    /// are lost. Taken once.
    pub fn started(&mut self) -> urdr::outbox::Start {
        self.found.take().unwrap_or_default()
    }

    /// [`Store::started`], read as the job store's own effects: the effects to carry out again (job, effect), and the
    /// starts that may have run and never run again (job, attempt, site). Taken once. The end of a check is no effect of a
    /// job: the load reads those ([`super::check`]).
    pub fn replay(&mut self) -> Replay {
        let start = self.started();
        let effects = start
            .again
            .iter()
            // a check's end, a job's end for the work graph and an owed end are the job layer's to tell, not effects of a
            // job
            .filter(|e| {
                ![super::check::TOLD, WORK_END, super::owed::END_OWED].contains(&e.kind.as_str())
            })
            .filter_map(effect_of::<(String, Effect)>)
            .collect();
        let lost = start
            .lost
            .iter()
            .filter(|l| l.effect.kind == "start")
            .filter_map(|l| effect_of::<(String, u32, String)>(&l.effect))
            .collect();
        Replay { effects, lost }
    }
}

#[cfg(test)]
mod tests {
    use super::super::phase::{Phase, Site, Stop};
    use super::super::testkit::*;
    use super::*;

    fn cmd<'a>(actor: &'a str, req: &'a str) -> Cmd<'a> {
        Cmd { actor, req }
    }

    // [D] pure (a file)
    #[test]
    fn a_duplicate_command_returns_the_first_outcome_and_changes_nothing() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            s.submit(job("xj0", &[]), &ctx(100)).unwrap();
            let place = placed(Site::Runner("r1".into()), 1, 110);
            let first = s
                .apply_as(
                    &cmd("queue", "place/xj0/1"),
                    "xj0",
                    None,
                    place.clone(),
                    &ctx(110),
                )
                .unwrap();
            let v = s.version();
            let rev = s.rev("xj0");
            // the same request again: attempt 1 is not new any more, yet the answer is the first one
            let again = s
                .apply_as(
                    &cmd("queue", "place/xj0/1"),
                    "xj0",
                    None,
                    place.clone(),
                    &ctx(120),
                )
                .unwrap();
            assert_eq!(again, first);
            assert_eq!(s.version(), v, "a duplicate commits nothing");
            assert_eq!(s.rev("xj0"), rev);
            // another request is judged on its own: attempt 1 again is refused
            assert!(
                s.apply_as(&cmd("queue", "place/xj0/1b"), "xj0", None, place, &ctx(130))
                    .is_err()
            );
            // and the first answer survives a restart
            let mut back = reload(b, dir.path());
            let again = back
                .apply_as(
                    &cmd("queue", "place/xj0/1"),
                    "xj0",
                    None,
                    placed(Site::Local, 9, 200),
                    &ctx(200),
                )
                .unwrap();
            assert_eq!(again, first);
        })
        .unwrap();
    }

    // [D] pure (a file)
    #[test]
    fn a_command_on_a_job_that_moved_is_stale_and_another_jobs_change_is_not_staleness() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            s.submit(job("xj0", &[]), &ctx(100)).unwrap();
            s.submit(job("xj1", &[]), &ctx(100)).unwrap();
            let read = s.rev("xj0").expect("a version");
            // xj1 changes: the store's version moves, xj0's does not
            s.apply("xj1", placed(Site::Local, 1, 110), &ctx(110))
                .unwrap();
            let stop = Event::Stop(Stop {
                by: "you".into(),
                at: 120,
            });
            // xj0 changes under the asker
            s.apply("xj0", placed(Site::Runner("r1".into()), 1, 115), &ctx(115))
                .unwrap();
            let e = s
                .apply_as(&cmd("u", "r1"), "xj0", Some(read), stop.clone(), &ctx(120))
                .unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Conflict, "stale: {}", e.message());
            assert!(
                matches!(s.get("xj0").unwrap().phase, Phase::Starting { .. }),
                "nothing was written"
            );
            // read again: the same command goes through
            let now = s.rev("xj0");
            assert_ne!(now, Some(read));
            s.apply_as(&cmd("u", "r2"), "xj0", now, stop, &ctx(121))
                .unwrap();
            assert!(matches!(
                s.get("xj0").unwrap().phase,
                Phase::Stopping { .. }
            ));
        })
        .unwrap();
    }

    // [D] pure (a file)
    #[test]
    fn the_version_goes_up_by_one_per_commit_and_survives_a_restart() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            assert_eq!(s.version(), 0);
            s.submit(job("xj0", &[]), &ctx(100)).unwrap();
            assert_eq!(s.version(), 1);
            s.apply("xj0", placed(Site::Local, 1, 110), &ctx(110))
                .unwrap();
            assert_eq!(s.version(), 2);
            // a refused event commits nothing
            assert!(s.apply("xj0", Event::Started, &ctx(111)).is_ok());
            let v = s.version();
            assert!(s.apply("nope", Event::Accepted, &ctx(112)).is_err());
            assert_eq!(s.version(), v);
            drop(s);
            let s = reload(b, dir.path());
            assert_eq!(s.version(), v, "a durable counter");
        })
        .unwrap();
    }

    // [D] pure (a file)
    #[test]
    fn the_instance_is_made_with_the_file_and_kept() {
        saman::entry(|b2| {
            let one = tempfile::tempdir().unwrap();
            let two = tempfile::tempdir().unwrap();
            let a = store(b2, one.path());
            let b = store(b2, two.path());
            assert!(!a.instance_id().is_empty());
            assert_ne!(a.instance_id(), b.instance_id(), "each file has its own");
            let id = a.instance_id();
            drop(a);
            assert_eq!(
                reload(b2, one.path()).instance_id(),
                id,
                "kept in the database"
            );
        })
        .unwrap();
    }

    /// The jobs' changes a subscription following from `start` has now: (version, job ids).
    fn heard(sub: &mut straumr::Subscription) -> Vec<(u64, Vec<String>)> {
        std::iter::from_fn(|| sub.try_next())
            .filter_map(|d| match d {
                straumr::Delivery::Change(c) => {
                    Some((c.version, c.delta.entities().map(str::to_string).collect()))
                }
                straumr::Delivery::Resync(_) => None,
            })
            .collect()
    }

    // [D] pure (a file): every commit publishes its change on the bus once it is made, naming the jobs it wrote and the
    // store's own version, and a refusal publishes none; the end of xj0 wakes xj1 in the same commit, so it is one version
    #[test]
    fn each_commit_publishes_its_change_and_a_refusal_publishes_none() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            let bus = straumr::Bus::new(straumr::Limits::default());
            s.publish_to(bus.clone());
            let mut sub = bus.subscribe([straumr::Cursor {
                store: straumr::StoreId::from(STORE),
                instance_id: s.instance_id(),
                version: 0,
            }]);
            s.submit(job("xj0", &[]), &ctx(100)).unwrap();
            assert_eq!(heard(&mut sub), vec![(1, vec!["xj0".to_string()])]);
            s.submit(job("xj1", &["xj0"]), &ctx(100)).unwrap();
            assert_eq!(heard(&mut sub), vec![(2, vec!["xj1".to_string()])]);
            assert!(s.apply("nope", Event::Accepted, &ctx(105)).is_err());
            assert!(heard(&mut sub).is_empty(), "a refusal publishes nothing");
            s.apply("xj0", placed(Site::Local, 1, 110), &ctx(110))
                .unwrap();
            assert_eq!(heard(&mut sub), vec![(3, vec!["xj0".to_string()])]);
            s.apply("xj0", Event::verdict(forseti::Verdict::Pass), &ctx(120))
                .unwrap();
            assert_eq!(s.version(), 4, "the bus carries the store's own version");
            let got = heard(&mut sub);
            assert_eq!(
                got.len(),
                1,
                "the end and the wake it causes are one change"
            );
            assert_eq!(got[0].0, 4);
            assert!(got[0].1.contains(&"xj0".to_string()));
        })
        .unwrap();
    }

    // [D] pure (a file): a store connected to a bus after a restart is registered at its own version: a cursor at that
    // version resumes, one behind it resyncs once
    #[test]
    fn a_store_connected_after_a_restart_registers_at_its_version() {
        saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        s.submit(job("xj0", &[]), &ctx(100)).unwrap();
        s.submit(job("xj1", &[]), &ctx(100)).unwrap();
        let (instance, v) = (s.instance_id(), s.version());
        drop(s);
        let mut s = reload(b, dir.path());
        let bus = straumr::Bus::new(straumr::Limits::default());
        s.publish_to(bus.clone());
        let at = |version| straumr::Cursor {
            store: straumr::StoreId::from(STORE),
            instance_id: instance.clone(),
            version,
        };
        let (mut caught_up, mut behind) = (bus.subscribe([at(v)]), bus.subscribe([at(v - 1)]));
        assert!(caught_up.try_next().is_none(), "it resumes");
        assert!(matches!(
            behind.try_next(),
            Some(straumr::Delivery::Resync(r)) if r.reason == straumr::Reason::Behind && r.head.version == v
        ));
        s.apply("xj0", placed(Site::Local, 1, 110), &ctx(110))
            .unwrap();
        assert_eq!(
            heard(&mut caught_up),
            vec![(v + 1, vec!["xj0".to_string()])]
        );
    }).unwrap();
    }

    // [D] pure (a file): the effects are rows written with the change, acknowledged after they are carried out
    #[test]
    fn an_effect_is_a_row_with_its_change_and_is_settled_after_it_ran() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(b, dir.path());
            s.submit(job("xj0", &[]), &ctx(100)).unwrap();
            s.apply("xj0", placed(Site::Runner("r1".into()), 1, 110), &ctx(110))
                .unwrap();
            s.apply("xj0", Event::Accepted, &ctx(111)).unwrap();
            let fx = s
                .apply(
                    "xj0",
                    Event::Stop(Stop {
                        by: "you".into(),
                        at: 120,
                    }),
                    &ctx(120),
                )
                .unwrap();
            assert!(fx.iter().any(|(_, e)| matches!(e, Effect::Cancel { .. })));
            let kinds: Vec<String> = s.pending_effects().into_iter().map(|e| e.kind).collect();
            assert!(kinds.contains(&"cancel".to_string()), "{kinds:?}");
            for (job, e) in &fx {
                s.settle(job, e).unwrap();
                s.settle(job, e).unwrap();
            }
            assert!(
                !s.pending_effects().iter().any(|e| e.kind == "cancel"),
                "settled: not handed out again"
            );
        })
        .unwrap();
    }

    // [D] pure (a file): the restart story of an effect: a start that has no ack may have run, and is lost, once
    #[test]
    fn a_placing_without_an_ack_is_a_lost_start_after_a_restart_and_a_cancel_is_handed_out_again() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            {
                let mut s = store(b, dir.path());
                s.submit(job("xj0", &[]), &ctx(100)).unwrap();
                s.apply("xj0", placed(Site::Local, 1, 110), &ctx(110))
                    .unwrap();
                s.submit(job("xj1", &[]), &ctx(100)).unwrap();
                s.apply("xj1", placed(Site::Runner("r1".into()), 1, 110), &ctx(110))
                    .unwrap();
                s.apply(
                    "xj1",
                    Event::Stop(Stop {
                        by: "you".into(),
                        at: 120,
                    }),
                    &ctx(120),
                )
                .unwrap();
            }
            let mut back = reload(b, dir.path());
            let start = back.started();
            let lost: Vec<String> = start.lost.iter().map(|l| l.effect.kind.clone()).collect();
            assert_eq!(lost, vec!["start".to_string(), "start".to_string()]);
            assert!(start.again.iter().any(|e| e.kind == "cancel"));
            // taken once, and a third open finds the lost ones marked
            assert_eq!(back.started(), urdr::outbox::Start::default());
            let mut third = reload(b, dir.path());
            assert!(third.started().lost.is_empty());
        })
        .unwrap();
    }
}

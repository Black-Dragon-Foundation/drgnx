//! The job store's door and its one publish point (runners rebuild, item 9; data-flow design §3, §8):
//!
//! - **Commands.** Every command that changes a job carries `(actor, req)` ([`Cmd`]): a duplicate (a replayed frame, a
//!   resent request) returns the first outcome and changes nothing. A command that names the version of the job it read
//!   is refused as stale when the job has moved ([`Store::apply_as`]); staleness is per entity, never per store.
//! - **One publish point.** Each commit goes through one place, which bumps the store's durable version, writes the
//!   effects the change causes to the outbox ([`urdr::outbox`]) in the same transaction, and produces the one
//!   [`Change`] `(store, instance_id, version)` after the commit. The change bus connects to [`Store::take_changes`].
//! - **The instance.** `instance_id` is kept in the database (`meta`), made when the file is made: a copy or a restore
//!   that keeps it is detected by the bus's cursors, not here.

use super::phase::Site;
use super::store::{Store, db, decode, encode};
use super::transition::{Ctx, Effect, Event};
use serde::{Deserialize, Serialize};

/// The store's name in a [`Change`].
pub const STORE: &str = "jobs";

/// Who asks, and which request: a duplicate of `(actor, req)` returns the first outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cmd<'a> {
    pub actor: &'a str,
    pub req: &'a str,
}

/// What a command did, kept with its `(actor, req)` for a duplicate: the effects it caused and the store's version
/// after it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub effects: Vec<(String, Effect)>,
    pub version: u64,
}

/// What a start of the store finds in its outbox ([`Store::replay`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Replay {
    /// The effects written and never acknowledged: carried out again, each idempotent.
    pub effects: Vec<(String, Effect)>,
    /// The starts (job, attempt, site) written and never acknowledged: they may have run, and are never run again.
    pub lost: Vec<(String, u32, String)>,
}

/// One commit as the bus carries it: which store, which instance of it, which version, and the entities it wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub store: &'static str,
    pub instance_id: String,
    pub version: u64,
    pub entities: Vec<String>,
}

/// The commits not yet taken ([`Store::take_changes`]), and the one door a subscriber hears them by: the store's version
/// after each commit, sent once the commit is made ([`Store::subscribe`]). A watch, so a subscriber that is slow reads the
/// latest version and a commit never waits for it; it reads the store for what changed.
#[derive(Default)]
pub struct Changes {
    list: Vec<Change>,
    tx: Option<tokio::sync::watch::Sender<u64>>,
}

impl Changes {
    fn push(&mut self, c: Change) {
        if let Some(tx) = &self.tx {
            tx.send_replace(c.version);
        }
        self.list.push(c);
    }
}

/// The store's version after one more commit (in the commit's own transaction TX).
fn bump(tx: &urdr::Connection) -> villa::Result<u64> {
    tx.execute(
        "insert into job_meta(key, value) values ('version', '1') \
         on conflict(key) do update set value = cast(value as integer) + 1",
        [],
    )
    .map_err(db)?;
    Ok(version_of(tx))
}

/// The one publish point: commits TX, which wrote the jobs IDS, and queues the one [`Change`] on CHANGES (the store's
/// own list, [`Store::take_changes`]; a field, so the transaction that borrows the connection can be passed with it).
/// With IDS, the store's version goes up by one first and INSIDE (the commit's own rows that carry the version, such as
/// a command's kept outcome) is run with it, in the same transaction. With none, nothing is bumped or published and
/// INSIDE sees the current version. Returns the version.
pub(super) fn commit(
    changes: &mut Changes,
    tx: urdr::Transaction<'_>,
    ids: &[String],
    inside: impl FnOnce(&urdr::Connection, u64) -> villa::Result<()>,
) -> villa::Result<u64> {
    let version = if ids.is_empty() {
        version_of(&tx)
    } else {
        bump(&tx)?
    };
    inside(&tx, version)?;
    let instance_id = instance_of(&tx);
    tx.commit().map_err(db)?;
    if !ids.is_empty() {
        changes.push(Change {
            store: STORE,
            instance_id,
            version,
            entities: ids.to_vec(),
        });
    }
    Ok(version)
}

/// The store's instance as C sees it.
fn instance_of(c: &urdr::Connection) -> String {
    c.query_row(
        "select value from job_meta where key = 'instance'",
        [],
        |r| r.get(0),
    )
    .unwrap_or_default()
}

/// The store's version as TX sees it.
pub(super) fn version_of(tx: &urdr::Connection) -> u64 {
    tx.query_row(
        "select cast(value as integer) from job_meta where key = 'version'",
        [],
        |r| r.get::<_, i64>(0),
    )
    .map_or(0, |v| v.max(0) as u64)
}

/// What an effect is called in the outbox.
fn kind_of(e: &Effect) -> &'static str {
    match e {
        Effect::Cancel { .. } => "cancel",
        Effect::Kill => "kill",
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

/// Keeps the outcome OUT of command CMD, for a duplicate.
pub(super) fn keep_outcome(tx: &urdr::Connection, cmd: &Cmd, out: &Outcome) -> villa::Result<()> {
    tx.execute(
        "insert or ignore into job_cmd(actor, req, body) values (?1, ?2, ?3)",
        (cmd.actor, cmd.req, encode(out)?),
    )
    .map_err(db)?;
    Ok(())
}

impl Store {
    /// The first outcome of command CMD, when it was made before.
    pub(super) fn outcome_of(&self, cmd: &Cmd) -> Option<Outcome> {
        let body: String = self
            .c
            .query_row(
                "select body from job_cmd where actor = ?1 and req = ?2",
                [cmd.actor, cmd.req],
                |r| r.get(0),
            )
            .ok()?;
        decode(&body).ok()
    }

    /// This store's instance: made with the file, never changes.
    pub fn instance_id(&self) -> String {
        instance_of(&self.c)
    }

    /// The store's version: one more for every commit, durable.
    pub fn version(&self) -> u64 {
        version_of(&self.c)
    }

    /// Job ID's own version: one more for every change to it.
    pub fn rev(&self, id: &str) -> Option<u64> {
        self.c
            .query_row("select rev from job where id = ?1", [id], |r| {
                r.get::<_, i64>(0)
            })
            .ok()
            .map(|v| v.max(0) as u64)
    }

    /// The changes committed since the last call, in order; each is published once, after its commit.
    pub fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes.list)
    }

    /// Every commit from now on sends the store's version on TX, once it is made: the publish point's one subscriber door
    /// (data-flow design §8.5; the change bus takes this place when it lands).
    pub fn publish_to(&mut self, tx: tokio::sync::watch::Sender<u64>) {
        self.changes.tx = Some(tx);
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
        let ids: Vec<i64> = {
            let mut st = self
                .c
                .prepare(
                    "select effect_id from outbox where store = ?1 and kind = ?2 and payload = ?3 \
                     and state = 'pending'",
                )
                .map_err(db)?;
            st.query_map((STORE, kind, payload), |r| r.get(0))
                .map_err(db)?
                .collect::<Result<_, _>>()
                .map_err(db)?
        };
        for id in ids {
            urdr::outbox::ack(&self.c, id).map_err(db)?;
        }
        Ok(())
    }

    /// The effects written and not yet acknowledged, oldest first.
    pub fn pending_effects(&self) -> Vec<urdr::outbox::Effect> {
        urdr::outbox::pending(&self.c, STORE).unwrap_or_default()
    }

    /// What the last open found in the outbox: the at-least-once effects to hand out again and the at-most-once ones that
    /// are lost. Taken once.
    pub fn started(&mut self) -> urdr::outbox::Start {
        self.found.take().unwrap_or_default()
    }

    /// [`Store::started`], read as the job store's own effects: the effects to carry out again (job, effect), and the
    /// starts that may have run and never run again (job, attempt, site). Taken once.
    pub fn replay(&mut self) -> Replay {
        let start = self.started();
        let effects = start
            .again
            .iter()
            .filter_map(|e| decode::<(String, Effect)>(&e.payload).ok())
            .collect();
        let lost = start
            .lost
            .iter()
            .filter(|l| l.effect.kind == "start")
            .filter_map(|l| decode::<(String, u32, String)>(&l.effect.payload).ok())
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
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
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
        let mut back = reload(dir.path());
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
    }

    // [D] pure (a file)
    #[test]
    fn a_command_on_a_job_that_moved_is_stale_and_another_jobs_change_is_not_staleness() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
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
            matches!(s.get("xj0").unwrap().phase, Phase::Offered { .. }),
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
    }

    // [D] pure (a file)
    #[test]
    fn the_version_goes_up_by_one_per_commit_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
        assert_eq!(s.version(), 0);
        s.submit(job("xj0", &[]), &ctx(100)).unwrap();
        assert_eq!(s.version(), 1);
        s.apply("xj0", placed(Site::Local, 1, 110), &ctx(110))
            .unwrap();
        assert_eq!(s.version(), 2);
        // a refused event commits nothing
        assert!(s.apply("xj0", Event::Accepted, &ctx(111)).is_ok());
        let v = s.version();
        assert!(s.apply("nope", Event::Accepted, &ctx(112)).is_err());
        assert_eq!(s.version(), v);
        drop(s);
        let s = reload(dir.path());
        assert_eq!(s.version(), v, "a durable counter");
    }

    // [D] pure (a file)
    #[test]
    fn the_instance_is_made_with_the_file_and_kept() {
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        let a = store(one.path());
        let b = store(two.path());
        assert!(!a.instance_id().is_empty());
        assert_ne!(a.instance_id(), b.instance_id(), "each file has its own");
        let id = a.instance_id();
        drop(a);
        assert_eq!(reload(one.path()).instance_id(), id, "kept in the database");
    }

    // [D] pure (a file): one change per commit, after it, naming the entities it wrote
    #[test]
    fn each_commit_publishes_one_change_and_a_refusal_publishes_none() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
        s.submit(job("xj0", &[]), &ctx(100)).unwrap();
        s.submit(job("xj1", &["xj0"]), &ctx(100)).unwrap();
        assert!(s.apply("nope", Event::Accepted, &ctx(105)).is_err());
        s.apply("xj0", placed(Site::Local, 1, 110), &ctx(110))
            .unwrap();
        s.apply("xj0", Event::Verdict(forseti::Verdict::Pass), &ctx(120))
            .unwrap();
        let ch = s.take_changes();
        let id = s.instance_id();
        assert_eq!(
            ch.iter().map(|c| c.version).collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        assert!(ch.iter().all(|c| c.store == STORE && c.instance_id == id));
        // the end of xj0 woke xj1 in the same commit: the change names both
        let last = ch.last().unwrap();
        assert_eq!(last.entities, vec!["xj0".to_string(), "xj1".to_string()]);
        assert!(s.take_changes().is_empty(), "each is published once");
    }

    // [D] pure (a file): the effects are rows written with the change, acknowledged after they are carried out
    #[test]
    fn an_effect_is_a_row_with_its_change_and_is_settled_after_it_ran() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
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
    }

    // [D] pure (a file): the restart story of an effect: a start that has no ack may have run, and is lost, once
    #[test]
    fn a_placing_without_an_ack_is_a_lost_start_after_a_restart_and_a_cancel_is_handed_out_again() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = store(dir.path());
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
        let mut back = reload(dir.path());
        let start = back.started();
        let lost: Vec<String> = start.lost.iter().map(|l| l.effect.kind.clone()).collect();
        assert_eq!(lost, vec!["start".to_string(), "start".to_string()]);
        assert!(start.again.iter().any(|e| e.kind == "cancel"));
        // taken once, and a third open finds the lost ones marked
        assert_eq!(back.started(), urdr::outbox::Start::default());
        let mut third = reload(dir.path());
        assert!(third.started().lost.is_empty());
    }
}

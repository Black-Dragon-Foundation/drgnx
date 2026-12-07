//! The artifacts: which exist, where, and which job builds one. They are the job store's (`job_artifact`, one row per
//! project, key and role): where an artifact is comes from the runners' presence and its builder's phase
//! ([`Store::artifact`]), and nothing here keeps a copy. These are the queue's rules over those rows, run under the
//! queue's lock.
//!
//! - **Projects.** An artifact is its project's: a consumer finds, waits for or builds only its own project's, whatever
//!   the key (the runner keeps `<project>@<role>@<kind>@<key>`). The build job's id names the project too.
//!
//! - **One build per key.** [`want`] answers from the store: present, building (the consumer waits through `needs`),
//!   or create (the caller makes the job, and names it among the jobs entering until the store has it). Two consumers
//!   of one key never make two jobs: the second finds the first's row with its builder live or entering.
//! - **Roles.** The role is not in the key. A `gate` consumer takes only a `gate` build, so a build an author's run made
//!   (from a tip pack) never serves a gate; a miss makes a gate build of the same key. An `author` consumer takes
//!   either, preferring the gate's ([`super::job::serving`]). An artifact job takes its consumer's role, so it builds
//!   in that role's folder.
//! - **A failed or cancelled build** is absent at once (its builder ended without a pass), and its consumers end as
//!   infra through `needs` ([`failure_text`]); a restart ends the builds the hub lost with it the same way.

use std::collections::BTreeSet;

use forseti::{ArtifactKey, ArtifactUse, JobId, ProjectId, Role};

use super::job::{Artifact, ArtifactRow, Store, serving};

/// What a consumer's lookup found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Want {
    /// The artifact exists on RUNNER, built in ROLE.
    Present { runner: String, role: Role },
    /// A job is building it: the consumer needs that job.
    Building { job: JobId },
    /// None exists and none is building: the caller makes this job, and the consumer needs it.
    Create { job: JobId },
}

/// The text a consumer of a failed artifact ends with (`infra: …` is added where the verdict is shown).
pub fn failure_text(kind: &str, key: &ArtifactKey, job: &JobId) -> String {
    format!("artifact {kind} {} failed (job {job})", short(key))
}

/// The first 12 digits of a key, as every message shows it.
pub fn short(key: &ArtifactKey) -> &str {
    &key.0[..key.0.len().min(12)]
}

/// The id of the job that builds PROJECT's KEY in ROLE: one per `(project, key, role)`, so a restart finds it again.
/// Letters and digits only: a runner refuses any other job id (`serve`'s offer).
pub fn job_id(project: &ProjectId, key: &ArtifactKey, role: Role) -> JobId {
    let p: String = project
        .0
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    JobId(format!("art{}{}{p}", short(key), role.name()))
}

fn warn(e: &villa::Error) {
    tracing::warn!("runners: an artifact's row: {}", e.message());
}

/// The artifact of use U for a consumer of ROLE in PROJECT at NOW. ENTERING are the jobs made but not yet in the store
/// (a build claimed a moment ago is building). A present one's last use is NOW; a create claims the row.
pub fn want(
    store: &mut Store,
    entering: &BTreeSet<String>,
    u: &ArtifactUse,
    project: &ProjectId,
    role: Role,
    now: u64,
) -> Want {
    let key = &u.key;
    let p = project.0.as_str();
    if let Some((runner, built)) = store.present(p, &key.0, role) {
        if let Some(mut row) = store.artifact_row(p, &key.0, built) {
            row.last_used = now;
            if let Err(e) = store.put_artifact(&row) {
                warn(&e);
            }
        }
        return Want::Present {
            runner,
            role: built,
        };
    }
    for r in serving(role) {
        let Some(row) = store.artifact_row(p, &key.0, *r) else {
            continue;
        };
        if entering.contains(&row.builder)
            || matches!(store.artifact(p, &key.0, *r), Artifact::Building(_))
        {
            return Want::Building {
                job: JobId(row.builder),
            };
        }
    }
    // the lookup above and this claim are one step under the queue's lock
    let job = job_id(project, key, role);
    let pins = store
        .artifact_row(p, &key.0, role)
        .map(|r| r.pins)
        .unwrap_or_default();
    let row = ArtifactRow {
        key: key.0.clone(),
        role,
        project: project.0.clone(),
        kind: u.kind.clone(),
        use_: u.use_.clone(),
        size: 0,
        builder: job.0.clone(),
        pins,
        last_used: now,
    };
    if let Err(e) = store.put_artifact(&row) {
        warn(&e);
    }
    Want::Create { job }
}

/// The rows of the artifacts that exist or are being built, with where each is (a failed or evicted one is absent and
/// left out).
pub fn listed(store: &Store) -> Vec<(ArtifactRow, Artifact)> {
    store
        .artifact_rows()
        .into_iter()
        .map(|r| {
            let at = store.artifact(&r.project, &r.key, r.role);
            (r, at)
        })
        .filter(|(_, at)| *at != Artifact::Absent)
        .collect()
}

/// Keeps KEY for WHY (ON; a task's open evidence, the user's pin), or lets go of that pin: the guard never removes a
/// pinned key.
pub fn pin(store: &mut Store, key: &str, why: &str, on: bool) {
    for mut row in store.artifact_rows().into_iter().filter(|r| r.key == key) {
        let changed = if on {
            row.pins.insert(why.to_string())
        } else {
            row.pins.remove(why)
        };
        if changed && let Err(e) = store.put_artifact(&row) {
            warn(&e);
        }
    }
}

/// Lets go of every pin whose reason IS says is gone; how many went.
pub fn unpin_where(store: &mut Store, is: impl Fn(&str) -> bool) -> u32 {
    let mut n = 0;
    for mut row in store.artifact_rows() {
        let before = row.pins.len();
        row.pins.retain(|w| !is(w));
        if row.pins.len() == before {
            continue;
        }
        n += (before - row.pins.len()) as u32;
        if let Err(e) = store.put_artifact(&row) {
            warn(&e);
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runners::job::testkit::{ctx, job, store};
    use crate::runners::job::{Event, Kind, Site};
    use forseti::Verdict;

    fn key(c: char) -> ArtifactKey {
        ArtifactKey(c.to_string().repeat(64))
    }

    fn pid() -> ProjectId {
        ProjectId::default()
    }

    fn use_of(c: char, kind: &str, use_: &str) -> ArtifactUse {
        ArtifactUse {
            name: format!("a-{c}"),
            kind: kind.into(),
            use_: use_.into(),
            at: None,
            key: key(c),
            route: None,
            build: None,
        }
    }

    /// A command artifact read-only.
    fn cmd(c: char) -> ArtifactUse {
        use_of(c, "command", "ro")
    }

    fn img(c: char) -> ArtifactUse {
        use_of(c, "image", "image")
    }

    fn pins_of(s: &Store, c: char) -> BTreeSet<String> {
        s.artifact_row(&pid().0, &key(c).0, Role::Author)
            .unwrap()
            .pins
    }

    /// Build job JOB of KEY in ROLE enters the store and runs on RUNNER to VERDICT.
    fn ran(s: &mut Store, job_: &JobId, key: &ArtifactKey, role: Role, runner: &str, v: Verdict) {
        let mut b = job(&job_.0, &[]);
        b.kind = Kind::Build;
        b.builds = Some(key.0.clone());
        b.spec.role = role;
        s.submit(b, &ctx(100)).unwrap();
        let site = Site::Runner(runner.into());
        let placed = Event::Placed {
            site,
            attempt: 1,
            room: None,
        };
        s.apply(&job_.0, placed, &ctx(101)).unwrap();
        s.apply(&job_.0, Event::Accepted, &ctx(101)).unwrap();
        s.apply(&job_.0, Event::verdict(v), &ctx(102)).unwrap();
    }

    fn none() -> BTreeSet<String> {
        BTreeSet::new()
    }

    // [D] pure (temp runtime.db): the second consumer of a key finds the first's claim and waits for its job
    #[test]
    fn two_submits_of_one_key_make_one_job() {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(t.path());
        let first = want(&mut s, &none(), &cmd('a'), &pid(), Role::Author, 1);
        let Want::Create { job } = first else {
            panic!("{first:?}")
        };
        let entering = BTreeSet::from([job.0.clone()]);
        let second = want(&mut s, &entering, &cmd('a'), &pid(), Role::Author, 2);
        assert_eq!(second, Want::Building { job });
        assert_eq!(s.artifact_rows().len(), 1);
    }

    // [D] pure (temp runtime.db): a present artifact is where its build ran, and a use of it is its last use
    #[test]
    fn a_present_artifact_gives_affinity() {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(t.path());
        let Want::Create { job } = want(&mut s, &none(), &img('a'), &pid(), Role::Author, 1) else {
            panic!()
        };
        ran(&mut s, &job, &key('a'), Role::Author, "r2", Verdict::Pass);
        let w = want(&mut s, &none(), &img('a'), &pid(), Role::Author, 11);
        assert_eq!(
            w,
            Want::Present {
                runner: "r2".into(),
                role: Role::Author
            }
        );
        assert_eq!(
            s.artifact_row(&pid().0, &key('a').0, Role::Author)
                .unwrap()
                .last_used,
            11
        );
        assert!(s.present(&pid().0, &key('b').0, Role::Author).is_none());
    }

    // [D] pure (temp runtime.db): a build that fails is absent at once, so the next consumer builds again
    #[test]
    fn a_failed_artifact_fails_its_waiters_as_infra() {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(t.path());
        let Want::Create { job } = want(&mut s, &none(), &cmd('a'), &pid(), Role::Author, 1) else {
            panic!()
        };
        ran(&mut s, &job, &key('a'), Role::Author, "r1", Verdict::Red);
        assert!(listed(&s).is_empty());
        assert!(matches!(
            want(&mut s, &none(), &cmd('a'), &pid(), Role::Author, 6),
            Want::Create { .. }
        ));
        assert_eq!(
            failure_text("command", &key('a'), &job),
            format!("artifact command aaaaaaaaaaaa failed (job {job})")
        );
    }

    // [D] pure (temp runtime.db): a cancelled build (the job ended without a pass) is a failed one
    #[test]
    fn a_cancelled_artifact_job_fails_its_waiters_as_infra() {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(t.path());
        let Want::Create { job } = want(&mut s, &none(), &img('c'), &pid(), Role::Gate, 1) else {
            panic!()
        };
        ran(
            &mut s,
            &job,
            &key('c'),
            Role::Gate,
            "r1",
            Verdict::Cancelled,
        );
        assert!(listed(&s).is_empty(), "a cancelled build is no artifact");
    }

    // [D] pure (temp runtime.db; Review Focus 1, 2): a claim whose job never reached the store (the hub stopped in
    // between) builds nothing: the next consumer claims it again; a live builder is waited for
    #[test]
    fn a_claim_without_its_job_is_claimed_again() {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(t.path());
        let Want::Create { job: dead } = want(&mut s, &none(), &cmd('b'), &pid(), Role::Author, 1)
        else {
            panic!()
        };
        assert_eq!(
            want(&mut s, &none(), &cmd('b'), &pid(), Role::Author, 2),
            Want::Create { job: dead }
        );
        let Want::Create { job: live } = want(&mut s, &none(), &cmd('a'), &pid(), Role::Author, 1)
        else {
            panic!()
        };
        let mut b = job(&live.0, &[]);
        b.kind = Kind::Build;
        s.submit(b, &ctx(100)).unwrap();
        assert_eq!(
            want(&mut s, &none(), &cmd('a'), &pid(), Role::Author, 2),
            Want::Building { job: live }
        );
    }

    // [D] pure (temp runtime.db): an author's build never serves a gate; a gate rebuilds under its own role
    #[test]
    fn a_gate_rebuilds_an_artifact_an_author_run_built() {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(t.path());
        let Want::Create { job } = want(&mut s, &none(), &cmd('a'), &pid(), Role::Author, 1) else {
            panic!()
        };
        ran(&mut s, &job, &key('a'), Role::Author, "r1", Verdict::Pass);
        let gate = want(&mut s, &none(), &cmd('a'), &pid(), Role::Gate, 3);
        let Want::Create { job: gate_job } = gate else {
            panic!("a gate reused an author's build: {gate:?}")
        };
        assert_eq!(gate_job, job_id(&pid(), &key('a'), Role::Gate));
        assert_ne!(gate_job, job);
    }

    // [D] pure: the build job's id is letters and digits, as every id a runner accepts (a hyphen is refused at the offer)
    #[test]
    fn an_artifact_job_id_is_letters_and_digits() {
        for role in [Role::Gate, Role::Author] {
            let id = job_id(&ProjectId("paa741e826017".into()), &key('a'), role).0;
            assert!(id.bytes().all(|b| b.is_ascii_alphanumeric()), "{id}");
        }
    }

    // [D] pure (temp runtime.db; the 7 red fixture rows, 2026-11-30): one key in two projects is two artifacts. The
    // second project's consumer neither waits for the first's build nor takes its present artifact: it makes its own
    // build job, with an id of its own
    #[test]
    fn two_projects_of_one_key_make_two_builds() {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(t.path());
        let (old, new) = (ProjectId("pold".into()), ProjectId("pnew".into()));
        let Want::Create { job: first } = want(&mut s, &none(), &img('a'), &old, Role::Author, 1)
        else {
            panic!()
        };
        let entering = BTreeSet::from([first.0.clone()]);
        let second = want(&mut s, &entering, &img('a'), &new, Role::Author, 2);
        let Want::Create { job: own } = second else {
            panic!("pnew took pold's build: {second:?}")
        };
        assert_ne!(own, first, "one build job id for two projects");
        assert_eq!(s.artifact_rows().len(), 2);
        // pold's build passes on r1: still nothing of pnew's is present
        ran(&mut s, &first, &key('a'), Role::Author, "r1", Verdict::Pass);
        s.committed("r1", "pold", &key('a').0, Role::Author)
            .unwrap();
        assert!(s.present("pnew", &key('a').0, Role::Author).is_none());
        let rows: Vec<_> = listed(&s).into_iter().map(|(r, _)| r.project).collect();
        assert_eq!(rows, vec!["pold".to_string()], "only pold's is present");
    }

    // [D] pure (temp runtime.db): an author's run takes a gate build, preferring it
    #[test]
    fn an_author_run_reuses_a_gate_build() {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(t.path());
        let Want::Create { job } = want(&mut s, &none(), &cmd('a'), &pid(), Role::Gate, 1) else {
            panic!()
        };
        ran(&mut s, &job, &key('a'), Role::Gate, "r1", Verdict::Pass);
        assert_eq!(
            want(&mut s, &none(), &cmd('a'), &pid(), Role::Author, 3),
            Want::Present {
                runner: "r1".into(),
                role: Role::Gate
            }
        );
    }

    // [D] pure (temp runtime.db): two gate consumers of one key share one gate job
    #[test]
    fn two_gate_consumers_of_one_key_make_one_gate_job() {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(t.path());
        let a = want(&mut s, &none(), &cmd('a'), &pid(), Role::Gate, 1);
        let Want::Create { job } = a else { panic!() };
        let entering = BTreeSet::from([job.0.clone()]);
        let b = want(&mut s, &entering, &cmd('a'), &pid(), Role::Gate, 2);
        assert_eq!(b, Want::Building { job });
    }

    // [D] pure (temp runtime.db): pins keep a key, and a retired reason lets go of its pins only
    #[test]
    fn pins_keep_a_key() {
        let t = tempfile::tempdir().unwrap();
        let mut s = store(t.path());
        let Want::Create { job } = want(&mut s, &none(), &cmd('a'), &pid(), Role::Author, 1) else {
            panic!()
        };
        ran(&mut s, &job, &key('a'), Role::Author, "r1", Verdict::Pass);
        pin(&mut s, &key('a').0, "task t1", true);
        pin(&mut s, &key('a').0, "user", true);
        assert!(pins_of(&s, 'a').contains("task t1"));
        pin(&mut s, &key('a').0, "task t1", false);
        assert_eq!(pins_of(&s, 'a'), BTreeSet::from(["user".to_string()]));
        assert_eq!(unpin_where(&mut s, |w| w == "user"), 1);
        assert!(pins_of(&s, 'a').is_empty());
    }
}

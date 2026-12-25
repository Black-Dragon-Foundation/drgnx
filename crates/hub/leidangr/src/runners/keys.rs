//! Job keys (docs/guide/runners.md, "Keys"; design §6.6): how the user's keys reach a job without touching disk.
//!
//! - **The handover:** the hub asks with the event `runners/need-keys {names}`; the editor answers only from a command
//!   the user runs (`runners/keys`). [`Keys`] holds them as `bifrost::Keys` does: `SecretString`s in memory, never
//!   `Debug`, `Clone` or `Serialize`, zeroed on drop.
//! - **Who may name one:** only a key on the project's `runners.job-keys` list ([`on_the_project_list`]), and a
//!   session only through the matrix's `job.keys`.
//! - **Sending:** [`send`], after the attempt's `started`, only where the runner's trust allows it ([`trust_ok`]:
//!   never `shared`; `my-cloud` only the keys on its list), one `key` frame per key. Each is recorded as `key_sent`
//!   (`job`, `attempt`, `key`, `runner`, `at`), the fact the hub knows for sure; a runner's `key-use` frames become
//!   `key_use`, labelled runner-reported.
//! - **In the jobs service** ([`Keys::leased`]) no key is held: a value is leased from the hub for one key of one job
//!   ([`super::leases`]), and only for a runner that may have it.

use super::leases::Leases;
use crate::port::{LeaseAsk, SecretLease};
use forseti::{JobTrust, RunnerTrust};
use hofr::{Frame, JobRef, Key, KeyValue};
use runstav::methods::runners::{AuditKind, AuditRow, KeyNames, KeyPurpose};
use runstav::types::KeyName;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, OnceLock};

/// How many audit rows the hub keeps in memory (the graph keeps them all).
const AUDIT_KEPT: usize = 10_000;

/// What the hub tells the user's connections: an event's name and its data.
type Tell = Box<dyn Fn(&str, Value) + Send + Sync>;
/// Where an audit row is written for good (the graph).
type Sink = Box<dyn Fn(&AuditRow) + Send + Sync>;

/// Asks the hub for a lease; the answer comes back through [`Keys::leases`].
type Lease = Box<dyn Fn(SecretLease) + Send + Sync>;

/// Where the values are.
enum Holds {
    /// Here, by name: the hub.
    Own(BTreeMap<String, SecretString>),
    /// At the hub: the jobs service.
    Leased(Leases),
}

/// What there is of one key for one job.
pub enum Look {
    Here(SecretString),
    /// The job does not get it, and why.
    Refused(String),
    Missing,
}

/// Why [`Keys::wait_for`] has no value.
#[derive(Debug, PartialEq, Eq)]
pub enum Undelivered {
    /// The wait ran out.
    Late(stund::Elapsed),
    Refused(String),
}

impl From<stund::Elapsed> for Undelivered {
    fn from(e: stund::Elapsed) -> Undelivered {
        Undelivered::Late(e)
    }
}

/// The job keys the hub holds, and the audit of where they went.
pub struct Keys {
    holds: Mutex<Holds>,
    audit: Mutex<VecDeque<AuditRow>>,
    tell: OnceLock<Tell>,
    sink: OnceLock<Sink>,
    lease: OnceLock<Lease>,
    /// Woken by every [`Keys::take`] and each change of the leases: a job on this machine waiting for a key
    /// ([`Keys::wait_for`]).
    came: tokio::sync::Notify,
    /// Moves with every [`Keys::take`].
    taken: tokio::sync::watch::Sender<u64>,
}

impl Default for Keys {
    fn default() -> Keys {
        Keys::of(Holds::Own(BTreeMap::new()))
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

fn copy(v: &SecretString) -> SecretString {
    SecretString::from(v.expose_secret().to_string())
}

/// JOB's wants of NAMES for PURPOSE.
fn wants<'a>(
    job: &'a str,
    names: &'a [String],
    purpose: KeyPurpose,
) -> impl Iterator<Item = SecretLease> + 'a {
    names.iter().map(move |name| SecretLease {
        job: job.to_string(),
        name: name.clone(),
        purpose,
    })
}

impl Keys {
    fn of(holds: Holds) -> Keys {
        Keys {
            holds: Mutex::new(holds),
            audit: Mutex::default(),
            tell: OnceLock::new(),
            sink: OnceLock::new(),
            lease: OnceLock::new(),
            came: tokio::sync::Notify::new(),
            taken: tokio::sync::watch::channel(0).0,
        }
    }

    /// The keys of the jobs service: each value leased from the hub ([`Keys::set_lease`]).
    pub fn leased() -> Keys {
        Keys::of(Holds::Leased(Leases::default()))
    }

    /// Whether the values are the hub's ([`Keys::leased`]).
    pub fn is_leased(&self) -> bool {
        matches!(*lock(&self.holds), Holds::Leased(_))
    }

    /// The hub is asked for a lease through LEASE; the first call wins.
    pub fn set_lease(&self, lease: impl Fn(SecretLease) + Send + Sync + 'static) {
        annall::done(self.lease.set(Box::new(lease)), "keys");
    }

    /// CHANGE of the leases, then the jobs here that wait for a key look again. The default answer where the values are
    /// not leased.
    pub fn leases<T: Default>(&self, change: impl FnOnce(&mut Leases) -> T) -> T {
        let done = match &mut *lock(&self.holds) {
            Holds::Leased(l) => change(l),
            Holds::Own(_) => return T::default(),
        };
        self.came.notify_waiters();
        done
    }

    /// Waits until the hub's names of GENERATION, or later ones, are here, up to WITHIN.
    pub async fn told_by(
        &self,
        generation: u64,
        within: std::time::Duration,
    ) -> Result<(), stund::Elapsed> {
        let here = || match &*lock(&self.holds) {
            Holds::Leased(l) => l.names().is_some_and(|n| n.generation >= generation),
            Holds::Own(_) => true,
        };
        let told = async {
            loop {
                let came = self.came.notified();
                tokio::pin!(came);
                came.as_mut().enable();
                if here() {
                    return;
                }
                came.await;
            }
        };
        // a bound, as the names can be lost with no word of it: the hub is another process
        crate::clock::timeout(within, told).await
    }

    /// Moves with every [`Keys::take`].
    pub fn taken(&self) -> tokio::sync::watch::Receiver<u64> {
        self.taken.subscribe()
    }

    /// Events go through TELL (the hub's broadcast to user connections); the first call wins.
    pub fn set_tell(&self, tell: impl Fn(&str, Value) + Send + Sync + 'static) {
        annall::done(self.tell.set(Box::new(tell)), "keys");
    }

    /// Audit rows go to SINK as well (the graph's `key_sent` and `key_use`); the first call wins.
    pub fn set_sink(&self, sink: impl Fn(&AuditRow) + Send + Sync + 'static) {
        annall::done(self.sink.set(Box::new(sink)), "keys");
    }

    /// `runners/keys`: PAIRS to memory, nowhere else. The names now held. Leased keys take none: the hub holds them.
    pub fn take(&self, pairs: impl IntoIterator<Item = (String, SecretString)>) -> Vec<String> {
        if let Holds::Own(held) = &mut *lock(&self.holds) {
            held.extend(pairs);
        }
        self.taken.send_modify(|n| *n += 1);
        self.came.notify_waiters();
        self.names()
    }

    fn names(&self) -> Vec<String> {
        match &*lock(&self.holds) {
            Holds::Own(held) => held.keys().cloned().collect(),
            Holds::Leased(l) => l
                .names()
                .map(|n| n.held.iter().cloned().collect())
                .unwrap_or_default(),
        }
    }

    /// A copy of the value of key NAME for JOB once it is here, waiting up to WAIT ([`Keys::want`]). A key that JOB does
    /// not get is not waited for.
    pub async fn wait_for(
        &self,
        job: &str,
        name: &str,
        wait: std::time::Duration,
    ) -> Result<SecretString, Undelivered> {
        let end = crate::clock::real_now() + wait;
        let leased = self.is_leased();
        let mut asked = false;
        loop {
            // registered before the look, so a `take` between the look and the wait still wakes it
            let came = self.came.notified();
            tokio::pin!(came);
            came.as_mut().enable();
            match self.look(job, name, KeyPurpose::Job) {
                Look::Here(v) => return Ok(v),
                Look::Refused(why) => return Err(Undelivered::Refused(why)),
                Look::Missing => {}
            }
            // new names drop what was asked, so a lease is wanted again; one that is still asked for is asked once
            if !asked || leased {
                self.want(job, &[name.to_string()], KeyPurpose::Job);
                asked = true;
            }
            let left = end.saturating_duration_since(crate::clock::real_now());
            crate::clock::real_timeout(left, came).await?;
        }
    }

    /// `runners/keys-held`: the names, never a value.
    pub fn held(&self) -> KeyNames {
        KeyNames {
            names: self
                .names()
                .iter()
                .filter_map(|n| KeyName::new(n.as_str()).ok())
                .collect(),
        }
    }

    /// A copy of the value that the hub holds for NAME; none where the values are leased.
    pub fn value(&self, name: &str) -> Option<SecretString> {
        match &*lock(&self.holds) {
            Holds::Own(held) => held.get(name).map(copy),
            Holds::Leased(_) => None,
        }
    }

    /// What there is of key NAME for JOB and PURPOSE, asking nobody. The value is a copy, for the one frame or job that
    /// takes it.
    pub fn look(&self, job: &str, name: &str, purpose: KeyPurpose) -> Look {
        match &*lock(&self.holds) {
            Holds::Own(held) => held
                .get(name)
                .map_or(Look::Missing, |v| Look::Here(copy(v))),
            Holds::Leased(l) => l.look(&SecretLease {
                job: job.to_string(),
                name: name.to_string(),
                purpose,
            }),
        }
    }

    /// The values of NAMES that are here for JOB.
    pub fn values(&self, job: &str, names: &[String]) -> Vec<SecretString> {
        let here = |n: &String| match self.look(job, n, KeyPurpose::Job) {
            Look::Here(v) => Some(v),
            Look::Refused(_) | Look::Missing => None,
        };
        names.iter().filter_map(here).collect()
    }

    /// The values of all of JOB's keys NAMES, none while one is not here; an error: one that JOB does not get, and why.
    pub fn all(&self, job: &str, names: &[String]) -> villa::Result<Option<Vec<SecretString>>> {
        let mut all = Some(vec![]);
        for n in names {
            match self.look(job, n, KeyPurpose::Job) {
                Look::Here(v) => all.iter_mut().for_each(|a| a.push(copy(&v))),
                Look::Refused(why) => return Err(villa::Error::refused(format!("{n}: {why}"))),
                Look::Missing => all = None,
            }
        }
        Ok(all)
    }

    /// JOB needs its keys NAMES for PURPOSE now: those not here are asked for, of the hub (a lease) or of the user
    /// (`runners/need-keys`).
    pub fn want(&self, job: &str, names: &[String], purpose: KeyPurpose) {
        let wanted = match &mut *lock(&self.holds) {
            Holds::Own(held) => super::leases::Wanted {
                lease: vec![],
                user: names
                    .iter()
                    .filter(|n| !held.contains_key(n.as_str()))
                    .cloned()
                    .collect(),
            },
            Holds::Leased(l) => l.want(wants(job, names, purpose)),
        };
        if let Some(lease) = self.lease.get() {
            wanted.lease.into_iter().for_each(lease);
        }
        self.ask(&wanted.user);
    }

    /// JOB may need key NAME for PURPOSE soon: a lease is asked for when the hub holds it. The user is asked nothing.
    pub fn may_want(&self, job: &str, name: &str, purpose: KeyPurpose) {
        let held = match &*lock(&self.holds) {
            Holds::Own(_) => false,
            Holds::Leased(l) => l.names().is_some_and(|n| n.held.contains(name)),
        };
        if held {
            self.want(job, &[name.to_string()], purpose);
        }
    }

    /// Tells the user's connections the hub needs NAMES (`runners/need-keys`): a card for the editor, never answered
    /// from the event itself.
    pub fn ask(&self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let data = KeyNames {
            names: names
                .iter()
                .filter_map(|n| KeyName::new(n.as_str()).ok())
                .collect(),
        };
        self.tell_event("runners/need-keys", json!(data));
    }

    /// Tells the user's connections EVENT with DATA (a notice, the need for keys).
    pub fn tell_event(&self, event: &str, data: Value) {
        if let Some(t) = self.tell.get() {
            t(event, data);
        }
    }

    /// Records ROW: in memory, and in the graph. A refusal is one row for each job, key, purpose and reason, however
    /// often it is asked again.
    pub fn record(&self, row: AuditRow) {
        let mut a = lock(&self.audit);
        let same = |o: &AuditRow| {
            (&o.job, &o.key, o.purpose, &o.refused)
                == (&row.job, &row.key, row.purpose, &row.refused)
        };
        if row.refused.is_some() && a.iter().any(same) {
            return;
        }
        if let Some(s) = self.sink.get() {
            s(&row);
        }
        if a.len() >= AUDIT_KEPT {
            a.pop_front();
        }
        a.push_back(row);
    }

    /// The rows kept in memory: of JOB, of KEY, or all, oldest first.
    pub fn audit(&self, job: Option<&str>, key: Option<&str>) -> Vec<AuditRow> {
        lock(&self.audit)
            .iter()
            .filter(|r| job.is_none_or(|j| r.job == j) && key.is_none_or(|k| r.key.as_str() == k))
            .cloned()
            .collect()
    }
}

/// A row of KIND for key NAME of attempt R on RUNNER at AT.
pub fn row(kind: AuditKind, r: &JobRef, name: &str, runner: &str, at: u64) -> Option<AuditRow> {
    Some(AuditRow {
        kind,
        job: r.job.clone(),
        attempt: r.attempt,
        key: KeyName::new(name).ok()?,
        runner: runner.into(),
        at,
        runner_reported: kind == AuditKind::Use,
        purpose: None,
        project: None,
        refused: None,
    })
}

/// The row of the lease that ASK asked for at AT, given or REFUSED. None for a name that no key has.
pub fn lease_row(ask: &LeaseAsk, refused: Option<String>, at: u64) -> Option<AuditRow> {
    let lease = &ask.lease;
    Some(AuditRow {
        kind: AuditKind::Lease,
        job: lease.job.clone(),
        attempt: 0,
        key: KeyName::new(lease.name.as_str()).ok()?,
        runner: String::new(),
        at,
        runner_reported: false,
        purpose: Some(lease.purpose),
        project: ask.project.clone(),
        refused,
    })
}

/// A job may name only keys on its project's `runners.job-keys` LIST; the first one that isn't refuses it.
pub fn on_the_project_list(names: &[String], list: &[String]) -> villa::Result<()> {
    for n in names {
        if KeyName::new(n.as_str()).is_err() {
            return Err(villa::Error::invalid(format!(
                "key {n:?}: {}",
                KeyName::WHAT
            )));
        }
        if !list.iter().any(|l| l == n) {
            return Err(villa::Error::invalid(format!(
                "key {n} is not on the project's runners.job-keys list: add it there to let jobs name it"
            )));
        }
    }
    Ok(())
}

/// Whether job keys NAMES may reach a runner of TRUST whose own list is ALLOWED: never `shared`; `my-cloud` only the
/// keys on its list; `mine` every one (design §6.6).
pub fn trust_ok(names: &[String], trust: RunnerTrust, allowed: &[String]) -> bool {
    trust != RunnerTrust::Shared
        && forseti::place::trust_ok(JobTrust::PrivateKeys, names, trust, allowed)
}

/// What [`send`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sent {
    /// The keys a `key` frame went for.
    pub sent: Vec<String>,
    /// The keys the hub doesn't hold yet (asked for with `runners/need-keys`).
    pub missing: Vec<String>,
    /// Why nothing may go to this runner.
    pub refused: Option<String>,
}

/// The runner keys go to: RUNNER of TRUST whose list is ALLOWED, reached through LINK. MASK gets each value before it
/// goes: what is sent is then what the job's log hides, also when the keys change meanwhile.
pub struct KeysTo<'a> {
    pub link: &'a dyn Fn(Frame) -> bool,
    pub mask: &'a dyn Fn(&SecretString),
    pub runner: &'a str,
    pub trust: RunnerTrust,
    pub allowed: &'a [String],
}

/// Sends the started attempt R the job keys NAMES through the link of TO (one `key` frame each), only where
/// [`trust_ok`]; each one sent is recorded as `key_sent` at NOW. Keys that are not here are asked for ([`Keys::want`]),
/// for a runner that may not have them not at all.
pub fn send(to: KeysTo<'_>, r: &JobRef, names: &[String], keys: &Keys, now: u64) -> Sent {
    let KeysTo {
        link,
        mask,
        runner,
        trust,
        allowed,
    } = to;
    let mut out = Sent::default();
    if !trust_ok(names, trust, allowed) {
        out.refused = Some(format!(
            "runner {runner} may not get the keys {}",
            names.join(", ")
        ));
        return out;
    }
    for name in names {
        let Look::Here(value) = keys.look(&r.job, name, KeyPurpose::Job) else {
            out.missing.push(name.clone());
            continue;
        };
        mask(&value);
        let sent = link(Frame::Key(Key {
            r: r.clone(),
            name: name.clone(),
            value: KeyValue::new(value),
        }));
        if !sent {
            out.missing.push(name.clone());
            continue;
        }
        if let Some(row) = row(AuditKind::Sent, r, name, runner, now) {
            keys.record(row);
        }
        out.sent.push(name.clone());
    }
    keys.want(&r.job, &out.missing, KeyPurpose::Job);
    out
}

/// The graph's records of ROW: `key_sent:<job>.<attempt>.<key>`, or `key_use:<job>.<attempt>.<key>.<at>.<n>` (one per
/// read), or `key_lease:<job>.<key>.<purpose>.<at>.<n>` (`….refused.<why>` for a refusal), written as
/// `("hub", Class::System)`.
pub fn graph_sink(db: norn::store::CoordDb) -> impl Fn(&AuditRow) + Send + Sync + 'static {
    let seq = std::sync::atomic::AtomicU64::new(0);
    move |row: &AuditRow| {
        let (kind, name) = match row.kind {
            AuditKind::Sent => (
                "key_sent",
                format!("{}.{}.{}", row.job, row.attempt, row.key.as_str()),
            ),
            AuditKind::Use => (
                "key_use",
                format!(
                    "{}.{}.{}.{}.{}",
                    row.job,
                    row.attempt,
                    row.key.as_str(),
                    row.at,
                    seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ),
            ),
            AuditKind::Lease => {
                let of = format!(
                    "{}.{}.{}",
                    row.job,
                    row.key.as_str(),
                    row.purpose.map_or("", KeyPurpose::name)
                );
                let name = match &row.refused {
                    // the same name for the same refusal: a hub that started again adds no second record
                    Some(why) => format!("{of}.refused.{why}"),
                    None => format!(
                        "{of}.{}.{}",
                        row.at,
                        seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    ),
                };
                ("key_lease", name)
            }
        };
        let data = json!(row);
        let db = db.clone();
        crate::clock::spawn("runners:key-audit", async move {
            let meta = urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "runners/keys");
            if let Err(e) = db
                .write(meta, move |tx| {
                    norn::write::runners::put(tx, kind, &name, data).map(|_| ())
                })
                .await
            {
                tracing::warn!("runners: the key audit's record: {e}");
            }
        });
    }
}

/// The graph's `key_sent`, `key_use` and `key_lease` rows, oldest first.
pub async fn graph_audit(db: &norn::store::CoordDb) -> villa::Result<Vec<AuditRow>> {
    let mut rows = vec![];
    for kind in ["key_sent", "key_use", "key_lease"] {
        let got = db
            .read(move |c| norn::read::runners::list(c, kind))
            .await
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
        rows.extend(
            got.into_iter()
                .filter_map(|(_, data)| serde_json::from_value::<AuditRow>(data).ok()),
        );
    }
    rows.sort_by(|a, b| (a.at, &a.job, a.attempt).cmp(&(b.at, &b.job, b.attempt)));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hofr::Nonce;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    // [D] pure: a key not on the project's list is refused at submit, naming it and the setting; so is a name no
    // variable can have
    #[test]
    fn a_key_off_the_project_list_is_refused() {
        let list = names(&["CRATES_IO_TOKEN", "NPM_TOKEN"]);
        assert_eq!(on_the_project_list(&names(&["NPM_TOKEN"]), &list), Ok(()));
        assert_eq!(on_the_project_list(&[], &[]), Ok(()));
        let e = on_the_project_list(&names(&["NPM_TOKEN", "AWS_SECRET"]), &list).unwrap_err();
        assert!(
            e.message().contains("AWS_SECRET") && e.message().contains("runners.job-keys"),
            "{e}"
        );
        let e = on_the_project_list(&names(&["NPM_TOKEN"]), &[]).unwrap_err();
        assert!(e.message().contains("NPM_TOKEN"), "{e}");
        for bad in ["a b", "1X", "X=Y", ""] {
            assert!(
                on_the_project_list(&names(&[bad]), &names(&[bad])).is_err(),
                "{bad:?}"
            );
        }
    }

    // [D] pure: one `key` frame per held key to a `mine` runner, each recorded as `key_sent`; a missing one is asked
    // for; a `shared` runner and a `my-cloud` runner without the key on its list get no frame and no record
    #[test]
    fn keys_go_one_frame_each_and_never_to_shared() {
        let keys = Keys::default();
        let asked = std::sync::Arc::new(Mutex::new(vec![]));
        let a = asked.clone();
        keys.set_tell(move |e, d| lock(&a).push((e.to_string(), d)));
        keys.take([
            ("A".to_string(), SecretString::from("va".to_string())),
            ("B".to_string(), SecretString::from("vb".to_string())),
        ]);
        let r = JobRef {
            job: "x1".into(),
            attempt: 2,
            nonce: Nonce([1; 16]),
        };
        let frames = std::cell::RefCell::new(vec![]);
        let link = |f: Frame| {
            frames.borrow_mut().push(f);
            true
        };
        fn to<'a>(
            link: &'a dyn Fn(Frame) -> bool,
            runner: &'a str,
            trust: RunnerTrust,
            allowed: &'a [String],
        ) -> KeysTo<'a> {
            KeysTo {
                link,
                mask: &|_| {},
                runner,
                trust,
                allowed,
            }
        }
        let s = send(
            to(&link, "desk", RunnerTrust::Mine, &[]),
            &r,
            &names(&["A", "B", "C"]),
            &keys,
            7,
        );
        assert_eq!(
            s,
            Sent {
                sent: names(&["A", "B"]),
                missing: names(&["C"]),
                refused: None
            }
        );
        let got: Vec<(String, String)> = frames
            .borrow()
            .iter()
            .map(|f| match f {
                Frame::Key(k) => (k.name.clone(), k.value.expose().to_string()),
                f => panic!("{f:?}"),
            })
            .collect();
        assert_eq!(
            got,
            vec![("A".into(), "va".into()), ("B".into(), "vb".into())]
        );
        let audit = keys.audit(Some("x1"), None);
        assert_eq!(audit.len(), 2);
        assert!(audit.iter().all(|a| a.kind == AuditKind::Sent
            && a.runner == "desk"
            && a.attempt == 2
            && a.at == 7
            && !a.runner_reported));
        assert_eq!(
            lock(&asked).clone(),
            vec![("runners/need-keys".to_string(), json!({"names": ["C"]}))]
        );
        frames.borrow_mut().clear();
        for (trust, allowed) in [
            (RunnerTrust::Shared, names(&["A"])),
            (RunnerTrust::MyCloud, names(&["B"])),
        ] {
            let s = send(
                to(&link, "other", trust, &allowed),
                &r,
                &names(&["A"]),
                &keys,
                8,
            );
            assert!(s.refused.is_some() && s.sent.is_empty(), "{trust:?}");
        }
        assert!(frames.borrow().is_empty(), "no key frame went");
        assert_eq!(keys.audit(None, None).len(), 2, "and nothing was recorded");
        // my-cloud with the key on its list gets it
        let mine = names(&["A"]);
        let s = send(
            to(&link, "cloud", RunnerTrust::MyCloud, &mine),
            &r,
            &names(&["A"]),
            &keys,
            9,
        );
        assert_eq!(s.sent, names(&["A"]));
        // the names held, never a value
        assert_eq!(
            serde_json::to_value(keys.held()).unwrap(),
            json!({"names": ["A", "B"]})
        );
    }

    /// The keys of a jobs service whose hub holds A and lists it, and what was asked of the hub.
    fn leased() -> (
        std::sync::Arc<Keys>,
        std::sync::Arc<Mutex<Vec<SecretLease>>>,
    ) {
        let keys = std::sync::Arc::new(Keys::leased());
        let asked = std::sync::Arc::new(Mutex::new(vec![]));
        let a = asked.clone();
        keys.set_lease(move |l| lock(&a).push(l));
        keys.leases(|l| {
            l.told(crate::port::KeyNames {
                generation: 1,
                held: ["A".to_string()].into(),
                listed: ["A".to_string()].into(),
            })
        });
        (keys, asked)
    }

    // [D] pure: a runner that may not have the keys leads to no lease; one that may have them does, for the job
    #[test]
    fn no_lease_is_asked_for_a_shared_runner() {
        let (keys, asked) = leased();
        let r = JobRef {
            job: "x1".into(),
            attempt: 1,
            nonce: Nonce([1; 16]),
        };
        let to = |trust| KeysTo {
            link: &|_| true,
            mask: &|_| {},
            runner: "r1",
            trust,
            allowed: &[],
        };
        send(to(RunnerTrust::Shared), &r, &names(&["A"]), &keys, 7);
        assert!(lock(&asked).is_empty(), "leased for a shared runner");
        send(to(RunnerTrust::Mine), &r, &names(&["A"]), &keys, 7);
        let asked = lock(&asked);
        assert_eq!(asked.len(), 1);
        assert_eq!((asked[0].job.as_str(), asked[0].name.as_str()), ("x1", "A"));
    }

    // [D] pure: each value that goes was given to the log's mask first
    #[test]
    fn a_value_is_masked_before_it_goes() {
        let keys = Keys::default();
        keys.take([("A".to_string(), SecretString::from("va".to_string()))]);
        let seen = std::cell::RefCell::new(vec![]);
        let r = JobRef {
            job: "x1".into(),
            attempt: 1,
            nonce: Nonce([1; 16]),
        };
        let to = KeysTo {
            link: &|_| {
                seen.borrow_mut().push("sent".to_string());
                true
            },
            mask: &|v| seen.borrow_mut().push(v.expose_secret().to_string()),
            runner: "r1",
            trust: RunnerTrust::Mine,
            allowed: &[],
        };
        send(to, &r, &names(&["A"]), &keys, 7);
        assert_eq!(*seen.borrow(), ["va", "sent"]);
    }

    // [D] pure: a refusal asked again is one row; another reason, and each lease that was given, is a row of its own
    #[test]
    fn a_refused_lease_is_recorded_once() {
        let keys = Keys::default();
        let lease = LeaseAsk {
            lease: SecretLease {
                job: "x1".into(),
                name: "A".into(),
                purpose: KeyPurpose::Job,
            },
            project: None,
        };
        for why in [
            Some("not listed"),
            Some("not listed"),
            Some("other"),
            None,
            None,
        ] {
            keys.record(lease_row(&lease, why.map(String::from), 7).unwrap());
        }
        let rows = keys.audit(Some("x1"), Some("A"));
        let refused: Vec<_> = rows.iter().map(|r| r.refused.as_deref()).collect();
        assert_eq!(refused, [Some("not listed"), Some("other"), None, None]);
        assert!(rows.iter().all(|r| r.purpose == Some(KeyPurpose::Job)));
    }
}

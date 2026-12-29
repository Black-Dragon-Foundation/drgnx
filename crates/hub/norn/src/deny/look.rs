//! The look: the one way of a door to the deny list. [`SharedDeny`] gives nobody a list; [`SharedDeny::look`] does, in a
//! [`Looked`], after it has compared the user's two files with the ones that the list in force was loaded from.
//!
//! - **The look is younger than the question.** A question counts for a look only when it came before that look began, so a
//!   file that was saved before the question is in force for it. What a look before it saw does not count.
//! - **One look at a time.** The questions that come while a look runs wait together for the next one, so a changed file is
//!   loaded once for all of them, and a disk that hangs holds one thread.
//! - **The stamps are taken before the load.** A save while the list is loaded has another stamp than the one that is kept,
//!   so the next look loads again.
//!   A file that the disk did not give keeps no stamp: the next look reads it again.
//! - **No answer is a refusal**, never the list before: a look that fails, and one that takes longer than [`LOOK_WITHIN`]. The
//!   list stays the same one, so an answer that comes later is no change of it, but whoever was refused hears of it
//!   ([`SharedDeny::words`]).
//! - **A list grows old.** What a list let through may leave, or stay on a disk, only while that list is still the one of the
//!   user's files: [`SharedDeny::stands`] looks for that, and never takes the look of the question that runs.
//! - **The process of the search has no files.** Its look is a question to its hub, which looks at the files.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::watch;

use super::{ALLOW_FILE, DENY_FILE, DenyList, Held, InForce, NoList, SharedDeny};
use crate::privacy::Stamp;

/// The longest that one look at the files takes. A look is two `stat` calls, and a load of two small files when they changed:
/// far under a second also on a busy disk. The limit is longer than that, so a slow disk refuses no question, and it is short
/// enough that a person or an agent gets the refusal, with its reason, before its own call ends.
///
/// A question waits for at most two looks: the one that runs when it comes, and its own. Each of the two has the limit for
/// itself (the first from the time of the question, its own from its begin), so no question is refused because looks that were
/// in time came one after the other. A look of the search's process is a question to the hub, so its limit is the time of two
/// looks ([`Origin::limit`]).
pub const LOOK_WITHIN: Duration = Duration::from_secs(5);

/// The hub's answer to the look of its search's process.
pub type HubAnswer = Pin<Box<dyn Future<Output = villa::Result<Value>> + Send>>;

/// Asks the hub for a look, by the generation of the list that the process has: the answer is [`SharedDeny::for_process`]'s.
pub type AskHub = Box<dyn Fn(Option<u64>) -> HubAnswer + Send + Sync>;

/// Where the list comes from, so what a look looks at.
pub(super) enum Origin {
    /// Nowhere: a test gives each list ([`SharedDeny::set`], [`SharedDeny::told`]).
    #[cfg(any(test, feature = "test-hooks"))]
    Given,
    Files(Files),
    Hub(AskHub),
}

impl Origin {
    /// The longest that one look takes.
    fn limit(&self) -> Duration {
        match self {
            #[cfg(any(test, feature = "test-hooks"))]
            Origin::Given => LOOK_WITHIN,
            Origin::Files(_) => LOOK_WITHIN,
            Origin::Hub(_) => 2 * LOOK_WITHIN,
        }
    }
}

/// Why something that a list let through may not leave any more ([`SharedDeny::stands`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Moved {
    /// Another list is in force.
    Another,
    /// There is no list now.
    NoList(NoList),
}

impl std::fmt::Display for Moved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Moved::Another => f.write_str("the deny-list changed meanwhile"),
            Moved::NoList(why) => why.fmt(f),
        }
    }
}

impl std::fmt::Debug for Origin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            #[cfg(any(test, feature = "test-hooks"))]
            Origin::Given => "Given",
            Origin::Files(_) => "Files",
            Origin::Hub(_) => "Hub",
        })
    }
}

/// The user's two files.
pub(super) struct Files {
    home: PathBuf,
    config_dir: PathBuf,
    /// The stamps that the list in force was loaded from; none when the disk did not give a file. Written by the one look
    /// that runs.
    from: Mutex<Option<Stamps>>,
    #[cfg(any(test, feature = "test-hooks"))]
    hook: Mutex<Option<Hook>>,
}

/// The stamps of [`ALLOW_FILE`] and [`DENY_FILE`].
type Stamps = [Seen; 2];

/// What a look saw of one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Missing,
    File(Stamp),
    /// It is not known whether it is there. The load says what that means, and the next look loads again.
    Unknown,
}

fn seen(b: &saman::Blocking, file: &Path) -> Seen {
    match crate::privacy::stamp(b, file) {
        Ok(stamp) => Seen::File(stamp),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Seen::Missing,
        Err(_) => Seen::Unknown,
    }
}

impl Files {
    fn new(home: &Path, config_dir: &Path) -> Files {
        Files {
            home: home.to_path_buf(),
            config_dir: config_dir.to_path_buf(),
            from: Mutex::new(None),
            #[cfg(any(test, feature = "test-hooks"))]
            hook: Mutex::new(None),
        }
    }

    fn stamps(&self, b: &saman::Blocking) -> Stamps {
        #[cfg(any(test, feature = "test-hooks"))]
        self.hook(b, Step::Stamps);
        [ALLOW_FILE, DENY_FILE].map(|name| seen(b, &self.config_dir.join(name)))
    }

    /// The list in force was loaded from files with the stamps NOW.
    fn same(&self, now: &Stamps) -> bool {
        !now.contains(&Seen::Unknown) && saman::lock(&self.from).as_ref() == Some(now)
    }

    /// The files read, and the stamps NOW, which were taken before, kept when both were given.
    fn read(&self, b: &saman::Blocking, now: Stamps) -> Arc<DenyList> {
        #[cfg(any(test, feature = "test-hooks"))]
        self.hook(b, Step::Load);
        let loaded = DenyList::read(b, &self.home, &self.config_dir);
        #[cfg(any(test, feature = "test-hooks"))]
        self.hook(b, Step::Loaded);
        *saman::lock(&self.from) = (!loaded.unread).then_some(now);
        Arc::new(loaded.list)
    }
}

/// The looks that were asked for and the one that runs.
#[derive(Debug, Default)]
pub(super) struct Turns {
    /// How many questions came so far.
    asked: u64,
    /// One of them wants the files read again whatever their stamps are.
    again: bool,
    running: bool,
    /// A door was refused because a look gave no answer, and no look has given one since.
    refused: bool,
}

/// How far the looks are, and what the last one that ended says.
#[derive(Clone, Debug, Default)]
pub(super) struct Done {
    /// The look of this question, and of each one before it, has begun.
    begun: u64,
    /// It is the look of this question and of each one before it.
    upto: u64,
    /// Why it gives no list.
    failed: Option<String>,
}

/// The run of the looks. However it ends, the next question can start another one, and nobody waits for a look that is gone.
struct Run {
    deny: SharedDeny,
    ended: bool,
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        let mut turns = saman::lock(&self.deny.0.turns);
        turns.running = false;
        self.deny.0.done.send_replace(Done {
            begun: turns.asked,
            upto: turns.asked,
            failed: Some("the look ended before it had an answer".to_owned()),
        });
    }
}

impl Run {
    async fn looks(mut self) {
        loop {
            let (upto, again) = {
                let mut turns = saman::lock(&self.deny.0.turns);
                (turns.asked, std::mem::take(&mut turns.again))
            };
            self.deny.0.done.send_modify(|done| done.begun = upto);
            let failed = self.deny.look_once(again).await.err();
            self.deny.ended(upto, failed);
            let mut turns = saman::lock(&self.deny.0.turns);
            if turns.asked == upto {
                turns.running = false;
                self.ended = true;
                return;
            }
        }
    }
}

impl SharedDeny {
    /// The list of the files of HOME and CONFIG_DIR as they are now, shared from here on.
    pub fn load(b: &saman::Blocking, home: &Path, config_dir: &Path) -> SharedDeny {
        let files = Files::new(home, config_dir);
        // before the read: a save while it runs is another stamp for the first look
        let from = files.stamps(b);
        let held = Held::Told(InForce::of(files.read(b, from)));
        SharedDeny::holding(held, Origin::Files(files))
    }

    /// The one of the search's process: no list until its hub tells one ([`SharedDeny::told`]). Its look asks the hub.
    pub fn of_hub(ask: AskHub) -> SharedDeny {
        SharedDeny::holding(Held::NotTold, Origin::Hub(ask))
    }

    /// The list that the user's files say now, for one question of a door. How long that takes: [`LOOK_WITHIN`].
    pub async fn look(&self) -> Looked {
        self.ask(false).await
    }

    /// The number of the list in force: [`SharedDeny::moved_since`] asks by it.
    pub fn number(&self) -> u64 {
        *self.changes().borrow()
    }

    /// Whether another list is in force than the one with NUMBER, after a look of its own, or that look gave none. An
    /// answer that was judged under NUMBER does not leave then.
    pub async fn moved_since(&self, number: u64) -> bool {
        self.look().await.held.is_err() || self.number() != number
    }

    /// Whether JUDGED, the list of an earlier look, is still what the user's files say: what it let through may leave then, or
    /// stay where it was written. It is asked right before a text is sent, and right after a file or a record was written.
    /// Always a look of its own: the caller's list is as old as the work that it did under it.
    pub async fn stands(&self, judged: &Arc<DenyList>) -> Result<(), Moved> {
        let now = self.look().await.search().map_err(Moved::NoList)?;
        if Arc::ptr_eq(&now, judged) {
            Ok(())
        } else {
            Err(Moved::Another)
        }
    }

    /// [`SharedDeny::look`] that reads the files again, also when they did not change: what they name can have moved (a link,
    /// a file that an opt-in waits for).
    pub async fn look_again(&self) -> Looked {
        self.ask(true).await
    }

    /// Why the user keeps each of PATHS out, in their order (none: it may be read): one look for all of them. An error while
    /// there is no list, and then none of them may be read.
    pub async fn refusals(&self, paths: Vec<PathBuf>) -> Result<Vec<Option<String>>, NoList> {
        let list = self.look().await.search()?;
        saman::spawn_blocking("deny-refusals", move |b| {
            paths.iter().map(|path| list.refusal(b, path)).collect()
        })
        .await
        .map_err(|e| NoList::NoLook(e.to_string()))
    }

    async fn ask(&self, again: bool) -> Looked {
        #[cfg(any(test, feature = "test-hooks"))]
        if matches!(self.0.origin, Origin::Given) {
            return self.in_memory(None);
        }
        // the look's thread is of a task that all questions share, so the hub's test clock hears of this wait here
        let _waiting = match &self.0.origin {
            Origin::Files(_) => saman::wait::begin(),
            _ => None,
        };
        let mine = self.turn(again);
        // the look that runs now, then the one of this question
        let mut failed = None;
        for step in [
            (|done, mine| done.begun >= mine) as fn(&Done, u64) -> bool,
            |done, mine| done.upto >= mine,
        ] {
            failed = self.wait(mine, step).await;
            if failed.is_some() {
                break;
            }
        }
        if failed.is_some() {
            let mut turns = saman::lock(&self.0.turns);
            let last = self.0.done.borrow();
            if last.upto >= mine {
                // the answer came as the wait ended
                failed.clone_from(&last.failed);
            }
            turns.refused |= failed.is_some();
        }
        self.in_memory(failed)
    }

    /// Waits for at most one look until question MINE is at STEP, and says why it failed (none: it did not, so far).
    async fn wait(&self, mine: u64, step: fn(&Done, u64) -> bool) -> Option<String> {
        let mut done = self.0.done.subscribe();
        let there = async {
            match done.wait_for(|done| step(done, mine)).await {
                // of another question while the look of this one runs
                Ok(done) if done.upto < mine => None,
                Ok(done) => done.failed.clone(),
                Err(_) => Some("the look ended before it had an answer".to_owned()),
            }
        };
        // timer: deadline — a disk or a link that hangs says nothing, and a door must not wait for it without end
        stund::within(self.0.origin.limit(), there)
            .await
            .unwrap_or_else(|over| Some(format!("there was no answer: {over}")))
    }

    /// The look for each question UPTO that one has ended, and it FAILED for a reason or gave an answer.
    fn ended(&self, upto: u64, failed: Option<String>) {
        let answer = failed.is_none();
        self.0.done.send_replace(Done {
            begun: upto,
            upto,
            failed,
        });
        if answer {
            self.answers_again();
        }
    }

    /// There is an answer. When a door was refused before it, whoever was refused hears of it and tries again
    /// ([`SharedDeny::words`]): the move of a mirror waits for that. The list is no other one by it.
    pub(super) fn answers_again(&self) {
        let refused = std::mem::take(&mut saman::lock(&self.0.turns).refused);
        if refused {
            self.0.words.send_modify(|n| *n += 1);
        }
    }

    /// Counts one more question, and starts the looks when none runs. The number of the question.
    ///
    /// The looks run on the pool where the list was made (the hub's own), never on the runtime of the question that
    /// starts them: that one can be short (`saman::apart`), and the look would end with it, for every other question too.
    fn turn(&self, again: bool) -> u64 {
        let mut turns = saman::lock(&self.0.turns);
        turns.asked += 1;
        turns.again |= again;
        if !turns.running {
            turns.running = true;
            let run = Run {
                deny: self.clone(),
                ended: false,
            };
            let task = match &self.0.home {
                Some(home) => home.spawn("deny-look", run.looks()),
                None => saman::spawn("deny-look", run.looks()),
            };
            task.detach("ends with the last question that waits for a look");
        }
        turns.asked
    }

    async fn look_once(&self, again: bool) -> Result<(), String> {
        match &self.0.origin {
            #[cfg(any(test, feature = "test-hooks"))]
            Origin::Given => Ok(()),
            Origin::Files(_) => {
                let me = self.clone();
                saman::spawn_blocking("deny-look-files", move |b| me.look_at_files(b, again))
                    .await
                    .map_err(|e| e.to_string())
            }
            Origin::Hub(ask) => {
                let has = match &*saman::lock(&self.0.held) {
                    Held::Told(_) => Some(*self.0.generation.borrow()),
                    Held::NotTold | Held::Over(_) => None,
                };
                match ask(has).await.map_err(|e| e.message().to_owned())? {
                    // the hub has the list that this process has
                    Value::Null => Ok(()),
                    list => self.told(list).map_err(|e| e.to_string()),
                }
            }
        }
    }

    fn look_at_files(&self, b: &saman::Blocking, again: bool) {
        let Origin::Files(files) = &self.0.origin else {
            return;
        };
        // before the read: a save while it runs is another stamp for the next look
        let from = files.stamps(b);
        if again || !files.same(&from) {
            self.put(files.read(b, from));
        }
    }

    /// The hub's answer to a look of the search's process that HAS the list of that generation: the whole list as
    /// [`SharedDeny::told`] takes it, null when it is the same one. An error when the look of the hub gave no list.
    pub async fn for_process(&self, has: Option<u64>) -> villa::Result<Value> {
        if let Some(why) = self.look().await.failed() {
            return Err(villa::Error::unavailable(why));
        }
        if has.is_some_and(|n| n == *self.0.generation.borrow()) {
            return Ok(Value::Null);
        }
        Ok(self.crossing())
    }

    /// What is held now, for the answer of a look that FAILED for a reason, or did not.
    fn in_memory(&self, failed: Option<String>) -> Looked {
        let held = saman::lock(&self.0.held);
        Looked {
            deny: self.clone(),
            generation: *self.0.generation.borrow(),
            held: match (failed, &*held) {
                (Some(why), _) => Err(NoList::NoLook(why)),
                (None, Held::Told(held)) => Ok(held.clone()),
                (None, Held::NotTold | Held::Over(_)) => Err(NoList::NotTold),
            },
        }
    }

    /// What is held, with no look: only a test may take that.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn held(&self) -> Looked {
        self.in_memory(None)
    }

    /// Whether LIST, which a look gave, is still the one that says all that the user keeps out. For the end of an answer:
    /// one that was made under another list is not given.
    pub fn still(&self, list: &Arc<DenyList>) -> bool {
        match &*saman::lock(&self.0.held) {
            Held::Told(held) => held.search().is_ok_and(|now| Arc::ptr_eq(&now, list)),
            Held::NotTold | Held::Over(_) => false,
        }
    }

    /// Whether a list was in force at the last look, and the user's file had no problem. For who plans work: the work itself
    /// asks for its list.
    pub fn is_whole(&self) -> bool {
        match &*saman::lock(&self.0.held) {
            Held::Told(held) => held.now.broken.is_none(),
            Held::NotTold | Held::Over(_) => false,
        }
    }
}

/// The answer of a look: the list in force at that moment, for one question. Two looks give the same `Arc` when no list came
/// between them.
#[derive(Clone, Debug)]
pub struct Looked {
    deny: SharedDeny,
    generation: u64,
    held: Result<InForce, NoList>,
}

impl Looked {
    /// The generation of the list ([`SharedDeny::changes`]).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Why the look gave no answer; none when it gave one, a list with a problem too.
    pub fn failed(&self) -> Option<&str> {
        match &self.held {
            Err(NoList::NoLook(why)) => Some(why),
            _ => None,
        }
    }

    /// The list that is known now, when it is another one than WAS; also when this look gave no answer. So it is only to take
    /// out what it denies, never to let something in.
    pub fn other_than(&self, was: &Arc<DenyList>) -> Option<Arc<DenyList>> {
        match &*saman::lock(&self.deny.0.held) {
            Held::Told(held) => (!Arc::ptr_eq(&held.now, was)).then(|| held.now.clone()),
            Held::NotTold | Held::Over(_) => None,
        }
    }

    /// The list in force, as much of it as could be read ([`DenyList::read`]). With no list, one that denies every path.
    pub fn now(&self) -> Arc<DenyList> {
        match &self.held {
            Ok(held) => held.now.clone(),
            Err(why) => Arc::new(DenyList::unknown(why)),
        }
    }

    /// The list in force, for a door that must know all that the user keeps out: an error while the user's file has a
    /// problem that the user does not bypass, and while there is no list.
    pub fn search(&self) -> Result<Arc<DenyList>, NoList> {
        match &self.held {
            Ok(held) => held.search().map_err(NoList::Broken),
            Err(why) => Err(why.clone()),
        }
    }

    /// The list for a door of the work graph: what comes in with a path, and what leaves. While the user's file has a
    /// problem that the user does not bypass, it denies every path ([`DenyList::closed`]). A record with no path goes on.
    pub fn door(&self) -> Arc<DenyList> {
        match &self.held {
            Ok(held) => held.door(),
            Err(why) => Arc::new(DenyList::unknown(why)),
        }
    }

    /// The list that a text may get a vector under: the one in force, when it says all that the user keeps out. None while
    /// the user's file has a problem, bypassed or not, and while there is no list: a text that is sent to a provider cannot
    /// be taken back.
    pub fn vectors(&self) -> Option<Arc<DenyList>> {
        let held = self.held.as_ref().ok()?;
        held.now.broken.is_none().then(|| held.now.clone())
    }

    /// The lists that work of this question gets after it: work that waited in a queue, or that runs on.
    pub fn after(&self) -> After {
        After {
            deny: self.deny.clone(),
            refused: self.held.as_ref().err().cloned(),
        }
    }
}

/// The list as it moves on after a look, for work that this look let begin. Each answer is the list of the last look that
/// anybody made, so it is of the look before the work or a later one, and it waits for nothing: the thread that writes the
/// store asks here. A new question makes its own look.
#[derive(Clone, Debug)]
pub struct After {
    deny: SharedDeny,
    /// The look gave no list, so the work has none either.
    refused: Option<NoList>,
}

impl After {
    /// [`Looked::search`], as it is now.
    pub fn search(&self) -> Result<Arc<DenyList>, NoList> {
        match &self.refused {
            Some(why) => Err(why.clone()),
            None => self.deny.in_memory(None).search(),
        }
    }

    /// [`Looked::door`], as it is now.
    pub fn door(&self) -> Arc<DenyList> {
        match &self.refused {
            Some(why) => Arc::new(DenyList::unknown(why)),
            None => self.deny.in_memory(None).door(),
        }
    }

    /// The list for work that runs on while the user's file has a problem, or after the link's end, until it is stopped: the
    /// last whole one. Such work takes out of an index what its list denies, so a list that denies every path would empty it.
    pub fn last_whole(&self) -> Arc<DenyList> {
        match (&self.refused, &*saman::lock(&self.deny.0.held)) {
            (None, Held::Told(held) | Held::Over(Some(held))) => {
                let whole = || held.whole.as_ref().unwrap_or(&held.now).clone();
                held.search().unwrap_or_else(|_| whole())
            }
            (None, Held::NotTold | Held::Over(None)) => {
                Arc::new(DenyList::unknown(&NoList::NotTold))
            }
            (Some(why), _) => Arc::new(DenyList::unknown(why)),
        }
    }
}

pub(super) fn turns() -> (Mutex<Turns>, watch::Sender<Done>) {
    (Mutex::default(), watch::Sender::new(Done::default()))
}

#[cfg(any(test, feature = "test-hooks"))]
impl SharedDeny {
    /// A list that a test gives, with no files behind it.
    pub fn new(list: impl Into<Arc<DenyList>>) -> SharedDeny {
        SharedDeny::holding(Held::Told(InForce::of(list.into())), Origin::Given)
    }

    /// The one of a user with neither file and no notes, for a test in which the list keeps nothing out.
    pub fn empty() -> SharedDeny {
        SharedDeny::new(DenyList {
            broken: None,
            missing: true,
            closed: false,
            ..DenyList::unknown(&NoList::NotTold)
        })
    }

    /// The one of a search's process whose hub is the test.
    pub fn not_told() -> SharedDeny {
        SharedDeny::holding(Held::NotTold, Origin::Given)
    }

    /// LIST is in force from now on, as after a load.
    pub fn set(&self, list: Arc<DenyList>) {
        self.put(list);
    }
}

/// The steps of a look at the files where a test can stand.
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Before the stamps are taken.
    Stamps,
    /// The files changed, and are not read yet.
    Load,
    /// They are read, and the list is not in force yet.
    Loaded,
}

#[cfg(any(test, feature = "test-hooks"))]
type Hook = Arc<dyn Fn(&saman::Blocking, Step) + Send + Sync>;

#[cfg(any(test, feature = "test-hooks"))]
impl Files {
    fn hook(&self, b: &saman::Blocking, at: Step) {
        let hook = saman::lock(&self.hook).clone();
        if let Some(hook) = hook {
            hook(b, at);
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl SharedDeny {
    /// F runs at each step of each look at the files from now on, on the thread of the look.
    pub fn at_each_step(&self, f: impl Fn(&saman::Blocking, Step) + Send + Sync + 'static) {
        if let Origin::Files(files) = &self.0.origin {
            *saman::lock(&files.hook) = Some(Arc::new(f));
        }
    }
}

#[cfg(test)]
mod tests;

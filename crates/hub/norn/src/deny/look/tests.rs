//! The look of a door at the user's two files, and at the hub's list from the process of the search.
//!
//! test-pattern: the files are fixtures under a temp folder. A test stands at a step of the look ([`Step`]) and does there
//! what the user or another question does, so no order is a guess. The wait for a look ends on a clock that the test moves.

use super::*;
use crate::deny::DenyState;
use proptest::prelude::*;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

/// What a step may wait for the test before the row fails.
const LIMIT: Duration = Duration::from_secs(30);

struct Fx {
    _dir: tempfile::TempDir,
    home: PathBuf,
    config: PathBuf,
}

impl Fx {
    fn new(b: &saman::Blocking) -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
        let (home, config) = (root.join("home"), root.join("config"));
        for folder in [&home, &config] {
            eitri::fs::create_dir_all(b, folder).unwrap();
        }
        for name in ["a", "b", "c"] {
            eitri::replace_file(b, &home.join(name), b"fixture\n").unwrap();
        }
        Fx {
            _dir: dir,
            home,
            config,
        }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.home.join(name)
    }

    /// The user keeps out the files NAMES of the home.
    fn denies(&self, b: &saman::Blocking, names: &[&str]) {
        save(b, &self.config, &self.entries(names));
    }

    fn entries(&self, names: &[&str]) -> String {
        let entry = |name: &&str| json!({"kind": "file", "path": self.at(name)});
        let entries: Vec<Value> = names.iter().map(entry).collect();
        json!({"version": 1, "entries": entries}).to_string()
    }

    /// Which of the three files LOOKED keeps out.
    fn out(&self, b: &saman::Blocking, looked: &Looked) -> Vec<&'static str> {
        let list = looked.now();
        let mut names = vec!["a", "b", "c"];
        names.retain(|name| list.refusal(b, &self.at(name)).is_some());
        names
    }
}

fn save(b: &saman::Blocking, config: &Path, text: &str) {
    eitri::replace_file(b, &config.join(DENY_FILE), text.as_bytes()).unwrap();
}

/// The question F has begun, and waits.
async fn begun<F: Future + Unpin>(f: &mut F) {
    let once = std::future::poll_fn(|cx| {
        let first = Pin::new(&mut *f).poll(cx);
        std::task::Poll::Ready(first.is_pending())
    });
    assert!(once.await, "the question has its answer already");
}

/// The first look of DENY that comes to AT says so on the first channel, and stays there until the second one tells it to go
/// on. The number is how many looks came to AT.
fn held_at(
    deny: &SharedDeny,
    at: Step,
) -> (mpsc::Receiver<()>, mpsc::Sender<()>, Arc<AtomicUsize>) {
    let (came, comes) = mpsc::channel();
    let (go, goes) = mpsc::channel();
    let goes = Mutex::new(goes);
    let count = Arc::new(AtomicUsize::new(0));
    let looks = count.clone();
    deny.at_each_step(move |b, step| {
        if step == at && looks.fetch_add(1, Ordering::SeqCst) == 0 {
            came.send(()).unwrap();
            saman::recv_timeout(b, &saman::lock(&goes), LIMIT).unwrap();
        }
    });
    (comes, go, count)
}

/// COMES has a word, while the tasks of this runtime run on.
async fn word(comes: mpsc::Receiver<()>) {
    let come = saman::spawn_blocking("test-word", move |b| {
        saman::recv_timeout(b, &comes, LIMIT).expect("the look comes to the step");
    });
    come.await.unwrap();
}

fn run(test: impl AsyncFnOnce(&saman::Blocking)) {
    saman::entry(|b| saman::block_on_current(test(b))).unwrap();
}

/// Pattern D. A save has no event here at all: the next question sees it by itself.
#[test]
fn a_saved_file_is_in_force_for_the_next_question() {
    run(async |b| {
        let f = Fx::new(b);
        f.denies(b, &["a"]);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        assert_eq!(f.out(b, &deny.look().await), ["a"]);
        f.denies(b, &["b"]);
        assert_eq!(f.out(b, &deny.look().await), ["b"]);
        let paths = ["a", "b", "c"].map(|name| f.at(name)).to_vec();
        f.denies(b, &["a", "c"]);
        let why = deny.refusals(paths).await.unwrap();
        let out: Vec<bool> = why.iter().map(Option::is_some).collect();
        assert_eq!(out, [true, false, true]);
    });
}

/// The same files are one list: the end of an answer can compare the two, and nobody hears of a change.
#[test]
fn files_that_did_not_change_are_not_read_again() {
    run(async |b| {
        let f = Fx::new(b);
        f.denies(b, &["a"]);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        let loads = Arc::new(AtomicUsize::new(0));
        let count = loads.clone();
        deny.at_each_step(move |_, step| {
            count.fetch_add(usize::from(step == Step::Load), Ordering::SeqCst);
        });
        let first = deny.look().await;
        let second = deny.look().await;
        assert!(Arc::ptr_eq(&first.now(), &second.now()));
        assert!(deny.still(&first.now()));
        assert_eq!(first.generation(), second.generation());
        assert_eq!(loads.load(Ordering::SeqCst), 0);
        // what the files name can have moved: this one reads them again
        deny.look_again().await;
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        // the watch of each question ends with it
        f.denies(b, &["b"]);
        deny.look().await;
        assert!(!deny.still(&first.now()));
    });
}

/// Pattern D. The stamps are of the time before the load, so a save during it is another stamp for the next look.
#[test]
fn a_save_while_the_list_is_loaded_is_seen_by_the_next_question() {
    run(async |b| {
        let f = Fx::new(b);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        f.denies(b, &["a"]);
        let (at, saved) = (f.config.join(DENY_FILE), f.entries(&["b"]));
        let first = AtomicUsize::new(0);
        deny.at_each_step(move |b, step| {
            if step == Step::Loaded && first.fetch_add(1, Ordering::SeqCst) == 0 {
                eitri::replace_file(b, &at, saved.as_bytes()).unwrap();
            }
        });
        assert_eq!(f.out(b, &deny.look().await), ["a"], "as it was read");
        assert_eq!(f.out(b, &deny.look().await), ["b"]);
    });
}

/// Pattern D. A save after the stamps were taken and before the read: the read has it or not, the next question has it.
#[test]
fn a_question_that_comes_while_a_look_runs_gets_the_look_after_it() {
    run(async |b| {
        let f = Fx::new(b);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        let (comes, go, looks) = held_at(&deny, Step::Stamps);
        let mut first = Box::pin(deny.look());
        begun(&mut first).await;
        word(comes).await;
        // the user saves, and then five others ask
        f.denies(b, &["a"]);
        let mut later: Vec<_> = (0..5).map(|_| Box::pin(deny.look())).collect();
        for question in &mut later {
            begun(question).await;
        }
        go.send(()).unwrap();
        first.await;
        for question in later {
            assert_eq!(f.out(b, &question.await), ["a"]);
        }
        assert_eq!(looks.load(Ordering::SeqCst), 2, "the five have one look");
    });
}

/// Pattern D. The file is read once, and the questions that wait for it get the list of that read.
#[test]
fn questions_at_the_same_time_make_one_load() {
    run(async |b| {
        let f = Fx::new(b);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        f.denies(b, &["a"]);
        let (comes, go, loads) = held_at(&deny, Step::Load);
        let mut both = [Box::pin(deny.look()), Box::pin(deny.look())];
        for question in &mut both {
            begun(question).await;
        }
        word(comes).await;
        go.send(()).unwrap();
        for question in both {
            assert_eq!(f.out(b, &question.await), ["a"]);
        }
        assert_eq!(loads.load(Ordering::SeqCst), 1);
    });
}

/// Pattern D. A disk that hangs gives no list, and not the list before. The look that hung ends later, and whoever was refused
/// hears that there is an answer again. The files say what they said, so the list is the same one: nothing that was made under
/// it is made again.
#[test]
fn a_look_that_hangs_is_a_refusal_and_its_end_is_an_event() {
    run(async |b| {
        let f = Fx::new(b);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        let was = deny.look().await;
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let (comes, go, _) = held_at(&deny, Step::Stamps);
        let mut asked = Box::pin(deny.look());
        begun(&mut asked).await;
        word(comes).await;
        // its look runs, and the limit of it counts from here
        begun(&mut asked).await;
        clock.advance(LOOK_WITHIN - Duration::from_millis(1));
        begun(&mut asked).await;
        clock.advance(Duration::from_millis(1));
        let looked = asked.await;
        assert!(looked.failed().is_some());
        assert!(matches!(looked.search(), Err(NoList::NoLook(_))));
        assert_eq!(f.out(b, &looked), ["a", "b", "c"], "nothing may be read");
        assert!(looked.door().closed().is_some());
        assert!(looked.vectors().is_none());
        assert!(looked.after().door().closed().is_some());
        assert!(looked.after().last_whole().refusal(b, &f.at("a")).is_some());

        let (mut words, changes) = (deny.words(), deny.changes());
        go.send(()).unwrap();
        words.changed().await.unwrap();
        let now = deny.look().await;
        assert_eq!(f.out(b, &now), [""; 0]);
        assert!(!changes.has_changed().unwrap(), "the list says the same");
        assert_eq!(now.generation(), was.generation());
        assert!(Arc::ptr_eq(&now.now(), &was.now()));
        assert!(!words.has_changed().unwrap(), "one word for one refusal");
    });
}

/// Pattern D. The hub's test clock hears that the question waits for a thread, and not only that the look does: else an
/// advance goes on while a door has no answer yet, and a test sees half of what the door does.
#[test]
fn a_question_says_that_it_waits_for_a_thread() {
    static WAITS: AtomicUsize = AtomicUsize::new(0);
    struct Wait;
    impl Drop for Wait {
        fn drop(&mut self) {
            WAITS.fetch_sub(1, Ordering::SeqCst);
        }
    }
    run(async |b| {
        let f = Fx::new(b);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        saman::wait::set(|_| {
            WAITS.fetch_add(1, Ordering::SeqCst);
            Box::new(Wait)
        });
        let (comes, go, _) = held_at(&deny, Step::Stamps);
        let mut asked = Box::pin(deny.look());
        begun(&mut asked).await;
        word(comes).await;
        let waits = WAITS.load(Ordering::SeqCst);
        assert_eq!(waits, 2, "the look and the question");
        go.send(()).unwrap();
        assert!(asked.await.failed().is_none());
        assert_eq!(WAITS.load(Ordering::SeqCst), 0);
    });
}

/// Pattern D. A look takes almost its whole limit, and a question comes as it begins: the question waits for that look and
/// for its own one, which takes as long. Both were in time, so no question is refused.
#[test]
fn a_question_is_not_refused_because_two_looks_were_slow() {
    run(async |b| {
        let f = Fx::new(b);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let (came, comes) = mpsc::channel();
        let (go, goes) = mpsc::channel();
        let (goes, comes) = (Mutex::new(goes), Arc::new(Mutex::new(comes)));
        deny.at_each_step(move |b, step| {
            if step == Step::Stamps {
                came.send(()).unwrap();
                saman::recv_timeout(b, &saman::lock(&goes), LIMIT).unwrap();
            }
        });
        let look_begins = async || {
            let comes = comes.clone();
            let come = saman::spawn_blocking("test-word", move |b| {
                saman::recv_timeout(b, &saman::lock(&comes), LIMIT).expect("a look begins");
            });
            come.await.unwrap();
        };
        let almost = LOOK_WITHIN - Duration::from_millis(1);

        let mut first = Box::pin(deny.look());
        begun(&mut first).await;
        look_begins().await;
        begun(&mut first).await;
        let mut second = Box::pin(deny.look());
        begun(&mut second).await;
        clock.advance(almost);
        begun(&mut second).await;
        go.send(()).unwrap();
        assert_eq!(first.await.failed(), None);
        look_begins().await;
        begun(&mut second).await;
        clock.advance(almost);
        begun(&mut second).await;
        go.send(()).unwrap();
        assert_eq!(second.await.failed(), None);
    });
}

/// Pattern D. The disk does not give the deny file at one read (its folder is away for that moment), and the file itself does
/// not change. The next question has it: the stamps of a file that was not read are not those of the list.
#[test]
fn a_file_that_was_not_read_is_read_at_the_next_question() {
    run(async |b| {
        let f = Fx::new(b);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        f.denies(b, &["a"]);
        away_for_one_read(&deny, &f.config);
        assert!(deny.look().await.search().is_err(), "it was not read");
        assert_eq!(f.out(b, &deny.look().await), ["a"]);
        assert!(deny.look().await.search().is_ok());
    });
}

/// Pattern D. The same for the file of the opt-ins, while the deny file was read.
#[test]
fn an_opt_in_file_that_was_not_read_is_read_at_the_next_question() {
    run(async |b| {
        let f = Fx::new(b);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        let (org, sub) = (f.at("org"), f.config.join("sub"));
        for folder in [&org, &sub] {
            eitri::fs::create_dir_all(b, folder).unwrap();
        }
        let note = org.join("reading.org");
        eitri::replace_file(b, &note, b"fixture\n").unwrap();
        let text = json!({"version": 1, "paths": [note]}).to_string();
        eitri::replace_file(b, &sub.join("allow"), text.as_bytes()).unwrap();
        eitri::fs::symlink(b, sub.join("allow"), f.config.join(ALLOW_FILE)).unwrap();
        away_for_one_read(&deny, &sub);
        let opened = async || {
            let list = deny.look().await.search().unwrap();
            list.refusal(b, &note).is_none()
        };
        assert!(!opened().await, "it was not read, so it opens nothing");
        assert!(opened().await);
    });
}

/// At the next load of DENY the folder AT is away (a file has its name) until the load has ended.
fn away_for_one_read(deny: &SharedDeny, at: &Path) {
    let (at, aside) = (at.to_path_buf(), at.with_extension("aside"));
    let times = AtomicUsize::new(0);
    deny.at_each_step(move |b, step| match step {
        Step::Load if times.fetch_add(1, Ordering::SeqCst) == 0 => {
            eitri::fs::rename(b, &at, &aside).unwrap();
            eitri::fs::write(b, &at, "").unwrap();
        }
        Step::Loaded if eitri::fs::present(b, &aside) => {
            eitri::fs::remove_file(b, &at).unwrap();
            eitri::fs::rename(b, &aside, &at).unwrap();
        }
        _ => {}
    });
}

/// Pattern D. What was judged under a list leaves only while that list is what the user's files say.
#[test]
fn a_list_stands_until_the_user_saves_another_one() {
    run(async |b| {
        let f = Fx::new(b);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        let judged = deny.look().await.now();
        assert_eq!(deny.stands(&judged).await, Ok(()));
        f.denies(b, &["a"]);
        assert_eq!(deny.stands(&judged).await, Err(Moved::Another));
        let judged = deny.look().await.now();
        assert_eq!(deny.stands(&judged).await, Ok(()));
        save(b, &f.config, "{");
        assert!(matches!(
            deny.stands(&judged).await,
            Err(Moved::NoList(NoList::Broken(_)))
        ));
    });
}

/// Pattern D. A look that ends with no answer (its thread panicked) holds nobody, and the next question starts another one.
#[test]
fn a_look_that_dies_is_a_refusal_and_the_next_question_looks_again() {
    run(async |b| {
        let f = Fx::new(b);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        let looks = AtomicUsize::new(0);
        deny.at_each_step(move |_, _| {
            assert!(
                looks.fetch_add(1, Ordering::SeqCst) > 0,
                "the first look dies"
            );
        });
        assert!(deny.look().await.failed().is_some());
        assert_eq!(deny.look().await.failed(), None);
    });
}

/// A deny file that goes away while the hub runs is a problem of the file: nobody knows what it kept out.
#[test]
fn a_deny_file_that_goes_away_stops_the_search_at_the_next_question() {
    run(async |b| {
        let f = Fx::new(b);
        f.denies(b, &["a"]);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        eitri::fs::remove_file(b, f.config.join(DENY_FILE)).unwrap();
        let looked = deny.look().await;
        assert!(matches!(looked.search(), Err(NoList::Broken(_))));
        assert!(looked.door().closed().is_some());
        assert!(!deny.is_whole());
        // and one that comes back is in force at once
        f.denies(b, &["b"]);
        assert_eq!(f.out(b, &deny.look().await), ["b"]);
        assert!(matches!(deny.state(), DenyState::InForce));
        save(b, &f.config, "{");
        let e = deny.look().await.search().unwrap_err();
        assert!(matches!(e, NoList::Broken(_)), "{e}");
    });
}

/// The process of the search and its hub: each look of the process is a look of the hub, and the list crosses only when it is
/// another one.
#[test]
fn the_process_of_the_search_asks_its_hub_for_each_look() {
    run(async |b| {
        let f = Fx::new(b);
        f.denies(b, &["a"]);
        let hub = SharedDeny::load(b, &f.home, &f.config);
        let crossed: Arc<Mutex<Vec<bool>>> = Arc::default();
        let (asks, lists) = (hub.clone(), crossed.clone());
        let process = SharedDeny::of_hub(Box::new(move |has| {
            let (hub, lists) = (asks.clone(), lists.clone());
            Box::pin(async move {
                let answer = hub.for_process(has).await;
                saman::lock(&lists).push(answer.as_ref().is_ok_and(|v| !v.is_null()));
                answer
            })
        }));
        // the hub has told nothing yet: the look brings the list
        assert_eq!(f.out(b, &process.look().await), ["a"]);
        assert_eq!(f.out(b, &process.look().await), ["a"]);
        // the hub knows nothing of this save before the process asks
        f.denies(b, &["b"]);
        assert_eq!(f.out(b, &process.look().await), ["b"]);
        assert_eq!(*saman::lock(&crossed), [true, false, true]);
        // the link has ended: no list comes any more
        process.over();
        let looked = process.look().await;
        assert!(matches!(looked.search(), Err(NoList::NotTold)));
        assert_eq!(f.out(b, &looked), ["a", "b", "c"]);
    });
}

/// Pattern D. A hub that is gone, or that gives no answer, is a refusal: the list that the process has does not count.
#[test]
fn a_process_whose_hub_does_not_answer_has_no_list() {
    run(async |b| {
        let f = Fx::new(b);
        let hub = SharedDeny::load(b, &f.home, &f.config);
        let down = SharedDeny::of_hub(Box::new(|_| {
            Box::pin(std::future::ready(Err(villa::Error::unavailable(
                "the link is down",
            ))))
        }));
        down.told(hub.crossing()).unwrap();
        let looked = down.look().await;
        assert_eq!(looked.failed(), Some("the link is down"));
        assert_eq!(f.out(b, &looked), ["a", "b", "c"]);

        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let heard = Arc::new(tokio::sync::Notify::new());
        let hears = heard.clone();
        let silent = SharedDeny::of_hub(Box::new(move |_| {
            hears.notify_one();
            Box::pin(std::future::pending())
        }));
        silent.told(hub.crossing()).unwrap();
        let mut asked = Box::pin(silent.look());
        begun(&mut asked).await;
        heard.notified().await;
        begun(&mut asked).await;
        // the question can wait for two looks in the hub, and both can be in time
        clock.advance(2 * LOOK_WITHIN - Duration::from_millis(1));
        begun(&mut asked).await;
        clock.advance(Duration::from_millis(1));
        assert!(asked.await.failed().is_some());
    });
}

/// Pattern D. The hub gave no answer once and then says that nothing changed, or tells the same list: those that were
/// refused in the process hear of it, and nobody is told of another list.
#[test]
fn a_process_that_has_an_answer_again_says_so_and_keeps_its_list() {
    run(async |b| {
        let f = Fx::new(b);
        f.denies(b, &["a"]);
        let hub = SharedDeny::load(b, &f.home, &f.config);
        let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (asks, is_down) = (hub.clone(), down.clone());
        let process = SharedDeny::of_hub(Box::new(move |has| {
            if is_down.load(Ordering::SeqCst) {
                let why = villa::Error::unavailable("the link is down");
                return Box::pin(std::future::ready(Err(why)));
            }
            let hub = asks.clone();
            Box::pin(async move { hub.for_process(has).await })
        }));
        let was = process.look().await.now();
        let changes = process.changes();
        for told in [false, true] {
            down.store(true, Ordering::SeqCst);
            assert!(process.look().await.failed().is_some());
            down.store(false, Ordering::SeqCst);
            let words = process.words();
            if told {
                process.told(hub.crossing()).unwrap();
            } else {
                assert!(process.look().await.failed().is_none());
            }
            assert!(words.has_changed().unwrap(), "told: {told}");
        }
        assert!(!changes.has_changed().unwrap());
        assert!(Arc::ptr_eq(&process.look().await.now(), &was));
    });
}

/// Pattern D. A list that was on its way when a newer one came changes nothing.
#[test]
fn an_older_list_of_the_hub_never_replaces_a_newer_one() {
    run(async |b| {
        let f = Fx::new(b);
        let hub = SharedDeny::load(b, &f.home, &f.config);
        let older = hub.crossing();
        f.denies(b, &["a"]);
        hub.look().await;
        let process = SharedDeny::not_told();
        process.told(hub.crossing()).unwrap();
        process.told(older).unwrap();
        assert_eq!(f.out(b, &process.held()), ["a"]);
    });
}

/// What the user does with the deny file between two questions.
#[derive(Clone, Debug)]
enum Does {
    Saves(Vec<&'static str>),
    Breaks,
    Removes,
    Asks,
}

fn does() -> impl Strategy<Value = Does> {
    let names = proptest::sample::subsequence(vec!["a", "b", "c"], 0..=3);
    prop_oneof![
        names.prop_map(Does::Saves),
        Just(Does::Breaks),
        Just(Does::Removes),
        Just(Does::Asks),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Whatever the user does, each question gets what the file says at that time: its entries, or a refusal while it is
    /// broken or away.
    #[test]
    fn each_question_gets_what_the_files_say_at_that_time(steps in proptest::collection::vec(does(), 1..12)) {
        run(async |b| {
            let f = Fx::new(b);
            let deny = SharedDeny::load(b, &f.home, &f.config);
            // the names that the file keeps out; none: nobody knows them
            let mut says = Some(Vec::new());
            for step in &steps {
                match step {
                    Does::Saves(names) => {
                        f.denies(b, names);
                        says = Some(names.clone());
                    }
                    Does::Breaks => {
                        save(b, &f.config, "{");
                        says = None;
                    }
                    Does::Removes => {
                        let gone = eitri::fs::remove_file(b, f.config.join(DENY_FILE));
                        // a file that kept nothing out can go
                        if gone.is_ok() && says != Some(Vec::new()) {
                            says = None;
                        }
                    }
                    Does::Asks => {}
                }
                let looked = deny.look().await;
                let known = looked.search().ok().map(|_| f.out(b, &looked));
                assert_eq!(known, says, "after {step:?} of {steps:?}");
            }
        });
    }
}

/// Pattern D. A look starts for a question on a runtime of its own (`saman::apart`), as the trees of the agents' steps
/// ask. That runtime ends while the look runs: the question that came meanwhile still gets the list.
#[test]
fn a_look_outlives_the_short_runtime_of_its_first_question() {
    run(async |b| {
        let f = Fx::new(b);
        f.denies(b, &["a"]);
        let deny = SharedDeny::load(b, &f.home, &f.config);
        let (comes, go, _) = held_at(&deny, Step::Stamps);
        let (enough, was_enough) = tokio::sync::oneshot::channel::<()>();
        let first = deny.clone();
        let short = saman::spawn_blocking("test-first", move |b| {
            saman::apart(b, "first", async move {
                tokio::select! {
                    _ = first.look() => {}
                    _ = was_enough => {}
                }
            })
            .unwrap();
        });
        word(comes).await;
        let mut second = Box::pin(deny.look());
        begun(&mut second).await;
        enough.send(()).unwrap();
        short.await.unwrap();
        go.send(()).unwrap();
        let looked = second.await;
        assert_eq!(looked.failed(), None);
        assert_eq!(f.out(b, &looked), ["a"]);
    });
}

#[test]
fn an_answer_does_not_leave_while_the_list_cannot_be_asked() {
    run(async |_| {
        let deny = SharedDeny::not_told();
        assert!(deny.moved_since(deny.number()).await);
    });
}

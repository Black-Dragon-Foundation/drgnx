//! The holder of the colour processes, with a made-up process that speaks the worker's frames.
//!
//! test-pattern: pure (D): pipes and threads; the one wait is the time limit of a parse of a small text.

use super::*;
use hrafn::chunk::worker::{Launch, Started, read_frame, write_frame};
use std::sync::atomic::AtomicUsize;

/// What a made-up process does at a question for rows.
#[derive(Clone, Copy)]
enum At {
    Answers,
    Hangs,
    Ends,
    /// It says that it failed, with words that hold the text.
    Says,
}

/// A made-up text that no log and no answer may hold.
const MARK: &str = "wyrd-9f3a-mark";

struct Fake {
    at: At,
    ended: Arc<AtomicUsize>,
    /// Told when a process that hangs has its question.
    asked: Option<std::sync::mpsc::Sender<()>>,
}

impl Launch for Fake {
    fn start(&self, _b: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
        let (mut req_r, req_w) = std::io::pipe().map_err(|e| e.to_string())?;
        let (rep_r, mut rep_w) = std::io::pipe().map_err(|e| e.to_string())?;
        let at = self.at;
        let asked = self.asked.clone();
        saman::spawn_thread("fake-colours", move |_b| {
            let mut first = true;
            while let Ok(Some(body)) = read_frame(&mut req_r, 1 << 20) {
                let ask: Value = serde_json::from_slice(&body).unwrap();
                let answer = if std::mem::take(&mut first) {
                    json!({"op": "ready", "abi": 15})
                } else if ask["op"] == "text" {
                    json!({"op": "taken", "id": ask["id"]})
                } else {
                    match at {
                        At::Answers => json!({"op": "rows", "id": ask["id"], "rows": []}),
                        At::Hangs => {
                            if let Some(asked) = &asked {
                                saman::delivered(asked.send(()), "the question came");
                            }
                            continue;
                        }
                        At::Ends => return,
                        At::Says => json!({"op": "failed", "id": ask["id"], "error": MARK}),
                    }
                };
                if write_frame(&mut rep_w, &serde_json::to_vec(&answer).unwrap()).is_err() {
                    return;
                }
            }
        })
        .map_err(|e| e.to_string())?;
        let ended = self.ended.clone();
        let mut once = false;
        Ok(Started {
            stdin: Box::new(req_w),
            stdout: Box::new(rep_r),
            kill: Box::new(move || {
                if !std::mem::replace(&mut once, true) {
                    ended.fetch_add(1, Ordering::SeqCst);
                }
            }),
            stderr: Box::new(String::new),
            still: Box::new(|_, _| Ok(())),
        })
    }
}

/// A start of a made-up process that does AT, its ends counted in ENDED.
fn make(at: At, ended: &Arc<AtomicUsize>) -> impl Fn(&saman::Blocking, &str, &str) -> Made + use<> {
    make_telling(at, ended, None)
}

/// [`make`], of a process that says on ASKED that it hangs on a question.
fn make_telling(
    at: At,
    ended: &Arc<AtomicUsize>,
    asked: Option<std::sync::mpsc::Sender<()>>,
) -> impl Fn(&saman::Blocking, &str, &str) -> Made + use<> {
    let fake = Fake {
        at,
        ended: ended.clone(),
        asked,
    };
    move |b, language, _hash| {
        let spec = WorkerSpec {
            pack: language.to_owned(),
            lib: "none".into(),
            grammar: language.to_owned(),
            sha256: String::new(),
        };
        match Colours::start(b, &fake, &spec, "q".to_owned()) {
            Ok(Some(worker)) => Made::Worker(Box::new(worker)),
            _ => Made::Failed,
        }
    }
}

fn open(file: u64) -> ColoursOpen {
    ColoursOpen {
        file,
        language: "far".to_owned(),
        hash: "h".to_owned(),
        version: 1,
        part: "text".to_owned(),
        last: true,
    }
}

fn rows(file: u64) -> ColoursRows {
    ColoursRows {
        file,
        before: 1,
        version: 1,
        edits: Vec::new(),
        want: vec![[0, 1]],
    }
}

// Fault: one lock over all files, or a place taken from a busy file is waited for.
#[test]
fn a_file_that_hangs_holds_no_other_file() {
    saman::entry(|b| {
        let holder = Arc::new(Holder::default());
        let ended = Arc::new(AtomicUsize::new(0));
        let (tell, asked) = std::sync::mpsc::channel();
        assert_eq!(
            holder.open(b, &make_telling(At::Hangs, &ended, Some(tell)), 1, &open(1)),
            ColoursOpened::default()
        );
        for file in 2..=4 {
            holder.open(b, &make(At::Answers, &ended), 1, &open(file));
        }
        let (done, hung) = std::sync::mpsc::channel();
        let other = holder.clone();
        saman::spawn_thread("hung", move |b| {
            drop(done.send(other.rows(b, 1, rows(1))));
        })
        .unwrap();
        // it is at work: a file that was not asked yet would lose its place before its question
        saman::recv_timeout(b, &asked, std::time::Duration::from_secs(30)).unwrap();
        // the others answer, and a fifth takes the place of the one that was asked longest ago, at work or not
        for file in 2..=5 {
            holder.open(b, &make(At::Answers, &ended), 1, &open(file));
            let got = holder.rows(b, 1, rows(file));
            assert!(!got.text_again && got.off.is_none(), "{file}: {got:?}");
        }
        assert!(
            hung.try_recv().is_err(),
            "the hung one has not answered yet"
        );
        let got = saman::recv_timeout(b, &hung, std::time::Duration::from_secs(30)).unwrap();
        assert!(got.text_again, "{got:?}");
    })
    .unwrap();
}

// Fault: a fifth process is started beside four, or the newest one ends in place of the oldest.
#[test]
fn a_fifth_file_ends_the_process_of_the_one_asked_longest_ago() {
    saman::entry(|b| {
        let holder = Holder::default();
        let ended = Arc::new(AtomicUsize::new(0));
        let start = make(At::Answers, &ended);
        for file in 1..=5 {
            holder.open(b, &start, 1, &open(file));
        }
        assert_eq!(ended.load(Ordering::SeqCst), 1);
        assert!(!holder.rows(b, 1, rows(5)).text_again);
        assert!(holder.rows(b, 1, rows(1)).text_again);
    })
    .unwrap();
}

// Fault: a process that fails is started for ever, or the first failure is the last.
#[test]
fn two_failures_of_one_file_give_off_with_a_reason() {
    saman::entry(|b| {
        let holder = Holder::default();
        let ended = Arc::new(AtomicUsize::new(0));
        let start = make(At::Ends, &ended);
        holder.open(b, &start, 1, &open(1));
        let first = holder.rows(b, 1, rows(1));
        assert!(first.text_again && first.off.is_none(), "{first:?}");
        holder.open(b, &start, 1, &open(1));
        let second = holder.rows(b, 1, rows(1));
        assert_eq!(second.off.as_deref(), Some(FAILED));
        assert_eq!(
            holder.open(b, &start, 1, &open(1)).off.as_deref(),
            Some(FAILED)
        );
        // closed and opened again, it has its two tries again
        holder.close(1, 1);
        assert_eq!(
            holder.open(b, &start, 1, &open(1)),
            ColoursOpened::default()
        );
    })
    .unwrap();
}

// Fault: the process of a removed extension stays, or another language's goes with it.
#[test]
fn a_removed_extension_ends_the_processes_of_its_files_and_no_other() {
    saman::entry(|b| {
        let holder = Holder::default();
        let ended = Arc::new(AtomicUsize::new(0));
        let start = make(At::Answers, &ended);
        holder.open(b, &start, 1, &open(1));
        let mut near = open(2);
        near.language = "near".to_owned();
        holder.open(b, &start, 1, &near);
        holder.forget(b, "far");
        assert_eq!(ended.load(Ordering::SeqCst), 1);
        assert!(holder.rows(b, 1, rows(1)).text_again);
        assert!(!holder.rows(b, 1, rows(2)).text_again);
    })
    .unwrap();
}

// Fault: a word of the process, which has the text, reaches a log or an answer, also when the process ends.
#[test]
fn colours_leave_no_text() {
    saman::entry(|b| {
        let log = annall::daily::capture();
        let mut answers = String::new();
        for at in [At::Says, At::Ends] {
            let holder = Holder::default();
            let start = make(at, &Arc::new(AtomicUsize::new(0)));
            let mut text = open(1);
            text.part = MARK.to_owned();
            for _ in 0..FAILS_MOST {
                answers.push_str(&format!("{:?}", holder.open(b, &start, 1, &text)));
                answers.push_str(&format!("{:?}", holder.rows(b, 1, rows(1))));
            }
        }
        let log = String::from_utf8_lossy(&saman::lock(&log)).into_owned();
        assert!(log.contains("colours: far"), "nothing was logged: {log}");
        assert!(!log.contains(MARK), "{log}");
        assert!(!answers.contains(MARK), "{answers}");
    })
    .unwrap();
}

// Fault: an answer is given for another text than the one the process has.
#[test]
fn an_edit_of_another_version_gives_no_rows() {
    saman::entry(|b| {
        let holder = Holder::default();
        let ended = Arc::new(AtomicUsize::new(0));
        holder.open(b, &make(At::Answers, &ended), 1, &open(1));
        let mut late = rows(1);
        (late.before, late.version) = (2, 3);
        let got = holder.rows(b, 1, late);
        assert!(got.text_again && got.rows.is_empty(), "{got:?}");
        assert_eq!((got.version, ended.load(Ordering::SeqCst)), (3, 1));
    })
    .unwrap();
}

// Fault: a process stays after its file was closed or its connection ended, or another connection's goes with it.
#[test]
fn a_closed_file_and_a_gone_connection_end_their_processes() {
    saman::entry(|b| {
        let holder = Holder::default();
        let ended = Arc::new(AtomicUsize::new(0));
        let start = make(At::Answers, &ended);
        holder.open(b, &start, 1, &open(1));
        holder.open(b, &start, 1, &open(2));
        holder.open(b, &start, 2, &open(1));
        holder.close(1, 1);
        assert_eq!(ended.load(Ordering::SeqCst), 1);
        drop(holder.gone(1));
        assert_eq!(ended.load(Ordering::SeqCst), 2);
        assert!(!holder.rows(b, 2, rows(1)).text_again);
    })
    .unwrap();
}

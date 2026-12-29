//! Where the time of a slow question went: one line of the log for each question that took [`SLOW`] or more, with its parts.
//!
//! A question waits for no long work, so a slow one has a cause that no test has: a disk that is full of work, a machine
//! with no memory left. The line says which part it was. It has no word of the question and no path.
//!
//! The parts are the question's own: a task that it starts is another one, and only the wait for it is a part. A part can be
//! inside another (`view` has `pass` in it), and some run at the same time, so they do not add up to the whole.

use crate::clock;
use std::cell::RefCell;
use std::time::Duration;

/// A question that took this long is in the log.
pub const SLOW: Duration = Duration::from_secs(1);

/// The line names the parts that took this long; the rest say nothing about a slow question.
const SHOWN: Duration = Duration::from_millis(10);

tokio::task_local! {
    /// The parts of the question that runs now, in the order in which they ended.
    static PARTS: RefCell<Vec<(&'static str, Duration)>>;
}

/// ASKED, a question of KIND, with its parts noted.
pub async fn question<F: Future>(kind: &str, asked: F) -> F::Output {
    let begun = clock::now();
    let noted = async {
        let answer = Box::pin(asked).await;
        (answer, PARTS.with(RefCell::take))
    };
    let (answer, parts) = PARTS.scope(RefCell::default(), noted).await;
    let took = begun.elapsed();
    if took >= SLOW {
        let shown: Vec<String> = parts
            .iter()
            .filter(|(_, d)| *d >= SHOWN)
            .map(|(name, d)| format!("{name} {}", d.as_millis()))
            .collect();
        tracing::info!(
            "search: a question ({kind}) took {} ms; its parts in ms, some inside others or at the same time: {}",
            took.as_millis(),
            shown.join(", ")
        );
    }
    answer
}

/// STEP, a part of the question that runs now, under NAME (outside a question it is only STEP).
pub async fn part<F: Future>(name: &'static str, step: F) -> F::Output {
    let begun = clock::now();
    let done = Box::pin(step).await;
    let took = begun.elapsed();
    // an error here says that no question runs: the opening of a project at the start has nothing to note
    if PARTS
        .try_with(|p| p.borrow_mut().push((name, took)))
        .is_err()
    {
        tracing::trace!("search: {name} outside a question");
    }
    done
}

#[cfg(test)]
mod tests {
    //! test-pattern: virtual-time (D): the host's answer moves the clock.
    use super::super::methods::kit_tests::{repo, rig};
    use runstav::methods::search as w;
    use serde_json::json;
    use std::time::Duration;

    /// The lines of the log about slow questions, after a question by text to a hub whose host needs TOOK for one answer.
    fn lines_after(took: Duration) -> Vec<String> {
        saman::entry(|b| {
            crate::clock::on_virtual(async {
                let log = annall::daily::capture();
                let dir = tempfile::tempdir().unwrap();
                let (hub, host, _runtime, _kept) = rig(dir.path()).await;
                let root = repo(b, dir.path());
                hub.project(&*host, &root).await.unwrap();
                *saman::lock(&host.touched_after) = took;
                let q: w::QueryParams = serde_json::from_value(
                    json!({"root": root, "text": "secret-word", "mode": "text"}),
                )
                .unwrap();
                hub.query(&*host, &q).await.unwrap();
                hub.close_projects().await;
                host.end().await;
                let log = String::from_utf8(saman::lock(&log).clone()).unwrap();
                log.lines()
                    .filter(|l| l.contains("search: a question"))
                    .map(str::to_owned)
                    .collect()
            })
        })
        .unwrap()
    }

    /// Catches: a question that took seconds on the user's machine, and nothing that says which part of it did.
    #[test]
    fn a_slow_question_says_in_the_log_which_part_took_the_time() {
        let lines = lines_after(Duration::from_millis(2500));
        assert_eq!(lines.len(), 1, "{lines:?}");
        let line = &lines[0];
        assert!(line.contains("query Text"), "its kind: {line}");
        assert!(line.contains("sandbox-record 25"), "its part: {line}");
        assert!(!line.contains("secret-word"), "no word of it: {line}");
    }

    #[test]
    fn a_question_that_is_not_slow_is_not_in_the_log() {
        assert_eq!(
            lines_after(Duration::from_millis(400)),
            Vec::<String>::new()
        );
    }
}

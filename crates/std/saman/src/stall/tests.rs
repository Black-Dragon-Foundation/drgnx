//! The hub's own work on the runtime (`own`, `own_now`): a hold is read while its guard lives and its age is under the
//! bound, and ends by itself at the bound. The book takes the time as an argument, so no test sleeps.
//! test-pattern: pure (D)

use super::*;

const S: Duration = Duration::from_secs(1);

#[test]
fn a_hold_is_read_while_held_and_under_its_bound() {
    let t0 = stund::real::instant();
    let mut book = OwnBook::default();
    book.enter("task dump", 3 * S, t0);
    assert_eq!(
        book.now(t0 + S),
        Some(Own {
            cause: "task dump",
            age: S
        })
    );
    // the bound ends the excuse by itself: the hold is no longer read at its bound
    assert_eq!(book.now(t0 + 3 * S), None);
    assert_eq!(book.now(t0 + 5 * S), None);
    // and the guard's end ends it before the bound
    let mut book = OwnBook::default();
    let id2 = book.enter("task dump", 3 * S, t0);
    book.leave(id2);
    assert_eq!(book.now(t0 + S), None);
}

#[test]
fn two_holds_read_as_the_oldest_one_still_under_its_bound() {
    let t0 = stund::real::instant();
    let mut book = OwnBook::default();
    let first = book.enter("task dump", 2 * S, t0);
    let second = book.enter("test:other", 10 * S, t0 + S);
    assert_eq!(book.now(t0 + S).map(|o| o.cause), Some("task dump"));
    // the first is past its bound: the second is read, with its own age
    assert_eq!(
        book.now(t0 + 3 * S),
        Some(Own {
            cause: "test:other",
            age: 2 * S
        })
    );
    // the second ends: nothing is held, though the first's guard is still alive (it is past its bound)
    book.leave(second);
    assert_eq!(book.now(t0 + 3 * S), None);
    book.leave(first);
    assert_eq!(book.now(t0 + S), None);
}

#[test]
fn each_cause_counts_its_holds_since_the_start() {
    let t0 = stund::real::instant();
    let mut book = OwnBook::default();
    for _ in 0..3 {
        let id = book.enter("task dump", S, t0);
        book.leave(id);
    }
    let id = book.enter("test:other", S, t0);
    book.leave(id);
    // a hold that ended still counts: the count is how often the work ran, not how many run now
    assert_eq!(book.counts(), &[("task dump", 3), ("test:other", 1)]);
}

#[test]
fn the_guard_reads_in_the_book_of_the_process_and_a_panic_ends_it() {
    let guard = own("test:guard", 60 * S);
    let read = own_now(stund::real::instant()).expect("a hold is read while its guard lives");
    assert_eq!(read.cause, "test:guard");
    assert!(read.age < 60 * S);
    assert_eq!(own_counts(), vec![("test:guard", 1)]);
    drop(guard);
    assert_eq!(own_now(stund::real::instant()), None);
    // a panic drops the guard on the way out: the hold does not outlive the work
    let panicked = std::panic::catch_unwind(|| {
        let _held = own("test:panic", 60 * S);
        assert!(own_now(stund::real::instant()).is_some());
        panic!("the work failed");
    });
    assert!(panicked.is_err());
    assert_eq!(own_now(stund::real::instant()), None);
    assert!(own_counts().contains(&("test:panic", 1)));
}

/// The state rule's property: over any sequence of enters, leaves and time steps, the book reads a hold exactly when one
/// was entered, not left, and is under its bound; and when every hold has left, nothing is read.
#[test]
fn over_any_sequence_the_book_reads_what_a_model_of_it_reads() {
    let t0 = stund::real::instant();
    for seed in 1..=200u64 {
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut book = OwnBook::default();
        // the model: (id, entered at, bound), the holds not left
        let mut model: Vec<(u64, Duration, Duration)> = Vec::new();
        let mut at = Duration::ZERO;
        for _ in 0..60 {
            match next() % 3 {
                0 => {
                    let bound = Duration::from_millis(100 + next() % 4000);
                    let id = book.enter("test:seq", bound, t0 + at);
                    model.push((id, at, bound));
                }
                1 if !model.is_empty() => {
                    let i = usize::try_from(next()).unwrap_or(0) % model.len();
                    let (id, _, _) = model.remove(i);
                    book.leave(id);
                }
                _ => at += Duration::from_millis(next() % 1500),
            }
            let want = model
                .iter()
                .filter(|(_, since, bound)| at.saturating_sub(*since) < *bound)
                .map(|(_, since, _)| *since)
                .min();
            let got = book.now(t0 + at).map(|o| at - o.age);
            assert_eq!(got, want, "seed {seed}, at {at:?}, model {model:?}");
        }
        for (id, _, _) in model.drain(..) {
            book.leave(id);
        }
        assert_eq!(book.now(t0 + at), None, "seed {seed}: every hold has left");
    }
}

//! The hub's copy of a keyed job's log: the redactor's offset and the copy's end go together, with two frames of one
//! attempt at once (a runner's old link and its new one both send the same chunk).
//! test-pattern: [D] pure, the queue fed by hand, real files in a temp folder; the two callers are real threads.

use super::*;

// two copies of one chunk arrive at once: the copy holds the bytes once, and each answer says what the copy holds when
// it answers (`to` is not behind `upto`: no answer promises bytes that the other call has not written yet)
#[test]
fn two_frames_of_one_chunk_at_once_are_answered_with_the_copy_that_holds_it() {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (q, _out) = owner_tests::owned(b, &rt, dir.path(), false);
        let chunk = Arc::new(vec![b'k'; 4 << 20]);
        for round in 0..20 {
            let job = format!("keyed{round}");
            let r = JobRef {
                job: job.clone(),
                attempt: 1,
                nonce: Nonce([5; 16]),
            };
            q.routes.add_keyed_row("r1", &job, 1, r.nonce);
            q.redactors().insert(
                (job.clone(), 1),
                Redacting {
                    r: Redactor::new(&[]),
                    consumed: 0,
                },
            );
            let go = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let callers: Vec<_> = (0..2)
                .map(|_| {
                    let (route, r, chunk, go) =
                        (q.route(), r.clone(), Arc::clone(&chunk), Arc::clone(&go));
                    saman::spawn_thread("test:write-keyed", move |b| {
                        while !go.load(std::sync::atomic::Ordering::Acquire) {
                            std::hint::spin_loop();
                        }
                        route.write_log(b, "r1", &r, 0, 0, &chunk)
                    })
                    .unwrap()
                })
                .collect();
            go.store(true, std::sync::atomic::Ordering::Release);
            for c in callers {
                let got = saman::join(b, c).expect("a writer ends");
                let Some(Ok(a)) = got else {
                    panic!("round {round}: the frame was not written: {got:?}");
                };
                assert_eq!(
                    a.upto,
                    chunk.len() as u64,
                    "round {round}: what the redactor took"
                );
                assert_eq!(
                    a.to, a.upto,
                    "round {round}: an answer for bytes the copy does not hold yet"
                );
            }
            let kept = eitri::fs::read(b, dir.path().join(&job).join("log")).unwrap_or_default();
            assert_eq!(
                kept.len(),
                chunk.len(),
                "round {round}: the copy holds the chunk once"
            );
        }
    })
    .unwrap();
}

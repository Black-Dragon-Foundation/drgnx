//! The editor's row of the memory check (docs/develop/standards/memory-given-back.md): a file of 100 MB opened, drawn
//! and closed, again and again, and the memory that stays. test-pattern: real socket (the stub hub); no clock.

use crate::common;
use crate::explorer::pool;
use crate::pane::{read_done, started};
use raun::memory::{Leaves, Owners};
use serde_json::json;

/// The bytes of the large file.
const BYTES: usize = 100 << 20;

#[test]
fn a_large_file_closed_gives_its_memory_back() {
    saman::entry(|b| {
        let rt = pool();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app, small) = started(b, &rt, dir.path(), ("a.txt", b"a\n", false));
        read_done(b, &rt, &mut app, &small);
        let mut before = None;
        raun::memory::given_back(b, &Owners::default(), Leaves::Nothing, |round| {
            // a file of its own each round, so that nothing of an earlier one can serve it
            if let Some(old) = before.take() {
                eitri::fs::remove_file(b, old).unwrap();
            }
            let big = small.with_file_name(format!("big{round}.txt"));
            let line = format!("round {round} {}\n", "x".repeat(100));
            eitri::fs::write(b, &big, line.repeat(BYTES / line.len())).unwrap();
            app.poll_hub(b).unwrap();
            app.pin_file_tab(1, &big).unwrap();
            app.poll_hub(b).unwrap();
            read_done(b, &rt, &mut app, &big);
            app.run_id(b, 1, "view.bottom", json!({}));
            common::draw(&mut app, b, 1);
            app.close_file_tab(1, &big).unwrap();
            common::settle(&mut app, b);
            common::draw(&mut app, b, 1);
            before = Some(big);
        });
        drop((stub, app, rt));
    })
    .unwrap();
}

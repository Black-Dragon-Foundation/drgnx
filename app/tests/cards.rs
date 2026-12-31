//! The hub's cards (`drgnx::cards`): how many wait shows in the status bar, with no page open. test-pattern: real socket
//! (the stub hub of `erindi::stub`); the hub's answers are fixed by the test.

use serde_json::json;

use crate::agents::{Bench, WIDE};

// Proves: the count of open cards is in the status bar as soon as the project's agents are known.
#[test]
fn the_status_bar_counts_the_cards_that_wait() {
    saman::entry(|b| {
        let mut t = Bench::start(b, WIDE, &[]);
        let row = |id: u64| json!([id, "job", "A job", null, null, "{}", null, null]);
        t.stub
            .answer("graph/sql", json!({ "rows": [row(2), row(1)] }));
        t.until("the count", |app| {
            app.window_text(1).contains("2 cards wait")
        });
    })
    .unwrap();
}

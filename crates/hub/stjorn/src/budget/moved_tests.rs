//! The budget feed wakes on a spend, never on a clock (`drgnx/AGENTS.md`, "Events, not timers").
//!
//! test-pattern: events (E): the feed has no timer inside it, so the test needs no clock; it polls the wait with the other
//! tasks run in between and shows it ready only after the spend.

use super::*;
use runstav::types::Id;
use std::task::Poll;

fn scope() -> BudgetScope {
    BudgetScope::Worker(Id::new("w1").unwrap())
}

/// Whether the future is ready after one poll, with the other tasks run in between.
async fn ready_now<F: std::future::Future>(f: &mut std::pin::Pin<Box<F>>) -> bool {
    for _ in 0..50 {
        if std::future::poll_fn(|cx| Poll::Ready(f.as_mut().poll(cx)))
            .await
            .is_ready()
        {
            return true;
        }
        tokio::task::yield_now().await;
    }
    false
}

#[test]
fn the_feed_wakes_on_a_spend_and_on_nothing_else() {
    saman::block_on_current(async {
        let budgets = Budgets::default();
        let mut waiting = Box::pin({
            let b = budgets.clone();
            async move { b.moved().await }
        });
        assert!(!ready_now(&mut waiting).await, "nothing was spent");
        budgets.spend(&scope(), Unit::Usd, 1.0);
        assert!(ready_now(&mut waiting).await, "the spend is the event");
    });
}

#[test]
fn a_spend_before_the_wait_is_not_lost() {
    saman::block_on_current(async {
        let budgets = Budgets::default();
        budgets.spend(&scope(), Unit::Usd, 1.0);
        let mut waiting = Box::pin({
            let b = budgets.clone();
            async move { b.moved().await }
        });
        assert!(ready_now(&mut waiting).await, "the spend left one permit");
    });
}

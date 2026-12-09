//! The budgets are the user's decision: `decisions.db` keeps them, so an update that makes `runtime.db` again does not
//! lose them, and the first start takes over what an older hub kept in `runtime.db`'s `kv`.

use super::*;
use runstav::types::Id;
use std::path::Path;

fn scope() -> BudgetScope {
    BudgetScope::Worker(Id::new("w1").unwrap())
}

fn usd(amount: f64) -> Limit {
    Limit {
        amount,
        unit: Unit::Usd,
    }
}

/// A schema change of runtime.db: the file is left at a number below the chain's base (as an older binary leaves it),
/// so the next open, through the schema manager, backs it up and makes it again, empty.
fn rebuild_runtime_db(hub: &Path) {
    let c = urdr::Connection::open(hub.join("runtime.db")).unwrap();
    c.execute("update meta set value = '6' where key = 'schema'", [])
        .unwrap();
}

/// The hub's start of the two stores, and the budgets opened over them.
async fn start(hub: &Path) -> (urdr::Store, urdr::Store, urdr::Handle, Budgets) {
    let (runtime_store, runtime) = vitni::runtime_db::open(hub).unwrap();
    let (kept_store, kept) = decisions_db::open(hub).unwrap();
    let budgets = Budgets::default();
    budgets.open_store(runtime.clone(), kept).await;
    (runtime_store, kept_store, runtime, budgets)
}

/// A limit and what was spent against it are kept across an update that makes runtime.db again.
#[test]
fn a_limit_and_its_spend_survive_a_rebuild_of_runtime_db() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        {
            let (runtime_store, kept_store, _, budgets) = start(dir.path()).await;
            budgets.set(&scope(), vec![usd(2.5)]);
            budgets.spend(&scope(), Unit::Usd, 1.0);
            budgets.write().await;
            decisions_db::end(runtime_store).await;
            decisions_db::end(kept_store).await;
        }
        rebuild_runtime_db(dir.path());
        let (_runtime_store, _kept_store, _, budgets) = start(dir.path()).await;
        assert_eq!(budgets.limits(&scope()), vec![usd(2.5)]);
        assert_eq!(budgets.remaining(&scope()), vec![(Unit::Usd, 1.5)]);
    })
}

/// A limit is kept when it is set, not at the next spend: a hub that ends right after has it.
#[test]
fn a_limit_is_kept_as_it_is_set() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let (_runtime_store, kept_store, _, budgets) = start(dir.path()).await;
        budgets.set(&scope(), vec![usd(4.0)]);
        // the set's background write runs on this thread when it yields; its job is on the store's queue before the read
        tokio::task::yield_now().await;
        let (_kept_store, kept) = (kept_store, budgets.0.db.get().unwrap().clone());
        let text = decisions_db::get(&kept, decisions_db::BUDGET, ROW)
            .await
            .expect("the row is there");
        let saved: Saved = serde_json::from_str(&text).unwrap();
        assert_eq!(saved.limits.len(), 1);
    })
}

/// The first start of a hub with `decisions.db`: the state an older hub kept in `runtime.db`'s `kv` moves, once. It
/// leaves `kv`; a row that appears there later is left where it is, and the file's state stays.
#[test]
fn the_carry_over_moves_the_old_kv_row_once() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let old = Budgets::default();
        old.set(&scope(), vec![usd(7.0)]);
        let old_text = serde_json::to_string(&old.saved()).unwrap();
        let other = Budgets::default();
        other.set(&scope(), vec![usd(9.0)]);
        let other_text = serde_json::to_string(&other.saved()).unwrap();
        let (runtime_store, runtime) = vitni::runtime_db::open(dir.path()).unwrap();
        vitni::kv::kv_set(&runtime, KV, &old_text).await;
        let (kept_store, kept) = decisions_db::open(dir.path()).unwrap();
        let budgets = Budgets::default();
        budgets.open_store(runtime.clone(), kept.clone()).await;
        assert_eq!(budgets.limits(&scope()), vec![usd(7.0)], "taken over");
        assert_eq!(vitni::kv::kv_get(&runtime, KV).await, None, "moved");
        // a second start: the file holds the state, so a row in `kv` is not taken
        vitni::kv::kv_set(&runtime, KV, &other_text).await;
        let again = Budgets::default();
        again.open_store(runtime.clone(), kept).await;
        assert_eq!(again.limits(&scope()), vec![usd(7.0)], "not taken again");
        assert_eq!(
            vitni::kv::kv_get(&runtime, KV).await.as_deref(),
            Some(other_text.as_str()),
            "left where it is"
        );
        decisions_db::end(runtime_store).await;
        decisions_db::end(kept_store).await;
    })
}

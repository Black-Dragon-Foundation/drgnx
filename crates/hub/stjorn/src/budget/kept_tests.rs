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
    let c = urdr::open_fixture(&hub.join("runtime.db")).unwrap();
    c.execute("update meta set value = '6' where key = 'schema'", [])
        .unwrap();
}

/// `runtime.db` in HUB, opened on a blocking thread.
async fn runtime_at(hub: &Path) -> (urdr::Store, urdr::Handle) {
    let at = hub.to_path_buf();
    crate::clock::blocking(move |b| vitni::runtime_db::open(b, &at).unwrap())
        .await
        .unwrap()
}

/// `decisions.db` in HUB, opened on a blocking thread.
async fn kept_at(hub: &Path) -> (urdr::Store, urdr::Handle) {
    let at = hub.to_path_buf();
    crate::clock::blocking(move |b| decisions_db::open(b, &at).unwrap())
        .await
        .unwrap()
}

/// The hub's start of the two stores, and the budgets opened over them, their saves owned by the returned tree (which
/// the test keeps: a tree that drops asks its owners to end).
async fn start(
    hub: &Path,
) -> (
    urdr::Store,
    urdr::Store,
    urdr::Handle,
    Budgets,
    saman::tree::Tree,
) {
    let (runtime_store, runtime) = runtime_at(hub).await;
    let (kept_store, kept) = kept_at(hub).await;
    let budgets = Budgets::default();
    let tree = saman::tree::Tree::strict("test", saman::tree::Mode::InOrder);
    budgets.open_store(runtime.clone(), kept, &tree).await;
    (runtime_store, kept_store, runtime, budgets, tree)
}

/// A limit and what was spent against it are kept across an update that makes runtime.db again.
#[test]
fn a_limit_and_its_spend_survive_a_rebuild_of_runtime_db() {
    urdr::schema::testing::as_the_update();
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        {
            let (runtime_store, kept_store, _, budgets, tree) = start(dir.path()).await;
            budgets.set(&scope(), vec![usd(2.5)]);
            budgets.spend(&scope(), Unit::Usd, 1.0);
            budgets.write().await;
            tree.stop(&saman::Cancel::new()).await;
            decisions_db::end(runtime_store).await;
            decisions_db::end(kept_store).await;
        }
        rebuild_runtime_db(dir.path());
        let (_runtime_store, _kept_store, _, budgets, tree) = start(dir.path()).await;
        assert_eq!(budgets.limits(&scope()), vec![usd(2.5)]);
        assert_eq!(budgets.remaining(&scope()), vec![(Unit::Usd, 1.5)]);
        tree.stop(&saman::Cancel::new()).await;
    })
}

/// A limit is kept when it is set, not at the next spend: a hub that ends right after has it.
#[test]
fn a_limit_is_kept_as_it_is_set() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let (_runtime_store, kept_store, _, budgets, tree) = start(dir.path()).await;
        budgets.set(&scope(), vec![usd(4.0)]);
        // the set's background write is awaited through its owner (`flushed`): its job is in the store's queue before the
        // read, whatever the load of the machine (a `yield_now` left the order to the scheduler, and a loaded runner
        // read before the save ran). The tree's stop would abort it, not wait for it.
        budgets.flushed().await;
        let (_kept_store, kept) = (kept_store, budgets.0.db.get().unwrap().clone());
        let text = decisions_db::get(&kept, decisions_db::BUDGET, ROW)
            .await
            .expect("the row is there");
        let saved: Saved = serde_json::from_str(&text).unwrap();
        assert_eq!(saved.limits.len(), 1);
        tree.stop(&saman::Cancel::new()).await;
    })
}

/// A save is a task of the hub's stop tree: the tree's stop ends the ones in flight, and a limit set after the stop queues
/// no write behind the store's own stop (the row stays what the last save before the stop wrote).
#[test]
fn no_store_write_is_queued_after_its_store_stopped() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let (_runtime_store, kept_store, _, budgets, tree) = start(dir.path()).await;
        budgets.set(&scope(), vec![usd(4.0)]);
        // the set's background write is done before the stop (awaited through its owner, not left to the scheduler)
        budgets.flushed().await;
        let ends = tree.stop(&saman::Cancel::new()).await;
        assert!(
            ends.iter()
                .any(|(path, end)| path.ends_with("budget:save") && end.is_clean()),
            "the saves are an owner of the tree: {ends:?}"
        );
        budgets.set(&scope(), vec![usd(5.0)]);
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        let kept = budgets.0.db.get().unwrap().clone();
        let text = decisions_db::get(&kept, decisions_db::BUDGET, ROW)
            .await
            .expect("the row is there");
        let saved: Saved = serde_json::from_str(&text).unwrap();
        assert_eq!(
            saved
                .limits
                .iter()
                .map(|(_, l)| l.clone())
                .collect::<Vec<_>>(),
            vec![vec![usd(4.0)]],
            "the save after the stop was not written"
        );
        drop(kept_store);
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
        let (runtime_store, runtime) = runtime_at(dir.path()).await;
        vitni::kv::kv_set(&runtime, KV, &old_text).await;
        let (kept_store, kept) = kept_at(dir.path()).await;
        let tree = saman::tree::Tree::strict("test", saman::tree::Mode::InOrder);
        let budgets = Budgets::default();
        budgets
            .open_store(runtime.clone(), kept.clone(), &tree)
            .await;
        assert_eq!(budgets.limits(&scope()), vec![usd(7.0)], "taken over");
        assert_eq!(vitni::kv::kv_get(&runtime, KV).await, None, "moved");
        // a second start: the file holds the state, so a row in `kv` is not taken
        vitni::kv::kv_set(&runtime, KV, &other_text).await;
        let again = Budgets::default();
        again.open_store(runtime.clone(), kept, &tree).await;
        assert_eq!(again.limits(&scope()), vec![usd(7.0)], "not taken again");
        assert_eq!(
            vitni::kv::kv_get(&runtime, KV).await.as_deref(),
            Some(other_text.as_str()),
            "left where it is"
        );
        tree.stop(&saman::Cancel::new()).await;
        decisions_db::end(runtime_store).await;
        decisions_db::end(kept_store).await;
    })
}

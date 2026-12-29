//! What a runner's row shows after a call returns: the settled state of its link, and the time of its last health check.
//! test-pattern: [D] the rig's registry over a memory store.

use super::*;

// [D] the org hub, 2026-11-28 (`runner add` answered `unreachable` for a runner it had linked): what a link
// shows once `connect` returns is the link's settled state, its `hello-ok` heard
#[test]
fn a_link_shows_its_settled_state_when_connect_returns() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            r.reg.connect(&r.rec).await.unwrap();
            assert_eq!(state(&r.reg).await, "ready");
        })
    })
    .unwrap();
}

// [D] the org hub, 2026-11-28 (a check passed at 04:36, the list still said 04:31, the time of `add`): after a
// passing health check the list shows that check's time
#[test]
fn a_passing_health_check_is_the_lists_checked_time() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            r.reg.connect(&r.rec).await.unwrap();
            until_ready(&r.q).await;
            assert_eq!(r.reg.list().await.unwrap()[0].checked, Some(5.0));
            r.q.check_now("r1").await.unwrap();
            r.q.tick(NOW);
            let row = || format!("the check's time: {:?}", r.q.runner_on_owner("r1"));
            bounded(row, async {
                loop {
                    // the probe's answer, the clock and the canary's pass come back through the pump; the next tick judges
                    r.q.tick(NOW + 1);
                    if r.reg.list().await.unwrap()[0].checked == Some((NOW + 1) as f64) {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await;
        })
    })
    .unwrap();
}

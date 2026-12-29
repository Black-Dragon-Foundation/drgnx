//! test-pattern: a registry over a scripted machine, a clock that the test moves. The wait of the redial loop: what wakes it.

use super::super::redial::{Wake, wake_on};
use super::*;

// [D] (runner networking design §8; no tick): the redial loop wakes for a change of the hub's addresses and for its
// one deadline, each alone; a source that ended is told once and is not waited on again. Each wait is bounded, so a
// wake that does not come fails in seconds.
#[test]
fn the_redial_wait_wakes_on_an_address_change_and_its_deadline() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let q = &r.reg.cfg.queue;
            let (tx, rx) = tokio::sync::watch::channel(0u64);
            let mut addresses = Some(rx);
            let hour = Duration::from_secs(3600);
            let bound = Duration::from_secs(10);
            // nothing came: only the deadline wakes it
            assert_eq!(
                crate::clock::timeout(bound, wake_on(q, &mut addresses, Duration::ZERO)).await,
                Ok(Wake::Due)
            );
            // the hub's addresses changed
            tx.send_modify(|n| *n += 1);
            assert_eq!(
                crate::clock::timeout(bound, wake_on(q, &mut addresses, hour)).await,
                Ok(Wake::Address(true))
            );
            // the source of the addresses ended: told once, then not waited on
            drop(tx);
            assert_eq!(
                crate::clock::timeout(bound, wake_on(q, &mut addresses, hour)).await,
                Ok(Wake::Address(false))
            );
            assert!(addresses.is_none());
        })
    })
    .unwrap();
}

fn lost_r1() -> crate::runners::link::LinkEvent {
    crate::runners::link::LinkEvent::Lost {
        runner: "r1".into(),
        why: "test".into(),
    }
}

// [D] (same design) a runner's lost link, applied by the hand-fed queue, wakes the redial wait
#[test]
fn the_redial_wait_wakes_on_a_lost_link() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let q = &r.reg.cfg.queue;
            let mut addresses = None;
            r.q.on_link(lost_r1(), 0);
            assert_eq!(
                crate::clock::timeout(
                    Duration::from_secs(10),
                    wake_on(q, &mut addresses, Duration::from_secs(3600))
                )
                .await,
                Ok(Wake::Lost)
            );
        })
    })
    .unwrap();
}

// [D] (same design) a lost link that the owner thread applies from its mailbox (the production path: a session's
// event goes to `send_link`) wakes the redial wait through the owner's own announcement
#[test]
fn a_lost_link_the_owner_thread_applies_wakes_the_redial_wait() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let q = &r.reg.cfg.queue;
            let mut addresses = None;
            r.q.send_link(lost_r1()).await;
            assert_eq!(
                crate::clock::timeout(
                    Duration::from_secs(10),
                    wake_on(q, &mut addresses, Duration::from_secs(3600))
                )
                .await,
                Ok(Wake::Lost)
            );
        })
    })
    .unwrap();
}

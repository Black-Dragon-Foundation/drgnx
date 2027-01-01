//! A zombie is read from `/proc` on Linux only.

use super::*;

/// GL-T12-5: a group whose only member left is its leader, unreaped (a zombie), is gone: `kill(-pgid, 0)` still
/// succeeds for it, and waiting for the group to vanish would wait out the grace and the kill period for nothing.
#[test]
fn a_group_with_only_an_unreaped_zombie_leader_is_gone() {
    saman::block_on_current(async {
        let mut g = Group::start("exit 0").await;
        let stat = crate::platform::stat(g.pgid);
        let stat = &stat;
        skuld::wait_until_async("the leader is a zombie", 10, move || async move {
            eitri::read_string_async(stat, 1 << 16)
                .await
                .ok()
                .filter(|s| {
                    s.rsplit(')')
                        .next()
                        .is_some_and(|r| r.trim_start().starts_with('Z'))
                })
        })
        .await;
        assert!(g.exists(), "the zombie still answers kill(-pgid, 0)");
        let out = timeout(
            LIMIT,
            kill_group(g.pgid, Duration::from_millis(100), &Spy::real()),
        )
        .await
        .unwrap();
        assert_eq!(out, ReapOutcome::Killed);
        assert!(g.child.wait().await.unwrap().is_some());
    })
}

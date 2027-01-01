//! The forced end of a hub, whose process groups `/proc` tells of.

use super::*;

/// Whether the process PID is gone: no such process, or a zombie its parent never waited for.
fn gone(b: &saman::Blocking, pid: u32) -> bool {
    let stat = crate::support::platform::proc(format!("{pid}/stat"));
    match eitri::fs::read_to_string(b, stat) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .is_some_and(|rest| rest.trim_start().starts_with('Z')),
    }
}

#[test]
fn forced_restart_drains_stores_and_reaps_groups() {
    saman::entry(|b| {
        let root = Root::new(b);
        let socket = root.socket(b);
        // the orderly stop never ends (`--test-hold-stop`, no SIGUSR2 comes): it cannot end in the 10 s a stop gets
        let mut hub = Hub::start_with(b, &root, 1, &["--test-hold-stop"]);
        hub.wait_ready(b, &socket);
        let ctl = ctl_of(&socket);
        let mut c = Client::open(b, &socket);
        c.send(json!({"id": 1, "method": "__test_group"}));
        let (answer, _) = c.answer(1);
        let group = answer["result"]["pid"].as_u64().expect("a pid") as u32;
        assert!(!gone(b, group), "the group runs");
        let asked = stund::real::instant();
        ask(b, &ctl, "restart", Duration::from_secs(5)).unwrap();
        let status = hub.wait_exit(b);
        // 10 s for the orderly stop, 5 s for the drains, and the process groups
        assert_eq!(status.code(), Some(75), "{status:?}");
        assert!(
            asked.elapsed() < Duration::from_secs(25),
            "ended after {:?}",
            asked.elapsed()
        );
        // the hub's log says what the forced end did to each group
        let logs: String = eitri::fs::read_dir(b, root.log_dir())
            .unwrap()
            .map(|e| eitri::fs::read_to_string(b, e.unwrap().path()).unwrap_or_default())
            .collect();
        assert!(
            logs.contains("the forced end ended the process group"),
            "the forced end found no group to end: {logs}"
        );
        skuld::wait_until("the process group is gone", 30, || {
            gone(b, group).then_some(())
        });
        // the stores' files are whole: the hub that ends starts again on them
        let mut again = Hub::start(b, &root, 2);
        again.wait_ready(b, &root.socket(b));
        again.end(b);
        hub.end(b);
    })
    .unwrap();
}

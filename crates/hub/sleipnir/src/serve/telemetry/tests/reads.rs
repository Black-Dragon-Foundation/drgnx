//! What a tick of the sampler reads, by the kernel's count of this thread's read calls (Linux).

use super::*;

/// The read calls that this thread has made, as the kernel counts them.
fn reads(b: &saman::Blocking) -> u64 {
    // by its numbers: `/proc/thread-self` is a link, which eitri does not follow
    let (me, thread) = (std::process::id(), rustix::thread::gettid());
    let at = format!("/proc/{me}/task/{}/io", thread.as_raw_nonzero());
    eitri::read_string(b, Path::new(&at), 4096)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("syscr: ")?.parse().ok())
        .expect("the kernel counts a task's reads")
}

/// [C] What a tick at 5 ms costs, as a count that no load of the machine moves: one read of each file that is not a slow
/// one (four of the machine, three of each of ten cgroups), and one link of each block device, whatever the number of
/// cgroups on it.
#[test]
fn a_tick_reads_each_file_and_each_device_once() {
    saman::entry(|b| {
        let t = Tree::new(b);
        for n in 0..9 {
            t.job(b, &format!("jobs/j{n}"), 1_000_000, 64 * MIB, 0);
            t.put(
                b,
                &format!("cgroup/jobs/j{n}/io.stat"),
                "8:0 rbytes=1 wbytes=2\n252:0 rbytes=1 wbytes=2\n",
            );
        }
        let mut e = t.engine(Rates::default());
        let mut ts: Vec<Target> = (0..9)
            .map(|n| Target::job(&format!("j{n}"), format!("jobs/j{n}").into()))
            .collect();
        ts.push(Target::slot("s1-0", Some("slots/s1-0".into()), vec![]));
        e.set_targets(ts, None);
        e.watch(1, Level::Job, vec![], 5, 0);
        // the first opens the files and reads the slow ones
        e.tick(b, 0);
        let own = {
            let r = reads(b);
            reads(b) - r
        };
        let (before, links, taken) = (reads(b), e.devices.links, e.taken());
        for n in 1..=10 {
            e.tick(b, n * 5);
        }
        let read = reads(b) - before - own;
        assert_eq!(e.taken() - taken, 10);
        assert_eq!(
            (read, e.devices.links - links),
            (10 * (4 + 10 * 3), 10 * 2),
            "ten ticks: the reads of files, the links of devices"
        );
    })
    .unwrap();
}

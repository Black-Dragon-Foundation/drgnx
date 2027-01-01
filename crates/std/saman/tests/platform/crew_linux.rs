//! What only Linux can show of a crew: no memory for a thread, and the priority that a helper inherits.

use super::*;

/// The system gives no thread: the caller does all of the work. When there is room again, the next call has its helpers.
#[cfg(target_os = "linux")]
#[test]
fn a_crew_without_threads_does_the_work() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let crew = Crew::default();
    let here = std::thread::current().id();
    let parts = vec![(); 100];
    // no new memory for this process, so none for the stack of a thread
    let was = getrlimit(Resource::As);
    let none = Rlimit {
        current: Some(4096),
        maximum: was.maximum,
    };
    setrlimit(Resource::As, none).unwrap();
    let on = crew.each(4, parts, |()| std::thread::current().id());
    let threads = crew.threads();
    setrlimit(Resource::As, was).unwrap();
    assert_eq!(threads, 0);
    assert_eq!(on.unwrap(), vec![here; 100]);
    let come = Count::default();
    let on = crew.each(4, vec![(); 4], |()| {
        come.add();
        come.wait(4);
        std::thread::current().id()
    });
    assert_eq!(on.unwrap().into_iter().collect::<HashSet<_>>().len(), 4);
    end(crew, 3);
}

/// The helpers have the priority of the thread that made them, also when that one is not the default.
#[cfg(target_os = "linux")]
#[test]
fn the_helpers_inherit_a_priority() {
    use rustix::process::{getpriority_process, setpriority_process};
    // with no process named, Linux answers for the thread that asks
    let mine = || getpriority_process(None).unwrap();
    let before = mine();
    setpriority_process(None, before + 3).unwrap();
    let crew = Crew::default();
    let come = Count::default();
    let all = crew.each(3, vec![(); 3], |()| {
        come.add();
        come.wait(3);
        mine()
    });
    assert_eq!(all.unwrap(), vec![before + 3; 3]);
    end(crew, 2);
}

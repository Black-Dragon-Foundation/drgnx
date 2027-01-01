//! The tests of the task dump on a build that has the trace.

use super::*;

/// The range is the index of the unwinder (its first byte is the version, 1) and more than the index alone.
#[test]
fn the_unwind_tables_of_this_program_are_found() {
    let tables = walk::tables();
    assert_eq!(tables.first(), Some(&1));
    // the index has 8 bytes for each function, after a head of 12: the table that it points to is larger
    let functions = u32::from_ne_bytes(tables[8..12].try_into().unwrap()) as usize;
    assert!(functions > 0);
    assert!(
        tables.len() > 2 * (12 + 8 * functions),
        "{} bytes for {functions} functions",
        tables.len()
    );
}

/// The stall of the workers during a dump: each walk waited for the disk to read the unwind tables. While their reader
/// is at work (the test has its place), a task is asked for no walk, and says that it was polled. A reader that ended
/// before the end of the tables does not count: the next dump reads them itself, and has the frames.
#[test]
fn no_task_walks_its_stack_before_the_unwind_tables_are_read() {
    /// Ends a failure only.
    const WAIT: Duration = Duration::from_secs(20);
    crate::entry(|b| {
        let ex = crate::Executor::new(1).unwrap();
        let (tx, rx) = channel();
        let _task = ex.spawn(
            "parked",
            crate::stall::Named::new("parked".into(), async move {
                tx.send(()).unwrap_or_default();
                tokio::sync::Notify::new().notified().await;
            }),
        );
        assert_eq!(crate::recv_timeout(b, &rx, WAIT), Ok(()));

        let reader = TABLES.reader().expect("no reader is at work");
        let unread = Bounds {
            tables: Duration::ZERO,
            answers: WAIT,
            names: Duration::ZERO,
        };
        let text = ex.handle().task_dump(b, unread);
        assert!(
            text.contains("\ntask `parked`: polled; where it waits is not known"),
            "{text}"
        );

        drop(reader);
        let read = Bounds {
            tables: WAIT,
            ..unread
        };
        let text = ex.handle().task_dump(b, read);
        assert!(text.contains("\ntask `parked`: waits: 1\n"), "{text}");
        ex.shutdown_background();
    })
    .unwrap();
}

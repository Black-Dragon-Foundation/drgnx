//! The shim's report of a connect that failed (the live run of 2026-12-18: SELinux answered `EACCES`, and the stage
//! ran untraced with no word).

use std::io;

use super::super::{NO_RECORDER, no_recorder_errno, no_recorder_line};

/// The line has the fixed start, the errno and the error's words, and it is one line.
#[test]
fn the_report_line_names_the_errno_and_is_one_line() {
    let line = no_recorder_line(&io::Error::from_raw_os_error(13));
    assert!(line.starts_with(NO_RECORDER), "{line}");
    assert!(
        line.starts_with("drgnx-njosn: no recorder: errno=13"),
        "{line}"
    );
    assert!(!line.trim_end().contains('\n'), "{line:?}");
}

/// The helper reads the errno back from the stage's log, among other lines; a log without the line has none.
#[test]
fn the_errno_is_read_back_from_the_log() {
    let line = no_recorder_line(&io::Error::from_raw_os_error(13));
    let log = format!("Compiling x\n{line}\nFinished\n");
    assert_eq!(no_recorder_errno(&log), Some(13));
    assert_eq!(no_recorder_errno("Compiling x\nFinished\n"), None);
    assert_eq!(
        no_recorder_errno("drgnx-njosn: no recorder: errno=x\n"),
        None
    );
}

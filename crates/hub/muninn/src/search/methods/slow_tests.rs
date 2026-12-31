//! The line of an answer for the files that a structural search did not end (task bl-rymk9).
//!
//! test-pattern: pure (D): skipped files in, the line out.

use super::slow_line;
use hrafn::exact::Skip;

#[test]
fn a_search_over_a_files_time_is_said() {
    let skip = |p: &str, why| (p.to_owned(), why);
    assert_eq!(slow_line(&[skip("a.bin", Skip::Binary)]), "");
    assert_eq!(
        slow_line(&[skip("a.c", Skip::Slow)]),
        "not searched to the end, over one file's time: a.c\n"
    );
    assert_eq!(
        slow_line(&[
            skip("a.c", Skip::Slow),
            skip("b.bin", Skip::Binary),
            skip("c.c", Skip::Slow)
        ]),
        "not searched to the end, over one file's time: a.c (+1 more)\n"
    );
}

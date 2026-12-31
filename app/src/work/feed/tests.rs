use runstav::methods::tasks::OutlineAnswer;

use super::*;

fn answer(version: u64) -> Result<OutlineAnswer, String> {
    Ok(OutlineAnswer {
        version,
        ..OutlineAnswer::default()
    })
}

#[test]
fn a_burst_of_changes_is_one_read_and_an_older_answer_is_dropped() {
    let mut feed = Feed::new("project:p".into(), 1);
    let mut last = 0;
    let first = feed.next(&mut last).expect("the first read");
    assert_eq!(first.ids, None);
    feed.changed(["task:a".to_owned()]);
    feed.changed(["task:b".to_owned()]);
    assert_eq!(feed.next(&mut last), None, "one read at a time");
    assert_eq!(feed.answered(first.number, &answer(5)), Taken::Rows);
    let second = feed.next(&mut last).expect("one read for both");
    assert_eq!(second.ids, Some(vec!["task:a".into(), "task:b".into()]));
    assert_eq!(feed.answered(second.number, &answer(4)), Taken::Nothing);
    assert!(feed.next(&mut last).is_some(), "asked again");
}

#[test]
fn a_note_of_an_agent_reads_nothing() {
    let mut feed = Feed::new("project:p".into(), 1);
    let mut last = 0;
    let first = feed.next(&mut last).expect("the first read");
    feed.answered(first.number, &answer(1));
    feed.changed(["note:x".to_owned()]);
    assert_eq!(feed.next(&mut last), None);
}

#[test]
fn after_a_failed_read_the_feed_waits_for_the_next_change() {
    let mut feed = Feed::new("project:p".into(), 1);
    let mut last = 0;
    let first = feed.next(&mut last).expect("the first read");
    let failed = feed.answered(first.number, &Err("down".into()));
    assert_eq!(failed, Taken::Failed("down".into()));
    assert_eq!(feed.next(&mut last), None);
    feed.changed(["task:a".to_owned()]);
    assert!(feed.next(&mut last).is_some());
}

//! A unit job's `finished` holds the owner for no tree-sized work: its units' keys come from the plan the owner made at
//! the listing, never from a second walk of the tree (the installed hub, 2026-12-21: one `finished` of a build of 170
//! units held the owner for 58 s, its keys made again from 6247 files). test-pattern: [D] pure, a link fed by hand; the
//! owner's own real-clock table of what each kind of message took.

use super::*;
use forseti::passkey::TreeFile;

/// A workspace of N units, each depending on the D before it, each with F files: its `units` text and its files.
fn deep(n: usize, d: usize, f: usize) -> (String, Vec<TreeFile>) {
    let mut text = String::new();
    let mut files = Vec::new();
    for i in 0..n {
        let deps: Vec<String> = (i.saturating_sub(d)..i).map(|j| format!("u{j}")).collect();
        text.push_str(&format!("u{i} u{i} {}\n", deps.join(" ")));
        for k in 0..f {
            files.push(TreeFile::new(
                format!("u{i}/f{k}"),
                0o100644,
                format!("b{i}-{k}"),
            ));
        }
    }
    (text, files)
}

// [D] the `finished` of a job of 150 units (each depending on the 30 before it, 6000 files) ends within the control
// plane's 250 ms stall bound, and its units' passes are kept at the keys of its plan
#[test]
fn a_unit_jobs_finished_does_no_tree_sized_work_on_the_owner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            let (text, files) = deep(150, 30, 40);
            let mut s = unit_job_as("x1", forseti::Role::Gate);
            if let Some(u) = s.place.pack.as_mut().and_then(|p| p.units.as_mut()) {
                u.files = Some(Arc::new(files.clone()));
            }
            let (r, _) = listed_plan_of(b, &q, &mut heard, s, &text, None, 1).await;
            let rows: Vec<String> = (0..150).map(|i| format!("u{i}::t")).collect();
            let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
            passed(&q, &r, &rows);
            let took = q.kinds.spent("finished");
            assert_eq!(took.count, 1, "{took:?}");
            assert!(
                took.longest < std::time::Duration::from_millis(250),
                "the owner spent {} ms on the `finished`",
                took.longest.as_millis()
            );
            let left = q.core(move |st| {
                st.store
                    .green(&unit_stage(forseti::Role::Gate), "t1", &files, 120, None)
            });
            assert_eq!(left, Some(vec![]), "every unit's pass is kept");
        })
    })
    .unwrap();
}

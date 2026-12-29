//! Ordered changes by handle: what goes in, what is refused and what the later changes of a call are moved by.
//!
//! test-pattern: pure (A). Texts and changes in, texts and outcomes out.

const MAIN: crate::handle::Checkout = crate::handle::Checkout::main();

use super::*;
use crate::ledger::{diff, lines};

mod text;

/// A file of N lines, `line 1` to `line N`.
fn file(n: u32) -> String {
    (1..=n).map(|i| format!("line {i}\n")).collect()
}

/// The handle of lines START to END of TEXT, as an agent that read them has it.
fn h(text: &str, start: u32, end: u32) -> Handle {
    Handle::in_file("a.rs", None, text, start, end)
}

fn texts(text: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("a.rs".to_owned(), text.to_owned())])
}

fn no_old(_: &Handle) -> Option<String> {
    None
}

#[test]
fn three_changes_in_one_file_are_one_call_and_move_the_later_handles() {
    let f = file(10);
    let mut t = texts(&f);
    let changes = [
        Change {
            at: Target::Handle(h(&f, 2, 3)),
            new: "two\nmore\nthree\n".to_owned(),
        },
        Change {
            at: Target::Handle(h(&f, 5, 5)),
            new: "five\nfive b\n".to_owned(),
        },
        Change {
            at: Target::Handle(h(&f, 8, 9)),
            new: "eight\n".to_owned(),
        },
    ];
    let out = apply(&mut t, &changes, &no_old);
    assert_eq!(
        t["a.rs"],
        "line 1\ntwo\nmore\nthree\nline 4\nfive\nfive b\nline 6\nline 7\neight\nline 10\n"
    );
    let at = |start: u32, end: u32, was: (u32, u32)| Outcome::In {
        handle: h(&t["a.rs"], start, end),
        moved: None,
        place: None,
        replaced: None,
        places: None,
        short: crate::handle::Index::new(&t["a.rs"]).short_key(start, end),
        was: Some(was),
        inside: false,
    };
    // the handles name the lines as the call leaves them, and what was replaced where the count differs
    assert_eq!(
        out,
        vec![at(2, 4, (2, 3)), at(6, 7, (5, 5)), at(10, 10, (8, 9))]
    );
}

#[test]
fn a_stale_handle_is_refused_with_the_current_handle_and_a_diff_and_the_others_go_in() {
    let f = file(8);
    let old = "OLD2\nOLD3\n";
    let stale = Handle::of("a.rs", None, old, 2, 3);
    let mut t = texts(&f);
    let changes = [
        Change {
            at: Target::Handle(stale.clone()),
            new: "x\n".to_owned(),
        },
        Change {
            at: Target::Handle(h(&f, 6, 6)),
            new: "six\n".to_owned(),
        },
    ];
    let sent = |g: &Handle| (g == &stale).then(|| old.to_owned());
    let out = apply(&mut t, &changes, &sent);
    assert_eq!(out.len(), 2, "{out:?}");
    assert_eq!(
        out[0],
        Outcome::Refused {
            why: RefuseWhy::HashDiffers,
            current: Some(h(&f, 2, 3)),
            diff: Some(format!(
                "{}{}",
                diff(old, "line 2\nline 3\n", 2),
                place_of("line 2\nline 3\n", 2)
            )),
        }
    );
    assert!(matches!(out[1], Outcome::In { .. }), "{out:?}");
    // the refused change is out; the other is in
    assert_eq!(
        t["a.rs"],
        "line 1\nline 2\nline 3\nline 4\nline 5\nsix\nline 7\nline 8\n"
    );
}

#[test]
fn a_later_change_inside_a_range_that_an_earlier_change_removed_is_refused() {
    let f = file(30);
    let mut t = texts(&f);
    let changes = [
        Change {
            at: Target::Range {
                path: "a.rs".to_owned(),
                start: 10,
                end: 20,
            },
            new: String::new(),
        },
        Change {
            at: Target::Handle(h(&f, 15, 18)),
            new: "x\n".to_owned(),
        },
    ];
    let out = apply(&mut t, &changes, &no_old);
    assert!(matches!(out[0], Outcome::In { .. }), "{out:?}");
    assert_eq!(
        out[1],
        Outcome::Refused {
            why: RefuseWhy::RangeRemovedBy(0),
            current: None,
            diff: None,
        }
    );
    let expect: String = (1..=9)
        .chain(21..=30)
        .map(|i| format!("line {i}\n"))
        .collect();
    assert_eq!(t["a.rs"], expect);
}

#[test]
fn a_new_file_a_path_outside_the_worktree_and_a_missing_file_are_refused_by_their_reasons() {
    let mut t = texts(&file(3));
    let changes = [
        Change {
            at: Target::NewFile {
                path: "b.rs".to_owned(),
            },
            new: "fn b() {}\n".to_owned(),
        },
        Change {
            at: Target::NewFile {
                path: "a.rs".to_owned(),
            },
            new: "x\n".to_owned(),
        },
        Change {
            at: Target::Range {
                path: "../x.rs".to_owned(),
                start: 1,
                end: 1,
            },
            new: "x\n".to_owned(),
        },
        Change {
            at: Target::Range {
                path: "gone.rs".to_owned(),
                start: 1,
                end: 1,
            },
            new: "x\n".to_owned(),
        },
        Change {
            at: Target::Range {
                path: "a.rs".to_owned(),
                start: 3,
                end: 9,
            },
            new: "x\n".to_owned(),
        },
    ];
    let out = apply(&mut t, &changes, &no_old);
    let why = |o: &Outcome| match o {
        Outcome::Refused { why, .. } => Some(why.clone()),
        Outcome::In { .. } => None,
    };
    assert_eq!(out.len(), 5, "{out:?}");
    assert_eq!(why(&out[0]), None);
    assert_eq!(t["b.rs"], "fn b() {}\n");
    assert_eq!(why(&out[1]), Some(RefuseWhy::FileExists));
    assert_eq!(why(&out[2]), Some(RefuseWhy::PathOutsideWorktree));
    assert_eq!(why(&out[3]), Some(RefuseWhy::NoSuchFile));
    assert_eq!(why(&out[4]), Some(RefuseWhy::PastEnd));
    assert_eq!(t["a.rs"], file(3));
}

#[test]
fn an_insert_goes_after_its_line_and_two_inserts_at_one_place_keep_the_order_of_the_call() {
    let f = file(3);
    let mut t = texts(&f);
    let ins = |after: u32, new: &str| Change {
        at: Target::Insert {
            path: "a.rs".to_owned(),
            after,
        },
        new: new.to_owned(),
    };
    let out = apply(
        &mut t,
        &[ins(1, "a\n"), ins(1, "b\n"), ins(0, "top\n")],
        &no_old,
    );
    assert!(
        out.iter().all(|o| matches!(o, Outcome::In { .. })),
        "{out:?}"
    );
    assert_eq!(t["a.rs"], "top\nline 1\na\nb\nline 2\nline 3\n");
}

#[test]
fn a_patch_without_line_numbers_applies_by_its_context() {
    let text = "fn a() {\n    one();\n    two();\n    three();\n}\n";
    let t = texts(text);
    let patch = "*** Begin Patch\n*** Update File: a.rs\n@@ fn a()\n     one();\n-    two();\n+    two(2);\n+    two_b();\n     three();\n*** End Patch\n";
    let changes = patch_to_changes(&t, patch).expect("a patch by its context");
    // the context is not part of the change: only the lines that differ
    assert_eq!(
        changes,
        vec![Change {
            at: Target::Range {
                path: "a.rs".to_owned(),
                start: 3,
                end: 3
            },
            new: "    two(2);\n    two_b();\n".to_owned()
        }]
    );
    let mut t = t;
    let out = apply(&mut t, &changes, &no_old);
    assert!(matches!(out[0], Outcome::In { .. }), "{out:?}");
    assert_eq!(
        t["a.rs"],
        "fn a() {\n    one();\n    two(2);\n    two_b();\n    three();\n}\n"
    );
}

#[test]
fn a_patch_hunk_that_matches_no_place_or_two_places_is_an_error_that_names_it() {
    let t = texts("x\ny\nx\ny\n");
    let none = "*** Begin Patch\n*** Update File: a.rs\n@@\n-z\n+w\n*** End Patch\n";
    let two = "*** Begin Patch\n*** Update File: a.rs\n@@\n x\n-y\n+w\n*** End Patch\n";
    let e1 = patch_to_changes(&t, none)
        .expect_err("no place")
        .to_string();
    assert!(e1.contains("a.rs") && e1.contains("no place"), "{e1}");
    let e2 = patch_to_changes(&t, two)
        .expect_err("two places")
        .to_string();
    assert!(e2.contains("a.rs") && e2.contains("more than one"), "{e2}");
    // a file the patch adds
    let add = "*** Begin Patch\n*** Add File: n.rs\n+one\n+two\n*** End Patch\n";
    let changes = patch_to_changes(&t, add).expect("an added file");
    assert_eq!(
        changes,
        vec![Change {
            at: Target::NewFile {
                path: "n.rs".to_owned()
            },
            new: "one\ntwo\n".to_owned()
        }]
    );
}

/// The form of `git diff` is taken: a changed file and a new one, with git's own lines between them.
#[test]
fn a_patch_in_the_form_of_git_is_taken() {
    let t = texts("one\ntwo\n-- three\nfour");
    let patch = "diff --git a/a.rs b/a.rs\nindex 1..2 100644\n--- a/a.rs\n+++ b/a.rs\n@@ -1,4 +1,4 @@\n one\n-two\n+TWO\n \
                 -- three\n four\n\\ No newline at end of file\ndiff --git a/n.rs b/n.rs\nnew file mode 100644\nindex \
                 0..3\n--- /dev/null\n+++ b/n.rs\n@@ -0,0 +1 @@\n+new\n";
    let read = Patch::read(patch).unwrap();
    assert_eq!(read.paths(), ["a.rs", "n.rs"]);
    let mut t = t;
    let changes = read.changes(&t).unwrap();
    apply(&mut t, &changes, &no_old);
    assert_eq!(t["a.rs"], "one\nTWO\n-- three\nfour");
    assert_eq!(t["n.rs"], "new\n");

    // names with no `a/` and `b/`, as an agent writes them; a removed line that begins with `--` stays one
    let plain = "--- a.rs\n+++ a.rs\n@@\n TWO\n--- three\n+three\n";
    let changes = patch_to_changes(&t, plain).unwrap();
    apply(&mut t, &changes, &no_old);
    assert_eq!(t["a.rs"], "one\nTWO\nthree\nfour");
}

/// What a patch in the form of git cannot do here is refused, and never left out in silence.
#[test]
fn a_git_patch_that_removes_renames_or_makes_an_empty_file_is_refused() {
    for patch in [
        "--- a/a.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-one\n",
        "--- a/a.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-one\n+two\n",
        "diff --git a/a.rs b/b.rs\nsimilarity index 100%\nrename from a.rs\nrename to b.rs\n",
        "diff --git a/n.rs b/n.rs\nnew file mode 100644\nindex 0..0\n",
    ] {
        let e = Patch::read(patch).err().expect(patch).to_string();
        assert!(e.contains("not supported"), "{e}");
    }
    let e = Patch::read("+one\n").err().unwrap().to_string();
    assert!(e.contains("--- a/PATH"), "{e}");
}

/// In a counted hunk a removed `-- x` and an added `++ y` are lines of the file, no header; a change of only the final
/// newline is refused.
#[test]
fn a_hunk_keeps_its_lines_and_a_change_of_only_the_final_newline_is_refused() {
    let mut t = texts("a\n-- x\nb\n");
    let patch = "--- a/a.rs\n+++ b/a.rs\n@@ -1,3 +1,3 @@\n a\n--- x\n+++ y\n b\n";
    let changes = patch_to_changes(&t, patch).unwrap();
    apply(&mut t, &changes, &no_old);
    assert_eq!(t["a.rs"], "a\n++ y\nb\n");

    let newline = "--- a/a.rs\n+++ b/a.rs\n@@ -3 +3 @@\n-b\n\\ No newline at end of file\n+b\n";
    let e = patch_to_changes(&t, newline).err().unwrap().to_string();
    assert!(e.contains("final newline"), "{e}");
}

/// A refusal of a call in another form gives the call that goes in.
#[test]
fn a_refused_edit_says_the_next_call() {
    let refused = |args: serde_json::Value| changes_from_args(&args).unwrap_err().to_string();
    // the place of one line, as a search shows it
    let e = refused(serde_json::json!({"changes": [
        {"handle": "H:src/a.rs:79@2d26f3.3.c9286ec4c9286ec4~c03be5b9a0b5", "new": "x\n"}
    ]}));
    for word in ["code op=read", r#""path":"src/a.rs""#, r#""lines":"79-79""#] {
        assert!(e.contains(word), "{word}: {e}");
    }
    let e = refused(serde_json::json!({"changes": [{"handle": "a.rs", "new": "x\n"}]}));
    assert!(e.contains("code op=read"), "{e}");
    for args in [
        serde_json::json!({"edits": []}),
        serde_json::json!({"changes": [{"path": "a.rs", "old": "a", "new": "b", "after": 1}]}),
        serde_json::json!({"changes": [{"path": "a.rs", "new": "b"}]}),
    ] {
        let e = refused(args);
        assert!(e.contains(EDIT_CALL), "{e}");
    }
    // the call that is shown has the form that is taken
    let shown = EDIT_CALL.strip_prefix("change op=edit args=").unwrap();
    let held = MAIN.proof_line(Some("src/a.rs"), &h(&file(12), 10, 12));
    let shown = shown.replace("src/a.rs@10-20 \u{2026}", &held);
    assert!(changes_from_args(&serde_json::from_str(&shown).unwrap()).is_ok());
}

#[test]
fn an_outcome_is_one_line_and_a_refusal_names_the_current_handle() {
    let f = file(3);
    let ok = Outcome::In {
        handle: h(&f, 1, 2),
        moved: None,
        place: None,
        replaced: None,
        places: None,
        short: None,
        was: None,
        inside: false,
    };
    assert_eq!(ok.line(&MAIN), format!("in {}", h(&f, 1, 2).text(&MAIN)));
    let refused = Outcome::Refused {
        why: RefuseWhy::HashDiffers,
        current: Some(h(&f, 1, 2)),
        diff: Some("@@ -1,1 +1,1 @@\n-a\n+b\n".to_owned()),
    };
    assert_eq!(
        refused.line(&MAIN),
        format!(
            "refused (hash differs) current {}\n@@ -1,1 +1,1 @@\n-a\n+b\n",
            h(&f, 1, 2).text(&MAIN)
        )
    );
    let gone = Outcome::Refused {
        why: RefuseWhy::RangeRemovedBy(0),
        current: None,
        diff: None,
    };
    assert_eq!(gone.line(&MAIN), "refused (range removed by change 1)");
}

/// A stale handle that is of the editor's unsaved lines is named as that; a handle that is of no text is stale.
#[test]
fn a_handle_of_unsaved_text_is_refused_by_that_name() {
    let f = file(3);
    let typed = "line 1\nTYPED\nline 3\n";
    let changes = [
        Change {
            at: Target::Handle(h(typed, 2, 2)),
            new: "x\n".to_owned(),
        },
        Change {
            at: Target::Handle(h("a\nb\nc\n", 3, 3)),
            new: "y\n".to_owned(),
        },
    ];
    let mut t = texts(&f);
    let mut out = apply(&mut t, &changes, &no_old);
    name_unsaved(
        &changes,
        &mut out,
        &[("a.rs".to_owned(), std::sync::Arc::from(typed.as_bytes()))],
    );
    let why = |o: &Outcome| match o {
        Outcome::Refused { why, .. } => Some(why.clone()),
        Outcome::In { .. } => None,
    };
    assert_eq!(why(&out[0]), Some(RefuseWhy::Unsaved), "{out:?}");
    assert_eq!(why(&out[1]), Some(RefuseWhy::HashDiffers), "{out:?}");
    assert_eq!(t["a.rs"], f, "neither change went in");
}

/// The keys that the schema of `change op=edit` names, at every depth.
fn keys_of(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, x) in m {
                out.push(k.clone());
                keys_of(x, out);
            }
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| keys_of(x, out)),
        _ => {}
    }
}

#[test]
fn an_edit_names_its_place_and_a_handle_takes_no_old_text() {
    let mut keys = Vec::new();
    keys_of(&edit_args_schema(), &mut keys);
    for want in [
        "changes", "at", "from", "to", "old", "after", "edits", "handle", "path", "lines",
        "create", "new",
    ] {
        assert!(keys.iter().any(|k| k == want), "no `{want}` in {keys:?}");
    }
    for old in ["old_string", "old_text", "before", "find"] {
        assert!(!keys.iter().any(|k| k == old), "`{old}` is in {keys:?}");
    }
    // `old` is a place of an `at`: with a handle it is refused, by the key
    let f = file(3);
    let with_old = serde_json::json!({"changes": [{"handle": h(&f, 1, 1).text(&MAIN), "old": "line 1\n", "new": "x\n"}]});
    let e = changes_from_args(&with_old).unwrap_err().to_string();
    assert!(e.contains("old"), "{e}");
}

#[test]
fn the_request_of_an_edit_is_the_changes_in_the_order_given() {
    let f = file(6);
    let args = serde_json::json!({"changes": [
        {"handle": h(&f, 2, 3).text(&MAIN), "new": "x\n"},
        {"path": "a.rs", "lines": "5-6", "new": "y\n"},
        {"path": "a.rs", "after": 0, "new": "top\n"},
        {"path": "b.rs", "create": true, "new": "fresh\n"},
    ]});
    assert_eq!(
        changes_from_args(&args).unwrap(),
        vec![
            Change {
                at: Target::Handle(h(&f, 2, 3)),
                new: "x\n".to_owned()
            },
            Change {
                at: Target::Range {
                    path: "a.rs".into(),
                    start: 5,
                    end: 6
                },
                new: "y\n".to_owned()
            },
            Change {
                at: Target::Insert {
                    path: "a.rs".into(),
                    after: 0
                },
                new: "top\n".to_owned()
            },
            Change {
                at: Target::NewFile {
                    path: "b.rs".into()
                },
                new: "fresh\n".to_owned()
            },
        ]
    );
    // a change that names no place, or two places, is an error that names its number
    for bad in [
        serde_json::json!({"changes": [{"new": "x\n"}]}),
        serde_json::json!({"changes": [{"handle": h(&f, 1, 1).text(&MAIN), "path": "a.rs", "new": "x\n"}]}),
        serde_json::json!({"changes": []}),
    ] {
        assert!(changes_from_args(&bad).is_err(), "{bad}");
    }
}

/// A file whose last line has no line end keeps that when its end changes; lines put after it do not join it.
#[test]
fn a_last_line_with_no_line_end_stays_so_and_is_not_joined() {
    let mut t = texts("one\ntwo");
    let at = |start: u32, end: u32| Target::Range {
        path: "a.rs".to_owned(),
        start,
        end,
    };
    let change = Change {
        at: at(2, 2),
        new: "TWO".to_owned(),
    };
    apply(&mut t, &[change], &no_old);
    assert_eq!(t["a.rs"], "one\nTWO");
    let after = Change {
        at: Target::Insert {
            path: "a.rs".to_owned(),
            after: 2,
        },
        new: "three\n".to_owned(),
    };
    apply(&mut t, &[after], &no_old);
    assert_eq!(t["a.rs"], "one\nTWO\nthree\n");
}

/// The changes of a call, as an agent writes them.
fn asked(changes: serde_json::Value) -> Vec<Change> {
    changes_from_args(&serde_json::json!({ "changes": changes })).unwrap()
}

fn covering(text: &str, start: u32, end: u32, was: Option<(u32, u32)>) -> Outcome {
    Outcome::In {
        handle: h(text, start, end),
        moved: None,
        place: None,
        replaced: None,
        places: None,
        short: crate::handle::Index::new(text).short_key(start, end),
        was,
        inside: false,
    }
}

/// `change` of the path, the old text and the new one, with no proof, over TEXT.
fn old_new(text: &str, old: &str, new: &str) -> (String, Outcome) {
    let mut t = texts(text);
    let mut out = apply(
        &mut t,
        &asked(serde_json::json!([{"path": "a.rs", "old": old, "new": new}])),
        &no_old,
    );
    (t.remove("a.rs").unwrap(), out.remove(0))
}

fn refused_why(out: &Outcome) -> Option<&RefuseWhy> {
    match out {
        Outcome::Refused { why, .. } => Some(why),
        Outcome::In { .. } => None,
    }
}

#[test]
fn an_old_text_with_no_proof_goes_in_when_it_stands_once() {
    let (text, out) = old_new("a\nfoo bar\nc\n", "foo bar", "foo baz");
    assert_eq!(text, "a\nfoo baz\nc\n");
    assert!(matches!(out, Outcome::In { inside: false, .. }), "{out:?}");
}

#[test]
fn an_old_text_that_stands_twice_is_refused_with_its_lines() {
    let file = "x\nfoo\ny\nfoo\n";
    let (text, out) = old_new(file, "foo", "bar");
    assert_eq!(text, file);
    assert_eq!(refused_why(&out), Some(&RefuseWhy::ManyInFile(vec![2, 4])));
    let (text, out) = old_new(file, "gone", "bar");
    assert_eq!(text, file);
    assert_eq!(refused_why(&out), Some(&RefuseWhy::NotInFile));
    let (_, out) = old_new(file, "", "bar");
    assert_eq!(refused_why(&out), Some(&RefuseWhy::OldEmpty));
}

#[test]
fn an_old_text_of_more_than_forty_lines_is_refused() {
    let lines: String = (1..=41).map(|i| format!("line {i}\n")).collect();
    let (text, out) = old_new(&lines, &lines, "x\n");
    assert_eq!(text, lines);
    assert_eq!(refused_why(&out), Some(&RefuseWhy::OldTooLong));
    assert!(out.line(&MAIN).contains("more than 40 lines"), "{out:?}");
    // empty lines at its end are lines of it too
    let padded = format!("line 1\n{}", "\n".repeat(40));
    let (_, out) = old_new(&padded, &padded, "x\n");
    assert_eq!(refused_why(&out), Some(&RefuseWhy::OldTooLong));
    let forty: String = (1..=40).map(|i| format!("line {i}\n")).collect();
    let (text, _) = old_new(&forty, &forty, "x\n");
    assert_eq!(text, "x\n");
}

#[test]
fn an_old_text_of_a_file_of_windows_ends_keeps_them() {
    let (text, _) = old_new("a\r\nb\r\nc\r\n", "b", "B\nD");
    assert_eq!(text, "a\r\nB\r\nD\r\nc\r\n");
}

#[test]
fn an_old_text_inside_a_longer_name_is_said() {
    let (text, out) = old_new("let total = 1;\n", "tot", "sub");
    assert_eq!(text, "let subal = 1;\n");
    assert!(out.line(&MAIN).ends_with(INSIDE), "{}", out.line(&MAIN));
}

#[test]
fn unsaved_text_of_the_editor_is_the_files_text_for_an_old_text() {
    let changes = asked(serde_json::json!([{"path": "a.rs", "old": "typed", "new": "x"}]));
    let held = |text: &str| {
        vec![(
            "a.rs".to_owned(),
            std::sync::Arc::<[u8]>::from(text.as_bytes()),
        )]
    };
    let (at, why) = on_unsaved(&changes, &held("typed\n")).unwrap();
    assert_eq!(at, 0);
    assert!(why.contains("not saved"), "{why}");
    let (_, why) = on_unsaved(&changes, &held("typed typed\n")).unwrap();
    assert!(why.contains("stands at lines 1, 1"), "{why}");
    assert_eq!(on_unsaved(&changes, &[]), None);
}

/// A short proof whose text was swapped into another place of the file writes nothing, by any form of the change.
#[test]
fn a_short_proof_does_not_change_a_line_that_was_not_shown() {
    let read = "[a]\nenabled = true\n[b]\nenabled = false\n";
    let now = "[a]\nenabled = false\n[b]\nenabled = true\n";
    let index = crate::handle::Index::new(read);
    let line = MAIN.short_line(Some("a.rs"), &h(read, 2, 2), index.short_key(2, 2));
    let at = MAIN.unsalt(&line).unwrap();
    for place in [
        serde_json::json!({"at": at, "new": "enabled = maybe"}),
        serde_json::json!({"at": at, "old": "true", "new": "maybe"}),
        serde_json::json!({"at": at, "from": "enabled = true", "new": "enabled = maybe\n"}),
    ] {
        let mut t = texts(now);
        let out = apply(&mut t, &asked(serde_json::json!([place])), &no_old);
        assert!(matches!(out[0], Outcome::Refused { .. }), "{out:?}");
        assert_eq!(t["a.rs"], now);
    }
}

/// The new lines of a change end as the lines that they replace, also in a file that has both ends.
#[test]
fn a_changed_line_keeps_its_own_line_end() {
    let f = "one\ntwo\r\nthree\n";
    let mut t = texts(f);
    let changes = [Change {
        at: Target::Handle(h(f, 2, 2)),
        new: "TWO\n".to_owned(),
    }];
    apply(&mut t, &changes, &no_old);
    assert_eq!(t["a.rs"], "one\nTWO\r\nthree\n");
}

/// A file of `\r\n` with no line end at its end keeps `\r\n` when its last lines change and when lines go below them.
#[test]
fn a_file_of_windows_ends_keeps_them_at_its_last_line() {
    let f = "a\r\nb";
    let mut t = texts(f);
    let changes = [Change {
        at: Target::Handle(h(f, 1, 2)),
        new: "x\ny".to_owned(),
    }];
    apply(&mut t, &changes, &no_old);
    assert_eq!(t["a.rs"], "x\r\ny");
}

#[test]
fn lines_below_a_last_line_of_windows_get_the_same_end() {
    let f = "a\r\nb";
    let mut t = texts(f);
    let out = apply(
        &mut t,
        &asked(serde_json::json!([{"path": "a.rs", "after": 2, "new": "c"}])),
        &no_old,
    );
    assert!(matches!(out[0], Outcome::In { .. }), "{out:?}");
    assert_eq!(t["a.rs"], "a\r\nb\r\nc");
}

#[test]
fn a_part_of_a_handle_is_named_by_the_files_line_numbers_and_the_answer_holds_the_whole_range() {
    let f = file(20);
    let held = h(&f, 5, 12).text(&MAIN);
    let mut t = texts(&f);
    // two parts of one handle, judged against the text as the call found it, after a change that moves them down
    let out = apply(
        &mut t,
        &asked(serde_json::json!([
            {"handle": h(&f, 1, 1).text(&MAIN), "new": "top\ntop b\n"},
            {"handle": held, "lines": "7-8", "new": "x\nx2\nx3\n"},
            {"handle": held, "after": 10, "new": "y\n"},
        ])),
        &no_old,
    );
    let now = t["a.rs"].clone();
    assert_eq!(
        lines(&now, 6, 15),
        "line 5\nline 6\nx\nx2\nx3\nline 9\nline 10\ny\nline 11\nline 12\n",
        "{out:?}"
    );
    // the range the agent held, as the call leaves it: the next change needs no read
    assert_eq!(out[1], covering(&now, 6, 15, Some((7, 8))), "{out:?}");
    assert_eq!(out[2], covering(&now, 6, 15, None), "{out:?}");
    let next = asked(serde_json::json!([
        {"handle": h(&now, 6, 15).text(&MAIN), "lines": "15-15", "new": "last\n"},
    ]));
    let out = apply(&mut t, &next, &no_old);
    assert!(matches!(out[0], Outcome::In { .. }), "{out:?}");
    assert_eq!(lines(&t["a.rs"], 15, 16), "last\nline 13\n");
}

#[test]
fn a_line_outside_the_handles_range_is_refused_with_the_range() {
    let f = file(20);
    let held = h(&f, 5, 12).text(&MAIN);
    let mut t = texts(&f);
    let out = apply(
        &mut t,
        &asked(serde_json::json!([
            {"handle": held, "lines": "4-5", "new": "x\n"},
            {"handle": held, "lines": "12-13", "new": "x\n"},
            {"handle": held, "after": 4, "new": "x\n"},
            {"handle": held, "after": 13, "new": "x\n"},
        ])),
        &no_old,
    );
    for o in &out {
        assert!(
            o.line(&MAIN).contains("outside the handle's range 5-12"),
            "{out:?}"
        );
    }
    assert_eq!(t["a.rs"], f);
}

#[test]
fn a_part_is_refused_when_any_line_of_the_handles_range_changed() {
    let f = file(20);
    let changed = f.replace("line 12\n", "line twelve\n");
    let mut t = texts(&changed);
    // line 6 is as it was; line 12, which the change does not name, is not
    let out = apply(
        &mut t,
        &asked(
            serde_json::json!([{"handle": h(&f, 5, 12).text(&MAIN), "lines": "6-6", "new": "x\n"}]),
        ),
        &no_old,
    );
    assert_eq!(
        out[0],
        Outcome::Refused {
            why: RefuseWhy::HashDiffers,
            current: Some(h(&changed, 5, 12)),
            // the lines that the handle names, with their text: no handle goes out without it
            diff: Some(place_of(
                &changed
                    .split_inclusive('\n')
                    .skip(4)
                    .take(8)
                    .collect::<String>(),
                5
            )),
        }
    );
    assert_eq!(t["a.rs"], changed);
}

#[test]
fn parts_that_overlap_are_refused() {
    let f = file(20);
    let held = h(&f, 5, 12).text(&MAIN);
    let mut t = texts(&f);
    let out = apply(
        &mut t,
        &asked(serde_json::json!([
            {"handle": held, "lines": "6-8", "new": "x\n"},
            {"handle": held, "lines": "8-9", "new": "y\n"},
        ])),
        &no_old,
    );
    assert!(
        out[1].line(&MAIN).contains("removed by change 1"),
        "{out:?}"
    );
    assert_eq!(lines(&t["a.rs"], 5, 7), "line 5\nx\nline 9\n");
}

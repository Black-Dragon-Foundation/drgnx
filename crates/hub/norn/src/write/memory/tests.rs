//! The memory writer's rules: what a write refuses, identity by (scope, name), renames, `[[links]]`, recaps and dead
//! ends.
//!
//! test-pattern: a schema-7 database in memory (`tracker::tests::Fx`), each write in its own committed tx.

use urdr::graph::Tx;

use super::*;
use crate::scope::testkit::guard;
use crate::tracker::tests::Fx;

fn as_<R>(
    fx: &mut Fx,
    caller: &Caller,
    f: impl FnOnce(&mut Tx<'_>) -> Result<R, Refused>,
) -> Result<R, Refused> {
    let mut tx = Tx::for_test(&mut fx.c, caller.tx_meta("test:memory"), guard());
    let r = f(&mut tx);
    if r.is_ok() {
        tx.commit_for_test().unwrap();
    }
    r
}

fn fields(name: &str, body: &str) -> MemoryFields {
    MemoryFields {
        name: name.into(),
        mem_type: MemType::Project,
        description: format!("what {name} says"),
        body: body.into(),
        why: None,
        how: None,
        source: Source::default(),
        scope: Scope::Org,
        authority: Authority::Fact,
        anchors: Vec::new(),
        do_not_recall: false,
        derived_from: Vec::new(),
    }
}

const BODY: &str = "Hrafn embeds the newer edits at query time, so recall is never stale.";

fn refusal(r: Result<Written, Refused>) -> String {
    r.expect_err("the write is refused").to_string()
}

#[test]
fn memory_forget_keeps_history_and_a_reason() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let w = as_(&mut fx, &user, |tx| {
        write(tx, fields("a-fact", BODY), None, &user)
    })
    .unwrap();
    let st = as_(&mut fx, &user, |tx| {
        forget(tx, &w.id, "it was wrong", &user)
    })
    .unwrap();
    assert!(matches!(st, State::Invalid { .. }));
    let m = read(&fx.c, &w.id).unwrap().unwrap();
    assert_eq!(m.fields.body, BODY, "the body stays");
    assert!(!m.state.is_active());
    // written over once forgotten: refused, history stays
    let got = refusal(as_(&mut fx, &user, |tx| {
        write(tx, fields("a-fact", BODY), None, &user)
    }));
    assert!(got.contains("keeps its history"), "{got}");
}

#[test]
fn a_rule_needs_the_users_words() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let mut f = fields("a-rule", BODY);
    f.authority = Authority::Rule;
    let got = refusal(as_(&mut fx, &user, |tx| write(tx, f.clone(), None, &user)));
    assert!(got.contains("user's own words"), "{got}");
    f.source.words = Some("never do that again".into());
    let w = as_(&mut fx, &user, |tx| write(tx, f, None, &user)).unwrap();
    assert!(w.created);
}

#[test]
fn a_capture_writes_only_observations() {
    let mut fx = Fx::new();
    let agent = fx.agent("s");
    let mut f = fields("a-capture", BODY);
    let got = refusal(as_(&mut fx, &agent, |tx| {
        write(tx, f.clone(), Some(CandidateWhy::UserCorrection), &agent)
    }));
    assert!(got.contains("observation"), "{got}");
    f.authority = Authority::Observation;
    let w = as_(&mut fx, &agent, |tx| {
        write(tx, f, Some(CandidateWhy::UserCorrection), &agent)
    })
    .unwrap();
    let m = read(&fx.c, &w.id).unwrap().unwrap();
    assert_eq!(m.state.word(), "candidate");
    assert_eq!(list(&fx.c, None, Some("candidate")).unwrap().len(), 1);
    assert!(list(&fx.c, None, Some("active")).unwrap().is_empty());
}

#[test]
fn a_body_leaning_on_outside_context_is_refused_with_the_reason() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let got = refusal(as_(&mut fx, &user, |tx| {
        write(
            tx,
            fields("lean", "as noted above, this fixes it"),
            None,
            &user,
        )
    }));
    assert!(got.contains("as noted above"), "{got}");
    assert!(list(&fx.c, None, None).unwrap().is_empty());
}

#[test]
fn a_candidate_body_gets_the_same_check() {
    let mut fx = Fx::new();
    let agent = fx.agent("s");
    let mut f = fields("lean-cand", "as noted above, this fixes it");
    f.authority = Authority::Observation;
    let got = refusal(as_(&mut fx, &agent, |tx| {
        write(tx, f, Some(CandidateWhy::FixRounds(2)), &agent)
    }));
    assert!(got.contains("as noted above"), "{got}");
}

#[test]
fn a_secret_in_a_memory_body_is_refused() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let secret = format!("pass{}={}", "word", "hunter2-hunter2");
    assert!(runstav::secrets::looks_like_secret(&secret).is_some());
    let body = format!("The deploy script uses {secret} in its environment file.");
    let got = refusal(as_(&mut fx, &user, |tx| {
        write(tx, fields("leaky", &body), None, &user)
    }));
    assert!(got.contains("looks like a secret"), "{got}");
}

#[test]
fn memory_confirm_sets_confirmed_at_and_promotes_a_candidate() {
    let mut fx = Fx::new();
    let agent = fx.agent("s");
    let mut f = fields("cand", BODY);
    f.authority = Authority::Observation;
    let w = as_(&mut fx, &agent, |tx| {
        write(tx, f, Some(CandidateWhy::UserCorrection), &agent)
    })
    .unwrap();
    let user = fx.user(fx.a);
    let st = as_(&mut fx, &user, |tx| confirm(tx, &w.id, &user)).unwrap();
    let State::Active {
        confirmed_at: Some(at),
        valid_from,
    } = st
    else {
        panic!("{st:?}");
    };
    assert_eq!(at, valid_from);
    let again = as_(&mut fx, &user, |tx| confirm(tx, &w.id, &user)).unwrap();
    assert!(matches!(
        again,
        State::Active {
            confirmed_at: Some(_),
            ..
        }
    ));
}

#[test]
fn one_name_in_two_scopes_is_two_memories() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let mut project = fields(
        "same-name",
        "In this project, Hrafn embeds at query time, so recall is never stale.",
    );
    project.scope = Scope::Project("p1".into());
    let org = fields("same-name", BODY);
    let a = as_(&mut fx, &user, |tx| write(tx, org.clone(), None, &user)).unwrap();
    let b = as_(&mut fx, &user, |tx| write(tx, project, None, &user)).unwrap();
    assert_ne!(a.id, b.id);
    // a write by name updates only the writer's scope
    let mut changed = org;
    changed.description = "the org one, changed".into();
    let c = as_(&mut fx, &user, |tx| write(tx, changed, None, &user)).unwrap();
    assert_eq!((c.id.as_str(), c.created), (a.id.as_str(), false));
    let all = list(&fx.c, None, None).unwrap();
    assert_eq!(all.len(), 2);
    let org_one = read(&fx.c, &a.id).unwrap().unwrap();
    let proj_one = read(&fx.c, &b.id).unwrap().unwrap();
    assert_eq!(org_one.fields.description, "the org one, changed");
    assert_eq!(proj_one.fields.description, "what same-name says");
}

#[test]
fn renaming_a_memory_rerenders_the_links_to_it() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let old = as_(&mut fx, &user, |tx| {
        write(tx, fields("old-name", BODY), None, &user)
    })
    .unwrap();
    let pointing = as_(&mut fx, &user, |tx| {
        write(
            tx,
            fields(
                "pointer",
                "Related reading is in [[old-name]], which says how Hrafn embeds edits.",
            ),
            None,
            &user,
        )
    })
    .unwrap();
    let m = as_(&mut fx, &user, |tx| rename(tx, &old.id, "new-name", &user)).unwrap();
    assert_eq!(
        (m.id.as_str(), m.fields.name.as_str()),
        (old.id.as_str(), "new-name")
    );
    let p = read(&fx.c, &pointing.id).unwrap().unwrap();
    assert!(p.fields.body.contains("[[new-name]]"), "{}", p.fields.body);
    assert!(!p.fields.body.contains("[[old-name]]"));
    // the link is the same record's: one `relates` link from the pointer to the id that stayed
    let n: i64 =
        fx.c.query_row(
            "select count(*) from link l join entity s on s.n = l.src join entity d on d.n = l.dst \
             where l.kind = 'relates' and s.id = ?1 and d.id = ?2 and l.tx_to = ?3",
            (&pointing.id, &old.id, urdr::graph::schema::SENTINEL),
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn a_dangling_wikilink_waits_until_the_memory_is_written() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let a = as_(&mut fx, &user, |tx| {
        write(
            tx,
            fields(
                "early",
                "The note points at [[later]], which is not written yet in Hrafn.",
            ),
            None,
            &user,
        )
    })
    .unwrap();
    let m = read(&fx.c, &a.id).unwrap().unwrap();
    assert_eq!(m.wanted, ["later"]);
    as_(&mut fx, &user, |tx| {
        write(tx, fields("later", BODY), None, &user)
    })
    .unwrap();
    let m = read(&fx.c, &a.id).unwrap().unwrap();
    assert!(m.wanted.is_empty(), "{:?}", m.wanted);
}

#[test]
fn anchors_come_from_backticked_paths_and_commits() {
    let text = "See `crates/hub/norn/src/kinds.rs` and commit `4f9a1c2d` but not `cargo build` or `https://x.org/a.html`.";
    assert_eq!(
        anchors_from_text(text),
        [
            Anchor::file("crates/hub/norn/src/kinds.rs"),
            Anchor::Commit("4f9a1c2d".into())
        ]
    );
}

/// An anchor keeps the hash of what it was written against; a `@` in a path is no hash.
#[test]
fn an_anchor_text_round_trips_with_its_hash() {
    for text in [
        "file:crates/a.rs",
        "file:crates/a.rs@0123456789ab",
        "file:pkg@2/a.rs",
        "symbol:crates/a.rs#helper",
        "symbol:crates/a.rs#helper@ba9876543210",
    ] {
        let anchor = Anchor::parse(text).unwrap();
        assert_eq!(anchor.as_text(), text);
    }
    assert_eq!(
        Anchor::parse("file:a.rs@0123456789ab"),
        Some(Anchor::File {
            path: "a.rs".into(),
            hash: Some("0123456789ab".into())
        })
    );
}

/// A pin is written once, a changed file makes the record stale, and a confirm or a write unpins it.
#[test]
fn a_look_pins_an_anchor_then_marks_a_change_and_a_confirm_unpins() {
    use anchors::{FileAnchor, Found, Verdict, anchored, settle};

    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let mut f = fields("a-fact", BODY);
    f.anchors = vec![Anchor::File {
        path: "a.rs".into(),
        hash: Some("0123456789ab".into()),
    }];
    let w = as_(&mut fx, &user, |tx| write(tx, f, None, &user)).unwrap();
    let unpinned = FileAnchor {
        id: w.id.clone(),
        path: "a.rs".into(),
        hash: None,
    };
    assert_eq!(
        anchored(&fx.c).unwrap(),
        std::slice::from_ref(&unpinned),
        "a write unpins"
    );

    let settle_one = |fx: &mut Fx, anchor: FileAnchor, found: Found| {
        let v = Verdict { anchor, found };
        as_(fx, &user, |tx| settle(tx, std::slice::from_ref(&v))).unwrap();
    };
    // a change seen before the pin does nothing: the anchor is not as that look read it
    let pinned = FileAnchor {
        hash: Some("ba9876543210".into()),
        ..unpinned.clone()
    };
    settle_one(&mut fx, pinned.clone(), Found::Changed);
    assert_eq!(anchored(&fx.c).unwrap(), std::slice::from_ref(&unpinned));
    settle_one(&mut fx, unpinned.clone(), Found::Pin("ba9876543210".into()));
    assert_eq!(anchored(&fx.c).unwrap(), std::slice::from_ref(&pinned));
    settle_one(&mut fx, pinned, Found::Changed);
    let m = read(&fx.c, &w.id).unwrap().unwrap();
    assert!(
        matches!(&m.state, State::Stale { anchor, .. } if anchor == "file:a.rs@ba9876543210"),
        "{:?}",
        m.state
    );
    assert_eq!(
        anchored(&fx.c).unwrap(),
        [],
        "a stale record is not looked at"
    );

    as_(&mut fx, &user, |tx| confirm(tx, &w.id, &user)).unwrap();
    assert_eq!(anchored(&fx.c).unwrap(), [unpinned], "a confirm unpins");
}

#[test]
fn an_entity_is_mentioned_by_its_alias() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    as_(&mut fx, &user, |tx| {
        entity_write(
            tx,
            "ratatoskr",
            vec!["the hub".into()],
            vec!["runs the work tools".into()],
            &user,
        )
    })
    .unwrap();
    let w = as_(&mut fx, &user, |tx| {
        write(
            tx,
            fields(
                "hub-note",
                "The hub keeps one store for every record the agents write.",
            ),
            None,
            &user,
        )
    })
    .unwrap();
    let n: i64 =
        fx.c.query_row(
            "select count(*) from link l join entity s on s.n = l.src where l.kind = 'mentions' \
             and s.id = ?1 and l.tx_to = ?2",
            (&w.id, urdr::graph::schema::SENTINEL),
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

fn recap(task: &str, after: Option<&str>, segment: (u64, u64)) -> Recap {
    Recap {
        task: task.into(),
        objective: "Make memory a record".into(),
        verified: vec!["norn compiles".into()],
        assumptions: Vec::new(),
        changes: vec!["added kinds".into()],
        verification: Vec::new(),
        dead_ends: Vec::new(),
        remaining: vec!["the mirrors".into()],
        after: after.map(str::to_owned),
        segment,
    }
}

#[test]
fn a_second_recap_is_built_from_the_new_segment_plus_the_first() {
    let mut fx = Fx::new();
    let a = fx.agent("s");
    let t = fx.task(&a, "memory");
    let first = as_(&mut fx, &a, |tx| {
        recap_write(tx, recap(&t, None, (0, 40)), &a)
    })
    .unwrap();
    // a second recap with no `after` skips the latest: refused
    let got = as_(&mut fx, &a, |tx| {
        recap_write(tx, recap(&t, None, (41, 80)), &a)
    });
    assert!(got.is_err(), "{got:?}");
    // an `after` that is right but a segment that starts inside the first one: refused
    let got = as_(&mut fx, &a, |tx| {
        recap_write(tx, recap(&t, Some(&first), (30, 80)), &a)
    });
    assert!(got.is_err(), "{got:?}");
    let second = as_(&mut fx, &a, |tx| {
        recap_write(tx, recap(&t, Some(&first), (41, 80)), &a)
    })
    .unwrap();
    assert_eq!(latest_recap(&fx.c, &t).unwrap(), Some((second, 80)));
}

#[test]
fn a_recaps_dead_ends_become_dead_end_records_of_the_task() {
    let mut fx = Fx::new();
    let a = fx.agent("s");
    let t = fx.task(&a, "memory");
    let mut r = recap(&t, None, (0, 10));
    r.dead_ends = vec!["Tried a second vector store for memories; it doubled the index.".into()];
    as_(&mut fx, &a, |tx| recap_write(tx, r, &a)).unwrap();
    let ends = dead_ends(&fx.c, &t).unwrap();
    assert_eq!(ends.len(), 1);
    assert!(ends[0].1.contains("second vector store"));
}

/// Over the store: every memory's title is the one [`title_of`] makes, also after a rename and after a change of the
/// description alone.
#[test]
fn every_memorys_title_is_made_from_its_name_and_description() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let off = |fx: &Fx| -> Vec<(String, String)> {
        list(&fx.c, None, None)
            .unwrap()
            .into_iter()
            .filter_map(|m| {
                let title = entity::by_id(&fx.c, &m.id).unwrap().unwrap().title.unwrap();
                let made = title_of(&m.fields.name, &m.fields.description);
                (title != made).then_some((title, made))
            })
            .collect()
    };
    let w = as_(&mut fx, &user, |tx| {
        write(tx, fields("first", BODY), None, &user)
    })
    .unwrap();
    assert_eq!(off(&fx), []);
    let mut told = fields("first", BODY);
    told.description = "another line about it".into();
    as_(&mut fx, &user, |tx| write(tx, told, None, &user)).unwrap();
    assert_eq!(off(&fx), []);
    as_(&mut fx, &user, |tx| rename(tx, &w.id, "second", &user)).unwrap();
    assert_eq!(off(&fx), []);
}

//! A call is made whole or not at all, and two agents in one file lose nothing without a word.

use super::*;
use proptest::prelude::*;

const ONE: &str = "ext:claude:1-ab";
const TWO: &str = "ext:claude:2-cd";

async fn check_all(svc: &Service, s: &Seat) -> Verdict {
    svc.overlay_check(
        s,
        set().await,
        Commands::default(),
        Default::default(),
        None,
    )
    .await
    .unwrap()
}

/// A call with a change that goes in and a change that is refused writes nothing, also when it is sent again: an
/// insertion does not go in twice.
#[test]
fn a_call_with_a_refused_change_writes_nothing() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, ONE).await;
        let insert = Change {
            at: Target::Insert {
                path: "a.rs".to_owned(),
                after: 1,
            },
            new: "added\n".to_owned(),
        };
        let stale = Change {
            at: Target::Handle(Handle::of("a.rs", None, "no such line\n", 3, 3)),
            new: "x\n".to_owned(),
        };
        for _ in 0..2 {
            let out = svc
                .overlay_edit(&s, vec![insert.clone(), stale.clone()])
                .await
                .unwrap();
            assert!(matches!(out[1], Outcome::Refused { .. }), "{out:?}");
            assert_eq!(svc.overlay_files(&s).await.unwrap(), []);
        }
    });
}

#[test]
fn a_check_names_its_files_and_an_empty_overlay_has_no_token() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, ONE).await;
        let empty = check_all(&svc, &s).await.text();
        assert!(!empty.contains("token:"), "{empty}");
        svc.overlay_edit(&s, vec![line("a.rs", 1, "ONE\n")])
            .await
            .unwrap();
        let text = check_all(&svc, &s).await.text();
        assert!(text.contains("checked: a.rs\n"), "{text}");
    });
}

/// Each call reads a file of the disk once: the text that an op planned over is the text that it changes.
#[test]
fn a_call_reads_a_file_of_the_disk_once() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_owned();
    saman::entry(|b| {
        eitri::fs::write(b, root.join("a.rs"), "first\n").unwrap();
        let texts = BTreeMap::new();
        let view = DiskView {
            b,
            root: &root,
            texts: &texts,
            read: Default::default(),
        };
        assert_eq!(view.text("a.rs").unwrap().as_deref(), Some("first\n"));
        eitri::fs::write(b, root.join("a.rs"), "second\n").unwrap();
        assert_eq!(view.text("a.rs").unwrap().as_deref(), Some("first\n"));
    })
    .unwrap();
}

/// The list changed after the first question: the door that is asked before the write refuses, nothing is written, the
/// overlay is kept, and the refusal names the file.
#[test]
fn the_door_is_asked_again_before_the_write() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, ONE).await;
        svc.overlay_edit(&s, vec![line("a.rs", 1, "ONE\n")])
            .await
            .unwrap();
        let token = check_all(&svc, &s).await.token;
        let mut asked = Vec::new();
        let refused = svc
            .overlay_commit(&s, token.clone(), None, Default::default(), |files| {
                asked = files;
                std::future::ready(Err("a.rs: on the deny list".to_owned()))
            })
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(asked, ["a.rs"]);
        assert!(refused.to_string().contains("a.rs"), "{refused}");
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(A));
        assert_eq!(held(&svc, &s).await, ["a.rs"]);
        // the overlay is not left in a commit: the same token writes once the door lets it through
        svc.overlay_commit(&s, token, None, Default::default(), allow)
            .await
            .unwrap()
            .unwrap();
    });
}

/// What one of two agents, or the user, does next.
#[derive(Clone, Debug)]
enum Step {
    /// The agent adds its own line after a line of its view.
    Edit(usize, prop::sample::Index),
    /// The user saves the file with one more line.
    Save(prop::sample::Index, u8),
    Commit(usize),
    Rebase(usize),
    Discard(usize),
}

fn step() -> impl Strategy<Value = Step> {
    let agent = 0..2usize;
    prop_oneof![
        3 => (agent.clone(), any::<prop::sample::Index>()).prop_map(|(a, i)| Step::Edit(a, i)),
        2 => (any::<prop::sample::Index>(), 0..2u8).prop_map(|(i, l)| Step::Save(i, l)),
        2 => agent.clone().prop_map(Step::Commit),
        1 => agent.clone().prop_map(Step::Rebase),
        1 => agent.prop_map(Step::Discard),
    ]
}

/// Many equal lines.
const EQUAL: [&str; 2] = ["    }\n", "\n"];

/// The text of a.rs as the agent of S sees it.
async fn view_of(svc: &Service, s: &Seat) -> String {
    match svc.overlay_files(s).await.unwrap().pop() {
        Some(c) => c.after.unwrap_or_default(),
        None => on_disk(&s.root, "a.rs").await.unwrap(),
    }
}

/// Runs STEPS and holds after each: a line that an agent added is in its overlay until the agent commits or discards
/// it, and a line that reached the disk stays there.
async fn never_lost(steps: Vec<Step>) {
    let d = tempfile::tempdir().unwrap();
    let svc = service(d.path()).await;
    let root = d.path().join("w");
    disk(&root, "a.rs", "    }\n\n    }\n\n    }\n").await;
    let seats = [seat(&svc, &root, ONE).await, seat(&svc, &root, TWO).await];
    let mut held: [Vec<String>; 2] = Default::default();
    let mut saved: Vec<String> = Vec::new();
    for (n, step) in steps.iter().enumerate() {
        match step {
            Step::Edit(a, at) => {
                let view = view_of(&svc, &seats[*a]).await;
                let lines = view.split_inclusive('\n').count() as u32;
                let at = at.index(lines as usize) as u32 + 1;
                let target = hefill::read::Target {
                    path: "a.rs".to_owned(),
                    symbol: None,
                    start: at,
                    end: at,
                };
                let marker = format!("added {n}\n");
                let was: String = view
                    .split_inclusive('\n')
                    .nth(at as usize - 1)
                    .unwrap()
                    .to_owned();
                let change = Change {
                    at: Target::Handle(hefill::read::handle_of(&target, &view)),
                    new: format!("{was}{marker}"),
                };
                let out = svc.overlay_edit(&seats[*a], vec![change]).await.unwrap();
                // the handle is of the agent's own view as it is now, so it goes in, at the line that was shown
                assert!(
                    matches!(out[0], Outcome::In { .. }),
                    "{n}: {out:?}\n{view:?}"
                );
                let mut want: Vec<&str> = view.split_inclusive('\n').collect();
                want.insert(at as usize, &marker);
                assert_eq!(view_of(&svc, &seats[*a]).await, want.concat(), "{n}");
                held[*a].push(marker);
            }
            Step::Save(at, line) => {
                let now = on_disk(&root, "a.rs").await.unwrap();
                let mut lines: Vec<&str> = now.split_inclusive('\n').collect();
                lines.insert(at.index(lines.len() + 1), EQUAL[*line as usize]);
                disk(&root, "a.rs", &lines.concat()).await;
            }
            Step::Commit(a) => {
                // a file that the disk changed is refused by the check until a rebase has merged it
                let checked = svc
                    .overlay_check(
                        &seats[*a],
                        set().await,
                        Commands::default(),
                        Default::default(),
                        None,
                    )
                    .await;
                if let Ok(v) = checked
                    && svc
                        .overlay_commit(&seats[*a], v.token, None, Default::default(), allow)
                        .await
                        .unwrap()
                        .is_ok()
                {
                    saved.append(&mut held[*a]);
                }
            }
            Step::Rebase(a) => {
                svc.overlay_rebase(&seats[*a]).await.unwrap();
            }
            Step::Discard(a) => {
                svc.overlay_discard(&seats[*a], None).await.unwrap();
                held[*a].clear();
            }
        }
        let now = on_disk(&root, "a.rs").await.unwrap();
        for marker in &saved {
            assert!(
                now.contains(marker),
                "{n} {step:?}: {marker:?} left the disk: {now:?}"
            );
        }
        for a in 0..2 {
            let view = view_of(&svc, &seats[a]).await;
            for marker in &held[a] {
                assert!(
                    view.contains(marker),
                    "{n} {step:?}: agent {a} lost {marker:?}: {view:?}"
                );
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]
    #[test]
    fn two_agents_in_one_file_lose_nothing_without_a_word(steps in prop::collection::vec(step(), 1..14)) {
        run(never_lost(steps));
    }
}

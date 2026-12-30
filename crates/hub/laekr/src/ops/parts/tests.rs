//! test-pattern: table (the rules of the parts), property (random writers, keeps and undos)

use super::*;
use proptest::prelude::*;

const YOU: u8 = 0;
const CLAUDE: u8 = 1;
const CODEX: u8 = 2;

fn who(w: u8) -> ReviewWriter {
    match w {
        CLAUDE => ReviewWriter::Agent {
            session: "s1".into(),
            name: "Claude".into(),
        },
        CODEX => ReviewWriter::Agent {
            session: "s2".into(),
            name: "Codex".into(),
        },
        _ => ReviewWriter::You,
    }
}

fn text(t: &str) -> Content {
    Content::Text(t.into())
}

/// A file's history as a test writes it: the chosen operations are those of CHOSEN's writer.
struct File {
    initial: Content,
    entries: Vec<Entry>,
    writers: Vec<u8>,
}

impl File {
    fn new(initial: &str) -> File {
        File {
            initial: text(initial),
            entries: Vec::new(),
            writers: vec![YOU],
        }
    }

    fn op(&mut self, w: u8) -> OpId {
        self.writers.push(w);
        self.writers.len() as OpId - 1
    }

    fn write(&mut self, w: u8, after: &str) -> OpId {
        self.put(w, text(after), ReviewProof::Recorded, Vec::new())
    }

    fn put(
        &mut self,
        w: u8,
        after: Content,
        proof: ReviewProof,
        maybe: Vec<(ReviewWriter, OpId)>,
    ) -> OpId {
        let op = self.op(w);
        self.entries.push(Entry::Change(Change {
            op,
            writers: vec![who(w)],
            proof,
            after,
            maybe,
            mode: None,
        }));
        op
    }

    fn of(&self, chosen: u8) -> Parts {
        parts(&self.initial, &self.entries, &|op| {
            self.writers.get(op as usize) == Some(&chosen)
        })
    }

    fn keep(&mut self, chosen: u8) {
        let lines = self.of(chosen).parts.iter().map(|p| p.now).collect();
        let op = self.op(YOU);
        self.entries.push(Entry::Keep { op, lines });
    }

    /// Undoes the open parts of CHOSEN that TAKE says.
    fn undo(&mut self, chosen: u8, take: impl Fn(&Part) -> bool) -> OpId {
        let computed = self.of(chosen);
        let taken: Vec<&Part> = computed
            .parts
            .iter()
            .filter(|p| p.open() && p.undoable() && take(p))
            .collect();
        let (after, edits) = undone(&computed.now, &taken).expect("an undo");
        let op = self.op(YOU);
        let of_agent = match who(chosen) {
            ReviewWriter::Agent { name, .. } => Some(name),
            _ => None,
        };
        self.entries.push(Entry::Undo {
            op,
            edits,
            after,
            of_agent,
            session: match who(chosen) {
                ReviewWriter::Agent { session, .. } => session,
                _ => String::new(),
            },
        });
        op
    }

    fn now(&self) -> String {
        match self.of(YOU).now {
            Content::Text(t) => t.to_string(),
            other => format!("{other:?}"),
        }
    }
}

#[test]
fn my_line_from_before_the_agent_comes_back_with_no_question() {
    let mut f = File::new("a\nb\n");
    f.write(YOU, "a\nmine\n");
    f.write(CLAUDE, "a\nclaude\n");
    let p = f.of(CLAUDE);
    assert_eq!(p.parts.len(), 1);
    assert!(!p.parts[0].mixed, "{:?}", p.parts[0]);
    assert_eq!(p.parts[0].old, Old::Lines(vec!["mine\n".into()]));
    f.undo(CLAUDE, |_| true);
    assert_eq!(f.now(), "a\nmine\n");
}

#[test]
fn parts_that_touch_are_one_part() {
    let mut f = File::new("a\nb\nc\nd\n");
    f.write(CLAUDE, "a\nX\nc\nd\n");
    f.write(CLAUDE, "a\nX\nY\nd\n");
    assert_eq!(f.of(CLAUDE).parts.len(), 1);
    // a line that I wrote directly below the agent's line makes the part mixed
    f.write(YOU, "a\nX\nY\nmine\nd\n");
    let p = f.of(CLAUDE);
    assert_eq!(p.parts.len(), 1);
    assert!(p.parts[0].mixed);
    assert_eq!(p.parts[0].others, vec![ReviewWriter::You]);
}

#[test]
fn an_undo_never_moves_another_part() {
    let mut f = File::new("}\n}\n}\nk\n}\n}\n}\n");
    f.write(CLAUDE, "}\n}\nA\n}\nk\n}\n}\n}\n");
    f.write(CLAUDE, "}\n}\nA\n}\nk\n}\n}\nB\n}\n");
    let before = f.of(CLAUDE);
    assert_eq!(before.parts.len(), 2);
    let second = before.parts[1].clone();
    let first_at = before.parts[0].now;
    f.undo(CLAUDE, |p| p.now == first_at);
    let after = f.of(CLAUDE);
    let open: Vec<&Part> = after.parts.iter().filter(|p| p.open()).collect();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].now.start, second.now.start - 1);
    assert_eq!(open[0].old, second.old);
}

#[test]
fn my_change_between_two_steps_of_the_agent_is_named() {
    let mut f = File::new("a\nb\n");
    f.write(CLAUDE, "a\nB\n");
    f.write(YOU, "a\nmine\n");
    f.write(CLAUDE, "a\nfinal\n");
    let p = f.of(CLAUDE).parts.remove(0);
    assert!(p.mixed);
    assert_eq!(p.others, vec![ReviewWriter::You]);
    assert_eq!(p.old, Old::Lines(vec!["b\n".into()]));
    assert_eq!(p.after, Some(vec!["final\n".into()]));
    assert_eq!(p.also, vec![2]);
}

#[test]
fn a_later_turn_of_the_same_agent_is_mixed_for_the_first_turn() {
    let mut f = File::new("a\nb\n");
    let first = f.write(CLAUDE, "a\nB\n");
    let second = f.write(CLAUDE, "a\nBB\n");
    let p = parts(&f.initial, &f.entries, &|op| op == first);
    assert!(p.parts[0].mixed);
    assert_eq!(p.parts[0].also, vec![second]);
}

#[test]
fn a_part_that_can_be_of_another_agent_asks() {
    let mut f = File::new("a\nb\n");
    f.put(
        CLAUDE,
        text("a\nB\n"),
        ReviewProof::During,
        vec![(who(CODEX), 99)],
    );
    let p = f.of(CLAUDE).parts.remove(0);
    assert!(p.mixed);
    assert_eq!(p.others, vec![who(CODEX)]);
    assert_eq!(p.also, vec![99]);
    assert_eq!(p.proof, ReviewProof::During);
}

#[test]
fn the_agent_writes_again_after_an_undo_and_it_is_not_mixed_with_me() {
    let mut f = File::new("a\nb\n");
    f.write(CLAUDE, "a\nB\n");
    f.undo(CLAUDE, |_| true);
    f.write(CLAUDE, "a\nagain\n");
    let p = f.of(CLAUDE);
    let open: Vec<&Part> = p.parts.iter().filter(|p| p.open()).collect();
    assert_eq!(open.len(), 1);
    assert!(!open[0].mixed, "{:?}", open[0]);
    assert_eq!(open[0].old, Old::Lines(vec!["b\n".into()]));
}

#[test]
fn after_undo_both_the_other_review_cannot_bring_the_text_back() {
    let mut f = File::new("a\nb\n");
    f.write(CODEX, "a\ncodex\n");
    f.write(CLAUDE, "a\nclaude\n");
    f.write(CODEX, "a\ncodex2\n");
    f.undo(CLAUDE, |_| true);
    let other = f.of(CODEX);
    assert!(other.parts.iter().all(|p| !p.open()), "{:?}", other.parts);
    assert!(matches!(
        &other.parts[0].state,
        PartState::Undone { together: Some(n), .. } if n == "Claude"
    ));
}

#[test]
fn an_undone_part_still_shows_as_undone_until_its_lines_change() {
    let mut f = File::new("a\nb\nc\n");
    f.write(CLAUDE, "a\nB\nc\n");
    let op = f.undo(CLAUDE, |_| true);
    let p = f.of(CLAUDE);
    assert_eq!(p.parts.len(), 1);
    assert!(matches!(p.parts[0].state, PartState::Undone { operation, .. } if operation == op));
    let was = f.of(YOU).now;
    let at = p.parts[0].now;
    let mine = f.write(YOU, "a\nother\nc\n");
    assert!(f.of(CLAUDE).parts.is_empty());
    assert_eq!(
        follow(&was, &[(mine, f.of(YOU).now)], &[at]),
        [(at, vec![mine])]
    );
}

#[test]
fn a_line_added_beside_undone_lines_is_not_taken_back_with_them() {
    let at = LineRange { start: 1, end: 2 };
    let gone = LineRange { start: 3, end: 3 };
    let later = [(1, text("a\nmine\nB\nmine\nc\nd\n"))];
    let out = follow(&text("a\nB\nc\nd\n"), &later, &[at, gone]);
    assert_eq!(out[0], (LineRange { start: 2, end: 3 }, Vec::new()));
    // my line stands where the undo took lines away: that asks
    let out = follow(
        &text("a\nb\nc\nd\n"),
        &[(2, text("a\nb\nc\nmine\nd\n"))],
        &[gone],
    );
    assert_eq!(out[0].1, vec![2]);
}

#[test]
fn an_undo_of_one_turn_leaves_the_change_of_the_other_turn_in_the_review() {
    let mut f = File::new("a\nb\nc\nd\n");
    let first = f.write(CLAUDE, "a\nB\nc\nd\n");
    f.write(CLAUDE, "a\nB\nC\nd\n");
    let turn = parts(&f.initial, &f.entries, &|op| op == first);
    assert!(turn.parts[0].mixed, "the later turn touches it");
    // the undo of the first turn takes its own line alone
    let op = f.op(YOU);
    let line = LineRange { start: 1, end: 2 };
    f.entries.push(Entry::Undo {
        op,
        edits: vec![(line, line)],
        after: text("a\nb\nC\nd\n"),
        of_agent: Some("Claude".into()),
        session: "s1".into(),
    });
    let p = f.of(CLAUDE);
    assert_eq!(p.parts.len(), 1);
    assert!(p.parts[0].open() && !p.parts[0].mixed, "{:?}", p.parts[0]);
    assert_eq!(p.parts[0].now, LineRange { start: 1, end: 3 });
    assert_eq!(p.parts[0].old, Old::Lines(vec!["b\n".into(), "c\n".into()]));
}

#[test]
fn an_undo_in_part_makes_the_other_agents_part_ask() {
    let mut f = File::new("a\nb\nc\nd\n");
    f.write(CODEX, "a\nb\nC\nd\n");
    f.write(CLAUDE, "a\nB\nC\nd\n");
    let op = f.op(YOU);
    let line = LineRange { start: 1, end: 2 };
    f.entries.push(Entry::Undo {
        op,
        edits: vec![(line, line)],
        after: text("a\nb\nC\nd\n"),
        of_agent: Some("Claude".into()),
        session: "s1".into(),
    });
    // Codex's line is still there, so its part stays, and an undo of it asks
    let p = f.of(CODEX);
    assert_eq!(p.parts.len(), 1);
    assert!(p.parts[0].open(), "{:?}", p.parts[0]);
    assert!(
        p.parts[0].mixed && p.parts[0].also.contains(&op),
        "{:?}",
        p.parts[0]
    );
}

#[test]
fn a_kept_part_is_the_new_old_text() {
    let mut f = File::new("a\nb\n");
    f.write(CLAUDE, "a\nkept\n");
    f.keep(CLAUDE);
    f.write(CLAUDE, "a\nlater\n");
    let p = f.of(CLAUDE);
    let open: Vec<&Part> = p.parts.iter().filter(|p| p.open()).collect();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].old, Old::Lines(vec!["kept\n".into()]));
    assert!(!open[0].mixed);
}

#[test]
fn a_part_with_its_old_text_again_is_gone() {
    let mut f = File::new("a\nb\n");
    f.write(CLAUDE, "a\nB\n");
    f.write(CLAUDE, "a\nb\n");
    assert!(f.of(CLAUDE).parts.is_empty());
}

#[test]
fn a_state_missing_in_the_middle_names_all_writers() {
    let mut f = File::new("a\n");
    f.put(CLAUDE, Content::Unknown, ReviewProof::NoState, Vec::new());
    f.write(YOU, "b\n");
    let p = f.of(CLAUDE).parts.remove(0);
    assert!(p.mixed);
    assert!(p.others.contains(&ReviewWriter::Outside), "{:?}", p.others);
    assert_eq!(p.old, Old::Lines(vec!["a\n".into()]));
}

#[test]
fn a_new_file_goes_and_a_deleted_file_comes_back() {
    let mut f = File {
        initial: Content::Absent,
        entries: Vec::new(),
        writers: vec![YOU],
    };
    f.write(CLAUDE, "new\n");
    let p = f.of(CLAUDE).parts.remove(0);
    assert_eq!(p.old, Old::File(Content::Absent));
    f.undo(CLAUDE, |_| true);
    assert_eq!(f.of(YOU).now, Content::Absent);

    let mut f = File::new("keep\n");
    f.put(CLAUDE, Content::Absent, ReviewProof::Recorded, Vec::new());
    f.undo(CLAUDE, |_| true);
    assert_eq!(f.now(), "keep\n");
}

/// One act of the random history.
#[derive(Clone, Debug)]
enum Act {
    /// Writer W replaces DEL lines at AT by INS new lines.
    Write {
        w: u8,
        at: usize,
        del: usize,
        ins: usize,
    },
    Keep,
    UndoOne(usize),
}

fn act() -> impl Strategy<Value = Act> {
    prop_oneof![
        6 => (0u8..3, 0usize..12, 0usize..3, 0usize..3)
            .prop_map(|(w, at, del, ins)| Act::Write { w, at, del, ins }),
        1 => Just(Act::Keep),
        1 => (0usize..4).prop_map(Act::UndoOne),
    ]
}

/// The history that ACTS make from twelve lines; each new line names its writer and is in no other place.
fn history(acts: &[Act]) -> File {
    let start: String = (0..12).map(|i| format!("s{i}\n")).collect();
    let mut f = File::new(&start);
    let mut next = 0;
    for a in acts {
        match a {
            Act::Write { w, at, del, ins } => {
                let now = f.now();
                let mut lines: Vec<String> = now.split_inclusive('\n').map(str::to_owned).collect();
                let at = (*at).min(lines.len());
                let to = (at + del).min(lines.len());
                let new: Vec<String> = (0..*ins)
                    .map(|_| {
                        next += 1;
                        format!("w{w}-{next}\n")
                    })
                    .collect();
                lines.splice(at..to, new);
                f.write(*w, &lines.concat());
            }
            Act::Keep => f.keep(CLAUDE),
            Act::UndoOne(n) => {
                let open: Vec<LineRange> = f
                    .of(CLAUDE)
                    .parts
                    .iter()
                    .filter(|p| p.open())
                    .map(|p| p.now)
                    .collect();
                if let Some(at) = open.get(n % open.len().max(1)) {
                    let at = *at;
                    f.undo(CLAUDE, |p| p.now == at);
                }
            }
        }
    }
    f
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(600))]

    /// An undo that asks nothing never takes a line of a writer that was not chosen.
    #[test]
    fn an_undo_with_no_question_takes_no_line_of_another_writer(acts in prop::collection::vec(act(), 1..14)) {
        let f = history(&acts);
        let computed = f.of(CLAUDE);
        let now = f.now();
        let lines: Vec<&str> = now.split_inclusive('\n').collect();
        for p in computed.parts.iter().filter(|p| p.open() && !p.mixed) {
            for line in &lines[p.now.start as usize..p.now.end as usize] {
                prop_assert!(line.starts_with("w1-"), "{line:?} goes with {p:?} of {now:?}");
            }
        }
    }

    /// With no other writer and no Keep, the undo of all parts gives the first text back.
    #[test]
    fn the_undo_of_all_parts_of_the_only_writer_gives_the_first_text(acts in prop::collection::vec(act(), 1..14)) {
        let alone: Vec<Act> = acts
            .into_iter()
            .filter_map(|a| match a {
                Act::Write { at, del, ins, .. } => Some(Act::Write { w: CLAUDE, at, del, ins }),
                _ => None,
            })
            .collect();
        let mut f = history(&alone);
        f.undo(CLAUDE, |_| true);
        let start: String = (0..12).map(|i| format!("s{i}\n")).collect();
        prop_assert_eq!(f.now(), start);
    }

    /// The parts one by one, in any order, give the file that the undo of all of them gives.
    #[test]
    fn the_parts_one_by_one_give_the_same_file_as_all_at_once(
        acts in prop::collection::vec(act(), 1..14),
        order in prop::collection::vec(0usize..8, 12),
    ) {
        let mut all = history(&acts);
        let mut each = history(&acts);
        all.undo(CLAUDE, |_| true);
        for n in order.iter().cycle().take(40) {
            let open: Vec<LineRange> = each.of(CLAUDE).parts.iter().filter(|p| p.open()).map(|p| p.now).collect();
            if open.is_empty() {
                break;
            }
            let at = open[n % open.len()];
            each.undo(CLAUDE, |p| p.now == at);
        }
        prop_assert_eq!(each.now(), all.now());
    }

    /// The parts are in the file, in order, and at least one line that nobody changed lies between two open ones.
    #[test]
    fn open_parts_never_touch(acts in prop::collection::vec(act(), 1..14)) {
        let f = history(&acts);
        let computed = f.of(CLAUDE);
        let len = computed.now.len();
        let open: Vec<&Part> = computed.parts.iter().filter(|p| p.open()).collect();
        for p in &open {
            prop_assert!(p.now.start <= p.now.end && p.now.end <= len, "{p:?} in {len} lines");
        }
        for pair in open.windows(2) {
            prop_assert!(pair[0].now.end < pair[1].now.start, "{pair:?}");
        }
    }
}

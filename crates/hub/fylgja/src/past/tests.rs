//! The past sessions' scan, index and rows, on a temp home with hand-written session files (invented content).

use super::fixture::claude_lines;
use super::*;
use dromi::checked_file;
use serde_json::json;
use std::io::Write;

/// Built in two pieces: this source is public, and a key-shaped literal would trip the secret scan.
fn key() -> String {
    ["sk-ant-", "api03-Zk3Qw9Lm2Xv8Rt5Yp7Hn4Bd6Fg1Jc0Ua"].concat()
}

/// Claude Code's sessions folder under a home.
const CLAUDE_PROJECTS: &str = ".claude/projects";

struct Home {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    history: History,
}

impl Home {
    fn new(b: &saman::Blocking) -> Home {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let state = tmp.path().join("state");
        eitri::fs::create_dir_all(b, &home).unwrap();
        let history = History::default();
        // the env overrides as the user may set them: Codex's home moved, Claude's where it defaults
        let codex = home.join("codex-home");
        history.configure(
            state.join(DB),
            Roots::of(&home, |v| {
                (v == "CODEX_HOME").then(|| codex.to_string_lossy().into_owned())
            }),
        );
        Home {
            _tmp: tmp,
            home,
            state,
            history,
        }
    }

    fn write(&self, b: &saman::Blocking, rel: &str, text: &str) -> PathBuf {
        let p = self.home.join(rel);
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::fs::write(b, &p, text).unwrap();
        p
    }

    fn claude(&self, b: &saman::Blocking, id: &str, said: &str) -> PathBuf {
        self.write(
            b,
            &format!("{CLAUDE_PROJECTS}/-w-orchard/{id}.jsonl"),
            &claude_lines(id, "/w/orchard", said),
        )
    }

    fn list(&self) -> Vec<PastSession> {
        lock(&self.history.list).clone()
    }
}

// Proves: a kept folder of the hub gives its conversation's id, title and folder, not a subagent's.
#[test]
fn a_kept_folder_tells_its_conversation() {
    saman::entry(|b| {
        let h = Home::new(b);
        let kept = h.write(
            b,
            "kept/claude-project/s1.jsonl",
            &claude_lines("s1", "/w/orchard", "prune the pears"),
        );
        h.write(
            b,
            "kept/claude-project/s1/subagents/agent-a.jsonl",
            &claude_lines("a", "/w/other", "count them"),
        );
        let talk = crate::past::kept_talk(b, &h.home.join("kept")).unwrap();
        assert_eq!((talk.id.as_str(), talk.file), ("s1", kept));
        assert_eq!(talk.cwd.as_deref(), Some("/w/orchard"));
        assert_eq!(talk.title, "prune the pears");
        assert!(crate::past::kept_talk(b, &h.home.join("none")).is_none());
    })
    .unwrap();
}

fn gemini_text() -> String {
    format!(
        "{}\n{}\n{}\n",
        json!({"sessionId":"9a1b2c3d","startTime":"2026-11-02T09:00:00Z","lastUpdated":"2026-11-02T09:00:00Z","directories":["/w/pear"]}),
        json!({"id":"m1","timestamp":"2026-11-02T09:00:01Z","type":"user","content":[{"text":"weigh the pears"}]}),
        json!({"id":"m2","timestamp":"2026-11-02T09:00:04Z","type":"gemini","content":"Weighing."}),
    )
}

fn codex_text() -> String {
    format!(
        "{}\n{}\n",
        json!({"timestamp":"2026-11-03T07:00:00Z","type":"session_meta","payload":{"id":"0199-c0de","timestamp":"2026-11-03T07:00:00Z","cwd":"/w/plum"}}),
        json!({"timestamp":"2026-11-03T07:00:02Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"sort the plums"}]}}),
    )
}

#[test]
fn a_scan_finds_the_two_clis_under_their_roots() {
    saman::entry(|b2| {
        let h = Home::new(b2);
        h.claude(b2, "5f0c", "count the apples");
        h.write(
            b2,
            "codex-home/sessions/2026/11/03/rollout-2026-11-03T07-00-00-0199-c0de.jsonl",
            &codex_text(),
        );
        // not sessions: another folder of the CLI, a file of the wrong name
        h.write(b2, ".claude/todos/x.jsonl", "{}\n");
        h.write(
            b2,
            "codex-home/sessions/2026/11/03/notes.jsonl",
            &codex_text(),
        );
        assert_eq!(h.history.scan(b2).unwrap(), 2);
        let mut got: Vec<(String, String, String)> = h
            .list()
            .into_iter()
            .map(|s| (s.program.word, s.id, s.title))
            .collect();
        got.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(
            got,
            [
                ("codex".into(), "0199-c0de".into(), "sort the plums".into()),
                ("claude".into(), "5f0c".into(), "count the apples".into()),
            ]
        );
    })
    .unwrap();
}

// [D] real store (the hub's stop, 2026-12-18: the index's store thread was dropped with no end): `close` ends the thread
// that a scan opened, and joins it
#[test]
fn closing_the_history_ends_the_index_thread() {
    saman::entry(|b2| {
        let h = Home::new(b2);
        h.claude(b2, "5f0c", "count the apples");
        assert_eq!(h.history.scan(b2).unwrap(), 1);
        // the store thread is named for its file (`urdr:<file name>`)
        let urdr = format!("urdr:{}", crate::past::DB);
        assert!(
            saman::live_threads().contains(&urdr),
            "the scan opened the index's store"
        );
        h.history.close(b2);
        assert!(
            !saman::live_threads().contains(&urdr),
            "the index's thread ended and was joined: {:?}",
            saman::live_threads()
        );
    })
    .unwrap();
}

/// Gemini CLI is no provider (the user, 2026-11-30: Antigravity only): its session folder is not scanned, and no past
/// session is of it.
#[test]
fn the_past_session_sources_have_no_gemini() {
    saman::entry(|b2| {
        let h = Home::new(b2);
        h.write(
            b2,
            ".gemini/tmp/ab12/chats/session-2026-11-02T09-00-9a1b2c3d.jsonl",
            &gemini_text(),
        );
        assert_eq!(h.history.scan(b2).unwrap(), 0);
        assert!(h.list().is_empty());
        assert!(Provider::from_name("gemini").is_none());
    })
    .unwrap();
}

#[test]
fn the_index_is_the_users_alone() {
    saman::entry(|b| {
        let h = Home::new(b);
        h.claude(b, "5f0c", "count the apples");
        h.history.scan(b).unwrap();
        let mode = eitri::fs::metadata(b, h.state.join(DB))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    })
    .unwrap();
}

#[test]
fn a_scan_changes_no_byte_and_no_time_of_the_files() {
    saman::entry(|b2| {
        let h = Home::new(b2);
        let a = h.claude(b2, "5f0c", "count the apples");
        let b = h.write(
            b2,
            "codex-home/sessions/2026/11/03/rollout-2026-11-03T07-00-00-0199-c0de.jsonl",
            &codex_text(),
        );
        let look = |p: &Path| {
            let m = eitri::fs::metadata(b2, p).unwrap();
            (
                eitri::fs::read(b2, p).unwrap(),
                mtime_of(&m),
                m.permissions().mode(),
            )
        };
        let before = (look(&a), look(&b));
        h.history.scan(b2).unwrap();
        h.history.scan(b2).unwrap();
        assert_eq!((look(&a), look(&b)), before);
    })
    .unwrap();
}

#[test]
fn an_append_is_read_on_from_its_offset_and_found() {
    saman::entry(|b| {
    let h = Home::new(b);
    let p = h.claude(b, "5f0c", "count the apples");
    h.history.scan(b).unwrap();
    assert!(h.history.search(b, "pears").unwrap().is_empty());
    let more = json!({"type":"user","uuid":"u3","sessionId":"5f0c","timestamp":"2026-11-01T10:01:00Z",
                      "message":{"role":"user","content":"and the pears"}});
    let mut f = eitri::fs::append(b, &p, false).unwrap();
    writeln!(f, "{more}").unwrap();
    drop(f);
    h.history.scan(b).unwrap();
    let hits = h.history.search(b, "pears").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].session.id, "5f0c");
    assert_eq!(hits[0].session.turns, 2);
    // read on, not again: the reader kept its place at the file's end
    let i = lock(&h.history.state);
    let (_, rd) = i.readers.iter().find(|(q, _)| *q == p).unwrap();
    assert_eq!(rd.offset(), eitri::fs::metadata(b, &p).unwrap().len());
}).unwrap();
}

#[test]
fn a_shrunk_file_is_read_again_and_a_deleted_one_goes() {
    saman::entry(|b| {
    let h = Home::new(b);
    let p = h.claude(b, "5f0c", "count the apples");
    h.claude(b, "77aa", "peel the oranges");
    h.history.scan(b).unwrap();
    assert_eq!(h.list().len(), 2);
    // rewritten shorter, with other words: the old ones are gone from the index
    let short = json!({"type":"user","uuid":"u1","sessionId":"5f0c","cwd":"/w/orchard","timestamp":"2026-11-01T10:00:00Z",
                       "message":{"role":"user","content":"rake"}});
    eitri::fs::write(b, &p, format!("{short}\n")).unwrap();
    h.history.scan(b).unwrap();
    assert!(
        h.history
            .search(b, "apples")
            .unwrap()
            .iter()
            .all(|x| x.session.id != "5f0c")
    );
    assert_eq!(h.history.search(b, "rake").unwrap().len(), 1);
    eitri::fs::remove_file(b, &p).unwrap();
    h.history.scan(b).unwrap();
    assert_eq!(h.list().len(), 1);
    assert!(h.history.search(b, "rake").unwrap().is_empty());
}).unwrap();
}

#[test]
fn search_finds_every_word_and_the_index_holds_no_key() {
    saman::entry(|b| {
        let h = Home::new(b);
        h.claude(b, "5f0c", &format!("count the apples with {}", key()));
        h.claude(b, "77aa", "count the oranges");
        h.history.scan(b).unwrap();
        let ids = |q: &str| -> Vec<String> {
            h.history
                .search(b, q)
                .unwrap()
                .into_iter()
                .map(|x| x.session.id)
                .collect()
        };
        assert_eq!(ids("count apples"), ["5f0c"]);
        assert_eq!(ids("coun").len(), 2, "the last word is a prefix");
        h.history.search(b, "\"unbalanced").unwrap();
        // the key never reached the index: not as text, not in the file
        assert!(ids("Zk3Qw9Lm2Xv8Rt5Yp7Hn4Bd6Fg1Jc0Ua").is_empty());
        let raw = eitri::fs::read(b, h.state.join(DB)).unwrap();
        assert!(!raw.windows(10).any(|w| w == b"Zk3Qw9Lm2X"));
    })
    .unwrap();
}

#[test]
fn a_grant_is_one_regular_file_under_its_root() {
    saman::entry(|b| {
        let h = Home::new(b);
        let p = h.claude(b, "5f0c", "count the apples");
        let root = h.home.join(".claude");
        assert_eq!(
            checked_file(b, &root, &p).unwrap(),
            eitri::fs::canonicalize(b, &p).unwrap()
        );
        // a link to it, a folder, a file outside the root
        let link = p.with_file_name("link.jsonl");
        eitri::fs::symlink(b, &p, &link).unwrap();
        assert!(checked_file(b, &root, &link).is_err());
        assert!(checked_file(b, &root, p.parent().unwrap()).is_err());
        let out = h.write(b, "elsewhere/x.jsonl", "{}\n");
        assert!(checked_file(b, &root, &out).is_err());
        let dotted = root.join("projects/-w-orchard/../-w-orchard/5f0c.jsonl");
        assert!(
            checked_file(b, &root, &dotted).is_err(),
            "a path with .. is not its true name"
        );
    })
    .unwrap();
}

/// A link above the root is the machine's (macOS's `/var` is `/private/var`): the file is granted whichever way the
/// root and the file name it; a link below the root is still refused.
#[test]
fn a_link_above_the_root_is_the_machines_and_one_below_it_is_refused() {
    saman::entry(|b| {
        let h = Home::new(b);
        let p = h.claude(b, "5f0c", "count the apples");
        let linked = h.home.with_file_name("linked-home");
        eitri::fs::symlink(b, &h.home, &linked).unwrap();
        let via_link = linked.join(p.strip_prefix(&h.home).unwrap());
        let real = eitri::fs::canonicalize(b, &p).unwrap();
        assert_eq!(
            checked_file(b, &linked.join(".claude"), &via_link),
            Ok(real.clone())
        );
        assert_eq!(
            checked_file(b, &h.home.join(".claude"), &via_link),
            Ok(real.clone())
        );
        assert_eq!(checked_file(b, &linked.join(".claude"), &p), Ok(real));
        // a folder below the root that is a link to another folder of the root
        let root = h.home.join(".claude");
        eitri::fs::symlink(b, p.parent().unwrap(), root.join("projects/-w-elsewhere")).unwrap();
        assert!(checked_file(b, &root, &root.join("projects/-w-elsewhere/5f0c.jsonl")).is_err());
    })
    .unwrap();
}

#[test]
fn the_history_methods_are_the_users_alone() {
    let ours: Vec<_> = runstav::registry::registry()
        .iter()
        .filter(|m| m.name.starts_with("agents/history/"))
        .collect();
    assert_eq!(ours.len(), 5);
    for m in ours {
        assert_eq!(m.classes, [runstav::registry::Class::User], "{}", m.name);
    }
    // no coordination tool an agent has reads them
    for t in verk::tools() {
        let name = t.name();
        assert!(
            !name.contains("history") || name.starts_with("graph_history"),
            "{name}"
        );
    }
}

#[test]
fn fts_queries_are_phrases_with_a_prefix_last() {
    assert_eq!(
        fts_query("count  apples").as_deref(),
        Some("\"count\" \"apples\"*")
    );
    assert_eq!(fts_query("a\"b").as_deref(), Some("\"a\"\"b\"*"));
    assert_eq!(fts_query("   "), None);
}

#[test]
fn a_cli_taken_out_leaves_the_index_and_off_deletes_it() {
    saman::entry(|b| {
        let h = Home::new(b);
        h.claude(b, "5f0c", "count the apples");
        h.write(
            b,
            "codex-home/sessions/2026/11/03/rollout-2026-11-03T07-00-00-0199-c0de.jsonl",
            &codex_text(),
        );
        h.history.scan(b).unwrap();
        assert_eq!(h.list().len(), 2);
        let roots = h.history.roots().unwrap().only(&["codex".to_owned()]);
        assert_eq!(roots.claude, None);
        h.history.configure(h.state.join(DB), roots);
        h.history.scan(b).unwrap();
        assert_eq!(
            h.list()
                .iter()
                .map(|s| s.program.word.as_str())
                .collect::<Vec<_>>(),
            ["codex"]
        );
        assert!(h.history.search(b, "apples").unwrap().is_empty());
        h.history.off(b, &h.state.join(DB));
        assert!(!eitri::fs::present(b, h.state.join(DB)));
        assert!(h.list().is_empty());
        assert_eq!(h.history.scan(b).unwrap(), 0, "nothing is read while off");
        assert!(!eitri::fs::present(b, h.state.join(DB)));
    })
    .unwrap();
}

// [D] pure (a file): a transcript that grows by a line with no turn writes no turn again (the laptop's history.db was
// written all the time: each such line wrote the whole session anew)
#[test]
fn a_line_that_makes_no_turn_writes_no_turn_again() {
    saman::entry(|b| {
        let h = Home::new(b);
        let p = h.claude(b, "c1", "count the apples");
        h.history.scan(b).unwrap();
        let last_row = || {
            let db = h.history.reader(b).unwrap().unwrap();
            let mut st = db.prepare("select max(rowid) from turn").unwrap();
            let mut rows = st.query_map([], |r| r.get::<_, i64>(0)).unwrap();
            rows.next().unwrap().unwrap()
        };
        let before = last_row();
        eitri::fs::append(b, &p, false)
            .unwrap()
            .write_all(b"{\"type\":\"file-history-snapshot\"}\n")
            .unwrap();
        assert!(h.history.scan_changed(b).unwrap().1);
        assert_eq!(last_row(), before);
    })
    .unwrap();
}

#[test]
fn an_unchanged_scan_opens_no_file_and_writes_nothing() {
    saman::entry(|b| {
        let h = Home::new(b);
        h.claude(b, "c1", "count the apples");
        h.claude(b, "c2", "count the pears");
        assert_eq!(h.history.scan_changed(b).unwrap(), (2, true));
        let reads = h.history.reads();
        assert_eq!(reads, 2);
        let db = h.state.join(DB);
        // the index's mtime moved into the past, so a write would show without waiting for a clock tick
        let past = eitri::fs::metadata(b, &db).unwrap().modified().unwrap()
            - std::time::Duration::from_secs(3600);
        eitri::open_existing(b, &db)
            .map_err(std::io::Error::from)
            .unwrap()
            .set_modified(past)
            .unwrap();
        let before = eitri::fs::metadata(b, &db).unwrap().modified().unwrap();
        let (n, changed) = h.history.scan_changed(b).unwrap();
        assert_eq!((n, changed), (2, false), "nothing changed");
        assert_eq!(h.history.reads(), reads, "no file was opened");
        assert_eq!(
            eitri::fs::metadata(b, &db).unwrap().modified().unwrap(),
            before,
            "the index was not written"
        );
        // a changed file is read again, and only that one
        let p = h.claude(b, "c1", "count the apples and the plums");
        eitri::fs::append(b, &p, false)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        assert!(h.history.scan_changed(b).unwrap().1);
        assert_eq!(h.history.reads(), reads + 1);
        // a file gone is dropped and reported
        eitri::fs::remove_file(b, &p).unwrap();
        assert_eq!(h.history.scan_changed(b).unwrap(), (1, true));
    })
    .unwrap();
}

#[test]
fn a_session_older_than_the_cap_is_neither_listed_nor_searchable() {
    saman::entry(|b| {
        let h = Home::new(b);
        let old = h.claude(b, "old1", "count the quinces");
        let fresh = h.claude(b, "new1", "count the quinces");
        let back = |p: &Path, days: u64| {
            // from the file's own mtime (just made), so no clock is read
            let t = eitri::fs::metadata(b, p).unwrap().modified().unwrap()
                - std::time::Duration::from_secs(days * 86_400);
            eitri::open_existing(b, p)
                .map_err(std::io::Error::from)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        back(&old, 200);
        back(&fresh, 10);
        // no cap: both
        assert_eq!(h.history.scan(b).unwrap(), 2);
        // the cap of 180 days: the old one leaves the index, the 10-day one stays
        let roots = h.history.roots().unwrap().within(180);
        h.history.configure(h.state.join(DB), roots);
        assert_eq!(h.history.scan(b).unwrap(), 1);
        let ids: Vec<String> = h.list().into_iter().map(|s| s.id).collect();
        assert_eq!(ids, ["new1"]);
        let hits = h.history.search(b, "quinces").unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session.id, "new1");
        // 0 is no cap
        let roots = h.history.roots().unwrap().within(0);
        h.history.configure(h.state.join(DB), roots);
        assert_eq!(h.history.scan(b).unwrap(), 2);
    })
    .unwrap();
}

#[test]
fn a_file_of_unknown_line_types_is_drift_and_ignored_types_are_not() {
    saman::entry(|b| {
        let h = Home::new(b);
        // 12 lines: 2 known, 10 of a type no reader has heard of
        let mut odd = claude_lines("odd1", "/w/orchard", "count the apples");
        for i in 0..10 {
            odd.push_str(&format!("{}\n", json!({"type":"brand-new-kind","n":i})));
        }
        h.write(b, &format!("{CLAUDE_PROJECTS}/-w-orchard/odd1.jsonl"), &odd);
        // 12 lines of types skipped on purpose
        let mut quiet = claude_lines("quiet1", "/w/orchard", "count the pears");
        for i in 0..10 {
            quiet.push_str(&format!(
                "{}\n",
                json!({"type":"file-history-snapshot","n":i})
            ));
        }
        h.write(
            b,
            &format!("{CLAUDE_PROJECTS}/-w-orchard/quiet1.jsonl"),
            &quiet,
        );
        // few lines: too small to say
        h.write(
            b,
            &format!("{CLAUDE_PROJECTS}/-w-orchard/tiny1.jsonl"),
            &format!("{}\n", json!({"type":"brand-new-kind"})),
        );
        h.history.scan(b).unwrap();
        let d = h.history.drift(b).unwrap();
        assert_eq!(
            d,
            vec![PastDrift {
                program: program_of(Provider::Claude),
                files: 1,
                unknown_pct: 83
            }]
        );
    })
    .unwrap();
}

#[test]
fn a_touched_scan_reads_only_the_folders_the_os_named_and_a_full_scan_reads_all() {
    saman::entry(|b| {
        let h = Home::new(b);
        let line = |sid: &str, text: &str| claude_lines(sid, "/w/orchard", text);
        let pa = h.write(
            b,
            &format!("{CLAUDE_PROJECTS}/-w-one/a1.jsonl"),
            &line("a1", "count the apples"),
        );
        let pb = h.write(
            b,
            &format!("{CLAUDE_PROJECTS}/-w-two/b1.jsonl"),
            &line("b1", "count the pears"),
        );
        // the first scan reads every folder, touched or not
        assert_eq!(h.history.scan_touched(b, &[]).unwrap(), (2, true));
        let reads = h.history.reads();
        // an append to a file of a folder nobody named is not seen...
        let append = |p: &Path| {
            let mut f = eitri::fs::append(b, p, false).unwrap();
            f.write_all(b"{\"type\":\"user\",\"message\":{\"content\":\"more\"}}\n")
                .unwrap();
        };
        append(&pa);
        append(&pb);
        assert!(!h.history.scan_touched(b, &[]).unwrap().1);
        assert_eq!(h.history.reads(), reads);
        // ...the folder the OS named is read again, and only that one
        assert!(
            h.history
                .scan_touched(b, std::slice::from_ref(&pa))
                .unwrap()
                .1
        );
        assert_eq!(h.history.reads(), reads + 1);
        // a full scan (events lost) reads them all
        assert!(h.history.scan_changed(b).unwrap().1);
        assert_eq!(h.history.reads(), reads + 2);
        // a file taken away is seen when its folder is named
        eitri::fs::remove_file(b, &pb).unwrap();
        assert_eq!(h.history.scan_touched(b, &[pb]).unwrap(), (1, true));
    })
    .unwrap();
}

/// A scan holds what it needs for as long as it runs. Every call a handler makes on a runtime worker still answers
/// meanwhile: none of them waits for the scan.
#[test]
fn a_held_scan_does_not_stop_the_calls_of_the_handlers() {
    saman::entry(|b| {
        let h = Home::new(b);
        h.claude(b, "5f0c", "count the apples");
        h.history.scan(b).unwrap();
        let (done, answered) = std::sync::mpsc::channel();
        let held = h.history.hold_scan(b);
        std::thread::scope(|s| {
            // the scoped thread takes its own token: the test thread's cannot cross to it
            s.spawn(|| {
                saman::entry(|b| {
                    let roots = h.history.roots().unwrap();
                    h.history.configure(h.state.join(DB), roots);
                    assert!(!h.history.dirs().is_empty());
                    assert_eq!(h.history.count(), 1);
                    assert_eq!(h.history.sessions().len(), 1);
                    let hits = h.history.search(b, "apples").unwrap();
                    let found = h.history.find(b, Provider::Claude, "5f0c").is_ok();
                    let drift = h.history.drift(b).is_ok();
                    done.send((hits.len(), found, drift)).unwrap();
                })
                .unwrap();
            });
            let got = saman::recv_timeout(b, &answered, std::time::Duration::from_secs(10));
            // released first, so that a call that waited ends and the scope can join it
            drop(held);
            assert_eq!(
                got.ok(),
                Some((1, true, true)),
                "the calls answered while the scan ran"
            );
        });
    })
    .unwrap();
}

/// A history over HOME's folders and index, shareable with threads (the `Home` one is owned by value).
fn shared_history(h: &Home) -> std::sync::Arc<History> {
    let history = std::sync::Arc::new(History::default());
    history.configure(h.state.join(DB), Roots::of(&h.home, |_| None));
    history
}

fn session_rows(history: &History, b: &saman::Blocking) -> i64 {
    history
        .reader(b)
        .unwrap()
        .expect("the index is there")
        .query_row("select count(*) from session", [], |r| r.get(0))
        .unwrap()
}

/// Two scans of the same root at once find each file exactly once: the turn makes a scan one step, so the second one
/// starts from the state the first left (known files), not from an empty one.
/// Mutation it catches: the turn taken out while the state is still taken out of its lock; the second scan then
/// finds the default state, opens the index again with nothing known and reads (and rows) every file twice.
#[test]
fn two_concurrent_scans_find_each_file_once() {
    saman::entry(|b| {
        let h = Home::new(b);
        for id in ["a1", "b2", "c3"] {
            h.claude(b, id, "count the apples");
        }
        let history = shared_history(&h);
        let handles: Vec<_> = (0..2)
            .map(|n| {
                let history = history.clone();
                saman::spawn_thread(&format!("past-scan-{n}"), move |b| history.scan(b).unwrap())
                    .unwrap()
            })
            .collect();
        for handle in handles {
            assert_eq!(saman::join(b, handle).unwrap(), 3);
        }
        assert_eq!(session_rows(&history, b), 3, "one row per file");
        assert_eq!(history.sessions().len(), 3);
        assert_eq!(
            history.reads(),
            3,
            "each file opened once: the second scan knew them"
        );
    })
    .unwrap();
}

/// A reader while scans run gets the list of the scan before or after, never an empty one: the state is out of its lock
/// during a scan, but only the scans see it (under the turn); a reader uses the list (swapped whole) and the index.
/// Mutation it catches: the list cleared or rebuilt in place by a scan (or a reader given the taken-out default state),
/// which shows an empty list while a scan runs.
#[test]
fn a_reader_during_scans_sees_the_list_before_or_after() {
    saman::entry(|b| {
        let h = Home::new(b);
        h.claude(b, "a1", "count the apples");
        let history = shared_history(&h);
        assert_eq!(history.scan(b).unwrap(), 1);
        let new_file = h.claude(b, "b2", "count the pears");
        let scanner = {
            let history = history.clone();
            saman::spawn_thread("past-scan-grow", move |b| {
                // the OS named the new file: the first scan reads it and swaps the list from one session to two
                for _ in 0..20 {
                    history
                        .scan_touched(b, std::slice::from_ref(&new_file))
                        .unwrap();
                }
            })
            .unwrap()
        };
        for _ in 0..200 {
            let n = history.sessions().len();
            assert!(n == 1 || n == 2, "the list before or after a scan, not {n}");
            let rows = session_rows(&history, b);
            assert!(
                rows == 1 || rows == 2,
                "the index before or after, not {rows}"
            );
        }
        saman::join(b, scanner).unwrap();
        assert_eq!(history.sessions().len(), 2);
    })
    .unwrap();
}

/// A saturated disk holds the scan; the scan goes on once the disk is calm (`stund::Manual`: no disk speed, no real time).
#[test]
fn a_saturated_disk_holds_the_scan_until_the_disk_is_calm() {
    use std::sync::atomic::{AtomicBool, Ordering};
    saman::entry(|b| {
        let clock = stund::Manual::default();
        let _on = clock.on_this_thread();
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let state = tmp.path().join("state");
        eitri::fs::create_dir_all(b, &state).unwrap();
        let session = home.join(format!("{CLAUDE_PROJECTS}/-w-orchard/5f0c.jsonl"));
        eitri::fs::create_dir_all(b, session.parent().unwrap()).unwrap();
        eitri::fs::write(
            b,
            &session,
            claude_lines("5f0c", "/w/orchard", "count the apples"),
        )
        .unwrap();
        // the disk of the index's folder: another store of the disk says it is saturated
        let disks = urdr::disk::Disks::default();
        let other = disks.join(b, &state, "test/other.db").unwrap();
        other.report(
            stund::Instant::ORIGIN + clock.elapsed(),
            Some((2, urdr::pressure::PressureWhy::BackgroundFull)),
        );
        let history = std::sync::Arc::new(History::default());
        history.configure_on(
            state.join(DB),
            Roots::of(&home, |_| None),
            Some(disks.clone()),
        );
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let scan = {
            let (history, done) = (history.clone(), done.clone());
            saman::spawn_thread("past-scan-test", move |b| {
                let n = history.scan(b).unwrap();
                done.store(true, Ordering::Release);
                n
            })
            .unwrap()
        };
        // the scan reached its wait: the one timer on the clock is the wait's own bound
        skuld::wait_until("the scan waits on the saturated disk", 10, || {
            (clock.sleepers() >= 1).then_some(())
        });
        assert!(
            !done.load(Ordering::Acquire),
            "a saturated disk holds the scan"
        );
        assert!(history.sessions().is_empty());
        // the disk is calm: the wait ends on the disk's reading, and the scan goes on
        other.report(stund::Instant::ORIGIN + clock.elapsed(), None);
        skuld::wait_until("the scan ends", 10, || {
            done.load(Ordering::Acquire).then_some(())
        });
        assert_eq!(saman::join(b, scan).unwrap(), 1);
    })
    .unwrap();
}

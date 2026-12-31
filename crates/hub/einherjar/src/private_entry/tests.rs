use super::*;
use runstav::methods::timeline::{Step, StepDetail};

/// The word about a path, for the test: `.env` is private, all else is normal.
struct Table;

impl Judge for Table {
    fn words_of(&self, paths: Vec<PathBuf>) -> Boxed<'_, villa::Result<Vec<Privacy>>> {
        Box::pin(std::future::ready(Ok(paths
            .iter()
            .map(|p| {
                if p.ends_with(".env") {
                    Privacy::Denied
                } else {
                    Privacy::Normal
                }
            })
            .collect())))
    }
}

async fn folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in [".env", "notes.txt"] {
        eitri::fs::write_atomic_async(&dir.path().join(name), "x\n")
            .await
            .unwrap();
    }
    dir
}

fn entry(kind: EntryType, rest: Value) -> Entry {
    let Value::Object(rest) = rest else {
        panic!("an entry is an object");
    };
    Entry { kind, rest }
}

fn output(text: &str) -> Value {
    json!([{"type": "content", "content": {"type": "text", "text": text}}])
}

async fn one(cwd: &Path, rest: Value) -> String {
    let judged = judged(
        Some(&Table),
        Some(cwd.to_path_buf()),
        vec![(0, entry(EntryType::Tool, rest))],
    )
    .await;
    serde_json::to_string(&judged[0].1).unwrap()
}

#[test]
fn a_command_that_names_a_private_file_leaves_no_output_on_the_disk() {
    saman::block_on_current(async {
        let dir = folder().await;
        let out = one(
            dir.path(),
            json!({"kind": "execute", "title": "cat .env", "rawInput": {"command": "cat .env"},
                   "content": output("SECRETWORD")}),
        )
        .await;
        assert!(!out.contains("SECRETWORD"), "{out}");
        assert!(out.contains("\"private\":true"), "{out}");
        let out = one(
            dir.path(),
            json!({"kind": "execute", "title": "cat notes.txt", "rawInput": {"command": "cat notes.txt"},
                   "content": output("PUBLICWORD")}),
        )
        .await;
        assert!(out.contains("PUBLICWORD"), "{out}");
        // the command does not name the file; its output does
        let out = one(
            dir.path(),
            json!({"kind": "execute", "title": "show", "rawInput": {"command": "show"},
                   "content": output(".env:1:SECRETWORD")}),
        )
        .await;
        assert!(!out.contains("SECRETWORD"), "{out}");
    });
}

#[test]
fn a_search_leaves_no_hit_of_a_private_file_on_the_disk() {
    saman::block_on_current(async {
        let dir = folder().await;
        let out = one(
            dir.path(),
            json!({"kind": "search", "title": "Search KEY", "rawInput": {"pattern": "KEY"},
                   "content": output(".env:1:KEY=SECRETWORD\nnotes.txt:2:KEY PUBLICWORD")}),
        )
        .await;
        assert!(!out.contains("SECRETWORD"), "{out}");
        assert!(!out.contains("PUBLICWORD"), "{out}");
        assert!(out.contains("\"hits\":2"), "{out}");
        assert!(out.contains("Search KEY"), "{out}");
    });
}

#[test]
fn a_relative_name_with_no_folder_is_private() {
    saman::block_on_current(async {
        let judged = judged(
            Some(&Table),
            None,
            vec![(
                0,
                entry(
                    EntryType::Tool,
                    // the title names no path: the place alone says that nobody knows the file
                    json!({"kind": "read", "title": "Read", "locations": [{"path": "src/a.rs"}],
                           "content": output("SECRETWORD")}),
                ),
            )],
        )
        .await;
        let out = serde_json::to_string(&judged[0].1).unwrap();
        assert!(!out.contains("SECRETWORD"), "{out}");
    });
}

fn step(detail: StepDetail) -> Step {
    let mut step: Step = serde_json::from_value(json!({
        "id": 1, "session": "s", "seq": 1, "class": "tool", "start": 0.0
    }))
    .unwrap();
    step.detail = Some(detail);
    step
}

async fn slice_told(cwd: &Path, text: &str) -> String {
    let slice = Slice {
        id: "s".into(),
        steps: vec![step(StepDetail {
            path: Some(".env".into()),
            origin: "acp".into(),
            ..StepDetail::default()
        })],
        entries: vec![
            (0, entry(EntryType::User, json!({"text": text}))),
            (
                1,
                entry(
                    EntryType::Tool,
                    json!({"kind": "read", "title": "Read .env", "locations": [{"path": ".env"}],
                           "content": output("SECRETWORD")}),
                ),
            ),
        ],
        next: None,
    };
    let told = told(Some(&Table), cwd.to_path_buf(), slice).await;
    serde_json::to_string(&told).unwrap()
}

#[test]
fn a_slice_for_a_manager_has_no_secret() {
    saman::block_on_current(async {
        let dir = folder().await;
        // built in two pieces: this source is public
        let key = ["sk-ant-", "api03-Zk3Qw9Lm2Xv8Rt5Yp7Hn4Bd6Fg1Jc0Ua"].concat();
        let out = slice_told(dir.path(), &format!("the key is {key}")).await;
        assert!(!out.contains(&key), "{out}");
        assert!(!out.contains("SECRETWORD"), "{out}");
    });
}

#[test]
fn a_manager_agent_gets_no_private_path() {
    saman::block_on_current(async {
        let dir = folder().await;
        let out = slice_told(dir.path(), "read .env and notes.txt").await;
        assert!(!out.contains(".env"), "{out}");
        assert!(out.contains("a private file"), "{out}");
        assert!(out.contains("notes.txt"), "{out}");
    });
}

/// The word about a path while the deny list cannot be read.
struct NoList;

impl Judge for NoList {
    fn words_of(&self, _: Vec<PathBuf>) -> Boxed<'_, villa::Result<Vec<Privacy>>> {
        Box::pin(std::future::ready(Err(villa::Error::unavailable(
            "the deny list cannot be read",
        ))))
    }
}

/// Catches: a manager's slice that gives the text of a step on a file while nobody can say whether the file is private.
#[test]
fn a_slice_while_the_list_cannot_be_read_gives_no_text_of_a_step_on_a_file() {
    saman::block_on_current(async {
        let dir = folder().await;
        let slice = Slice {
            id: "s".into(),
            steps: Vec::new(),
            entries: vec![(
                0,
                entry(
                    EntryType::Tool,
                    json!({"kind": "read", "title": "Read notes.txt", "locations": [{"path": "notes.txt"}],
                           "content": output("SECRETWORD")}),
                ),
            )],
            next: None,
        };
        let told = told(Some(&NoList), dir.path().to_path_buf(), slice).await;
        let out = serde_json::to_string(&told).unwrap();
        assert!(!out.contains("SECRETWORD"), "{out}");
        assert!(!out.contains("notes.txt"), "{out}");
    });
}

#[test]
fn a_check_that_cannot_answer_hides_the_command() {
    saman::block_on_current(async {
        let dir = folder().await;
        let names = |host: Option<&'static Table>, text: &str| {
            names_private(host, dir.path().to_path_buf(), vec![text.to_owned()])
        };
        assert!(names(Some(&Table), "cat .env").await);
        assert!(!names(Some(&Table), "cat notes.txt").await);
        // nobody can say what the file is: the text may not be stored
        assert!(names(None, "cat notes.txt").await);
        // a text that names no file needs nobody
        assert!(!names(None, "cargo test").await);
    })
}

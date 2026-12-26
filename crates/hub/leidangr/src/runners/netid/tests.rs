//! test-pattern: [D] pure, the trees are given by hand.

use super::*;

/// One tree: `(path, mode, text)`; a file whose text is none is not text.
struct Tree1 {
    files: Vec<TreeFile>,
    texts: BTreeMap<String, String>,
}

impl Files for Tree1 {
    fn files(&self) -> &[TreeFile] {
        &self.files
    }
    fn text(&self, _b: &saman::Blocking, path: &str) -> Option<String> {
        self.texts.get(path).cloned()
    }
}

const PLAIN: u32 = 0o100644;
const EXEC: u32 = 0o100755;

fn tree() -> Tree1 {
    let rows: [(&str, u32, Option<&str>); 10] = [
        ("a.lock", PLAIN, Some("v1")),
        ("bin.dat", PLAIN, None),
        ("lib.sh", PLAIN, Some("f() { :; }")),
        ("link", LINK, Some("sub/run.sh")),
        ("plain.py", PLAIN, Some("print()")),
        ("sub/data.txt", PLAIN, Some("d")),
        ("sub/run.sh", EXEC, Some("echo")),
        ("sub/tool.py", PLAIN, Some("#!/usr/bin/env python3\n")),
        ("sub/up.sh", PLAIN, Some("echo up")),
        ("x.sh", PLAIN, Some("echo x")),
    ];
    Tree1 {
        files: rows
            .iter()
            .map(|(p, m, _)| TreeFile::new(p.to_string(), *m, format!("blob-{p}")))
            .collect(),
        texts: rows
            .iter()
            .filter_map(|(p, _, t)| Some((p.to_string(), t.as_deref()?.to_string())))
            .collect(),
    }
}

/// The scripts of the one entry `e` whose lines are LINES, by path.
fn scripts(b: &saman::Blocking, table: &str, lines: &str) -> Vec<String> {
    let text = format!(
        "jobs = 1\nproject = \"p\"\n\n[toolchains.t]\nimage = \"registry.example/t@sha256:{}\"\n\n[[{table}]]\nname = \"e\"\n\
         toolchain = \"t\"\nhosts = [\"crates.io:443\"]\n{lines}\n",
        "0".repeat(64)
    );
    let pack = vordr::jobs::load(&text, "jobs.toml").unwrap_or_else(|e| panic!("{lines}: {e:?}"));
    let canon = pack.resolve("e").unwrap();
    let found = scripts_of(b, pack.entry("e").unwrap(), &canon, &tree());
    for (path, blob) in &found {
        assert_eq!(blob, &format!("blob-{path}"));
    }
    found.into_keys().collect()
}

// [D] pure: what a command runs, in each form that names a file of the tree, and what is only data to it
#[test]
fn the_scripts_of_a_stage_are_the_files_that_its_command_runs() {
    saman::entry(|b| {
        let rows: [(&str, &[&str]); 19] = [
            (r#"["bash", "x.sh"]"#, &["x.sh"]),
            (
                r#"["/usr/bin/env", "bash", "-eu", "./x.sh", "a.lock"]"#,
                &["x.sh"],
            ),
            (
                r#"["bash", "-o", "pipefail", "--rcfile=no", "x.sh"]"#,
                &["x.sh"],
            ),
            (r#"["python3.13", "plain.py"]"#, &["plain.py"]),
            (r#"["node", "{src}/plain.py"]"#, &["plain.py"]),
            (r#"["sub/run.sh"]"#, &["sub/run.sh"]),
            (r#"["link"]"#, &["link", "sub/run.sh"]),
            (r#"["env", "sub/tool.py"]"#, &["sub/tool.py"]),
            (
                r#"["sh", "-c", "cd sub; sh x.sh && . lib.sh"]"#,
                &["lib.sh", "x.sh"],
            ),
            (
                r#"["sh", "-ec", "out=$(python3 'plain.py')"]"#,
                &["plain.py"],
            ),
            (
                r#"["sh", "-c", "if true; then source x.sh; fi"]"#,
                &["x.sh"],
            ),
            (
                r#"["tool", "--with", "sub/../sub/run.sh"]"#,
                &["sub/run.sh"],
            ),
            // not text: nothing says that it is no script
            (r#"["tool", "bin.dat"]"#, &["bin.dat"]),
            (r#"["cp", "x.sh", "a.lock"]"#, &[]),
            (r#"["bash", "-c", "echo", "a.lock"]"#, &[]),
            (r#"["tool", "sub", "../x.sh", "/x.sh"]"#, &[]),
            (r#"["sh", "-c", "cat x.sh | tool"]"#, &[]),
            (r#"["bash", "missing.sh"]"#, &[]),
            (r#"["true"]"#, &[]),
        ];
        for (run, want) in rows {
            assert_eq!(scripts(b, "stage", &format!("run = {run}")), want, "{run}");
        }
    })
    .unwrap();
}

// [D] pure: a fetch gets its pins only: a script among them counts by its mode, or by its first line when it is named without a
// glob; a file that the pins do not name is no script of it
#[test]
fn the_scripts_of_a_fetch_are_among_its_pins() {
    saman::entry(|b| {
        let rows: [(&str, &str, &[&str]); 5] = [
            (r#"["a.lock", "x.sh"]"#, r#"["get"]"#, &[]),
            (r#"["a.lock", "x.sh"]"#, r#"["sh", "x.sh"]"#, &["x.sh"]),
            (r#"["sub/tool.py"]"#, r#"["get"]"#, &["sub/tool.py"]),
            (r#"["sub/**"]"#, r#"["get"]"#, &["sub/run.sh"]),
            (r#"["a.lock"]"#, r#"["sh", "-c", "sh x.sh"]"#, &[]),
        ];
        for (pins, step, want) in rows {
            let lines = format!("kind = \"fetch\"\npins = {pins}\nsteps = [{step}]");
            assert_eq!(scripts(b, "artifact", &lines), want, "{pins} {step}");
        }
    })
    .unwrap();
}

fn id(entry: char, scripts: &str) -> String {
    format!("{}{scripts}", entry.to_string().repeat(64))
}

// [D] pure: the permission of an entry with no script is its hash, as it was; each part of an identity with scripts changes the
// value; a long one keeps the full hash and stays an entry that `jobs/allow` takes
#[test]
fn a_value_is_for_the_whole_identity_and_never_too_long() {
    assert_eq!(value("e", &id('a', "")), format!("e@{}", id('a', "")));
    let all = [
        id('a', ""),
        id('a', "+x=1"),
        id('a', "+x=2"),
        id('a', "+y=1"),
        id('a', "+x=1+y=1"),
        id('b', "+x=1"),
    ];
    let values: BTreeSet<String> = all.iter().map(|i| value("e", i)).collect();
    assert_eq!(values.len(), all.len(), "{values:?}");
    let many: String = (0..40).map(|n| format!("+s{n}=b")).collect();
    let project = forseti::ProjectId("p".into());
    for i in all.iter().chain([&id('a', &many)]) {
        let v = value("e", i);
        assert!(v.len() <= VALUE_MAX, "{v}");
        let mut allow = super::super::allow::Allow::default();
        assert_eq!(
            allow.set(&project, "net", &v, true).unwrap(),
            std::slice::from_ref(&v)
        );
        assert_eq!(allow.entry_allowed(&project, "e"), Some(v.as_str()));
    }
    assert_ne!(
        value("e", &id('a', &many)),
        value("e", &id('a', &format!("{many}+z=1")))
    );
}

// [D] pure: the words name what is new and nothing else, against the last permission, or the base's when there is none
#[test]
fn the_words_name_what_is_new() {
    let now = id('a', "+d/%2Bx.sh=2+y.sh=1");
    let old = id('a', "+d/%2Bx.sh=1+y.sh=1");
    let last = value("e", &old);
    let new_entry = id('b', "+d/%2Bx.sh=2+y.sh=1");
    let rows = [
        (
            &now,
            Some(&old),
            None,
            "runs the script `d/+x.sh`, which is new or changed from the base's",
        ),
        (
            &now,
            None,
            Some(&last),
            "runs the script `d/+x.sh`, which is new or changed from what you allowed last",
        ),
        (
            &new_entry,
            Some(&now),
            None,
            "is new or changed from the base's",
        ),
        (
            &new_entry,
            Some(&old),
            None,
            "is new or changed from the base's, and it runs the script `d/+x.sh`, which is new or changed from the base's",
        ),
        (
            &now,
            None,
            None,
            "is new or changed from the base's, and it runs the scripts `d/+x.sh`, `y.sh`, which are new or changed from the \
             base's",
        ),
    ];
    for (id, base, last, want) in rows {
        assert_eq!(
            says(id, base.map(String::as_str), last.map(String::as_str)),
            want
        );
    }
    let fewer = says(&id('a', "+y.sh=1"), Some(&old), None);
    assert_eq!(fewer, "runs other scripts than the base's");
    // a permission from before the scripts counted has the entry's hash alone
    let before = value("e", &id('a', ""));
    let says = says(&id('a', "+y.sh=1"), None, Some(&before));
    assert!(says.starts_with("runs the script `y.sh`"), "{says}");
}

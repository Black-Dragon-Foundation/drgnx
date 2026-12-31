//! `change move` of a definition that is not Rust, on a real streams service and the real grammar; a small server in
//! the test answers from the texts that it is asked over. Each test is one guard of the composed move.

use super::*;

type Files = BTreeMap<String, String>;

const A: &str = "def area(r):\n    return r\n\n\ndef keep():\n    return 1\n";
const B: &str = "from a import area\nx = area(1)\n";

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The code of LINE: no string and no comment.
fn code(line: &str) -> String {
    let mut quoted = false;
    let held = line.chars().map(|c| {
        let was = quoted;
        quoted ^= c == '"';
        if was || quoted { ' ' } else { c }
    });
    held.collect::<String>()
        .split('#')
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The names of the code of LINE, each with its column.
fn names(line: &str) -> Vec<(usize, String)> {
    let line = code(line);
    let keywords = ["def", "class", "return", "from", "import", "self", "pass"];
    let mut out = Vec::new();
    let mut at = 0;
    for part in line.split_inclusive(|c| !word(c)) {
        let name = part.trim_end_matches(|c| !word(c));
        let first = name.chars().next();
        // a member of another value: this server does not speak of it
        let member = line[..at].ends_with('.');
        if first.is_some_and(|c| !c.is_numeric()) && !keywords.contains(&name) && !member {
            out.push((at, name.to_owned()));
        }
        at += part.len();
    }
    out
}

/// The line and column where FILE defines NAME at its top.
fn top(file: &str, name: &str) -> Option<(u32, u32)> {
    file.lines().enumerate().find_map(|(i, line)| {
        let rest = line.strip_prefix("def ").or(line.strip_prefix("class "));
        if let Some(rest) = rest {
            let found = rest.split(|c| !word(c)).next() == Some(name);
            return found.then(|| (i as u32, (line.len() - rest.len()) as u32));
        }
        line.starts_with(&format!("{name} ="))
            .then_some((i as u32, 0))
    })
}

/// The module and the name of the line `from M import N`.
fn import(line: &str) -> Option<(&str, &str)> {
    line.strip_prefix("from ")?.split_once(" import ")
}

/// The file, line and column where NAME at LINE of the file REL is defined.
fn definition(files: &Files, rel: &str, line: usize, name: &str) -> Option<(String, u32, u32)> {
    let text = &files[rel];
    let here = text.lines().nth(line)?;
    if let Some((module, _)) = import(here)
        && module == name
    {
        return Some((format!("{module}.py"), 0, 0));
    }
    if let Some((l, c)) = top(text, name) {
        return Some((rel.to_owned(), l, c));
    }
    let params = text
        .lines()
        .take(line + 1)
        .enumerate()
        .filter(|(_, l)| l.trim_start().starts_with("def ") && l.contains('('));
    for (i, l) in params.collect::<Vec<_>>().into_iter().rev() {
        let open = l.find('(').unwrap_or_default();
        if let Some((at, _)) = names(&l[open..]).into_iter().find(|n| n.1 == name) {
            return Some((rel.to_owned(), i as u32, (open + at) as u32));
        }
    }
    text.lines().filter_map(import).find_map(|(module, n)| {
        let file = format!("{module}.py");
        let (l, c) = top(files.get(&file)?, name).filter(|_| n == name)?;
        Some((file, l, c))
    })
}

/// The names of the file REL that nothing defines, and the imports that bring nothing.
fn missing(files: &Files, rel: &str) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    for (i, line) in files[rel].lines().enumerate() {
        if let Some((module, name)) = import(line) {
            let held = files.get(&format!("{module}.py"));
            if held.and_then(|f| top(f, name)).is_none() {
                out.push((i as u32, name.to_owned()));
            }
            continue;
        }
        for (_, name) in names(line) {
            if definition(files, rel, i, &name).is_none() {
                out.push((i as u32, name));
            }
        }
    }
    out
}

/// What the server says over BASE with the texts of ASK laid over it. It imports no name that starts with `_`.
fn answer(base: &Files, ask: &ServerAsk) -> ServerSaid {
    let mut files = base.clone();
    for (path, text) in ask.texts.iter() {
        let rel = path.strip_prefix(&ask.root).unwrap().to_str().unwrap();
        files.insert(rel.to_owned(), text.clone());
    }
    let rel = ask.path.strip_prefix(&ask.root).unwrap().to_str().unwrap();
    let root = &ask.root;
    let at =
        |file: &str, line: u32, column: u32, text: String| place(root, file, line, column, &text);
    let line = files[rel]
        .lines()
        .nth(ask.line as usize)
        .unwrap_or_default();
    let under = names(line)
        .into_iter()
        .find(|(c, n)| (*c..*c + n.len()).contains(&(ask.column as usize)));
    let places = match &ask.what {
        ServerWhat::Definition => under
            .and_then(|(_, n)| definition(&files, rel, ask.line as usize, &n))
            .map(|(f, l, c)| at(&f, l, c, String::new()))
            .into_iter()
            .collect(),
        ServerWhat::References => {
            let name = under.map(|u| u.1).unwrap_or_default();
            let target = definition(&files, rel, ask.line as usize, &name);
            let mut out = Vec::new();
            for (file, text) in &files {
                for (i, line) in text.lines().enumerate() {
                    for (c, n) in names(line) {
                        if n == name && definition(&files, file, i, &n) == target {
                            out.push(at(file, i as u32, c as u32, String::new()));
                        }
                    }
                }
            }
            out
        }
        ServerWhat::Problems => missing(&files, rel)
            .into_iter()
            .map(|(l, n)| at(rel, l, 0, format!("{n} is not defined")))
            .collect(),
        ServerWhat::Source(kind) if kind == "source.addMissingImports" => {
            let mut wanted: Vec<String> = missing(&files, rel).into_iter().map(|m| m.1).collect();
            wanted.sort();
            wanted.dedup();
            let lines: String = wanted
                .iter()
                .filter(|n| !n.starts_with('_'))
                .filter_map(|n| {
                    let file = files
                        .iter()
                        .find(|(f, t)| *f != rel && top(t, n).is_some())?;
                    Some(format!(
                        "from {} import {n}\n",
                        file.0.trim_end_matches(".py")
                    ))
                })
                .collect();
            let edit = ServerPlace {
                end_line: 0,
                end_column: 0,
                ..at(rel, 0, 0, lines.clone())
            };
            if lines.is_empty() {
                Vec::new()
            } else {
                vec![edit]
            }
        }
        ServerWhat::Source(kind) if kind == "source.removeUnusedImports" => {
            let broken: BTreeSet<u32> = missing(&files, rel).into_iter().map(|m| m.0).collect();
            let gone = files[rel]
                .lines()
                .enumerate()
                .filter(|(i, l)| import(l).is_some() && broken.contains(&(*i as u32)));
            gone.map(|(i, _)| ServerPlace {
                end_line: i as u32 + 1,
                end_column: 0,
                ..at(rel, i as u32, 0, String::new())
            })
            .collect()
        }
        _ => Vec::new(),
    };
    ServerSaid {
        places,
        ..ServerSaid::default()
    }
}

/// The move of the definition on the line HEAD of `a.py` to `c.py` over FILES, with what the agent says of places and
/// CHANGE made to each answer of the server.
async fn moved(
    dir: &Path,
    files: &[(&str, &str)],
    head: &str,
    said: serde_json::Value,
    change: impl Fn(&ServerAsk, &mut ServerSaid) + Send + Sync + 'static,
) -> (Service, Seat, villa::Result<String>) {
    let (svc, seat) = project(dir, files).await;
    let base: Files = files
        .iter()
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    let paths: Vec<String> = base.keys().cloned().collect();
    let line = base["a.py"]
        .lines()
        .position(|l| l == head)
        .expect("the line of the definition");
    let mut args = said;
    args["def"] = format!("a.py:{}@{}", line + 1, line_hash(&format!("{head}\n"))).into();
    args["to"] = "c.py".into();
    let moving = super::super::super::moving::from_args(&args).unwrap();
    let f = fake(Ok("pyright"), move |ask| {
        let mut said = answer(&base, ask);
        change(ask, &mut said);
        Ok(said)
    })
    .await;
    let made = composed::composed(&f, &svc, &seat, &moving, &paths, &[]).await;
    (svc, seat, made)
}

fn as_it_is(_: &ServerAsk, _: &mut ServerSaid) {}

fn nothing() -> serde_json::Value {
    serde_json::json!({})
}

/// No file of the overlay changed, and none was made.
async fn untouched(svc: &Service, seat: &Seat, err: &villa::Error) {
    let held = svc.overlay_files(seat).await.unwrap();
    let held: Vec<String> = held.into_iter().map(|c| c.path).collect();
    assert_eq!(held, Vec::<String>::new(), "{err}");
}

/// The refusal of the move of `area` over FILES, which must have written nothing.
fn refusal(
    files: &[(&str, &str)],
    said: serde_json::Value,
    change: impl Fn(&ServerAsk, &mut ServerSaid) + Send + Sync + 'static,
) -> String {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat, made) = moved(d.path(), files, "def area(r):", said, change).await;
        let err = made.expect_err("refused");
        untouched(&svc, &seat, &err).await;
        err.message().to_owned()
    })
}

#[test]
fn a_move_writes_the_definition_the_target_and_the_imports_of_its_uses() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let files = [("a.py", A), ("b.py", B), ("c.py", "")];
        let (svc, seat, made) = moved(d.path(), &files, "def area(r):", nothing(), as_it_is).await;
        let made = made.unwrap();
        assert!(made.contains("3 files"), "{made}");
        assert!(made.contains("not proven"), "{made}");
        let text = |f| text_of(&svc, &seat, f);
        assert_eq!(text("a.py").await.unwrap(), "def keep():\n    return 1\n");
        assert_eq!(text("c.py").await.unwrap(), "def area(r):\n    return r\n");
        assert_eq!(
            text("b.py").await.unwrap(),
            "from c import area\nx = area(1)\n"
        );
    });
}

#[test]
fn a_string_that_names_the_old_module_stops_the_move_until_it_is_answered() {
    let b = "from a import area\nx = area(1)\nm = \"a.area\"\nn = \"area\"\n";
    let files = [
        ("a.py", A),
        ("b.py", b),
        ("c.py", ""),
        ("notes.md", "call a.area here\n"),
    ];
    let err = refusal(&files, nothing(), as_it_is);
    let string = format!("b.py:3@{}", line_hash("m = \"a.area\"\n"));
    let note = format!("notes.md:1@{}", line_hash("call a.area here\n"));
    assert!(err.contains(&string) && err.contains(&note), "{err}");
    assert!(!err.contains("b.py:4"), "{err}");
    let d = tempfile::tempdir().unwrap();
    run(async {
        let said = serde_json::json!({"include": [string], "skip": [note]});
        let (svc, seat, made) = moved(d.path(), &files, "def area(r):", said, as_it_is).await;
        let made = made.unwrap();
        assert!(made.contains("b.py:4@"), "{made}");
        let text = text_of(&svc, &seat, "b.py").await.unwrap();
        assert!(text.contains("m = \"c.area\"\nn = \"area\""), "{text}");
        assert_eq!(text_of(&svc, &seat, "notes.md").await, None);
    });
}

#[test]
fn a_code_place_that_the_server_is_silent_on_is_answered_and_never_rewritten() {
    let b = "from a import area\nx = area(1)\ny = other.area\n";
    let files = [("a.py", A), ("b.py", b), ("c.py", "")];
    let place = format!("b.py:3@{}", line_hash("y = other.area\n"));
    let err = refusal(&files, nothing(), as_it_is);
    assert!(err.contains(&place), "{err}");
    let err = refusal(&files, serde_json::json!({"include": [place]}), as_it_is);
    assert!(err.contains("rewrites only"), "{err}");
}

#[test]
fn a_name_of_the_old_file_that_the_target_cannot_import_is_named() {
    let a = "_K = 2\n\n\ndef area(r):\n    return _K\n";
    let err = refusal(
        &[("a.py", a), ("b.py", B), ("c.py", "")],
        nothing(),
        as_it_is,
    );
    assert!(err.contains("`_K` in the moved text"), "{err}");
}

#[test]
fn a_name_that_the_server_does_not_know_is_not_proven() {
    let a = "def area(r):\n    return unknown\n";
    let err = refusal(
        &[("a.py", a), ("b.py", B), ("c.py", "")],
        nothing(),
        as_it_is,
    );
    assert!(err.contains("does not say where it is defined"), "{err}");
}

#[test]
fn more_names_than_can_be_proven_refuse_the_move() {
    let a = format!(
        "def area(r):\n{}    return r\n",
        "    r\n".repeat(ASKED_MAX)
    );
    let err = refusal(
        &[("a.py", &a), ("b.py", B), ("c.py", "")],
        nothing(),
        as_it_is,
    );
    assert!(err.contains("are proven"), "{err}");
}

#[test]
fn two_files_that_would_import_each_other_refuse_the_move() {
    let a = "K = 2\n\n\ndef area(r):\n    return K\n\n\ny = area(2)\n";
    let err = refusal(
        &[("a.py", a), ("b.py", B), ("c.py", "")],
        nothing(),
        as_it_is,
    );
    assert!(err.contains("would import each other"), "{err}");
}

#[test]
fn a_nested_definition_and_a_use_in_the_target_refuse_the_move() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let a = "class K:\n    def area(r):\n        return r\n";
        let files = [("a.py", a), ("c.py", "")];
        let (svc, seat, made) =
            moved(d.path(), &files, "    def area(r):", nothing(), as_it_is).await;
        let err = made.unwrap_err();
        assert!(err.message().contains("top level"), "{err}");
        untouched(&svc, &seat, &err).await;
    });
    let c = "from a import area\nx = area(1)\n";
    let err = refusal(&[("a.py", A), ("c.py", c)], nothing(), as_it_is);
    assert!(err.contains("above the end"), "{err}");
}

#[test]
fn more_uses_than_can_be_proven_refuse_the_move() {
    let b = format!(
        "from a import area\n{}",
        "x = area(1)\n".repeat(ASKED_MAX + 1)
    );
    let err = refusal(
        &[("a.py", A), ("b.py", &b), ("c.py", "")],
        nothing(),
        as_it_is,
    );
    assert!(err.contains("uses are proven"), "{err}");
}

#[test]
fn an_import_that_the_server_is_silent_on_refuses_the_move() {
    // the target gets an import of the old file, and the server says nothing of where it goes
    let a = "K = 2\n\n\ndef area(r):\n    return K\n";
    let err = refusal(
        &[("a.py", a), ("b.py", B), ("c.py", "")],
        nothing(),
        |ask, said| {
            let import = ask.path.ends_with("c.py") && ask.line == 0;
            if import && ask.what == ServerWhat::Definition {
                said.places.clear();
            }
        },
    );
    assert!(err.contains("does not say where"), "{err}");
    assert!(err.contains("import each other"), "{err}");
}

#[test]
fn a_moved_text_that_an_import_action_rewrites_refuses_the_move() {
    let files = [("a.py", A), ("b.py", B), ("c.py", "")];
    let err = refusal(&files, nothing(), |ask, said| {
        let adds = matches!(&ask.what, ServerWhat::Source(k) if k == "source.addMissingImports");
        if adds && ask.path.ends_with("c.py") {
            said.places.push(place(&ask.root, "c.py", 0, 4, "AREA"));
        }
    });
    assert!(err.contains("rewrites the moved text"), "{err}");
}

// The design: a target that is missing is refused, and no file is made; the agent makes it first.
#[test]
fn a_target_that_is_not_there_is_refused_and_not_made() {
    let err = refusal(&[("a.py", A), ("b.py", B)], nothing(), as_it_is);
    assert!(err.contains("make it first"), "{err}");
}

#[test]
fn a_new_problem_refuses_the_move() {
    let err = refusal(
        &[("a.py", A), ("b.py", B), ("c.py", "")],
        nothing(),
        |ask, said| {
            let target = ask.path.ends_with("c.py") && ask.what == ServerWhat::Problems;
            if target && ask.texts.contains_key(&ask.path) {
                said.places.push(place(&ask.root, "c.py", 0, 0, "broken"));
            }
        },
    );
    assert!(err.contains("a new problem: broken"), "{err}");
}

#[test]
fn a_use_that_would_reach_another_definition_refuses_the_move() {
    let err = refusal(
        &[("a.py", A), ("b.py", B), ("c.py", "")],
        nothing(),
        |ask, said| {
            let moved = ask.texts.contains_key(&ask.root.join("c.py"));
            if moved && ask.path.ends_with("b.py") && ask.what == ServerWhat::Definition {
                said.places = vec![place(&ask.root, "a.py", 0, 0, "")];
            }
        },
    );
    assert!(err.contains("would not reach the definition"), "{err}");
}

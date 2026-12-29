//! How short the answers of the `code` tool are: about twenty calls of the kinds that agents make, over real files of
//! this repository, each answered in the old form and in the new one, in characters. The old form of a row is written
//! here as the tool wrote it: every row ends with its handle, an outline lists each field with its whole doc line, every
//! answer ends with its view line, and a read sends every line.
//!
//! test-pattern: pure (A): the files are parsed with the tests' grammars and the answers rendered; no hub.

use std::collections::BTreeMap;

use runstav::methods::search as w;
use serde_json::json;

const FILES: [(&str, &str); 4] = [
    (
        "app/src/frame.rs",
        include_str!("../../../../app/src/frame.rs"),
    ),
    (
        "crates/ui/skjal/src/document.rs",
        include_str!("../../../ui/skjal/src/document.rs"),
    ),
    (
        "crates/hub/skald/src/registry.rs",
        include_str!("../../skald/src/registry.rs"),
    ),
    (
        "crates/hub/kvedja/src/mcp.rs",
        include_str!("../../kvedja/src/mcp.rs"),
    ),
];

/// The view line of a linked worktree with files changed, as an answer ends with it.
const VIEW_LINE: &str = "worktree 5214cb50c4fcb8ff4f419eee1e60ce35 at 2e2c019: 17 files differ from the base at \
                         fb9b90d (main checkout, with uncommitted files); exact";
const VECTORS_LINE: &str = "vectors: current (jina-embeddings-v2-base-code)";

/// The handle of a row as it was written: the range's hash, the window of its place in both halves, the checkout.
fn old_handle(path: &str, symbol: Option<&str>, start: u32, end: u32) -> String {
    let name = symbol.map_or_else(String::new, |s| format!("#{s}"));
    format!("H:{path}{name}:{start}-{end}@519b5779c7a0.3.7bb4f1cc7bb4f1cc~9d902ca33be1")
}

fn view() -> w::QueryView {
    serde_json::from_value(json!({"differing_files": 0, "state": "base"})).expect("a view")
}

fn fresh() -> w::Fresh {
    w::Fresh {
        files_pending: 0,
        view: view(),
        overlay_files: 0,
    }
}

/// The sum of the old and the new characters of each kind of call.
#[derive(Default)]
struct Table(BTreeMap<&'static str, (usize, usize, usize)>);

impl Table {
    fn add(&mut self, kind: &'static str, old: &str, new: &str) {
        let row = self.0.entry(kind).or_default();
        row.0 += 1;
        row.1 += old.chars().count();
        row.2 += new.chars().count();
    }

    /// The percent that the answers of KIND are shorter.
    fn saved(&self, kind: &str) -> usize {
        let (_, old, new) = self.0[kind];
        100usize.saturating_sub(new * 100 / old.max(1))
    }

    fn text(&self) -> String {
        let mut out = String::from("kind  calls  old chars  new chars  shorter\n");
        for (kind, (calls, old, new)) in &self.0 {
            out.push_str(&format!(
                "{kind}  {calls}  {old}  {new}  {}%\n",
                self.saved(kind)
            ));
        }
        out
    }
}

fn old_outline(path: &str, entries: &[w::OutlineEntry]) -> String {
    let mut out = format!("{path} (rust)\n");
    for e in entries {
        out.push_str(&format!(
            "{}{}-{}  {}  {}{}  {}\n",
            "  ".repeat(e.depth as usize),
            e.line_start,
            e.line_end,
            e.kind,
            if e.sig.is_empty() { &e.name } else { &e.sig },
            e.doc1
                .as_ref()
                .map_or(String::new(), |d| format!("  — {d}")),
            old_handle(path, Some(&e.name), e.line_start, e.line_end),
        ));
    }
    out + "\n" + VIEW_LINE + "\n"
}

/// The lines START to END of TEXT, read with FOLD or in full.
fn read(
    path: &str,
    text: &str,
    start: u32,
    end: u32,
    fold: Option<&[hefill::fold::Def]>,
) -> String {
    let target = hefill::read::Target {
        path: path.to_owned(),
        symbol: None,
        start,
        end,
    };
    let main = hefill::handle::Checkout::main();
    let asked = hefill::read::Asked {
        fresh: true,
        whole: true,
        at: Some(&main),
        fold,
    };
    hefill::read::read(&[], &target, text, asked, None, 1, 40)
        .unwrap_or_else(|e| panic!("{e:?}"))
        .text
}

fn words(table: &mut Table, path: &str, text: &str, word: &str, wanted: kvedja::mcp::Wanted) {
    let hits: Vec<serde_json::Value> = text
        .lines()
        .enumerate()
        .filter(|(_, l)| l.contains(word))
        .map(|(i, l)| json!({"path": path, "line": i + 1, "start": 0, "end": 0, "text": l}))
        .collect();
    let answer: w::QueryAnswer = serde_json::from_value(json!({
        "hits": [], "exact": hits,
        "lag": {"chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": "x"},
        "lag_line": VECTORS_LINE, "view": {"differing_files": 0, "state": "base"}, "epoch": 1, "complete": true
    }))
    .expect("an answer");
    let mut old = String::new();
    for e in &answer.exact {
        old.push_str(&format!(
            "{}:{}@7692c3.3.7bb4f1cc7bb4f1cc~9d902ca33be1: {}\n",
            e.path, e.line, e.text
        ));
    }
    old.push_str(&format!("\n{VIEW_LINE}\n"));
    let new = kvedja::mcp::render_words(&[(word.to_owned(), answer)], wanted, |e| {
        format!("{}:{}", e.path, e.line)
    });
    table.add("search", &old, &new);
}

#[test]
fn the_short_answers_of_the_code_tool() {
    let entries: Vec<Vec<w::OutlineEntry>> = saman::Executor::new(1).unwrap().block_on(async {
        crate::clock::blocking(|b| {
            let set = crate::parse_worker::test_set(b);
            FILES
                .iter()
                .map(|(path, text)| {
                    let (_, entries) = hrafn::symbols::outline_text(b, &set, path, text)
                        .unwrap_or_else(|| panic!("{path}: no outline"));
                    entries
                        .into_iter()
                        .map(|e| w::OutlineEntry {
                            name: e.name,
                            kind: e.kind,
                            line_start: e.line_start,
                            line_end: e.line_end,
                            sig: e.sig,
                            doc1: e.doc1,
                            depth: e.depth,
                        })
                        .collect()
                })
                .collect()
        })
        .await
        .expect("the parse")
    });
    let mut table = Table::default();
    for ((path, text), entries) in FILES.iter().zip(&entries) {
        let answer = w::OutlineAnswer {
            path: (*path).to_owned(),
            lang: "rust".to_owned(),
            entries: entries.clone(),
            fresh: fresh(),
            notice: None,
            source: None,
        };
        let new = kvedja::mcp::render_outline(&answer);
        assert!(!new.contains(&format!("H:{path}")), "{new}");
        table.add("outline", &old_outline(path, entries), &new);

        // a read of the whole file, and of a large part of it
        let defs: Vec<hefill::fold::Def> = entries
            .iter()
            .map(|e| hefill::fold::Def {
                kind: e.kind.clone(),
                start: e.line_start,
                end: e.line_end,
            })
            .collect();
        let total = text.lines().count() as u32;
        for (start, end) in [(1, total), (total / 4, total * 3 / 4)] {
            let old = read(path, text, start, end, None);
            if old.len() <= hefill::fold::FOLD_BYTES {
                continue;
            }
            table.add(
                "large read",
                &old,
                &read(path, text, start, end, Some(&defs)),
            );
        }

        // the definitions of three names
        let named: Vec<&w::OutlineEntry> = entries
            .iter()
            .filter(|e| e.kind == "function" || e.kind == "method")
            .take(3)
            .collect();
        let symbols: Vec<serde_json::Value> = named
            .iter()
            .map(|e| {
                json!({"path": path, "name": e.name, "kind": e.kind, "line_start": e.line_start,
                       "line_end": e.line_end, "sig": e.sig, "doc1": e.doc1, "class": "code"})
            })
            .collect();
        let symbols: w::SymbolsAnswer = serde_json::from_value(json!({
            "matched": "exact", "symbols": symbols,
            "fresh": {"files_pending": 0, "view": {"differing_files": 0, "state": "base"}}
        }))
        .expect("an answer");
        let new = kvedja::mcp::render_symbols(&symbols);
        let old: String = named
            .iter()
            .map(|e| {
                format!(
                    "{path}:{}-{}  {}  {}{}  {}\n    {}\n",
                    e.line_start,
                    e.line_end,
                    e.kind,
                    e.name,
                    e.doc1
                        .as_ref()
                        .map_or(String::new(), |d| format!("  — {d}")),
                    old_handle(path, Some(&e.name), e.line_start, e.line_end),
                    e.sig
                )
            })
            .collect::<String>()
            + "\n"
            + VIEW_LINE
            + "\n";
        table.add("symbols", &old, &new);

        // the uses of a name: the lines of this file that hold it
        let name = &named[0].name;
        let lines: Vec<u32> = text
            .lines()
            .enumerate()
            .filter(|(_, l)| l.contains(name.as_str()))
            .map(|(i, _)| i as u32 + 1)
            .collect();
        let usages: Vec<serde_json::Value> = lines
            .iter()
            .map(|l| json!({"path": path, "line": l, "lines": [l], "n": 1, "rank": 1.0}))
            .collect();
        let usages: w::UsagesAnswer = serde_json::from_value(json!({
            "defined": [], "usages": usages,
            "fresh": {"files_pending": 0, "view": {"differing_files": 0, "state": "base"}}
        }))
        .expect("an answer");
        let new = kvedja::mcp::render_usages(name, &usages);
        // the old answer is the new one with a handle on each row and the view line
        let handles: String = lines
            .iter()
            .map(|l| format!("  {}", old_handle(path, None, *l, *l)))
            .collect();
        table.add("usages", &format!("{new}{handles}\n{VIEW_LINE}\n"), &new);

        words(&mut table, path, text, "fn ", kvedja::mcp::Wanted::Lines);
        words(&mut table, path, text, "self", kvedja::mcp::Wanted::Count);
    }
    let said = table.text();
    annall::cli_out(&said).expect("stdout");
    assert!(table.saved("search") >= 60, "{said}");
    assert!(table.saved("outline") >= 60, "{said}");
    assert!(table.saved("large read") >= 60, "{said}");
}

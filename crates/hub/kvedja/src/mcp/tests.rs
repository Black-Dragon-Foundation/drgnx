//! The MCP search tools' arguments and answers (Task 36, Wave B), against a backend that records the questions it is
//! asked: what each tool sends the hub, what it refuses, and the text it makes of the answer. The real hub is in
//! `tests/search_tools.rs` and `tests/search_query.rs`.
//!
//! test-pattern: pure (D); the backend is a recording stub, no hub and no worktree.

use super::*;
use std::sync::Mutex;

/// A backend that answers each method with a fixed value and keeps what it was asked.
struct Rec {
    answers: Vec<(&'static str, Value)>,
    seen: Mutex<Vec<(String, Value)>>,
    queries: Mutex<Vec<w::QueryParams>>,
    /// The ranges the tools asked hashes of.
    asked: Mutex<Vec<(String, u32, u32)>>,
}

impl Rec {
    fn new(answers: Vec<(&'static str, Value)>) -> Arc<Rec> {
        Arc::new(Rec {
            answers,
            seen: Mutex::new(Vec::new()),
            queries: Mutex::new(Vec::new()),
            asked: Mutex::new(Vec::new()),
        })
    }
}

impl Backend for Rec {
    /// The hash of a range is its two lines' numbers in hex: `2-4` is `0000000007d4`.
    fn hashes<'a>(
        &'a self,
        _root: &'a Path,
        _session: Option<&'a str>,
        ranges: Vec<(String, u32, u32)>,
    ) -> BoxFuture<'a, Hashes> {
        Box::pin(async move {
            saman::lock(&self.asked).extend(ranges.iter().cloned());
            ranges
                .into_iter()
                .map(|(p, s, e)| {
                    let h = format!("{:012x}", u64::from(s) * 1000 + u64::from(e));
                    ((p, s, e), h)
                })
                .collect()
        })
    }

    fn query<'a>(
        &'a self,
        p: w::QueryParams,
    ) -> BoxFuture<'a, Result<w::QueryAnswer, mimir::Fail>> {
        Box::pin(async move {
            saman::lock(&self.queries).push(p);
            Err(mimir::Fail::refused("recorded"))
        })
    }

    fn call<'a>(
        &'a self,
        method: &'static str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, mimir::Fail>> {
        Box::pin(async move {
            saman::lock(&self.seen).push((method.to_string(), params));
            self.answers
                .iter()
                .find(|(m, _)| *m == method)
                .map(|(_, v)| v.clone())
                .ok_or_else(|| mimir::Fail::refused("no answer"))
        })
    }
}

/// Tool NAME run with ARGS over B (pinned to `/p`).
fn run(b: &Arc<Rec>, name: &str, args: Value) -> ToolResult {
    let ctx = SearchCtx {
        root: PathBuf::from("/p"),
        home: None,
        backend: b.clone(),
        handles: None,
        session: None,
    };
    let all = tools();
    let tool = all
        .iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("no tool {name}"));
    saman::Executor::new(1)
        .unwrap()
        .block_on(tool.call(&ctx, args))
}

/// The one call B saw.
fn only(b: &Arc<Rec>) -> (String, Value) {
    let seen = saman::lock(&b.seen);
    assert_eq!(seen.len(), 1, "{seen:?}");
    seen[0].clone()
}

fn text(r: ToolResult) -> String {
    match r {
        ToolResult::Ok { text, .. } => text,
        ToolResult::Err(e) => panic!("a tool error: {e}"),
        _ => panic!("not a plain text answer"),
    }
}

fn checks(name: &str, args: Value) -> Result<(), ArgsError> {
    tools()
        .iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
        .check(&args)
}

#[test]
fn the_tools_are_the_fourteen() {
    let all = tools();
    let mut names: Vec<&str> = all.iter().map(|t| t.name()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "commit",
            "commits",
            "files",
            "find_usages",
            "index_list",
            "index_status",
            "outline",
            "repo_map",
            "scope_bases",
            "search",
            "searches",
            "symbol_at",
            "symbols",
            "why",
        ]
    );
}

#[test]
fn the_read_methods_are_listed_and_the_writes_are_not() {
    for m in [
        "search/why",
        "search/symbol-at",
        "search/scope-bases",
        "search/recent",
        "search/saved/list",
    ] {
        assert!(mcp_may_call(m), "{m}");
    }
    for m in [
        "search/saved/put",
        "search/saved/delete",
        "search/saved/share",
        "search/index",
    ] {
        assert!(!mcp_may_call(m), "{m}");
    }
}

#[test]
fn search_sends_the_base_the_globs_and_the_git_scope() {
    let b = Rec::new(vec![]);
    let r = run(
        &b,
        "search",
        json!({"query": "needle", "mode": "text", "base": true,
               "include": ["src/", "*.toml"], "exclude": ["src/gen/"],
               "git_scope": "branch", "git_base": "main"}),
    );
    assert!(
        matches!(r, ToolResult::Err(ref e) if e.message == "recorded"),
        "the backend answered"
    );
    let q = saman::lock(&b.queries);
    assert_eq!(q.len(), 1);
    assert_eq!(q[0].base, Some(true));
    assert_eq!(
        q[0].include.as_deref(),
        Some(&["src/".to_string(), "*.toml".to_string()][..])
    );
    assert_eq!(q[0].exclude.as_deref(), Some(&["src/gen/".to_string()][..]));
    assert_eq!(q[0].git_scope, Some(w::GitScopeKind::Branch));
    assert_eq!(q[0].git_base.as_deref(), Some("main"));
}

#[test]
fn search_refuses_bad_filters() {
    let many = vec![json!("a"); 21];
    for bad in [
        json!({"query": "x", "git_scope": "project"}),
        json!({"query": "x", "git_base": "main"}),
        json!({"query": "x", "include": [""]}),
        json!({"query": "x", "include": many}),
        json!({"query": "x", "exclude": ["/etc/*"]}),
        json!({"query": "x", "exclude": ["../x"]}),
    ] {
        assert!(checks("search", bad.clone()).is_err(), "{bad}");
    }
    assert!(
        checks(
            "search",
            json!({"query": "x", "git_scope": "changed", "include": ["src/"]})
        )
        .is_ok()
    );
}

#[test]
fn find_usages_sends_the_base_and_the_globs() {
    let b = Rec::new(vec![]);
    drop(run(
        &b,
        "find_usages",
        json!({"name": "make_widget", "base": true, "include": ["tests/"], "exclude": ["*.md"]}),
    ));
    let (method, params) = only(&b);
    assert_eq!(method, "search/usages");
    assert_eq!(params["base"], json!(true), "{params}");
    assert_eq!(params["include"], json!(["tests/"]), "{params}");
    assert_eq!(params["exclude"], json!(["*.md"]), "{params}");
}

#[test]
fn symbols_outline_and_map_send_the_base() {
    for (tool, method, args) in [
        (
            "symbols",
            "search/symbols",
            json!({"name": "x", "base": true}),
        ),
        (
            "outline",
            "search/outline",
            json!({"path": "a.rs", "base": true}),
        ),
        ("repo_map", "search/map", json!({"base": true})),
    ] {
        let b = Rec::new(vec![]);
        drop(run(&b, tool, args));
        let (m, params) = only(&b);
        assert_eq!(m, method);
        assert_eq!(params["base"], json!(true), "{tool}: {params}");
    }
}

#[test]
fn commits_sends_the_ref_and_the_exact_history() {
    let b = Rec::new(vec![]);
    drop(run(
        &b,
        "commits",
        json!({"symbol": "make_widget", "path": "src/widget.rs", "ref": "topic", "exact": true}),
    ));
    let (method, params) = only(&b);
    assert_eq!(method, "search/commits");
    assert_eq!(params["ref"], json!("topic"), "{params}");
    assert_eq!(params["exact"], json!(true), "{params}");
    assert!(checks("commits", json!({"ref": ""})).is_err());
    assert!(
        checks("commits", json!({"ref": "-x"})).is_err(),
        "no option as a ref"
    );
}

#[test]
fn why_asks_for_one_path_and_says_the_rule() {
    let b = Rec::new(vec![(
        "search/why",
        json!({"verdict": "ignored", "layer": "repo", "list": "ignore", "rule": "src/user.rs"}),
    )]);
    let t = text(run(&b, "why", json!({"path": "src/user.rs"})));
    let (method, params) = only(&b);
    assert_eq!(method, "search/why");
    assert_eq!(params, json!({"root": "/p", "path": "src/user.rs"}));
    assert_eq!(
        t,
        "src/user.rs: ignored by the repo's ignore list: src/user.rs\n"
    );
    for bad in [
        json!({"path": "/etc/passwd"}),
        json!({"path": "../x"}),
        json!({}),
    ] {
        assert!(checks("why", bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn symbol_at_names_the_definition_around_a_line() {
    let b = Rec::new(vec![("search/symbol-at", json!({"name": "make_widget"}))]);
    let t = text(run(
        &b,
        "symbol_at",
        json!({"file": "src/widget.rs", "line": 3}),
    ));
    let (method, params) = only(&b);
    assert_eq!(method, "search/symbol-at");
    assert_eq!(
        params,
        json!({"root": "/p", "file": "src/widget.rs", "line": 3})
    );
    assert_eq!(t, "src/widget.rs:3: make_widget\n");
    let b = Rec::new(vec![("search/symbol-at", json!({}))]);
    let t = text(run(
        &b,
        "symbol_at",
        json!({"file": "src/widget.rs", "line": 99}),
    ));
    assert_eq!(t, "src/widget.rs:99: no definition\n");
    assert!(
        checks("symbol_at", json!({"file": "a.rs", "line": 0})).is_err(),
        "lines count from 1"
    );
    assert!(checks("symbol_at", json!({"file": "/a.rs", "line": 1})).is_err());
}

#[test]
fn scope_bases_lists_the_branch_menu() {
    let b = Rec::new(vec![(
        "search/scope-bases",
        json!({"current": "topic", "upstream": "origin/topic", "default": "origin/topic",
               "recent": ["main", "topic"], "detached": false}),
    )]);
    let t = text(run(&b, "scope_bases", json!({})));
    let (method, params) = only(&b);
    assert_eq!(method, "search/scope-bases");
    assert_eq!(params, json!({"root": "/p"}));
    assert_eq!(
        t,
        "branch: topic\nupstream: origin/topic\ndefault base: origin/topic\nrecent: main, topic\n"
    );
    assert!(checks("scope_bases", json!({"x": 1})).is_err());
}

#[test]
fn searches_reads_the_recent_and_the_saved() {
    let spec = json!({"query": {"mode": "text", "text": "needle"},
                      "scope": {"kind": "changed"}, "include": ["src/"]});
    let b = Rec::new(vec![("search/recent", json!({"recent": [spec.clone()]}))]);
    let t = text(run(&b, "searches", json!({})));
    let (method, params) = only(&b);
    assert_eq!(method, "search/recent");
    assert_eq!(params, json!({"root": "/p"}));
    assert_eq!(t, "text: needle  [changed; include src/]\n");
    let b = Rec::new(vec![(
        "search/saved/list",
        json!({"saved": [{"name": "todo", "search": spec, "pinned": true, "project": false, "shared": false}],
               "problems": ["searches.toml: line 3 is not a search"]}),
    )]);
    let t = text(run(&b, "searches", json!({"kind": "saved"})));
    assert_eq!(only(&b).0, "search/saved/list");
    assert_eq!(
        t,
        "todo (pinned): text: needle  [changed; include src/]\nrefused: searches.toml: line 3 is not a search\n"
    );
    assert!(checks("searches", json!({"kind": "all"})).is_err());
}

/// [Doc A §5] `files` asks `search/files` with the pinned root and the typed name, and no `view` (the answer mode):
/// the hub's rows come back as paths, one a line, in its rank order.
#[test]
fn the_files_tool_ranks_names_without_a_view() {
    let b = Rec::new(vec![(
        "search/files",
        json!({"files": ["src/main.rs", "main.c", "x/domain.rs"]}),
    )]);
    let t = text(run(&b, "files", json!({"query": "main"})));
    let (method, params) = only(&b);
    assert_eq!(method, "search/files");
    assert_eq!(params["root"], json!("/p"), "{params}");
    assert_eq!(params["query"], json!("main"), "{params}");
    assert!(params.get("view").is_none(), "no view: {params}");
    assert_eq!(t, "src/main.rs\nmain.c\nx/domain.rs\n");
    let b = Rec::new(vec![("search/files", json!({"files": []}))]);
    assert_eq!(
        text(run(&b, "files", json!({"query": "zzz"}))),
        "no file name matches\n"
    );
    assert!(checks("files", json!({"query": ""})).is_err());
    assert!(checks("files", json!({"query": "x", "view": "explorer"})).is_err());
}

/// [Doc A §5, R1] `search/files` is a method an MCP tool may call, and the only one Doc A adds.
#[test]
fn search_files_is_an_mcp_method() {
    assert!(mcp_may_call("search/files"));
    // 15 search methods, and `search/read` of the `code` tool
    assert_eq!(MCP_METHODS.len(), 16, "{MCP_METHODS:?}");
}

/// [Doc A §5] `files` answers for the pinned root or a worktree that `git worktree list` names for it: any other path
/// is refused before the hub is asked, and a path with `..` is refused by the check.
#[test]
fn files_keeps_to_the_pinned_root_and_its_worktrees() {
    let b = Rec::new(vec![("search/files", json!({"files": []}))]);
    let r = run(&b, "files", json!({"query": "x", "worktree": "/elsewhere"}));
    assert!(matches!(r, ToolResult::Err(_)), "another folder is refused");
    assert!(saman::lock(&b.seen).is_empty(), "the hub was not asked");
    assert!(checks("files", json!({"query": "x", "worktree": "/p/../q"})).is_err());
    assert!(checks("files", json!({"query": "x", "worktree": "a/rel"})).is_err());
}

/// [Doc A §7] Every op of the `code` tool is named in the guide's search page, and each answers with a search tool.
#[test]
fn the_code_ops_are_the_guides_search_list() {
    let guide = include_str!("../../../../../docs/guide/search.md");
    let all = code_tools();
    assert_eq!(all.len(), 16);
    assert_eq!(super::CODE_OPS.len(), all.len());
    for (op, tool) in super::CODE_OPS {
        assert!(
            guide.contains(&format!("`{op}`")),
            "docs/guide/search.md does not name the op {op}"
        );
        assert!(
            all.iter().any(|t| t.name() == tool),
            "the op {op} names no search tool: {tool}"
        );
    }
}

/// Tool NAME of the `code` tool run with ARGS over B, for the agent SESSION, with or without handles.
fn run_code(
    b: &Arc<Rec>,
    name: &str,
    args: Value,
    handles: bool,
    session: Option<&str>,
) -> ToolResult {
    let ctx = SearchCtx {
        root: PathBuf::from("/p"),
        home: None,
        backend: b.clone(),
        handles: handles.then(hefill::handle::Checkout::main),
        session: session.map(str::to_owned),
    };
    let all = code_tools();
    let tool = all
        .iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("no tool {name}"));
    saman::Executor::new(1)
        .unwrap()
        .block_on(tool.call(&ctx, args))
}

fn checks_code(name: &str, args: Value) -> Result<(), ArgsError> {
    code_tools()
        .iter()
        .find(|t| t.name() == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
        .check(&args)
}

fn view() -> Value {
    json!({"differing_files": 0, "state": "base"})
}

#[test]
fn read_sends_the_session_and_what_it_names_to_the_hub() {
    let b = Rec::new(vec![("search/read", json!({"text": "3: fn alpha() {\n"}))]);
    let r = run_code(
        &b,
        "read",
        json!({"path": "src/a.rs", "lines": "3-9", "fresh": true}),
        true,
        Some("ext:codex:42-ab"),
    );
    assert_eq!(text(r), "3: fn alpha() {\n");
    let (method, params) = only(&b);
    assert_eq!(method, "search/read");
    assert_eq!(params["root"], json!("/p"), "{params}");
    assert_eq!(params["session"], json!("ext:codex:42-ab"), "{params}");
    assert_eq!(params["path"], json!("src/a.rs"), "{params}");
    assert_eq!(params["lines"], json!("3-9"), "{params}");
    assert_eq!(params["fresh"], json!(true), "{params}");
    // with no agent, no session is sent
    let b = Rec::new(vec![("search/read", json!({"text": "x"}))]);
    drop(run_code(
        &b,
        "read",
        json!({"handle": "H:a:1-2@0123456789ab"}),
        true,
        None,
    ));
    let (_, params) = only(&b);
    assert!(params.get("session").is_none(), "{params}");
    assert_eq!(params["handle"], json!("H:a:1-2@0123456789ab"), "{params}");
}

#[test]
fn read_names_one_target_and_refuses_the_rest() {
    for args in [
        json!({"path": "a.rs"}),
        json!({"path": "a.rs", "lines": "1-5"}),
        json!({"symbol": "alpha"}),
        json!({"symbol": "alpha", "path": "a.rs"}),
        json!({"handle": "H:a.rs:1-2@0123456789ab"}),
        json!({"path": "a.rs", "fresh": false, "worktree": "/p"}),
    ] {
        assert!(checks_code("read", args.clone()).is_ok(), "{args}");
    }
    for args in [
        json!({}),
        json!({"lines": "1-5"}),
        json!({"path": "a.rs", "symbol": "alpha", "lines": "1-5"}),
        json!({"handle": "H:a.rs:1-2@0123456789ab", "path": "a.rs"}),
        json!({"handle": "not a handle"}),
        json!({"path": "a.rs", "lines": "9-3"}),
        json!({"path": "a.rs", "lines": "0-3"}),
        json!({"path": "a.rs", "lines": "a-b"}),
        json!({"path": "a.rs", "lines": "7"}),
        json!({"path": "/etc/passwd"}),
        json!({"path": "../x"}),
        json!({"path": "a.rs", "extra": 1}),
    ] {
        assert!(checks_code("read", args.clone()).is_err(), "{args}");
    }
}

/// `path:A-B` is the path and its lines, `paths` reads several under their own names, and `text` is every exact hit of
/// a word.
#[test]
fn the_short_forms_of_a_call_ask_the_same_as_the_long_ones() {
    let b = Rec::new(vec![("search/read", json!({"text": "x\n"}))]);
    drop(run_code(
        &b,
        "read",
        json!({"path": "src/a.rs:3-9"}),
        true,
        None,
    ));
    let (_, params) = only(&b);
    assert_eq!(params["path"], json!("src/a.rs"), "{params}");
    assert_eq!(params["lines"], json!("3-9"), "{params}");
    let b = Rec::new(vec![("search/read", json!({"text": "x\n"}))]);
    let both = run_code(
        &b,
        "read",
        json!({"paths": ["a.rs:1-2", "b.rs"]}),
        true,
        None,
    );
    assert_eq!(text(both), "== a.rs:1-2\nx\n== b.rs\nx");
    for args in [
        json!({"paths": []}),
        json!({"paths": ["../x"]}),
        json!({"paths": ["a.rs:9-3"]}),
        json!({"paths": ["a.rs"], "path": "b.rs"}),
        json!({"path": "a.rs:9-3"}),
    ] {
        assert!(checks_code("read", args.clone()).is_err(), "{args}");
    }
    assert!(checks("search", json!({"text": "word"})).is_ok());
    assert!(checks("search", json!({"text": "word", "query": "word"})).is_err());
    assert!(checks("search", json!({"text": "word", "mode": "regex"})).is_err());
}

#[test]
fn a_symbol_hit_ends_with_a_handle_that_read_accepts() {
    let answer = json!({
        "matched": "exact",
        "symbols": [{"path": "src/widget.rs", "name": "make_widget", "kind": "function", "line_start": 2,
                     "line_end": 4, "sig": "pub fn make_widget() -> Widget", "doc1": "Makes a widget.", "class": "code"}],
        "fresh": {"files_pending": 0, "view": view()}
    });
    let b = Rec::new(vec![("search/symbols", answer)]);
    let t = text(run_code(
        &b,
        "symbols",
        json!({"name": "make_widget", "handles": true}),
        true,
        None,
    ));
    let first = t.lines().next().unwrap();
    assert_eq!(
        first,
        "src/widget.rs:2-4 pub fn make_widget() -> Widget  H:src/widget.rs#make_widget:2-4@0000000007d4"
    );
    // the handle is the text form that `read` takes back
    let token = first.rsplit(' ').next().unwrap();
    let h = hefill::handle::Handle::parse(token).expect("a handle");
    assert_eq!(
        (h.path.as_str(), h.symbol.as_deref(), h.start, h.end),
        ("src/widget.rs", Some("make_widget"), 2, 4)
    );
    assert_eq!(
        saman::lock(&b.asked).clone(),
        [("src/widget.rs".to_owned(), 2, 4)]
    );
    // a tool that is not asked for handles asks for no hash and prints none
    let b = Rec::new(vec![(
        "search/symbols",
        json!({
            "matched": "exact",
            "symbols": [{"path": "src/widget.rs", "name": "make_widget", "kind": "function", "line_start": 2,
                         "line_end": 4, "sig": "", "class": "code"}],
            "fresh": {"files_pending": 0, "view": view()}
        }),
    )]);
    let t = text(run_code(
        &b,
        "symbols",
        json!({"name": "make_widget"}),
        false,
        None,
    ));
    assert!(!t.contains("H:"), "{t}");
    assert!(saman::lock(&b.asked).is_empty());
}

#[test]
fn an_outline_entry_a_usage_and_a_ranked_hit_end_with_their_handles() {
    let outline = json!({
        "path": "src/widget.rs", "lang": "rust",
        "entries": [{"name": "make_widget", "kind": "function", "line_start": 2, "line_end": 4,
                     "sig": "pub fn make_widget() -> Widget", "depth": 0}],
        "fresh": {"files_pending": 0, "view": view()}
    });
    let b = Rec::new(vec![("search/outline", outline)]);
    let t = text(run_code(
        &b,
        "outline",
        json!({"path": "src/widget.rs", "handles": true}),
        true,
        None,
    ));
    assert!(
        t.contains(
            "\n2-4 pub fn make_widget() -> Widget  H:src/widget.rs#make_widget:2-4@0000000007d4\n"
        ),
        "{t}"
    );
    let usages = json!({
        "defined": [],
        "usages": [{"path": "src/user.rs", "line": 2, "lines": [2], "n": 1, "enclosing": "use_widget", "rank": 1.0}],
        "fresh": {"files_pending": 0, "view": view()}
    });
    let b = Rec::new(vec![("search/usages", usages)]);
    let t = text(run_code(
        &b,
        "find_usages",
        json!({"name": "make_widget", "handles": true}),
        true,
        None,
    ));
    assert!(
        t.contains(
            "\nsrc/user.rs:2  in use_widget  ×1  [lines 2]  H:src/user.rs:2-2@0000000007d2\n"
        ),
        "{t}"
    );
    // a ranked hit of `search`
    let answer: w::QueryAnswer = serde_json::from_value(json!({
        "hits": [{"path": "src/widget.rs", "line_start": 2, "line_end": 4, "symbol": "make_widget", "score": 1.0,
                  "preview": "pub fn make_widget() -> Widget", "routes": ["symbol"], "reanchored": false}],
        "lag": {"chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": "x"},
        "lag_line": "vectors: none", "view": view(), "epoch": 1, "complete": true
    }))
    .unwrap();
    let mut hashes = Hashes::new();
    hashes.insert(
        ("src/widget.rs".to_owned(), 2, 4),
        "0123456789ab".to_owned(),
    );
    let main = hefill::handle::Checkout::main();
    let t = render_at(&answer, Some((&main, &hashes)));
    assert!(
        t.starts_with(
            "src/widget.rs:2-4  make_widget  [symbol]  H:src/widget.rs#make_widget:2-4@0123456789ab\n"
        ),
        "{t}"
    );
    // with no hash for a range, the line is as it was
    assert_eq!(
        render_at(&answer, Some((&main, &Hashes::new()))),
        render_at(&answer, None)
    );
    // in an answer for a linked worktree each handle and each place ends in the checkout's tag
    let linked = hefill::handle::Checkout::linked("4cae7738a7c2".to_owned());
    let t = render_at(&answer, Some((&linked, &hashes)));
    assert!(
        t.contains("  H:src/widget.rs#make_widget:2-4@0123456789ab~4cae7738a7c2\n"),
        "{t}"
    );
}

/// A ranked hit whose lines are those of the asking session's overlay says so, so that an agent does not take them for
/// the disk's.
#[test]
fn a_ranked_hit_of_an_overlay_text_says_so() {
    let answer: w::QueryAnswer = serde_json::from_value(json!({
        "hits": [{"path": "src/a.rs", "line_start": 1, "line_end": 1, "score": 1.0, "preview": "fn zulu() {}",
                  "routes": ["vector"], "reanchored": false, "source": "overlay"}],
        "lag": {"chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": "x"},
        "lag_line": "vectors: current", "view": view(), "epoch": 1, "complete": true
    }))
    .unwrap();
    let t = render(&answer);
    assert!(t.starts_with("src/a.rs:1-1  [vector]  [overlay]\n"), "{t}");
}

/// An exact line of a `search` answer for an agent carries the hash of the line, so that `change replace` can tell a
/// line that moved. A client with no handles (a person) gets the line as it was.
#[test]
fn an_exact_line_of_an_agents_search_carries_the_hash_of_the_line() {
    let answer: w::QueryAnswer = serde_json::from_value(json!({
        "hits": [],
        "exact": [
            {"path": "a.rs", "line": 1, "start": 0, "end": 3, "text": "one"},
            {"path": "b.rs", "line": 2, "start": 0, "end": 3, "text": "two", "source": "overlay"}
        ],
        "lag": {"chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": "x"},
        "lag_line": "vectors: none", "view": view(), "epoch": 1, "complete": true
    }))
    .unwrap();
    let t = render_marked(
        &answer,
        None,
        Some(&hefill::handle::Checkout::main()),
        false,
        None,
    );
    assert!(
        t.starts_with("a.rs:1@7692c3: one\nb.rs:2@3fc4cc: two  [overlay]\n"),
        "{t}"
    );
    let t = render(&answer);
    assert!(t.starts_with("a.rs:1: one\n"), "{t}");
}

/// A line of an answer whose text is not the disk's says which text it is: the agent's own overlay, or text that the
/// user's editor holds and has not saved.
#[test]
fn an_answer_marks_the_lines_of_a_text_that_is_not_the_disk() {
    let query: w::QueryAnswer = serde_json::from_value(json!({
        "hits": [],
        "exact": [
            {"path": "a.rs", "line": 1, "start": 0, "end": 4, "text": "one", "source": "overlay"},
            {"path": "b.rs", "line": 2, "start": 0, "end": 4, "text": "two", "source": "unsaved"},
            {"path": "c.rs", "line": 3, "start": 0, "end": 4, "text": "three"}
        ],
        "lag": {"chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": "x"},
        "lag_line": "vectors: none", "view": view(), "epoch": 1, "complete": true
    }))
    .unwrap();
    let t = render_at(&query, None);
    assert!(
        t.starts_with("a.rs\n1:one  [overlay]\nb.rs\n2:two  [not saved]\nc.rs\n3:three\n"),
        "{t}"
    );
    let symbols: w::SymbolsAnswer = serde_json::from_value(json!({
        "matched": "exact",
        "symbols": [{"path": "a.rs", "name": "f", "kind": "function", "line_start": 1, "line_end": 2, "sig": "fn f()",
                     "class": "code", "source": "overlay"}],
        "fresh": {"files_pending": 0, "view": view()}
    }))
    .unwrap();
    let t = render_symbols_at(&symbols, None);
    assert!(t.contains("a.rs:1-2 fn f()  [overlay]\n"), "{t}");
    let outline: w::OutlineAnswer = serde_json::from_value(json!({
        "path": "b.rs", "lang": "rust", "entries": [], "source": "unsaved",
        "fresh": {"files_pending": 0, "view": view()}
    }))
    .unwrap();
    let t = render_outline_at(&outline, None);
    assert!(t.starts_with("b.rs (rust)  [not saved]\n"), "{t}");
    let usages: w::UsagesAnswer = serde_json::from_value(json!({
        "defined": [],
        "usages": [{"path": "a.rs", "line": 2, "lines": [2], "n": 1, "rank": 1.0, "source": "overlay"}],
        "fresh": {"files_pending": 0, "view": view()}
    }))
    .unwrap();
    let t = render_usages_at("f", &usages, None);
    assert!(t.contains("[lines 2]  [overlay]\n"), "{t}");
}

/// The text of a status never lets a coverage that is not known pass for a complete one: it gives the first line of what is
/// wrong and counts the others. A complete coverage has no line.
#[test]
fn the_status_text_says_that_the_coverage_is_not_known() {
    let of = |errors: Value| {
        let status = json!({
            "id": "abc", "files": 1, "chunks": 3, "per_class": [], "coverage_errors": errors,
            "lag": {"model": null, "chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": "x"},
            "models": [], "sources": [],
            "worker": {"device": null, "fallback": null, "spawns": 0, "crashes": 0},
            "tier2": "idle", "state": {"kind": "idle"}, "embedded": 0, "trees": [],
            "watch": {"used": 0, "budget": null, "limit": null, "unwatched": 0}
        });
        render_status(&serde_json::from_value(status).unwrap())
    };
    let unknown = of(json!([
        "it is not known, because the files cannot be listed: git"
    ]));
    assert!(
        unknown.contains("the coverage is not complete: it is not known, because the files cannot be listed: git\n"),
        "{unknown}"
    );
    let three = of(json!([
        "a.rs has no chunk",
        "b.rs has no chunk",
        "c.rs has no chunk"
    ]));
    assert!(
        three.contains("the coverage is not complete: a.rs has no chunk (+2 more)\n"),
        "{three}"
    );
    assert!(!of(json!([])).contains("coverage"));
}

/// The status says how far the history's messages have their vectors, and that they get none when the setting is off.
#[test]
fn the_status_has_the_history_line() {
    let of = |history: Value| {
        let mut status = json!({
            "id": "abc", "files": 1, "chunks": 3, "per_class": [], "coverage_errors": [],
            "lag": {"model": null, "chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": "x"},
            "models": [], "sources": [],
            "worker": {"device": null, "fallback": null, "spawns": 0, "crashes": 0},
            "tier2": "idle", "state": {"kind": "idle"}, "embedded": 0, "trees": [],
            "watch": {"used": 0, "budget": null, "limit": null, "unwatched": 0}
        });
        if !history.is_null() {
            status["history"] = history;
        }
        render_status(&serde_json::from_value(status).unwrap())
    };
    let some = of(json!({"on": true, "done": 5769, "needed": 13964, "refused": 0}));
    assert!(
        some.contains("history: 5769 of 13964 message vectors\n"),
        "{some}"
    );
    let refused = of(json!({"on": true, "done": 5767, "needed": 13964, "refused": 2}));
    assert!(
        refused.contains("history: 5767 of 13964 message vectors, 2 refused\n"),
        "{refused}"
    );
    let off = of(json!({"on": false, "done": 5769, "needed": 13964, "refused": 0}));
    assert!(
        off.contains("history: words only (search.history-vectors is off)\n"),
        "{off}"
    );
    assert!(!of(Value::Null).contains("history"));
}

/// The docs hits of an answer stand under one `docs:` line, each marked and with 2 preview lines, so they add at most
/// 10 lines to an answer that is full of code.
#[test]
fn the_docs_group_is_marked_and_short() {
    let hit = |path: &str, docs: bool| {
        json!({"path": path, "line_start": 1, "line_end": 4, "score": 1.0, "preview": "one\ntwo\nthree\nfour",
               "routes": ["keyword"], "reanchored": false, "docs": docs})
    };
    let of = |hits: Vec<Value>| {
        let a: w::QueryAnswer = serde_json::from_value(json!({
            "hits": hits, "lag": {"chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": "x"},
            "lag_line": "vectors: none", "view": view(), "epoch": 1, "complete": true
        }))
        .unwrap();
        render_at(&a, None)
    };
    let code = vec![hit("src/a.rs", false), hit("src/b.rs", false)];
    let mut both = code.clone();
    both.extend([
        hit("docs/a.md", true),
        hit("docs/b.md", true),
        hit("docs/c.md", true),
    ]);
    let (code, both) = (of(code), of(both));
    assert_eq!(both.matches("\ndocs:\n").count(), 1, "{both}");
    assert_eq!(both.matches("[docs]").count(), 3, "{both}");
    assert!(
        both.contains("docs/a.md:1-4  [keyword]  [docs]\n    one\n    two\ndocs/b.md"),
        "{both}"
    );
    assert_eq!(both.lines().count(), code.lines().count() + 10, "{both}");
}

/// B1. `index_status` and `why` take `worktree` as every question tool does (its shape is checked here; whether the
/// project has that worktree is `view_root`'s question, asked of git).
#[test]
fn status_and_why_take_a_worktree() {
    for (tool, args) in [
        ("index_status", json!({"worktree": "/p-wt"})),
        ("why", json!({"path": "a.rs", "worktree": "/p-wt"})),
    ] {
        assert!(checks(tool, args.clone()).is_ok(), "{tool}: {args}");
    }
    for (tool, args) in [
        ("index_status", json!({"worktree": "p/wt"})),
        ("index_status", json!({"worktree": "/p/../x"})),
        ("index_status", json!({"other": 1})),
        ("why", json!({"path": "a.rs", "worktree": "a/rel"})),
    ] {
        assert!(checks(tool, args.clone()).is_err(), "{tool}: {args}");
    }
    // `index_list` is about every project: it still takes nothing
    assert!(checks("index_list", json!({"worktree": "/p-wt"})).is_err());
    let all = tools();
    for tool in ["index_status", "why"] {
        let t = all.iter().find(|t| t.name() == tool).unwrap();
        assert!(
            t.input_schema()["properties"]["worktree"].is_object(),
            "{tool}'s schema names worktree"
        );
    }
}

/// B1. `search` takes `path`: a file, a folder (everything below it) or a glob. It is the `include` glob list, made of one
/// name; `path` and `include` together are refused (two ways to say one thing).
#[test]
fn search_takes_a_path_that_is_a_file_a_folder_or_a_glob() {
    for (path, want) in [
        ("crates/hub", vec!["crates/hub", "crates/hub/"]),
        ("src/main.rs", vec!["src/main.rs", "src/main.rs/"]),
        ("src/", vec!["src/"]),
        ("src/*.rs", vec!["src/*.rs"]),
        ("**/tests/", vec!["**/tests/"]),
    ] {
        let b = Rec::new(vec![]);
        drop(run(&b, "search", json!({"query": "needle", "path": path})));
        let q = saman::lock(&b.queries);
        assert_eq!(q.len(), 1, "{path}");
        assert_eq!(
            q[0].include.as_deref(),
            Some(&want.iter().map(|s| s.to_string()).collect::<Vec<_>>()[..]),
            "{path}"
        );
    }
    for bad in [
        json!({"query": "x", "path": "../x"}),
        json!({"query": "x", "path": "/etc"}),
        json!({"query": "x", "path": ""}),
        json!({"query": "x", "path": "src", "include": ["*.rs"]}),
    ] {
        assert!(checks("search", bad.clone()).is_err(), "{bad}");
    }
}

/// B1. `symbols` reads a plain `path` as a folder too (it matched nothing but a file of that exact name); a glob stays.
#[test]
fn symbols_path_names_a_folder_or_a_glob() {
    for (path, want) in [
        ("crates/hub", "crates/hub,crates/hub/"),
        ("crates/hub/", "crates/hub/"),
        ("**/*.rs", "**/*.rs"),
    ] {
        let b = Rec::new(vec![]);
        drop(run(&b, "symbols", json!({"name": "x", "path": path})));
        let (_, params) = only(&b);
        assert_eq!(params["path"], json!(want), "{path}: {params}");
    }
}

/// An answer's notice for the user is the last line of what the agent reads, for every tool that shows files.
#[test]
fn a_notice_for_the_user_is_in_the_text_of_every_tool_that_shows_files() {
    let fresh = json!({"files_pending": 0, "view": view()});
    let cases = [
        (
            "symbols",
            "search/symbols",
            json!({"name": "x"}),
            json!({"matched": "exact", "symbols": [], "fresh": fresh}),
        ),
        (
            "outline",
            "search/outline",
            json!({"path": "a.rs"}),
            json!({"path": "a.rs", "lang": "rust", "entries": [], "fresh": fresh}),
        ),
        (
            "repo_map",
            "search/map",
            json!({}),
            json!({"text": "", "files": [], "tokens": 0, "files_total": 0, "fresh": fresh}),
        ),
        (
            "find_usages",
            "search/usages",
            json!({"name": "x"}),
            json!({"defined": [], "usages": [], "fresh": fresh}),
        ),
        (
            "commits",
            "search/commits",
            json!({"query": "x"}),
            json!({"commits": [], "history": {"commits": 0, "missing": 0}}),
        ),
        (
            "commit",
            "search/commit",
            json!({"sha": "abcd"}),
            json!({"sha": "abcd", "subject": "", "body": "", "author": "", "time": 0, "merge": false,
                   "cut": false, "files": [], "hunks": []}),
        ),
        (
            "why",
            "search/why",
            json!({"path": "a.rs"}),
            json!({"verdict": "index", "layer": "builtin", "list": "default"}),
        ),
        (
            "symbol_at",
            "search/symbol-at",
            json!({"file": "a.rs", "line": 1}),
            json!({}),
        ),
        (
            "files",
            "search/files",
            json!({"query": "x"}),
            json!({"files": []}),
        ),
        (
            "read",
            "search/read",
            json!({"path": "a.rs"}),
            json!({"text": "1: x"}),
        ),
    ];
    for (tool, method, args, mut answer) in cases {
        answer["notice"] = json!("the list has a problem");
        let b = Rec::new(vec![(method, answer)]);
        let t = text(run_code(&b, tool, args, false, None));
        assert_eq!(
            t.lines().last(),
            Some("notice for the user: the list has a problem"),
            "{tool}: {t}"
        );
    }
    let q: w::QueryAnswer = serde_json::from_value(json!({
        "hits": [],
        "lag": {"chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": ""},
        "lag_line": "", "view": view(), "epoch": 0, "complete": true, "exact": [], "moved": [],
        "notices": [{"kind": "deny-list", "detail": "the list has a problem"}],
    }))
    .unwrap();
    assert!(
        super::render(&q).ends_with("notice for the user: the list has a problem\n"),
        "{}",
        super::render(&q)
    );
}

/// The main checkout's text in place of a worktree's is said in the first line of every tool's answer, before the text that
/// an agent could take for its own, and carries no handle: a change through one would go by lines that the answer does not
/// show. An answer that found nothing begins with why it is not known, as always.
#[test]
fn an_answer_in_place_of_a_worktree_begins_with_a_caution_and_has_no_handles() {
    let of = |state: &str| {
        let lags = match state {
            "seeding" => json!([{"why": "seeding", "files": [], "more": 0}]),
            _ => json!([]),
        };
        let view = json!({"worktree": "w-1", "differing_files": 0, "state": state, "lags": lags});
        let fresh = json!({"files_pending": 0, "view": view});
        let symbol = json!({"path": "a.rs", "name": "f", "kind": "function", "line_start": 2, "line_end": 4,
            "sig": "", "class": "code"});
        let entry = json!({"name": "f", "kind": "function", "line_start": 2, "line_end": 4, "sig": "fn f()", "depth": 0});
        let usage = json!({"path": "b.rs", "line": 2, "n": 1, "lines": [2], "rank": 1.0});
        let hit = json!({"path": "a.rs", "line_start": 2, "line_end": 4, "score": 1.0, "preview": "fn f()",
            "routes": ["symbol"], "reanchored": false});
        let found = json!({"hits": [hit], "exact": [], "moved": [], "lag_line": "", "view": view, "epoch": 0,
            "complete": true, "lag": {"chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0,
            "built_from": ""}});
        let b = Rec::new(vec![
            (
                "search/symbols",
                json!({"matched": "exact", "symbols": [symbol], "fresh": fresh}),
            ),
            (
                "search/outline",
                json!({"path": "a.rs", "lang": "rust", "entries": [entry], "fresh": fresh}),
            ),
            (
                "search/usages",
                json!({"defined": [], "usages": [usage], "fresh": fresh}),
            ),
            (
                "search/map",
                json!({"text": "a.rs", "files": [], "tokens": 1, "files_total": 1, "fresh": fresh}),
            ),
        ]);
        let ask = |op: &str, args: Value| text(run_code(&b, op, args, true, None));
        let texts = [
            super::render(&serde_json::from_value(found).unwrap()),
            ask("symbols", json!({"name": "f", "handles": true})),
            ask("outline", json!({"path": "a.rs", "handles": true})),
            ask("find_usages", json!({"name": "f", "handles": true})),
            ask("repo_map", json!({})),
        ];
        (texts, saman::lock(&b.asked).len())
    };
    let (texts, hashes) = of("seeding");
    for t in texts {
        let first = t.lines().next().unwrap_or_default();
        assert!(
            first.starts_with("CAUTION: this is the main checkout's text"),
            "{t}"
        );
        assert!(first.contains("not your worktree's (w-1)"), "{t}");
        assert!(!t.contains("H:"), "{t}");
    }
    assert_eq!(hashes, 0, "the hashes of lines that are not shown");
    let (texts, hashes) = of("live");
    for t in texts {
        assert!(!t.contains("CAUTION"), "{t}");
    }
    assert!(hashes > 0);

    let view = json!({"worktree": "w-1", "differing_files": 0, "state": "seeding",
        "lags": [{"why": "seeding", "files": [], "more": 0}]});
    let none =
        json!({"matched": "exact", "symbols": [], "fresh": {"files_pending": 0, "view": view}});
    let t = render_symbols(&serde_json::from_value(none).unwrap());
    assert!(t.starts_with("not known: "), "{t}");
}

/// An empty structural answer of a hub with no grammar for some language is not a "no": it says that it does not know. With
/// every grammar there, the answer is the plain "no definitions" and "no usages".
#[test]
fn an_empty_answer_without_a_grammar_says_that_it_is_not_known() {
    let answers = |lags: Value| {
        let mut view = view();
        view["lags"] = lags;
        let fresh = json!({"files_pending": 0, "view": view});
        let symbols = json!({"matched": "exact", "symbols": [], "fresh": fresh});
        let named = json!({"matched": "exact", "symbols": [], "fresh": fresh,
            "by_name": [{"name": "f", "matched": "exact", "symbols": []}]});
        let outline = json!({"path": "b.rs", "lang": "rust", "entries": [], "fresh": fresh});
        let usages = json!({"defined": [], "usages": [], "fresh": fresh});
        [
            render_symbols(&serde_json::from_value(symbols).unwrap()),
            render_symbols(&serde_json::from_value(named).unwrap()),
            render_outline(&serde_json::from_value(outline).unwrap()),
            render_usages("f", &serde_json::from_value(usages).unwrap()),
        ]
    };
    let why = "not known: this hub has no grammar for go, rust, so it did not look for definitions and uses in their \
               files; `drgnx packs install` builds the grammars\n";
    let missing = json!([{"why": "no-grammar", "files": ["go", "rust"], "more": 0}]);
    let [symbols, named, outline, usages] = answers(missing);
    assert!(symbols.starts_with(why), "{symbols}");
    assert!(named.starts_with(&format!("f: {why}")), "{named}");
    assert!(
        outline.starts_with(&format!("b.rs (rust)\n{why}")),
        "{outline}"
    );
    assert!(
        usages.starts_with(&format!(
            "f: no definition in the index; usages by name only\n{why}"
        )),
        "{usages}"
    );

    let [symbols, named, outline, usages] = answers(json!([]));
    assert!(symbols.starts_with("no definitions\n"), "{symbols}");
    assert!(named.starts_with("f: not found\n"), "{named}");
    assert!(
        outline.starts_with("b.rs (rust)\nno definitions\n"),
        "{outline}"
    );
    assert!(usages.contains("\nno usages\n"), "{usages}");
}

/// Nothing found in an index that is not complete is not a "no" either: the first line says so, for a structural answer and
/// for a search. What only the editor's unsaved text lacks does not take the saved files' answer back.
#[test]
fn an_empty_answer_from_an_index_that_is_not_complete_says_so() {
    let answers = |why: &str, files: Value| {
        let mut view = view();
        view["lags"] = json!([{"why": why, "files": files, "more": 0}]);
        let symbols = json!({"matched": "exact", "symbols": [],
            "fresh": {"files_pending": 0, "view": view}});
        let found = json!({
            "hits": [], "lag": {"chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0,
                "built_from": ""},
            "lag_line": "", "view": view, "epoch": 0, "complete": true, "exact": [], "moved": [],
        });
        [
            render_symbols(&serde_json::from_value(symbols).unwrap()),
            super::render(&serde_json::from_value(found).unwrap()),
        ]
    };
    for text in answers("base-pass", json!([])) {
        assert!(
            text.starts_with(
                "not known: the index is not complete: the base's pass has not ended\n"
            ),
            "{text}"
        );
    }
    for text in answers("owed", json!(["a.rs"])) {
        assert!(
            text.starts_with(
                "not known: the index is not complete: saved files not parsed yet: a.rs\n"
            ),
            "{text}"
        );
    }
    let [symbols, found] = answers("editor-unread", json!([]));
    assert!(symbols.starts_with("no definitions\n"), "{symbols}");
    assert!(found.starts_with("no results\n"), "{found}");
}

// ---------------------------------------------------------------- arguments an agent gets wrong (plan mcp-usage, Task 2)

#[test]
fn usages_takes_a_path_as_search_does() {
    let b = Rec::new(vec![]);
    drop(run(
        &b,
        "find_usages",
        json!({"name": "x", "path": "crates/hub"}),
    ));
    let (_, params) = only(&b);
    assert_eq!(
        params["include"],
        json!(["crates/hub", "crates/hub/"]),
        "{params}"
    );
    for bad in [
        json!({"name": "x", "path": "../y"}),
        json!({"name": "x", "path": "a", "include": ["*.rs"]}),
    ] {
        assert!(checks("find_usages", bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn outline_accepts_fresh() {
    let ok = checks("outline", json!({"path": "a.rs", "fresh": true}));
    assert!(ok.is_ok(), "{ok:?}");
}

#[test]
fn files_takes_a_limit() {
    let b = Rec::new(vec![("search/files", json!({"files": ["a", "b", "c"]}))]);
    assert_eq!(
        text(run(&b, "files", json!({"query": "x", "limit": 2}))),
        "a\nb\n"
    );
}

#[test]
fn a_limit_over_the_maximum_gives_the_maximum_and_says_so() {
    let b = Rec::new(vec![("search/files", json!({"files": ["a"]}))]);
    assert_eq!(
        text(run(&b, "files", json!({"query": "x", "limit": 500}))),
        "a\nlimit 500 is over the maximum 100: 100 are given\n"
    );
    let b = Rec::new(vec![]);
    drop(run(&b, "find_usages", json!({"name": "x", "limit": 500})));
    assert_eq!(only(&b).1["limit"], json!(100));
    for (tool, args) in [
        ("search", json!({"query": "x", "limit": 500})),
        ("symbols", json!({"name": "x", "limit": 500})),
        ("commits", json!({"path": "a", "limit": 500})),
    ] {
        let ok = checks(tool, args);
        assert!(ok.is_ok(), "{tool}: {ok:?}");
    }
}

/// A `worktree` of a repository with many of them is judged with no git process, from git's own files.
#[test]
fn a_worktree_is_judged_with_no_git_process() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let dir = eitri::fs::canonicalize(b, tmp.path()).unwrap();
        let home = dir.join("org");
        let main = home.join("repo");
        eitri::fs::create_dir_all(b, &main).unwrap();
        let git = |at: &std::path::Path, args: &[&str]| {
            let st = stofn::proc::Command::new("git")
                .arg("-C")
                .arg(at)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .status(b)
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        git(&home, &["init", "-q"]);
        git(&main, &["init", "-q"]);
        git(&main, &["commit", "-q", "--allow-empty", "-m", "one"]);
        for i in 0..30 {
            let at = format!("../../w{i}");
            git(&main, &["worktree", "add", "-q", "--detach", at.as_str()]);
        }
        let linked = dir.join("w7");
        let ctx = |root: &std::path::Path, agent: &std::path::Path| SearchCtx {
            root: root.to_path_buf(),
            home: Some(agent.to_path_buf()),
            backend: Rec::new(vec![("search/list", json!({"roots": [{"root": main}]}))]),
            handles: None,
            session: None,
        };
        let exec = saman::Executor::new(1).unwrap();
        let before = draugr::spawn::started();
        for ctx in [ctx(&main, &main), ctx(&home, &home)] {
            let found = exec.block_on(super::checkout_of_worktree(&ctx, &linked.to_string_lossy()));
            assert_eq!(found.unwrap(), linked);
        }
        // the folder of an agent that does not hold the main checkout reads nothing there
        let other = ctx(&dir.join("w1"), &dir.join("w1"));
        let ours = exec.block_on(super::checkout_of_worktree(&other, &main.to_string_lossy()));
        assert_eq!(ours.unwrap(), main, "the same repository");
        let out = ctx(&dir, &dir.join("elsewhere"));
        let refused = exec.block_on(super::checkout_of_worktree(&out, &linked.to_string_lossy()));
        assert!(refused.is_err());
        assert_eq!(draugr::spawn::started(), before, "no process is started");
    })
    .unwrap();
}

/// A hub that says from its open projects whether a checkout is indexed, and whose stores may not be read for it.
struct Knows(bool);

impl Backend for Knows {
    fn query<'a>(&'a self, _p: w::QueryParams) -> BoxFuture<'a, Result<w::QueryAnswer, Fail>> {
        panic!("no query")
    }
    fn call<'a>(
        &'a self,
        method: &'static str,
        _params: Value,
    ) -> BoxFuture<'a, Result<Value, Fail>> {
        panic!("{method}: the stores are not read")
    }
    fn indexed<'a>(&'a self, _main: &'a std::path::Path) -> BoxFuture<'a, Option<bool>> {
        let known = self.0;
        Box::pin(async move { Some(known) })
    }
}

/// A worktree of a project inside the agent's folder is judged from what the hub holds, with no `search/list`.
#[test]
fn a_nested_worktree_is_judged_without_reading_the_stores() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let dir = eitri::fs::canonicalize(b, tmp.path()).unwrap();
        let home = dir.join("org");
        let main = home.join("repo");
        eitri::fs::create_dir_all(b, &main).unwrap();
        for (at, args) in [
            (&home, &["init", "-q"][..]),
            (&main, &["init", "-q"]),
            (&main, &["commit", "-q", "--allow-empty", "-m", "one"]),
            (&main, &["worktree", "add", "-q", "--detach", "../../w"]),
        ] {
            let st = stofn::proc::Command::new("git")
                .arg("-C")
                .arg(at)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .status(b)
                .unwrap();
            assert!(st.success(), "git {args:?}");
        }
        let linked = dir.join("w");
        let exec = saman::Executor::new(1).unwrap();
        for known in [true, false] {
            let ctx = SearchCtx {
                root: home.clone(),
                home: Some(home.clone()),
                backend: Arc::new(Knows(known)),
                handles: None,
                session: None,
            };
            let found = exec.block_on(super::checkout_of_worktree(&ctx, &linked.to_string_lossy()));
            assert_eq!(found.is_ok(), known);
        }
    })
    .unwrap();
}

/// A folder whose `.git` names a project's git folder reads nothing for an agent of that project; a repository that
/// git's files do not show whole (its `.git` is a link) is judged by git.
#[test]
fn a_forged_git_file_is_refused_and_git_is_asked_where_the_files_do_not_say() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let dir = eitri::fs::canonicalize(b, tmp.path()).unwrap();
        let git = |at: &std::path::Path, args: &[&str]| {
            let st = stofn::proc::Command::new("git")
                .arg("-C")
                .arg(at)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .status(b)
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        let repo = |name: &str| {
            let at = dir.join(name);
            eitri::fs::create_dir_all(b, &at).unwrap();
            git(&at, &["init", "-q"]);
            git(&at, &["commit", "-q", "--allow-empty", "-m", "one"]);
            git(
                &at,
                &["worktree", "add", "-q", "--detach", &format!("../{name}-w")],
            );
            at
        };
        let ctx = |root: &std::path::Path| SearchCtx {
            root: root.to_path_buf(),
            home: Some(root.to_path_buf()),
            backend: Rec::new(vec![("search/list", json!({"roots": []}))]),
            handles: None,
            session: None,
        };
        let exec = saman::Executor::new(1).unwrap();
        let judged = |root: &std::path::Path, given: &std::path::Path| {
            let ctx = ctx(root);
            exec.block_on(super::checkout_of_worktree(&ctx, &given.to_string_lossy()))
                .ok()
        };
        let main = repo("p");
        for (name, to) in [("x", ".git"), ("y", ".git/worktrees/p-w")] {
            let forged = dir.join(name);
            eitri::fs::create_dir_all(b, &forged).unwrap();
            let pointer = format!("gitdir: {}\n", main.join(to).display());
            eitri::fs::write(b, forged.join(".git"), pointer).unwrap();
            assert_eq!(judged(&main, &forged), None, "{name}");
            let link = dir.join(format!("{name}-link"));
            eitri::fs::symlink(b, &forged, &link).unwrap();
            assert_eq!(judged(&main, &link), None, "{name}");
        }
        let odd = repo("odd");
        eitri::fs::rename(b, odd.join(".git"), dir.join("odd.git")).unwrap();
        eitri::fs::symlink(b, dir.join("odd.git"), odd.join(".git")).unwrap();
        let tree = dir.join("odd-w");
        assert_eq!(judged(&odd, &tree), Some(tree.clone()));
    })
    .unwrap();
}

/// The worktrees of a bare repository are its own, wherever they are; and git is never run in a folder whose `.git`
/// claims a repository outside the agent's folder.
#[test]
fn a_bare_repository_has_its_worktrees_and_a_claim_outside_home_runs_nothing_there() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let dir = eitri::fs::canonicalize(b, tmp.path()).unwrap();
        let git = |at: &std::path::Path, args: &[&str]| {
            let st = stofn::proc::Command::new("git")
                .arg("-C")
                .arg(at)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .status(b)
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        let ctx = |root: &std::path::Path| SearchCtx {
            root: root.to_path_buf(),
            home: Some(root.to_path_buf()),
            backend: Rec::new(vec![("search/list", json!({"roots": []}))]),
            handles: None,
            session: None,
        };
        let exec = saman::Executor::new(1).unwrap();
        let judged = |root: &std::path::Path, given: &std::path::Path| {
            let ctx = ctx(root);
            exec.block_on(super::checkout_of_worktree(&ctx, &given.to_string_lossy()))
                .ok()
        };
        let folder = |name: &str| {
            let at = dir.join(name);
            eitri::fs::create_dir_all(b, &at).unwrap();
            at
        };
        let seed = folder("seed");
        git(&seed, &["init", "-q"]);
        git(&seed, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&dir, &["clone", "-q", "--bare", "seed", "bare.git"]);
        let bare = dir.join("bare.git");
        git(&bare, &["worktree", "add", "-q", "--detach", "../bw"]);
        assert_eq!(judged(&bare, &dir.join("bw")), Some(dir.join("bw")));

        let home = folder("home");
        git(&home, &["init", "-q"]);
        let claims = folder("home/claims");
        let pointer = format!("gitdir: {}\n", seed.join(".git").display());
        eitri::fs::write(b, claims.join(".git"), pointer).unwrap();
        let before = draugr::spawn::started();
        assert_eq!(judged(&home, &claims), None);
        assert_eq!(draugr::spawn::started() - before, 1, "only the pinned side");
    })
    .unwrap();
}

/// An entry of an outline answer.
fn entry(kind: &str, name: &str, sig: &str, line: u32, depth: u32) -> Value {
    json!({"name": name, "kind": kind, "sig": sig, "line_start": line, "line_end": line, "depth": depth})
}

fn outline_of(entries: Vec<Value>) -> w::OutlineAnswer {
    serde_json::from_value(json!({
        "path": "src/a.rs", "lang": "rust", "entries": entries,
        "fresh": {"files_pending": 0, "view": view()}
    }))
    .unwrap()
}

/// Fields, variants and imports are a count in the row of their type, with no footer when the view is normal;
/// `members` lists them.
#[test]
fn an_outline_counts_the_fields_in_the_row_of_their_type() {
    let answer = outline_of(vec![
        entry("use", "std", "use std::fmt;", 1, 0),
        entry("struct", "Frame", "pub struct Frame", 3, 0),
        entry("field", "a", "a: u8", 4, 1),
        entry("field", "b", "b: u8", 5, 1),
        entry("enum", "Kind", "enum Kind", 7, 0),
        entry("variant", "One", "One", 8, 1),
    ]);
    assert_eq!(
        render_outline_at(&answer, None),
        "src/a.rs (rust)\n3 pub struct Frame (2 fields)\n7 enum Kind (1 variant)\n\
         and 1 use (`members: true` lists them)\n"
    );
    let all = OutlineView {
        members: true,
        within: None,
    };
    let t = render_outline_view(&answer, None, all);
    assert!(t.contains("\n 4 field a: u8\n"), "{t}");
    assert!(t.contains("\n1 use std::fmt;\n"), "{t}");
}

/// The doc line of a row is cut, and a long outline counts what is inside its impls; `within` opens one.
#[test]
fn a_long_outline_closes_its_impls_and_within_opens_one() {
    let mut first = entry("function", "free", "fn free()", 1, 0);
    first["doc1"] = json!("word ".repeat(40));
    let mut entries = vec![first, entry("impl", "Frame", "impl Frame", 2, 0)];
    entries.extend(
        (0..200).map(|i| entry("method", &format!("m{i}"), &format!("fn m{i}()"), 3 + i, 1)),
    );
    let answer = outline_of(entries);
    let t = render_outline_at(&answer, None);
    assert!(t.contains("\n2 impl Frame (200 methods)\n"), "{t}");
    assert!(!t.contains("fn m7()"), "{t}");
    assert!(t.contains("`within: \"Frame\"` opens one"), "{t}");
    let doc = t.lines().nth(1).unwrap().split("  — ").nth(1).unwrap();
    assert_eq!(doc.chars().count(), 80, "{doc}");
    let within = OutlineView {
        members: false,
        within: Some("Frame"),
    };
    let t = render_outline_view(&answer, None, within);
    assert!(t.contains("fn m7()") && !t.contains("fn free()"), "{t}");
    let none = OutlineView {
        members: false,
        within: Some("Nothing"),
    };
    let t = render_outline_view(&answer, None, none);
    assert!(
        t.contains("no definition named Nothing in this file"),
        "{t}"
    );
}

/// A row has no handle and no hash is asked for unless the call says `handles: true`.
#[test]
fn rows_have_no_handles_until_they_are_asked_for() {
    let answer =
        serde_json::to_value(outline_of(vec![entry("function", "f", "fn f()", 2, 0)])).unwrap();
    let b = Rec::new(vec![("search/outline", answer)]);
    let t = text(run_code(
        &b,
        "outline",
        json!({"path": "src/a.rs"}),
        true,
        None,
    ));
    assert_eq!(t, "src/a.rs (rust)\n2 fn f()\n");
    assert!(saman::lock(&b.asked).is_empty());
}

/// One exact hit of a search answer.
fn exact(path: &str, line: u32) -> Value {
    json!({"path": path, "line": line, "start": 0, "end": 1, "text": "x"})
}

/// The words of a search: their lines, their files with counts, or the counts alone, and no footer when all is normal.
#[test]
fn a_search_for_words_answers_lines_files_or_counts() {
    let answer = |hits: Vec<Value>| -> w::QueryAnswer {
        serde_json::from_value(json!({
            "hits": [], "exact": hits,
            "lag": {"chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": "x"},
            "lag_line": "", "view": view(), "epoch": 1, "complete": true
        }))
        .unwrap()
    };
    let words = [
        (
            "alpha".to_owned(),
            answer(vec![
                exact("a.rs", 1),
                exact("a.rs", 1),
                exact("a.rs", 4),
                exact("b.rs", 2),
            ]),
        ),
        ("beta".to_owned(), answer(Vec::new())),
    ];
    assert_eq!(
        render_words(&words, Wanted::Lines, None, None),
        "== alpha\na.rs\n1:x\n4:x\nb.rs\n2:x\n== beta\nno results\n"
    );
    // the path that the call named has no line of its own
    assert_eq!(
        render_words(&words[..1], Wanted::Lines, None, Some("a.rs")),
        "1:x\n4:x\nb.rs\n2:x\n"
    );
    assert_eq!(
        render_words(&words, Wanted::Files, None, None),
        "== alpha\na.rs:2\nb.rs:1\n== beta\nno results\n"
    );
    assert_eq!(
        render_words(&words, Wanted::Count, None, None),
        "alpha: 3 lines in 2 files\nbeta: 0 lines in 0 files\n"
    );
    assert_eq!(
        render_words(&words[..1], Wanted::Count, None, None),
        "3 lines in 2 files\n"
    );
    // what was not searched is said once, whatever the number of words with no line
    let mut left = words;
    for (_, a) in &mut left {
        a.left_out = vec![w::LeftOut::Rules];
    }
    assert_eq!(
        render_words(&left, Wanted::Count, None, None),
        "alpha: 3 lines in 2 files\nbeta: 0 lines in 0 files\nnot searched: files that rules leave out (`why` on a \
         path names the rule)\n"
    );
    let empty = &mut left[1].1;
    empty.left_out = vec![w::LeftOut::Ignored];
    assert_eq!(
        render(empty),
        "no results\nnot searched: dot paths and gitignored files (`include_ignored: true` searches them)\n\n{}\n"
            .replace("{}", &empty.view.line())
    );
}

/// A search for words keeps the marks of texts that are not the disk's, says when its counts are a floor, and counts the
/// files of the lines it does not list.
#[test]
fn a_search_for_words_says_what_it_does_not_show() {
    let answer = |hits: Vec<Value>, complete: bool, lags: Value| -> w::QueryAnswer {
        let mut view = view();
        view["lags"] = lags;
        serde_json::from_value(json!({
            "hits": [], "exact": hits,
            "lag": {"chunks_total": 0, "chunks_behind": 0, "files_behind": 0, "dirty_files": 0, "built_from": "x"},
            "lag_line": "", "view": view, "epoch": 1, "complete": complete
        }))
        .unwrap()
    };
    let mut unsaved = exact("a.rs", 1);
    unsaved["source"] = json!("unsaved");
    let words = [(
        "x".to_owned(),
        answer(vec![unsaved, exact("b.rs", 2)], true, json!([])),
    )];
    assert_eq!(
        render_words(&words, Wanted::Files, None, None),
        "a.rs:1  [not saved]\nb.rs:1\n"
    );
    assert_eq!(
        render_words(&words, Wanted::Count, None, None),
        "2 lines in 2 files  [not saved]\n"
    );
    // nothing found in an index that is not complete is not a count of none
    let lags = json!([{"why": "base-pass", "files": [], "more": 0}]);
    let none = [("x".to_owned(), answer(Vec::new(), false, lags))];
    assert!(
        render_words(&none, Wanted::Count, None, None).starts_with("not known: "),
        "{}",
        render_words(&none, Wanted::Count, None, None)
    );
    let cut = [(
        "x".to_owned(),
        answer(vec![exact("a.rs", 1)], false, json!([])),
    )];
    let said = render_words(&cut, Wanted::Count, None, None);
    assert!(
        said.starts_with("at least 1 lines in 1 files\nnot complete: "),
        "{said}"
    );
    // the files of the lines that are not listed
    let many: Vec<Value> = (1..=205).map(|i| exact("a.rs", i)).collect();
    let many = [("x".to_owned(), answer(many, true, json!([])))];
    let said = render_words(&many, Wanted::Lines, None, None);
    assert!(
        said.contains("… 5 more matching lines in 1 files"),
        "{said}"
    );
}

/// The user's CLI says what it said before the short forms: every entry, the whole doc line, and the view line.
#[test]
fn the_users_outline_keeps_every_row_and_the_view_line() {
    let mut first = entry("struct", "Frame", "pub struct Frame", 1, 0);
    first["doc1"] = json!("word ".repeat(40));
    let answer = outline_of(vec![first, entry("field", "a", "a: u8", 2, 1)]);
    let t = render_outline(&answer);
    assert!(t.contains("\n  2-2  field  a: u8\n"), "{t}");
    assert!(t.contains(&"word ".repeat(40)), "{t}");
    assert!(
        t.ends_with(&format!("\n{}\n", fresh_line(&answer.fresh))),
        "{t}"
    );
}

/// `query` or `any`, not both; `any` and `answer` go with the exact modes.
#[test]
fn search_takes_words_in_the_exact_modes_only() {
    for args in [
        json!({"any": ["a", "b"]}),
        json!({"query": "a", "answer": "files"}),
        json!({"any": ["a"], "mode": "regex", "answer": "count"}),
    ] {
        assert!(checks("search", args.clone()).is_ok(), "{args}");
    }
    for args in [
        json!({}),
        json!({"query": "a", "any": ["b"]}),
        json!({"any": []}),
        json!({"any": ["a"], "mode": "meaning"}),
        json!({"query": "a", "answer": "files", "scope": "history"}),
    ] {
        assert!(checks("search", args.clone()).is_err(), "{args}");
    }
    // each word is its own exact question, over every file
    let b = Rec::new(Vec::new());
    drop(run(
        &b,
        "search",
        json!({"any": ["alpha"], "answer": "files"}),
    ));
    let asked = saman::lock(&b.queries);
    assert_eq!(
        (asked[0].text.as_str(), asked[0].mode, asked[0].scope),
        ("alpha", Some(w::QueryMode::Text), Some(w::Scope::All))
    );
}

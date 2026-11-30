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
}

impl Rec {
    fn new(answers: Vec<(&'static str, Value)>) -> Arc<Rec> {
        Arc::new(Rec {
            answers,
            seen: Mutex::new(Vec::new()),
            queries: Mutex::new(Vec::new()),
        })
    }
}

impl Backend for Rec {
    fn query<'a>(&'a self, p: w::QueryParams) -> BoxFuture<'a, Result<w::QueryAnswer, String>> {
        Box::pin(async move {
            saman::lock(&self.queries).push(p);
            Err("recorded".to_string())
        })
    }

    fn call<'a>(
        &'a self,
        method: &'static str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            saman::lock(&self.seen).push((method.to_string(), params));
            self.answers
                .iter()
                .find(|(m, _)| *m == method)
                .map(|(_, v)| v.clone())
                .ok_or_else(|| "no answer".to_string())
        })
    }
}

/// Tool NAME run with ARGS over B (pinned to `/p`).
fn run(b: &Arc<Rec>, name: &str, args: Value) -> ToolResult {
    let ctx = SearchCtx {
        root: PathBuf::from("/p"),
        backend: b.clone(),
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
fn the_tools_are_the_thirteen() {
    let all = tools();
    let mut names: Vec<&str> = all.iter().map(|t| t.name()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "commit",
            "commits",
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
        matches!(r, ToolResult::Err(ref e) if e == "recorded"),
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
               "problems": ["searches.eld: line 3 is not a search"]}),
    )]);
    let t = text(run(&b, "searches", json!({"kind": "saved"})));
    assert_eq!(only(&b).0, "search/saved/list");
    assert_eq!(
        t,
        "todo (pinned): text: needle  [changed; include src/]\nrefused: searches.eld: line 3 is not a search\n"
    );
    assert!(checks("searches", json!({"kind": "all"})).is_err());
}

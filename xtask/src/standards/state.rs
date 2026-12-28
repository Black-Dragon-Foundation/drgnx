//! The state rules (data-flow design §1, §3a, §5, §8.4, §8.8; docs/develop/standards/state.md): the scanner's checks that
//! one owner holds each piece of state and one writer changes it. They are enforced on a crate marked `state` in
//! standards.toml; on the others they are listed, with a count, until the crate's plan fixes them.
//!
//! - `no-global-state`: a `static` holding a `Mutex`, `RwLock` or `RefCell`, `thread_local!` with a `RefCell`,
//!   `lazy_static`, `once_cell`, `Box::leak` (hub crates; atomics are allowed).
//! - `no-poll`: a timer inside a loop (hub crates): `sleep`, an interval, `park_timeout`, `recv_timeout`, `wait_timeout`,
//!   `timeout(..)`, or a deadline set again from a constant duration; also in the arms of `select!` and `join!`. A timer
//!   that no event can replace carries `// timer: deadline|user-schedule|peer-may-vanish — why` at the call.
//! - `no-ttl`: a cache-shaped field that holds an `Instant`: a cache is keyed by a version, never by time.
//! - `no-blocking-in-async`: `std::fs`, `rusqlite`, `block_on` and a blocking `recv`, `join` or `wait` in `async` code.
//! - `blocking-without-token`: a `rustix::fs` call, a `rustix::net` call that waits for the peer, or a `.spawn()` or
//!   `.output()` with no argument, in code with no `&Blocking` in scope (a parameter of the function or of a closure
//!   around the call).
//! - `sync-transition`: an owner's `transition` is a plain `fn`: no `async`, no `.await`, no blocking receive in it.
//! - `publish-in-transition`: the bus's `Change` (`straumr::Change`, by path or `use`) is built only inside `transition`;
//!   another type called `Change` is not a published change.
//! - The rules from here to `no-sqlite-dep` are the store rules: they belong to the `store` standard
//!   (docs/develop/standards/store.md, owner urdr). `no-sqlite-open`, `no-raw-connection`, `no-pragma` and
//!   `no-sqlite-dep` skip the crate that row names (the crate that opens, holds and tunes a connection); the others scan
//!   it too.
//! - `one-writer`: SQL that writes a table, or a raw graph write of a lifecycle kind, only from the store's writer modules;
//!   a table no store names is a finding; SQL built at run time lives only in a writer (`stores.rs`).
//! - `one-door`: a store's database file (or, for a templated `db`, its folder) is named only by its owner.
//! - `store-path`: the path of a store whose folder has a number is built by one file only, and only a short list of
//!   files asks it for the stores of an install (`[store_paths]`).
//! - `raw-graph-write`: `entity::create`, `link::add` and `EntityNew` only from the graph's writers.
//! - `no-raw-connection`: a struct field, a `static` or a typed `let` outside the owner's crate that holds a SQLite
//!   `Connection` (rusqlite's or urdr's) by value; a `&Connection` lent for a call is not held.
//! - `no-pragma`: SQL text that starts with `pragma`, outside the owner's crate: the owner sets a store's pragmas.
//! - `no-sqlite-dep` (the store's dependency rule, in `deps.rs`): no crate but the owner depends on `rusqlite`.
//!
//! Test code (a `tests/` file, a `#[cfg(test)]` module, a `#[test]` function) is not scanned, except for `no-sqlite-open`
//! (a test opens a store through urdr): a test's scratch tables, sleeps and locks cannot be told from a store's own, and
//! the writers' own tests sit under their paths.

use std::collections::BTreeMap;

use proc_macro2::Span;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, UseTree};

use super::scan::{Aliases, Hit, segments};
use super::stores::{self, Class, RawGraph, Store, StorePaths};

/// The rules this module implements.
const RULES: &[&str] = &[
    "no-global-state",
    "no-poll",
    "no-ttl",
    "no-blocking-in-async",
    "blocking-without-token",
    "sync-transition",
    "publish-in-transition",
    "one-writer",
    "one-door",
    "store-path",
    "raw-graph-write",
    "no-sqlite-open",
    "no-checkpoint-outside-sync",
    "reopen-without-end",
    "no-raw-connection",
    "no-pragma",
    "no-content-length-framing",
];

/// The crate that frames `Content-Length` messages (vor). The owner of the store rules is the `store` row's (`Ctx::store_owner`).
const FRAMING_OWNER: &str = "crates/hub/vor/";
/// The owners of the file primitives (eitri) and the process primitives (draugr): see `State::blocking_owner`.
const FILES_OWNER: &str = "crates/hub/eitri/";
const PROCESS_OWNER: &str = "crates/hub/draugr/";

/// The `Connection` calls that open a file or a memory database.
const SQLITE_OPENS: &[&str] = &[
    "open",
    "open_with_flags",
    "open_in_memory",
    "open_with_flags_and_vfs",
    "open_in_memory_with_flags",
];

/// E without its references and parentheses.
fn bare(e: &Expr) -> &Expr {
    match e {
        Expr::Reference(r) => bare(&r.expr),
        Expr::Paren(p) => bare(&p.expr),
        e => e,
    }
}

/// A constant, or a field of one, as the code writes it: `urdr::graph::WORK_DB`, `jobs_db::SCHEMA.file`.
fn constant_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Path(p) => Some(segments(&p.path).join("::")),
        Expr::Field(syn::ExprField {
            base,
            member: syn::Member::Named(field),
            ..
        }) => Some(format!("{}.{field}", constant_name(base)?)),
        _ => None,
    }
}

/// Whether V is a message's header block, ending in the `Content-Length` line and the blank one (not an HTTP request or
/// answer: those start with a line that has no `Name: value`, or go on after the length).
fn is_frame_head(v: &str) -> bool {
    let Some(head) = v.strip_suffix("\r\n\r\n") else {
        return false;
    };
    head.split("\r\n").all(|l| l.contains(": "))
        && head
            .rsplit("\r\n")
            .next()
            .is_some_and(|l| l.starts_with("Content-Length:"))
}

/// The rules of hub crates only (`crates/hub/`): the editor's own crates keep thread-bound state by design.
const HUB_ONLY: &[&str] = &[
    "no-global-state",
    "no-poll",
    "no-ttl",
    "no-blocking-in-async",
    "blocking-without-token",
    "sync-transition",
    "publish-in-transition",
];

/// Functions that wait for time: inside a loop, a poll.
const POLL: &[&str] = &[
    "sleep",
    "sleep_until",
    "sleep_blocking",
    "interval",
    "interval_at",
    "park_timeout",
    "timeout",
];

/// Methods that wait for time: inside a loop, a poll.
const POLL_METHODS: &[&str] = &[
    "recv_timeout",
    "wait_timeout",
    "wait_timeout_while",
    "park_timeout",
];

/// Macros that take futures and handlers as arms: their bodies are read, as code.
const ARM_MACROS: &[&str] = &["select", "select_biased", "join", "try_join"];

/// The classes of a timer's typed reason (`// timer: CLASS — why no event can replace it`).
const TIMER_CLASSES: &[&str] = &["deadline", "user-schedule", "peer-may-vanish"];

/// What a timer's comment says.
enum Reason {
    /// A well-formed `// timer: CLASS — why`.
    Typed,
    /// A `// timer:` comment with an unknown class or no reason.
    Bad,
    /// No `// timer:` comment at the call.
    Missing,
}

/// The reason of the timer at LINE (1-based): a trailing comment on the line, or the comment block above it (code that
/// goes on from the line before, with no `;`, `{` or `}` at its end, may sit between).
fn timer_reason(lines: &[&str], line: usize) -> Reason {
    // the comment text of each candidate line, the nearest first
    let mut comments: Vec<&str> = Vec::new();
    if let Some(l) = lines.get(line.wrapping_sub(1))
        && let Some((_, c)) = l.split_once("//")
    {
        comments.push(c);
    }
    let mut up = line.saturating_sub(1).min(lines.len());
    let mut skipped = 0;
    while up > 0 && skipped < 3 {
        let t = lines[up - 1].trim();
        if t.is_empty() || t.starts_with("//") || t.ends_with([';', '{', '}']) {
            break;
        }
        up -= 1;
        skipped += 1;
    }
    while up > 0 && lines[up - 1].trim_start().starts_with("//") {
        comments.push(lines[up - 1].trim_start().trim_start_matches('/'));
        up -= 1;
    }
    let Some(after) = comments
        .iter()
        .find_map(|c| c.split_once("timer:").map(|(_, after)| after))
    else {
        return Reason::Missing;
    };
    let after = after.trim();
    let class_end = after
        .find(|c: char| !(c.is_ascii_lowercase() || c == '-'))
        .unwrap_or(after.len());
    let (class, rest) = after.split_at(class_end);
    let why = rest.trim_start_matches([' ', '—', '–', '-', ':']).trim();
    if TIMER_CLASSES.contains(&class)
        && !why.is_empty()
        && rest.starts_with([' ', '—', '–', '-', ':'])
    {
        Reason::Typed
    } else {
        Reason::Bad
    }
}

/// Whether E makes a typed ticker: `Lease::new(reason, ..)` or `Schedule::every(reason, ..)` (stund's, by path).
fn is_typed_ticker_init(e: &Expr) -> bool {
    match e {
        Expr::Paren(p) => is_typed_ticker_init(&p.expr),
        Expr::Call(c) => matches!(&*c.func, Expr::Path(p) if {
            let s = segments(&p.path);
            let tail: Vec<&str> = s.iter().rev().take(2).map(String::as_str).collect();
            tail == ["new", "Lease"] || tail == ["every", "Schedule"]
        }),
        _ => false,
    }
}

/// Whether E makes a ticker: a call of `interval` or `interval_at` (the call may be awaited or wrapped).
fn is_interval_init(e: &Expr) -> bool {
    match e {
        Expr::Paren(p) => is_interval_init(&p.expr),
        Expr::Await(a) => is_interval_init(&a.base),
        Expr::Call(c) => matches!(&*c.func, Expr::Path(p)
            if p.path.segments.last().is_some_and(|s| s.ident == "interval" || s.ident == "interval_at")),
        _ => false,
    }
}

/// Whether E is a constant duration: an upper-case name, or `Duration::from_*` of a literal.
fn is_const_duration(e: &Expr) -> bool {
    match e {
        Expr::Paren(p) => is_const_duration(&p.expr),
        Expr::Reference(r) => is_const_duration(&r.expr),
        Expr::Path(p) => p.path.segments.last().is_some_and(|s| {
            let n = s.ident.to_string();
            n.chars().any(|c| c.is_ascii_uppercase())
                && n.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        }),
        Expr::Call(c) => match &*c.func {
            Expr::Path(p) => {
                let segs = segments(&p.path);
                segs.iter().rev().nth(1).map(String::as_str) == Some("Duration")
                    && segs.last().is_some_and(|s| s.starts_with("from_"))
                    && c.args
                        .iter()
                        .all(|a| matches!(a, Expr::Lit(_)) || is_const_duration(a))
            }
            _ => false,
        },
        _ => false,
    }
}

/// What the scanner knows of the file and the table.
pub struct Ctx<'a> {
    /// The scan rules the standards name, each with its standard's id.
    pub scan: &'a BTreeMap<String, String>,
    /// The file is in a hub crate.
    pub hub: bool,
    /// The file's path relative to the repository.
    pub rel: &'a str,
    /// The file is a test file (`tests/`, `tests.rs`, a bench, a fuzz target).
    pub test_file: bool,
    /// The file is a test's module by its declaration in the parent's file; looked up only for a file that names a store of
    /// `[store_paths]`, and read only by `store-path`.
    pub test_module: bool,
    /// The file talks to SQLite (its text names `rusqlite`, `WTx` or `.sql()`): its `execute` calls are SQL.
    pub uses_sql: bool,
    /// The file's text: a timer's typed reason is a comment, which the syntax tree drops.
    pub source: &'a str,
    pub stores: &'a [Store],
    pub raw: &'a RawGraph,
    pub store_paths: &'a StorePaths,
    /// The owner of the `store` standard (its row's `owner`), named in the findings of `no-sqlite-open`.
    pub store_owner: &'a str,
    /// The file is in the owner's crate: `no-sqlite-open` skips it (it is the crate that opens); the other store rules do not.
    pub owns_store: bool,
}

impl Ctx<'_> {
    /// Whether any state rule is asked for here.
    pub fn wanted(&self) -> bool {
        RULES.iter().any(|r| self.scan.contains_key(*r))
    }
}

pub fn scan(file: &syn::File, ctx: &Ctx) -> Vec<Hit> {
    let mut aliases = Aliases::default();
    aliases.collect(file);
    let mut v = State {
        ctx,
        aliases: &aliases,
        hits: Vec::new(),
        lines: ctx.source.lines().collect(),
        tests: u32::from(ctx.test_file),
        loops: 0,
        saved: Vec::new(),
        asyncs: vec![false],
        fns: Vec::new(),
        tokens: Vec::new(),
        publics: Vec::new(),
        static_params: Vec::new(),
        static_marks: Vec::new(),
        intervals: Vec::new(),
        interval_marks: Vec::new(),
        ticked: None,
        local_types: instant_wrappers(file),
        own_instant: file.items.iter().any(|i| match i {
            syn::Item::Struct(s) => s.ident == "Instant",
            syn::Item::Enum(e) => e.ident == "Instant",
            _ => false,
        }),
    };
    v.visit_file(file);
    // the store owner's own tests prove its lease, so they open a file twice on purpose
    if let Some(id) = ctx.scan.get("reopen-without-end")
        && !ctx.owns_store
    {
        v.hits
            .extend(super::reopen::scan(file, ctx.source, ctx.test_file, id));
    }
    v.hits
}

struct State<'a> {
    ctx: &'a Ctx<'a>,
    aliases: &'a Aliases,
    hits: Vec<Hit>,
    /// The lines of the file.
    lines: Vec<&'a str>,
    /// Depth of test code (a `#[cfg(test)]` module, a `#[test]` function) the visit is in.
    tests: u32,
    /// Loops around the node, in the function (or closure, or async block) being visited.
    loops: u32,
    /// The `loops` of the enclosing functions.
    saved: Vec<u32>,
    /// Whether each enclosing function, closure or block is async, innermost last.
    asyncs: Vec<bool>,
    /// The names of the enclosing functions, innermost last.
    fns: Vec<String>,
    /// Whether each enclosing function or closure takes the `&Blocking` token, innermost last.
    tokens: Vec<bool>,
    /// Whether each enclosing function is `pub`, innermost last.
    publics: Vec<bool>,
    /// The parameters typed `&'static str` of the enclosing functions, and where each function's begin.
    static_params: Vec<String>,
    static_marks: Vec<usize>,
    /// The names bound from `interval(..)` or `interval_at(..)` in the enclosing functions, and where each function's begin.
    /// Each with whether it is a `Lease` or a `Schedule` (typed by its constructor), which waits with a stated reason.
    intervals: Vec<(String, bool)>,
    interval_marks: Vec<usize>,
    /// Where the `.tick()` of an awaited `.tick().await` is (line, column): reported once, by the await.
    ticked: Option<(usize, usize)>,
    /// The structs, enums and aliases of the file's top level that hold an `Instant`: a wrapper is the same as a bare one.
    local_types: Vec<String>,
    /// The file defines a struct or an enum called `Instant` (a date of its own, not a clock's).
    own_instant: bool,
}

impl State<'_> {
    /// The standard's id of RULE when it applies to this node.
    fn rule(&self, name: &str) -> Option<String> {
        // test code is scanned for the one rule that reads how a file is opened (a test opens a store through urdr,
        // with `raun`'s sandbox, as the product does); the others read SQL text and file names, which a test's scratch
        // tables and temp files cannot be told from a store's own
        if (self.tests > 0 && name != "no-sqlite-open")
            || (HUB_ONLY.contains(&name) && !self.ctx.hub)
        {
            return None;
        }
        self.ctx.scan.get(name).cloned()
    }

    fn hit(&mut self, span: Span, id: &str, rule: &str, message: String) {
        self.hits.push(Hit {
            line: span.start().line,
            id: id.to_string(),
            rule: rule.to_string(),
            message,
        });
    }

    /// `no-pragma`: SQL text that starts with `pragma`, outside the store owner's crate (the owner sets a store's pragmas).
    fn check_pragma(&mut self, s: &syn::LitStr) {
        if !self.ctx.owns_store
            && is_pragma(&s.value())
            && let Some(id) = self.rule("no-pragma")
        {
            self.hit(
                s.span(),
                &id,
                "no-pragma",
                format!(
                    "a `pragma` outside `{}`: a store's pragmas are set by its owner when it opens the store; ask its API for what the pragma reads",
                    self.ctx.store_owner
                ),
            );
        }
    }

    /// `no-raw-connection`: TY, the type of WHAT, holds a SQLite `Connection` by value outside the store owner's crate.
    fn check_held_connection(&mut self, span: Span, ty: &syn::Type, what: &str) {
        if self.ctx.owns_store {
            return;
        }
        let Some(id) = self.rule("no-raw-connection") else {
            return;
        };
        let held = held_paths(ty)
            .iter()
            .flat_map(|p| self.aliases.resolve(p))
            .find(|full| {
                matches!(full.first().map(String::as_str), Some("rusqlite" | "urdr"))
                    && full.last().is_some_and(|l| l == "Connection")
            });
        if let Some(full) = held {
            self.hit(
                span,
                &id,
                "no-raw-connection",
                format!(
                    "{what} holds a `{}`: a store's connection is held only by `{}` (its store thread and read lane); take one for a call",
                    full.join("::"),
                    self.ctx.store_owner
                ),
            );
        }
    }

    /// `no-content-length-framing`: a string that is a message's header block, written by hand.
    fn check_framing(&mut self, s: &syn::LitStr) {
        if is_frame_head(&s.value())
            && !self.ctx.rel.starts_with(FRAMING_OWNER)
            && let Some(id) = self.rule("no-content-length-framing")
        {
            self.hit(
                s.span(),
                &id,
                "no-content-length-framing",
                "a `Content-Length` frame head written by hand: the framing is vor's (`vor::frame`)".into(),
            );
        }
    }

    /// `no-poll`: a timer at SPAN inside a loop, unless a typed reason is at the call.
    fn check_timer(&mut self, span: Span, what: &str) {
        if self.loops == 0 {
            return;
        }
        let Some(id) = self.rule("no-poll") else {
            return;
        };
        let how = match timer_reason(&self.lines, span.start().line) {
            Reason::Typed => return,
            Reason::Missing => "",
            Reason::Bad => " (the `// timer:` comment has an unknown class or no reason)",
        };
        self.hit(
            span,
            &id,
            "no-poll",
            format!("{what} inside a loop is a poll: wait on the event, or on stund's lease or schedule; a timer that no event can replace carries `// timer: deadline|user-schedule|peer-may-vanish — why no event exists`{how}"),
        );
    }

    /// `no-poll` in the arms of a `select!` or `join!` (macro bodies are tokens): a call of a timer, and the blocks, which
    /// are read as code.
    fn check_arms(&mut self, tokens: proc_macro2::TokenStream) {
        use proc_macro2::{Delimiter, TokenTree};
        let toks: Vec<TokenTree> = tokens.into_iter().collect();
        // after a `=>` and before the arm's end the tokens are a handler, which does work and waits for nothing
        let mut handler = false;
        for (i, t) in toks.iter().enumerate() {
            match t {
                TokenTree::Punct(p) if p.as_char() == '>' => {
                    handler |= matches!(i.checked_sub(1).map(|j| &toks[j]), Some(TokenTree::Punct(e)) if e.as_char() == '=');
                }
                TokenTree::Punct(p) if p.as_char() == ',' => handler = false,
                TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => {
                    handler = false;
                    match syn::parse2::<syn::Block>(TokenTree::Group(g.clone()).into()) {
                        Ok(b) => self.visit_block(&b),
                        Err(_) => self.check_arms(g.stream()),
                    }
                }
                TokenTree::Group(g) => self.check_arms(g.stream()),
                TokenTree::Ident(id) if matches!(toks.get(i + 1), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis) =>
                {
                    let name = id.to_string();
                    let method =
                        i > 0 && matches!(&toks[i - 1], TokenTree::Punct(p) if p.as_char() == '.');
                    let empty =
                        matches!(&toks[i + 1], TokenTree::Group(g) if g.stream().is_empty());
                    // a name bound from `Lease::new` or `Schedule::every`: the constructor carries the typed reason
                    let typed = i >= 2
                        && matches!(&toks[i - 2], TokenTree::Ident(r)
                            if self.intervals.iter().any(|(n, typed)| *typed && r == n));
                    let timer = if method {
                        POLL_METHODS.contains(&name.as_str())
                            || (name == "tick" && empty && !handler && !typed)
                    } else {
                        POLL.contains(&name.as_str())
                    };
                    if timer {
                        self.check_timer(id.span(), &format!("`{name}`"));
                    }
                }
                _ => {}
            }
        }
    }

    /// `no-poll` for a call that is awaited or not: a timer function, or a deadline set again from a constant.
    fn check_timer_call(&mut self, c: &syn::ExprCall) {
        let Expr::Path(p) = &*c.func else {
            return;
        };
        let segs = segments(&p.path);
        let last = segs.last().map(String::as_str).unwrap_or_default();
        let before = segs
            .len()
            .checked_sub(2)
            .and_then(|i| segs.get(i))
            .map(String::as_str);
        let span = p.path.span();
        // an associated function of a type (`villa::Error::timeout`, a constructor) makes a value, it waits for nothing
        let of_type = before.is_some_and(|s| s.starts_with(|c: char| c.is_ascii_uppercase()));
        if POLL.contains(&last) && !of_type {
            self.check_timer(span, &format!("`{last}`"));
        }
        if before == Some("Deadline")
            && last == "after"
            && c.args.first().is_some_and(is_const_duration)
        {
            self.check_timer(span, "a deadline set again from a constant duration");
        }
    }

    /// Whether E is a name bound from `Lease::new` or `Schedule::every` in this function.
    fn is_typed_ticker(&self, e: &Expr) -> bool {
        matches!(e, Expr::Path(p) if p.path.get_ident()
            .is_some_and(|i| self.intervals.iter().any(|(n, typed)| *typed && i == n)))
    }

    fn in_async(&self) -> bool {
        self.asyncs.last().copied().unwrap_or(false)
    }

    /// Whether PATH names the bus's `Change` (`straumr::Change`, as written or through a `use`): another type that is
    /// called `Change` (a file's, a text edit's) is not a published change.
    fn is_bus_change(&self, path: &[String]) -> bool {
        self.aliases.resolve(path).iter().any(|full| {
            full.first().map(String::as_str) == Some("straumr")
                && full.last().map(String::as_str) == Some("Change")
        })
    }

    /// Whether E is a parameter of an enclosing function typed `&'static str`: the caller fixed its text in the program,
    /// so it cannot have been built at run time.
    fn is_static_param(&self, e: &Expr) -> bool {
        match e {
            Expr::Reference(r) => self.is_static_param(&r.expr),
            Expr::Path(p) => p
                .path
                .get_ident()
                .is_some_and(|i| self.static_params.iter().any(|n| i == n)),
            _ => false,
        }
    }

    fn in_transition(&self) -> bool {
        self.fns.last().is_some_and(|f| f == "transition")
    }

    /// Whether `blocking-without-token` skips this code: the owners of the primitives (eitri for files, draugr for
    /// processes) make the calls the standard names, behind a public face that takes the token. In eitri every function
    /// is exempt; in draugr a private one is, and a `pub` one takes the token like any other.
    fn blocking_owner(&self) -> bool {
        let rel = self.ctx.rel;
        rel.starts_with(FILES_OWNER)
            || (rel.starts_with(PROCESS_OWNER) && !self.publics.last().copied().unwrap_or(false))
    }

    fn enter_fn(&mut self, attrs: &[syn::Attribute], sig: &syn::Signature, public: bool) -> bool {
        let test = is_test(attrs);
        self.tests += u32::from(test);
        self.asyncs.push(sig.asyncness.is_some());
        self.fns.push(sig.ident.to_string());
        self.publics.push(public);
        self.tokens.push(
            sig.inputs
                .iter()
                .any(|a| matches!(a, syn::FnArg::Typed(t) if is_token_type(&t.ty))),
        );
        let before = self.static_params.len();
        for arg in &sig.inputs {
            if let syn::FnArg::Typed(t) = arg
                && let syn::Pat::Ident(name) = &*t.pat
                && is_static_str(&t.ty)
            {
                self.static_params.push(name.ident.to_string());
            }
        }
        self.static_marks.push(before);
        self.interval_marks.push(self.intervals.len());
        self.saved.push(self.loops);
        self.loops = 0;
        if sig.ident == "transition"
            && sig.asyncness.is_some()
            && let Some(id) = self.rule("sync-transition")
        {
            self.hit(
                sig.ident.span(),
                &id,
                "sync-transition",
                "a `transition` is a plain `fn` taking the transaction: it cannot be `async`"
                    .into(),
            );
        }
        test
    }

    fn leave_fn(&mut self, test: bool) {
        self.tests -= u32::from(test);
        self.asyncs.pop();
        self.fns.pop();
        self.publics.pop();
        self.tokens.pop();
        let keep = self.static_marks.pop().unwrap_or(0);
        self.static_params.truncate(keep);
        let keep = self.interval_marks.pop().unwrap_or(0);
        self.intervals.truncate(keep);
        self.loops = self.saved.pop().unwrap_or(0);
    }

    /// `no-ttl`: a type that holds an `Instant` inside a map or a list.
    fn check_ttl(&mut self, span: Span, ty: &syn::Type) {
        let names = type_idents(ty);
        // an `Instant` the file defines itself (a struct or an enum of its own) is not a clock's
        let own = self.own_instant;
        let held = names
            .iter()
            .any(|n| (n == "Instant" && !own) || self.local_types.contains(n));
        let cache = names.iter().any(|n| {
            matches!(
                n.as_str(),
                "HashMap"
                    | "BTreeMap"
                    | "IndexMap"
                    | "HashSet"
                    | "BTreeSet"
                    | "Vec"
                    | "VecDeque"
                    | "LruCache"
                    | "Cache"
            )
        });
        if held
            && cache
            && let Some(id) = self.rule("no-ttl")
        {
            self.hit(
                span,
                &id,
                "no-ttl",
                "a cache-shaped field holds an `Instant`: an entry that expires by time can be stale; key the cache by the store's version (a request's give-up time is a `stund::Deadline`, a minimum gap between sends a `stund::Pace`: the only stored times allowed)".into(),
            );
        }
    }

    /// `one-door`: `.join("DIR")` of a store's folder (`code`, `vectors`) outside the store's own modules. The folder is
    /// templated (`code/<id>.db`), so the file's name never appears as a literal.
    fn check_store_dir(&mut self, m: &syn::ExprMethodCall) {
        if m.method != "join" || m.args.len() != 1 {
            return;
        }
        let Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(dir),
            ..
        }) = &m.args[0]
        else {
            return;
        };
        let dir = dir.value();
        let Some(id) = self.rule("one-door") else {
            return;
        };
        let ctx = self.ctx;
        let rel = ctx.rel;
        let owners = |st: &&Store| st.dir.as_deref() == Some(dir.as_str());
        if ctx
            .stores
            .iter()
            .filter(owners)
            .any(|st| st.writes_in(rel) || st.migrates_in(rel))
        {
            return;
        }
        if let Some(st) = ctx.stores.iter().find(owners) {
            let message = format!(
                "`.join(\"{dir}\")` is the folder of store `{}`: only its owner names it ({})",
                st.name,
                st.writers.join(", ")
            );
            self.hit(m.method.span(), &id, "one-door", message);
        }
    }

    /// `store-path`: a call that puts a store's file or folder on a path (`.join`, `.with_file_name`, …) outside the one
    /// file that knows the store's folder number (`[store_paths]`), also in the store's own modules.
    fn check_store_path(&mut self, m: &syn::ExprMethodCall) {
        let builds = ["join", "push", "with_file_name", "set_file_name"]
            .iter()
            .any(|n| m.method == n);
        let (true, 1, Some(id)) = (builds, m.args.len(), self.rule("store-path")) else {
            return;
        };
        let (paths, rel) = (self.ctx.store_paths, self.ctx.rel);
        let copies = paths.copies_in.iter().any(|f| f == rel);
        if paths.owner.is_empty() || paths.owner == rel || copies || self.ctx.test_module {
            return;
        }
        let what = match bare(&m.args[0]) {
            Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) => paths.literal(rel, &s.value()),
            arg => constant_name(arg).filter(|n| paths.constant(n)),
        };
        if let Some(what) = what {
            let message = format!(
                "`.{}(…{what}…)` builds the path of a store whose folder has a number: only {} does (`Stores::file`, `Stores::folder`)",
                m.method, paths.owner
            );
            self.hit(m.method.span(), &id, "store-path", message);
        }
    }

    /// `one-writer`: a statement that writes TABLE.
    fn check_write(&mut self, span: Span, id: &str, class: Class, table: &str) {
        let ctx = self.ctx;
        let rel = ctx.rel;
        let what = match class {
            Class::Row => "write of",
            Class::Schema => "schema change of",
        };
        // a table name can be in two databases: each is a store of its own, and either one's module may write it
        let named: Vec<&Store> = ctx
            .stores
            .iter()
            .filter(|s| s.tables.iter().any(|t| t == table))
            .collect();
        if named.iter().any(|s| s.writes_in(rel) || s.migrates_in(rel)) {
            return;
        }
        // a retired table: the migration that drops it is the one place that may name it
        if class == Class::Schema
            && ctx
                .stores
                .iter()
                .any(|s| s.migrates_in(rel) && s.retired.iter().any(|t| t == table))
        {
            return;
        }
        let message = if named.is_empty() {
            format!(
                "{what} table `{table}`, which no `[[store]]` names: every table has one owner (docs/develop/store-map.md)"
            )
        } else {
            let stores: Vec<String> = named
                .iter()
                .map(|s| format!("`{}` ({})", s.name, s.writers.join(", ")))
                .collect();
            format!(
                "{what} table `{table}` outside the writer of store {}: call its writer",
                stores.join(" or ")
            )
        };
        self.hit(span, id, "one-writer", message);
    }

    /// `one-writer`: an `execute`, `execute_batch` or `prepare` whose statement is built at run time, outside a writer.
    fn check_dynamic_sql(&mut self, m: &syn::ExprMethodCall) {
        let wanted = match m.method.to_string().as_str() {
            "execute" => 2,
            "execute_batch" | "prepare" | "prepare_cached" => 1,
            _ => return,
        };
        if m.args.len() != wanted || !self.ctx.uses_sql {
            return;
        }
        let Some(first) = m.args.first() else {
            return;
        };
        if is_static_sql(first) || self.is_static_param(first) {
            return;
        }
        let rel = self.ctx.rel;
        if self
            .ctx
            .stores
            .iter()
            .any(|s| s.writes_in(rel) || s.migrates_in(rel))
        {
            return;
        }
        if let Some(id) = self.rule("one-writer") {
            self.hit(
                m.method.span(),
                &id,
                "one-writer",
                "SQL built at run time outside a store's writer module: dynamic statements live only in a writer".into(),
            );
        }
    }

    /// `raw-graph-write`: a call of one of the graph's raw writers, outside the graph's writer paths.
    fn check_raw_graph(&mut self, span: Span, segs: &[String]) {
        let Some(id) = self.rule("raw-graph-write") else {
            return;
        };
        if self
            .ctx
            .raw
            .writers
            .iter()
            .any(|w| stores::under(self.ctx.rel, w))
        {
            return;
        }
        for full in self.aliases.resolve(segs) {
            let n = full.len();
            if n < 2 {
                continue;
            }
            let (module, name) = (full[n - 2].as_str(), full[n - 1].as_str());
            let raw = (module == "entity"
                && matches!(
                    name,
                    "create" | "update" | "retire" | "unretire" | "set_alias"
                ))
                || (module == "link" && matches!(name, "add" | "retire" | "retire_by_source"));
            if raw {
                self.hit(
                    span,
                    &id,
                    "raw-graph-write",
                    format!("`{}` is a raw graph write: only the graph's writers make one; use norn's typed writer", full.join("::")),
                );
                return;
            }
        }
    }
}

/// The `rustix::net` calls that wait for the peer; the rest of `rustix::net` (addresses, socket options, the socket
/// itself) makes no wait.
const NET_WAITS: &[&str] = &[
    "connect",
    "connect_unix",
    "accept",
    "accept_with",
    "recv",
    "recvfrom",
    "recvmsg",
    "send",
    "sendto",
    "sendmsg",
];

/// Whether the resolved path FULL is a `rustix::fs` function (a system call on a file), or a `rustix::net` call that
/// waits for the peer.
fn blocks_in_rustix(full: &[String]) -> bool {
    let [first, second, .., last] = full else {
        return false;
    };
    first == "rustix"
        && (second == "fs" && full.len() == 3
            || second == "net" && full.len() == 3 && NET_WAITS.contains(&last.as_str()))
}

/// Whether T is the blocking token (`&Blocking`, `&saman::Blocking`).
fn is_token_type(t: &syn::Type) -> bool {
    match t {
        syn::Type::Reference(r) => is_token_type(&r.elem),
        syn::Type::Path(p) => p
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "Blocking"),
        _ => false,
    }
}

/// Whether T is `&'static str`.
fn is_static_str(t: &syn::Type) -> bool {
    matches!(t, syn::Type::Reference(r)
        if r.lifetime.as_ref().is_some_and(|l| l.ident == "static")
            && matches!(&*r.elem, syn::Type::Path(p) if p.path.is_ident("str")))
}

/// Whether V is SQL text that starts with `pragma` (any case, after blanks); `pragma_table_info(..)` inside a query is not.
fn is_pragma(v: &str) -> bool {
    let t = v.trim_start();
    // the word, white space, then a pragma's name: the bare word (a scanner's own needle) is not SQL
    t.get(..6).is_some_and(|w| w.eq_ignore_ascii_case("pragma"))
        && t[6..].chars().next().is_some_and(char::is_whitespace)
        && t[6..]
            .trim_start()
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
}

/// The paths of the types that TY holds by value: a `&T` lends T, so the paths under a reference are left out.
fn held_paths(ty: &syn::Type) -> Vec<Vec<String>> {
    struct Held(Vec<Vec<String>>);
    impl<'ast> Visit<'ast> for Held {
        fn visit_type_reference(&mut self, _lent: &'ast syn::TypeReference) {}
        fn visit_type_path(&mut self, p: &'ast syn::TypePath) {
            self.0.push(segments(&p.path));
            visit::visit_type_path(self, p);
        }
    }
    let mut v = Held(Vec::new());
    v.visit_type(ty);
    v.0
}

/// Whether ATTRS mark test code: `#[test]`, or a `cfg` that holds only in a test build ([`cfg_is_test`]). The one
/// definition of test code for every rule of the scanner (`state_types` reads it too).
pub(super) fn is_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || (a.path().is_ident("cfg")
                && matches!(&a.meta, syn::Meta::List(l)
                    if l.parse_args::<syn::Meta>().is_ok_and(|m| cfg_is_test(&m))))
    })
}

/// Whether a `cfg` predicate holds only in a test build: `test`, a test feature (`feature = "test-support"` or
/// `feature = "test-hooks"`: only dev-dependencies turn them on, `no-test-support-in-deps`), `all(…)` with such a term,
/// or `any(…)` whose terms are all such.
fn cfg_is_test(m: &syn::Meta) -> bool {
    let terms = |l: &syn::MetaList| {
        l.parse_args_with(
            syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
        )
    };
    match m {
        syn::Meta::Path(p) => p.is_ident("test"),
        syn::Meta::NameValue(nv) if nv.path.is_ident("feature") => matches!(
            &nv.value,
            syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(s), .. })
                if super::deps::TEST_FEATURES.contains(&s.value().as_str())
        ),
        syn::Meta::List(l) if l.path.is_ident("all") => {
            terms(l).is_ok_and(|t| t.iter().any(cfg_is_test))
        }
        syn::Meta::List(l) if l.path.is_ident("any") => {
            terms(l).is_ok_and(|t| !t.is_empty() && t.iter().all(cfg_is_test))
        }
        _ => false,
    }
}

/// A statement that is fixed text: a literal, a `concat!`, or a constant (an upper-case name).
fn is_static_sql(e: &Expr) -> bool {
    match e {
        Expr::Lit(_) => true,
        Expr::Reference(r) => is_static_sql(&r.expr),
        Expr::Paren(p) => is_static_sql(&p.expr),
        Expr::Macro(m) => m.mac.path.is_ident("concat") || m.mac.path.is_ident("include_str"),
        Expr::Path(p) => p.path.segments.last().is_some_and(|s| {
            s.ident
                .to_string()
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        }),
        _ => false,
    }
}

/// The structs, enums and aliases of FILE's top level that hold an `Instant` (or another such type): wrapping the time in
/// a type of one's own is the same as holding it bare. Only the stated time types (`stund::Deadline`, `stund::Pace`) are
/// allowed to.
fn instant_wrappers(file: &syn::File) -> Vec<String> {
    let mut held: Vec<String> = Vec::new();
    loop {
        let before = held.len();
        for i in &file.items {
            let (name, tys): (String, Vec<&syn::Type>) = match i {
                syn::Item::Struct(s) => (
                    s.ident.to_string(),
                    s.fields.iter().map(|f| &f.ty).collect(),
                ),
                syn::Item::Enum(e) => (
                    e.ident.to_string(),
                    e.variants
                        .iter()
                        .flat_map(|v| v.fields.iter().map(|f| &f.ty))
                        .collect(),
                ),
                syn::Item::Type(t) => (t.ident.to_string(), vec![&*t.ty]),
                _ => continue,
            };
            if !held.contains(&name)
                && tys.iter().any(|t| {
                    type_idents(t)
                        .iter()
                        .any(|n| n == "Instant" || held.contains(n))
                })
            {
                held.push(name);
            }
        }
        if held.len() == before {
            return held;
        }
    }
}

/// Every path segment name in a type: `HashMap<String, (Instant, u8)>` gives HashMap, String, Instant, u8.
fn type_idents(ty: &syn::Type) -> Vec<String> {
    struct Idents(Vec<String>);
    impl<'ast> Visit<'ast> for Idents {
        fn visit_path_segment(&mut self, s: &'ast syn::PathSegment) {
            self.0.push(s.ident.to_string());
            visit::visit_path_segment(self, s);
        }
    }
    let mut v = Idents(Vec::new());
    v.visit_type(ty);
    v.0
}

/// The first string literal in an expression (`"task".into()` gives `task`).
fn first_lit(e: &Expr) -> Option<String> {
    struct First(Option<String>);
    impl<'ast> Visit<'ast> for First {
        fn visit_lit_str(&mut self, s: &'ast syn::LitStr) {
            if self.0.is_none() {
                self.0 = Some(s.value());
            }
        }
    }
    let mut v = First(None);
    v.visit_expr(e);
    v.0
}

/// The first name of a `use` tree: `once_cell` in `use once_cell::sync::Lazy`.
fn use_root(t: &UseTree) -> Option<String> {
    match t {
        UseTree::Path(p) => Some(p.ident.to_string()),
        UseTree::Name(n) => Some(n.ident.to_string()),
        UseTree::Rename(r) => Some(r.ident.to_string()),
        _ => None,
    }
}

impl<'ast> Visit<'ast> for State<'_> {
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        let test = is_test(&m.attrs);
        self.tests += u32::from(test);
        visit::visit_item_mod(self, m);
        self.tests -= u32::from(test);
    }

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        let test = is_test(&i.attrs);
        self.tests += u32::from(test);
        visit::visit_item_impl(self, i);
        self.tests -= u32::from(test);
    }

    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        let test = self.enter_fn(
            &f.attrs,
            &f.sig,
            matches!(f.vis, syn::Visibility::Public(_)),
        );
        visit::visit_item_fn(self, f);
        self.leave_fn(test);
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        let test = self.enter_fn(
            &f.attrs,
            &f.sig,
            matches!(f.vis, syn::Visibility::Public(_)),
        );
        visit::visit_impl_item_fn(self, f);
        self.leave_fn(test);
    }

    fn visit_expr_closure(&mut self, c: &'ast syn::ExprClosure) {
        self.asyncs.push(c.asyncness.is_some());
        // a closure that takes the token: typed, or named as the fixer names it (`b`, `_b`, `b2`)
        self.tokens.push(c.inputs.iter().any(|p| match p {
            syn::Pat::Type(t) => is_token_type(&t.ty),
            syn::Pat::Ident(i) => {
                let n = i.ident.to_string();
                let n = n.strip_prefix('_').unwrap_or(&n);
                n.strip_prefix('b')
                    .is_some_and(|d| d.chars().all(|c| c.is_ascii_digit()))
            }
            _ => false,
        }));
        self.saved.push(self.loops);
        self.loops = 0;
        let before = self.static_params.len();
        for input in &c.inputs {
            if let syn::Pat::Type(t) = input
                && let syn::Pat::Ident(name) = &*t.pat
                && is_static_str(&t.ty)
            {
                self.static_params.push(name.ident.to_string());
            }
        }
        visit::visit_expr_closure(self, c);
        self.static_params.truncate(before);
        self.loops = self.saved.pop().unwrap_or(0);
        self.tokens.pop();
        self.asyncs.pop();
    }

    fn visit_expr_async(&mut self, a: &'ast syn::ExprAsync) {
        self.asyncs.push(true);
        self.saved.push(self.loops);
        self.loops = 0;
        visit::visit_expr_async(self, a);
        self.loops = self.saved.pop().unwrap_or(0);
        self.asyncs.pop();
    }

    fn visit_expr_loop(&mut self, l: &'ast syn::ExprLoop) {
        self.loops += 1;
        visit::visit_expr_loop(self, l);
        self.loops -= 1;
    }

    fn visit_expr_while(&mut self, l: &'ast syn::ExprWhile) {
        self.loops += 1;
        visit::visit_expr_while(self, l);
        self.loops -= 1;
    }

    fn visit_expr_for_loop(&mut self, l: &'ast syn::ExprForLoop) {
        self.loops += 1;
        visit::visit_expr_for_loop(self, l);
        self.loops -= 1;
    }

    fn visit_item_static(&mut self, s: &'ast syn::ItemStatic) {
        if is_test(&s.attrs) {
            return;
        }
        let held = type_idents(&s.ty);
        if held
            .iter()
            .any(|n| matches!(n.as_str(), "Mutex" | "RwLock" | "RefCell"))
            && let Some(id) = self.rule("no-global-state")
        {
            self.hit(
                s.ident.span(),
                &id,
                "no-global-state",
                format!("`static {}` holds a lock or a cell: process-wide mutable state has no owner, no writer and no restart story; keep it in the owner's state (atomics are fine)", s.ident),
            );
        }
        self.check_ttl(s.ident.span(), &s.ty);
        self.check_held_connection(s.ident.span(), &s.ty, &format!("`static {}`", s.ident));
        visit::visit_item_static(self, s);
    }

    fn visit_item_macro(&mut self, m: &'ast syn::ItemMacro) {
        let name = m
            .mac
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_default();
        let global = name == "lazy_static"
            || (name == "thread_local" && m.mac.tokens.to_string().contains("RefCell"));
        if global && let Some(id) = self.rule("no-global-state") {
            self.hit(
                m.mac.path.span(),
                &id,
                "no-global-state",
                format!("`{name}!` holds process-wide mutable state: keep it in the owner's state"),
            );
        }
        visit::visit_item_macro(self, m);
    }

    /// The text a message macro builds (`format!("Content-Length: {}\r\n\r\n", …)`): its string literals are checked for
    /// a hand-written frame head (only that rule looks into macros).
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        let name = m.path.segments.last().map(|s| s.ident.to_string());
        if matches!(
            name.as_deref(),
            Some("format" | "format_args" | "write" | "writeln")
        ) && let Ok(args) =
            m.parse_body_with(syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated)
        {
            for e in &args {
                if let Expr::Lit(l) = e
                    && let syn::Lit::Str(s) = &l.lit
                {
                    self.check_framing(s);
                    self.check_pragma(s);
                }
            }
        }
        if name.as_deref().is_some_and(|n| ARM_MACROS.contains(&n)) {
            self.check_arms(m.tokens.clone());
        }
        visit::visit_macro(self, m);
    }

    /// `no-poll`: `now() + CONSTANT` in a loop sets a deadline from a constant again on each turn.
    fn visit_expr_binary(&mut self, b: &'ast syn::ExprBinary) {
        if matches!(b.op, syn::BinOp::Add(_))
            && let Expr::Call(c) = &*b.left
            && let Expr::Path(p) = &*c.func
            && p.path.segments.last().is_some_and(|s| s.ident == "now")
            && is_const_duration(&b.right)
        {
            self.check_timer(
                p.path.span(),
                "a deadline set again from a constant duration",
            );
        }
        visit::visit_expr_binary(self, b);
    }

    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        if use_root(&u.tree).is_some_and(|r| r == "once_cell" || r == "lazy_static")
            && let Some(id) = self.rule("no-global-state")
        {
            self.hit(
                u.use_token.span,
                &id,
                "no-global-state",
                "`once_cell` and `lazy_static` hold process-wide state: keep it in the owner's state (`std::sync::OnceLock` for a value set once)".into(),
            );
        }
        visit::visit_item_use(self, u);
    }

    fn visit_item_struct(&mut self, s: &'ast syn::ItemStruct) {
        if is_test(&s.attrs) {
            return;
        }
        for f in &s.fields {
            self.check_ttl(f.ty.span(), &f.ty);
            self.check_held_connection(
                f.ty.span(),
                &f.ty,
                &format!("a field of `struct {}`", s.ident),
            );
        }
        visit::visit_item_struct(self, s);
    }

    /// `let every = interval(..)`: the name is a ticker, whose `.tick()` in a loop is a poll.
    fn visit_local(&mut self, l: &'ast syn::Local) {
        if let syn::Pat::Ident(name) = &l.pat
            && let Some(init) = &l.init
        {
            if is_interval_init(&init.expr) {
                self.intervals.push((name.ident.to_string(), false));
            } else if is_typed_ticker_init(&init.expr) {
                self.intervals.push((name.ident.to_string(), true));
            }
        }
        // `let c: Connection = ..` holds it; an untyped `let` is not read (the scanner has no types)
        if let syn::Pat::Type(t) = &l.pat {
            self.check_held_connection(t.ty.span(), &t.ty, "a `let`");
        }
        visit::visit_local(self, l);
    }

    fn visit_expr_await(&mut self, a: &'ast syn::ExprAwait) {
        // `.tick().await` in a loop waits for the next tick of a clock, whatever the ticker is called
        // (a `Lease` or a `Schedule` has its reason in its constructor)
        if let Expr::MethodCall(m) = &*a.base
            && m.method == "tick"
            && m.args.is_empty()
        {
            let at = m.method.span().start();
            self.ticked = Some((at.line, at.column));
            if !self.is_typed_ticker(&m.receiver) {
                self.check_timer(m.method.span(), "`.tick().await`");
            }
        }
        if self.in_transition()
            && let Some(id) = self.rule("sync-transition")
        {
            self.hit(
                a.await_token.span,
                &id,
                "sync-transition",
                "`.await` inside a `transition`: it is a plain `fn`; no waiting, no owner-to-owner call".into(),
            );
        }
        // an awaited `recv()`, `join()`, `wait()`, `spawn()` or `output()` is async, not blocking: scan what it is called
        // on, not the call
        if let Expr::MethodCall(m) = &*a.base
            && matches!(
                m.method.to_string().as_str(),
                "recv" | "join" | "wait" | "spawn" | "output"
            )
            && m.args.is_empty()
        {
            self.visit_expr(&m.receiver);
            return;
        }
        // `timeout(d, rx.recv()).await`: the future is handed to a call that is awaited, so it is async too
        if let Expr::Call(c) = &*a.base {
            self.check_timer_call(c);
            self.visit_expr(&c.func);
            for arg in &c.args {
                match arg {
                    Expr::MethodCall(m)
                        if matches!(
                            m.method.to_string().as_str(),
                            "recv" | "join" | "wait" | "spawn" | "output"
                        ) && m.args.is_empty() =>
                    {
                        self.visit_expr(&m.receiver);
                    }
                    other => self.visit_expr(other),
                }
            }
            return;
        }
        visit::visit_expr_await(self, a);
    }

    fn visit_expr_path(&mut self, e: &'ast syn::ExprPath) {
        if self.in_async()
            && let Some(id) = self.rule("no-blocking-in-async")
        {
            for full in self.aliases.resolve(&segments(&e.path)) {
                let fs = full.first().map(String::as_str) == Some("std")
                    && full.get(1).map(String::as_str) == Some("fs");
                let sql = full.first().map(String::as_str) == Some("rusqlite");
                if fs || sql {
                    self.hit(
                        e.path.span(),
                        &id,
                        "no-blocking-in-async",
                        format!("`{}` blocks in `async` code: take saman's blocking pool, or an owner thread", full.join("::")),
                    );
                    break;
                }
            }
        }
        if !self.ctx.test_module
            && let Some(id) = self.rule("store-path")
        {
            let written = segments(&e.path);
            let mut all = self.aliases.resolve(&written);
            all.push(written);
            let (paths, rel) = (self.ctx.store_paths, self.ctx.rel);
            if let Some(maker) = all.iter().find_map(|full| paths.maker(rel, full)) {
                let message = format!(
                    "`{maker}` says where the stores are: only the files of `made_in` ([store_paths]) use it, and give the \
                     stores on. A process that reads or guesses the numbers by itself can open an older store"
                );
                self.hit(e.path.span(), &id, "store-path", message);
            }
        }
        if !self.ctx.owns_store
            && let Some(id) = self.rule("no-sqlite-open")
        {
            for full in self.aliases.resolve(&segments(&e.path)) {
                let [first, .., conn, open] = full.as_slice() else {
                    continue;
                };
                if (first == "rusqlite" || first == "urdr")
                    && conn == "Connection"
                    && SQLITE_OPENS.contains(&open.as_str())
                {
                    self.hit(
                        e.path.span(),
                        &id,
                        "no-sqlite-open",
                        format!(
                            "`{}` opens a SQLite file: every store is opened through `{}` (`open_store`, `open_probe`)",
                            full.join("::"),
                            self.ctx.store_owner
                        ),
                    );
                    break;
                }
            }
        }
        // a one-shot look at a file the process holds no store on is `open_probe`; a test may still use `open_readonly`
        if !self.ctx.owns_store
            && self.tests == 0
            && let Some(id) = self.rule("no-sqlite-open")
        {
            for full in self.aliases.resolve(&segments(&e.path)) {
                if let [first, open] = full.as_slice()
                    && first == "urdr"
                    && open == "open_readonly"
                {
                    self.hit(
                        e.path.span(),
                        &id,
                        "no-sqlite-open",
                        format!(
                            "`urdr::open_readonly` in product code: a store's reads go through its read lane (`Handle::read`, `Reopen`), a one-shot look at a file the process holds no store on is `{}::open_probe`",
                            self.ctx.store_owner
                        ),
                    );
                    break;
                }
            }
        }
        visit::visit_expr_path(self, e);
    }

    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if let Expr::Path(p) = &*c.func {
            let segs = segments(&p.path);
            let last = segs.last().map(String::as_str).unwrap_or_default();
            let before = segs
                .len()
                .checked_sub(2)
                .and_then(|i| segs.get(i))
                .map(String::as_str);
            let span = p.path.span();
            self.check_timer_call(c);
            if last == "block_on"
                && self.in_async()
                && let Some(id) = self.rule("no-blocking-in-async")
            {
                self.hit(
                    span,
                    &id,
                    "no-blocking-in-async",
                    "`block_on` in `async` code blocks the executor".into(),
                );
            }
            if before == Some("Box")
                && last == "leak"
                && let Some(id) = self.rule("no-global-state")
            {
                self.hit(
                    span,
                    &id,
                    "no-global-state",
                    "`Box::leak` makes process-wide state: keep it in the owner's state".into(),
                );
            }
            if before == Some("Change")
                && self.is_bus_change(&segs[..segs.len() - 1])
                && !self.in_transition()
                && let Some(id) = self.rule("publish-in-transition")
            {
                self.hit(
                    span,
                    &id,
                    "publish-in-transition",
                    "a `Change` is built only inside the owner's `transition`".into(),
                );
            }
            self.check_raw_graph(span, &segs);
            // a `flock` waits only for a lock it may have to wait for: an unlock and a try-lock never wait
            let no_wait = last == "flock"
                && c.args.last().is_some_and(|a| {
                    matches!(a, Expr::Path(p) if p.path.segments.last().is_some_and(|s| {
                        s.ident == "Unlock"
                            || s.ident == "NonBlockingLockExclusive"
                            || s.ident == "NonBlockingLockShared"
                    }))
                });
            if !no_wait
                && !self.blocking_owner()
                && !self.tokens.iter().any(|t| *t)
                && let Some(id) = self.rule("blocking-without-token")
                && let Some(full) = self
                    .aliases
                    .resolve(&segs)
                    .into_iter()
                    .find(|full| blocks_in_rustix(full))
            {
                self.hit(
                    span,
                    &id,
                    "blocking-without-token",
                    format!("`{}` blocks, and no `&saman::Blocking` is in scope: the function takes the token, so its callers hold one", full.join("::")),
                );
            }
        }
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        let name = m.method.to_string();
        if POLL_METHODS.contains(&name.as_str()) {
            self.check_timer(m.method.span(), &format!("`.{name}()`"));
        }
        // a `.tick()` that is not awaited here (a `select!` arm is a token run, an arm's future is polled later) on a
        // name bound from `interval(..)` in this function
        if name == "tick" && m.args.is_empty() {
            let at = m.method.span().start();
            if self.ticked != Some((at.line, at.column))
                && let Expr::Path(p) = &*m.receiver
                && p.path
                    .get_ident()
                    .is_some_and(|i| self.intervals.iter().any(|(n, typed)| !typed && i == n))
            {
                self.check_timer(m.method.span(), "`.tick()` of an interval");
            }
        }
        let blocks = matches!(
            name.as_str(),
            "block_on" | "blocking_recv" | "blocking_send" | "blocking_lock" | "recv_timeout"
        ) || (matches!(name.as_str(), "recv" | "join" | "wait") && m.args.is_empty());
        if blocks {
            if self.in_async()
                && let Some(id) = self.rule("no-blocking-in-async")
            {
                self.hit(
                    m.method.span(),
                    &id,
                    "no-blocking-in-async",
                    format!("`.{name}()` blocks in `async` code: await the async form, or move the work to a blocking pool"),
                );
            }
            if self.in_transition()
                && let Some(id) = self.rule("sync-transition")
            {
                self.hit(
                    m.method.span(),
                    &id,
                    "sync-transition",
                    format!("`.{name}()` inside a `transition`: no blocking send, receive or wait; no owner-to-owner call"),
                );
            }
        }
        if matches!(name.as_str(), "spawn" | "output")
            && m.args.is_empty()
            && !self.blocking_owner()
            && !self.tokens.iter().any(|t| *t)
            && let Some(id) = self.rule("blocking-without-token")
        {
            self.hit(
                m.method.span(),
                &id,
                "blocking-without-token",
                format!("`.{name}()` waits for a child, and no `&saman::Blocking` is in scope: the function takes the token, so its callers hold one"),
            );
        }
        if name == "leak"
            && m.args.is_empty()
            && let Some(id) = self.rule("no-global-state")
        {
            self.hit(
                m.method.span(),
                &id,
                "no-global-state",
                "`.leak()` makes process-wide state: keep it in the owner's state".into(),
            );
        }
        self.check_dynamic_sql(m);
        self.check_store_dir(m);
        self.check_store_path(m);
        visit::visit_expr_method_call(self, m);
    }

    fn visit_expr_struct(&mut self, s: &'ast syn::ExprStruct) {
        let last = s
            .path
            .segments
            .last()
            .map(|x| x.ident.to_string())
            .unwrap_or_default();
        let span = s.path.span();
        if last == "Change"
            && self.is_bus_change(&segments(&s.path))
            && !self.in_transition()
            && let Some(id) = self.rule("publish-in-transition")
        {
            self.hit(
                span,
                &id,
                "publish-in-transition",
                "a `Change` is built only inside the owner's `transition`".into(),
            );
        }
        if last == "EntityNew" {
            let outside = !self
                .ctx
                .raw
                .writers
                .iter()
                .any(|w| stores::under(self.ctx.rel, w));
            if outside {
                if let Some(id) = self.rule("raw-graph-write") {
                    self.hit(
                        span,
                        &id,
                        "raw-graph-write",
                        "an `EntityNew` is a raw graph write: only the graph's writers make one; use norn's typed writer".into(),
                    );
                }
            } else if let Some(id) = self.rule("one-writer") {
                let kind = s.fields.iter().find_map(|f| match &f.member {
                    syn::Member::Named(n) if n == "kind" => first_lit(&f.expr),
                    _ => None,
                });
                let ctx = self.ctx;
                let rel = ctx.rel;
                if let Some(kind) = kind
                    && let Some(store) = ctx.stores.iter().find(|st| st.kinds.contains(&kind))
                    && !store.writes_in(rel)
                {
                    let message = format!(
                        "a raw graph write of kind `{kind}` outside the writer of store `{}` ({}): call its writer",
                        store.name,
                        store.writers.join(", ")
                    );
                    self.hit(span, &id, "one-writer", message);
                }
            }
        }
        visit::visit_expr_struct(self, s);
    }

    fn visit_lit_str(&mut self, s: &'ast syn::LitStr) {
        let v = s.value();
        self.check_framing(s);
        self.check_pragma(s);
        // `no-checkpoint-outside-sync`: a WAL checkpoint is the store owner's sync thread's, in its one file
        if self.tests == 0
            && v.contains("pragma")
            && v.contains("wal_checkpoint")
            && !self
                .ctx
                .rel
                .ends_with(&format!("/{}/src/sync.rs", self.ctx.store_owner))
            && let Some(id) = self.rule("no-checkpoint-outside-sync")
        {
            self.hit(
                s.span(),
                &id,
                "no-checkpoint-outside-sync",
                format!(
                    "a WAL checkpoint outside `{owner}`'s sync thread (`{owner}::sync`): a store is checkpointed only there, never on a request or owner thread",
                    owner = self.ctx.store_owner
                ),
            );
        }
        if let Some(id) = self.rule("one-writer") {
            for (class, table) in stores::sql_writes(&v) {
                self.check_write(s.span(), &id, class, &table);
            }
        }
        if let Some(id) = self.rule("one-door") {
            let ctx = self.ctx;
            let rel = ctx.rel;
            // several stores share one file (`work.db`): any of their owners may name it
            let on_file = |st: &&stores::Store| {
                st.db
                    .as_deref()
                    .is_some_and(|db| v == db || v.ends_with(&format!("/{db}")))
            };
            let named = if ctx
                .stores
                .iter()
                .filter(on_file)
                .any(|st| st.writes_in(rel) || st.migrates_in(rel))
                || ctx.store_paths.owner == rel
            {
                None
            } else {
                ctx.stores.iter().find(on_file)
            };
            if let Some(st) = named {
                let message = format!(
                    "\"{v}\" is the database of store `{}`: only its owner opens it, through eitri ({})",
                    st.name,
                    st.writers.join(", ")
                );
                self.hit(s.span(), &id, "one-door", message);
            }
        }
    }
}

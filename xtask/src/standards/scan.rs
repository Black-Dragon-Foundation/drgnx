//! The scanner: `syn` over one file, the rules of the standards its crate does not own. A path resolves through the
//! file's `use … as`, `type` aliases and glob imports (one file; clippy, which resolves paths, catches the rest), and
//! a macro's arguments are scanned when they parse as expressions.

use std::collections::BTreeMap;

use proc_macro2::Span;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, Token};

/// One rule broken: the line, the standard's id, the rule, the message.
pub struct Hit {
    pub line: usize,
    pub id: String,
    pub rule: String,
    pub message: String,
}

/// What the scanner checks in one file: each disallowed path with its standard's id and owner, each scan rule with its
/// standard's id, whether the crate runs on the UI thread, and whether the file holds UI state (a `ui` crate, or any
/// file under `crates/ui/`: the ui-reactivity rules' reach).
#[derive(Default)]
pub struct Rules {
    pub methods: BTreeMap<String, (String, String)>,
    pub types: BTreeMap<String, (String, String)>,
    pub scan: BTreeMap<String, String>,
    /// The APIs that open a resource (`[concurrency.opens]`, for `no-lazy-open`).
    pub opens: Vec<String>,
    /// The names of the crate's helpers that give back a `MutexGuard` (`no-guard-across-token`): a guard made by one of
    /// them is held as a guard of `saman::lock` is.
    pub guard_helpers: std::collections::BTreeSet<String>,
    /// Whether the crate starts the process's log (`no-bare-exit`).
    pub starts_log: bool,
    pub ui: bool,
    pub reactive: bool,
}

const SECRET_SUFFIXES: &[&str] = &["Token", "Secret", "Key", "Password", "Credential"];
/// The names calendar arithmetic is written under (days and civil dates, leap years, RFC 3339): stund's, by these names.
const CALENDAR_FNS: &[&str] = &[
    "civil_from_days",
    "days_from_civil",
    "is_leap",
    "is_leap_year",
    "leap_year",
    "days_in_month",
    "rfc3339",
    "parse_rfc3339",
    "format_rfc3339",
];
const PRINTS: &[&str] = &["println", "print", "eprintln", "eprint", "dbg"];
/// skel's raw input types: its key event, the keyboard's own state and what a key press resolves to.
const KEY_TYPES: &[&str] = &["KeyEv", "KeyEvent", "Keyed", "KeyboardState"];
/// The functions that make a colour from numbers.
const COLOUR_FNS: &[&str] = &[
    "rgb",
    "rgba",
    "from_rgb",
    "from_rgba",
    "from_rgb8",
    "from_rgba8",
];

/// Types whose constructors make a colour from numbers (`Rgba::new(…)`).
const COLOUR_TYPES: &[&str] = &["Rgba", "Rgb", "Argb", "Colour", "Color"];

/// A name that says it holds a colour.
fn names_colour(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    ["colour", "color", "rgb"].iter().any(|w| l.contains(w))
}

/// An integer literal written as `0xRRGGBB` or `0xRRGGBBAA`.
fn is_hex_colour_int(e: &Expr) -> bool {
    match e {
        Expr::Lit(l) => match &l.lit {
            syn::Lit::Int(i) => {
                let t = i.to_string().replace('_', "");
                t.strip_prefix("0x")
                    .or_else(|| t.strip_prefix("0X"))
                    .is_some_and(|h| {
                        matches!(h.chars().take_while(char::is_ascii_hexdigit).count(), 6 | 8)
                    })
            }
            _ => false,
        },
        Expr::Paren(p) => is_hex_colour_int(&p.expr),
        Expr::Group(g) => is_hex_colour_int(&g.expr),
        Expr::Cast(c) => is_hex_colour_int(&c.expr),
        _ => false,
    }
}

/// Whether E is a value whose name contains `scale`: a path, a field or a method, through parentheses, casts, references
/// and a sign.
fn names_scale(e: &Expr) -> bool {
    let has = |n: &str| n.to_ascii_lowercase().contains("scale");
    match e {
        Expr::Path(p) => p
            .path
            .segments
            .last()
            .is_some_and(|s| has(&s.ident.to_string())),
        Expr::Field(f) => match &f.member {
            syn::Member::Named(n) => has(&n.to_string()),
            syn::Member::Unnamed(_) => false,
        },
        Expr::MethodCall(m) => has(&m.method.to_string()),
        Expr::Paren(p) => names_scale(&p.expr),
        Expr::Group(g) => names_scale(&g.expr),
        Expr::Cast(c) => names_scale(&c.expr),
        Expr::Reference(r) => names_scale(&r.expr),
        Expr::Unary(u) => names_scale(&u.expr),
        _ => false,
    }
}

/// The calls whose closure arguments are formulas or callbacks of the reactive engine (`no-ui-observer`); a name that
/// starts with `on_` registers a callback.
const REACTIVE_SINKS: &[&str] = &["formula", "filter", "filter_by", "sort_by"];
/// The types that make an observer when shared (`Rc<RefCell<…>>`, `Arc<Mutex<…>>` and their kin).
const SHARED: &[&str] = &["Rc", "Arc"];
const INTERIOR: &[&str] = &["RefCell", "Cell", "Mutex", "RwLock"];
/// The functions that make a channel, and a channel's ends.
const CHANNEL_FNS: &[&str] = &["channel", "sync_channel", "unbounded", "bounded"];
const CHANNEL_ENDS: &[&str] = &[
    "Sender",
    "SyncSender",
    "Receiver",
    "UnboundedSender",
    "UnboundedReceiver",
];

/// The last segment of a path expression.
fn last_ident(e: &Expr) -> Option<String> {
    match e {
        Expr::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
}

/// A single-segment path expression's name (a local).
fn local_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Path(p) if p.path.segments.len() == 1 && p.qself.is_none() => {
            Some(p.path.segments[0].ident.to_string())
        }
        Expr::Reference(r) => local_name(&r.expr),
        Expr::Paren(p) => local_name(&p.expr),
        _ => None,
    }
}

/// Whether TY is `Rc<RefCell<…>>`, `Arc<Mutex<…>>` or a kin.
fn is_shared_interior_type(ty: &syn::Type) -> bool {
    let syn::Type::Path(p) = ty else {
        return false;
    };
    let Some(last) = p.path.segments.last() else {
        return false;
    };
    if !SHARED.contains(&last.ident.to_string().as_str()) {
        return false;
    }
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return false;
    };
    args.args.iter().any(|a| {
        matches!(a, syn::GenericArgument::Type(syn::Type::Path(inner))
            if inner.path.segments.last().is_some_and(|s| INTERIOR.contains(&s.ident.to_string().as_str())))
    })
}

/// The locals of a function that hold an observer: `Rc::new(RefCell::new(…))`, `Arc::new(Mutex::new(…))` and kin, a
/// local typed so, a clone of one, and both ends of a channel.
fn observer_locals(block: &syn::Block) -> std::collections::BTreeSet<String> {
    struct Locals {
        found: std::collections::BTreeSet<String>,
    }
    fn names(p: &syn::Pat, out: &mut Vec<String>) {
        match p {
            syn::Pat::Ident(i) => out.push(i.ident.to_string()),
            syn::Pat::Tuple(t) => t.elems.iter().for_each(|e| names(e, out)),
            syn::Pat::Type(t) => names(&t.pat, out),
            syn::Pat::Reference(r) => names(&r.pat, out),
            _ => {}
        }
    }
    impl Locals {
        fn observer_init(&self, e: &Expr) -> bool {
            match e {
                Expr::Call(c) => {
                    let Expr::Path(f) = &*c.func else {
                        return false;
                    };
                    let segs = &f.path.segments;
                    let last = segs.last().map(|s| s.ident.to_string()).unwrap_or_default();
                    let ty = segs
                        .len()
                        .checked_sub(2)
                        .and_then(|i| segs.iter().nth(i))
                        .map(|s| s.ident.to_string())
                        .unwrap_or_default();
                    if SHARED.contains(&ty.as_str()) && last == "new" {
                        return c.args.first().is_some_and(|a| {
                            matches!(a, Expr::Call(inner) if matches!(&*inner.func, Expr::Path(ip)
                                if ip.path.segments.len() >= 2
                                    && INTERIOR.contains(&ip.path.segments[ip.path.segments.len() - 2].ident.to_string().as_str())))
                        });
                    }
                    if SHARED.contains(&ty.as_str()) && last == "clone" {
                        return c
                            .args
                            .first()
                            .and_then(local_name)
                            .is_some_and(|n| self.found.contains(&n));
                    }
                    false
                }
                Expr::MethodCall(m) if m.method == "clone" => {
                    local_name(&m.receiver).is_some_and(|n| self.found.contains(&n))
                }
                _ => false,
            }
        }
    }
    impl<'ast> Visit<'ast> for Locals {
        fn visit_local(&mut self, l: &'ast syn::Local) {
            let mut bound = Vec::new();
            names(&l.pat, &mut bound);
            let typed = matches!(&l.pat, syn::Pat::Type(t) if is_shared_interior_type(&t.ty));
            let channel = l.init.as_ref().is_some_and(|i| {
                matches!(&*i.expr, Expr::Call(c) if last_ident(&c.func)
                    .is_some_and(|n| CHANNEL_FNS.contains(&n.as_str())))
            });
            let shared = l.init.as_ref().is_some_and(|i| self.observer_init(&i.expr));
            if typed || channel || shared {
                self.found.extend(bound);
            }
            visit::visit_local(self, l);
        }
    }
    let mut l = Locals {
        found: Default::default(),
    };
    // twice, so a clone of a clone made later in the text is found too
    for _ in 0..2 {
        l.visit_block(block);
    }
    l.found
}

/// Whether a signature takes or returns a closure type (`impl Fn…`, `dyn FnMut…`, a parameter bound by `FnOnce`).
fn mentions_fn_trait(sig: &syn::Signature) -> bool {
    struct F(bool);
    impl<'ast> Visit<'ast> for F {
        fn visit_path_segment(&mut self, s: &'ast syn::PathSegment) {
            if s.ident == "Fn" || s.ident == "FnMut" || s.ident == "FnOnce" {
                self.0 = true;
            }
            visit::visit_path_segment(self, s);
        }
    }
    let mut f = F(false);
    f.visit_signature(sig);
    f.0
}

/// The names that make or serve a seccomp listener (`no-listener-outside-owner`).
const LISTENER_NAMES: &[&str] = &[
    "SECCOMP_FILTER_FLAG_NEW_LISTENER",
    "SECCOMP_RET_USER_NOTIF",
    "SECCOMP_IOCTL_NOTIF_RECV",
    "SECCOMP_IOCTL_NOTIF_SEND",
    "SECCOMP_IOCTL_NOTIF_ID_VALID",
    "SECCOMP_IOCTL_NOTIF_SET_FLAGS",
    "SECCOMP_IOCTL_NOTIF_ADDFD",
    "SECCOMP_USER_NOTIF_FLAG_CONTINUE",
    "SECCOMP_ADDFD_FLAG_SEND",
    "SECCOMP_ADDFD_FLAG_SETFD",
];

/// The bounded waits of `stund` and `eykt` (`no-timeout-verdict`): what an awaited call of these names gives is "we
/// stopped waiting", never an answer about the thing waited for.
const TIMEOUT_FNS: &[&str] = &["timeout", "real_timeout"];

/// The blocking waits of a channel with a bound (`std::sync::mpsc`'s, saman's): what they give back is "the bound passed" or
/// "the other end is gone", and only the second says anything of the other end. (A condition variable's `wait_timeout`
/// is not here: its `Err` is a poisoned lock, and its expiry is a flag the waiter reads.)
const BLOCKING_WAITS: &[&str] = &["recv_timeout", "recv_deadline"];

/// Whether E is a bounded wait read in place: `timeout(d, f).await` (or `real_timeout`, by any path), or a call of
/// [`BLOCKING_WAITS`], with parentheses looked through.
fn awaits_timeout(e: &Expr) -> bool {
    match e {
        Expr::Paren(p) => awaits_timeout(&p.expr),
        Expr::MethodCall(m) => BLOCKING_WAITS.contains(&m.method.to_string().as_str()),
        Expr::Call(c) => match &*c.func {
            Expr::Path(p) => p
                .path
                .segments
                .last()
                .is_some_and(|s| BLOCKING_WAITS.contains(&s.ident.to_string().as_str())),
            _ => false,
        },
        Expr::Await(a) => match &*a.base {
            Expr::Call(c) => match &*c.func {
                Expr::Path(p) => p
                    .path
                    .segments
                    .last()
                    .is_some_and(|s| TIMEOUT_FNS.contains(&s.ident.to_string().as_str())),
                _ => false,
            },
            _ => false,
        },
        _ => false,
    }
}

/// Whether CALL makes a `villa::Error` of a kind other than the timeout (`Error::not_found(..)`, `Error::new(Kind::Io, ..)`).
fn is_other_error(call: &syn::ExprCall) -> bool {
    let Expr::Path(p) = &*call.func else {
        return false;
    };
    let segs: Vec<String> = p
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    let [.., ty, last] = segs.as_slice() else {
        return false;
    };
    if ty != "Error" {
        return false;
    }
    // the timeout kind, and a crate's own variant that says only that the wait ran out
    if matches!(last.as_str(), "timeout" | "Timeout" | "Deadline") {
        return false;
    }
    if last == "new"
        && let Some(Expr::Path(k)) = call.args.first()
    {
        // `Kind::Timeout`, and `io::ErrorKind::TimedOut`
        return k
            .path
            .segments
            .last()
            .is_none_or(|s| s.ident != "Timeout" && s.ident != "TimedOut");
    }
    true
}

/// Finds a `villa::Error` of a kind other than the timeout anywhere under the node it visits.
struct OtherError(Option<Span>);

impl<'ast> Visit<'ast> for OtherError {
    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if self.0.is_none() && is_other_error(c) {
            self.0 = Some(c.span());
        }
        visit::visit_expr_call(self, c);
    }
}

/// The span of what turns an expired wait into an answer, if BODY (what runs when the wait ran out) is one: a
/// `villa::Error` of another kind, or a plain value (`false`, `None`, `Some(..)`, `Ok(..)`) as the arm's whole result.
fn timeout_verdict(body: &Expr) -> Option<Span> {
    let mut v = OtherError(None);
    v.visit_expr(body);
    if v.0.is_some() {
        return v.0;
    }
    let mut e = body;
    loop {
        match e {
            Expr::Paren(p) => e = &p.expr,
            Expr::Block(b) => match b.block.stmts.as_slice() {
                [syn::Stmt::Expr(inner, None)] => e = inner,
                _ => return None,
            },
            _ => break,
        }
    }
    match e {
        Expr::Lit(l) if matches!(l.lit, syn::Lit::Bool(_)) => Some(e.span()),
        Expr::Path(p) if p.path.is_ident("None") => Some(e.span()),
        Expr::Call(c) => match &*c.func {
            Expr::Path(p) if p.path.is_ident("Some") || p.path.is_ident("Ok") => Some(e.span()),
            _ => None,
        },
        _ => None,
    }
}

/// The clock reads that a deadline check compares (`no-timeout-verdict`): the real clock's `now` and `instant`, and an
/// instant's `elapsed`.
const CLOCK_READS: &[&str] = &["real_now", "real_instant", "elapsed"];

/// Finds a clock read ([`CLOCK_READS`]) under the node it visits.
struct ReadsClock(bool);

impl<'ast> Visit<'ast> for ReadsClock {
    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if let Expr::Path(p) = &*c.func
            && p.path
                .segments
                .last()
                .is_some_and(|s| CLOCK_READS.contains(&s.ident.to_string().as_str()))
        {
            self.0 = true;
        }
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        if CLOCK_READS.contains(&m.method.to_string().as_str()) {
            self.0 = true;
        }
        visit::visit_expr_method_call(self, m);
    }
}

/// Whether COND says that a time has passed: a comparison with a clock read on one side (`real_now() >= deadline`,
/// `begun.elapsed() > LIMIT`), alone or as a term of `&&` and `||`.
fn is_deadline_check(cond: &Expr) -> bool {
    match cond {
        Expr::Paren(p) => is_deadline_check(&p.expr),
        Expr::Binary(b) => match b.op {
            syn::BinOp::Ge(_) | syn::BinOp::Gt(_) | syn::BinOp::Le(_) | syn::BinOp::Lt(_) => {
                let mut v = ReadsClock(false);
                v.visit_expr(&b.left);
                v.visit_expr(&b.right);
                v.0
            }
            syn::BinOp::And(_) | syn::BinOp::Or(_) => {
                is_deadline_check(&b.left) || is_deadline_check(&b.right)
            }
            _ => false,
        },
        _ => false,
    }
}

/// The span of the verdict that a `return` as the last statement of BODY (what runs once a deadline has passed) makes
/// of the time that passed, or none.
fn deadline_verdict(body: &Expr) -> Option<Span> {
    let Expr::Block(b) = body else {
        return match body {
            Expr::Return(r) => timeout_verdict(r.expr.as_deref()?),
            _ => None,
        };
    };
    match b.block.stmts.last()? {
        syn::Stmt::Expr(Expr::Return(r), _) => timeout_verdict(r.expr.as_deref()?),
        _ => None,
    }
}

/// Whether E is a closure whose body is a `panic!`.
fn panics(e: &Expr) -> bool {
    let Expr::Closure(c) = e else {
        return false;
    };
    match &*c.body {
        Expr::Macro(m) => m.mac.path.is_ident("panic"),
        Expr::Block(b) => match b.block.stmts.as_slice() {
            [syn::Stmt::Macro(m)] => m.mac.path.is_ident("panic"),
            [syn::Stmt::Expr(Expr::Macro(m), _)] => m.mac.path.is_ident("panic"),
            _ => false,
        },
        _ => false,
    }
}

/// Whether PAT is `Err(..)` of the expiry: not `Err(Disconnected)`, which is the other end's own end (liveness).
fn is_err_pat(pat: &syn::Pat) -> bool {
    let syn::Pat::TupleStruct(t) = pat else {
        return false;
    };
    t.path.is_ident("Err")
        && !t.elems.iter().any(|e| {
            matches!(e, syn::Pat::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Disconnected"))
        })
}

pub fn scan(file: &syn::File, rules: &Rules) -> Vec<Hit> {
    let mut aliases = Aliases::default();
    aliases.collect(file);
    let mut v = Scanner {
        rules,
        aliases: &aliases,
        hits: Vec::new(),
        observers: Vec::new(),
        token_fns: Vec::new(),
        tokens: Vec::new(),
    };
    v.visit_file(file);
    v.hits
}

fn line(span: Span) -> usize {
    span.start().line
}

/// The file's names for paths: `use a::b::C as D` → D = a::b::C, `type T = a::B` → T = a::B, plus the glob
/// prefixes; `type R<T> = Result<T, String>`'s own type, for the string-error rule.
#[derive(Default)]
pub(super) struct Aliases {
    names: BTreeMap<String, Vec<String>>,
    globs: Vec<Vec<String>>,
    types: BTreeMap<String, syn::Type>,
    /// The last segment of every name a `use` brings in, a `_` rename's included (a trait brought in for its methods).
    imported: std::collections::BTreeSet<String>,
}

impl Aliases {
    pub(super) fn collect(&mut self, file: &syn::File) {
        // twice, so a `use` through an earlier alias (`use std::process; use process::Command as C;`) resolves
        for _ in 0..2 {
            let mut c = Collect { a: self };
            c.visit_file(file);
        }
    }

    pub(super) fn resolve(&self, segs: &[String]) -> Vec<Vec<String>> {
        let Some(first) = segs.first() else {
            return Vec::new();
        };
        if let Some(full) = self.names.get(first) {
            let mut p = full.clone();
            p.extend_from_slice(&segs[1..]);
            return vec![p];
        }
        let mut out = vec![segs.to_vec()];
        for g in &self.globs {
            let mut p = g.clone();
            p.extend_from_slice(segs);
            out.push(p);
        }
        out
    }

    fn add_use(&mut self, prefix: &mut Vec<String>, tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(p) => {
                prefix.push(p.ident.to_string());
                self.add_use(prefix, &p.tree);
                prefix.pop();
            }
            syn::UseTree::Name(n) => {
                let name = n.ident.to_string();
                if name == "self" {
                    if let Some(last) = prefix.last().cloned() {
                        let full = self.absolute(prefix);
                        self.names.insert(last, full);
                    }
                } else {
                    prefix.push(name.clone());
                    let full = self.absolute(prefix);
                    prefix.pop();
                    self.imported.insert(name.clone());
                    self.names.insert(name, full);
                }
            }
            syn::UseTree::Rename(r) => {
                self.imported.insert(r.ident.to_string());
                prefix.push(r.ident.to_string());
                let full = self.absolute(prefix);
                prefix.pop();
                let name = r.rename.to_string();
                if name != "_" {
                    self.names.insert(name, full);
                }
            }
            syn::UseTree::Glob(_) => {
                let full = self.absolute(prefix);
                if !self.globs.contains(&full) {
                    self.globs.push(full);
                }
            }
            syn::UseTree::Group(g) => {
                for t in &g.items {
                    self.add_use(prefix, t);
                }
            }
        }
    }

    /// PREFIX with its first segment resolved through an alias seen so far.
    fn absolute(&self, prefix: &[String]) -> Vec<String> {
        match prefix.first().and_then(|f| self.names.get(f)) {
            // (an alias naming itself, `use foo::foo`, stays as written)
            Some(full) if full.first() != prefix.first() => {
                let mut p = full.clone();
                p.extend_from_slice(&prefix[1..]);
                p
            }
            _ => prefix.to_vec(),
        }
    }
}

struct Collect<'a> {
    a: &'a mut Aliases,
}

impl<'ast> Visit<'ast> for Collect<'_> {
    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        let mut prefix = Vec::new();
        self.a.add_use(&mut prefix, &u.tree);
    }

    fn visit_item_type(&mut self, t: &'ast syn::ItemType) {
        let name = t.ident.to_string();
        if let syn::Type::Path(p) = &*t.ty {
            let segs = segments(&p.path);
            if let Some(full) = self.a.resolve(&segs).into_iter().next() {
                self.a.names.insert(name.clone(), full);
            }
        }
        self.a.types.insert(name, (*t.ty).clone());
        visit::visit_item_type(self, t);
    }
}

pub(super) fn segments(p: &syn::Path) -> Vec<String> {
    p.segments.iter().map(|s| s.ident.to_string()).collect()
}

struct Scanner<'a> {
    rules: &'a Rules,
    aliases: &'a Aliases,
    hits: Vec<Hit>,
    /// The observer locals of each function being visited, innermost last.
    observers: Vec<std::collections::BTreeSet<String>>,
    /// Whether each function being visited takes the blocking token (`&saman::Blocking`), innermost last: its closures
    /// are its own; a function inside it is not.
    token_fns: Vec<bool>,
    /// The names that hold the token where the scan is: the parameters of the functions and closures around it.
    tokens: Vec<String>,
}

/// The waits of a `Drop` body (`join-in-drop`): a thread's `.join()` with no argument, and a `blocking_send`.
struct WaitsInDrop(Vec<(Span, &'static str)>);

impl<'ast> Visit<'ast> for WaitsInDrop {
    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        if m.method == "join" && m.args.is_empty() {
            self.0.push((m.method.span(), ".join()"));
        } else if m.method == "blocking_send" {
            self.0.push((m.method.span(), ".blocking_send(..)"));
        }
        visit::visit_expr_method_call(self, m);
    }
}

/// The calls that start a runtime on the calling thread and run a future to its end there (`no-runtime-under-token`).
const RUNTIME_STARTS: &[&str] = &["block_on", "block_on_current", "block_on_paused"];

/// Whether a call written as FULL (through the file's `use`s) is the API PATTERN names (`[concurrency.opens]`): the
/// segments agree from the end, and the last one of the pattern may end in `*`. A path with no crate in front of it
/// (`Store::spawn` inside its own crate) is a tail of the pattern.
fn names_open(pattern: &str, full: &[String]) -> bool {
    let pat: Vec<&str> = pattern.split("::").collect();
    let agrees = |f: &[String], p: &[&str]| {
        f.len() == p.len()
            && f.iter().zip(p).enumerate().all(|(i, (a, b))| {
                if i + 1 == p.len()
                    && let Some(stem) = b.strip_suffix('*')
                {
                    a.starts_with(stem)
                } else {
                    a == b
                }
            })
    };
    if full.len() >= pat.len() {
        agrees(&full[full.len() - pat.len()..], &pat)
    } else {
        full.len() >= 2 && agrees(full, &pat[pat.len() - full.len()..])
    }
}

/// The opens in a lazy initializer's body (`no-lazy-open`): a call of an API of `[concurrency.opens]`.
struct OpensIn<'a> {
    aliases: &'a Aliases,
    opens: &'a [String],
    found: Vec<(Span, String)>,
}

impl<'ast> Visit<'ast> for OpensIn<'_> {
    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if let Expr::Path(p) = &*c.func {
            for full in self.aliases.resolve(&segments(&p.path)) {
                if self.opens.iter().any(|o| names_open(o, &full)) {
                    self.found.push((p.path.span(), full.join("::")));
                    break;
                }
            }
        }
        visit::visit_expr_call(self, c);
    }
}

/// The calls of a `Drop` body that make a token or block (`no-token-in-drop`): `saman::entry`, a runtime start,
/// `Blocking::new` and `Blocking::test`, `JoinHandle::join`. `saman::unwinding` is the one form a drop may call.
struct TokenInDrop<'a> {
    aliases: &'a Aliases,
    found: Vec<(Span, String)>,
}

impl TokenInDrop<'_> {
    /// The name FULL is written under, when it makes a token or blocks.
    fn names(full: &[String]) -> bool {
        let last = full.last().map(String::as_str).unwrap_or_default();
        let before = full
            .len()
            .checked_sub(2)
            .and_then(|i| full.get(i))
            .map(String::as_str);
        (last == "entry" && before == Some("saman"))
            || RUNTIME_STARTS.contains(&last)
            || (before == Some("Blocking") && matches!(last, "new" | "test"))
            || (before == Some("JoinHandle") && last == "join")
    }
}

impl<'ast> Visit<'ast> for TokenInDrop<'_> {
    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if let Expr::Path(p) = &*c.func
            && let Some(full) = self
                .aliases
                .resolve(&segments(&p.path))
                .into_iter()
                .find(|f| Self::names(f))
        {
            self.found.push((p.path.span(), full.join("::")));
        }
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        if m.method == "block_on" {
            self.found.push((m.method.span(), ".block_on(..)".into()));
        }
        visit::visit_expr_method_call(self, m);
    }
}

/// The calls of a statement that pass the blocking token (`no-guard-across-token`). A closure is not entered: it runs
/// elsewhere or later, and its own token is its own.
/// The guards alive change as the statement runs, in source order: `drop(g)` ends one (not inside an `if` or a `match`,
/// where it may not run), and `g = saman::lock(..)` takes one again (a loop that lets go to wait and takes it back).
struct TokenCalls<'a> {
    tokens: &'a [String],
    aliases: &'a Aliases,
    helpers: &'a std::collections::BTreeSet<String>,
    /// The names of the guards alive now.
    held: Vec<String>,
    /// How many `if` and `match` the visit is inside.
    branch: usize,
    found: Vec<(Span, String)>,
}

impl TokenCalls<'_> {
    fn pass(&mut self, span: Span, args: &syn::punctuated::Punctuated<Expr, syn::Token![,]>) {
        if !self.held.is_empty() && args.iter().any(|a| passes_token(a, self.tokens)) {
            self.found.push((span, self.held.join("`, `")));
        }
    }
}

impl<'ast> Visit<'ast> for TokenCalls<'_> {
    fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}

    fn visit_expr_if(&mut self, i: &'ast syn::ExprIf) {
        self.branch += 1;
        visit::visit_expr_if(self, i);
        self.branch -= 1;
    }

    fn visit_expr_match(&mut self, m: &'ast syn::ExprMatch) {
        self.branch += 1;
        visit::visit_expr_match(self, m);
        self.branch -= 1;
    }

    fn visit_expr_assign(&mut self, a: &'ast syn::ExprAssign) {
        visit::visit_expr_assign(self, a);
        if let Expr::Path(left) = &*a.left
            && let Some(name) = left.path.get_ident()
            && makes_guard(self.aliases, self.helpers, &a.right)
            && !self.held.iter().any(|h| name == h)
        {
            self.held.push(name.to_string());
        }
    }

    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if let Expr::Path(f) = &*c.func
            && f.path.segments.last().is_some_and(|s| s.ident == "drop")
            && let Some(Expr::Path(arg)) = c.args.first()
            && let Some(name) = arg.path.get_ident()
            && self.held.iter().any(|h| name == h)
        {
            if self.branch == 0 {
                self.held.retain(|h| name != h);
            }
            return;
        }
        self.pass(c.span(), &c.args);
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        self.pass(m.method.span(), &m.args);
        visit::visit_expr_method_call(self, m);
    }
}

/// Whether E makes a guard: `saman::lock(..)` (written so, or through the file's `use`), or a call of one of HELPERS (a
/// function or a method of the crate that gives back a `MutexGuard`).
fn makes_guard(aliases: &Aliases, helpers: &std::collections::BTreeSet<String>, e: &Expr) -> bool {
    match e {
        Expr::Call(c) => {
            let Expr::Path(p) = &*c.func else {
                return false;
            };
            p.path
                .segments
                .last()
                .is_some_and(|s| helpers.contains(&s.ident.to_string()))
                || aliases.resolve(&segments(&p.path)).iter().any(|full| {
                    full.len() >= 2
                        && full.last().is_some_and(|l| l == "lock")
                        && full.get(full.len() - 2).is_some_and(|s| s == "saman")
                })
        }
        Expr::MethodCall(m) => {
            helpers.contains(&m.method.to_string()) && !is_std_io_handle(&m.receiver)
        }
        _ => false,
    }
}

/// Whether E, the receiver of a call, is or holds a guard as a temporary: a guard maker (see [`makes_guard`]), or a call,
/// field, deref, reference or `?` on one.
fn holds_guard(aliases: &Aliases, helpers: &std::collections::BTreeSet<String>, e: &Expr) -> bool {
    if makes_guard(aliases, helpers, e) {
        return true;
    }
    match e {
        Expr::MethodCall(m) => holds_guard(aliases, helpers, &m.receiver),
        Expr::Field(f) => holds_guard(aliases, helpers, &f.base),
        Expr::Paren(p) => holds_guard(aliases, helpers, &p.expr),
        Expr::Reference(r) => holds_guard(aliases, helpers, &r.expr),
        Expr::Unary(u) => holds_guard(aliases, helpers, &u.expr),
        Expr::Try(t) => holds_guard(aliases, helpers, &t.expr),
        _ => false,
    }
}

/// Whether E is `std::io::stdin()`, `stdout()` or `stderr()`: its `.lock()` is a stream's lock, not a helper's guard.
fn is_std_io_handle(e: &Expr) -> bool {
    let Expr::Call(c) = e else {
        return false;
    };
    let Expr::Path(p) = &*c.func else {
        return false;
    };
    p.path
        .segments
        .last()
        .is_some_and(|s| matches!(s.ident.to_string().as_str(), "stdin" | "stdout" | "stderr"))
}

/// The names of the functions and methods of FILE whose return type is a `MutexGuard` (`std::sync`'s, written as the
/// last segment of a path).
pub fn guard_helpers(file: &syn::File) -> Vec<String> {
    struct Helpers(Vec<String>);
    impl Helpers {
        fn note(&mut self, sig: &syn::Signature) {
            if let syn::ReturnType::Type(_, ty) = &sig.output
                && let syn::Type::Path(p) = &**ty
                && p.path
                    .segments
                    .last()
                    .is_some_and(|s| s.ident == "MutexGuard")
            {
                self.0.push(sig.ident.to_string());
            }
        }
    }
    impl<'ast> Visit<'ast> for Helpers {
        fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
            self.note(&f.sig);
            visit::visit_item_fn(self, f);
        }
        fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
            self.note(&f.sig);
            visit::visit_impl_item_fn(self, f);
        }
    }
    let mut found = Helpers(Vec::new());
    found.visit_file(file);
    found.0
}

/// annall's functions that start the process's log.
const LOG_STARTS: &[&str] = &[
    "annall::init",
    "annall::daily::init",
    "annall::daily::init_named",
];

/// Whether FILE calls one of annall's functions that start the process's log (`no-bare-exit`), by any name a `use`
/// gives it.
pub fn starts_log(file: &syn::File) -> bool {
    struct Starts<'a>(&'a Aliases, bool);
    impl<'ast> Visit<'ast> for Starts<'_> {
        fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
            if let Expr::Path(p) = &*c.func {
                let named = self.0.resolve(&segments(&p.path));
                self.1 |= named
                    .iter()
                    .any(|full| LOG_STARTS.contains(&full.join("::").as_str()));
            }
            visit::visit_expr_call(self, c);
        }
    }
    let mut aliases = Aliases::default();
    aliases.collect(file);
    let mut v = Starts(&aliases, false);
    v.visit_file(file);
    v.1
}

/// Whether E is one of TOKENS (the token's names in scope), as it is passed: `b`, `&b`, `&*b`.
fn passes_token(e: &Expr, tokens: &[String]) -> bool {
    match e {
        Expr::Reference(r) => passes_token(&r.expr, tokens),
        Expr::Unary(u) => passes_token(&u.expr, tokens),
        Expr::Paren(p) => passes_token(&p.expr, tokens),
        Expr::Path(p) => p
            .path
            .get_ident()
            .is_some_and(|i| tokens.iter().any(|t| i == t)),
        _ => false,
    }
}

/// Whether NAME is one the fixer gives the token: `b`, `b2`, `b3`, … with or without a leading `_`.
fn is_token_name(name: &str) -> bool {
    let name = name.strip_prefix('_').unwrap_or(name);
    name.strip_prefix('b')
        .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
}

/// The names of SIG's parameters that hold the token.
fn token_params(sig: &syn::Signature) -> Vec<String> {
    sig.inputs
        .iter()
        .filter_map(|a| {
            let syn::FnArg::Typed(t) = a else {
                return None;
            };
            let syn::Pat::Ident(name) = &*t.pat else {
                return None;
            };
            let mut ty = &*t.ty;
            while let syn::Type::Reference(r) = ty {
                ty = &r.elem;
            }
            matches!(ty, syn::Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Blocking"))
                .then(|| name.ident.to_string())
        })
        .collect()
}

/// Whether SIG takes the blocking token: a parameter whose type is `Blocking` (`&saman::Blocking`, `&Blocking`).
fn takes_token(sig: &syn::Signature) -> bool {
    sig.inputs.iter().any(|a| {
        let syn::FnArg::Typed(t) = a else {
            return false;
        };
        let mut ty = &*t.ty;
        while let syn::Type::Reference(r) = ty {
            ty = &r.elem;
        }
        matches!(ty, syn::Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Blocking"))
    })
}

impl Scanner<'_> {
    /// The ui-reactivity rule RULE's standard id, when the file is in its reach.
    fn reactive_rule(&self, rule: &str) -> Option<String> {
        if self.rules.reactive {
            self.rule(rule)
        } else {
            None
        }
    }

    /// `no-dependency-list-api`: a public hook-shaped function: `create_signal`; `use_*`, `*_effect` or `memo*` taking or
    /// returning a closure; `signal*` taking a closure or returning a pair; anything with a `deps` parameter.
    fn check_dependency_api(&mut self, vis: &syn::Visibility, sig: &syn::Signature) {
        if !matches!(vis, syn::Visibility::Public(_)) {
            return;
        }
        let Some(id) = self.reactive_rule("no-dependency-list-api") else {
            return;
        };
        let name = sig.ident.to_string();
        let closure = mentions_fn_trait(sig);
        let pair = matches!(&sig.output, syn::ReturnType::Type(_, t) if matches!(**t, syn::Type::Tuple(_)));
        let deps = sig.inputs.iter().any(|a| {
            matches!(a, syn::FnArg::Typed(t) if matches!(&*t.pat, syn::Pat::Ident(i) if i.ident == "deps"))
        });
        let hook = name == "create_signal"
            || deps
            || ((name.starts_with("use_")
                || name.ends_with("_effect")
                || name.starts_with("memo"))
                && closure)
            || (name.starts_with("signal") && (closure || pair));
        if hook {
            self.hit(
                sig.ident.span(),
                &id,
                "no-dependency-list-api",
                format!("`{name}` is a hook, signal or dependency-list API: UI state is a tafl State and derived values are formulas (`move |r| …`)"),
            );
        }
    }

    /// `no-ui-observer`: a closure given to a formula or registered as a callback that captures an observer local.
    fn check_sink(&mut self, name: &str, args: &Punctuated<Expr, Token![,]>) {
        if !(REACTIVE_SINKS.contains(&name) || name.starts_with("on_")) {
            return;
        }
        let Some(id) = self.reactive_rule("no-ui-observer") else {
            return;
        };
        let Some(observers) = self.observers.last() else {
            return;
        };
        if observers.is_empty() {
            return;
        }
        struct Uses<'s> {
            observers: &'s std::collections::BTreeSet<String>,
            used: Option<String>,
        }
        impl<'ast> Visit<'ast> for Uses<'_> {
            fn visit_expr_path(&mut self, p: &'ast syn::ExprPath) {
                if p.path.segments.len() == 1 {
                    let n = p.path.segments[0].ident.to_string();
                    if self.used.is_none() && self.observers.contains(&n) {
                        self.used = Some(n);
                    }
                }
                visit::visit_expr_path(self, p);
            }
        }
        let mut found = Vec::new();
        for a in args {
            if let Expr::Closure(c) = a {
                let mut u = Uses {
                    observers,
                    used: None,
                };
                u.visit_expr(&c.body);
                if let Some(n) = u.used {
                    found.push((c.span(), n));
                }
            }
        }
        for (span, n) in found {
            self.hit(
                span,
                &id,
                "no-ui-observer",
                format!("a closure given to `{name}` captures `{n}`, a shared cell, lock or channel: UI state is a tafl State, read through `&Rd`"),
            );
        }
    }

    /// `no-ui-observer`: a channel held as a state cell's value.
    fn check_channel_state(&mut self, t: &syn::TypePath) {
        let Some(last) = t.path.segments.last() else {
            return;
        };
        if last.ident != "State" && last.ident != "Formula" {
            return;
        }
        let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
            return;
        };
        let channel = args.args.iter().any(|a| {
            matches!(a, syn::GenericArgument::Type(syn::Type::Path(p))
                if p.path.segments.last().is_some_and(|s| CHANNEL_ENDS.contains(&s.ident.to_string().as_str())))
        });
        if channel && let Some(id) = self.reactive_rule("no-ui-observer") {
            self.hit(
                t.span(),
                &id,
                "no-ui-observer",
                "a channel held as UI state: state is a value in a tafl State, and work comes back through saman's UiQueue".into(),
            );
        }
    }

    fn hit(&mut self, span: Span, id: &str, rule: &str, message: String) {
        self.hits.push(Hit {
            line: line(span),
            id: id.to_string(),
            rule: rule.to_string(),
            message,
        });
    }

    /// A hex number given to something named for a colour (`const BG_COLOUR: u32 = 0x1e1f25`, `Style { color: 0xff8800 }`).
    fn check_named_colour(&mut self, name: &str, value: &Expr) {
        if names_colour(name)
            && is_hex_colour_int(value)
            && let Some(id) = self.rule("no-colour-literal")
        {
            self.hit(
                value.span(),
                &id,
                "no-colour-literal",
                format!("`{name}` is a colour given as a hex number: colours come from the kit's tokens (themes/)"),
            );
        }
    }

    fn rule(&self, rule: &str) -> Option<String> {
        self.rules.scan.get(rule).cloned()
    }

    /// `no-timeout-verdict`: a wait that ran out says only that we stopped waiting. The code that takes the result of a
    /// `timeout(..).await` in place may retry, wait again, pass the expiry on or make the timeout error; it never turns
    /// the expiry into another error, a flag or an absent value (liveness comes from a beat or an exit). The same holds
    /// for a deadline that code keeps itself: an `if` or a match guard that compares a clock read, whose `return` makes
    /// another error, a flag or an absent value of the time that passed.
    fn check_timeout_verdict(&mut self, e: &Expr) {
        let Some(id) = self.rule("no-timeout-verdict") else {
            return;
        };
        let mut found: Vec<Span> = Vec::new();
        match e {
            Expr::Match(m) => {
                for arm in &m.arms {
                    if awaits_timeout(&m.expr) && is_err_pat(&arm.pat) {
                        found.extend(timeout_verdict(&arm.body));
                    }
                    // a guard that reads the clock: the time that passed is the arm's reason
                    if arm
                        .guard
                        .as_ref()
                        .is_some_and(|(_, g)| is_deadline_check(g))
                    {
                        found.extend(deadline_verdict(&arm.body));
                    }
                }
            }
            Expr::If(i) => {
                if is_deadline_check(&i.cond) {
                    let body = Expr::Block(syn::ExprBlock {
                        attrs: Vec::new(),
                        label: None,
                        block: i.then_branch.clone(),
                    });
                    found.extend(deadline_verdict(&body));
                }
                if let Expr::Let(l) = &*i.cond
                    && awaits_timeout(&l.expr)
                {
                    if is_err_pat(&l.pat) {
                        let body = Expr::Block(syn::ExprBlock {
                            attrs: Vec::new(),
                            label: None,
                            block: i.then_branch.clone(),
                        });
                        found.extend(timeout_verdict(&body));
                    } else if let Some((_, other)) = &i.else_branch {
                        found.extend(timeout_verdict(other));
                    }
                }
            }
            Expr::MethodCall(m) if awaits_timeout(&m.receiver) => {
                let name = m.method.to_string();
                match name.as_str() {
                    // a closure that panics is a hang guard: the test fails loudly, nothing is answered
                    "unwrap_or_else" if m.args.first().is_some_and(panics) => {}
                    "ok" | "is_err" | "is_ok" | "unwrap_or" | "unwrap_or_default"
                    | "unwrap_or_else" | "map_or" | "map_or_else" => found.push(m.method.span()),
                    "map_err" => {
                        if let Some(arg) = m.args.first() {
                            let mut v = OtherError(None);
                            v.visit_expr(arg);
                            found.extend(v.0);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        for span in found {
            self.hit(
                span,
                &id,
                "no-timeout-verdict",
                "an expired wait is turned into an answer: it says only that we stopped waiting; read the supervisor's beat or the exit, or pass the timeout on".into(),
            );
        }
    }

    /// `no-lazy-open`: INIT, the closure a lazy cell runs on its first use, opens something: the owner opens at its
    /// start, before it serves.
    fn check_lazy_init(&mut self, how: &str, init: &Expr) {
        let Some(id) = self.rule("no-lazy-open") else {
            return;
        };
        if !matches!(init, Expr::Closure(_)) {
            return;
        }
        let mut found = OpensIn {
            aliases: self.aliases,
            opens: &self.rules.opens,
            found: Vec::new(),
        };
        found.visit_expr(init);
        for (span, what) in found.found {
            self.hit(
                span,
                &id,
                "no-lazy-open",
                format!(
                    "`{what}` opens a resource in the closure of `{how}`: its latency and failure land in the first request, \
                     and two first users race. The owner opens at its start, before it serves"
                ),
            );
        }
    }

    /// `LazyLock::new(|| ..)` and its kin.
    fn check_lazy_call(&mut self, c: &syn::ExprCall) {
        let Expr::Path(p) = &*c.func else {
            return;
        };
        let segs = segments(&p.path);
        let [.., ty, new] = segs.as_slice() else {
            return;
        };
        if new == "new"
            && matches!(ty.as_str(), "LazyLock" | "Lazy" | "LazyCell")
            && let Some(init) = c.args.first()
        {
            self.check_lazy_init(&format!("{ty}::new"), init);
        }
    }

    /// `no-guard-across-token`: a call that passes the token while a `saman::lock` guard of BLK is alive.
    fn check_guards(&mut self, blk: &syn::Block) {
        let Some(id) = self.rule("no-guard-across-token") else {
            return;
        };
        let rules = self.rules;
        // the names of the guards alive at this statement, in this block (a guard of an inner block ends with it)
        let mut held: Vec<String> = Vec::new();
        for stmt in &blk.stmts {
            if let syn::Stmt::Local(l) = stmt
                && let syn::Pat::Ident(name) = &l.pat
                && let Some(init) = &l.init
                && makes_guard(self.aliases, &rules.guard_helpers, &init.expr)
            {
                held.push(name.ident.to_string());
                continue;
            }
            if held.is_empty() {
                continue;
            }
            let mut calls = TokenCalls {
                tokens: &self.tokens,
                aliases: self.aliases,
                helpers: &rules.guard_helpers,
                held,
                branch: 0,
                found: Vec::new(),
            };
            calls.visit_stmt(stmt);
            held = calls.held;
            for (span, guards) in calls.found {
                self.hit(
                    span,
                    &id,
                    "no-guard-across-token",
                    format!(
                        "a call that takes the token while the `saman::lock` guard `{guards}` is alive: every taker of the lock \
                         waits for this step. End the guard first (`drop`, or an inner block), run the step, take the lock again"
                    ),
                );
            }
        }
    }

    /// `no-runtime-under-token`: NAME, a call that starts a runtime on this thread, in a function that takes the token.
    fn check_runtime_start(&mut self, span: Span, name: &str) {
        if RUNTIME_STARTS.contains(&name)
            && self.token_fns.last().copied().unwrap_or(false)
            && let Some(id) = self.rule("no-runtime-under-token")
        {
            self.hit(
                span,
                &id,
                "no-runtime-under-token",
                format!(
                    "`{name}` in a function that takes the token starts a runtime on its caller's thread, which panics \
                     under a `block_on`: its async work goes through `saman::apart` (a pool the function holds is \
                     driven with `Executor::drive`)"
                ),
            );
        }
    }

    /// `no-listener-outside-owner`: the names of a seccomp listener (the flag that makes one, the answer that notifies
    /// it, its ioctls and answer flags, and `pidfd_getfd` of rustix) are njosn's alone. A filter that has no listener
    /// (`SECCOMP_SET_MODE_FILTER`, an `ERRNO` answer) uses none of them.
    fn check_listener_path(&mut self, path: &syn::Path) {
        let Some(last) = path.segments.last() else {
            return;
        };
        let name = last.ident.to_string();
        let listener = LISTENER_NAMES.contains(&name.as_str())
            || (name == "pidfd_getfd" && path.segments.iter().any(|s| s.ident == "rustix"));
        if listener && let Some(id) = self.rule("no-listener-outside-owner") {
            self.hit(
                path.span(),
                &id,
                "no-listener-outside-owner",
                format!("`{name}` is a seccomp listener's: it is njosn's alone"),
            );
        }
    }

    /// A path in an expression: a disallowed method, or a path under a disallowed type.
    fn check_path(&mut self, path: &syn::Path) {
        self.check_listener_path(path);
        let segs = segments(path);
        for full in self.aliases.resolve(&segs) {
            self.check_key(path.span(), &full);
            self.check_prim(path.span(), &full);
            let joined = full.join("::");
            // `no-subscriber-init`: a subscriber is built and installed only by annall (tests take one from
            // `annall::daily::subscriber_to`)
            if (full.first().map(String::as_str) == Some("tracing_subscriber")
                || joined == "tracing::subscriber::set_global_default")
                && let Some(id) = self.rule("no-subscriber-init")
            {
                self.hit(
                    path.span(),
                    &id,
                    "no-subscriber-init",
                    format!("`{joined}` sets up logging: the one subscriber is annall's"),
                );
                return;
            }
            // `no-bare-exit`: a process that started the log ends through `annall::end`, which writes the queued
            // lines first
            if self.rules.starts_log
                && joined == "std::process::exit"
                && let Some(id) = self.rule("no-bare-exit")
            {
                self.hit(
                    path.span(),
                    &id,
                    "no-bare-exit",
                    "`std::process::exit` in a crate that starts the log loses the queued lines: end through `annall::end`"
                        .into(),
                );
                return;
            }
            if let Some((id, owner)) = self.rules.methods.get(&joined) {
                let (id, owner) = (id.clone(), owner.clone());
                self.hit(
                    path.span(),
                    &id,
                    "disallowed-path",
                    format!("`{joined}` is reached only through `{owner}`"),
                );
                return;
            }
            if self.check_type_prefix(path.span(), &full) {
                return;
            }
        }
    }

    /// A path into skel's raw key events (`no-raw-key-event`): only lykill reads them.
    fn check_key(&mut self, span: Span, full: &[String]) {
        let Some(id) = self.rule("no-raw-key-event") else {
            return;
        };
        if full.first().map(String::as_str) != Some("skel") {
            return;
        }
        let raw = full.iter().enumerate().skip(1).any(|(i, s)| {
            KEY_TYPES.contains(&s.as_str()) || (s == "Key" && full[i - 1] == "Event")
        });
        if raw {
            self.hit(
                span,
                &id,
                "no-raw-key-event",
                format!(
                    "`{}` is skel's raw key event: keys are read through lykill's Keymap",
                    full.join("::")
                ),
            );
        }
    }

    /// A glitnir `Prim` built outside the lists-views owner (`prim-outside-owner`): one of its variants named in an
    /// expression. The type alone (a signature's `&[Prim]`) is not a build.
    fn check_prim(&mut self, span: Span, full: &[String]) {
        let Some(id) = self.rule("prim-outside-owner") else {
            return;
        };
        if full.first().map(String::as_str) != Some("glitnir") {
            return;
        }
        let built = full
            .iter()
            .position(|s| s == "Prim")
            .is_some_and(|i| i + 1 < full.len());
        if built {
            self.hit(
                span,
                &id,
                "prim-outside-owner",
                format!(
                    "`{}` builds a drawing primitive: views reach the screen through the list and view layer",
                    full.join("::")
                ),
            );
        }
    }

    fn check_pat_path(&mut self, path: &syn::Path) {
        for full in self.aliases.resolve(&segments(path)) {
            self.check_key(path.span(), &full);
        }
    }

    fn check_type_prefix(&mut self, span: Span, full: &[String]) -> bool {
        for n in (1..=full.len()).rev() {
            let joined = full[..n].join("::");
            if let Some((id, owner)) = self.rules.types.get(&joined) {
                let (id, owner) = (id.clone(), owner.clone());
                self.hit(
                    span,
                    &id,
                    "disallowed-type",
                    format!("the type `{joined}` is used only through `{owner}`"),
                );
                return true;
            }
        }
        false
    }

    /// Whether TY is a `Result` whose error is a string (directly, or through a `type` alias in this file).
    fn is_string_result(&self, ty: &syn::Type, depth: u8) -> bool {
        let syn::Type::Path(p) = ty else {
            return false;
        };
        let Some(last) = p.path.segments.last() else {
            return false;
        };
        let name = last.ident.to_string();
        if depth < 4
            && p.path.segments.len() == 1
            && let Some(aliased) = self.aliases.types.get(&name)
        {
            return self.is_string_result(aliased, depth + 1);
        }
        let resolved = self
            .aliases
            .resolve(&segments(&p.path))
            .into_iter()
            .next()
            .unwrap_or_default();
        if resolved.last().map(String::as_str) != Some("Result") {
            return false;
        }
        let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
            return false;
        };
        let types: Vec<&syn::Type> = args
            .args
            .iter()
            .filter_map(|a| match a {
                syn::GenericArgument::Type(t) => Some(t),
                _ => None,
            })
            .collect();
        types.len() == 2 && self.is_string(types[1])
    }

    fn is_string(&self, ty: &syn::Type) -> bool {
        match ty {
            syn::Type::Reference(r) => self.is_string(&r.elem),
            syn::Type::Path(p) => {
                let full = self.aliases.resolve(&segments(&p.path));
                full.iter()
                    .any(|f| matches!(f.last().map(String::as_str), Some("String" | "str")))
            }
            _ => false,
        }
    }

    fn check_fn(&mut self, vis: &syn::Visibility, sig: &syn::Signature) {
        // `no-calendar-math`: the calendar (days and civil dates, leap years, RFC 3339) is stund's
        let name = sig.ident.to_string();
        if CALENDAR_FNS.contains(&name.as_str())
            && let Some(id) = self.rule("no-calendar-math")
        {
            self.hit(
                sig.ident.span(),
                &id,
                "no-calendar-math",
                format!("`{name}` is calendar arithmetic: it is stund's (`stund::calendar`)"),
            );
        }
        let Some(id) = self.rule("no-string-error") else {
            return;
        };
        if !matches!(vis, syn::Visibility::Public(_)) {
            return;
        }
        if let syn::ReturnType::Type(_, ty) = &sig.output
            && self.is_string_result(ty, 0)
        {
            self.hit(
                sig.ident.span(),
                &id,
                "no-string-error",
                format!(
                    "`{}` returns a string error: return villa's Error (a kind and the user's sentence)",
                    sig.ident
                ),
            );
        }
    }

    fn check_secret(&mut self, ident: &syn::Ident, attrs: &[syn::Attribute], all_secret: bool) {
        let Some(id) = self.rule("secret-has-redact") else {
            return;
        };
        let name = ident.to_string();
        if !SECRET_SUFFIXES.iter().any(|s| name.ends_with(s)) || all_secret {
            return;
        }
        if derives_debug(attrs) {
            self.hit(
                ident.span(),
                &id,
                "secret-has-redact",
                format!("`{name}` derives Debug: wrap its secret in hulda's Secret, or write a Debug that redacts"),
            );
        }
    }

    /// A macro's arguments, scanned when they parse as comma-separated expressions.
    fn visit_macro_args(&mut self, mac: &syn::Macro) {
        if let Ok(args) = mac.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated) {
            for e in &args {
                self.visit_expr(e);
            }
        }
    }

    fn check_macro(&mut self, mac: &syn::Macro) {
        let name = mac
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_default();
        if PRINTS.contains(&name.as_str())
            && let Some(id) = self.rule("no-print")
        {
            self.hit(
                mac.path.span(),
                &id,
                "no-print",
                format!("`{name}!` prints: use annall (cli_out / cli_err, or tracing)"),
            );
        }
        if name == "command"
            && let Some(id) = self.rule("command-has-doc")
            && !command_has_doc(mac)
        {
            self.hit(
                mac.path.span(),
                &id,
                "command-has-doc",
                "`command!` has no doc, or an empty one: every command says what it does".into(),
            );
        }
        self.visit_macro_args(mac);
    }
}

/// Whether a `command!` invocation has `doc: "…"` with some text.
fn command_has_doc(mac: &syn::Macro) -> bool {
    use proc_macro2::TokenTree;
    let toks: Vec<TokenTree> = mac.tokens.clone().into_iter().collect();
    toks.windows(3).any(|w| {
        if let [
            TokenTree::Ident(i),
            TokenTree::Punct(p),
            TokenTree::Literal(l),
        ] = w
        {
            i == "doc"
                && p.as_char() == ':'
                && syn::parse_str::<syn::LitStr>(&l.to_string())
                    .is_ok_and(|s| !s.value().trim().is_empty())
        } else {
            false
        }
    })
}

/// The folders that a system keeps its files in: a string that starts with one of them is a system place.
const PLACE_PREFIXES: &[&str] = &[
    "/usr/",
    "/etc/",
    "/opt/",
    "/Library/",
    "/run/current-system",
];

/// Names that belong to a place (a shell's start file, zsh's `fpath`, the icon theme, the desktop-file folder).
const PLACE_NAMES: &[&str] = &[
    ".zshrc",
    ".bashrc",
    "fpath",
    "hicolor",
    "share/applications",
];

/// A string literal that names a system place (`no-system-place`, the places standard): it starts with a system
/// folder, or holds a name that belongs to one.
fn names_system_place(v: &str) -> bool {
    PLACE_PREFIXES.iter().any(|p| v.starts_with(p)) || PLACE_NAMES.iter().any(|n| v.contains(n))
}

/// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`.
fn is_hex_colour(v: &str) -> bool {
    v.strip_prefix('#').is_some_and(|h| {
        matches!(h.len(), 3 | 4 | 6 | 8) && h.chars().all(|c| c.is_ascii_hexdigit())
    })
}

fn derives_debug(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        if !a.path().is_ident("derive") {
            return false;
        }
        let mut found = false;
        let parsed = a.parse_nested_meta(|m| {
            if m.path.segments.last().is_some_and(|s| s.ident == "Debug") {
                found = true;
            }
            Ok(())
        });
        parsed.is_ok() && found
    })
}

/// Whether E is a chain of calls that starts at `OpenOptions::new()` or `File::options()`.
fn opens_by_options(e: &Expr) -> bool {
    match e {
        Expr::MethodCall(m) => opens_by_options(&m.receiver),
        Expr::Call(c) => match &*c.func {
            Expr::Path(p) => {
                let segs: Vec<String> = p
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect();
                matches!(
                    segs.as_slice(),
                    [.., t, f] if (t == "OpenOptions" && f == "new") || (t == "File" && f == "options")
                )
            }
            _ => false,
        },
        Expr::Paren(p) => opens_by_options(&p.expr),
        _ => false,
    }
}

/// A number, a flag or a character, or a tuple or array of them.
fn is_number_type(ty: &syn::Type) -> bool {
    const SCALARS: &[&str] = &[
        "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize",
        "f32", "f64", "bool", "char",
    ];
    match ty {
        syn::Type::Path(p) => {
            p.qself.is_none()
                && p.path.segments.len() == 1
                && SCALARS.contains(&p.path.segments[0].ident.to_string().as_str())
        }
        syn::Type::Tuple(t) => !t.elems.is_empty() && t.elems.iter().all(is_number_type),
        syn::Type::Array(a) => is_number_type(&a.elem),
        _ => false,
    }
}

fn is_secret_type(ty: &syn::Type) -> bool {
    matches!(ty, syn::Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Secret"))
}

impl<'ast> Visit<'ast> for Scanner<'_> {
    fn visit_expr_path(&mut self, e: &'ast syn::ExprPath) {
        self.check_path(&e.path);
        visit::visit_expr_path(self, e);
    }

    fn visit_type_path(&mut self, t: &'ast syn::TypePath) {
        self.check_channel_state(t);
        let segs = segments(&t.path);
        for full in self.aliases.resolve(&segs) {
            self.check_key(t.span(), &full);
            if self.check_type_prefix(t.span(), &full) {
                break;
            }
        }
        visit::visit_type_path(self, t);
    }

    fn visit_expr_struct(&mut self, s: &'ast syn::ExprStruct) {
        for full in self.aliases.resolve(&segments(&s.path)) {
            self.check_prim(s.path.span(), &full);
        }
        visit::visit_expr_struct(self, s);
    }

    fn visit_pat_tuple_struct(&mut self, p: &'ast syn::PatTupleStruct) {
        self.check_pat_path(&p.path);
        visit::visit_pat_tuple_struct(self, p);
    }

    fn visit_pat_struct(&mut self, p: &'ast syn::PatStruct) {
        self.check_pat_path(&p.path);
        visit::visit_pat_struct(self, p);
    }

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if let Some((_, path, _)) = &i.trait_
            && let Some(id) = self.rule("no-hand-luau-binding")
            && self
                .aliases
                .resolve(&segments(path))
                .iter()
                .any(|f| f.last().is_some_and(|l| l == "UserData"))
        {
            self.hit(
                path.span(),
                &id,
                "no-hand-luau-binding",
                "a hand-written `UserData` impl: Luau bindings are generated from the WIT (mal-gen), in sattr".into(),
            );
        }
        if let Some((_, path, _)) = &i.trait_
            && path.segments.last().is_some_and(|s| s.ident == "Drop")
            && let Some(id) = self.rule("join-in-drop")
        {
            let mut found = WaitsInDrop(Vec::new());
            for item in &i.items {
                if let syn::ImplItem::Fn(f) = item {
                    found.visit_block(&f.block);
                }
            }
            for (span, what) in found.0 {
                self.hit(
                    span,
                    &id,
                    "join-in-drop",
                    format!(
                        "`{what}` in a `Drop`: a drop never waits for a thread. The owner is a `saman::owner::ThreadEnd`, \
                         ended by an explicit `end` of its holder; its drop only reports"
                    ),
                );
            }
        }
        if let Some((_, path, _)) = &i.trait_
            && path.segments.last().is_some_and(|s| s.ident == "Drop")
            && let Some(id) = self.rule("no-token-in-drop")
        {
            let mut found = TokenInDrop {
                aliases: self.aliases,
                found: Vec::new(),
            };
            for item in &i.items {
                if let syn::ImplItem::Fn(f) = item {
                    found.visit_block(&f.block);
                }
            }
            for (span, what) in found.found {
                self.hit(
                    span,
                    &id,
                    "no-token-in-drop",
                    format!(
                        "`{what}` in a `Drop` makes a token or blocks: the guard has an explicit `end` that takes the token, \
                         and its drop reports an unended guard; `saman::unwinding` is the one form a drop may call"
                    ),
                );
            }
        }
        visit::visit_item_impl(self, i);
    }

    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if let Expr::Path(p) = &*c.func
            && let Some(last) = p.path.segments.last()
        {
            self.check_runtime_start(last.ident.span(), &last.ident.to_string());
        }
        self.check_lazy_call(c);
        // `no-fsync-outside-owner`: a flush of a file by its descriptor
        if let Expr::Path(p) = &*c.func
            && let Some(last) = p.path.segments.last()
            && matches!(
                last.ident.to_string().as_str(),
                "fsync" | "fdatasync" | "syncfs"
            )
            && let Some(id) = self.rule("no-fsync-outside-owner")
        {
            self.hit(
                last.ident.span(),
                &id,
                "no-fsync-outside-owner",
                format!(
                    "`{}` flushes a file: only eitri flushes (`eitri::sync::{{file, data, dir, fd}}`), on a thread that may wait",
                    last.ident
                ),
            );
        }
        if let Expr::Path(p) = &*c.func
            && let Some(id) = self.rule("no-colour-literal")
        {
            let segs = &p.path.segments;
            let last = segs.last().map(|s| s.ident.to_string()).unwrap_or_default();
            let ty = segs.len().checked_sub(2).and_then(|i| segs.iter().nth(i));
            let of_colour_type =
                ty.is_some_and(|t| COLOUR_TYPES.contains(&t.ident.to_string().as_str()));
            let made = COLOUR_FNS.contains(&last.as_str()) || of_colour_type;
            // a colour's channels are three or four numbers: one number is a palette index (`Colour::Ansi(1)`)
            let literal_numbers = !c.args.is_empty()
                && c.args.iter().all(|a| matches!(a, Expr::Lit(_)))
                && (c.args.len() >= 3 || !of_colour_type);
            let hex_colour =
                (names_colour(&last) || of_colour_type) && c.args.iter().any(is_hex_colour_int);
            if (made && literal_numbers) || hex_colour {
                self.hit(
                    p.path.span(),
                    &id,
                    "no-colour-literal",
                    "a colour made from literal numbers: colours come from the kit's tokens (themes/)"
                        .into(),
                );
            }
        }
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        self.check_sink(&m.method.to_string(), &m.args);
        // a guard that is a temporary of the call (`saman::lock(&m).fill(b)`) lives to the end of the statement
        if m.args.iter().any(|a| passes_token(a, &self.tokens))
            && holds_guard(self.aliases, &self.rules.guard_helpers, &m.receiver)
            && let Some(id) = self.rule("no-guard-across-token")
        {
            self.hit(
                m.method.span(),
                &id,
                "no-guard-across-token",
                "a call that takes the token on a guard that lives to the end of the statement: take what the call needs \
                 out of the lock first (a `let` in an inner block), run the step, then lock again"
                    .into(),
            );
        }
        if (m.method == "get_or_init" || m.method == "get_or_try_init")
            && let Some(init) = m.args.first()
        {
            self.check_lazy_init(&m.method.to_string(), init);
        }
        if m.method == "block_on" {
            self.check_runtime_start(m.method.span(), "block_on");
        }
        // `OpenOptions::new()….open(path)`: a method of a value, so no path names it, but clippy's disallowed-methods
        // lint does; the two agree here
        if m.method == "open"
            && opens_by_options(&m.receiver)
            && let Some((id, owner)) = self
                .rules
                .methods
                .get("std::fs::OpenOptions::open")
                .cloned()
        {
            self.hit(
                m.method.span(),
                &id,
                "disallowed-path",
                format!("`std::fs::OpenOptions::open` is reached only through `{owner}`"),
            );
        }
        // `no-fsync-outside-owner`: `File::sync_all()` and `File::sync_data()` (a method of that name that takes an
        // argument is another call)
        if matches!(m.method.to_string().as_str(), "sync_all" | "sync_data")
            && m.args.is_empty()
            && let Some(id) = self.rule("no-fsync-outside-owner")
        {
            self.hit(
                m.method.span(),
                &id,
                "no-fsync-outside-owner",
                format!(
                    "`{}()` flushes a file: only eitri flushes (`eitri::sync::{{file, data, dir, fd}}`), on a thread that may wait",
                    m.method
                ),
            );
        }
        // `st_blocks` read through `MetadataExt`: a size walk of its own; trees are sized by eitri's `tree_blocks`
        if m.method == "blocks"
            && m.args.is_empty()
            && self.aliases.imported.contains("MetadataExt")
            && let Some(id) = self.rule("no-tree-walk")
        {
            self.hit(
                m.method.span(),
                &id,
                "no-tree-walk",
                "`st_blocks` read through `MetadataExt`: a tree is sized only by `eitri::tree_blocks`".into(),
            );
        }
        if names_colour(&m.method.to_string())
            && m.args.iter().any(is_hex_colour_int)
            && let Some(id) = self.rule("no-colour-literal")
        {
            self.hit(
                m.method.span(),
                &id,
                "no-colour-literal",
                "a hex number used as a colour: colours come from the kit's tokens (themes/)"
                    .into(),
            );
        }
        visit::visit_expr_method_call(self, m);
    }

    fn visit_field_value(&mut self, f: &'ast syn::FieldValue) {
        if let syn::Member::Named(n) = &f.member {
            self.check_named_colour(&n.to_string(), &f.expr);
        }
        visit::visit_field_value(self, f);
    }

    fn visit_item_const(&mut self, c: &'ast syn::ItemConst) {
        self.check_named_colour(&c.ident.to_string(), &c.expr);
        visit::visit_item_const(self, c);
    }

    fn visit_item_static(&mut self, s: &'ast syn::ItemStatic) {
        self.check_named_colour(&s.ident.to_string(), &s.expr);
        visit::visit_item_static(self, s);
    }

    // a `move` closure runs elsewhere (a thread's body, a hook a store thread calls, a task): its calls are not on the
    // token's thread; a plain closure runs where its function does
    fn visit_expr_closure(&mut self, c: &'ast syn::ExprClosure) {
        let pushed = c.capture.is_some();
        if pushed {
            self.token_fns.push(false);
        }
        let mark = self.tokens.len();
        for input in &c.inputs {
            if let syn::Pat::Ident(name) = input
                && is_token_name(&name.ident.to_string())
            {
                self.tokens.push(name.ident.to_string());
            }
        }
        visit::visit_expr_closure(self, c);
        self.tokens.truncate(mark);
        if pushed {
            self.token_fns.pop();
        }
    }

    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        self.check_fn(&f.vis, &f.sig);
        self.check_dependency_api(&f.vis, &f.sig);
        self.observers.push(if self.rules.reactive {
            observer_locals(&f.block)
        } else {
            Default::default()
        });
        self.token_fns.push(takes_token(&f.sig));
        let mark = self.tokens.len();
        self.tokens.extend(token_params(&f.sig));
        visit::visit_item_fn(self, f);
        self.tokens.truncate(mark);
        self.token_fns.pop();
        self.observers.pop();
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        self.check_fn(&f.vis, &f.sig);
        self.check_dependency_api(&f.vis, &f.sig);
        self.observers.push(if self.rules.reactive {
            observer_locals(&f.block)
        } else {
            Default::default()
        });
        self.token_fns.push(takes_token(&f.sig));
        let mark = self.tokens.len();
        self.tokens.extend(token_params(&f.sig));
        visit::visit_impl_item_fn(self, f);
        self.tokens.truncate(mark);
        self.token_fns.pop();
        self.observers.pop();
    }

    fn visit_block(&mut self, b: &'ast syn::Block) {
        self.check_guards(b);
        visit::visit_block(self, b);
    }

    fn visit_item_struct(&mut self, s: &'ast syn::ItemStruct) {
        let all_secret = !s.fields.is_empty() && s.fields.iter().all(|f| is_secret_type(&f.ty));
        // numbers and flags only (a cache key, an id) hold no secret whatever the type is called
        let numbers = !s.fields.is_empty() && s.fields.iter().all(|f| is_number_type(&f.ty));
        self.check_secret(&s.ident, &s.attrs, all_secret || numbers);
        visit::visit_item_struct(self, s);
    }

    fn visit_item_enum(&mut self, e: &'ast syn::ItemEnum) {
        self.check_secret(&e.ident, &e.attrs, false);
        visit::visit_item_enum(self, e);
    }

    fn visit_local(&mut self, l: &'ast syn::Local) {
        if let syn::Pat::Ident(i) = &l.pat
            && let Some(init) = &l.init
        {
            self.check_named_colour(&i.ident.to_string(), &init.expr);
        }
        if matches!(l.pat, syn::Pat::Wild(_))
            && l.init.is_some()
            && let Some(id) = self.rule("no-let-underscore-result")
        {
            self.hit(
                l.let_token.span(),
                &id,
                "no-let-underscore-result",
                "`let _ =` drops a value unread: handle the Result, or bind it to a name that says why".into(),
            );
        }
        visit::visit_local(self, l);
    }

    fn visit_lit_int(&mut self, n: &'ast syn::LitInt) {
        // `SECCOMP_RET_USER_NOTIF` as a number (written as a shift, so the rule's own text is no finding)
        if n.base10_parse::<u64>().ok() == Some(0x7fc0u64 << 16)
            && let Some(id) = self.rule("no-listener-outside-owner")
        {
            self.hit(
                n.span(),
                &id,
                "no-listener-outside-owner",
                "0x7fc00000 is `SECCOMP_RET_USER_NOTIF`: a seccomp listener is njosn's alone"
                    .into(),
            );
        }
        visit::visit_lit_int(self, n);
    }

    fn visit_lit_str(&mut self, s: &'ast syn::LitStr) {
        let v = s.value();
        if is_hex_colour(&v)
            && let Some(id) = self.rule("no-colour-literal")
        {
            self.hit(
                s.span(),
                &id,
                "no-colour-literal",
                format!(
                    "\"{v}\" is a colour literal: colours come from the kit's tokens (themes/)"
                ),
            );
        }
        if names_system_place(&v)
            && let Some(id) = self.rule("no-system-place")
        {
            self.hit(
                s.span(),
                &id,
                "no-system-place",
                format!("\"{v}\" names a place on the system: ask stig::places"),
            );
        }
        // the names stig owns: `HOME`, and the `XDG_` family (the prefix of any of its variables)
        let xdg_prefix = stig::Xdg::Data.var().get(..4).unwrap_or_default();
        if (v == stig::HOME_VAR || v.starts_with(xdg_prefix))
            && let Some(id) = self.rule("no-env-home")
        {
            self.hit(
                s.span(),
                &id,
                "no-env-home",
                format!("\"{v}\" names the user's home: resolve paths through stig"),
            );
        }
    }

    fn visit_expr(&mut self, e: &'ast Expr) {
        self.check_timeout_verdict(e);
        if let Expr::Binary(b) = e
            && matches!(b.op, syn::BinOp::Mul(_) | syn::BinOp::MulAssign(_))
            && self.rules.reactive
            && (names_scale(&b.left) || names_scale(&b.right))
            && let Some(id) = self.rule("no-raw-scale-mul")
        {
            self.hit(
                b.op.span(),
                &id,
                "no-raw-scale-mul",
                "a length multiplied by a scale by hand: logical lengths become pixels only through kvardi's `Lp::to_px`".into(),
            );
        }
        if self.rules.ui
            && let Some(id) = self.rule("no-blocking-recv-on-ui")
        {
            match e {
                // an awaited `recv()` is async, not blocking: scan what it is called on, not the call
                Expr::Await(a) => {
                    if let Expr::MethodCall(m) = &*a.base
                        && m.method == "recv"
                    {
                        self.visit_expr(&m.receiver);
                        for arg in &m.args {
                            self.visit_expr(arg);
                        }
                        return;
                    }
                }
                Expr::MethodCall(m) => {
                    let name = m.method.to_string();
                    if name == "recv" || name == "recv_timeout" || name.starts_with("blocking_") {
                        self.hit(
                            m.method.span(),
                            &id,
                            "no-blocking-recv-on-ui",
                            format!("`.{name}()` blocks the UI thread: post the work and take the result through saman's UiQueue"),
                        );
                    }
                }
                _ => {}
            }
        }
        visit::visit_expr(self, e);
    }

    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        self.check_macro(m);
    }
}

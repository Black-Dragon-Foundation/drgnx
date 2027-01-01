//! The `platform-boundary` rule (`docs/develop/standards/platform.md`): in a crate marked `platform` in `standards.toml`,
//! a condition on the operating system (`target_os`, `target_family`, `target_vendor`, `unix`, `windows`, in `cfg`,
//! `cfg_attr` and `cfg!`, also under `all`, `any` and `not`) is allowed only in a platform module: a file under a folder
//! named `linux`, `darwin` or `platform`, or a file with one of those names, or on a line that only picks a module
//! (`mod name;` in any file, `use` in a `mod.rs` or `lib.rs`). Nowhere else, tests included: an OS-only test is in a platform file or asks
//! the platform for a typed "not available". The path is the whole definition, so there is no list of sites to keep.
//! The same holds for a string that is a path under `/proc` or `/sys`, and for `zbus`, inotify and netlink.

use proc_macro2::{Span, TokenStream, TokenTree};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Meta, Token};

use super::scan::Hit;
use super::table::Table;

/// The id of the standard whose rule this is: enforced on a crate marked `platform`.
pub const ID: &str = "platform";

/// The folders whose paths name what one system has.
const OS_TREES: [&str; 2] = ["/proc", "/sys"];

/// The names that make a file a platform module (a folder or a file stem).
const PLATFORM: [&str; 3] = ["linux", "darwin", "platform"];

/// The conditions that read the operating system.
const OS_NAMES: [&str; 3] = ["target_os", "target_family", "target_vendor"];
const OS_FLAGS: [&str; 2] = ["unix", "windows"];

pub fn check(file: &syn::File, table: &Table, krate: &str, rel: &str) -> Vec<Hit> {
    if !table.is_platform(krate) {
        return Vec::new();
    }
    let parts: Vec<&str> = rel.split('/').collect();
    let (name, dirs) = parts.split_last().unwrap_or((&"", &[]));
    let stem = name.strip_suffix(".rs").unwrap_or(name);
    if dirs.iter().any(|d| PLATFORM.contains(d)) || PLATFORM.contains(&stem) {
        return Vec::new();
    }
    let mut v = Boundary {
        picks_modules: matches!(*name, "mod.rs" | "lib.rs"),
        hits: Vec::new(),
    };
    v.visit_file(file);
    v.hits
}

struct Boundary {
    /// The file only picks modules (`mod.rs`, `lib.rs`): a `use` line may carry the condition.
    picks_modules: bool,
    hits: Vec<Hit>,
}

/// The comma-separated predicates in TOKENS.
fn args(tokens: TokenStream) -> Vec<Meta> {
    syn::parse::Parser::parse2(Punctuated::<Meta, Token![,]>::parse_terminated, tokens)
        .map(|p| p.into_iter().collect())
        .unwrap_or_default()
}

/// Whether PRED reads the operating system at any depth.
fn reads_os(pred: &Meta) -> bool {
    match pred {
        Meta::NameValue(nv) => OS_NAMES.iter().any(|n| nv.path.is_ident(n)),
        Meta::Path(p) => OS_FLAGS.iter().any(|n| p.is_ident(n)),
        Meta::List(list) => args(list.tokens.clone()).iter().any(reads_os),
    }
}

/// Whether TEXT is a path under a folder that one system has.
fn os_path(text: &str) -> bool {
    OS_TREES.iter().any(|t| {
        text.strip_prefix(t)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Whether NAME belongs to an interface of one system: D-Bus, inotify, netlink.
fn os_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "zbus"
        || name == "af_netlink"
        || name == "pf_netlink"
        || name.starts_with("inotify")
        || name.starts_with("netlink")
}

impl Boundary {
    fn hit(&mut self, span: Span, message: &str) {
        self.hits.push(Hit {
            line: span.start().line,
            id: ID.into(),
            rule: "platform-boundary".into(),
            message: format!(
                "{message} outside a platform module (a `linux`, `darwin` or `platform` folder or file): ask the platform instead (docs/develop/standards/platform.md)"
            ),
        });
    }

    /// The paths and names in the tokens of a macro, which the tree of the file does not hold.
    fn tokens(&mut self, tokens: TokenStream) {
        for t in tokens {
            match t {
                TokenTree::Group(g) => self.tokens(g.stream()),
                TokenTree::Ident(i) => self.name(&i),
                TokenTree::Literal(l) => {
                    if let syn::Lit::Str(s) = syn::Lit::new(l) {
                        self.visit_lit_str(&s);
                    }
                }
                TokenTree::Punct(_) => {}
            }
        }
    }

    fn name(&mut self, ident: &proc_macro2::Ident) {
        if os_name(&ident.to_string()) {
            self.hit(ident.span(), "an interface of one system");
        }
    }

    /// TOKENS is the content of a `cfg(..)` or `cfg_attr(..)`: its first argument is the predicate.
    fn predicate(&mut self, tokens: TokenStream, span: Span) {
        if args(tokens).first().is_some_and(reads_os) {
            self.hit(span, "a condition on the operating system");
        }
    }
}

impl<'ast> Visit<'ast> for Boundary {
    fn visit_attribute(&mut self, a: &'ast syn::Attribute) {
        if let Meta::List(list) = &a.meta
            && (list.path.is_ident("cfg") || list.path.is_ident("cfg_attr"))
        {
            self.predicate(list.tokens.clone(), a.span());
        }
        // a line of documentation may name any path
        if !a.path().is_ident("doc") {
            visit::visit_attribute(self, a);
        }
    }

    fn visit_lit_str(&mut self, s: &'ast syn::LitStr) {
        if os_path(&s.value()) {
            self.hit(s.span(), "a path that only one system has");
        }
    }

    fn visit_ident(&mut self, i: &'ast proc_macro2::Ident) {
        self.name(i);
    }

    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        if m.path.is_ident("cfg") {
            self.predicate(m.tokens.clone(), m.span());
        } else {
            self.tokens(m.tokens.clone());
        }
        visit::visit_macro(self, m);
    }

    /// `#[cfg(..)] mod name;` picks a module: its attributes are not read (a module with a body is code).
    fn visit_item_mod(&mut self, i: &'ast syn::ItemMod) {
        if i.content.is_none() {
            return;
        }
        visit::visit_item_mod(self, i);
    }

    /// `#[cfg(..)] pub use platform::*;` picks which module a name comes from.
    fn visit_item_use(&mut self, i: &'ast syn::ItemUse) {
        if self.picks_modules {
            return;
        }
        visit::visit_item_use(self, i);
    }
}

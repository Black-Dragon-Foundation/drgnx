//! What gets indexed: three layers of `include`, `ignore` and `no-embed` lists in gitignore syntax.
//!
//! The layers, later wins: the built-in defaults ([`builtin_rules`]), the repo's committed `.drgnx/search.toml`, and the
//! user's own override per project (`search.rules`). Within a layer the last matching line wins, and `!` takes a
//! path back. `include`, when a layer has one, is an allowlist: only matching paths are indexed (the latest layer with
//! one decides). `no-embed` keeps a file in keyword and symbol search with no vectors. The fixed refusals (dot paths,
//! secret names, nested repositories, the hub's deny-list) are no layer's to lift.
//!
//! A line is a gitignore pattern: `#` starts a comment, `!` takes back, a leading `/` or a `/` inside anchors it to the
//! root (otherwise it matches at any depth), a trailing `/` names a directory (everything below it), `*` and `?` stay
//! within one path component, `**` crosses them. A pattern that names a directory matches everything below it.

use crate::files::{Tok, dot_path, tok_match, tokens};

/// The hub's deny-list as Hrafn gets it: whether PATH may be listed at all. It runs on a blocking thread (the token),
/// because the deny-list reads files.
pub type Allow<'a> = dyn Fn(&saman::Blocking, &str) -> bool + Send + Sync + 'a;

/// What the rules say of one path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Index,
    NoEmbed,
    Ignored,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Index => "index",
            Verdict::NoEmbed => "no-embed",
            Verdict::Ignored => "ignored",
        }
    }
}

/// The layer a decision came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Builtin,
    Repo,
    User,
}

impl Layer {
    pub fn as_str(self) -> &'static str {
        match self {
            Layer::Builtin => "builtin",
            Layer::Repo => "repo",
            Layer::User => "user",
        }
    }
}

/// The list of a layer a decision came from (`Default`: no list said anything).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    Include,
    Ignore,
    NoEmbed,
    Default,
}

impl List {
    pub fn as_str(self) -> &'static str {
        match self {
            List::Include => "include",
            List::Ignore => "ignore",
            List::NoEmbed => "no-embed",
            List::Default => "default",
        }
    }
}

/// A path's verdict, with the layer, list and rule line that decided it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub verdict: Verdict,
    pub layer: Layer,
    pub rule: Option<String>,
    pub list: List,
}

/// One layer's three lists, in gitignore syntax.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuleSet {
    pub include: Vec<String>,
    pub ignore: Vec<String>,
    pub no_embed: Vec<String>,
}

/// The built-in defaults (design section 11). Files over 1 MiB ([`crate::files::MAX_FILE_BYTES`]), binary files and
/// what `.gitattributes` marks `linguist-generated` or `linguist-vendored` are left out by the file list itself.
pub fn builtin_rules() -> RuleSet {
    let ignore = [
        // fuzz corpora
        "**/fuzz/corpus/**",
        "**/*fuzz*/corpus/**",
        // snapshots and goldens
        "*.snap",
        "**/golden/**",
        "**/snapshots/**",
        // images and SVG
        "*.png",
        "*.jpg",
        "*.jpeg",
        "*.gif",
        "*.webp",
        "*.bmp",
        "*.tiff",
        "*.ico",
        "*.icns",
        "*.svg",
        // the hub's own run records (`recording start`, JSONL): output of runs, not documents
        "recordings/**",
        // licence texts
        "LICENSE*",
        "COPYING*",
        "LICENSES/**",
        "THIRD_PARTY*",
        // lock files, minified files
        "*.lock",
        "package-lock.json",
        "pnpm-lock.yaml",
        "*.min.js",
        "*.min.css",
        // vendored code
        "vendor/**",
        "third_party/**",
    ];
    RuleSet {
        include: vec![],
        ignore: ignore.iter().map(|s| s.to_string()).collect(),
        no_embed: vec![],
    }
}

/// `.drgnx/search.toml`'s text as a layer: `include`, `ignore` and `no-embed`, each a list of strings. Any other key,
/// or a value that is no list of strings, is an error. It names the line and what belongs there, and quotes nothing of the
/// file, whose lines can hold a secret.
pub fn parse_toml(text: &str) -> villa::Result<RuleSet> {
    let bad = |at: Option<std::ops::Range<usize>>, why: &str| {
        let start = at.map_or(0, |at| at.start).min(text.len());
        let line = text.as_bytes()[..start]
            .iter()
            .filter(|&&c| c == b'\n')
            .count()
            + 1;
        villa::Error::invalid(format!("line {line}: {why}"))
    };
    let doc = toml_edit::Document::parse(text)
        .map_err(|e| bad(e.span(), "this is not TOML; repair the line"))?;
    let mut out = RuleSet::default();
    for (key, item) in doc.iter() {
        let slot = match key {
            "include" => &mut out.include,
            "ignore" => &mut out.ignore,
            "no-embed" => &mut out.no_embed,
            _ => {
                return Err(bad(
                    item.span(),
                    "only `include`, `ignore` and `no-embed` belong in this file; take the other key out",
                ));
            }
        };
        let list = item.as_array().ok_or_else(|| {
            bad(
                item.span(),
                &format!("`{key}` must be a list of strings, as in `{key} = [\"docs/**\"]`"),
            )
        })?;
        for v in list {
            let s = v.as_str().ok_or_else(|| {
                bad(
                    v.span(),
                    &format!("each entry of `{key}` must be a string in quotes"),
                )
            })?;
            slot.push(s.to_string());
        }
    }
    Ok(out)
}

/// One compiled line.
struct Pat {
    line: String,
    neg: bool,
    dir_only: bool,
    toks: Vec<Tok>,
}

impl Pat {
    /// None for a blank line or a comment.
    fn compile(line: &str) -> Option<Pat> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let (neg, rest) = match line.strip_prefix('!') {
            Some(r) => (true, r),
            None => (false, line),
        };
        let (dir_only, rest) = match rest.strip_suffix('/') {
            Some(r) => (true, r),
            None => (false, rest),
        };
        let (anchored, rest) = match rest.strip_prefix('/') {
            Some(r) => (true, r),
            None => (rest.contains('/'), rest),
        };
        if rest.is_empty() {
            return None;
        }
        let body = if anchored {
            rest.to_string()
        } else {
            format!("**/{rest}")
        };
        Some(Pat {
            line: line.to_string(),
            neg,
            dir_only,
            toks: tokens(&body),
        })
    }

    /// Whether the pattern names PATH, or a directory above it.
    fn matches(&self, path: &[char]) -> bool {
        let above = path
            .iter()
            .enumerate()
            .filter(|(_, c)| **c == '/')
            .any(|(i, _)| tok_match(&self.toks, &path[..i]));
        above || (!self.dir_only && tok_match(&self.toks, path))
    }
}

fn compile(lines: &[String]) -> Vec<Pat> {
    lines.iter().filter_map(|l| Pat::compile(l)).collect()
}

/// The last line of PATS that matches PATH.
fn last<'a>(pats: &'a [Pat], path: &[char]) -> Option<&'a Pat> {
    pats.iter().rev().find(|p| p.matches(path))
}

struct Lists {
    layer: Layer,
    include: Vec<Pat>,
    ignore: Vec<Pat>,
    no_embed: Vec<Pat>,
}

impl Lists {
    fn of(layer: Layer, set: &RuleSet) -> Lists {
        Lists {
            layer,
            include: compile(&set.include),
            ignore: compile(&set.ignore),
            no_embed: compile(&set.no_embed),
        }
    }
}

/// What keeps a listed file out of a search ([`Rules::left_out`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    Rule,
    Dot,
}

/// What [`Rules::admit`] makes of a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admit {
    Out,
    /// Listed with its blob, its content not parsed.
    Unparsed,
    /// Parsed; EMBED: its chunks want vectors.
    Parse {
        embed: bool,
    },
}

/// The three layers compiled, and the checkout's nested repositories.
pub struct Rules {
    layers: Vec<Lists>,
    nested: Vec<String>,
}

impl Rules {
    /// The layers BUILTIN, REPO and USER in a checkout whose nested repositories are NESTED (as `Git::nested` gives
    /// them).
    pub fn new(builtin: &RuleSet, repo: &RuleSet, user: &RuleSet, nested: &[String]) -> Rules {
        Rules {
            layers: vec![
                Lists::of(Layer::Builtin, builtin),
                Lists::of(Layer::Repo, repo),
                Lists::of(Layer::User, user),
            ],
            nested: nested.iter().map(|n| format!("{n}/")).collect(),
        }
    }

    /// The refusal no layer can lift, as the rule text `why` shows.
    fn refused(&self, b: &saman::Blocking, path: &str, allow: &Allow<'_>) -> Option<String> {
        let secret = stig::secret::pattern(path);
        if path.contains('\n') {
            // `hash-object --stdin-paths` is line-based
            Some("a newline in the name".into())
        } else if dot_path(path) && secret.is_none() {
            Some("a dot path".into())
        } else if let Some(pattern) = secret {
            Some(format!(
                "the list of the names of secret files: `{pattern}`"
            ))
        } else if self.nested.iter().any(|p| path.starts_with(p)) {
            Some("inside a nested repository".into())
        } else if !allow(b, path) {
            Some("the deny-list".into())
        } else {
            None
        }
    }

    /// The part of [`Rules::admit`] nothing lifts, not even `include_ignored` (one-engine design §3a rule 2): a newline in
    /// PATH's name, inside a nested repository, or on the hub's deny-list (ALLOW). The files git ignores pass it too
    /// ([`crate::files::ignored_admitted`]).
    pub fn out_whatever(&self, b: &saman::Blocking, path: &str, allow: &Allow<'_>) -> bool {
        path.contains('\n') || self.nested.iter().any(|p| path.starts_with(p)) || !allow(b, path)
    }

    /// The one admission (one-engine design §3a.1) of a listed PATH: out (a newline in its name, inside a nested
    /// repository, on the deny-list, or out by the rules' layers), listed unparsed (a dot path, a secret-looking name:
    /// for the exact modes alone, which [`crate::files::visible_name`] shows per caller), or parsed. Size, binary and
    /// `.gitattributes` are the listing's: they need the file.
    pub fn admit(&self, b: &saman::Blocking, path: &str, allow: &Allow<'_>) -> Admit {
        if self.out_whatever(b, path, allow) {
            return Admit::Out;
        }
        if dot_path(path) || stig::secret::named(path) {
            return Admit::Unparsed;
        }
        match self.decide(b, path, allow).verdict {
            Verdict::Ignored => Admit::Out,
            v => Admit::Parse {
                embed: v == Verdict::Index,
            },
        }
    }

    /// Whether no word of PATH may reach an agent: a newline in its name, inside a nested repository, a
    /// secret-looking name, or on the hub's deny-list (ALLOW).
    pub(crate) fn private(&self, b: &saman::Blocking, path: &str, allow: &Allow<'_>) -> bool {
        stig::secret::named(path)
            || stig::secret::pattern(path).is_some()
            || self.out_whatever(b, path, allow)
    }

    /// Why a search with no `include_ignored` does not read the listed PATH: its rules leave it out, or it is a dot
    /// path. None for a file that the search reads, and for a [`Rules::private`] one, of which an agent hears nothing.
    pub(crate) fn left_out(
        &self,
        b: &saman::Blocking,
        path: &str,
        allow: &Allow<'_>,
    ) -> Option<Kept> {
        let kept = if dot_path(path) {
            Kept::Dot
        } else if self.by_layers(path).verdict == Verdict::Ignored {
            Kept::Rule
        } else {
            return None;
        };
        (!self.private(b, path, allow)).then_some(kept)
    }

    pub fn decide(&self, b: &saman::Blocking, path: &str, allow: &Allow<'_>) -> Decision {
        if let Some(why) = self.refused(b, path, allow) {
            return Decision {
                verdict: Verdict::Ignored,
                layer: Layer::Builtin,
                rule: Some(why),
                list: List::Default,
            };
        }
        self.by_layers(path)
    }

    /// What the three layers' lists say of PATH, the refusals that no layer lifts aside.
    fn by_layers(&self, path: &str) -> Decision {
        let chars: Vec<char> = path.chars().collect();
        let mut ignore: Option<(Layer, &Pat)> = None;
        let mut no_embed: Option<(Layer, &Pat)> = None;
        // the latest layer with an allowlist decides it: whether PATH is in
        let mut gate: Option<(Layer, bool)> = None;
        // earlier layers first, so a later one's line replaces what an earlier one said
        for l in &self.layers {
            if let Some(p) = last(&l.ignore, &chars) {
                ignore = Some((l.layer, p));
            }
            if let Some(p) = last(&l.no_embed, &chars) {
                no_embed = Some((l.layer, p));
            }
            if l.include.iter().any(|p| !p.neg) {
                gate = Some((l.layer, last(&l.include, &chars).is_some_and(|p| !p.neg)));
            }
        }
        let by = |verdict, layer, p: &Pat, list| Decision {
            verdict,
            layer,
            rule: Some(p.line.clone()),
            list,
        };
        if let Some((layer, p)) = ignore
            && !p.neg
        {
            return by(Verdict::Ignored, layer, p, List::Ignore);
        }
        if let Some((layer, false)) = gate {
            return Decision {
                verdict: Verdict::Ignored,
                layer,
                rule: None,
                list: List::Include,
            };
        }
        if let Some((layer, p)) = no_embed
            && !p.neg
        {
            return by(Verdict::NoEmbed, layer, p, List::NoEmbed);
        }
        match ignore {
            Some((layer, p)) => by(Verdict::Index, layer, p, List::Ignore),
            None => Decision {
                verdict: Verdict::Index,
                layer: Layer::Builtin,
                rule: None,
                list: List::Default,
            },
        }
    }
}

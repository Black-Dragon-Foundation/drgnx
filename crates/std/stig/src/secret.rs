//! The one list of the names of secret files (docs/develop/hub.md, "Private files"), and the one rule on what a secret
//! looks like inside a text ([`content`]). A file with such a name is a secret by what it is, whatever it holds: the
//! search does not index it, a step snapshot does not take it, the hub keeps no text of it. It is not the user's deny
//! list, which has its own owner (`norn`).
//!
//! No disk and no store: the hub, the editor and the sandbox ask the same question.

/// File names that hold a secret, in any folder. The sandbox also looks for each of them at a fixed place of a tool's
/// folder, and for those that begin with a dot at any depth.
pub const NAMES: &[&str] = &[
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pypirc",
    ".netrc",
    ".git-credentials",
    ".env",
    "credentials",
    "credentials.toml",
    "credentials.json",
    "auth.json",
];

/// Secret files that have a common name, so only their place says what they are.
pub const PLACES: &[&str] = &["etc/npmrc"];

/// Keys, key stores and environment files.
const SUFFIXES: &[&str] = &[
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".kdbx",
    ".keystore",
    ".jks",
    ".asc",
    ".gpg",
    ".env",
];

/// `.env.local` and its like …
const ENV_PREFIX: &str = ".env.";
/// … but not the files that show which settings there are, with no value.
const ENV_EXAMPLES: &[&str] = &["example", "sample", "template", "dist"];

/// Names of [`NAMES`] that a project also gives to its own data (`locales/en/auth.json`): such a file is secret at the
/// top of a project, or below a folder whose name begins with a dot (where tools keep their settings).
pub const CONFIGURED: &[&str] = &["auth.json", "credentials.json"];

/// A private key's own name, also with more after it; the public half ([`PUBLIC`]) is no secret.
const PRIVATE_KEYS: &[&str] = &["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];
const PUBLIC: &str = ".pub";

/// A folder whose files are all secret.
const DIRS: &[&str] = &[".ssh"];

/// A file whose name has one of these as a word holds logins (`_netrc`, `.authinfo.old`) …
const WORDS: &[&str] = &["netrc", "authinfo"];
/// … but not when the word ends the name's stem and this is its extension: that is code or a note about such files.
const CODE_EXTS: &[&str] = &[
    "el", "elc", "py", "js", "ts", "rb", "rs", "go", "c", "h", "md", "org",
];

/// Whether PATH (`/`-separated) names a secret file. Capital letters do not count. PATH is from the top of its project
/// where there is one: [`CONFIGURED`] looks at the folders above the name.
pub fn named(path: &str) -> bool {
    pattern(path).is_some()
}

/// The pattern of the list that PATH matches, to say why a file is kept out (`*.pem`, `auth.json`, `.ssh/`, the word
/// `netrc`); none when its name is not one of a secret file.
pub fn pattern(path: &str) -> Option<String> {
    let lower = path.to_lowercase();
    let (folders, name) = lower.rsplit_once('/').unwrap_or(("", &lower));
    let placed = |p: &str| {
        lower
            .strip_suffix(p)
            .is_some_and(|head| head.is_empty() || head.ends_with('/'))
    };
    let configured = || {
        folders.is_empty()
            || folders
                .split('/')
                .any(|f| f.starts_with('.') && f != "." && f != "..")
    };
    let key = |k: &&&str| name.starts_with(**k) && !name.ends_with(PUBLIC);
    let own = |p: &&&str| name == **p && (!CONFIGURED.contains(p) || configured());
    NAMES
        .iter()
        .find(own)
        .map(|n| n.to_string())
        .or_else(|| PLACES.iter().find(|p| placed(p)).map(|p| p.to_string()))
        .or_else(|| {
            SUFFIXES
                .iter()
                .find(|s| name.ends_with(**s))
                .map(|s| format!("*{s}"))
        })
        .or_else(|| {
            name.strip_prefix(ENV_PREFIX)
                .is_some_and(|rest| !ENV_EXAMPLES.contains(&rest))
                .then(|| format!("{ENV_PREFIX}*"))
        })
        .or_else(|| PRIVATE_KEYS.iter().find(key).map(|k| format!("{k}*")))
        .or_else(|| {
            DIRS.iter()
                .find(|d| lower.split('/').any(|c| c == **d))
                .map(|d| format!("{d}/"))
        })
        .or_else(|| {
            WORDS
                .iter()
                .find(|w| has_word(name, w))
                .map(|w| w.to_string())
        })
}

/// The names of [`named`] as patterns below a project's top, for a sandbox that judges paths by patterns: `**/` is any
/// folders, `*` any letters of one name, a last `**` all below. The first list is kept out, the second is taken out of
/// it again. It never keeps out less than [`named`].
pub fn path_patterns() -> (Vec<String>, Vec<String>) {
    let mut kept = Vec::new();
    let mut except = Vec::new();
    for name in NAMES {
        if CONFIGURED.contains(name) {
            kept.push(name.to_string());
            kept.push(format!("**/.*/**/{name}"));
        } else {
            kept.push(format!("**/{name}"));
        }
    }
    kept.extend(PLACES.iter().map(|p| format!("**/{p}")));
    kept.extend(SUFFIXES.iter().map(|s| format!("**/*{s}")));
    kept.push(format!("**/{ENV_PREFIX}*"));
    except.extend(ENV_EXAMPLES.iter().map(|e| format!("**/{ENV_PREFIX}{e}")));
    for key in PRIVATE_KEYS {
        kept.push(format!("**/{key}*"));
        except.push(format!("**/{key}*{PUBLIC}"));
    }
    for dir in DIRS {
        kept.push(format!("**/{dir}"));
        kept.push(format!("**/{dir}/**"));
    }
    for word in WORDS {
        kept.push(format!("**/*{word}*"));
        except.extend(CODE_EXTS.iter().map(|ext| format!("**/*{word}.{ext}")));
    }
    (kept, except)
}

/// What a secret looks like inside a text: a private key block with the start of its body (a header alone, in prose, is
/// none), a cloud key id, a GitHub token, a Slack token.
static CONTENT: std::sync::LazyLock<regex::RegexSet> =
    std::sync::LazyLock::new(|| regex::RegexSet::new(PATTERNS).expect("fixed patterns"));

const PATTERNS: [&str; 4] = [
    r"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----\r?\n[A-Za-z0-9+/=]{16,}(?:\r?\n[A-Za-z0-9+/=]+)*",
    r"\bAKIA[0-9A-Z]{16}\b",
    r"\bgh[pousr]_[A-Za-z0-9]{36,}",
    r"\bxox[abprs]-[A-Za-z0-9-]{10,}",
];

/// How each pattern starts.
const STARTS: [&str; 8] = [
    "-----BEGIN ",
    "AKIA",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "xox",
];

/// A cheap test: the byte of TEXT where the first start of a pattern is. None: TEXT holds no secret.
pub fn start(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    (0..bytes.len()).find(|&i| {
        matches!(bytes[i], b'-' | b'A' | b'g' | b'x')
            && STARTS.iter().any(|s| bytes[i..].starts_with(s.as_bytes()))
    })
}

/// The places of the secrets that TEXT holds, as ranges of bytes.
pub fn spans(text: &str) -> Vec<std::ops::Range<usize>> {
    static EACH: std::sync::LazyLock<Vec<regex::Regex>> = std::sync::LazyLock::new(|| {
        let each = PATTERNS.iter().map(|p| regex::Regex::new(p));
        each.collect::<Result<_, _>>().expect("fixed patterns")
    });
    let found = EACH.iter().flat_map(|r| r.find_iter(text));
    found.map(|m| m.range()).collect()
}

/// Whether BYTES hold a secret, whatever the name of their file: such a file is not listed, and its text is given to no
/// agent and copied nowhere.
pub fn content(bytes: &[u8]) -> bool {
    CONTENT.is_match(&String::from_utf8_lossy(bytes))
}
/// The list as one text: it changes when the list does. Who keeps something that depends on the list looks at it again
/// when this differs from what it last saw.
pub fn version() -> String {
    format!(
        "{NAMES:?}{PLACES:?}{SUFFIXES:?}{ENV_PREFIX}{ENV_EXAMPLES:?}{CONFIGURED:?}{PRIVATE_KEYS:?}{PUBLIC}\
         {DIRS:?}{WORDS:?}{CODE_EXTS:?}"
    )
}

fn has_word(name: &str, word: &str) -> bool {
    name.match_indices(word).any(|(at, _)| {
        let starts = at == 0 || matches!(name.as_bytes()[at - 1], b'.' | b'_' | b'-');
        let rest = &name[at + word.len()..];
        let ends = rest.is_empty() || rest.starts_with('.') || rest.starts_with('~');
        starts
            && ends
            && !rest
                .strip_prefix('.')
                .is_some_and(|e| CODE_EXTS.contains(&e))
    })
}

/// [`named`] as git's glob patterns, for a `git` call that must leave the secret files out itself. Each is whole, from
/// the top of the tree, and is meant with the magic `glob` and `icase`. Git has no "but not", so the exceptions of the
/// list are written as the names that they leave.
pub fn globs() -> Vec<String> {
    let mut any: Vec<String> = NAMES
        .iter()
        .filter(|n| !CONFIGURED.contains(n))
        .chain(PLACES)
        .map(|n| n.to_string())
        .collect();
    any.extend(SUFFIXES.iter().map(|s| format!("*{s}")));
    any.extend(
        not_one_of(ENV_EXAMPLES)
            .into_iter()
            .map(|tail| format!("{ENV_PREFIX}{tail}")),
    );
    for key in PRIVATE_KEYS {
        any.extend(
            not_ending(PUBLIC)
                .into_iter()
                .map(|tail| format!("{key}{tail}")),
        );
    }
    for dir in DIRS {
        any.extend([dir.to_string(), format!("{dir}/**")]);
    }
    let not_code = not_one_of(CODE_EXTS);
    for word in WORDS {
        for before in ["", "*[._-]"] {
            let w = format!("{before}{word}");
            any.extend([w.clone(), format!("{w}~*")]);
            any.extend(not_code.iter().map(|tail| format!("{w}.{tail}")));
        }
    }
    let mut out: Vec<String> = any.into_iter().map(|g| format!("**/{g}")).collect();
    for name in CONFIGURED {
        out.extend([name.to_string(), format!("**/.*/**/{name}")]);
    }
    out
}

/// Glob tails that match each text that does not end with SUFFIX.
fn not_ending(suffix: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (at, c) in suffix.char_indices().rev() {
        let end = &suffix[at + c.len_utf8()..];
        // the text is exactly what was matched so far, or has another character before it
        out.push(end.to_string());
        out.push(format!("*[!{c}]{end}"));
    }
    out
}

/// Glob tails that match each text that is none of WORDS (plain letters).
fn not_one_of(words: &[&str]) -> Vec<String> {
    let starts: std::collections::BTreeSet<&str> = words
        .iter()
        .flat_map(|w| (0..=w.len()).map(move |i| &w[..i]))
        .collect();
    let mut out = Vec::new();
    for start in &starts {
        let next: String = starts
            .iter()
            .filter(|s| s.len() == start.len() + 1 && s.starts_with(start))
            .filter_map(|s| s.chars().last())
            .collect();
        if !words.contains(start) {
            out.push(start.to_string());
        }
        out.push(match next.is_empty() {
            true => format!("{start}?*"),
            false => format!("{start}[!{next}]*"),
        });
    }
    out
}

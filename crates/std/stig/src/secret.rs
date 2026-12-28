//! The one list of the names of secret files (docs/develop/hub.md, "Private files"). A file with such a name is a
//! secret by what it is, whatever it holds: the search does not index it, a step snapshot does not take it, the hub
//! keeps no text of it. It is not the user's deny list, which has its own owner (`norn`), and it looks at no content.
//!
//! Only names, no disk and no store: the hub, the editor and the sandbox ask the same question.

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

/// `.env.local` and its like.
const ENV_PREFIX: &str = ".env.";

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

/// Whether PATH (`/`-separated) names a secret file. Capital letters do not count.
pub fn named(path: &str) -> bool {
    pattern(path).is_some()
}

/// The pattern of the list that PATH matches, to say why a file is kept out (`*.pem`, `auth.json`, `.ssh/`, the word
/// `netrc`); none when its name is not one of a secret file.
pub fn pattern(path: &str) -> Option<String> {
    let lower = path.to_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let placed = |p: &str| {
        lower
            .strip_suffix(p)
            .is_some_and(|head| head.is_empty() || head.ends_with('/'))
    };
    let key = |k: &&&str| name.starts_with(**k) && !name.ends_with(PUBLIC);
    let own = |p: &&&str| name == **p;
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
            name.starts_with(ENV_PREFIX)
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

/// [`named`] as git's glob patterns, for a `git` call that must leave the secret files out itself. Each is relative to
/// any folder (put `**/` before it) and is meant with the magic `glob` and `icase`. Git has no "but not", so the two
/// exceptions of the list are written as the names that they leave.
pub fn globs() -> Vec<String> {
    let mut out: Vec<String> = NAMES.iter().chain(PLACES).map(|n| n.to_string()).collect();
    out.extend(SUFFIXES.iter().map(|s| format!("*{s}")));
    out.push(format!("{ENV_PREFIX}*"));
    for key in PRIVATE_KEYS {
        out.extend(
            not_ending(PUBLIC)
                .into_iter()
                .map(|tail| format!("{key}{tail}")),
        );
    }
    for dir in DIRS {
        out.extend([dir.to_string(), format!("{dir}/**")]);
    }
    let not_code = not_one_of(CODE_EXTS);
    for word in WORDS {
        for before in ["", "*[._-]"] {
            let w = format!("{before}{word}");
            out.extend([w.clone(), format!("{w}~*")]);
            out.extend(not_code.iter().map(|tail| format!("{w}.{tail}")));
        }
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

//! `deps` on a stage (`docs/guide/job-packs.md`, "Fetching what a job needs"): the stage's preset has a `[fetch]` table, and
//! `deps = true` (or `deps = { pins = [...] }`) turns it into one fetch artifact `deps-<preset>`, shared by every stage of
//! the preset that asks, and into the stage's use of it: the `uses` entry, the `use-env` and, before the stage's own `run`,
//! the preset's `prepare`. Pure: the pack's entries in, the pack's entries out.

use forseti::Canon;

use crate::jobs::{Class, Cx, Entry, LintError, Use};
use crate::preset::{self, FetchDecl};

/// What a stage may override of the preset's fetch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Overrides {
    pins: Option<Vec<String>>,
    config: Option<Vec<String>>,
    tree: Option<Vec<String>>,
}

/// One preset's fetch artifact as the stages ask for it.
struct Wanted {
    preset: String,
    toolchain: String,
    over: Overrides,
    line: u32,
    first: String,
    decl: FetchDecl,
    /// The resolving fetch: for a stage that writes a lock file of the preset.
    resolve: bool,
}

/// The key of an output-keyed stage's entry that holds the words the pack reader puts before its commands (the fetch's
/// `prepare`). The stage's `run` has them already; the hub puts them before the commands of the build phase. No pack sets it.
pub const PREPARE: &str = "prepare";

/// The name of the fetch artifact of PRESET.
pub(crate) fn artifact_name(preset: &str) -> String {
    // a plain word: a mount's name has no `:`
    format!("deps-{preset}")
}

/// Whether NAME is the resolving fetch artifact of PRESET (it writes the lock, so no list made from the lock can be its).
pub fn is_resolving_fetch(name: &str, preset: &str) -> bool {
    name == resolve_name(preset)
}

/// The name of the resolving fetch artifact of PRESET: the one a stage that writes the preset's lock file uses.
fn resolve_name(preset: &str) -> String {
    format!("deps-{preset}-resolve")
}

/// Whether the stage's `writes` globs name a lock file of the preset (the last path segment of a glob is the file's name).
fn writes_a_lock(stage: &Entry, decl: &FetchDecl) -> bool {
    if decl.resolve_steps.is_empty() {
        return false;
    }
    let Some(writes) = stage.raw.get("writes").and_then(strs) else {
        return false;
    };
    writes.iter().any(|g| {
        decl.lock_files
            .iter()
            .any(|f| g.rsplit('/').next() == Some(f.as_str()))
    })
}

fn bad(cx: &mut Cx, line: u32, msg: String) {
    cx.errs.push(LintError {
        file: cx.file.to_string(),
        line,
        msg,
    });
}

fn strs(c: &Canon) -> Option<Vec<String>> {
    match c {
        Canon::List(l) => l
            .iter()
            .map(|x| match x {
                Canon::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// The overrides of a stage's `deps` value: none for `true`, and `false` asks for nothing.
fn overrides(cx: &mut Cx, stage: &Entry, deps: &Canon) -> Option<Option<Overrides>> {
    match deps {
        Canon::Bool(true) => Some(Some(Overrides::default())),
        Canon::Bool(false) => Some(None),
        Canon::Plist(kv) => {
            let mut o = Overrides::default();
            for (k, v) in kv {
                let list = strs(v);
                match (k.as_str(), list) {
                    ("pins", Some(l)) => o.pins = Some(l),
                    ("config", Some(l)) => o.config = Some(l),
                    ("tree", Some(l)) => o.tree = Some(l),
                    _ => {
                        bad(
                            cx,
                            stage.line,
                            format!(
                                "`deps` in `{}` takes `pins`, `config` and `tree`, each a list of strings: `{k}` is not one",
                                stage.name
                            ),
                        );
                        return None;
                    }
                }
            }
            Some(Some(o))
        }
        _ => {
            bad(
                cx,
                stage.line,
                format!(
                    "`deps` in `{}` is `true` or `{{ pins = [..], config = [..], tree = [..] }}`",
                    stage.name
                ),
            );
            None
        }
    }
}

/// A word for a shell, quoted when it holds anything but plain characters.
fn quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn str_list(v: &[String]) -> Canon {
    Canon::List(v.iter().map(|s| Canon::Str(s.clone())).collect())
}

fn set(kv: &mut Vec<(String, Canon)>, key: &str, v: Canon) {
    match kv.iter_mut().find(|(k, _)| k == key) {
        Some(slot) => slot.1 = v,
        None => kv.push((key.to_string(), v)),
    }
}

/// The fetch artifact of W: its entry as a hand-written `[[artifact]]` would read.
fn artifact(w: &Wanted) -> Entry {
    let d = &w.decl;
    let name = if w.resolve {
        resolve_name(&w.preset)
    } else {
        artifact_name(&w.preset)
    };
    let steps = if w.resolve {
        &d.resolve_steps
    } else {
        &d.steps
    };
    // the resolving fetch reads its own lists where the preset gives them (`resolve-pins`, …), else the locked one's
    let base = |own: &Vec<String>, locked: &Vec<String>| {
        if w.resolve && !own.is_empty() {
            own.clone()
        } else {
            locked.clone()
        }
    };
    let pins = w
        .over
        .pins
        .clone()
        .unwrap_or_else(|| base(&d.resolve_pins, &d.pins));
    let config = w
        .over
        .config
        .clone()
        .unwrap_or_else(|| base(&d.resolve_config, &d.config));
    let tree = w
        .over
        .tree
        .clone()
        .unwrap_or_else(|| base(&d.resolve_tree, &d.tree));
    let none = d.pinned.as_deref() == Some("none");
    let refresh = none.then(|| "7d".to_string());
    let mut raw = vec![
        ("name".to_string(), Canon::Str(name.clone())),
        ("kind".to_string(), Canon::Str("fetch".into())),
        ("toolchain".to_string(), Canon::Str(w.toolchain.clone())),
        ("preset".to_string(), Canon::Str(w.preset.clone())),
        ("hosts".to_string(), str_list(&d.hosts)),
        ("pins".to_string(), str_list(&pins)),
        ("config".to_string(), str_list(&config)),
        ("tree".to_string(), str_list(&tree)),
        (
            "steps".to_string(),
            Canon::List(steps.iter().map(|s| str_list(s)).collect()),
        ),
    ];
    if !d.fetch_env.is_empty() {
        raw.push((
            "env".to_string(),
            Canon::Plist(
                d.fetch_env
                    .iter()
                    .map(|(k, v)| (k.clone(), Canon::Str(v.clone())))
                    .collect(),
            ),
        ));
    }
    if let Some(r) = &refresh {
        raw.push(("pinned".to_string(), Canon::Str("none".into())));
        raw.push(("refresh".to_string(), Canon::Str(r.clone())));
    }
    Entry {
        name,
        kind: Some("fetch".into()),
        toolchain: Some(w.toolchain.clone()),
        caches: vec![],
        uses: vec![],
        needs: vec![],
        class: Class::IoHeavy,
        host: false,
        preset: Some(w.preset.clone()),
        outputs_pool: true,
        outputs_share: String::new(),
        outputs_mode: forseti::OutputsMode::Keep,
        outputs_from: None,
        may_build: false,
        after: vec![],
        tmp_disk: false,
        inputs: vec![],
        key_ignore: vec![],
        outputs: vec![],
        split: None,
        parser: None,
        progress: None,
        select: None,
        hosts: d.hosts.clone(),
        pins,
        config,
        tree,
        refresh,
        pinned: none.then(|| "none".to_string()),
        closure: vec![],
        wrapped: 0,
        compiles: String::new(),
        raw: Canon::Plist(raw),
        line: w.line,
    }
}

/// Expands every stage's `deps`: the fetch artifacts are added to ARTIFACTS, and each asking stage gets its use, its
/// environment and its `prepare`. A refusal names the stage's line.
pub(crate) fn expand(cx: &mut Cx, stages: &mut [Entry], artifacts: &mut Vec<Entry>) {
    let mut wanted: Vec<Wanted> = vec![];
    for s in stages.iter_mut() {
        let Some(deps) = s.raw.get("deps").cloned() else {
            continue;
        };
        let Some(over) = overrides(cx, s, &deps) else {
            continue;
        };
        if let Canon::Plist(kv) = &mut s.raw {
            kv.retain(|(k, _)| k != "deps");
        }
        let Some(over) = over else {
            continue;
        };
        let Some(pname) = s.preset.clone() else {
            bad(
                cx,
                s.line,
                format!(
                    "`deps` in `{}` needs a `preset` whose `[fetch]` table says what to fetch",
                    s.name
                ),
            );
            continue;
        };
        let Some(decl) = preset::builtin(&pname).and_then(|p| p.fetch) else {
            bad(
                cx,
                s.line,
                format!(
                    "`deps` in `{}`: the preset `{pname}` has no `[fetch]` table (only a built-in preset fetches)",
                    s.name
                ),
            );
            continue;
        };
        if decl.steps.is_empty() {
            bad(
                cx,
                s.line,
                format!(
                    "`deps` in `{}`: the preset `{pname}` fetches a list of files, which is an artifact's `preset`, not a stage's `deps`",
                    s.name
                ),
            );
            continue;
        }
        let Some(toolchain) = s.toolchain.clone() else {
            bad(
                cx,
                s.line,
                format!(
                    "`deps` in `{}` needs a `toolchain`: the fetch runs in the stage's image",
                    s.name
                ),
            );
            continue;
        };
        let run_given = matches!(s.raw.get("run"), Some(Canon::List(l)) if !l.is_empty());
        if !decl.prepare.is_empty() && !run_given {
            bad(
                cx,
                s.line,
                format!(
                    "`deps` in `{}` needs a `run`: the preset's `prepare` goes before it",
                    s.name
                ),
            );
            continue;
        }
        let resolve = writes_a_lock(s, &decl);
        let aname = if resolve {
            resolve_name(&pname)
        } else {
            artifact_name(&pname)
        };
        match wanted
            .iter()
            .find(|w| w.preset == pname && w.resolve == resolve)
        {
            Some(w) => {
                let differs = if w.toolchain != toolchain {
                    Some("toolchain")
                } else if w.over.pins != over.pins {
                    Some("pins")
                } else if w.over.config != over.config {
                    Some("config")
                } else if w.over.tree != over.tree {
                    Some("tree")
                } else {
                    None
                };
                if let Some(what) = differs {
                    let first = w.first.clone();
                    bad(
                        cx,
                        s.line,
                        format!(
                            "`{}` and `{first}` ask for different `{aname}` fetches (their `{what}` differ): the stages of one preset share one",
                            s.name
                        ),
                    );
                    continue;
                }
            }
            None => wanted.push(Wanted {
                preset: pname.clone(),
                toolchain,
                over,
                line: s.line,
                first: s.name.clone(),
                decl: decl.clone(),
                resolve,
            }),
        }
        // the stage's use, its environment and its prepare
        let at = decl.use_at.clone();
        s.uses.push(Use {
            artifact: aname.clone(),
            how: decl.use_mode.clone(),
            at: at.clone(),
            keyed: true,
        });
        let sub = |t: &str| t.replace("{art}", &format!("{{art:{aname}}}"));
        if let Canon::Plist(kv) = &mut s.raw {
            let mut use_entry = vec![
                ("artifact".to_string(), Canon::Str(aname.clone())),
                ("use".to_string(), Canon::Str(decl.use_mode.clone())),
            ];
            if let Some(a) = &at {
                use_entry.push(("at".to_string(), Canon::Str(a.clone())));
            }
            match kv.iter_mut().find(|(k, _)| k == "uses") {
                Some((_, Canon::List(l))) => l.push(Canon::Plist(use_entry)),
                _ => set(kv, "uses", Canon::List(vec![Canon::Plist(use_entry)])),
            }
            let mut env: Vec<(String, Canon)> = match kv.iter().find(|(k, _)| k == "env") {
                Some((_, Canon::Plist(e))) => e.clone(),
                _ => vec![],
            };
            for (k, v) in &decl.use_env {
                // the stage's own value wins
                if !env.iter().any(|(ek, _)| ek == k) {
                    env.push((k.clone(), Canon::Str(sub(v))));
                }
            }
            if !decl.use_env.is_empty() {
                set(kv, "env", Canon::Plist(env));
            }
            if !decl.prepare.is_empty() {
                let script = decl
                    .prepare
                    .iter()
                    .map(|argv| {
                        argv.iter()
                            .map(|a| quote(&sub(a)))
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .chain(["exec \"$@\"".to_string()])
                    .collect::<Vec<_>>()
                    .join(" && ");
                let before = vec![
                    Canon::Str("sh".into()),
                    Canon::Str("-c".into()),
                    Canon::Str(script),
                    Canon::Str("sh".into()),
                ];
                // the hub puts it before the commands of the build phase
                if matches!(kv.iter().find(|(k, _)| k == "keys"), Some((_, Canon::Str(k))) if k == "output")
                {
                    set(kv, PREPARE, Canon::List(before.clone()));
                }
                if let Some((_, Canon::List(run))) = kv.iter_mut().find(|(k, _)| k == "run") {
                    s.wrapped += before.len();
                    run.splice(0..0, before);
                }
            }
        }
    }
    for w in &wanted {
        let name = if w.resolve {
            resolve_name(&w.preset)
        } else {
            artifact_name(&w.preset)
        };
        if artifacts.iter().any(|a| a.name == name) || stages.iter().any(|s| s.name == name) {
            bad(
                cx,
                w.line,
                format!("the name `{name}` is used twice (`deps` makes an artifact of it)"),
            );
            continue;
        }
        artifacts.push(artifact(w));
    }
}

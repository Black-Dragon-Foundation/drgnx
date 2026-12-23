//! The placeholders of an argv or an environment, expanded on the runner, where the paths are.
//!
//! `{src}` (the source), `{out}` (an artifact build's output folder), `{prev}` (a fetch build's copy of the newest earlier
//! folder of the same entry), `{build}` (the build folder), `{art:NAME}` (an
//! artifact the job uses), `{cache:NAME}` (a named cache), `{input.NAME}` (an input), `{jobs}` (the job's parallelism),
//! `{deadline}` (epoch seconds), `{island}` (the timing island's CPUs), `{gate:NAME}` (an author's read-only view of the
//! gate's partition of a cache) and `{key:NAME}` (a key, in an environment only).
//!
//! - An unknown or unset placeholder is an error that names it; nothing expands to an empty string. The error is the
//!   pack's refusal (its detail is `infra::PACK`): the attempt ends `infra: pack`, which never strikes the runner.
//! - `{{` and `}}` are a literal brace. A brace pair that is not a lowercase word (`{}`, `${HOME}`, `{1,2}`) is literal
//!   text and stays.
//! - **A key's value never gets here.** `{key:NAME}` is the whole value of an environment entry, and what comes back is
//!   the key's name and the variable it goes to ([`Expanded::keys`], the pairs `drgnx-key exec NAME=VAR` takes): the
//!   value is read by `drgnx-key` inside the container, so it is in no argv, stamp, evidence or log.

use std::collections::{BTreeMap, BTreeSet};

/// What the placeholders stand for on this runner (paths as the job sees them, inside its container).
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    pub src: String,
    /// The artifact build's output folder; none outside a build.
    pub out: Option<String>,
    /// A fetch build's copy of the newest earlier folder of the same fetch (`{prev}`); none outside a fetch.
    pub prev: Option<String>,
    pub build: String,
    /// The stage's declared outputs, each at its fixed path inside (`{out:NAME}`).
    pub outputs: BTreeMap<String, String>,
    pub arts: BTreeMap<String, String>,
    pub caches: BTreeMap<String, String>,
    /// An author's job: the gate's partition of each cache, read-only (`{gate:NAME}`).
    pub gates: BTreeMap<String, String>,
    pub inputs: BTreeMap<String, String>,
    pub jobs: u32,
    pub deadline: u64,
    /// The timing island's CPUs; none: the job has no island.
    pub island: Option<String>,
    /// The names of the keys the job may read.
    pub keys: BTreeSet<String>,
}

/// An environment, expanded: the variables, and the keys that fill the rest `(key name, variable)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Expanded {
    pub vars: Vec<(String, String)>,
    pub keys: Vec<(String, String)>,
}

/// Which placeholder a brace pair is.
enum Part<'a> {
    Text(String),
    Name(&'a str),
}

/// A brace pair's content is a placeholder word: lowercase letters and `-`, then optionally `:` or `.` and a name.
fn is_word(s: &str) -> bool {
    let (head, tail) = match s.find([':', '.']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    !head.is_empty()
        && head.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        && tail.is_none_or(|t| !t.is_empty())
}

fn parts(s: &str) -> Vec<Part<'_>> {
    let mut out: Vec<Part<'_>> = vec![];
    let mut text = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'{' if b.get(i + 1) == Some(&b'{') => {
                text.push('{');
                i += 2;
            }
            b'}' if b.get(i + 1) == Some(&b'}') => {
                text.push('}');
                i += 2;
            }
            b'{' => match s[i + 1..].find('}') {
                Some(n) if is_word(&s[i + 1..i + 1 + n]) => {
                    if !text.is_empty() {
                        out.push(Part::Text(std::mem::take(&mut text)));
                    }
                    out.push(Part::Name(&s[i + 1..i + 1 + n]));
                    i += n + 2;
                }
                _ => {
                    text.push('{');
                    i += 1;
                }
            },
            _ => {
                let ch = s[i..].chars().next().unwrap_or_default();
                text.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    if !text.is_empty() {
        out.push(Part::Text(text));
    }
    out
}

fn lookup(name: &str, ctx: &Ctx) -> Result<String, String> {
    let set = |v: &str, what: &str| {
        if v.is_empty() {
            Err(format!(
                "the placeholder {{{name}}} is not set here ({what})"
            ))
        } else {
            Ok(v.to_string())
        }
    };
    let named = |m: &BTreeMap<String, String>, n: &str, what: &str| {
        m.get(n)
            .ok_or_else(|| format!("the placeholder {{{name}}} names no {what} of this job"))
            .and_then(|v| set(v, what))
    };
    match name {
        "src" => set(&ctx.src, "the source"),
        "build" => set(&ctx.build, "the build folder"),
        "out" => set(
            ctx.out.as_deref().unwrap_or_default(),
            "only an artifact build has an output",
        ),
        "prev" => set(
            ctx.prev.as_deref().unwrap_or_default(),
            "only a fetch build has an earlier folder",
        ),
        "island" => set(
            ctx.island.as_deref().unwrap_or_default(),
            "the job has no island",
        ),
        "jobs" if ctx.jobs > 0 => Ok(ctx.jobs.to_string()),
        "jobs" => Err("the placeholder {jobs} is not set here (no parallelism was granted)".into()),
        "deadline" if ctx.deadline > 0 => Ok(ctx.deadline.to_string()),
        "deadline" => {
            Err("the placeholder {deadline} is not set here (the job has no deadline)".into())
        }
        _ => match name.split_once([':', '.']) {
            Some(("art", n)) if name.as_bytes()[3] == b':' => named(&ctx.arts, n, "artifact"),
            Some(("out", n)) if name.as_bytes()[3] == b':' => named(&ctx.outputs, n, "output"),
            Some(("cache", n)) if name.as_bytes()[5] == b':' => named(&ctx.caches, n, "cache"),
            Some(("gate", n)) if name.as_bytes()[4] == b':' => {
                named(&ctx.gates, n, "gate partition")
            }
            Some(("input", n)) if name.as_bytes()[5] == b'.' => named(&ctx.inputs, n, "input"),
            Some(("key", _)) => Err(format!(
                "the placeholder {{{name}}} is a key: it is allowed only as the whole value of an environment variable"
            )),
            _ => Err(format!(
                "the placeholder {{{name}}} is unknown (write a literal `{{{name}}}` as `{{{{{name}}}}}`)"
            )),
        },
    }
}

/// One string with its placeholders expanded.
fn expand_one(s: &str, ctx: &Ctx) -> Result<String, String> {
    let mut out = String::new();
    for p in parts(s) {
        match p {
            Part::Text(t) => out.push_str(&t),
            Part::Name(n) => out.push_str(&lookup(n, ctx)?),
        }
    }
    Ok(out)
}

/// ARGV of a job that takes part in the machine's jobserver, without the flag that gives the tool its own job count
/// (`-j {jobs}`, `-j{jobs}`, `--jobs {jobs}`, `--jobs={jobs}`, `--build-jobs {jobs}`, `--build-jobs={jobs}`): a cargo
/// that has a count of its own makes its own jobserver and ignores the machine's. The flags after a lone `--` belong to
/// another program and stay. The pack's `{jobs}` still sizes the job's memory (the hub reads the spec's command); only the
/// runner leaves the flag out.
pub fn without_jobs_flag(argv: &[String]) -> Vec<String> {
    const JOBS: &str = "{jobs}";
    const FLAGS: [&str; 3] = ["-j", "--jobs", "--build-jobs"];
    let mut out = Vec::with_capacity(argv.len());
    let mut i = 0;
    let mut own = true;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            own = false;
        }
        if own {
            if FLAGS.contains(&a) && argv.get(i + 1).is_some_and(|n| n == JOBS) {
                i += 2;
                continue;
            }
            let glued = FLAGS.iter().any(|f| {
                a.strip_prefix(f)
                    .is_some_and(|rest| rest == JOBS || rest.strip_prefix('=') == Some(JOBS))
            });
            if glued {
                i += 1;
                continue;
            }
        }
        out.push(if a.contains(char::is_whitespace) {
            script_without_jobs(a)
        } else {
            argv[i].clone()
        });
        i += 1;
    }
    out
}

/// The shell script S without the jobs counts that name `{jobs}`: a `CARGO_BUILD_JOBS={jobs}` word, and a jobs flag with
/// its `{jobs}` (as [`without_jobs_flag`] reads an argv: a flag after a lone `--` of its command stays, and a `&&`, `||`,
/// `;`, `|` or a new line starts a new command). The words are the script's own, split at white space; a quoted word that
/// holds one is not read as a flag.
fn script_without_jobs(s: &str) -> String {
    const JOBS: &str = "{jobs}";
    const FLAGS: [&str; 3] = ["-j", "--jobs", "--build-jobs"];
    let mut words: Vec<(&str, &str)> = vec![];
    let mut rest = s;
    while !rest.is_empty() {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        let gap = after.len() - after.trim_start().len();
        words.push((word, &after[..gap]));
        rest = &after[gap..];
    }
    let mut out = String::with_capacity(s.len());
    let mut own = true;
    let mut i = 0;
    while i < words.len() {
        let (w, gap) = words[i];
        // a new command starts after this word
        let ends = matches!(w, "&&" | "||" | ";" | "|") || w.ends_with(';') || gap.contains('\n');
        if w == "--" {
            own = false;
        }
        let glued = FLAGS.iter().any(|f| {
            w.strip_prefix(f)
                .is_some_and(|rest| rest == JOBS || rest.strip_prefix('=') == Some(JOBS))
        });
        // the words dropped, and the white space after the last of them
        // an environment assignment of the count (`NAME={jobs}`, a tool's own variable) is as much a count as a flag
        let assigned = w.strip_suffix(&format!("={JOBS}")).is_some_and(|n| {
            !n.is_empty() && n.chars().all(|c| c.is_ascii_uppercase() || c == '_')
        });
        let dropped = if assigned || (own && glued) {
            Some((1, gap))
        } else if own && FLAGS.contains(&w) && words.get(i + 1).is_some_and(|n| n.0 == JOBS) {
            Some((2, words[i + 1].1))
        } else {
            None
        };
        let (n, ends) = match dropped {
            Some((n, last)) => {
                // a dropped word keeps the line break that follows it
                if last.contains('\n') {
                    out.push('\n');
                }
                (n, ends || last.contains('\n'))
            }
            None => {
                out.push_str(w);
                out.push_str(gap);
                (1, ends)
            }
        };
        if ends {
            own = true;
        }
        i += n;
    }
    out.trim_end().to_string()
}

/// ARGV with its placeholders expanded. A key placeholder is refused: a key reaches a job only through its environment.
pub fn expand(argv: &[String], ctx: &Ctx) -> villa::Result<Vec<String>> {
    argv.iter()
        .map(|a| {
            let e = expand_one(a, ctx)?;
            if e.is_empty() && !a.is_empty() {
                return Err(format!("{a:?} expands to an empty string"));
            }
            Ok(e)
        })
        .collect::<Result<Vec<_>, String>>()
        .map_err(pack_refusal)
}

/// WHY as the pack's refusal: the job's spec asked for what it may not, never the runner's fault
/// ([`forseti::classify::cant_start`] reads the detail).
fn pack_refusal(why: String) -> villa::Error {
    villa::Error::invalid(why).with_detail(forseti::classify::infra::PACK)
}

/// ENV (`(variable, value)`) with its placeholders expanded; a value that is exactly `{key:NAME}` becomes the key `NAME`
/// for that variable.
pub fn expand_env(env: &[(String, String)], ctx: &Ctx) -> villa::Result<Expanded> {
    expand_env_text(env, ctx).map_err(pack_refusal)
}

fn expand_env_text(env: &[(String, String)], ctx: &Ctx) -> Result<Expanded, String> {
    let mut out = Expanded::default();
    for (var, value) in env {
        let ps = parts(value);
        let keyed: Vec<&&str> = ps
            .iter()
            .filter_map(|p| match p {
                Part::Name(n) if n.starts_with("key:") => Some(n),
                _ => None,
            })
            .collect();
        match (keyed.as_slice(), ps.as_slice()) {
            ([], _) => {
                let v = expand_one(value, ctx)?;
                if v.is_empty() && !value.is_empty() {
                    return Err(format!("{var}={value:?} expands to an empty string"));
                }
                out.vars.push((var.clone(), v));
            }
            ([_], [Part::Name(n)]) => {
                let name = &n["key:".len()..];
                if !ctx.keys.contains(name) {
                    return Err(format!("the key {name:?} is not one this job may read"));
                }
                out.keys.push((name.to_string(), var.clone()));
            }
            _ => {
                return Err(format!(
                    "{var}: a key placeholder is the whole value of a variable, nothing around it"
                ));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Ctx {
        Ctx {
            src: "/work".into(),
            out: Some("/out".into()),
            prev: None,
            build: "/outputs/build".into(),
            outputs: [("tree".to_string(), "/outputs/tree".to_string())].into(),
            arts: [("hub-bin".to_string(), "/art/hub-bin".to_string())].into(),
            caches: [("ccache".to_string(), "/cache/ccache".to_string())].into(),
            gates: [("ccache".to_string(), "/cache-gate/ccache".to_string())].into(),
            inputs: [("seed".to_string(), "/in/seed".to_string())].into(),
            jobs: 6,
            deadline: 1_700_000_000,
            island: None,
            keys: ["T".to_string()].into(),
        }
    }

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    /// [D] (the install proof ipf10) A job in the jobserver gets no `-j N` of its own: cargo, which has a count, would
    /// make its own jobserver and ignore the machine's. Every form of the flag that names `{jobs}` goes, with its value; a
    /// flag with a number of the pack's own, a flag after `--` and every other word stay.
    #[test]
    fn a_jobserver_job_has_no_jobs_flag() {
        for (given, want) in [
            (
                v(&["cargo", "build", "-j", "{jobs}", "--locked"]),
                v(&["cargo", "build", "--locked"]),
            ),
            (
                v(&["cargo", "build", "-j{jobs}", "--jobs={jobs}"]),
                v(&["cargo", "build"]),
            ),
            (
                v(&[
                    "cargo",
                    "nextest",
                    "run",
                    "--build-jobs",
                    "{jobs}",
                    "--jobs",
                    "{jobs}",
                ]),
                v(&["cargo", "nextest", "run"]),
            ),
            (
                v(&["cargo", "nextest", "--build-jobs={jobs}"]),
                v(&["cargo", "nextest"]),
            ),
            (
                v(&["cargo", "test", "-j", "4", "--", "-j", "{jobs}"]),
                v(&["cargo", "test", "-j", "4", "--", "-j", "{jobs}"]),
            ),
            (v(&["make", "-j"]), v(&["make", "-j"])),
        ] {
            assert_eq!(without_jobs_flag(&given), want, "{given:?}");
        }
    }

    /// [D] (the audit of ipf10, group 0 gap) A stage that runs a shell script has its jobs count inside the script: a
    /// `CARGO_BUILD_JOBS={jobs}` before a command, or a `-j {jobs}` of a cargo in it, gives that cargo a count of its own,
    /// and cargo then ignores the machine's jobserver. Each form goes from the script, with its value; a flag after a `--`
    /// of its command, another command's own flag and every other word stay.
    #[test]
    fn a_jobserver_script_has_no_jobs_count() {
        for (given, want) in [
            (
                "CARGO_BUILD_JOBS={jobs} exec bash x.sh \"$@\" --install out",
                "exec bash x.sh \"$@\" --install out",
            ),
            (
                "CARGO_BUILD_JOBS={jobs} bash a.sh --arch x && CARGO_BUILD_JOBS={jobs} bash a.sh --arch y",
                "bash a.sh --arch x && bash a.sh --arch y",
            ),
            (
                "for m in a; do cargo clippy -j {jobs} --offline --manifest-path \"$m\" -- -D warnings || rc=1; done",
                "for m in a; do cargo clippy --offline --manifest-path \"$m\" -- -D warnings || rc=1; done",
            ),
            (
                "cargo build --locked -j {jobs} -p drgnx --bin drgnx; ls",
                "cargo build --locked -p drgnx --bin drgnx; ls",
            ),
            (
                "cargo build --release -j {jobs} -p xtask && cp a b",
                "cargo build --release -p xtask && cp a b",
            ),
            (
                "cargo test -- -j {jobs} ; cargo build -j {jobs}",
                "cargo test -- -j {jobs} ; cargo build",
            ),
            ("cargo build -j 4 --jobs=2", "cargo build -j 4 --jobs=2"),
        ] {
            assert_eq!(
                without_jobs_flag(&v(&["sh", "-c", given, "sh", "{rows}"])),
                v(&["sh", "-c", want, "sh", "{rows}"]),
                "{given}"
            );
        }
    }

    /// A placeholder the job's spec may not use here is the pack's refusal, never the runner's: the error says so in its
    /// detail ([`forseti::classify::infra::PACK`]), in an argv and in an environment alike.
    #[test]
    fn an_unset_placeholder_is_the_packs_refusal() {
        let stage = Ctx {
            build: String::new(),
            out: None,
            ..ctx()
        };
        for e in [
            expand(&v(&["make", "O={build}"]), &stage).unwrap_err(),
            expand(&v(&["echo", "{out:nope}"]), &stage).unwrap_err(),
            expand_env(&[("CARGO_TARGET_DIR".into(), "{build}".into())], &stage).unwrap_err(),
        ] {
            assert_eq!(e.detail(), Some(forseti::classify::infra::PACK), "{e:?}");
        }
    }

    #[test]
    fn every_placeholder_expands_where_it_stands() {
        let c = Ctx {
            island: Some("0-3".into()),
            ..ctx()
        };
        let got = expand(
            &v(&[
                "make",
                "-C{src}",
                "O={build}",
                "T={out:tree}",
                "-j{jobs}",
                "{art:hub-bin}/bin/hub",
                "--cache={cache:ccache}",
                "--secondary={gate:ccache}",
                "--in={input.seed}",
                "--until={deadline}",
                "--cpus={island}",
                "--out={out}",
            ]),
            &c,
        )
        .unwrap();
        assert_eq!(
            got,
            v(&[
                "make",
                "-C/work",
                "O=/outputs/build",
                "T=/outputs/tree",
                "-j6",
                "/art/hub-bin/bin/hub",
                "--cache=/cache/ccache",
                "--secondary=/cache-gate/ccache",
                "--in=/in/seed",
                "--until=1700000000",
                "--cpus=0-3",
                "--out=/out",
            ])
        );
    }

    /// `{prev}` is the runner's read-only copy of the newest earlier folder of the same fetch (an empty folder when
    /// there is none): only a fetch build has it; anywhere else it is the pack's refusal.
    #[test]
    fn prev_is_the_earlier_fetchs_folder_and_only_a_fetchs() {
        let fetch = Ctx {
            prev: Some("/prev".into()),
            ..ctx()
        };
        assert_eq!(
            expand(
                &v(&["cp", "-R", "{prev}/vendor/a", "{out}/vendor/a"]),
                &fetch
            )
            .unwrap(),
            v(&["cp", "-R", "/prev/vendor/a", "/out/vendor/a"])
        );
        let e = expand(&v(&["ls", "{prev}"]), &ctx()).unwrap_err();
        assert_eq!(e.detail(), Some(forseti::classify::infra::PACK), "{e:?}");
        assert!(e.to_string().contains("{prev}"), "{e}");
        assert!(e.to_string().contains("fetch"), "{e}");
    }

    #[test]
    fn an_unknown_placeholder_is_refused_by_name() {
        let e = expand(&v(&["{nope}"]), &ctx())
            .unwrap_err()
            .message()
            .to_string();
        assert!(e.contains("{nope}"), "{e}");
        // a command in a language with braces of its own: the words say how to write them, and that text expands to them
        assert!(e.contains("write a literal `{nope}` as `{{nope}}`"), "{e}");
        assert_eq!(expand(&v(&["${{nope}}"]), &ctx()).unwrap(), v(&["${nope}"]));
        let e = expand(&v(&["{art:missing}"]), &ctx())
            .unwrap_err()
            .message()
            .to_string();
        assert!(e.contains("{art:missing}"), "{e}");
        // an unset one is refused too, and nothing expands to an empty string
        let e = expand(&v(&["{island}"]), &ctx())
            .unwrap_err()
            .message()
            .to_string();
        assert!(e.contains("{island}"), "{e}");
        // an output the stage does not declare is refused by name
        let e = expand(&v(&["{out:nope}"]), &ctx())
            .unwrap_err()
            .message()
            .to_string();
        assert!(e.contains("{out:nope}") && e.contains("output"), "{e}");
        let c = Ctx { out: None, ..ctx() };
        assert!(
            expand(&v(&["{out}"]), &c)
                .unwrap_err()
                .message()
                .contains("{out}")
        );
        let c = Ctx {
            src: String::new(),
            ..ctx()
        };
        assert!(expand(&v(&["{src}"]), &c).is_err());
    }

    #[test]
    fn braces_that_are_not_placeholders_stay() {
        let got = expand(&v(&["${HOME}", "{}", "a{1,2}b", "{{src}}", "x}}"]), &ctx()).unwrap();
        assert_eq!(got, v(&["${HOME}", "{}", "a{1,2}b", "{src}", "x}"]));
    }

    #[test]
    fn a_key_placeholder_outside_env_is_refused() {
        let e = expand(&v(&["--token={key:T}"]), &ctx())
            .unwrap_err()
            .message()
            .to_string();
        assert!(e.contains("{key:T}") && e.contains("environment"), "{e}");
        // in an environment it is the whole value, and only a key the job may read
        let env = vec![
            ("TOKEN".to_string(), "{key:T}".to_string()),
            ("SRC".to_string(), "{src}".to_string()),
        ];
        let got = expand_env(&env, &ctx()).unwrap();
        assert_eq!(got.vars, [("SRC".to_string(), "/work".to_string())]);
        assert_eq!(got.keys, [("T".to_string(), "TOKEN".to_string())]);
        for bad in ["Bearer {key:T}", "{key:T}{key:T}", "{key:U}"] {
            let env = vec![("TOKEN".to_string(), bad.to_string())];
            assert!(expand_env(&env, &ctx()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_key_value_never_reaches_the_expansion() {
        // the expansion holds the key's name and its variable, never a value: there is no value in the context at all
        let env = vec![("TOKEN".to_string(), "{key:T}".to_string())];
        let got = expand_env(&env, &ctx()).unwrap();
        let text = format!("{got:?}");
        assert!(
            text.contains("\"T\"") && text.contains("\"TOKEN\""),
            "{text}"
        );
        assert!(got.vars.is_empty());
    }
}

use super::super::{CACHE, OUTPUT, POINT, PRUNE, RESULTS, TOP, TRIM, UNITS, builtin_names, parse};
use super::*;
use crate::jobs;

const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A pack (its `[caches]` CACHES) with the one stage `s` on the preset NAME: its command RUN and its lines EXTRA.
fn pack(name: &str, caches: &str, run: &str, extra: &str) -> JobPack {
    let text = format!(
        "jobs = 1\nproject = \"t\"\n\n[toolchains.tc]\nimage = \"x@sha256:{D}\"\n\n{caches}\n[[stage]]\nname = \"s\"\n\
         preset = \"{name}\"\ntoolchain = \"tc\"\nrun = {run}\n{extra}\n"
    );
    jobs::load(&text, jobs::FILE).unwrap_or_else(|e| panic!("{e:?}\n{text}"))
}

/// The stage `s` on the built-in preset NAME, resolved.
fn on(name: &str, run: &str, extra: &str) -> ResolvedStage {
    pack(name, "", run, extra).resolved("s").unwrap()
}

/// [D] pure: the report is what the preset's own parser reads. A stage with another parser reads its rows from its log, so it
/// has no report: with one, a run whose rows all passed was red, because the stage never wrote the file.
#[test]
fn a_stage_with_its_own_parser_has_no_report_of_its_preset() {
    for (extra, report) in [
        ("", Some("target/nextest/ci/junit.xml")),
        ("parser = \"junit\"", Some("target/nextest/ci/junit.xml")),
        ("parser = \"tap\"", None),
        (
            "parser = '''regex:^(?P<verdict>PASS|FAIL) (?P<name>\\S+)'''",
            None,
        ),
        ("parser = \"exit\"", None),
    ] {
        let r = on("cargo", "[\"t\"]", extra);
        assert_eq!(r.report.as_deref(), report, "{extra:?}");
    }
}

/// The names of R's caches.
fn cache_names(r: &ResolvedStage) -> Vec<String> {
    match r.entry.get("caches") {
        Some(Canon::List(l)) => l
            .iter()
            .filter_map(|c| match c.get("name") {
                Some(Canon::Str(s)) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => vec![],
    }
}

fn cache(r: &ResolvedStage, name: &str) -> Canon {
    let Some(Canon::List(l)) = r.entry.get("caches") else {
        panic!("no caches: {r:?}");
    };
    l.iter()
        .find(|c| c.get("name") == Some(&Canon::Str(name.into())))
        .unwrap_or_else(|| panic!("no cache {name}: {l:?}"))
        .clone()
}

fn var<'a>(r: &'a ResolvedStage, name: &str) -> Option<&'a str> {
    let all: Vec<_> = r.env.iter().filter(|(k, _)| k == name).collect();
    assert!(all.len() < 2, "{name} is set twice: {all:?}");
    all.first().map(|(_, v)| v.as_str())
}

fn run_of(r: &ResolvedStage) -> Vec<String> {
    words(r.entry.get("run"))
}

/// A project's preset with every key that a job reads, for a stage with `split = "units"`.
const FULL: &str = r#"
tools = ["tool"]
env = { MODE = "a" }
jobs-env = "TOOL_JOBS"
jobs-flag = ["-j", "{jobs}"]
unit-from-argv = '--unit (\S+)'
jobserver = false
used-report = "exec \"$@\""

[outputs.out]
path = "out"
point = { flag = ["--into", "{dir}"] }
mtime = true
reuse = "always"
trim = { prune = { used = "used", key = "-[0-9a-f]{16}", dirs = ["b"] } }

[caches.objects]
kind = "compiler"
env = { OBJECTS = "{cache:objects}" }
size-env = "OBJECTS_SIZE"
sharing = "locked"

[caches.named]
kind = "compiler"
tool = "wrapper"

[units]
command = ["list"]
reader = "lines"
dialect = "args:{name}"

[results]
parser = "junit"
report = "junit.xml"
compile-errors = ["does not compile"]
"#;

/// What becomes of a preset's key.
enum Use {
    /// A changed line (from, to) changes what the job gets.
    Job(&'static str, &'static str),
    /// Another value (from, to) is refused by the preset's reader.
    Refused(&'static str, &'static str),
    /// Where the key is used when it is not here: the pack's reader or the unit-key code, with a test of its own.
    Elsewhere(&'static str),
}

/// One row for each key of the reader's lists that a preset can set for a job.
fn rows() -> Vec<(&'static str, &'static str, Use)> {
    use Use::{Elsewhere, Job, Refused};
    vec![
        (
            "top",
            "name",
            Refused("tools = [\"tool\"]", "name = \"other\"\ntools = [\"tool\"]"),
        ),
        (
            "top",
            "tools",
            Job("tools = [\"tool\"]", "tools = [\"tool\", \"more\"]"),
        ),
        ("top", "env", Job("MODE = \"a\"", "MODE = \"b\"")),
        (
            "top",
            "jobs-env",
            Job(
                "jobs-env = \"TOOL_JOBS\"",
                "jobs-env = [\"TOOL_JOBS\", \"MORE_JOBS\"]",
            ),
        ),
        (
            "top",
            "jobs-flag",
            Job("jobs-flag = [\"-j\"", "jobs-flag = [\"--parallel\""),
        ),
        ("top", "outputs", Job("[outputs.out]", "[outputs.other]")),
        ("top", "caches", Job("[caches.objects]", "[caches.other]")),
        (
            "top",
            "units",
            Job("command = [\"list\"]", "command = [\"other\"]"),
        ),
        (
            "top",
            "results",
            Job("parser = \"junit\"", "parser = \"tap\""),
        ),
        ("top", "unit-from-argv", Job("--unit", "--part")),
        (
            "top",
            "jobserver",
            Job("jobserver = false", "jobserver = true"),
        ),
        (
            "top",
            "used-report",
            Elsewhere("`prune = true`: crate::used"),
        ),
        (
            "top",
            "fresh-only",
            Elsewhere("a stage that may not compile: its runner"),
        ),
        ("top", "fetch", Elsewhere("`deps`: crate::deps")),
        (
            "top",
            "trace",
            Elsewhere("`trace = true`: jobs/tests/rk.rs, and leidangr's trace_spec"),
        ),
        (
            "top",
            "unit-keys",
            Elsewhere("output keys, which are off until after v1"),
        ),
        ("output", "path", Job("path = \"out\"", "path = \"other\"")),
        ("output", "point", Job("--into", "--to")),
        ("output", "mtime", Job("mtime = true", "mtime = false")),
        (
            "output",
            "reuse",
            Job("reuse = \"always\"", "reuse = { lock = [\"x.lock\"] }"),
        ),
        ("output", "trim", Job("used = \"used\"", "used = \"other\"")),
        (
            "point",
            "env",
            Job("{ flag = [\"--into\", \"{dir}\"] }", "{ env = \"OUT\" }"),
        ),
        ("point", "flag", Job("--into", "--to")),
        (
            "point",
            "mount",
            Job("{ flag = [\"--into\", \"{dir}\"] }", "{ mount = true }"),
        ),
        ("trim", "prune", Job("used = \"used\"", "used = \"other\"")),
        ("prune", "used", Job("used = \"used\"", "used = \"other\"")),
        ("prune", "key", Job("{16}", "{8}")),
        ("prune", "dirs", Job("dirs = [\"b\"]", "dirs = [\"c\"]")),
        (
            "cache",
            "kind",
            Job("kind = \"compiler\"\nenv", "kind = \"other\"\nenv"),
        ),
        ("cache", "env", Job("OBJECTS = ", "THINGS = ")),
        ("cache", "size-env", Job("OBJECTS_SIZE", "OBJECTS_MAX")),
        ("cache", "sharing", Job("\"locked\"", "\"private\"")),
        ("cache", "tool", Job("tool = \"wrapper\"\n", "")),
        (
            "units",
            "command",
            Job("command = [\"list\"]", "command = [\"other\"]"),
        ),
        (
            "units",
            "reader",
            Refused("reader = \"lines\"", "reader = \"other\""),
        ),
        ("units", "dialect", Job("args:{name}", "args:-p={name}")),
        (
            "results",
            "parser",
            Job("parser = \"junit\"", "parser = \"tap\""),
        ),
        (
            "results",
            "report",
            Job("report = \"junit.xml\"", "report = \"other.xml\""),
        ),
        (
            "results",
            "compile-errors",
            Job("[\"does not compile\"]", "[\"other\"]"),
        ),
        (
            "results",
            "pass-exits",
            Refused(
                "report = \"junit.xml\"",
                "report = \"junit.xml\"\npass-exits = [4]",
            ),
        ),
    ]
}

/// What a job is made from: the stage without the inlined preset, which is only for the key.
fn job_of(preset: Preset) -> ResolvedStage {
    let mut p = pack("own", "", "[\"tool\", \"go\"]", "split = \"units\"");
    p.presets = vec![preset];
    let mut r = p.resolved("s").unwrap();
    if let Canon::Plist(kv) = &mut r.entry {
        kv.retain(|(k, _)| k != "preset");
    }
    r
}

// [D] pure: what a stage resolves to has only fields of `forseti::artifact::FIELDS`, the list that the key's property row
// walks: the stage's own table, its toolchain and its caches (one of the pack, two that only the preset declares). The claim
// `keep-going` is one of them: another word is another entry
#[test]
fn a_resolved_stage_has_only_fields_of_the_key() {
    let of = |keep_going: bool| {
        let mut p = pack(
            "own",
            "[caches.mine]\nkind = \"other\"\nenv = { MINE = \"{cache:mine}\" }\nbudget-gib = 1\n",
            "[\"tool\", \"go\"]",
            &format!(
                "split = \"units\"\nkeep-going = {keep_going}\ncaches = [\"mine\", \"objects\", \"named\"]"
            ),
        );
        p.presets = vec![parse(FULL, "own.toml", "own").unwrap()];
        p.resolved("s").unwrap()
    };
    let r = of(true);
    let mut tables = vec![("stage", r.entry.clone())];
    tables.extend(r.entry.get("toolchain").map(|t| ("toolchain", t.clone())));
    for c in cache_names(&r) {
        tables.push(("cache", cache(&r, &c)));
    }
    assert_eq!(tables.len(), 5, "{tables:?}");
    for (what, table) in &tables {
        let Canon::Plist(kv) = table else {
            panic!("{what} is no table: {table:?}");
        };
        for (k, _) in kv {
            let k = k.as_str();
            assert!(
                forseti::artifact::FIELDS.contains(&k) || jobs::ENTRY_EXTRA.contains(&k),
                "{what}: `{k}` is not in FIELDS"
            );
        }
    }
    let stops = of(false);
    assert_eq!((r.keep_going, stops.keep_going), (true, false));
    assert_ne!(r.entry, stops.entry);
}

// [D] pure (six fields of the shipped presets were read, were in the key and reached no job): each key that a preset may
// have changes the job, is refused, or is used in a place that its row names; a new key with no row fails here
#[test]
fn every_key_of_a_preset_reaches_the_job() {
    let rows = rows();
    let lists: [(&str, &[&str]); 8] = [
        ("top", TOP),
        ("output", OUTPUT),
        ("point", POINT),
        ("trim", TRIM),
        ("prune", PRUNE),
        ("cache", CACHE),
        ("units", UNITS),
        ("results", RESULTS),
    ];
    let mut bad = vec![];
    for (table, keys) in lists {
        for k in keys {
            if !rows.iter().any(|(t, r, _)| *t == table && r == k) {
                bad.push(format!("{table}.{k} has no row"));
            }
        }
    }
    let base = job_of(parse(FULL, "own.toml", "own").unwrap());
    for (table, key, usage) in &rows {
        let known = lists
            .iter()
            .any(|(t, keys)| t == table && keys.contains(key));
        if !known {
            bad.push(format!("{table}.{key} is no key"));
        }
        let change = |from: &str, to: &str| {
            assert!(
                FULL.contains(from),
                "{table}.{key}: `{from}` is not in the preset"
            );
            parse(&FULL.replacen(from, to, 1), "own.toml", "own")
        };
        match usage {
            Use::Job(from, to) => {
                let changed = change(from, to).unwrap_or_else(|e| panic!("{table}.{key}: {e:?}"));
                if job_of(changed) == base {
                    bad.push(format!("{table}.{key} reaches no job"));
                }
            }
            Use::Refused(from, to) => {
                if change(from, to).is_ok() {
                    bad.push(format!("{table}.{key}: `{to}` is not refused"));
                }
            }
            Use::Elsewhere(place) => assert!(!place.is_empty()),
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

// [D] pure: the image of a stage must have what each built-in preset needs in every stage, and no more: `./gradlew` with no
// `gradle` in the image is a normal project; the stage's own list replaces the preset's, the pack's is always added
#[test]
fn a_preset_names_only_the_programs_that_every_stage_needs() {
    for (name, want) in [
        ("cargo", &["cargo"][..]),
        ("npm", &["node"]),
        ("pnpm", &["node"]),
        ("yarn", &["node"]),
        ("go", &["go"]),
        ("python", &["python3"]),
        ("gradle", &["java"]),
        ("maven", &["java"]),
        ("cmake", &["cmake"]),
        ("zig", &["zig"]),
        ("dotnet", &["dotnet"]),
        ("git", &["git"]),
        ("plain", &[]),
    ] {
        assert_eq!(on(name, "[\"true\"]", "").tools, want, "{name}");
        assert_eq!(on(name, "[\"true\"]", "tools = [\"x\"]").tools, ["x"]);
        assert!(on(name, "[\"true\"]", "tools = []").tools.is_empty());
    }
    let mut p = pack("go", "", "[\"go\", \"build\"]", "");
    p.tools = vec!["sh".into(), "go".into()];
    assert_eq!(p.resolved("s").unwrap().tools, ["go", "sh"]);
    let mut p = pack("go", "", "[\"go\", \"build\"]", "tools = []");
    p.tools = vec!["sh".into()];
    assert_eq!(p.resolved("s").unwrap().tools, ["sh"]);
    p.stages[0].host = true;
    assert!(
        p.resolved("s").unwrap().tools.is_empty(),
        "a host stage has no image"
    );
}

// [D] pure: a stage with no `caches` has the preset caches that need nothing of the image and hide nothing in it. A cache that
// needs a program (sccache is the compiler's wrapper: a build with none in the image fails) and a `packages` cache (an empty
// folder over the image's packages, which a job with no network cannot fill) are there only by name
#[test]
fn a_stage_gets_only_the_preset_caches_that_need_nothing() {
    for (name, want) in [
        ("cargo", &[][..]),
        ("npm", &[]),
        ("pnpm", &[]),
        ("yarn", &[]),
        ("go", &["gocache"]),
        ("python", &[]),
        ("gradle", &[]),
        ("maven", &[]),
        ("cmake", &["ccache"]),
        ("zig", &["zig-global"]),
        ("dotnet", &[]),
        ("git", &[]),
        ("files", &[]),
        ("plain", &[]),
    ] {
        let r = on(name, "[\"true\"]", "");
        assert_eq!(cache_names(&r), want, "{name}");
    }
    assert_eq!(
        builtin_names().count(),
        14,
        "a new preset needs a row above"
    );
    let r = on("cargo", "[\"cargo\", \"build\"]", "");
    assert_eq!(r.tools, ["cargo"], "no sccache is asked of the image");
    let why = |name: &str, why: &str| (name.to_string(), why.to_string());
    assert_eq!(
        r.left_out,
        [
            why("cargo-home", "hides the packages of the image"),
            why("sccache", "needs sccache in the image")
        ]
    );
    assert!(
        on("cargo", "[\"cargo\", \"build\"]", "caches = []")
            .left_out
            .is_empty(),
        "the stage says what it wants"
    );
    // the list of the stage replaces it, an empty one too
    assert!(cache_names(&on("go", "[\"go\", \"vet\"]", "caches = []")).is_empty());
    // a cache whose variables the stage sets itself is not mounted: the tool would not look there
    let own = on("go", "[\"go\", \"vet\"]", "env = { GOCACHE = \"/tmp/x\" }");
    assert!(cache_names(&own).is_empty());
}

// [D] pure: a stage names a cache of its preset that the pack does not declare: it has the preset's fields, the variable of its
// size, and its image must have the cache's program. A field of the pack wins, a variable at a time
#[test]
fn a_stage_names_a_cache_that_only_its_preset_declares() {
    let r = on("cargo", "[\"cargo\", \"build\"]", "caches = [\"sccache\"]");
    let c = cache(&r, "sccache");
    assert_eq!(c.get("kind"), Some(&Canon::Str("compiler".into())));
    assert_eq!(
        c.get("env").and_then(|e| e.get("RUSTC_WRAPPER")),
        Some(&Canon::Str("sccache".into()))
    );
    assert_eq!(
        r.size_env,
        [("sccache".to_string(), "SCCACHE_CACHE_SIZE".to_string())]
    );
    assert_eq!(r.tools, ["cargo", "sccache"]);
    let declared = "[caches.ccache]\nbudget-gib = 2\nenv = { CCACHE_DIR = \"{cache:ccache}/x\" }\n";
    let r = pack("cmake", declared, "[\"true\"]", "caches = [\"ccache\"]")
        .resolved("s")
        .unwrap();
    let env = pairs(cache(&r, "ccache").get("env"));
    assert_eq!(
        env,
        [
            ("CCACHE_DIR".to_string(), "{cache:ccache}/x".to_string()),
            ("CCACHE_BASEDIR".into(), "{src}".into())
        ]
    );
    assert_eq!(cache(&r, "ccache").get("budget-gib"), Some(&Canon::Int(2)));
    // the caches that two containers may not write at once
    for (preset, name) in [("gradle", "gradle-home"), ("maven", "m2")] {
        let r = on(preset, "[\"true\"]", &format!("caches = [\"{name}\"]"));
        assert_eq!(
            cache(&r, name).get("sharing"),
            Some(&Canon::Str("locked".into())),
            "{preset}"
        );
    }
    let e = pack("go", "", "[\"go\", \"vet\"]", "caches = [\"nope\"]")
        .resolved("s")
        .unwrap_err()
        .to_string();
    assert!(e.contains("`s`") && e.contains("`nope`"), "{e}");
}

// [D] pure: `[defaults] caches` is the list of a stage that has none
#[test]
fn the_defaults_name_a_stages_caches() {
    let text = "jobs = 1\nproject = \"t\"\n[defaults]\ncaches = [\"c\"]\n[caches.c]\nkind = \"other\"\n\
                [[stage]]\nname = \"s\"\nrun = [\"true\"]\n[[stage]]\nname = \"none\"\nrun = [\"true\"]\ncaches = []\n";
    let p = jobs::load(text, jobs::FILE).unwrap();
    let r = p.resolved("s").unwrap();
    assert_eq!(
        cache(&r, "c").get("kind"),
        Some(&Canon::Str("other".into()))
    );
    assert!(cache_names(&p.resolved("none").unwrap()).is_empty());
}

// [D] pure: the count of the grant reaches the tool once: in the variables of the preset, when neither the stage's command nor
// its environment has a count of its own; never for a preset whose tool takes the tokens of the machine's jobserver
#[test]
fn the_count_reaches_a_tool_once() {
    for (preset, vars) in [
        ("go", &["GOMAXPROCS"][..]),
        (
            "cmake",
            &["CMAKE_BUILD_PARALLEL_LEVEL", "CTEST_PARALLEL_LEVEL"],
        ),
        ("python", &["PYTEST_XDIST_AUTO_NUM_WORKERS"]),
    ] {
        let r = on(preset, "[\"sh\", \"-c\", \"x\"]", "");
        for v in vars {
            assert_eq!(var(&r, v), Some("{jobs}"), "{preset} {v}");
        }
        assert_eq!(run_of(&r), ["sh", "-c", "x"], "{preset}: no word is added");
        for (run, extra) in [
            ("[\"sh\", \"-c\", \"x -j {jobs}\"]", String::new()),
            (
                "[\"sh\", \"-c\", \"x\"]",
                "env = { MINE = \"{jobs}\" }".into(),
            ),
        ] {
            let r = on(preset, run, &extra);
            for v in vars {
                assert_eq!(var(&r, v), None, "{preset} {v}: {run} {extra}");
            }
        }
        let own = on(
            preset,
            "[\"true\"]",
            &format!("env = {{ {} = \"3\" }}", vars[0]),
        );
        assert_eq!(var(&own, vars[0]), Some("3"), "{preset}");
    }
    let r = on("cargo", "[\"cargo\", \"build\"]", "");
    assert!(r.jobserver);
    assert_eq!(var(&r, "CARGO_BUILD_JOBS"), None);
    assert_eq!(run_of(&r), ["cargo", "build"]);
}

// [D] pure: the toolchain's variables are the stage's own: a count that the toolchain sets is not set again
#[test]
fn a_toolchains_variable_wins_over_the_presets_count() {
    let text = format!(
        "jobs = 1\nproject = \"t\"\n[toolchains.tc]\nimage = \"x@sha256:{D}\"\nenv = {{ GOMAXPROCS = \"2\" }}\n\
         [[stage]]\nname = \"s\"\npreset = \"go\"\ntoolchain = \"tc\"\nrun = [\"go\", \"vet\"]\n"
    );
    let of = |t: &str| jobs::load(t, jobs::FILE).unwrap().resolved("s").unwrap();
    assert_eq!(var(&of(&text), "GOMAXPROCS"), None);
    let other = text.replace("GOMAXPROCS", "OTHER");
    assert_eq!(var(&of(&other), "GOMAXPROCS"), Some("{jobs}"));
}

/// A project's own preset with flags.
fn flagged(run: &str, extra: &str) -> villa::Result<ResolvedStage> {
    let text = "tools = [\"tool\"]\njobs-flag = [\"-j\", \"{jobs}\"]\n[outputs.out]\npath = \"out\"\n\
                point = { flag = [\"--into\", \"{dir}\"] }\n";
    let mut p = pack("own", "", run, extra);
    p.presets = vec![parse(text, "own.toml", "own").unwrap()];
    p.resolved("s")
}

// [D] pure: the flags of a project's preset go after the command's own words and before a lone `--`, when the command is a
// tool of the preset; a word that the stage writes itself is not added again; a script is refused with the words to write
#[test]
fn a_presets_flags_go_into_the_command_of_its_tool() {
    let run = |r: &str| run_of(&flagged(r, "").unwrap());
    assert_eq!(
        run("[\"tool\", \"build\"]"),
        ["tool", "build", "-j", "{jobs}", "--into", "{out:out}"]
    );
    assert_eq!(
        run("[\"bin/tool\", \"test\", \"--\", \"-v\"]"),
        [
            "bin/tool",
            "test",
            "-j",
            "{jobs}",
            "--into",
            "{out:out}",
            "--",
            "-v"
        ]
    );
    assert_eq!(
        run("[\"tool\", \"-j{jobs}\", \"--to={out:out}\"]"),
        ["tool", "-j{jobs}", "--to={out:out}"]
    );
    assert_eq!(
        run("[\"sh\", \"-c\", \"tool -j {jobs} --into {out:out}\"]"),
        ["sh", "-c", "tool -j {jobs} --into {out:out}"]
    );
    let e = flagged("[\"sh\", \"-c\", \"tool build\"]", "")
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("`s`") && e.contains("-j {jobs} --into {out:out}"),
        "{e}"
    );
}

// [D] pure: the words that the reader puts before a stage's command (`prune`) are not the command: the flags go after the
// stage's own words, and its own first word is the tool
#[test]
fn a_wrapped_command_is_read_behind_its_wrapper() {
    let p = pack("cargo", "", "[\"cargo\", \"build\"]", "prune = true");
    let s = &p.stages[0];
    let run = run_of(&p.resolved("s").unwrap());
    assert_eq!(run[s.wrapped..], ["cargo", "build"], "{run:?}");
    assert_eq!(s.wrapped, 4);
}

// [D] pure: the two keys that were only words for a reader are refused with their file and their line, in a preset and in a
// stage's `units`; another stage of the pack stays usable. An unknown word in a stage's `units` keeps its note
#[test]
fn the_words_that_no_program_reads_are_refused() {
    let one = |notes: &[jobs::LintError], file: &str, line: u32, word: &str| {
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!((notes[0].file.as_str(), notes[0].line), (file, line));
        assert!(
            notes[0].msg.starts_with(word) && notes[0].msg.contains("no program reads it"),
            "{notes:?}"
        );
    };
    for (text, word) in [
        (
            "[units]\nreader = \"lines\"\nname = \"the module\"\n",
            "`name`",
        ),
        (
            "[results]\nparser = \"junit\"\nunit = \"suite\"\n",
            "`unit`",
        ),
    ] {
        let p = parse(text, "p.toml", "p").expect(text);
        one(&p.refusals, "p.toml", 3, word);
        assert!(p.notes.is_empty(), "{:?}", p.notes);
    }
    let stage = "jobs = 1\nproject = \"t\"\n[[stage]]\nname = \"s\"\nrun = [\"true\"]\nsplit = \"units\"\n\
                 units = { command = [\"l\"], reader = \"lines\", name = \"x\" }\n\
                 [[stage]]\nname = \"other\"\nrun = [\"true\"]\n";
    one(&jobs::lint(stage, jobs::FILE), jobs::FILE, 7, "`name`");
    let p = jobs::load(stage, jobs::FILE).expect("the rest of the pack is read");
    let refused = |name: &str| p.refused(name, &p.resolve(name).unwrap()).len();
    assert_eq!((refused("s"), refused("other")), (1, 0));
    let quiet = stage.replace(", name = \"x\"", "");
    assert!(jobs::lint(&quiet, jobs::FILE).is_empty());
    assert!(jobs::load(&quiet, jobs::FILE).unwrap().notes.is_empty());
    let unknown = jobs::load(&stage.replace("name = \"x\"", "nme = \"x\""), jobs::FILE).unwrap();
    assert!(unknown.refusals.is_empty(), "{:?}", unknown.refusals);
    one(&unknown.notes, jobs::FILE, 7, "`nme`");
}

// [D] pure: a value of the wrong type is refused, never read as "not set"
#[test]
fn a_value_of_the_wrong_type_is_refused() {
    for text in [
        "jobserver = \"yes\"\n",
        "unit-from-argv = 3\n",
        "used-report = 3\n",
        "jobs-env = 3\n",
        "[caches.c]\nsharing = \"some\"\n",
        "[caches.c]\ntool = \"a b\"\n",
    ] {
        assert!(parse(text, "p.toml", "p").is_err(), "{text}");
    }
}

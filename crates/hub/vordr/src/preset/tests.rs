use super::*;
use crate::jobs::{self, JobPack};
use crate::units::{Unit, lines};

const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The six fixture projects' packs (`test/fixtures/projects/NAME/.drgnx/jobs.toml`).
const FIXTURE_PACKS: [(&str, &str); 6] = [
    (
        "rust",
        include_str!("../../../../../test/fixtures/projects/rust/.drgnx/jobs.toml"),
    ),
    (
        "node",
        include_str!("../../../../../test/fixtures/projects/node/.drgnx/jobs.toml"),
    ),
    (
        "go",
        include_str!("../../../../../test/fixtures/projects/go/.drgnx/jobs.toml"),
    ),
    (
        "python",
        include_str!("../../../../../test/fixtures/projects/python/.drgnx/jobs.toml"),
    ),
    (
        "cmake",
        include_str!("../../../../../test/fixtures/projects/cmake/.drgnx/jobs.toml"),
    ),
    (
        "zig",
        include_str!("../../../../../test/fixtures/projects/zig/.drgnx/jobs.toml"),
    ),
];

/// A preset of the tests' own: one output of each point, a cache, an env.
const FAKE: &str = r#"
tools = ["tool"]
env = { MODE = "preset", KEEP = "yes" }

[outputs.out]
path = "out"
point = { env = "OUT_DIR" }
mtime = true
reuse = "always"
trim = { prune = { used = "used", key = "-[0-9a-f]{16}", dirs = ["b"] } }

[outputs.mounted]
path = "mounted"
point = { mount = true }
reuse = { lock = ["tool.lock"] }

[caches.store]
kind = "packages"
env = { STORE = "{cache:store}" }

[results]
parser = "junit"
"#;

fn fake() -> Preset {
    parse(FAKE, "presets/fake.toml", "fake").unwrap()
}

fn pack_with(preset: Option<Preset>, stage_extra: &str) -> JobPack {
    let text = format!(
        r#"jobs = 1
project = "t"

[toolchains.tc]
image = "x@sha256:{D}"

[[stage]]
name = "s"
preset = "fake"
toolchain = "tc"
run = ["true"]
{stage_extra}
"#
    );
    let mut p = jobs::load(&text, jobs::FILE).unwrap();
    p.presets = preset.into_iter().collect();
    p
}

fn resolved(p: &JobPack) -> ResolvedStage {
    p.resolved("s").unwrap()
}

#[test]
fn every_builtin_preset_lints_clean() {
    let names: Vec<_> = builtin_names().collect();
    assert_eq!(names.len(), 14, "{names:?}");
    for n in names {
        let text = builtin_text(n).unwrap();
        let p = parse(text, &format!("presets/{n}.toml"), n).unwrap_or_else(|e| {
            panic!(
                "{n}: {}",
                e.iter()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        });
        assert_eq!(p.name, n);
        assert!(builtin(n).is_some());
    }
}

// [D] pure (runner disk spec §5.3): a cache names its tool's size variable; the compiler caches of the built-in presets
// name theirs, it reaches the key's canon, and a size-env that is no string is refused with its line
#[test]
fn a_preset_size_env_parses() {
    let p = parse(
        "[caches.objects]\nkind = \"compiler\"\nsize-env = \"SCCACHE_CACHE_SIZE\"\n",
        "p.toml",
        "p",
    )
    .unwrap();
    assert_eq!(p.caches[0].size_env.as_deref(), Some("SCCACHE_CACHE_SIZE"));
    let size_env = |preset: &str, cache: &str| {
        builtin(preset)
            .unwrap()
            .caches
            .iter()
            .find(|c| c.name == cache)
            .and_then(|c| c.size_env.clone())
    };
    assert_eq!(
        size_env("cargo", "sccache").as_deref(),
        Some("SCCACHE_CACHE_SIZE")
    );
    assert_eq!(
        size_env("cmake", "ccache").as_deref(),
        Some("CCACHE_MAXSIZE")
    );
    assert_eq!(size_env("cargo", "cargo-home"), None);
    let Some(Canon::List(caches)) = canon(&p).get("caches").cloned() else {
        panic!("no caches in the canon");
    };
    assert_eq!(
        caches[0].get("size-env"),
        Some(&Canon::Str("SCCACHE_CACHE_SIZE".into()))
    );
    let e = parse("[caches.o]\nsize-env = 3\n", "p.toml", "p").unwrap_err();
    assert_eq!(e[0].line, 2, "{e:?}");
}

#[test]
fn a_preset_with_an_unknown_key_or_reader_is_refused_with_its_line() {
    let e = parse("tools = []\nbogus = 1\n", "p.toml", "p").unwrap_err();
    assert_eq!(
        (e[0].line, e[0].msg.as_str()),
        (2, "unknown key `bogus` in the preset")
    );
    let e = parse("[units]\nreader = \"nope\"\n", "p.toml", "p").unwrap_err();
    assert!(e[0].msg.contains("`reader` is"), "{e:?}");
}

#[test]
fn every_fixture_project_lints_clean() {
    for (name, text) in FIXTURE_PACKS {
        let errs = jobs::lint(text, jobs::FILE);
        assert!(errs.is_empty(), "{name}: {errs:?}");
        let pack = jobs::load(text, jobs::FILE).unwrap();
        assert!(pack.gate.is_some(), "{name} has a [gate]");
        for s in &pack.stages {
            assert!(
                pack.resolve(&s.name).is_ok(),
                "{name}/{}: its preset resolves",
                s.name
            );
        }
        let stages: Vec<_> = pack.stages.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(stages, ["build", "test", "lint"], "{name}");
    }
}

/// (Task 37) A project whose stages name no preset runs plain: the cmake fixture with its `preset` lines removed
/// resolves every stage to the built-in `plain` (no output folder, no unit listing), and its stages still run.
#[test]
fn a_project_with_no_preset_runs_plain() {
    let (_, text) = FIXTURE_PACKS[4];
    let bare: String = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("preset ="))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(!bare.contains("preset ="));
    assert_eq!(text.lines().count() - bare.lines().count(), 3);
    let pack = jobs::load(&bare, jobs::FILE).unwrap();
    assert_eq!(pack.stages.len(), 3);
    for s in &pack.stages {
        let r = pack.resolved(&s.name).unwrap();
        assert_eq!(r.preset, "plain", "{}", s.name);
        assert!(!r.from_project, "{}", s.name);
        assert!(r.outputs.is_empty(), "{}: no folder", s.name);
        assert!(r.entry.get("units").is_none(), "{}: one unit", s.name);
        assert_eq!(
            Some(r.entry),
            pack.merged(&s.name).ok(),
            "{}: `plain` adds nothing to the key",
            s.name
        );
    }
}

#[test]
fn an_outputs_point_reuse_and_trim_parse() {
    let p = fake();
    let out = |n: &str| p.outputs.iter().find(|o| o.name == n).unwrap();
    assert_eq!(out("out").point, Point::Env("OUT_DIR".into()));
    assert_eq!(out("mounted").point, Point::Mount);
    assert_eq!(out("mounted").reuse, Reuse::Lock(vec!["tool.lock".into()]));
    assert_eq!(
        out("out").trim.prune.as_ref().map(|p| p.dirs.clone()),
        Some(vec!["b".to_string()])
    );
}

#[test]
fn a_stage_field_overrides_its_preset() {
    // the preset's env and parser fill in what the stage leaves out
    let p = pack_with(Some(fake()), "");
    let r = resolved(&p);
    assert_eq!(r.parser.as_deref(), Some("junit"));
    assert!(r.env.contains(&("MODE".into(), "preset".into())));
    // the stage's own fields win, field by field; the rest stays the preset's
    let p = pack_with(
        Some(fake()),
        "parser = \"exit\"\nenv = { MODE = \"stage\" }",
    );
    let r = resolved(&p);
    assert_eq!(r.parser.as_deref(), Some("exit"));
    assert!(
        r.env.contains(&("MODE".into(), "stage".into())),
        "{:?}",
        r.env
    );
    assert!(r.env.contains(&("KEEP".into(), "yes".into())));
    assert_eq!(r.env.iter().filter(|(k, _)| k == "MODE").count(), 1);
}

/// [`fake`] with a `[units]` table.
fn fake_with_units() -> Preset {
    let text = format!(
        "{FAKE}\n[units]\ncommand = [\"list\"]\nreader = \"lines\"\ndialect = \"args:{{name}}\"\n"
    );
    parse(&text, "presets/fake.toml", "fake").unwrap()
}

// [D] pure (the preset's `[units]` reached no stage: a split stage without its own `units` listed nothing): a stage with
// `split = "units"` has its preset's units; a `units` table of its own replaces the preset's whole (its listing has its own
// dialect or none); a stage that is not split has none
#[test]
fn a_split_stage_has_its_presets_units() {
    let units = |extra: &str| {
        let p = pack_with(Some(fake_with_units()), extra);
        p.resolve("s").unwrap().get("units").cloned()
    };
    let s = |v: &str| Some(Canon::Str(v.into()));
    let of_preset = units("split = \"units\"").expect("the preset's units");
    assert_eq!(
        of_preset.get("command").cloned(),
        Some(strs(&["list".to_string()]))
    );
    assert_eq!(of_preset.get("reader").cloned(), s("lines"));
    assert_eq!(of_preset.get("dialect").cloned(), s("args:{name}"));
    let own = units("split = \"units\"\nunits = { command = [\"mine\"], reader = \"lines\" }")
        .expect("its own units");
    assert_eq!(
        own.get("command").cloned(),
        Some(strs(&["mine".to_string()]))
    );
    assert_eq!(own.get("dialect"), None);
    assert_eq!(units(""), None, "the stage keeps one record");
}

// [D] pure: `split = "units"` with no way to list units is refused, with the stage's name: when the pack is read for a
// built-in preset or none, and when the stage is resolved for a project's own preset
#[test]
fn a_split_stage_with_no_units_is_refused() {
    let p = pack_with(Some(fake()), "split = \"units\"");
    let e = p.resolve("s").unwrap_err().to_string();
    assert!(e.contains("`s`") && e.contains("lists no units"), "{e}");
    // a table of the stage's own with no reader lists nothing either
    let p = pack_with(
        Some(fake_with_units()),
        "split = \"units\"\nunits = { command = [\"mine\"] }",
    );
    assert!(p.resolve("s").is_err());
    let alone = |units: &str| {
        let text = format!(
            "jobs = 1\nproject = \"t\"\n[[stage]]\nname = \"alone\"\nrun = [\"true\"]\nsplit = \"units\"\n{units}\n"
        );
        jobs::load(&text, jobs::FILE)
    };
    let e = alone("").expect_err("no units");
    assert!(
        e.iter()
            .any(|e| e.msg.contains("`alone`") && e.msg.contains("lists no units")),
        "{e:?}"
    );
    assert!(alone("units = { command = [\"l\"], reader = \"lines\" }").is_ok());
}

#[test]
fn a_project_preset_wins_by_name_and_is_listed() {
    let mut mine = fake();
    mine.tools = vec!["mine".into()];
    // a project preset named like a built-in one wins over it
    let text = builtin_text("plain").unwrap();
    let plain = parse(text, "p.toml", "plain").unwrap();
    let mut over = plain.clone();
    over.env = vec![("MINE".into(), "1".into())];
    let mut p = pack_with(Some(mine.clone()), "");
    let r = resolved(&p);
    assert!(r.from_project);
    assert_eq!(r.preset, "fake");
    p.presets.clear();
    assert!(p.resolve("s").is_err(), "an unknown preset name is refused");
    // the built-in `plain`, shadowed
    let text = "jobs = 1\nproject = \"t\"\n[[stage]]\nname = \"s\"\npreset = \"plain\"\nrun = [\"true\"]\n";
    let mut p = jobs::load(text, jobs::FILE).unwrap();
    assert!(!resolved(&p).from_project);
    p.presets = vec![over];
    let r = resolved(&p);
    assert!(r.from_project && r.env == [("MINE".to_string(), "1".to_string())]);
}

#[test]
fn a_preset_change_changes_the_stage_key() {
    let a = pack_with(Some(fake()), "").resolve("s").unwrap();
    let mut changed = fake();
    changed.outputs[0].point = Point::Env("OTHER_DIR".into());
    let b = pack_with(Some(changed), "").resolve("s").unwrap();
    assert_ne!(a, b);
    let mut env = fake();
    env.env.push(("MORE".into(), "1".into()));
    assert_ne!(a, pack_with(Some(env), "").resolve("s").unwrap());
    // the same preset, the same key
    assert_eq!(a, pack_with(Some(fake()), "").resolve("s").unwrap());
}

#[test]
fn a_stage_without_a_preset_keeps_its_key() {
    let text = "jobs = 1\nproject = \"t\"\n[[stage]]\nname = \"s\"\nrun = [\"true\"]\n";
    let p = jobs::load(text, jobs::FILE).unwrap();
    let with = text.replace("run =", "preset = \"plain\"\nrun =");
    let q = jobs::load(&with, jobs::FILE).unwrap();
    // naming `plain` is a choice the key sees; naming nothing is not
    assert_ne!(p.resolve("s").unwrap(), q.resolve("s").unwrap());
    assert_eq!(p.resolve("s").unwrap().get("preset"), None);
}

#[test]
fn lines_reader_reads_name_dir_deps() {
    let units =
        lines::read("# units\nweb apps/web core ui\n\ncore libs/core\nui libs/ui core\n").unwrap();
    assert_eq!(
        units[0],
        Unit {
            name: "web".into(),
            dir: "apps/web".into(),
            deps: vec!["core".into(), "ui".into()]
        }
    );
    assert_eq!(units.len(), 3);
    assert!(
        lines::read("lonely\n")
            .unwrap_err()
            .to_string()
            .contains("line 1")
    );
}

/// [D] pure: a project's own preset is refused for a command that the runner would refuse, with the way to write the brace;
/// `{art}` in `prepare`, which the pack reader replaces, passes there and nowhere else
#[test]
fn a_presets_command_with_an_unknown_placeholder_is_refused() {
    for text in [
        "[units]\nreader = \"lines\"\ncommand = [\"node\", \"-e\", \"`${name}`\"]\n",
        "used-report = \"echo ${name}\"\n",
        "[fetch]\nsteps = [[\"sh\", \"-c\", \"echo ${name}\"]]\n",
        "[fetch]\nprepare = [[\"sh\", \"-c\", \"echo ${name}\", \"{art}\"]]\n",
        "[unit-keys]\nexecutables = [\"sh\", \"-c\", \"echo ${name}\"]\n",
        "[trace]\nexec-units = [\"sh\", \"-c\", \"echo ${name}\"]\n",
    ] {
        let e = parse(text, "p.toml", "p").map_or_else(|e| e, |p| p.refusals);
        let named: Vec<_> = e.iter().filter(|e| e.msg.contains("{name}")).collect();
        assert_eq!(named.len(), 1, "{text}: {e:?}");
        assert!(named[0].msg.contains("`{{name}}`"), "{text}: {e:?}");
    }
    let text = "[units]\nreader = \"lines\"\ncommand = [\"ls\", \"{art}\"]\n";
    let p = parse(text, "p.toml", "p").expect("one command does not refuse the preset");
    assert_eq!(p.refusals.len(), 1, "{:?}", p.refusals);
    for name in builtin_names() {
        assert_eq!(builtin(name).unwrap().refusals, [], "{name}");
    }
}

/// (Task B4) The only reader is `lines`: every built-in preset that lists units says so, and the tool-named readers
/// are refused with the generic replacement.
#[test]
fn only_the_lines_reader_is_left() {
    for n in builtin_names() {
        let p = builtin(n).unwrap();
        if let Some(u) = &p.units {
            assert_eq!(u.reader, Reader::Lines, "{n}");
            assert!(
                u.dialect.as_deref().is_none_or(|d| d.starts_with("args:")),
                "{n}: {:?}",
                u.dialect
            );
        }
    }
    for old in ["cargo-metadata", "npm-workspaces"] {
        let e = parse(&format!("[units]\nreader = \"{old}\"\n"), "p.toml", "p").unwrap_err();
        assert!(
            e[0].msg.contains(old) && e[0].msg.contains("lines"),
            "{e:?}"
        );
    }
}

/// [D] pure: a preset lists units with a command that can name one, or it names no command: `true` lists nothing, and a
/// listing that names no unit is an error of the stage. A stage that asks such a preset for its units is refused by name.
#[test]
fn a_preset_that_cannot_list_units_names_no_command() {
    for n in builtin_names() {
        let command = builtin(n).unwrap().units.map(|u| u.command);
        assert!(
            command
                .as_ref()
                .is_none_or(|c| c.first().is_none_or(|w| w != "true")),
            "{n}: {command:?}"
        );
    }
    for n in ["gradle", "maven", "python"] {
        let preset = Preset {
            name: "fake".into(),
            ..builtin(n).unwrap()
        };
        let p = pack_with(Some(preset), "split = \"units\"");
        let e = p.resolve("s").expect_err(n).to_string();
        assert!(
            e.contains("`s`") && e.contains("lists no units"),
            "{n}: {e}"
        );
    }
}

/// [D] pure: the listing of a Node project with no workspaces names one unit, the project, so it is never an empty listing.
#[test]
fn a_node_project_with_no_workspaces_lists_itself() {
    for n in ["npm", "pnpm", "yarn"] {
        let command = builtin(n).unwrap().units.expect(n).command;
        assert!(
            command
                .iter()
                .any(|w| w.contains("if (!pk.length) console.log(")),
            "{n}: {command:?}"
        );
    }
}

/// [D] pure: an exit code for "no tests" is no pass code: the key that listed them is refused, with the reason.
#[test]
fn a_preset_has_no_list_of_exit_codes_that_pass() {
    let e = parse("[results]\npass-exits = [4]\n", "p.toml", "p")
        .err()
        .map(|e| e.iter().map(|e| e.msg.clone()).collect::<String>());
    assert!(
        e.as_deref()
            .is_some_and(|e| e.contains("pass-exits") && e.contains("no tests")),
        "{e:?}"
    );
}

/// (Task B4) The Rust and Node presets list their units with a command that prints `lines`.
#[test]
fn the_rust_and_node_presets_print_lines() {
    for n in ["cargo", "npm", "pnpm", "yarn"] {
        let u = builtin(n).unwrap().units.expect(n);
        // a real command (the old placeholder was `true`), a shell line or an interpreter's script
        assert!(
            matches!(u.command.first().map(String::as_str), Some("sh" | "node"))
                && u.command.len() >= 3,
            "{n}: {:?}",
            u.command
        );
    }
}

/// [D] pure: the `[fetch]` table reads every key, and refuses an unknown one, a shape that is neither word and a
/// `use.mode` that is neither `ro` nor `cow`
#[test]
fn a_fetch_table_parses_and_refuses_what_it_does_not_know() {
    let text = r#"
[fetch]
shape = "cache"
pins = ["**/package.json"]
tree = ["src/x.js"]
config = [".npmrc"]
hosts = ["registry.npmjs.org:443"]
steps = [["npm", "ci"], ["true"]]
fetch-env = { npm_config_cache = "{out}" }
use = { mode = "cow", at = "vendor" }
use-env = { npm_config_cache = "{art}" }
prepare = [["npm", "ci", "--offline"]]
pinned = "integrity"
"#;
    let f = parse(text, "p.toml", "p")
        .unwrap()
        .fetch
        .expect("a fetch table");
    assert_eq!(f.shape, "cache");
    assert_eq!(f.pins, ["**/package.json"]);
    assert_eq!(f.tree, ["src/x.js"]);
    assert_eq!(f.config, [".npmrc"]);
    assert_eq!(f.hosts, ["registry.npmjs.org:443"]);
    assert_eq!(f.steps, [vec!["npm", "ci"], vec!["true"]]);
    assert_eq!(f.fetch_env, [("npm_config_cache".into(), "{out}".into())]);
    assert_eq!(f.use_mode, "cow");
    assert_eq!(f.use_at.as_deref(), Some("vendor"));
    assert_eq!(f.use_env, [("npm_config_cache".into(), "{art}".into())]);
    assert_eq!(f.prepare, [vec!["npm", "ci", "--offline"]]);
    assert_eq!(f.pinned.as_deref(), Some("integrity"));
    for (bad, word) in [
        ("shape = \"cache\"\nbogus = 1", "bogus"),
        ("shape = \"tarball\"", "shape"),
        ("shape = \"cache\"\nuse = { mode = \"rw\" }", "mode"),
        ("shape = \"cache\"\nsteps = [\"npm\"]", "steps"),
    ] {
        let e = parse(&format!("[fetch]\n{bad}\n"), "p.toml", "p").unwrap_err();
        assert!(e.iter().any(|e| e.msg.contains(word)), "{bad}: {e:?}");
    }
}

/// [D] pure: `[fetch.list]` reads every key, refuses an unknown one and a missing word, and the cargo preset declares the
/// crates.io list with its own `steps` after it (the unpack, with no network)
#[test]
fn a_fetch_list_parses_and_the_cargo_preset_has_one() {
    let text = r#"
[fetch]
shape = "vendor"
[fetch.list]
files = ["Cargo.lock", "**/Cargo.lock"]
array = "package"
name = "name"
version = "version"
source = "source"
registry = "registry+https://example.org/index"
checksum = "checksum"
line = "https://dl/{name}-{version} {checksum} {name}-{version}.crate"
"#;
    let l = parse(text, "p.toml", "p")
        .unwrap()
        .fetch
        .and_then(|f| f.list)
        .expect("a list");
    assert_eq!(l.files, ["Cargo.lock", "**/Cargo.lock"]);
    assert_eq!((l.array.as_str(), l.name.as_str()), ("package", "name"));
    assert_eq!(l.registry, "registry+https://example.org/index");
    assert_eq!(l.checksum, "checksum");
    assert!(l.line.contains("{checksum}"));
    for (bad, word) in [
        ("bogus = 1", "bogus"),
        (
            "files = [\"a\"]\narray = \"p\"\nname = \"n\"\nversion = \"v\"\nsource = \"s\"\nregistry = \"r\"\nchecksum = \"c\"",
            "line",
        ),
    ] {
        let e = parse(
            &format!("[fetch]\nshape = \"vendor\"\n[fetch.list]\n{bad}\n"),
            "p.toml",
            "p",
        )
        .unwrap_err();
        assert!(e.iter().any(|e| e.msg.contains(word)), "{bad}: {e:?}");
    }
    let c = builtin("cargo").unwrap().fetch.unwrap();
    let l = c.list.expect("the cargo preset has a [fetch.list]");
    assert!(l.line.contains("static.crates.io"), "{}", l.line);
    assert!(
        l.registry
            .starts_with("registry+https://github.com/rust-lang/crates.io-index")
    );
    // the unpack runs after the download and needs no network: its steps do not call cargo's resolver
    assert!(
        c.steps
            .iter()
            .all(|s| !s.join(" ").contains("cargo vendor")),
        "{:?}",
        c.steps
    );
}

/// [D] pure: every built-in preset that fetches has its `[fetch]` table, with a shape, hosts (but `files`, whose list
/// names them) and steps (but `files`), and no preset without one is among them
#[test]
fn the_builtin_presets_that_fetch_say_how() {
    let fetching = [
        "cargo", "go", "python", "git", "files", "npm", "pnpm", "yarn", "dotnet", "maven",
        "gradle", "zig",
    ];
    for n in fetching {
        let f = builtin(n)
            .unwrap_or_else(|| panic!("the preset {n} does not read"))
            .fetch
            .unwrap_or_else(|| panic!("{n} has no [fetch]"));
        assert!(
            matches!(f.shape.as_str(), "vendor" | "cache"),
            "{n}: {}",
            f.shape
        );
        assert!(matches!(f.use_mode.as_str(), "ro" | "cow"), "{n}");
        if n != "files" {
            assert!(!f.hosts.is_empty(), "{n}: no hosts");
            assert!(!f.steps.is_empty(), "{n}: no steps");
        }
        // a cache shape installs offline before the stage; a vendor shape is read in place
        if f.shape == "cache" && n != "zig" && n != "maven" && n != "gradle" {
            assert!(!f.prepare.is_empty(), "{n}: a cache shape needs a prepare");
        }
    }
    for n in ["plain", "cmake"] {
        assert!(builtin(n).unwrap().fetch.is_none(), "{n}");
    }
}

/// [D] pure (the manager, 2026-12-22: a red fetch is final for its key, so a network fault must say so): every built-in
/// preset that fetches names the lines its tool writes when the network failed it (`files`: the runner's own download),
/// and git's name a host that does not resolve
#[test]
fn every_fetching_preset_names_its_network_lines() {
    let fetching = [
        "cargo", "go", "python", "git", "files", "npm", "pnpm", "yarn", "dotnet", "maven",
        "gradle", "zig",
    ];
    for n in fetching {
        let f = builtin(n).unwrap().fetch.unwrap();
        assert!(!f.net_errors.is_empty(), "{n}: no net-errors");
        assert!(
            f.net_errors.iter().all(|p| !p.trim().is_empty()),
            "{n}: an empty pattern matches every line"
        );
    }
    let git = builtin("git").unwrap().fetch.unwrap();
    assert!(
        git.net_errors.iter().any(|p| p == "Could not resolve host"),
        "{:?}",
        git.net_errors
    );
}

/// [D] pure: the cargo unpack gives every vendored file and folder one fixed time, after the checksum files are written.
/// A copy made again (a new copy of the same key) then has the same times as the last one: a build script that watches a
/// folder (`rerun-if-changed=src/portable`) saw the unpack's own time as a change, and the crates after it compiled again
/// (the held-inputs findings of 2026-12-20, P4).
#[test]
fn the_cargo_unpack_gives_every_vendored_path_one_fixed_time() {
    let c = builtin("cargo").unwrap().fetch.unwrap();
    let line = c
        .steps
        .iter()
        .map(|s| s.join(" "))
        .collect::<Vec<_>>()
        .join(" ; ");
    let fixed = line
        .find("find vendor -print0 | xargs -0 touch -h -d @0")
        .unwrap_or_else(|| panic!("no fixed time on the vendored paths: {line}"));
    let written = line.rfind(".cargo-checksum.json").unwrap();
    assert!(
        fixed > written,
        "the fixed time comes before the checksum files are written: {line}"
    );
}

/// [D] pure: the cargo preset's fetch is the vendor shape with the two crates.io hosts: the runner downloads the crates of
/// the lock (`[fetch.list]`), the `steps` unpack them offline (`tar`, and the checksum files), and only the resolving
/// fetch runs `cargo vendor`; its stages set `CARGO_NET_OFFLINE`; go's vendors with `GOFLAGS=-mod=vendor` and no proxy
#[test]
fn cargo_and_go_fetch_as_the_spec_says() {
    let c = builtin("cargo").unwrap().fetch.unwrap();
    assert_eq!(c.shape, "vendor");
    assert_eq!(c.hosts, ["index.crates.io:443", "static.crates.io:443"]);
    let line = c
        .steps
        .iter()
        .map(|s| s.join(" "))
        .collect::<Vec<_>>()
        .join(" ; ");
    assert!(
        line.contains("tar")
            && line.contains(".cargo-checksum.json")
            && line.contains("vendor-config.toml"),
        "{line}"
    );
    assert!(
        !line.contains("cargo vendor"),
        "the unpack needs no resolver and no network: {line}"
    );
    let resolve = c
        .resolve_steps
        .iter()
        .map(|s| s.join(" "))
        .collect::<Vec<_>>()
        .join(" ; ");
    assert!(
        resolve.contains("cargo vendor --versioned-dirs"),
        "{resolve}"
    );
    assert!(!resolve.contains("--locked"), "{resolve}");
    assert!(
        c.use_env
            .iter()
            .any(|(k, v)| k == "CARGO_NET_OFFLINE" && v == "true")
    );
    let g = builtin("go").unwrap().fetch.unwrap();
    assert_eq!(g.shape, "vendor");
    assert_eq!(g.use_at.as_deref(), Some("vendor"));
    assert!(
        g.use_env
            .iter()
            .any(|(k, v)| k == "GOFLAGS" && v == "-mod=vendor")
    );
    assert!(g.use_env.iter().any(|(k, v)| k == "GOPROXY" && v == "off"));
}

/// [D] pure (the user, 2026-12-14: unused units removed at a job's end): `trim.prune` names the list, the key and the
/// folders, all three; a rule that names fewer is refused with its line (the runner must never remove by a guess), and
/// the rule is no part of the stage's key (it changes no build).
#[test]
fn trim_prune_names_the_list_the_key_and_the_folders() {
    let text = |prune: &str| {
        format!(
            "[outputs.out]\npath = \"out\"\npoint = {{ env = \"OUT_DIR\" }}\ntrim = {{ prune = {prune} }}\n"
        )
    };
    let ok = parse(
        &text(r#"{ used = "u", key = "-[0-9a-f]{4}", dirs = ["a", "b"] }"#),
        "p.toml",
        "p",
    )
    .unwrap();
    let rule = ok.outputs[0].trim.prune.clone().unwrap();
    assert_eq!(
        (rule.used.as_str(), rule.key.as_str()),
        ("u", "-[0-9a-f]{4}")
    );
    assert_eq!(rule.dirs, ["a", "b"]);
    for bad in [
        r#"{ used = "u", key = "k" }"#,
        r#"{ used = "u", dirs = ["a"] }"#,
        r#"{ key = "k", dirs = ["a"] }"#,
        r#"{ used = "u", key = "k", dirs = [] }"#,
        r#"{ used = "u", key = "k", dirs = ["a"], also = 1 }"#,
    ] {
        assert!(parse(&text(bad), "p.toml", "p").is_err(), "{bad}");
    }
    let plain = parse(
        &text(r#"{ used = "u", key = "k", dirs = ["a"] }"#),
        "p.toml",
        "p",
    )
    .unwrap();
    let none = parse(
        "[outputs.out]\npath = \"out\"\npoint = { env = \"OUT_DIR\" }\n",
        "p.toml",
        "p",
    )
    .unwrap();
    assert_eq!(canon(&plain), canon(&none));
}

// [D] pure: the cargo preset names its output-key facts: the listing command, the stage files, the hook for both target
// architectures and the listing argument
#[test]
fn the_cargo_preset_has_unit_keys() {
    let p = builtin("cargo").expect("the cargo preset parses");
    let keys = p.unit_keys.expect("the cargo preset has `[unit-keys]`");
    assert!(
        keys.executables.iter().any(|w| w.contains("nextest list")),
        "{:?}",
        keys.executables
    );
    // nextest gives a `bin` path from the target folder, with the profile's folder in it, as it gives an `out` path
    let filter = keys.executables.last().expect("the jq filter");
    assert!(
        filter.contains(r#"\tbin\t\($t)/\(.path)""#),
        "a `bin` path has the profile's folder twice: {filter}"
    );
    // the listing takes the flags of the stage's build
    assert!(
        keys.executables
            .iter()
            .any(|w| w.contains("${UNIT_KEYS_CARGO_FLAGS:-}"))
    );
    // the lists that the command writes: the runner removes them before each build
    assert_eq!(keys.lists.as_deref(), Some("{out:target}/drgnx-view"));
    assert!(
        keys.executables
            .iter()
            .any(|w| w.contains("d=\"${CARGO_TARGET_DIR:-target}/drgnx-view\""))
    );
    for f in [
        ".config/nextest.toml",
        ".cargo/config.toml",
        "rust-toolchain.toml",
    ] {
        assert!(keys.stage_files.iter().any(|x| x == f), "{f}");
    }
    let ViewHook::Env(env) = &keys.view_hook;
    assert_eq!(
        env.keys().map(String::as_str).collect::<Vec<_>>(),
        ["aarch64", "x86_64"]
    );
    assert_eq!(keys.view_skip_args, ["--list"]);
}

// [D] pure: a `[unit-keys]` table needs its listing command and its hook (with a variable for one architecture at least),
// and names no other key
#[test]
fn a_unit_keys_table_needs_its_keys() {
    let good = "executables = [\"x\"]\nstage-files = [\"a\"]\nview-hook = { env = { x86_64 = \"V\" } }\nview-skip-args = [\"--list\"]\n";
    let table = |body: &str| format!("[unit-keys]\n{body}");
    let ok = parse(&table(good), "p.toml", "p").expect("a complete table parses");
    assert_eq!(ok.unit_keys.expect("the table").executables, ["x"]);
    for bad in [
        good.replace("executables = [\"x\"]\n", ""),
        good.replace("view-hook = { env = { x86_64 = \"V\" } }\n", ""),
        good.replace(
            "view-hook = { env = { x86_64 = \"V\" } }",
            "view-hook = { env = {} }",
        ),
        good.replace(
            "view-hook = { env = { x86_64 = \"V\" } }",
            "view-hook = { other = 1 }",
        ),
        format!("{good}extra = 1\n"),
        // the runner removes `lists`: only a path below an output
        format!("{good}lists = \"src/x\"\n"),
        format!("{good}lists = \"{{out:t}}\"\n"),
        format!("{good}lists = \"{{out:t}}/\"\n"),
        format!("{good}lists = \"{{out:t}}/a/../..\"\n"),
        format!("{good}lists = [\"{{out:t}}/a\"]\n"),
    ] {
        assert!(parse(&table(&bad), "p.toml", "p").is_err(), "{bad}");
    }
    let lists = format!("{good}lists = \"{{out:t}}/a/b\"\n");
    let ok = parse(&table(&lists), "p.toml", "p").expect("a path below an output");
    assert_eq!(
        ok.unit_keys.expect("the table").lists.as_deref(),
        Some("{out:t}/a/b")
    );
}

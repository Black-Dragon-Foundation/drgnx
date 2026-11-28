use std::path::Path;

use super::*;
use crate::jobs;
use crate::units::{Unit, lines};

const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The five fixture projects' packs (`test/fixtures/projects/NAME/.drgnx/jobs.toml`).
const FIXTURE_PACKS: [(&str, &str); 5] = [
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
trim = { unread-days = 3, dirs = ["a"], drop-order = ["b"] }

[outputs.flagged]
path = "flagged"
point = { flag = ["--into", "{dir}"] }

[outputs.mounted]
path = "mounted"
point = { mount = true }
reuse = { lock = ["tool.lock"] }

[caches.store]
kind = "packages"
env = { STORE = "{cache:store}" }

[results]
parser = "junit"
pass-exits = [4]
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

fn resolved(p: &JobPack) -> Resolved {
    let e = p.entry("s").unwrap();
    resolve(p, e, p.merged("s").unwrap()).unwrap()
}

#[test]
fn every_builtin_preset_lints_clean() {
    let names: Vec<_> = builtin_names().collect();
    assert_eq!(names.len(), 11, "{names:?}");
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
        let e = pack.entry(&s.name).unwrap();
        let r = resolve(&pack, e, pack.merged(&s.name).unwrap()).unwrap();
        assert_eq!(r.preset.name, "plain", "{}", s.name);
        assert!(!r.from_project, "{}", s.name);
        assert!(r.preset.outputs.is_empty(), "{}: no folder", s.name);
        assert!(r.preset.units.is_none(), "{}: one unit", s.name);
    }
}

#[test]
fn point_env_flag_and_mount_render_against_a_fake_lease() {
    let p = fake();
    let folder = Path::new("/lease/7/out");
    let out = |n: &str| p.outputs.iter().find(|o| o.name == n).unwrap();
    assert_eq!(
        render_point(out("out"), folder),
        (
            vec![("OUT_DIR".to_string(), "/lease/7/out".to_string())],
            vec![],
            None
        )
    );
    assert_eq!(
        render_point(out("flagged"), folder),
        (
            vec![],
            vec!["--into".to_string(), "/lease/7/out".to_string()],
            None
        )
    );
    assert_eq!(
        render_point(out("mounted"), folder),
        (
            vec![],
            vec![],
            Some(Mount {
                source: folder.to_path_buf(),
                target: "mounted".into()
            })
        )
    );
    assert_eq!(out("mounted").reuse, Reuse::Lock(vec!["tool.lock".into()]));
    assert_eq!(out("out").trim.unread_days, 3);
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

#[test]
fn a_project_preset_wins_by_name_and_is_listed() {
    let mut mine = fake();
    mine.tools = vec!["mine".into()];
    // a project preset named like a built-in one wins over it
    let text = builtin_text("plain").unwrap();
    let plain = parse(text, "p.toml", "plain").unwrap();
    let mut over = plain.clone();
    over.tools = vec!["mine".into()];
    let mut p = pack_with(Some(mine.clone()), "");
    let r = resolved(&p);
    assert!(r.from_project);
    assert_eq!(r.preset.tools, ["mine"]);
    p.presets.clear();
    assert!(p.resolve("s").is_err(), "an unknown preset name is refused");
    // the built-in `plain`, shadowed
    let text = "jobs = 1\nproject = \"t\"\n[[stage]]\nname = \"s\"\npreset = \"plain\"\nrun = [\"true\"]\n";
    let mut p = jobs::load(text, jobs::FILE).unwrap();
    let e = p.entry("s").unwrap().clone();
    let r = resolve(&p, &e, p.merged("s").unwrap()).unwrap();
    assert!(!r.from_project);
    p.presets = vec![over];
    let r = resolve(&p, &e, p.merged("s").unwrap()).unwrap();
    assert!(r.from_project && r.preset.tools == ["mine"]);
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

//! The build scope in a planned check (docs/develop/ci.md, "Build scope").

use super::*;

fn scoped_pack() -> String {
    format!(
        r#"jobs = 1
project = "hello"

[toolchains.gcc]
image = "registry.example/fedora:45@sha256:{D}"

[[stage]]
name = "build"
toolchain = "gcc"
scope-from = "nextest"
scope-features = {{ ratatoskr = ["ratatoskr/test-hooks"], ferja = ["ferja/test-hooks"] }}
outputs-share = "compiled"
run = ["cargo", "build", "{{scope}}", "--all-targets", "--features", "{{scope-features}}"]

[[stage]]
name = "nextest"
toolchain = "gcc"
needs = ["build"]
scope-from = "nextest"
scope-features = {{ ratatoskr = ["ratatoskr/test-hooks"], ferja = ["ferja/test-hooks"] }}
outputs-share = "compiled"
run = ["cargo", "nextest", "run", "{{scope}}", "--features", "{{scope-features}}", "{{rows}}"]
select = "args:--filterset={{?expr:{{expr}}:?}}{{?test:test(={{test}}):?}}"
parser = "exit"
"#
    )
}

fn plan_scoped(role: Role, w: &[&str]) -> Vec<Planned> {
    plan_of(&scoped_pack(), role, w)
}

fn plan_of(pack: &str, role: Role, w: &[&str]) -> Vec<Planned> {
    let mut out = vec![];
    saman::entry(|b| {
        let f = jobpack::discover(b, Role::Author, &Text(pack.to_string()))
            .unwrap()
            .unwrap();
        out = plan_with(b, &f, role, false, "stamp-a", w).unwrap();
    })
    .unwrap();
    out
}

fn stage<'a>(p: &'a [Planned], name: &str) -> &'a Planned {
    p.iter().find(|x| x.stage == name).unwrap()
}

fn has(argv: &[String], items: &[&str]) -> bool {
    argv.windows(items.len())
        .any(|w| w.iter().zip(items).all(|(a, b)| a == b))
}

// [D] pure: a filter that names a package builds that package only, in the build stage and in the stage that tests; the
// features of packages outside the scope are not asked for
#[test]
fn a_package_filter_builds_and_tests_only_that_package() {
    let p = plan_scoped(Role::Author, &["nextest=package(sleipnir)"]);
    for s in ["build", "nextest"] {
        let argv = &stage(&p, s).argv;
        assert!(has(argv, &["-p", "sleipnir"]), "{s}: {argv:?}");
        assert!(!argv.iter().any(|a| a == "--workspace"), "{s}: {argv:?}");
        assert!(
            !argv.iter().any(|a| a == "--features"),
            "{s}: no feature of an outside package: {argv:?}"
        );
    }
    let p = plan_scoped(
        Role::Author,
        &["nextest=package(ratatoskr) | package(ferja)"],
    );
    let argv = &stage(&p, "build").argv;
    assert!(has(argv, &["-p", "ferja", "-p", "ratatoskr"]), "{argv:?}");
    assert!(
        has(
            argv,
            &["--features", "ferja/test-hooks,ratatoskr/test-hooks"]
        ),
        "{argv:?}"
    );
    assert_eq!(stage(&p, "build").note, None);
}

// [D] pure: no filter, a gate and a filter with no package term build the workspace; the last one says how to build less
#[test]
fn no_package_term_and_a_gate_build_the_workspace() {
    for (role, w) in [
        (Role::Author, "nextest"),
        (Role::Gate, "nextest=package(sleipnir)"),
        (Role::Author, "nextest=test(/x/)"),
        (Role::Author, "nextest=package(a) | test(/x/)"),
    ] {
        let p = plan_scoped(role, &[w]);
        for s in ["build", "nextest"] {
            let argv = &stage(&p, s).argv;
            assert!(argv.iter().any(|a| a == "--workspace"), "{w} {s}: {argv:?}");
            assert!(!argv.iter().any(|a| a == "-p"), "{w} {s}: {argv:?}");
            assert!(
                has(
                    argv,
                    &["--features", "ferja/test-hooks,ratatoskr/test-hooks"]
                ),
                "{w} {s}: {argv:?}"
            );
        }
    }
    let p = plan_scoped(Role::Author, &["nextest=test(/x/)"]);
    assert!(
        stage(&p, "build")
            .note
            .as_deref()
            .unwrap()
            .contains("add package(")
    );
    assert_eq!(
        stage(&plan_scoped(Role::Author, &["nextest"]), "build").note,
        None
    );
}

// [D] pure: the packages are part of the build's identity and of its pool share: a build of one package is never joined or
// reused for the workspace or another package, and the build and the tests of one scope share a folder
#[test]
fn a_scoped_build_has_its_own_identity_and_pool_share() {
    let ws = plan_scoped(Role::Author, &["nextest"]);
    let a = plan_scoped(Role::Author, &["nextest=package(sleipnir)"]);
    let b = plan_scoped(Role::Author, &["nextest=package(forseti)"]);
    let key = |p: &[Planned]| stage(p, "build").job.identity.clone();
    assert_ne!(key(&ws), key(&a));
    assert_ne!(key(&a), key(&b));
    assert_ne!(key(&ws), key(&b));
    assert_eq!(
        key(&a),
        key(&plan_scoped(Role::Author, &["nextest=package(=sleipnir)"]))
    );
    let share = |p: &[Planned], s: &str| stage(p, s).job.derived.outputs_share.clone();
    assert_eq!(share(&ws, "build"), "compiled");
    assert_ne!(share(&a, "build"), "compiled");
    assert_ne!(share(&a, "build"), share(&b, "build"));
    assert_eq!(share(&a, "build"), share(&a, "nextest"));
}

// [D] pure (the fleet row of the fixture `rust`, 2026-12-25: the second build started from the first check's lint, the newest
// result at the same distance, and had to compile every crate) stages that name no share are each their own share, so
// neither starts from the other's output; a scope keeps them apart too
#[test]
fn a_stage_that_names_no_share_is_its_own_share() {
    let no_share = scoped_pack().replace("outputs-share = \"compiled\"\n", "");
    let ws = plan_of(&no_share, Role::Author, &["nextest"]);
    let a = plan_of(&no_share, Role::Author, &["nextest=package(sleipnir)"]);
    let share = |p: &[Planned], s: &str| stage(p, s).job.derived.outputs_share.clone();
    assert_ne!(share(&ws, "build"), share(&ws, "nextest"));
    assert_ne!(share(&ws, "build"), share(&a, "build"));
    assert_ne!(share(&a, "build"), share(&a, "nextest"));
    assert_eq!(
        share(&ws, "build"),
        share(&plan_of(&no_share, Role::Author, &["build"]), "build"),
        "the next check's build finds the first one's"
    );
}

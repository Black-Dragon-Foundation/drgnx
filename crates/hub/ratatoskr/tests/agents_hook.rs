//! The search-and-edit hook (`agents_kit::hook`, `agents_kit::log`, `ratatoskr agents hook`): the cases the org
//! folder's hook was built from, a day's refused commands replayed with their verdicts, the messages, the exempt globs,
//! the log's counts, and the command through a real hub.
//!
//! test-pattern: pure (D) for the judge, the messages, the globs and the counts: values in, values out. Handshake (C)
//! for the command through the hub: the hub answers a ping when it is ready, and `search/list` names the root once
//! `search/index` has answered.

use crate::support;

use ratatoskr::agents_kit::hook::{
    Context, Exempt, Served, decide, judge, message, served, worktrees_of,
};
use ratatoskr::agents_kit::log::{self, Entry};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const ORG: &str = "/w/org";
const W: &str = "/w/org/drgnx/.claude/worktrees/runners-a3b";

/// The org folder as its hook saw it: the folder (`drgnx-search`), its repository (`drgnx-code`) and the
/// repository's worktrees, with the org's own exempt files on top of the defaults.
fn org(worktrees: &[&str]) -> Context {
    let mut globs = Exempt::defaults();
    globs.extend(
        [
            "DEFERRED.md",
            "MEMORY.md",
            "*.ledger.md",
            "*.jsonl",
            "*scratchpad*",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    let mut served = vec![
        Served {
            root: ORG.into(),
            server: "drgnx-search".into(),
            worktree: false,
        },
        Served {
            root: format!("{ORG}/drgnx").into(),
            server: "drgnx-code".into(),
            worktree: false,
        },
    ];
    for w in worktrees {
        served.push(Served {
            root: format!("{ORG}/drgnx/.claude/worktrees/{w}").into(),
            server: "drgnx-code".into(),
            worktree: true,
        });
    }
    Context {
        home: "/w/home".into(),
        served,
        exempt: Exempt::new(&globs).unwrap(),
        kind: "claude".into(),
    }
}

fn rule(cmd: &str, cx: &Context) -> String {
    judge(cmd, Path::new(ORG), cx).rule
}

/// The org hook's own cases (its `--self-test`), with the markdown-headings allowance gone now that `outline` covers
/// a doc's headings: a heading grep is refused and points at `outline`.
#[test]
fn the_org_hooks_cases_judge_as_before() {
    let cx = org(&["runners-a3b"]);
    let cases: &[(&str, String)] = &[
        // definitions: refused, with the one call
        ("deny-def", format!("cd {W} && git grep -n 'fn dial'")),
        (
            "deny-def",
            format!("cd {W}/crates/hub/leidangr/src/exec; grep -n \"fn row\" mod.rs"),
        ),
        (
            "deny-def",
            format!("cd {W} && grep -rn 'pub struct MachineLine' crates"),
        ),
        (
            "deny-def",
            format!("cd {W} && grep -n 'fn units_listed\\|fn record_units\\|fn answer' crates/hub/x.rs"),
        ),
        (
            "deny-def",
            format!("cd {W} && git grep -nE 'fn (dial|noop)' crates/hub"),
        ),
        (
            "deny-def",
            format!("cd {W} && grep -n 'impl Machine' crates/hub/muninn/src/search/engine_pick.rs"),
        ),
        // bodies through context
        (
            "deny-body",
            format!("cd {W} && grep -n -B1 -A3 'runners: is the runners' crates/hub/norn/src/tools/graph.rs"),
        ),
        (
            "deny-body",
            format!("cd {W} && grep -n -A25 'Frame::Finished' crates/hub/leidangr/src/runners/queue.rs"),
        ),
        // regex exploring
        (
            "deny-regex",
            format!("cd {W} && git grep -n -E '\\.image\\b' -- crates/hub/leidangr/src/runners/queue.rs"),
        ),
        (
            "deny-regex",
            format!("cd {W} && grep -rn 'spawn.*timeout' crates"),
        ),
        ("deny-headings", "grep -n '^## ' drgnx/AGENTS.md".into()),
        ("deny-regex", "grep -n 'Test.*runs' drgnx/AGENTS.md".into()),
        // literals: allowed
        (
            "allow-literal",
            format!("cd {W} && git grep -n '\"runners.image\"'"),
        ),
        (
            "allow-literal",
            format!("cd {W} && grep -rn '\"--light\"' crates"),
        ),
        (
            "allow-literal",
            format!("cd {W} && git grep -n 'not built (' -- crates/hub/ratatoskr/src"),
        ),
        (
            "allow-literal",
            format!("cd {W} && grep -rn 'create_dir_all' crates/hub/leidangr/src"),
        ),
        (
            "allow-literal",
            format!("cd {W} && grep -rn 'set_project_local_for_root\\|only_user_closes_for' crates"),
        ),
        (
            "allow-literal",
            format!("cd {W} && grep -rn -F 'fn dial' crates"),
        ),
        (
            "allow-literal",
            "grep -n run_pass_with drgnx/crates/x.rs".into(),
        ),
        (
            "deny-regex",
            "grep -n -e '-j [0-9]' tooling/drgnx-check.sh".into(),
        ),
        // markdown headings
        (
            "deny-headings",
            "grep -n '^#' docs/plans/drgnx/2026-11-23-runners-cutover.md".into(),
        ),
        (
            "deny-headings",
            "grep -n '^### Task' docs/plans/drgnx/2026-11-23-runners-cutover.md".into(),
        ),
        // paths: exempt, relative after cd, unknown, outside
        ("allow", "cd .claude/tmp && grep -n 'x.*y' ctr.sh".into()),
        (
            "allow",
            "cd /tmp/claude-1000/x/scratchpad && grep -F 'a b' refusals.tsv | cut -f4".into(),
        ),
        (
            "allow",
            "grep -F 'grep over source' /tmp/claude-1000/x/scratchpad/refusals.tsv".into(),
        ),
        ("allow-unknown", "grep -n 'x.*y' $F".into()),
        ("allow", "grep -rn 'a.*b' /etc/systemd".into()),
        (
            "allow",
            "grep -n 'FAIL\\|panicked' .claude/tmp/check/w5b-red/nextest.log".into(),
        ),
        (
            "allow",
            "grep -c x docs/plans/drgnx/2026-11-23-runners-cutover.ledger.md".into(),
        ),
        // pipes
        ("deny-pipe", "cat drgnx/AGENTS.md | grep -n Tests".into()),
        ("deny-pipe", "cat drgnx/AGENTS.md | grep -n '^## '".into()),
        (
            "deny-pipe",
            format!("cd {W} && git show HEAD:crates/hub/x.rs | grep -n 'fn dial'"),
        ),
        (
            "deny-pipe",
            "head -50 docs/plans/drgnx/x.md | awk '{print}'".into(),
        ),
        ("deny-pipe", "cat docs/plans/drgnx/x.md | grep -n '^#'".into()),
        (
            "allow",
            "cat .claude/tmp/handover-2026-11-28.md | grep Task".into(),
        ),
        (
            "allow",
            "tail --pid=123 -n +1 -f .claude/tmp/check/T/run.log | grep --line-buffered -E 'FAIL|panicked'"
                .into(),
        ),
        ("allow", "git -C drgnx log --oneline | grep runners".into()),
        ("allow", "cat STATUS.md | wc -l".into()),
        ("allow", "echo hi | grep -E 'h.*'".into()),
        ("allow", format!("cd {W} && git log -S 'fn dial' --oneline")),
        // sed/awk/perl, heredocs
        ("deny-read", "sed -n 1,40p drgnx/AGENTS.md".into()),
        ("deny-edit", "sed -i s/a/b/ tooling/drgnx-check.sh".into()),
        ("allow", "awk '{print $1}' .claude/tmp/check/x/run.log".into()),
        ("allow-unknown", "awk 'length($2) > 300' $S/fixture.tsv".into()),
        ("deny-heredoc", "cat > tooling/x.sh <<EOF\necho\nEOF".into()),
        ("allow", "cat > .claude/tmp/x.sh <<EOF\necho\nEOF".into()),
    ];
    let bad: Vec<String> = cases
        .iter()
        .filter_map(|(want, cmd)| {
            let got = rule(cmd, &cx);
            (got != *want).then(|| format!("want {want}, got {got}: {cmd}"))
        })
        .collect();
    assert!(
        bad.is_empty(),
        "{} of {} wrong:\n{}",
        bad.len(),
        cases.len(),
        bad.join("\n")
    );
}

/// The commands the org folder's agents ran on 2026-11-28 that its hook refused, scrubbed of personal paths, with the
/// verdicts that hook gave them; the changed ones say why in the file's header.
#[test]
fn a_days_refused_commands_replay_with_their_verdicts() {
    let text = include_str!("fixtures/agents-hook/replay.tsv");
    let worktrees: Vec<String> = {
        let re = regex::Regex::new(r"/w/org/drgnx/\.claude/worktrees/([A-Za-z0-9._-]+)").unwrap();
        let mut w: Vec<String> = re.captures_iter(text).map(|c| c[1].to_string()).collect();
        w.sort();
        w.dedup();
        w
    };
    let names: Vec<&str> = worktrees.iter().map(String::as_str).collect();
    let cx = org(&names);
    let mut rows = 0;
    let mut bad = Vec::new();
    for line in text
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let (want, cmd) = line.split_once('\t').unwrap();
        rows += 1;
        let got = rule(cmd, &cx);
        if got != want {
            bad.push(format!(
                "want {want}, got {got}: {}",
                &cmd[..cmd.len().min(160)]
            ));
        }
    }
    assert!(rows > 200, "{rows} rows");
    assert!(
        bad.is_empty(),
        "{} of {rows} wrong:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// Each refusal names the call that answers it, with the worktree and the agent's own tool names.
#[test]
fn a_refusal_names_the_exact_call() {
    let cx = org(&["runners-a3b"]);
    let v = judge(
        &format!("cd {W} && grep -n 'fn alpha\\|fn beta' crates/x.rs"),
        Path::new(ORG),
        &cx,
    );
    assert_eq!(v.rule, "deny-def");
    assert_eq!(v.names, ["alpha", "beta"]);
    let m = message(&v, &cx);
    assert!(
        m.contains("mcp__drgnx-code__symbols names=[\"alpha\",\"beta\"]")
            && m.contains(&format!("worktree=\"{W}\"")),
        "several names: one symbols call with the worktree: {m}"
    );
    let one = message(
        &judge("grep -n 'fn alpha' drgnx/crates/x.rs", Path::new(ORG), &cx),
        &cx,
    );
    assert!(
        one.contains("mcp__drgnx-code__symbols name=\"alpha\" match=exact")
            && !one.contains("worktree="),
        "the base checkout takes no worktree: {one}"
    );
    let docs = message(&judge("grep -rn 'why.*TEI' kb", Path::new(ORG), &cx), &cx);
    assert!(docs.contains("mcp__drgnx-search__search"), "{docs}");
    let heads = message(
        &judge("grep -n '^### Task' docs/plans/x.md", Path::new(ORG), &cx),
        &cx,
    );
    assert!(
        heads.contains("mcp__drgnx-search__outline") && heads.contains("docs/plans/x.md"),
        "{heads}"
    );
    for (cmd, word) in [
        (
            format!("cd {W} && grep -n -A9 'Frame::Finished' crates/q.rs"),
            "outline",
        ),
        ("cat drgnx/AGENTS.md | grep -n Tests".to_string(), "Read"),
        ("sed -n 1,40p drgnx/AGENTS.md".to_string(), "Read"),
        ("sed -i s/a/b/ tooling/x.sh".to_string(), "Edit"),
        ("cat > tooling/x.sh <<EOF\necho\nEOF".to_string(), "Write"),
    ] {
        let m = message(&judge(&cmd, Path::new(ORG), &cx), &cx);
        assert!(m.starts_with("Refused: ") && m.contains(word), "{cmd}: {m}");
    }
    // opencode names an MCP tool SERVER_TOOL
    let oc = Context {
        kind: "opencode".into(),
        ..org(&["runners-a3b"])
    };
    let m = message(
        &judge("grep -n 'fn alpha' drgnx/crates/x.rs", Path::new(ORG), &oc),
        &oc,
    );
    assert!(m.contains("drgnx-code_symbols name=\"alpha\""), "{m}");
    assert_eq!(message(&judge("ls", Path::new(ORG), &cx), &cx), "");
}

/// The hook's answer to the agent's hook JSON: a refusal as Claude Code's deny, nothing for an allow.
#[test]
fn the_hook_answers_a_refusal_as_a_deny_and_nothing_else() {
    let cx = org(&[]);
    let (v, out) = decide(
        &json!({"tool_input": {"command": "grep -n 'fn alpha' drgnx/x.rs"}, "cwd": ORG}),
        &cx,
    );
    assert_eq!(v.rule, "deny-def");
    let out: Value = serde_json::from_str(&out.expect("a deny")).unwrap();
    assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(
        out["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("symbols")
    );
    for input in [
        json!({"tool_input": {"command": "grep -F alpha drgnx/x.rs"}, "cwd": ORG}),
        json!({"tool_input": {}, "cwd": ORG}),
        json!({"cwd": ORG}),
    ] {
        assert_eq!(decide(&input, &cx).1, None, "{input}");
    }
}

/// `agents.hook-exempt`: a name at any depth, an absolute folder and everything in it, a path's tail.
#[test]
fn exempt_globs_match_as_the_setting_says() {
    let e = Exempt::new(&[
        "*.log".into(),
        "/tmp".into(),
        ".claude/tmp".into(),
        "docs/**/draft-*.md".into(),
    ])
    .unwrap();
    for yes in [
        "/p/build/run.log",
        "/tmp",
        "/tmp/x/y.rs",
        "/p/.claude/tmp",
        "/p/.claude/tmp/check/a.rs",
        "/p/docs/a/b/draft-1.md",
    ] {
        assert!(e.matches(Path::new(yes)), "{yes}");
    }
    for no in [
        "/p/src/log.rs",
        "/p/tmpfile",
        "/var/tmp/x",
        "/p/.claude/tmpx/a",
        "/p/docs/final.md",
    ] {
        assert!(!e.matches(Path::new(no)), "{no}");
    }
    assert!(
        Exempt::new(&["a[".into()]).is_ok(),
        "a glob has no classes: `[` is plain"
    );
    let d = Exempt::new(&Exempt::defaults()).unwrap();
    for yes in [
        "/tmp/claude-1/x/tasks/a.output",
        "/p/.git/HEAD",
        "/p/logs/a",
        "/p/x.log",
    ] {
        assert!(d.matches(Path::new(yes)), "default: {yes}");
    }
    assert!(!d.matches(Path::new("/p/src/main.rs")));
}

/// The project's servers: the folder itself, one repository inside it, several, and one outside it.
#[test]
fn the_servers_of_a_project() {
    let p = Path::new("/w/p");
    let one = served(p, &[PathBuf::from("/w/p"), PathBuf::from("/w/p/app")]);
    let names: Vec<(String, &str)> = one
        .iter()
        .map(|s| (s.root.display().to_string(), s.server.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            ("/w/p".to_string(), "drgnx-search"),
            ("/w/p/app".to_string(), "drgnx-code")
        ]
    );
    let two = served(
        p,
        &[
            PathBuf::from("/w/p/app"),
            PathBuf::from("/w/p/lib"),
            PathBuf::from("/elsewhere"),
        ],
    );
    let names: Vec<&str> = two.iter().map(|s| s.server.as_str()).collect();
    assert_eq!(names, ["drgnx-search", "drgnx-code-app", "drgnx-code-lib"]);
}

/// A repository's worktrees are read from its git folder, so a worktree outside the repository counts too.
#[test]
fn a_repositorys_worktrees_are_found() {
    let d = tempfile::tempdir().unwrap();
    let repo = d.path().join("repo");
    let wt = d.path().join("elsewhere/wt");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let st = ratatoskr::proc::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    };
    git(&repo, &["init", "-q"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&repo, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    let got = worktrees_of(&repo);
    let wt = std::fs::canonicalize(&wt).unwrap();
    assert!(
        got.iter()
            .any(|g| std::fs::canonicalize(g).ok().as_ref() == Some(&wt)),
        "{got:?}"
    );
    assert!(
        worktrees_of(d.path()).is_empty(),
        "no repository, no worktrees"
    );
}

/// `agents hook stats`: refusals by rule, by agent (a subagent by its type) and by session, from a day on.
#[test]
fn the_logs_counts() {
    let d = tempfile::tempdir().unwrap();
    let path = log::path(d.path());
    let e = |ts: i64, rule: &str, ty: Option<&str>, s: &str| Entry {
        ts_ms: ts,
        rule: rule.into(),
        kind: "claude".into(),
        agent_type: ty.map(str::to_owned),
        session: Some(s.into()),
        ..Entry::default()
    };
    for entry in [
        e(1_000, "deny-def", None, "s1"),
        e(2_000, "deny-def", Some("builder"), "s1"),
        e(3_000, "deny-regex", Some("builder"), "s2"),
        e(4_000, "allow-literal", None, "s2"),
        Entry {
            error: Some("no hub".into()),
            ..e(5_000, "allow-error", None, "s2")
        },
    ] {
        log::append(&path, &entry).unwrap();
    }
    let text = ratatoskr::fsio::read_to_string(&path).unwrap();
    let all = log::stats(&format!("{text}not json\n"), None);
    assert_eq!((all.judged, all.refused, all.errors), (5, 3, 1));
    assert_eq!(all.by_rule.get("deny-def"), Some(&2));
    assert_eq!(all.by_agent.get("claude/builder"), Some(&2));
    assert_eq!(all.by_agent.get("claude"), Some(&1));
    assert_eq!(all.by_session.get("s1"), Some(&2));
    let late = log::stats(&text, Some(2_500));
    assert_eq!((late.judged, late.refused), (3, 1));
    let shown = log::render(&all);
    assert!(
        shown.contains("3 of 5 refused")
            && shown.contains("deny-def")
            && shown.contains("claude/builder"),
        "{shown}"
    );
    let day = 24 * 3600 * 1000;
    assert_eq!(log::since("2d", 10 * day).unwrap(), 8 * day);
    assert_eq!(log::since("12h", day).unwrap(), day / 2);
    assert_eq!(log::since("1970-01-02", 0).unwrap(), day);
    assert!(log::since("yesterday", 0).is_err());
}

/// The command through a real hub: a root the hub serves is guarded, a folder it does not serve is not, and with no hub
/// the command is allowed and the log says why.
#[test]
fn the_hook_command_asks_the_running_hub() {
    let root = support::Root::new();
    let proj = root.dir.path().join("h/proj");
    let repo = proj.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    ratatoskr::fsio::write(repo.join("x.rs"), "fn alpha() {}\n").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "one"],
    ] {
        let st = ratatoskr::proc::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }
    let input_file = root.dir.path().join("t/hook-input.json");
    let run = |input: &Value| -> (i32, String) {
        ratatoskr::fsio::write(&input_file, input.to_string()).unwrap();
        let stdin = std::fs::File::open(&input_file).unwrap();
        let child = ratatoskr::proc::Command::new(support::BIN)
            .args(["agents", "hook", "pre-bash", "--project"])
            .arg(&proj)
            .env_clear()
            .envs(root.vars())
            .spawn(
                ratatoskr::proc::Io::file(stdin),
                ratatoskr::proc::Io::Pipe,
                ratatoskr::proc::Io::Null,
            )
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    let grep_def = json!({"tool_input": {"command": format!("grep -n 'fn alpha' {}/x.rs", repo.display())},
                          "cwd": proj, "session_id": "s-hook"});
    // no hub: allowed, and the log says so
    assert_eq!(run(&grep_def), (0, String::new()));
    let state = root.dir.path().join("s/drgnx");
    let logged = ratatoskr::fsio::read_to_string(log::path(&state)).unwrap_or_default();
    assert!(logged.contains("allow-error"), "{logged}");
    let mut hub = support::Hub::start(&root, 1);
    hub.wait_ready(&root.socket());
    let mut c = support::Client::open(&root.socket());
    c.hello(&root.socket());
    c.send(json!({"id": 1, "method": "search/index", "params": {"root": repo}}));
    let (a, _) = c.answer(1);
    assert!(a.get("error").is_none(), "{a}");
    let (code, out) = run(&grep_def);
    assert_eq!(code, 0);
    let out: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let why = out["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(
        why.contains("mcp__drgnx-code__symbols name=\"alpha\""),
        "{why}"
    );
    // a folder no root covers is no business of the hook
    let other = json!({"tool_input": {"command": "grep -n 'fn alpha' /etc/x.rs"}, "cwd": proj});
    assert_eq!(run(&other), (0, String::new()));
    // the exempt paths are the hub's setting (its default names `logs`)
    let logs = json!({"tool_input": {"command": format!("grep -n 'fn alpha' {}/logs/x.rs", repo.display())},
                      "cwd": proj});
    assert_eq!(
        run(&logs),
        (0, String::new()),
        "exempt by agents.hook-exempt"
    );
    let logged = ratatoskr::fsio::read_to_string(log::path(&state)).unwrap();
    assert!(
        logged.contains("\"session\":\"s-hook\"") && logged.contains("deny-def"),
        "{logged}"
    );
}

/// A git worktree of a served repository is guarded too, wherever it lives, and the refusal names it.
#[test]
fn the_hook_command_guards_a_repositorys_worktree() {
    let root = support::Root::new();
    let proj = root.dir.path().join("h/proj");
    let repo = proj.join("app");
    let wt = root.dir.path().join("h/elsewhere/wt");
    std::fs::create_dir_all(&repo).unwrap();
    ratatoskr::fsio::write(repo.join("x.rs"), "fn alpha() {}\n").unwrap();
    let git = |args: &[&str]| {
        let st = ratatoskr::proc::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "one"]);
    git(&["worktree", "add", "-q", wt.to_str().unwrap()]);
    let mut hub = support::Hub::start(&root, 1);
    hub.wait_ready(&root.socket());
    let mut c = support::Client::open(&root.socket());
    c.hello(&root.socket());
    c.send(json!({"id": 1, "method": "search/index", "params": {"root": repo}}));
    let (a, _) = c.answer(1);
    assert!(a.get("error").is_none(), "{a}");
    let input_file = root.dir.path().join("t/hook-input.json");
    let cmd = format!("grep -n 'fn alpha' {}/x.rs", wt.display());
    ratatoskr::fsio::write(
        &input_file,
        json!({"tool_input": {"command": cmd}, "cwd": proj}).to_string(),
    )
    .unwrap();
    let child = ratatoskr::proc::Command::new(support::BIN)
        .args(["agents", "hook", "pre-bash", "--project"])
        .arg(&proj)
        .env_clear()
        .envs(root.vars())
        .spawn(
            ratatoskr::proc::Io::file(std::fs::File::open(&input_file).unwrap()),
            ratatoskr::proc::Io::Pipe,
            ratatoskr::proc::Io::Null,
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    let v: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let why = v["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(
        why.contains("mcp__drgnx-code__symbols name=\"alpha\"") && why.contains("worktree=\""),
        "{why}"
    );
}

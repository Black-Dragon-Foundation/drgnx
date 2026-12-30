//! The search-and-edit hook (`agents_kit::hook`, `agents_kit::log`, `ratatoskr agents hook`): the cases the org
//! folder's hook was built from, a day's refused commands replayed with their verdicts, the messages, the exempt globs,
//! the log's counts, and the command through a real hub.
//!
//! test-pattern: pure (D) for the judge, the messages, the globs and the counts: values in, values out. Handshake (C)
//! for the command through the hub: the hub answers a ping when it is ready, and `search/list` names the root once
//! `search/index` has answered.

use crate::support;

use holl::agents_kit::events::{
    self, Changed, agent_id, bash_report, claim_end, edit_tool, guard, named_mirrors, stamp_path,
    stop, stop_asked, user_messages,
};
use holl::agents_kit::hook::{
    Context, Exempt, Served, command_files, decide, decide_grep, decide_monitor, grep_files, judge,
    judge_run, message, served, worktrees_of,
};
use holl::agents_kit::log::{self, Entry};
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
        ..Context::default()
    }
}

/// `org`, on a machine that builds nowhere itself and runs its checks through a script that forwards them.
fn org_without_builds() -> Context {
    Context {
        local_builds_denied: true,
        check_command: "tooling/check.sh WT tag=T STAGES".into(),
        remote: vec!["ssh".into(), "check.sh".into(), "slot.sh".into()],
        ..org(&["runners-a3b"])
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
        // literals over code are Hrafn's (`search`), also to count them or to list their files; `-L` stays grep's
        (
            "deny-name",
            format!("cd {W} && git grep -n '\"runners.image\"'"),
        ),
        (
            "deny-name",
            format!("cd {W} && grep -rn '\"--light\"' crates"),
        ),
        (
            "deny-name",
            format!("cd {W} && git grep -n 'not built (' -- crates/hub/ratatoskr/src"),
        ),
        (
            "deny-name",
            format!("cd {W} && grep -rn 'create_dir_all' crates/hub/leidangr/src"),
        ),
        (
            "deny-name",
            format!("cd {W} && grep -rn 'set_project_local_for_root\\|only_user_closes_for' crates"),
        ),
        (
            "deny-name",
            format!("cd {W} && grep -rn -F 'fn dial' crates"),
        ),
        (
            "deny-name",
            "grep -n run_pass_with drgnx/crates/x.rs".into(),
        ),
        (
            "deny-name",
            format!("cd {W} && git grep -F -e 'ctx:' -e 'ubatch:' -- crates/hub"),
        ),
        (
            "deny-name",
            format!("cd {W} && grep -n -F 'the hub' crates/hub/x.rs"),
        ),
        (
            "deny-name",
            format!("cd {W} && git grep -l -F 'ProjectWatch' -- crates/hub/ratatoskr"),
        ),
        (
            "deny-name",
            format!("cd {W} && grep -c -F '1700000000 +0000' test/conformance/search/history-commits.txt"),
        ),
        (
            "deny-name",
            format!("cd {W} && grep -rl create_dir_all crates"),
        ),
        (
            "allow-literal",
            format!("cd {W} && grep -rL create_dir_all crates"),
        ),
        (
            "allow-literal",
            "grep -n -F 'Tests' drgnx/../docs/plans/drgnx/x.md".into(),
        ),
        (
            "allow-literal",
            "grep -n -F 'exact names' drgnx/AGENTS.md".into(),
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
            "allow-literal",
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
        (
            "allow",
            format!("cd {W} && cat /tmp/claude-1000/x/tasks/b.output 2>/dev/null | head"),
        ),
        (
            "deny-pipe",
            format!("cd {W} && cat crates/x.rs 2>/dev/null | grep -n -F dial"),
        ),
        ("allow", format!("cd {W} && git log -S 'fn dial' --oneline")),
        // sed/awk/perl, heredocs
        ("deny-read", "sed -n 1,40p drgnx/AGENTS.md".into()),
        ("deny-edit", "sed -i s/a/b/ tooling/drgnx-check.sh".into()),
        ("allow", "awk '{print $1}' .claude/tmp/check/x/run.log".into()),
        ("allow-unknown", "awk 'length($2) > 300' $S/fixture.tsv".into()),
        ("deny-heredoc", "cat > tooling/x.sh <<EOF\necho\nEOF".into()),
        ("allow", "cat > .claude/tmp/x.sh <<EOF\necho\nEOF".into()),
        // a `cd` of the same command names where a relative file is
        ("allow", "cd /tmp/s && cat > x.sh <<EOF\necho\nEOF".into()),
        ("allow", "cd $S; cat > x.sh <<EOF\necho\nEOF".into()),
        ("deny-heredoc", "cd tooling && cat > x.sh <<EOF\necho\nEOF".into()),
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
        m.contains("mcp__drgnx__code op=symbols args={\"names\":[\"alpha\",\"beta\"]")
            && m.contains("\"worktree\":\"runners-a3b\""),
        "several names: one symbols call with the worktree: {m}"
    );
    let one = message(
        &judge("grep -n 'fn alpha' drgnx/crates/x.rs", Path::new(ORG), &cx),
        &cx,
    );
    assert!(
        one.contains(
            "mcp__drgnx__code op=symbols args={\"name\":\"alpha\",\"match\":\"exact\",\"worktree\":\"drgnx\"}"
        ),
        "a repository inside the project is not the session's own: the call names it as the worktree: {one}"
    );
    // the project's own folder is the session's own repository: no worktree
    let own = message(
        &judge("grep -n 'fn alpha' docs/x.rs", Path::new(ORG), &cx),
        &cx,
    );
    assert!(
        own.contains("args={\"name\":\"alpha\",\"match\":\"exact\"}") && !own.contains("worktree"),
        "{own}"
    );
    let docs = message(&judge("grep -rn 'why.*TEI' kb", Path::new(ORG), &cx), &cx);
    assert!(docs.contains("mcp__drgnx__code op=search"), "{docs}");
    let heads = message(
        &judge("grep -n '^### ' docs/plans/x.md", Path::new(ORG), &cx),
        &cx,
    );
    assert!(
        heads.contains("mcp__drgnx__code op=outline") && heads.contains("docs/plans/x.md"),
        "{heads}"
    );
    for (cmd, word) in [
        (
            format!("cd {W} && grep -n -A9 'Frame::Finished' crates/q.rs"),
            "outline",
        ),
        ("cat drgnx/AGENTS.md | grep -n Tests".to_string(), "Read"),
        ("sed -n 1,40p drgnx/AGENTS.md".to_string(), "Read"),
        // the edit hook refuses the agent's own tools for these files, so the words name `change`
        (
            "sed -i s/a/b/ tooling/x.sh".to_string(),
            "mcp__drgnx__change op=edit",
        ),
        (
            "cat > tooling/x.sh <<EOF\necho\nEOF".to_string(),
            "mcp__drgnx__change op=edit",
        ),
    ] {
        let m = message(&judge(&cmd, Path::new(ORG), &cx), &cx);
        assert!(m.starts_with("Refused: ") && m.contains(word), "{cmd}: {m}");
    }
    // opencode names an MCP tool SERVER_TOOL (`drgnx_code`)
    let oc = Context {
        kind: "opencode".into(),
        ..org(&["runners-a3b"])
    };
    let m = message(
        &judge("grep -n 'fn alpha' drgnx/crates/x.rs", Path::new(ORG), &oc),
        &oc,
    );
    assert!(
        m.contains("drgnx_code op=symbols args={\"name\":\"alpha\""),
        "{m}"
    );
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
        json!({"tool_input": {"command": "grep -L alpha drgnx/x.rs"}, "cwd": ORG}),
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
    // the hub may list one root twice (an index store per embedding fingerprint): still one repository, one server
    let twice = served(
        p,
        &[
            PathBuf::from("/w/p/app"),
            PathBuf::from("/w/p"),
            PathBuf::from("/w/p/app"),
            PathBuf::from("/w/p"),
        ],
    );
    let names: Vec<&str> = twice.iter().map(|s| s.server.as_str()).collect();
    assert_eq!(names, ["drgnx-search", "drgnx-code"]);
}

/// A repository's worktrees are read from its git folder, so a worktree outside the repository counts too.
#[test]
fn a_repositorys_worktrees_are_found() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        let wt = d.path().join("elsewhere/wt");
        eitri::fs::create_dir_all(b, &repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let st = holl::proc::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .status(b)
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
        git(&repo, &["worktree", "add", "-q", wt.to_str().unwrap()]);
        let got = worktrees_of(b, &repo);
        let wt = eitri::fs::canonicalize(b, &wt).unwrap();
        assert!(
            got.iter()
                .any(|g| eitri::fs::canonicalize(b, g).ok().as_ref() == Some(&wt)),
            "{got:?}"
        );
        assert!(
            worktrees_of(b, d.path()).is_empty(),
            "no repository, no worktrees"
        );
    })
    .unwrap();
}

/// `agents hook stats`: refusals by rule, by agent (a subagent by its type) and by session, from a day on.
#[test]
fn the_logs_counts() {
    saman::entry(|b| {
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
            log::append(b, &path, &entry).unwrap();
        }
        let text = eitri::fs::read_to_string(b, &path).unwrap();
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
    })
    .unwrap();
}

/// The command through a real hub: a root the hub serves is guarded, a folder it does not serve is not, and with no hub
/// the command is allowed and the log says why.
#[test]
fn the_hook_command_asks_the_running_hub() {
    saman::entry(|b| {
    let root = support::Root::new(b);
    let proj = root.dir.path().join("h/proj");
    let repo = proj.join("app");
    eitri::fs::create_dir_all(b, &repo).unwrap();
    eitri::fs::write(b, repo.join("x.rs"), "fn alpha() {}\n").unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "one"],
    ] {
        let st = holl::proc::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .status(b)
            .unwrap();
        assert!(st.success(), "git {args:?}");
    }
    let input_file = root.dir.path().join("t/hook-input.json");
    let run = |input: &Value| -> (i32, String) {
        eitri::fs::write(b, &input_file, input.to_string()).unwrap();
        let stdin = eitri::fs::open(b, &input_file).unwrap();
        let child = holl::proc::Command::new(support::BIN)
            .args(["agents", "hook", "pre-bash", "--project"])
            .arg(&proj)
            .env_clear()
            .envs(root.vars())
            .spawn(b,
                holl::proc::Io::file(stdin),
                holl::proc::Io::Pipe,
                holl::proc::Io::Null,
            )
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    // a search needs no grammar, so the hub's search can answer it in a test hub
    let grep_def = json!({"tool_input": {"command": format!("grep -n 'al.*ha' {}/x.rs", repo.display())},
                          "cwd": proj, "session_id": "s-hook"});
    // no hub: allowed, and the log says so
    assert_eq!(run(&grep_def), (0, String::new()));
    let state = root.dir.path().join("s/drgnx");
    let logged = eitri::fs::read_to_string(b, log::path(&state)).unwrap_or_default();
    assert!(logged.contains("allow-error"), "{logged}");
    let mut hub = support::Hub::start(b, &root, 1);
    hub.wait_ready(b, &root.socket(b));
    let mut c = support::Client::open(b, &root.socket(b));
    c.hello(b, &root.socket(b));
    c.send(json!({"id": 1, "method": "search/index", "params": {"root": repo}}));
    let (a, _) = c.answer(1);
    assert!(a.get("error").is_none(), "{a}\nthe hub's stderr:\n{}", hub.stderr_text(b));
    // the hook allows until the index's first pass ended: it is asked again until the search can answer
    let (code, out) = skuld::wait_until("the hook refuses the search", 60, || {
        Some(run(&grep_def)).filter(|(_, out)| !out.is_empty())
    });
    assert_eq!(code, 0);
    let out: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let why = out["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(why.contains("mcp__drgnx__code op=search args={\"query\":"), "{why}");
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
    let logged = eitri::fs::read_to_string(b, log::path(&state)).unwrap();
    assert!(
        logged.contains("\"session\":\"s-hook\"") && logged.contains("deny-regex"),
        "{logged}"
    );
    hub.end(b);
}).unwrap();
}

/// A git worktree of a served repository is guarded too, wherever it lives, and the refusal names it.
#[test]
fn the_hook_command_guards_a_repositorys_worktree() {
    saman::entry(|b| {
        let root = support::Root::new(b);
        let proj = root.dir.path().join("h/proj");
        let repo = proj.join("app");
        let wt = root.dir.path().join("h/elsewhere/wt");
        eitri::fs::create_dir_all(b, &repo).unwrap();
        eitri::fs::write(b, repo.join("x.rs"), "fn alpha() {}\n").unwrap();
        let git = |args: &[&str]| {
            let st = holl::proc::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .status(b)
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "one"]);
        git(&["worktree", "add", "-q", wt.to_str().unwrap()]);
        let mut hub = support::Hub::start(b, &root, 1);
        hub.wait_ready(b, &root.socket(b));
        let mut c = support::Client::open(b, &root.socket(b));
        c.hello(b, &root.socket(b));
        c.send(json!({"id": 1, "method": "search/index", "params": {"root": repo}}));
        let (a, _) = c.answer(1);
        assert!(
            a.get("error").is_none(),
            "{a}\nthe hub's stderr:\n{}",
            hub.stderr_text(b)
        );
        // the hub checks a worktree at its first question
        c.send(
            json!({"id": 2, "method": "search/symbols", "params": {"root": wt, "name": "alpha"}}),
        );
        let (a, _) = c.answer(2);
        assert!(a.get("error").is_none(), "{a}");
        let input_file = root.dir.path().join("t/hook-input.json");
        let cmd = format!("grep -n 'al.*ha' {}/x.rs", wt.display());
        eitri::fs::write(
            b,
            &input_file,
            json!({"tool_input": {"command": cmd}, "cwd": proj}).to_string(),
        )
        .unwrap();
        // the worktree is checked after its first question: the hook is asked again until the search can answer
        let out = skuld::wait_until("the hook refuses the search", 60, || {
            let child = holl::proc::Command::new(support::BIN)
                .args(["agents", "hook", "pre-bash", "--project"])
                .arg(&proj)
                .env_clear()
                .envs(root.vars())
                .spawn(
                    b,
                    holl::proc::Io::file(eitri::fs::open(b, &input_file).unwrap()),
                    holl::proc::Io::Pipe,
                    holl::proc::Io::Null,
                )
                .unwrap();
            let out = child.wait_with_output().unwrap();
            let out = String::from_utf8_lossy(&out.stdout).into_owned();
            Some(out).filter(|out| !out.is_empty())
        });
        let v: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out:?}"));
        let why = v["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        assert!(
            why.contains("mcp__drgnx__code op=search args={\"query\":")
                && why.contains("\"worktree\":\""),
            "{why}"
        );
        hub.end(b);
    })
    .unwrap();
}

/// Hrafn answers a name or a string over code, and its count and its files: the refusal names the one `search` call with
/// the words, the answer, the paths and the worktree filled in. A grep that no call asks the same way (a flag, a
/// revision, a pathspec, a path or a pattern of its own) goes through when it lists or counts, and a refusal of its
/// lines says so. `-L`, `-v`, a count of every line and the docs, kb and plans stay grep's.
#[test]
fn a_grep_over_code_is_refused_with_the_search_call_that_answers_it() {
    let cx = Context {
        dirs: vec![format!("{W}/app"), format!("{W}/crates")],
        ..org(&["runners-a3b"])
    };
    let ask = |cmd: &str| message(&judge(cmd, Path::new(ORG), &cx), &cx);
    let call = |args: &str| {
        format!("mcp__drgnx__code op=search args={{{args},\"worktree\":\"runners-a3b\"}}")
    };
    for (cmd, args) in [
        (
            "grep -rlF create_dir_all app crates",
            r#""query":"create_dir_all","mode":"text","answer":"files","case":"sensitive","include":["app/","crates/"]"#,
        ),
        (
            "grep -c Frame app/src/frame.rs",
            r#""query":"Frame","mode":"text","answer":"count","path":"app/src/frame.rs""#,
        ),
        (
            "grep -nwi 'alpha\\|beta' app/src/frame.rs",
            r#""any":["alpha","beta"],"mode":"text","case":"insensitive","word":true,"path":"app/src/frame.rs""#,
        ),
        (
            "grep -c 'alpha\\|beta' app/src/frame.rs",
            r#""query":"alpha|beta","mode":"regex","answer":"count","case":"sensitive","path":"app/src/frame.rs""#,
        ),
        (
            "grep -rl 'spawn.*timeout' crates",
            r#""query":"spawn.*timeout","mode":"regex","answer":"files","case":"sensitive","path":"crates/""#,
        ),
        // a `(` of a basic regex is itself
        (
            "grep -rl 'spawn(.*timeout' crates",
            r#""query":"spawn\\(.*timeout","mode":"regex","answer":"files","case":"sensitive","path":"crates/""#,
        ),
        // fixed words stay as they are
        (
            "grep -rlF 'a.b(' crates",
            r#""query":"a.b(","mode":"text","answer":"files","case":"sensitive","path":"crates/""#,
        ),
        // a file at the root is that file, not each file of its name
        (
            "grep -c name Cargo.toml",
            r#""query":"name","mode":"text","answer":"count","case":"sensitive","include":["Cargo.toml","Cargo.toml/"],"exclude":["*/**/Cargo.toml"]"#,
        ),
    ] {
        let said = ask(&format!("cd {W} && {cmd}"));
        assert!(said.contains(&call(args)), "{cmd}: {said}");
    }
    let name = ask(&format!("cd {W} && grep -rn 'create_dir_all' crates"));
    assert!(
        name.contains(
            "mcp__drgnx__code op=symbols args={\"name\":\"create_dir_all\",\"match\":\"exact\""
        ),
        "{name}"
    );
    for cmd in [
        "grep -rL create_dir_all crates",
        "grep -v create_dir_all crates/x.rs",
        "grep -c '' crates/x.rs",
        "grep -n create_dir_all kb/x.md",
        "grep -rl --include=*.rs create_dir_all crates",
        "grep -rl --exclude-dir=target create_dir_all crates",
        "rg -l -g '*.rs' create_dir_all crates",
        "rg -l -t rust create_dir_all crates",
        "grep -rlo create_dir_all crates",
        "grep -rl \"$w\" crates",
        "grep -rl 'a\\d' crates",
        "grep -rl create_dir_all crates /etc",
        "grep -rl create_dir_all crates/*/src",
        "grep -rl -f words.txt crates",
        "git grep -l create_dir_all HEAD~3 -- crates",
        "git grep -l create_dir_all main -- app",
        "git grep -l --cached create_dir_all",
        "git grep -l create_dir_all -- crates ':!crates/x'",
    ] {
        let cmd = format!("cd {W} && {cmd}");
        assert_eq!(rule(&cmd, &cx), "allow-literal", "{cmd}");
    }
    // lines that no call asks the same way are refused as before, with the way on
    for (cmd, refused) in [
        ("grep -rn --include=*.rs create_dir_all crates", "deny-name"),
        ("git grep -n create_dir_all main -- crates", "deny-name"),
        ("grep -rn -f words.txt crates", "deny-regex"),
    ] {
        let cmd = format!("cd {W} && {cmd}");
        assert_eq!(rule(&cmd, &cx), refused, "{cmd}");
        let said = ask(&cmd);
        assert!(
            said.contains("use grep -l to go on") && !said.contains("\"mode\""),
            "{cmd}: {said}"
        );
    }
    assert_eq!(rule("grep -rn 'plain words' kb", &cx), "allow-literal");
}

/// `agents.hook-search = "relaxed"`: the search refusals are allowed and logged under `relaxed-RULE`; the edit refusals,
/// the wait rule and the build rule stay.
#[test]
fn the_relax_setting_lets_the_search_refusals_through_and_names_them() {
    let strict = org(&["runners-a3b"]);
    let relaxed = Context {
        search_relaxed: true,
        ..org(&["runners-a3b"])
    };
    for cmd in [
        "grep -n 'fn alpha' drgnx/crates/x.rs".to_string(),
        "grep -rn 'create_dir_all' drgnx/crates".to_string(),
        "grep -rn 'spawn.*timeout' drgnx/crates".to_string(),
        "cat drgnx/AGENTS.md | grep -n Tests".to_string(),
        "sed -n 1,40p drgnx/AGENTS.md".to_string(),
        "grep -n '^## ' drgnx/AGENTS.md".to_string(),
    ] {
        let was = judge(&cmd, Path::new(ORG), &strict);
        assert!(was.denies(), "{cmd}");
        let now = judge(&cmd, Path::new(ORG), &relaxed);
        assert_eq!(now.rule, format!("relaxed-{}", was.rule), "{cmd}");
        assert!(!now.denies(), "{cmd}");
        assert_eq!(now.fired, [format!("relaxed-{}", was.rule)], "{cmd}");
        let input = json!({"tool_input": {"command": cmd}, "cwd": ORG});
        assert_eq!(decide(&input, &relaxed).1, None, "{cmd}");
    }
    for cmd in [
        "sed -i s/a/b/ tooling/x.sh",
        "cat > tooling/x.sh <<EOF\necho\nEOF",
        "until [ -f summary ]; do sleep 20; done",
    ] {
        assert!(judge(cmd, Path::new(ORG), &relaxed).denies(), "{cmd}");
    }
    let v = judge(
        "grep -n 'fn a' drgnx/x.rs; sed -i s/a/b/ tooling/x.sh",
        Path::new(ORG),
        &relaxed,
    );
    assert_eq!(v.rule, "deny-edit");
    assert_eq!(v.fired, ["deny-edit", "relaxed-deny-def"]);
}

/// The wait rule: polling is refused (in the foreground and the background), the one run as ONE command, a bare wait
/// and the Monitor are not.
#[test]
fn the_wait_rule_refuses_polling_and_lets_the_one_run_through() {
    let cx = org_without_builds();
    let judged = |cmd: &str, bg: bool| judge_run(cmd, Path::new(ORG), bg, &cx).rule;
    for (cmd, bg) in [
        ("until [ -f summary ]; do sleep 20; done", true),
        ("while pgrep -f nextest; do echo x; done", false),
        ("for i in 1 2 3; do ls; sleep 5; done", false),
        ("timeout 60 tail --pid=123 -f x.log", false),
        ("tail --pid=$(pgrep -f check) -f /dev/null", false),
        ("tail --pid=\"$(pgrep -f check)\" -f /dev/null", false),
        ("tooling/check.sh WT tag=T nextest > out 2>&1 &", false),
        ("nohup tooling/check.sh WT nextest", true),
        ("sleep 60 && tail -5 run.log", false),
        ("sleep 30; grep x run.log", false),
        ("watch -n 5 ls", false),
    ] {
        assert_eq!(judged(cmd, bg), "deny-wait", "{cmd}");
    }
    for (cmd, bg) in [
        (
            "tooling/check.sh WT tag=T nextest > .claude/tmp/T.out 2>&1; echo RC=$? >> .claude/tmp/T.out; tail -20 .claude/tmp/T.out",
            true,
        ),
        ("tail --pid=123 -f /dev/null; tail -20 LOG", true),
        ("sleep 60", false),
        ("sleep 5 && ls", true),
        ("ssh desktop 'sleep 3 && ls'", false),
        ("git commit -m 'no sleep 5 loops here'", false),
    ] {
        assert_eq!(judged(cmd, bg), "allow", "{cmd}");
    }
    // through the agent's JSON: the background flag is the agent's own
    let looping = json!({"tool_input": {"command": "until [ -f x ]; do sleep 5; done", "run_in_background": true}, "cwd": ORG});
    let (v, out) = decide(&looping, &cx);
    assert_eq!(v.rule, "deny-wait");
    let out: Value = serde_json::from_str(&out.expect("a deny")).unwrap();
    let why = out["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(
        why.starts_with("Blocked: a loop that sleeps")
            && why.contains("run_in_background")
            && why.contains("tooling/check.sh WT tag=T STAGES"),
        "the refusal names the project's check command: {why}"
    );
    let chained =
        json!({"tool_input": {"command": "sleep 5 && ls", "run_in_background": true}, "cwd": ORG});
    assert_eq!(decide(&chained, &cx).1, None);
    // the Monitor tool is judged by the same rule
    let (v, out) = decide_monitor(
        &json!({"tool_input": {"command": "until grep -q done x.log; do sleep 5; done"}}),
        &cx,
    );
    assert_eq!((v.rule.as_str(), out.is_some()), ("deny-wait", true));
    let (v, out) = decide_monitor(
        &json!({"tool_input": {"command": "tail --pid=123 -n +1 -f run.log | grep --line-buffered -E 'FAIL|panicked'"}}),
        &cx,
    );
    assert_eq!((v.rule.as_str(), out), ("allow", None));
}

/// The wait rule also refuses the waits without `sleep` that the org folder's script caught: a loop on a condition
/// (busy or not), `read -t` as a timer, an interpreter's wait loop, and `gh run watch` outside a Monitor. Prose (a
/// heredoc's body, a commit's `-m` text) says "while … do" without running it, and a `while read` loop reads a
/// stream: both stay allowed.
#[test]
fn the_wait_rule_refuses_waits_without_sleep_and_reads_no_prose() {
    let cx = org_without_builds();
    let judged = |cmd: &str, bg: bool| judge_run(cmd, Path::new(ORG), bg, &cx).rule;
    for (cmd, bg) in [
        ("until [ -f s ]; do :; done; cat s", true),
        ("until [ -s x ]; do true; done; echo done", false),
        (
            "while [ ! -s x ]; do read -t 5 < /dev/zero || true; done",
            false,
        ),
        ("while true; do [ -f s ] && break; done", true),
        ("while ! test -f s; do :; done", true),
        ("read -t 30 x < /dev/zero; cat s", false),
        (
            "perl -e 'select(undef,undef,undef,5) until -e \"s\"'",
            false,
        ),
        (
            "python3 -c 'import os,time\nwhile not os.path.exists(\"s\"): time.sleep(5)'",
            true,
        ),
        ("gh run watch 1 -R o/r --exit-status", true),
        (
            "gh run watch 4 --interval 30 | grep -m1 X; gh run view 4",
            false,
        ),
    ] {
        assert_eq!(judged(cmd, bg), "deny-wait", "{cmd}");
    }
    for (cmd, bg) in [
        ("git commit -m \"until x; do y\nwhile z; do w\"", false),
        (
            "git commit -F - <<'EOF'\nwait until done; do this\nwhile x; do y; done\nEOF",
            false,
        ),
        (
            "cat > .claude/tmp/x.sh <<EOF\nwhile true; do :; done\nEOF",
            false,
        ),
        ("while read -r l; do echo $l; done < .claude/tmp/f", false),
        ("git log | while IFS= read -r l; do echo $l; done", false),
    ] {
        assert_eq!(judged(cmd, bg), "allow", "{cmd}");
    }
    // the Monitor streams `gh run watch`: the one allowed form; a busy loop is refused there too
    let (v, out) = decide_monitor(
        &json!({"tool_input": {"command": "gh run watch 1 -R o/r"}}),
        &cx,
    );
    assert_eq!((v.rule.as_str(), out), ("allow", None));
    let (v, _) = decide_monitor(
        &json!({"tool_input": {"command": "until [ -f s ]; do :; done"}}),
        &cx,
    );
    assert_eq!(v.rule, "deny-wait");
}

/// The build rule: a build, test or compiler run is refused where `agents.local-builds` is `deny`, unless the command
/// forwards its work (`ssh`, a remote command) or is `cargo fmt`; where builds are allowed nothing is refused.
#[test]
fn the_build_rule_refuses_local_builds_only_where_the_setting_denies_them() {
    let denied = org_without_builds();
    let allowed = org(&[]);
    for cmd in [
        "cargo build -p x",
        "cargo +nightly test",
        "cd crates && cargo clippy --all-targets",
        "cargo fmt && cargo build",
        "RUSTFLAGS=-Dwarnings cargo check",
        "sudo cargo build",
        "rustc main.rs",
        "cargo-nextest nextest run",
        "npm install",
        "pnpm run build",
        "npx vitest run",
        "go test ./...",
        "make all",
        "cmake --build .",
        "gcc -o a a.c",
        "podman build .",
        "podman run --rm x",
        "echo hi && cargo build",
        "(cargo test)",
    ] {
        assert_eq!(rule(cmd, &denied), "deny-build", "{cmd}");
        assert_eq!(rule(cmd, &allowed), "allow", "builds allowed: {cmd}");
    }
    for cmd in [
        "cargo fmt -p ratatoskr",
        "cargo --version",
        "rustc --version",
        "git commit -m 'cargo build later'",
        "echo cargo build",
        "ssh desktop cargo build",
        "tooling/check.sh WT tag=T nextest",
        "tooling/slot.sh cargo build",
        "ls",
        "podman ps",
        "npm --version",
    ] {
        assert_eq!(rule(cmd, &denied), "allow", "{cmd}");
    }
    let m = message(&judge("cargo build", Path::new(ORG), &denied), &denied);
    assert!(
        m.starts_with("Blocked: cargo on this machine")
            && m.contains("tooling/check.sh WT tag=T STAGES")
            && m.contains("agents.local-builds"),
        "{m}"
    );
    let plain = Context {
        local_builds_denied: true,
        ..org(&[])
    };
    let m = message(&judge("cargo build", Path::new(ORG), &plain), &plain);
    assert!(m.contains("the project's check command"), "{m}");
}

/// One parse, every rule: a command that a definition lookup, a build and a sleep chain all refuse is answered with the
/// highest rank, and the verdict (and the log) names every rule that fired.
#[test]
fn every_rule_judges_one_parse_and_the_highest_rank_wins() {
    saman::entry(|b| {
        let cx = org_without_builds();
        let cmd = format!("cd {W} && grep -n 'fn alpha' crates/x.rs; cargo build; sleep 5 && ls");
        let v = judge(&cmd, Path::new(ORG), &cx);
        assert_eq!(v.rule, "deny-def");
        assert_eq!(v.fired, ["deny-def", "deny-wait", "deny-build"]);
        let v = judge("cargo build; sleep 5 && ls", Path::new(ORG), &cx);
        assert_eq!(v.rule, "deny-wait");
        assert_eq!(v.fired, ["deny-wait", "deny-build"]);
        let v = judge("ls", Path::new(ORG), &cx);
        assert_eq!((v.rule.as_str(), v.fired.len()), ("allow", 0));
        // the log line keeps them
        let d = tempfile::tempdir().unwrap();
        let path = log::path(d.path());
        let e = Entry {
            ts_ms: 1,
            event: "pre-bash".into(),
            rule: "deny-def".into(),
            fired: vec!["deny-def".into(), "deny-wait".into()],
            kind: "claude".into(),
            ..Entry::default()
        };
        log::append(b, &path, &e).unwrap();
        let text = eitri::fs::read_to_string(b, &path).unwrap();
        assert!(
            text.contains("\"event\":\"pre-bash\"")
                && text.contains("\"fired\":[\"deny-def\",\"deny-wait\"]"),
            "{text}"
        );
        let all = log::stats(&text, None);
        assert_eq!(
            (all.judged, all.refused, all.by_rule.get("deny-def")),
            (1, 1, Some(&1))
        );
    })
    .unwrap();
}

/// An Edit or Write of a mirror of the hub's records is refused with the tool to use; the same file by another path,
/// another file, a notebook and a list with no mirror are judged as they should be.
#[test]
fn an_edit_of_a_mirror_is_refused_with_the_tool_to_use() {
    let cx = org(&[]);
    let mirrors = vec![PathBuf::from(format!("{ORG}/docs/plans/p.md"))];
    let edit = |tool: &str, file: &str| json!({"tool_name": tool, "tool_input": {"file_path": file}, "cwd": ORG});
    let (v, out) = guard(
        &edit("Edit", &format!("{ORG}/docs/plans/p.md")),
        &cx,
        &mirrors,
    );
    assert_eq!(v.rule, "deny-mirror");
    assert_eq!(v.fired, ["deny-mirror"]);
    let out: Value = serde_json::from_str(&out.expect("a deny")).unwrap();
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
    let why = out["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(
        why.contains("work op=task_update")
            && why.contains("work op=records_write")
            && why.contains("work op=plan_write"),
        "{why}"
    );
    for file in [
        format!("{ORG}/docs/plans/../plans/p.md"),
        "docs/plans/p.md".to_string(),
    ] {
        let (v, _) = guard(&edit("Write", &file), &cx, &mirrors);
        assert_eq!(v.rule, "deny-mirror", "{file}");
    }
    let (v, out) = guard(&edit("Edit", "docs/plans/other.md"), &cx, &mirrors);
    assert_eq!((v.rule.as_str(), out), ("allow", None));
    let note = json!({"tool_name": "NotebookEdit", "tool_input": {"notebook_path": format!("{ORG}/docs/plans/p.md")}, "cwd": ORG});
    assert_eq!(guard(&note, &cx, &mirrors).0.rule, "deny-mirror");
    assert_eq!(
        guard(&edit("Edit", &format!("{ORG}/docs/plans/p.md")), &cx, &[]).1,
        None
    );
    assert_eq!(
        guard(
            &json!({"tool_name": "Edit", "tool_input": {}}),
            &cx,
            &mirrors
        )
        .1,
        None
    );
}

/// The mirrors a shell command names are claimed; how a claim ended is typed; the agent's id is its kind and session.
#[test]
fn a_shell_command_names_the_mirrors_it_claims_and_a_claim_ends_typed() {
    let mirrors = [
        PathBuf::from(format!("{ORG}/docs/plans/drgnx/p.md")),
        PathBuf::from(format!("{ORG}/docs/specs/q.md")),
    ];
    let named = |cmd: &str| named_mirrors(cmd, Path::new(ORG), &mirrors);
    assert_eq!(
        named("sed -i s/review/done/ docs/plans/drgnx/p.md"),
        [mirrors[0].clone()],
        "by its path from the project"
    );
    assert_eq!(
        named(&format!("echo x >> {ORG}/docs/specs/q.md")),
        [mirrors[1].clone()],
        "by its full path"
    );
    assert_eq!(named("cat p.md"), [mirrors[0].clone()], "by its file name");
    assert!(named("git status").is_empty());
    assert_eq!(claim_end(2, 2), "claim-released");
    assert_eq!(claim_end(1, 1), "claim-released");
    assert_eq!(
        claim_end(2, 1),
        "claim-expired",
        "a claim the hub ended before its release (a restart)"
    );
    assert_eq!(
        agent_id("claude", &json!({"session_id": "s1"})),
        Some("claude:s1".to_string())
    );
    assert_eq!(agent_id("claude", &json!({"session_id": ""})), None);
    assert_eq!(agent_id("claude", &json!({})), None);
}

/// What a shell command changed is reported with its tool; a tracked source file changed outside a formatter, a generator
/// and the check command carries the rule note.
#[test]
fn a_shell_commands_changes_are_reported_with_their_tool_and_a_note_for_source() {
    let cx = Context {
        check_command: "tooling/check.sh WT".into(),
        remote: vec!["ssh".into()],
        ..Context::default()
    };
    let generators = vec!["UPDATE_METHODS_JSON=1".to_string(), "xtask gen".to_string()];
    let ch = |p: &str, tracked: bool| Changed {
        path: p.into(),
        tracked,
    };
    let src = [ch("/r/src/a.rs", true)];
    let report = |cmd: &str, changed: &[Changed]| bash_report(cmd, changed, &generators, &cx);
    let r = report("sed -i s/a/b/ src/a.rs", &src).unwrap();
    assert_eq!(
        (r.tool, r.paths),
        ("script", vec![PathBuf::from("/r/src/a.rs")])
    );
    assert!(r.note.is_some_and(|n| n.contains("Edit tool")));
    let r = report("python3 gen.py", &src).unwrap();
    assert_eq!((r.tool, r.note.is_some()), ("script", true));
    for (cmd, tool) in [
        ("cargo fmt -p x", "formatter"),
        ("cargo +nightly fmt --all", "formatter"),
        (
            "UPDATE_METHODS_JSON=1 cargo test -p runstav registry",
            "generator",
        ),
        ("cargo xtask gen", "generator"),
        ("tooling/check.sh WT nextest", "shell"),
    ] {
        let r = report(cmd, &src).unwrap();
        assert_eq!((r.tool, r.note), (tool, None), "{cmd}");
    }
    let r = report("echo more >> notes.txt", &[ch("/r/notes.txt", true)]).unwrap();
    assert_eq!((r.tool, r.note), ("shell", None), "not a source file");
    let r = report("echo x > src/new.rs", &[ch("/r/src/new.rs", false)]).unwrap();
    assert_eq!(r.note, None, "an untracked file");
    assert_eq!(report("git status", &[]), None, "nothing changed");
    assert_eq!(edit_tool("Edit"), Some("edit"));
    assert_eq!(edit_tool("MultiEdit"), Some("edit"));
    assert_eq!(edit_tool("Write"), Some("write"));
    assert_eq!(edit_tool("Bash"), None);
}

/// The files a shell command changed are those newer than the session's last tool call (the stamp), read from the git
/// work tree around the command's folder; no stamp, or no repository, is no change.
#[test]
fn the_files_a_shell_command_changed_are_those_newer_than_the_sessions_last_call() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let repo = eitri::fs::canonicalize(b2, d.path()).unwrap().join("repo");
        eitri::fs::create_dir_all(b2, repo.join("src")).unwrap();
        let git = |args: &[&str]| {
            let st = holl::proc::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .status(b2)
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        eitri::fs::write(b2, repo.join("src/a.rs"), "fn a() {}\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "one"]);
        eitri::fs::write(b2, repo.join("src/a.rs"), "fn a() {  }\n").unwrap();
        eitri::fs::write(b2, repo.join("new.txt"), "n\n").unwrap();
        let changed_at = eitri::fs::metadata(b2, repo.join("src/a.rs"))
            .unwrap()
            .modified()
            .unwrap();
        let stamp = d.path().join("stamp");
        eitri::fs::write(b2, &stamp, "").unwrap();
        let stamp_at = |t: std::time::SystemTime| {
            eitri::open_existing(b2, &stamp)
                .map_err(std::io::Error::from)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        let minute = std::time::Duration::from_secs(60);
        stamp_at(changed_at - minute);
        let mut got = events::changed_since(b2, &repo, &stamp);
        got.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            got,
            [
                Changed {
                    path: repo.join("new.txt"),
                    tracked: false
                },
                Changed {
                    path: repo.join("src/a.rs"),
                    tracked: true
                },
            ]
        );
        stamp_at(changed_at + minute);
        assert_eq!(
            events::changed_since(b2, &repo, &stamp),
            [],
            "newer than the stamp: none"
        );
        assert_eq!(
            events::changed_since(b2, &repo, &d.path().join("none")),
            [],
            "a session's first call has no stamp"
        );
        stamp_at(changed_at - minute);
        assert_eq!(
            events::changed_since(b2, d.path(), &stamp),
            [],
            "no repository, no change"
        );
        // the stamps are the hook's own, one per session and kind
        assert_eq!(
            stamp_path(Path::new("/s"), "edit", "a/b..c"),
            PathBuf::from("/s/hub/agents-hook/edit/abc")
        );
        assert_eq!(
            stamp_path(Path::new("/s"), "stop", ""),
            PathBuf::from("/s/hub/agents-hook/stop/none")
        );
    })
    .unwrap();
}

/// The Stop hook asks the main session once after the user's words, is quiet for its own stop, and asks only the agents
/// the setting names.
#[test]
fn the_stop_asks_once_after_the_users_words_and_only_the_agents_the_setting_names() {
    let transcript = [
        r#"{"type":"user","message":{"role":"user","content":"one worktree per plan"}}"#,
        r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}}"#,
        r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"x"}]}}"#,
    ]
    .join("\n");
    assert_eq!(user_messages(&transcript), 1, "a tool result is no message");
    let input = json!({"session_id": "s1", "stop_hook_active": false});
    let (n, out) = stop(&input, &transcript, 0).expect("the user spoke");
    assert_eq!(n, 1);
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(out["decision"], "block");
    let reason = out["reason"].as_str().unwrap();
    assert!(
        reason.contains("work op=decide") && reason.contains("needs-user"),
        "{reason}"
    );
    assert_eq!(
        stop(&input, &transcript, 1),
        None,
        "the same words ask once"
    );
    let more = format!(
        "{transcript}\n{}",
        r#"{"type":"user","message":{"role":"user","content":"and no pool worktrees"}}"#
    );
    assert_eq!(user_messages(&more), 2);
    assert_eq!(
        stop(&json!({"stop_hook_active": true}), &more, 1),
        None,
        "the hook's own stop is quiet"
    );
    assert_eq!(
        stop(&input, &more, 1).map(|s| s.0),
        Some(2),
        "new words ask again"
    );
    let listed = vec!["main".to_string(), "builder".to_string()];
    assert!(stop_asked(&json!({}), &listed), "the main session");
    assert!(stop_asked(&json!({"agent_type": "builder"}), &listed));
    assert!(!stop_asked(&json!({"agent_type": "scout"}), &listed));
    assert!(!stop_asked(&json!({}), &[]), "off by default");
}

/// A native Grep call (Claude Code's own tool) as the hook gets it.
fn grep_call(tool_input: Value) -> Value {
    json!({"tool_name": "Grep", "cwd": ORG, "tool_input": tool_input})
}

/// B1, decision 5. The native Grep tool is judged by the rules of the shell's grep: a content search over code is refused
/// with the call to make (also a file list and a count), a docs search for an exact string is allowed, and a Glob is
/// always allowed (and named in the log).
#[test]
fn the_native_grep_is_judged_as_the_shells_grep_and_a_glob_is_allowed() {
    let cx = org(&["runners-a3b"]);
    let crates = format!("{W}/crates");
    let judged = |ti: Value| decide_grep(&grep_call(ti), &cx);
    // a name over code, in content mode
    let (v, out) =
        judged(json!({"pattern": "create_dir_all", "path": crates, "output_mode": "content"}));
    assert_eq!(v.rule, "deny-name", "{v:?}");
    let out = out.expect("a refusal prints a deny");
    assert!(out.contains("\"permissionDecision\":\"deny\""), "{out}");
    assert!(
        out.contains("mcp__drgnx__code op=search") && out.contains("runners-a3b"),
        "{out}"
    );
    // the default is a file list; the call asks for the same
    for (mode, answer) in [
        (json!("files_with_matches"), "files"),
        (json!("count"), "count"),
        (Value::Null, "files"),
    ] {
        let (v, out) =
            judged(json!({"pattern": "create_dir_all", "path": crates, "output_mode": mode}));
        assert_eq!(v.rule, "deny-name", "{mode}");
        assert_eq!(v.ask.answer, Some(answer), "{mode}");
        assert!(out.is_some(), "{mode}");
    }
    // a definition, a body through context lines, a regex
    let (v, _) = judged(json!({"pattern": "fn dial", "path": crates, "output_mode": "content"}));
    assert_eq!(v.rule, "deny-def");
    let (v, _) = judged(
        json!({"pattern": "Frame::Finished", "path": crates, "output_mode": "content", "-A": 25}),
    );
    assert_eq!(v.rule, "deny-body");
    let (v, _) =
        judged(json!({"pattern": "spawn.*timeout", "path": crates, "output_mode": "content"}));
    assert_eq!(v.rule, "deny-regex");
    // docs, kb and plans: an exact string stays grep's
    let (v, out) = judged(
        json!({"pattern": "plain words", "path": format!("{ORG}/kb"), "output_mode": "content"}),
    );
    assert_eq!((v.rule.as_str(), out), ("allow-literal", None));
    // a path the project does not serve
    let (v, _) =
        judged(json!({"pattern": "create_dir_all", "path": "/etc", "output_mode": "content"}));
    assert_eq!(v.rule, "allow");
    // no path: the folder the call runs in
    let (v, _) = decide_grep(
        &json!({"tool_name": "Grep", "cwd": W, "tool_input": {"pattern": "create_dir_all", "output_mode": "content"}}),
        &cx,
    );
    assert_eq!(v.rule, "deny-name");
    // a Glob lists names: allowed, and the log names it
    let (v, out) = decide_grep(
        &json!({"tool_name": "Glob", "cwd": W, "tool_input": {"pattern": "**/*.rs", "path": crates}}),
        &cx,
    );
    assert_eq!((v.rule.as_str(), out), ("allow-glob", None));
    // the relax setting lets the native tool through, named, as it does the shell
    let relaxed = Context {
        search_relaxed: true,
        ..org(&["runners-a3b"])
    };
    let (v, out) = decide_grep(
        &grep_call(json!({"pattern": "create_dir_all", "path": crates, "output_mode": "content"})),
        &relaxed,
    );
    assert_eq!((v.rule.as_str(), out), ("relaxed-deny-name", None));
}

/// A native Read call as the hook gets it.
fn read_call(tool_input: Value) -> Value {
    json!({"tool_name": "Read", "cwd": ORG, "tool_input": tool_input})
}

/// Task 24a. The native Read tool over a served file is refused with the `code op=read` call that has the same lines;
/// a file Hrafn does not hold (no grammar, ignored, binary) and a path outside the roots are allowed; the relax setting
/// lets the Read through, named, as it does the searches.
#[test]
fn a_read_of_a_rust_file_is_refused_with_the_same_range_as_code_read() {
    let cx = org(&["runners-a3b"]);
    let file = format!("{W}/crates/x/src/lib.rs");
    let (v, out) = decide_grep(
        &read_call(json!({"file_path": file, "offset": 40, "limit": 21})),
        &cx,
    );
    assert_eq!(v.rule, "deny-read-file", "{v:?}");
    let out = out.expect("a refusal prints a deny");
    assert!(
        out.contains("mcp__drgnx__code op=read")
            && out.contains("crates/x/src/lib.rs")
            && out.contains("40-60")
            && out.contains("runners-a3b"),
        "{out}"
    );
    // the whole file: no lines in the call
    let (v, out) = decide_grep(&read_call(json!({"file_path": file})), &cx);
    assert_eq!(v.rule, "deny-read-file");
    assert!(!out.expect("a deny").contains("\\\"lines\\\""));
    assert_eq!(
        grep_files(&read_call(json!({"file_path": file})), &cx),
        std::slice::from_ref(&file)
    );
    // a path the project does not serve
    let (v, out) = decide_grep(&read_call(json!({"file_path": "/etc/hosts"})), &cx);
    assert_eq!((v.rule.as_str(), out), ("allow", None));
    // the relax setting: allowed, and the log names the rule
    let relaxed = Context {
        search_relaxed: true,
        ..org(&["runners-a3b"])
    };
    let (v, out) = decide_grep(&read_call(json!({"file_path": file})), &relaxed);
    assert_eq!((v.rule.as_str(), out), ("relaxed-deny-read-file", None));
}

/// Task 24a. A file Hrafn does not hold (its grammar is missing, git ignores it, it is binary) is read with the Read tool.
#[test]
fn a_read_of_a_file_with_no_grammar_is_allowed() {
    let file = format!("{W}/crates/x/src/local.dat");
    let held = org(&["runners-a3b"]);
    let call = read_call(json!({"file_path": file}));
    assert_eq!(decide_grep(&call, &held).0.rule, "deny-read-file");
    let unheld = Context {
        unheld: vec![file.clone()],
        ..org(&["runners-a3b"])
    };
    assert_eq!(decide_grep(&call, &unheld).0.rule, "allow");
}

/// B1, decisions 4 and 5. Before a refusal the hook asks Hrafn whether it holds the file: a file it does not hold (git
/// ignores it, a secret, a binary) is allowed, as a native Grep call and as a shell command. `command_files` and
/// `grep_files` name the files to ask about.
#[test]
fn a_file_hrafn_does_not_hold_is_not_refused_and_the_files_to_ask_are_named() {
    let file = format!("{W}/crates/x/src/local.rs");
    let other = format!("{W}/crates/x/src/other.rs");
    let cx = org(&["runners-a3b"]);
    let cmd = format!("grep -n 'needle' {file} {other}");
    assert_eq!(rule(&cmd, &cx), "deny-name");
    assert_eq!(command_files(&cmd, ORG, &cx), [file.clone(), other.clone()]);
    // one file held: the refusal stands; none held: allowed
    let one = Context {
        unheld: vec![file.clone()],
        ..org(&["runners-a3b"])
    };
    assert_eq!(rule(&cmd, &one), "deny-name");
    let both = Context {
        unheld: vec![file.clone(), other.clone()],
        ..org(&["runners-a3b"])
    };
    assert_eq!(
        rule(&cmd, &both),
        "allow",
        "{:?}",
        judge(&cmd, Path::new(ORG), &both)
    );
    // the other rules still judge the command
    let waits = format!("{cmd}; until false; do sleep 1; done");
    assert_eq!(rule(&waits, &both), "deny-wait");
    // the native tool: the same
    let call = grep_call(json!({"pattern": "needle", "path": file, "output_mode": "content"}));
    assert_eq!(grep_files(&call, &cx), std::slice::from_ref(&file));
    assert_eq!(decide_grep(&call, &cx).0.rule, "deny-name");
    assert_eq!(decide_grep(&call, &both).0.rule, "allow");
    // a Glob and a path outside every root name nothing to ask; a list and a count are asked as a search of lines is
    let listing = grep_call(json!({"pattern": "needle", "path": file, "output_mode": "count"}));
    assert_eq!(grep_files(&listing, &cx), std::slice::from_ref(&file));
    assert!(command_files("grep -rn needle /etc", ORG, &cx).is_empty());
}

/// B1. `deny-headings` refuses the listing of a document's headings (`grep '^#' f.md`), and no more: a search for one
/// heading by its words is an exact string, which stays grep's over docs.
#[test]
fn a_grep_for_one_heading_is_allowed_and_a_listing_of_headings_is_refused() {
    let cx = org(&["runners-a3b"]);
    for listing in [
        "grep -n '^#' docs/plans/x.md",
        "grep -n '^## ' docs/plans/x.md",
        "grep -nE '^#{1,3} ' docs/plans/x.md",
        "grep -n '^#\\+ ' docs/plans/x.md",
    ] {
        assert_eq!(rule(listing, &cx), "deny-headings", "{listing}");
    }
    for exact in [
        "grep -n '^## Lane 2' docs/plans/x.md",
        "grep -n '^### Task 4' docs/plans/x.md",
        "grep -n '# Lane' docs/plans/x.md",
    ] {
        assert_eq!(rule(exact, &cx), "allow-literal", "{exact}");
    }
}

/// B1. The search skill says what the hook does: an exact string over code is `code op=search` (the hook refuses the shell
/// grep and the native Grep for it, also to count or to list files), grep stays for docs, kb, plans and files Hrafn does
/// not hold.
#[test]
fn the_search_skill_and_the_hook_say_the_same() {
    use holl::agents_kit::texts::TEXTS;
    let kit = TEXTS
        .iter()
        .find(|t| t.name == "drgnx-search-and-read")
        .unwrap()
        .source;
    let row = kit
        .lines()
        .find(|l| l.starts_with("| an exact string"))
        .unwrap_or_else(|| panic!("no row for an exact string: {kit}"));
    assert!(row.contains("code op=search"), "{row}");
    assert!(!kit.contains("shell grep is fine: `-F`"), "{kit}");
    for word in [
        "Grep",
        "Glob",
        "git-ignored",
        "does not hold",
        "answer: \"files\"",
        "-L",
    ] {
        assert!(kit.contains(word), "{word}: {kit}");
    }
    // and the hook does what the skill says
    let cx = org(&["runners-a3b"]);
    assert_eq!(
        rule(
            &format!("cd {W} && grep -rn -F 'an exact string' crates"),
            &cx
        ),
        "deny-name"
    );
    assert_eq!(
        rule("grep -rn -F 'an exact string' kb", &cx),
        "allow-literal"
    );
    assert_eq!(
        rule(&format!("cd {W} && grep -rc needle crates"), &cx),
        "deny-name"
    );
}

/// B1. The reply to an Edit or Write of a memory or research file says what the hub did, by the kind of record: a
/// research file is not a memory, and the write is done.
#[test]
fn the_routed_write_names_its_kind_and_says_it_is_done() {
    let memory = events::routed_output("saved as memory a", "memory");
    assert!(
        memory.contains("memories are records; use `memory op=write` next time"),
        "{memory}"
    );
    let research = events::routed_output("saved as research docs/research/x/a.md", "research");
    assert!(!research.contains("memories are records"), "{research}");
    assert!(
        research.contains("saved as research docs/research/x/a.md")
            && research.contains("memory op=research_write")
            && research.contains("is written"),
        "{research}"
    );
}

/// The settings the hooks read ship their defaults (`settings/defaults.toml`): search enforced, builds allowed, no
/// check command, only `ssh` forwards, the generators of this repository's own files, no stop questions.
#[test]
fn the_hooks_settings_ship_their_defaults() {
    let v = &hattr::defaults().values;
    assert_eq!(v.agents_hook_search, "enforce");
    assert_eq!(v.agents_local_builds, "allow");
    assert_eq!(v.agents_check_command, "");
    assert_eq!(v.agents_remote_commands, ["ssh"]);
    assert!(
        v.agents_hook_generators.iter().any(|g| g == "xtask gen"),
        "{:?}",
        v.agents_hook_generators
    );
    assert!(v.agents_hook_stop_decisions.is_empty());
}

/// One hook call through the built binary: INPUT on its stdin, its exit code and what it printed.
pub(crate) fn hook_call(
    b: &saman::Blocking,
    root: &support::Root,
    proj: &Path,
    event: &str,
    input: &Value,
) -> (i32, String) {
    let input_file = root.dir.path().join("t/hook-input.json");
    eitri::fs::write(b, &input_file, input.to_string()).unwrap();
    let child = holl::proc::Command::new(support::BIN)
        .args(["agents", "hook", event, "--project"])
        .arg(proj)
        .env_clear()
        .envs(root.vars())
        // these tests judge the rules; the hook's own deadline would fail them on a loaded machine
        .env("DRGNX_HOOK_ANSWER_MS", "20000")
        .spawn(
            b,
            holl::proc::Io::file(eitri::fs::open(b, &input_file).unwrap()),
            holl::proc::Io::Pipe,
            holl::proc::Io::Null,
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

/// A hub whose user settings file holds SETTINGS (TOML), and the project folder the hooks run in.
pub(crate) fn hub_with(
    b: &saman::Blocking,
    settings: &str,
) -> (support::Root, PathBuf, support::Hub) {
    let root = support::Root::new(b);
    let proj = root.dir.path().join("h/proj");
    eitri::fs::create_dir_all(b, &proj).unwrap();
    let conf = root.dir.path().join("h/c");
    eitri::fs::create_dir_all(b, &conf).unwrap();
    eitri::fs::write(b, conf.join("settings.toml"), settings).unwrap();
    let mut hub = support::Hub::start(b, &root, 1);
    hub.wait_ready(b, &root.socket(b));
    (root, proj, hub)
}

/// `agents.local-builds = "deny"` through a real hub: a local build is refused, and with no check command set the
/// refusal says so in general terms.
#[test]
fn the_local_builds_setting_reaches_the_build_rule() {
    saman::entry(|b| {
    let (root, proj, hub) = hub_with(b, "agents.local-builds = \"deny\"\n");
    let build = json!({"tool_name": "Bash", "tool_input": {"command": "cargo build"}, "cwd": proj, "session_id": "s-lb"});
    let (code, out) = hook_call(b, &root, &proj, "pre-bash", &build);
    assert_eq!(code, 0);
    assert!(
        out.contains("Blocked: cargo on this machine")
            && out.contains("the project's check command"),
        "{out}"
    );
    hub.end(b);
}).unwrap();
}

/// `agents.check-command` through a real hub: the build refusal names the project's own command.
#[test]
fn the_check_command_setting_reaches_the_refusal() {
    saman::entry(|b| {
    let (root, proj, hub) = hub_with(b,
        "agents.local-builds = \"deny\"\nagents.check-command = \"tooling/check.sh WT tag=T STAGES\"\n",
    );
    let build = json!({"tool_name": "Bash", "tool_input": {"command": "cargo build"}, "cwd": proj, "session_id": "s-cc"});
    let (_, out) = hook_call(b, &root, &proj, "pre-bash", &build);
    assert!(out.contains("tooling/check.sh WT tag=T STAGES"), "{out}");
    hub.end(b);
}).unwrap();
}

/// `agents.hook-stop-decisions` through a real hub: the main session is asked once after the user's words, and a
/// session the setting does not name is not (the default is no question).
#[test]
fn the_stop_decisions_setting_reaches_the_stop() {
    saman::entry(|b| {
    let (root, proj, hub) = hub_with(b, "agents.hook-stop-decisions = [\"main\"]\n");
    let transcript = root.dir.path().join("t/transcript.jsonl");
    eitri::fs::write(b,
        &transcript,
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"one worktree per plan\"}}\n",
    )
    .unwrap();
    let asked =
        json!({"session_id": "s-ev", "transcript_path": transcript, "stop_hook_active": false});
    let (code, out) = hook_call(b, &root, &proj, "stop", &asked);
    assert_eq!(code, 0);
    assert!(
        out.contains("\"decision\":\"block\"") && out.contains("work op=decide"),
        "{out}"
    );
    assert_eq!(
        hook_call(b, &root, &proj, "stop", &asked),
        (0, String::new()),
        "the same words ask once"
    );
    let logged = eitri::fs::read_to_string(b, log::path(&root.dir.path().join("s/drgnx"))).unwrap();
    assert!(logged.contains("stop-asked"), "{logged}");
    hub.end(b);
}).unwrap();
}

/// `agents.hook-search` through a real hub: enforced by default, and `relaxed` lets the same grep through with the log
/// naming `relaxed-deny-regex`.
#[test]
fn the_hook_search_setting_changes_the_search_verdict() {
    saman::entry(|b| {
    // a regex grep inside a served repository, under a hub with SETTINGS: what the hook prints, and its log
    let def_grep = |settings: &str| -> (String, String) {
        let (root, proj, hub) = hub_with(b, settings);
        let repo = proj.join("app");
        eitri::fs::create_dir_all(b, &repo).unwrap();
        eitri::fs::write(b, repo.join("x.rs"), "fn alpha() {}\n").unwrap();
        for args in [
            &["init", "-q"][..],
            &["add", "-A"],
            &["commit", "-q", "-m", "one"],
        ] {
            let st = holl::proc::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args)
                .status(b)
                .unwrap();
            assert!(st.success(), "git {args:?}");
        }
        let mut c = support::Client::open(b, &root.socket(b));
        c.hello(b, &root.socket(b));
        c.send(json!({"id": 1, "method": "search/index", "params": {"root": repo}}));
        let (a, _) = c.answer(1);
        assert!(a.get("error").is_none(), "{a}\nthe hub's stderr:\n{}", hub.stderr_text(b));
        let input = json!({"tool_name": "Bash", "cwd": proj, "session_id": "s-hs",
                           "tool_input": {"command": format!("grep -n 'al.*ha' {}/x.rs", repo.display())}});
        let (code, out) = if settings.is_empty() {
            // the hook allows until the index's first pass ended
            skuld::wait_until("the hook refuses the search", 60, || {
                Some(hook_call(b, &root, &proj, "pre-bash", &input)).filter(|(_, out)| !out.is_empty())
            })
        } else {
            hook_call(b, &root, &proj, "pre-bash", &input)
        };
        assert_eq!(code, 0);
        let logged =
            eitri::fs::read_to_string(b, log::path(&root.dir.path().join("s/drgnx"))).unwrap();
        hub.end(b);
        (out, logged)
    };
    let (out, _) = def_grep("");
    assert!(
        out.contains("\"permissionDecision\":\"deny\""),
        "enforced by default: {out}"
    );
    let (out, logged) = def_grep("agents.hook-search = \"relaxed\"\n");
    assert_eq!(out, "", "relaxed lets it through");
    assert!(logged.contains("relaxed-deny-regex"), "{logged}");
}).unwrap();
}

/// The other events through the built binary and a real hub (the real-path row): the wait rule on `pre-bash` and
/// `pre-monitor`, an edit report and a session end that call the hub's methods, and the log with each call's event and
/// every rule that fired.
#[test]
fn the_other_events_run_through_the_binary_and_a_real_hub() {
    saman::entry(|b| {
    let (root, proj, hub) = hub_with(b, "");
    let looping = "until [ -f x ]; do sleep 5; done";
    let bash = json!({"tool_name": "Bash", "tool_input": {"command": looping}, "cwd": proj, "session_id": "s-ev"});
    let (code, out) = hook_call(b, &root, &proj, "pre-bash", &bash);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    assert!(
        v["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .starts_with("Blocked: a loop that sleeps"),
        "{out}"
    );
    let monitor = json!({"tool_name": "Monitor", "tool_input": {"command": "until grep -q done x.log; do sleep 5; done"}, "cwd": proj, "session_id": "s-ev"});
    let (code, out) = hook_call(b, &root, &proj, "pre-monitor", &monitor);
    assert_eq!(code, 0);
    assert!(out.contains("\"permissionDecision\":\"deny\""), "{out}");
    let fine = json!({"tool_name": "Bash", "tool_input": {"command": "ls"}, "cwd": proj, "session_id": "s-ev"});
    assert_eq!(
        hook_call(b, &root, &proj, "pre-bash", &fine),
        (0, String::new())
    );
    let file = proj.join("x.rs");
    let edit = json!({"tool_name": "Edit", "tool_input": {"file_path": file}, "cwd": proj, "session_id": "s-ev"});
    assert_eq!(
        hook_call(b, &root, &proj, "pre-edit", &edit),
        (0, String::new())
    );
    assert_eq!(
        hook_call(b, &root, &proj, "post-edit", &edit),
        (0, String::new())
    );
    let end = json!({"session_id": "s-ev"});
    assert_eq!(
        hook_call(b, &root, &proj, "session-end", &end),
        (0, String::new())
    );
    let state = root.dir.path().join("s/drgnx");
    let logged = eitri::fs::read_to_string(b, log::path(&state)).unwrap();
    for want in [
        "\"event\":\"pre-bash\"",
        "\"event\":\"pre-monitor\"",
        "\"event\":\"pre-edit\"",
        "\"event\":\"post-edit\"",
        "\"event\":\"session-end\"",
        "deny-wait",
        "report-edit",
        "claims-ended",
    ] {
        assert!(logged.contains(want), "{want} in {logged}");
    }
    assert!(!logged.contains("allow-error"), "{logged}");
    hub.end(b);
}).unwrap();
}

/// A hook whose project is FOLDER, with a worktree beside it, over the ROOTS that the hub serves.
fn project(folder: &str, roots: &[&str]) -> Context {
    let roots: Vec<PathBuf> = roots.iter().map(PathBuf::from).collect();
    let mut all = served(Path::new(folder), &roots);
    all.push(Served {
        root: "/w/beside".into(),
        server: all[0].server.clone(),
        worktree: true,
    });
    Context {
        served: all,
        ..org(&[])
    }
}

/// The project's own folder is code when the hub serves no code inside it: a name grep in the repository that is the
/// project is refused as in any repository. A folder with the code inside keeps the exact-string grep for its own files.
#[test]
fn a_project_that_is_the_code_refuses_a_name_grep() {
    let repo = project("/w/repo", &[]);
    for (dir, cmd, want) in [
        ("/w/repo", "grep -rn push_numbered crates/", "deny-name"),
        ("/w/beside", "grep -n -F 'ctx:' src/lib.rs", "deny-name"),
        ("/w/repo", "grep -rln push_numbered crates/", "deny-name"),
        ("/w/repo", "grep -n -F 'Tests' README.md", "allow-literal"),
    ] {
        assert_eq!(judge(cmd, Path::new(dir), &repo).rule, want, "{cmd}");
    }
    let outer = project("/w/org", &["/w/org/repo"]);
    for (cmd, want) in [
        ("grep -rn push_numbered repo/crates", "deny-name"),
        ("grep -n -F 'runners' settings.toml", "allow-literal"),
    ] {
        assert_eq!(judge(cmd, Path::new("/w/org"), &outer).rule, want, "{cmd}");
    }
    // only documents, and nothing inside: Markdown keeps its grep, and any other file counts as code
    let docs = project("/w/docs", &[]);
    for (cmd, want) in [
        ("grep -rn 'the hub' notes/a.md", "allow-literal"),
        ("grep -n -F 'the hub' list.txt", "deny-name"),
    ] {
        assert_eq!(judge(cmd, Path::new("/w/docs"), &docs).rule, want, "{cmd}");
    }
}

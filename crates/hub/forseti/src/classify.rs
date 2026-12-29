//! Kill classes: telling an eviction, an OOM, a guard's kill and a crash apart, so a kill never reads as red.

use serde::{Deserialize, Serialize};

use crate::model::Verdict;

/// The named infrastructure reasons [`Verdict::Infra`] carries (shown with an `infra: ` prefix).
pub mod infra {
    pub const RUNNER_LOST: &str = "runner lost";
    pub const PREEMPTED: &str = "preempted";
    pub const DISK: &str = "disk";
    pub const KEY_NOT_DELIVERED: &str = "key not delivered";
    pub const SETUP: &str = "setup";
    /// The recorder of a traced job (its helper) ended before the job did: the recording is gone, so the run is not a fair
    /// sample for a recorded key. The runner's fault, never the job's.
    pub const RECORDER: &str = "recorder";
    pub const KILLED: &str = "killed";
    /// Only with a `systemd-oomd` line that names the kill ([`oomd_line_matches`](super::oomd_line_matches)).
    pub const OOMD_KILLED: &str = "oomd/killed";
    /// A SIGKILL that nothing of ours sent and no memory limit counted: another process killed the job. The reason
    /// names who when the runner could find out ([`killed_from_outside`](super::killed_from_outside)).
    pub const KILLED_OUTSIDE: &str = "killed from outside";
    /// The job's spec asked for what its pack may not (a placeholder not set for it): the pack's fault, never the
    /// runner's, so never a strike. The same text is the detail of the runner's error that says so.
    pub const PACK: &str = "pack";
    /// The progress guard stopped the job for the `stall` rule: no new output, no CPU and no disk IO for the stall limit
    /// (`jord::linux::progress`; its `verdict_text` is this text). An artifact build that ends so is run once more.
    pub const STUCK_STALL: &str = "stuck (stall)";
    /// The job was frozen (by the user or by its runner's controller) when the hub's deadline of the freeze passed: the
    /// machine's, never the job's, and no strike for the runner.
    pub const EXTERNAL_LOAD: &str = "external-load";
    /// A fetch's step failed on the network (no name, no route, a time-out, a reset, a TLS fault), as a line of its
    /// output that its preset's `net-errors` names says ([`fetch_network`](super::fetch_network)): the network's fault,
    /// never the fetch's content, so no final red. The reason is `network: LINE`.
    pub const NETWORK: &str = "network";
    /// The job starts from its build's result and may not compile, and its tool compiled: its runner stopped it. The job
    /// runs one time more, as a build with a build's reservation. No strike for the runner.
    pub const NOT_FRESH: &str = "not fresh";
}

/// A stage's listing of its units failed or named none: the detail of the runner's error that says so, and the first words of
/// the red that the attempt ends with. The stage's fault (its command said no), never the runner's.
pub const LISTING: &str = "listing failed";

/// VERDICT of a fetch whose step left TAIL, judged by its preset's network lines PATTERNS (`[fetch] net-errors`, plain
/// substrings): a `Red` whose tail has a line that holds a pattern is [`infra::NETWORK`] with that line; any other
/// verdict, and a red that names no network fault, stays as it is. The patterns are the preset's, so this code holds
/// no tool's words.
pub fn fetch_network(verdict: Verdict, tail: &[String], patterns: &[String]) -> Verdict {
    if verdict != Verdict::Red {
        return verdict;
    }
    let net = tail.iter().rev().find(|l| {
        patterns
            .iter()
            .any(|p| !p.is_empty() && l.contains(p.as_str()))
    });
    match net {
        Some(line) => Verdict::Infra(format!("{}: {}", infra::NETWORK, line.trim())),
        None => verdict,
    }
}

/// How a line of the runner's own begins, which it writes at the end of a job's log (a report that the job did not write).
pub const RUNNER_NOTE: &str = "sleipnir job-exec: ";

/// The last line of TAIL (what a job that failed left; blank lines and the runner's own do not count) when it holds one of
/// PATTERNS, plain substrings of a preset (`[results] compile-errors`: the tree does not compile). Only the last line: a
/// test may print the same words, and its run goes on after them. The patterns are the preset's, so this code holds no
/// tool's words.
pub fn last_line_says(tail: &[String], patterns: &[String]) -> Option<String> {
    let last = (tail.iter().rev().map(|l| l.trim()))
        .find(|l| !l.is_empty() && !l.starts_with(RUNNER_NOTE))?;
    patterns
        .iter()
        .any(|p| !p.is_empty() && last.contains(p.as_str()))
        .then(|| last.to_string())
}

/// What is known about how a job's process ended.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitEvidence {
    /// The scheduler evicted it (recorded before the stop).
    pub evicted: bool,
    /// The reason written before a kill by us (the disk guard, the ladder, a setup refusal, a key not delivered),
    /// with or without its `infra: ` prefix.
    pub kill_reason: Option<String>,
    /// The kernel ended the job at its own limit: the job slice's `memory.events` `oom` grew (or its `oom_kill` grew with
    /// no crowd's stop behind it).
    pub oom_kill_grew: bool,
    /// The job slice's `oom_kill` grew, its own `oom` did not, and the work slice's `oom` did: a crowd's stop.
    pub contention_oom: bool,
    /// A `systemd-oomd` journal line naming the job's cgroup, when the journal is readable.
    pub oomd_line: Option<String>,
    /// The job's cgroup (or one under it) carries the xattrs `systemd-oomd` sets on a cgroup it kills (`user.oomd_kill`,
    /// `user.oomd_ooms`), read once after a SIGKILL.
    pub oomd_marked: bool,
    /// Who sent a SIGKILL that was not ours, as far as the runner found out (for a container job, the `kill` event
    /// that `podman events` has for its container); none when it found nothing.
    pub killer: Option<String>,
    pub signal: Option<i32>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    /// The row parser's judgement of the log, when the job has one.
    pub parsed: Option<Verdict>,
}

const SIGABRT: i32 = 6;
const SIGKILL: i32 = 9;
const SIGSEGV: i32 = 11;

/// Whether an oomd line says it killed or marked the cgroup: systemd 259 logs "Killed …", 262 "Marked … for killing"
/// (and may leave the job frozen until its timeout).
pub fn oomd_line_matches(line: &str) -> bool {
    line.contains("Killed ") || (line.contains("Marked ") && line.contains(" for killing"))
}

/// The reason of a SIGKILL that came from another process: `killed from outside: WHO`, or, when the runner could not
/// find who sent it, `killed from outside (sender unknown)`. Never `oomd`: that word needs an oomd line.
pub fn killed_from_outside(who: Option<&str>) -> String {
    match who.map(str::trim).filter(|w| !w.is_empty()) {
        Some(w) => format!("{}: {w}", infra::KILLED_OUTSIDE),
        None => format!("{} (sender unknown)", infra::KILLED_OUTSIDE),
    }
}

/// The verdict, first match wins:
///
/// 1. we shed it → `Shed`;
/// 2. a reason was written before our kill → `Infra(reason)`;
/// 3. `oom_kill` grew → `Oom` (re-run once at × 1.5), or `ContentionOom` when the kernel ended it in a crowd's stop at the
///    work slice and not at its own limit ([`ExitEvidence::contention_oom`]);
/// 4. oomd's xattrs on the job's cgroup, or an oomd line that killed or marked it → `Infra("oomd/killed")`; else a SIGKILL (exit 137) that nothing of ours
///    sent and no `oom_kill` counted → `Infra("killed from outside: WHO")`, or `(sender unknown)` ([`killed_from_outside`]);
/// 5. SIGSEGV or SIGABRT (exit 139 or 134) → `Crash`;
/// 6. the timeout → `Timeout`;
/// 7. the parser's verdict, else the exit code (0 `Pass`, other or none `Red`); a parser's pass without exit 0 is
///    `Red`.
pub fn classify(ev: &ExitEvidence) -> Verdict {
    if ev.evicted {
        return Verdict::Shed;
    }
    if let Some(reason) = &ev.kill_reason {
        let reason = reason.trim();
        let reason = reason.strip_prefix("infra:").unwrap_or(reason).trim();
        return Verdict::Infra(reason.to_string());
    }
    if ev.oom_kill_grew {
        return Verdict::Oom;
    }
    if ev.contention_oom {
        return Verdict::ContentionOom;
    }
    if ev.oomd_marked || ev.oomd_line.as_deref().is_some_and(oomd_line_matches) {
        return Verdict::Infra(infra::OOMD_KILLED.into());
    }
    let sigkill = ev.signal == Some(SIGKILL) || ev.exit_code == Some(128 + SIGKILL);
    if sigkill {
        return Verdict::Infra(killed_from_outside(ev.killer.as_deref()));
    }
    let crash = matches!(ev.signal, Some(SIGSEGV | SIGABRT))
        || matches!(ev.exit_code, Some(c) if c == 128 + SIGSEGV || c == 128 + SIGABRT);
    if crash {
        return Verdict::Crash;
    }
    if ev.timed_out {
        return Verdict::Timeout;
    }
    // No exit code (another signal, nothing recorded) is no pass.
    let failed = ev.exit_code != Some(0);
    match &ev.parsed {
        Some(Verdict::Pass) | None if failed => Verdict::Red,
        Some(v) => v.clone(),
        None => Verdict::Pass,
    }
}

/// The infra reason of an attempt that could not start because of E: [`infra::PACK`] when E says the pack asked for
/// what it may not (its detail), else [`infra::SETUP`].
pub fn cant_start(e: &villa::Error) -> &'static str {
    if e.detail() == Some(infra::PACK) {
        infra::PACK
    } else {
        infra::SETUP
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] pure: an attempt the pack stopped (a placeholder not set for it) ends `infra: pack`, which no strike counts;
    /// any other reason it could not start is the runner's setup
    #[test]
    fn a_pack_refusal_ends_infra_pack_not_setup() {
        let pack = villa::Error::invalid("the placeholder {build} is not set here")
            .with_detail(infra::PACK);
        assert_eq!(cant_start(&pack), infra::PACK);
        assert_eq!(cant_start(&villa::Error::io("no room")), infra::SETUP);
        assert_eq!(
            cant_start(&villa::Error::invalid("a bad image record")),
            infra::SETUP
        );
    }

    /// [D] pure (the manager, 2026-12-22: a Red fetch is final, so a network fault must not read as Red): a fetch's red
    /// whose tail holds a line of its preset's network patterns is `infra: network: LINE`; a red that names no network
    /// fault stays red, and a pass stays a pass
    #[test]
    fn a_fetch_red_on_a_network_line_is_infra_network() {
        let pats = vec![
            "Could not resolve host".to_string(),
            "Connection timed out".to_string(),
        ];
        let tail = |l: &str| vec!["Cloning".to_string(), l.to_string()];
        let dns =
            "fatal: unable to access 'https://github.com/x/': Could not resolve host: github.com";
        assert_eq!(
            fetch_network(Verdict::Red, &tail(dns), &pats),
            Verdict::Infra(format!("{}: {dns}", infra::NETWORK))
        );
        assert_eq!(
            fetch_network(Verdict::Red, &tail("fatal: not a git repository"), &pats),
            Verdict::Red
        );
        assert_eq!(
            fetch_network(Verdict::Pass, &tail(dns), &pats),
            Verdict::Pass
        );
        assert_eq!(fetch_network(Verdict::Red, &tail(dns), &[]), Verdict::Red);
    }

    /// [D] pure: only the last line of a failed job's output says that the tree does not compile: the same words from a test,
    /// before the end, and a preset with no such line say nothing
    #[test]
    fn the_last_line_of_a_failed_job_says_why() {
        let pats = vec![String::new(), "does not compile".to_string()];
        let tail = |l: &[&str]| l.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let note = format!("{RUNNER_NOTE}the stage's report was not written");
        let red = tail(&[
            "error[E0432]: x",
            " this tree does not compile: E0432 ",
            &note,
            "",
        ]);
        let said = "this tree does not compile: E0432";
        assert_eq!(last_line_says(&red, &pats).as_deref(), Some(said));
        let printed = tail(&["this tree does not compile", "1 test failed"]);
        assert_eq!(last_line_says(&printed, &pats), None);
        assert_eq!(last_line_says(&red, &[]), None);
    }

    fn ev() -> ExitEvidence {
        ExitEvidence::default()
    }

    #[test]
    fn classify_table() {
        // [D] pure
        let infra = |r: &str| Verdict::Infra(r.into());
        let rows: Vec<(ExitEvidence, Verdict)> = vec![
            // an eviction with a SIGKILL is Evicted, never Crash or infra
            (
                ExitEvidence {
                    evicted: true,
                    signal: Some(SIGKILL),
                    kill_reason: Some("infra: disk".into()),
                    ..ev()
                },
                Verdict::Shed,
            ),
            // a written infra: disk beats an exit 1
            (
                ExitEvidence {
                    kill_reason: Some("infra: disk".into()),
                    exit_code: Some(1),
                    ..ev()
                },
                infra(infra::DISK),
            ),
            // a guard kill is never Red, and its reason beats the oom evidence
            (
                ExitEvidence {
                    kill_reason: Some("killed".into()),
                    signal: Some(SIGKILL),
                    oom_kill_grew: true,
                    ..ev()
                },
                infra(infra::KILLED),
            ),
            (
                ExitEvidence {
                    oom_kill_grew: true,
                    exit_code: Some(137),
                    ..ev()
                },
                Verdict::Oom,
            ),
            (
                ExitEvidence {
                    oomd_line: Some(
                        "Killed /user.slice/x.slice/job.service due to memory pressure".into(),
                    ),
                    signal: Some(SIGKILL),
                    ..ev()
                },
                infra(infra::OOMD_KILLED),
            ),
            // marked, not killed: frozen until the timeout, still oomd's
            (
                ExitEvidence {
                    oomd_line: Some(
                        "Marked /user.slice/x.slice/job.service for killing due to memory pressure"
                            .into(),
                    ),
                    timed_out: true,
                    ..ev()
                },
                infra(infra::OOMD_KILLED),
            ),
            // [D] (proof run 10j: the slot guard's `podman kill` read as `oomd/killed`) a SIGKILL with no oomd line is
            // never oomd's: it came from outside, and the reason names who when the runner found out
            (
                ExitEvidence {
                    signal: Some(SIGKILL),
                    ..ev()
                },
                infra("killed from outside (sender unknown)"),
            ),
            (
                ExitEvidence {
                    exit_code: Some(137),
                    ..ev()
                },
                infra("killed from outside (sender unknown)"),
            ),
            (
                ExitEvidence {
                    exit_code: Some(137),
                    killer: Some("podman kill of bld-run-4f2a".into()),
                    ..ev()
                },
                infra("killed from outside: podman kill of bld-run-4f2a"),
            ),
            // an oomd line that is no kill does not make the SIGKILL oomd's
            (
                ExitEvidence {
                    signal: Some(SIGKILL),
                    oomd_line: Some("Swap used (90%) is over the limit".into()),
                    ..ev()
                },
                infra("killed from outside (sender unknown)"),
            ),
            // [D] oomd's own mark on the cgroup (its xattrs) is oomd's, with no line to read
            (
                ExitEvidence {
                    signal: Some(SIGKILL),
                    oomd_marked: true,
                    ..ev()
                },
                infra(infra::OOMD_KILLED),
            ),
            (
                ExitEvidence {
                    exit_code: Some(137),
                    oomd_marked: true,
                    killer: Some("podman kill of bld-run-4f2a".into()),
                    ..ev()
                },
                infra(infra::OOMD_KILLED),
            ),
            // an oomd line that names the kill wins over a sender found
            (
                ExitEvidence {
                    signal: Some(SIGKILL),
                    killer: Some("podman kill of bld-run-4f2a".into()),
                    oomd_line: Some("Killed /user.slice/job.service due to memory pressure".into()),
                    ..ev()
                },
                infra(infra::OOMD_KILLED),
            ),
            (
                ExitEvidence {
                    signal: Some(SIGSEGV),
                    ..ev()
                },
                Verdict::Crash,
            ),
            (
                ExitEvidence {
                    signal: Some(SIGABRT),
                    ..ev()
                },
                Verdict::Crash,
            ),
            (
                ExitEvidence {
                    exit_code: Some(139),
                    ..ev()
                },
                Verdict::Crash,
            ),
            (
                ExitEvidence {
                    exit_code: Some(134),
                    ..ev()
                },
                Verdict::Crash,
            ),
            (
                ExitEvidence {
                    timed_out: true,
                    exit_code: Some(143),
                    ..ev()
                },
                Verdict::Timeout,
            ),
            (
                ExitEvidence {
                    exit_code: Some(0),
                    parsed: Some(Verdict::Suspect("too few rows".into())),
                    ..ev()
                },
                Verdict::Suspect("too few rows".into()),
            ),
            (
                ExitEvidence {
                    exit_code: Some(1),
                    parsed: Some(Verdict::Pass),
                    ..ev()
                },
                Verdict::Red,
            ),
            (
                ExitEvidence {
                    exit_code: Some(0),
                    ..ev()
                },
                Verdict::Pass,
            ),
            (
                ExitEvidence {
                    exit_code: Some(2),
                    ..ev()
                },
                Verdict::Red,
            ),
        ];
        for (i, (e, want)) in rows.iter().enumerate() {
            assert_eq!(&classify(e), want, "row {i}: {e:?}");
        }
        assert_eq!(infra(infra::DISK).to_string(), "infra: disk");
    }

    #[test]
    fn a_kill_from_outside_names_its_sender_or_says_it_is_unknown() {
        // [D] pure
        assert_eq!(
            killed_from_outside(Some("podman kill of x")),
            "killed from outside: podman kill of x"
        );
        assert_eq!(
            killed_from_outside(None),
            "killed from outside (sender unknown)"
        );
        assert_eq!(
            killed_from_outside(Some("  ")),
            "killed from outside (sender unknown)"
        );
    }

    #[test]
    fn an_unrelated_oomd_line_is_not_a_kill() {
        // [D] pure
        assert!(oomd_line_matches("Killed /a.slice due to memory used"));
        assert!(oomd_line_matches(
            "Marked /a.slice for killing due to memory pressure"
        ));
        assert!(!oomd_line_matches("Marked /a.slice as idle"));
        assert!(!oomd_line_matches("Swap used (90%) is over the limit"));
    }
}

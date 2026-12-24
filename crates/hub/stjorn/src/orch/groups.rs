//! The affected groups before a batch merges (`docs/develop/orchestration.md`, "Affected groups"): git's and the
//! queue's side of `vordr::groups`.
//!
//! The batch's combined commit is the line's HEAD with each member's tip merged in order (`git merge-tree` and
//! `git commit-tree`: no worktree, no ref).  The pack's groups command runs in a detached worktree of the line's HEAD
//! (the base's own tool and `test/affected.toml`) over HEAD..combined, as a gate run in its time box; each group it
//! names runs at the combined commit as a gate run, its end recorded as evidence of the batch (`batch:JOB@TREE`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use runstav::methods::exec::ExecStatus;
use vordr::batch::Ready;
use vordr::groups::{Outcome, command, judge, parse};
use vordr::pack::{Check, Pack};
use vordr::rows::Class;

use crate::host::Host;
use crate::orch::gates::{gate_sid, git, run_of, start};

/// The groups each combined tree needs, by tree key (the command runs once per tree).
#[derive(Default)]
pub struct Listed {
    by_tree: Mutex<HashMap<String, Vec<Check>>>,
    /// The listing job running for a tree.
    running: Mutex<HashMap<String, String>>,
    /// A tree's listings that ended without groups: class and what the run said, oldest first.
    ends: Mutex<HashMap<String, Vec<(Class, String)>>>,
}

#[cfg(any(test, feature = "test-support"))]
impl Listed {
    /// The groups TREE needs, as a listing of it would have found them (a test's gate runs no listing).
    pub fn seed(&self, tree: &str, groups: Vec<Check>) {
        saman::lock(&self.by_tree).insert(tree.to_owned(), groups);
    }
}

/// What the groups say about a batch.
#[derive(Debug, PartialEq, Eq)]
pub enum Gate {
    Pass,
    Wait(String),
    /// Held, with the tree key a waiver would name.
    Hold(String, String),
    /// These tasks go back to their agents, with these words.
    Back(Vec<(String, String)>),
}

/// The combined commit of BATCH on DIR's HEAD and its tree: (head, commit, tree).  Blocking.
pub fn combined(
    b: &saman::Blocking,
    dir: &Path,
    batch: &[Ready],
) -> villa::Result<(String, String, String)> {
    let head = git(b, dir, &["rev-parse", "HEAD"])?.trim().to_owned();
    let mut prev = head.clone();
    for m in batch {
        let tree = git(b, dir, &["merge-tree", "--write-tree", &prev, &m.tip])
            .map_err(|e| villa::Error::invalid(format!("the batch's members don't merge: {e}")))?;
        let tree = tree.lines().next().unwrap_or("").trim().to_owned();
        prev = git(
            b,
            dir,
            &[
                "-c",
                "user.name=drgnx",
                "-c",
                "user.email=drgnx@localhost",
                "commit-tree",
                &tree,
                "-p",
                &prev,
                "-p",
                &m.tip,
                "-m",
                &format!("batch: {}", m.task),
            ],
        )?
        .trim()
        .to_owned();
    }
    let tree = git(b, dir, &["rev-parse", &format!("{prev}^{{tree}}")])?
        .trim()
        .to_owned();
    Ok((head, prev, tree))
}

/// The groups command's time box: the line's tool reads a diff and prints JSON.
const LISTING_TIMEBOX_S: u64 = 300;

/// The file in the listing's tree the groups command's output goes to (its log keeps its errors).
const LISTING_OUT: &str = ".drgnx-groups.json";

/// The runs in EVIDENCE made with this machine's env stamp STAMP, here on PLATFORM (`vordr::gates::current`).
fn here(
    stamp: &str,
    platform: &str,
    evidence: &[vordr::evidence::Evidence],
) -> Vec<vordr::evidence::Evidence> {
    vordr::gates::current(evidence, stamp, platform)
}

/// The listing's tree for COMMIT beside the line's tree DIR.
fn listing_tree(dir: &Path, commit: &str) -> PathBuf {
    dir.with_file_name(format!(
        "{}.groups-{}",
        dir.file_name().and_then(|n| n.to_str()).unwrap_or("line"),
        &commit[..commit.len().min(12)]
    ))
}

/// The exec parameters of the groups command TEMPLATE over RANGE in the detached tree WT: the line's own program,
/// its output to [`LISTING_OUT`], in its time box, on this machine (the hub reads the file).
fn listing_params(wt: &Path, template: &[String], range: &str) -> serde_json::Value {
    let argv = command(template, range);
    let mut sh = vec![
        "sh".to_owned(),
        "-c".to_owned(),
        format!("\"$0\" \"$@\" > {LISTING_OUT}"),
    ];
    if let Some((prog, args)) = argv.split_first() {
        sh.push(wt.join(prog).to_string_lossy().into_owned());
        sh.extend(args.iter().cloned());
    }
    serde_json::json!({"argv": sh, "cwd": wt.to_string_lossy(), "timebox_s": LISTING_TIMEBOX_S, "local_only": true})
}

/// How a listing run ended (STATUS, EXIT, the output file's TEXT): its groups, or the class of a run without them.
fn listing_end(
    status: ExecStatus,
    exit: Option<i32>,
    text: Option<&str>,
) -> Result<Vec<Check>, Class> {
    match status {
        ExecStatus::TimedOut => Err(Class::Timeout),
        ExecStatus::Stopped => Err(Class::Stopped),
        ExecStatus::Lost | ExecStatus::Infra => Err(Class::Infra),
        ExecStatus::Done if exit == Some(0) => text.and_then(|t| parse(t).ok()).ok_or(Class::Error),
        _ => Err(Class::Error),
    }
}

/// Whether the listings that ended without groups (ENDS: class and what the run said, oldest first) hold the batch:
/// an error at once (the same command fails the same way), a timeout or the machine's end the second time, a run
/// that somebody stopped never.
fn listing_hold(ends: &[(Class, String)]) -> Option<String> {
    let (class, said) = ends.last()?;
    if *class == Class::Stopped {
        return None;
    }
    if *class == Class::Error {
        return Some(format!("the groups command failed (error): {said}"));
    }
    (ends.len() >= 2).then(|| {
        format!(
            "the groups command ended twice without its groups ({}): {said}",
            vordr::redfirst::class_word(Some(*class))
        )
    })
}

/// The groups the line's own tool names for HEAD..COMMIT (TREE the combined tree key): the pack's command runs as a
/// gate run in a detached worktree of HEAD beside DIR, in an agent's sandbox and its time box.  Ok(Err(gate)) while
/// it runs, or when its ends hold the batch.
async fn listing(
    front: &dyn Host,
    dir: &Path,
    template: &[String],
    head: &str,
    commit: &str,
    tree: &str,
) -> villa::Result<Result<Vec<Check>, Gate>> {
    let wt = listing_tree(dir, commit);
    let running = saman::lock(&front.groups().running).get(tree).cloned();
    if let Some(id) = running {
        let done = match front.jobs().done(&id).await {
            Ok(Some(done)) => done,
            Ok(None) => {
                return Ok(Err(Gate::Wait(
                    "the batch's groups are being listed".into(),
                )));
            }
            Err(e) => return Ok(Err(Gate::Wait(e.message().to_string()))),
        };
        saman::lock(&front.groups().running).remove(tree);
        let text = eitri::fs::read_to_string_async(wt.join(LISTING_OUT))
            .await
            .ok();
        let end = listing_end(done.status, done.exit, text.as_deref());
        let (d, w) = (dir.to_owned(), wt.clone());
        annall::done(
            crate::clock::blocking(move |b| remove_tree(b, &d, &w)).await,
            "crate::clock::blocking",
        );
        match end {
            Ok(g) => {
                saman::lock(&front.groups().ends).remove(tree);
                return Ok(Ok(g));
            }
            Err(class) => {
                let said = front.jobs().log_head(&id).await;
                let hold = {
                    let mut ends = saman::lock(&front.groups().ends);
                    let e = ends.entry(tree.to_owned()).or_default();
                    e.push((class, said));
                    listing_hold(e)
                };
                if let Some(why) = hold {
                    return Ok(Err(Gate::Hold(why, tree.to_owned())));
                }
            }
        }
    }
    let (d, w, h) = (dir.to_owned(), wt.clone(), head.to_owned());
    crate::clock::blocking(move |b| {
        git(
            b,
            &d,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                &w.to_string_lossy(),
                &h,
            ],
        )
        .map(|_| ())
    })
    .await
    .map_err(|e| villa::Error::invalid(e.to_string()))??;
    let params =
        serde_json::from_value(listing_params(&wt, template, &format!("{head}..{commit}")))
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let gate = crate::host::Sealed {
        label: gate_sid("groups", &wt),
        tree: wt.clone(),
    };
    match front.start_sealed(&gate, params).await {
        Ok(s) => {
            saman::lock(&front.groups().running).insert(tree.to_owned(), s.id);
            Ok(Err(Gate::Wait(
                "the batch's groups are being listed".into(),
            )))
        }
        Err(e) => {
            let d = dir.to_owned();
            annall::done(
                crate::clock::blocking(move |b| remove_tree(b, &d, &wt)).await,
                "crate::clock::blocking",
            );
            Err(villa::Error::unavailable(e.message))
        }
    }
}

/// Remove the listing's detached tree WT of the line's tree DIR.  Blocking.
fn remove_tree(b: &saman::Blocking, dir: &Path, wt: &Path) {
    annall::done(
        git(
            b,
            dir,
            &["worktree", "remove", "--force", &wt.to_string_lossy()],
        ),
        "git",
    );
}

/// The groups gate of JOB's BATCH (in the job's tree DIR, HEAD its line) under PACK: pass when the pack runs no
/// groups, or every group is green at the combined tree (a failing row the base's `test/frozen.toml` lists is
/// tolerated), or the user waived it at that tree; otherwise the missing groups start and it waits, or a red holds.
pub async fn gate(
    front: &dyn Host,
    job: &str,
    dir: &Path,
    pack: &Pack,
    batch: &[Ready],
) -> villa::Result<Gate> {
    if pack.groups.is_empty() || !pack.on("affected-groups") || batch.is_empty() {
        return Ok(Gate::Pass);
    }
    let (d, ready) = (dir.to_owned(), batch.to_vec());
    let (head, commit, tree) = crate::clock::blocking(move |b| combined(b, &d, &ready))
        .await
        .map_err(|e| villa::Error::invalid(e.to_string()))??;
    let cached = saman::lock(&front.groups().by_tree).get(&tree).cloned();
    let groups = match cached {
        Some(g) => g,
        None => {
            let (d, t, h, c) = (
                dir.to_owned(),
                pack.groups.clone(),
                head.clone(),
                commit.clone(),
            );
            let g = match listing(front, &d, &t, &h, &c, &tree).await? {
                Ok(g) => g,
                Err(Gate::Hold(why, tree)) => {
                    // the user may waive a held listing too
                    let members: Vec<String> = batch.iter().map(|m| m.task.clone()).collect();
                    let waivers = front
                        .writer()
                        .db
                        .read(move |c| {
                            let mut w = Vec::new();
                            for t in &members {
                                w.extend(norn::read::evidence::of_task(c, t)?);
                            }
                            Ok(w)
                        })
                        .await
                        .map_err(|e| villa::Error::invalid(e.to_string()))?;
                    if vordr::gates::waived(&waivers, &tree).is_some() {
                        return Ok(Gate::Pass);
                    }
                    return Ok(Gate::Hold(why, tree));
                }
                Err(gate) => return Ok(gate),
            };
            saman::lock(&front.groups().by_tree).insert(tree.clone(), g.clone());
            g
        }
    };
    front.queue().at_groups(job, &tree, groups.clone());
    let key = format!("batch:{job}@{tree}");
    let (k, members) = (
        key.clone(),
        batch.iter().map(|m| m.task.clone()).collect::<Vec<_>>(),
    );
    let (evidence, waivers) = front
        .writer()
        .db
        .read(move |c| {
            let mut w = Vec::new();
            for t in &members {
                w.extend(norn::read::evidence::of_task(c, t)?);
            }
            Ok((norn::read::evidence::of_task(c, &k)?, w))
        })
        .await
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    if let Some(why) = vordr::gates::waived(&waivers, &tree) {
        tracing::info!("batch {key}: waived by the user: {why}");
        return Ok(Gate::Pass);
    }
    // a group counts a run made with this machine's toolchain, here (the stamp runs the tools, off the worker)
    let (stamp, platform) = (front.jobs().env_stamp().await, front.jobs().platform());
    let evidence = here(&stamp, &platform, &evidence);
    // a row that failed, then passed on the same tree holds the batch: flakes are fixed at the cause
    let flakes = vordr::gates::flake_holds(pack, &evidence);
    if !flakes.is_empty() {
        // each held row is a flake in the register
        if let Err(err) = crate::flakes::on_hold(&front.writer().db, &flakes, &key).await {
            tracing::warn!("the flake register: {err}");
        }
        let why = format!("flaky rows in the batch's groups: {}", flakes.join(", "));
        follow(
            front,
            &why,
            serde_json::json!({"job": job, "tree": tree, "rows": flakes}),
        )
        .await;
        return Ok(Gate::Hold(format!("{why} (a followup is open)"), tree));
    }
    let policy = crate::orch::policy::Policy::at(dir, &head, pack).await?;
    let known = |row: &str| {
        policy
            .frozen
            .iter()
            .any(|f| f.tests.iter().any(|t| t == row))
    };
    match judge(&groups, &evidence, &tree, known) {
        Outcome::Green => Ok(Gate::Pass),
        Outcome::Red(reds) => {
            let red: Vec<Check> = groups
                .iter()
                .filter(|g| reds.iter().any(|(n, _)| *n == g.name))
                .cloned()
                .collect();
            let on = Batch {
                front,
                job,
                dir,
                head: &head,
                batch,
            };
            reruns(on, &red, &tree, &known).await
        }
        Outcome::Missing(missing) => {
            for g in &missing {
                if let Some(why) = start(front, &key, dir, &commit, &tree, &run_of(g))
                    .await
                    .map_err(|e| villa::Error::invalid(e.to_string()))?
                {
                    return Ok(Gate::Hold(format!("the group {}: {why}", g.name), tree));
                }
            }
            let names: Vec<&str> = missing.iter().map(|g| g.name.as_str()).collect();
            Ok(Gate::Wait(format!(
                "the batch's groups run: {}",
                names.join(", ")
            )))
        }
    }
}

/// A followup TITLE (with DATA) the gates leave, one open per title (`norn::write::evidence::followup`).
pub async fn follow(front: &dyn Host, title: &str, data: serde_json::Value) {
    let (t, tx) = (
        title.to_owned(),
        urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "orch/followup"),
    );
    let r = front
        .writer()
        .db
        .write(tx, move |tx| {
            norn::write::evidence::followup(tx, &t, data, None)
        })
        .await;
    match r {
        Ok(_) => front.writer().signals.wrote(),
        Err(e) => tracing::warn!("a gate's followup was not recorded: {e}"),
    }
}

/// A gate's batch: JOB's BATCH in the job's tree DIR, HEAD its line, as FRONT sees it.
#[derive(Clone, Copy)]
struct Batch<'a> {
    front: &'a dyn Host,
    job: &'a str,
    dir: &'a Path,
    head: &'a str,
    batch: &'a [Ready],
}

/// The batch's RED groups run again at the line's HEAD and at each member's tip merged alone onto it (in parallel,
/// one round: `vordr::reruns`; a one-member batch's tip alone is its own tree, so a second run there).  Rows red at the line hold it (a followup); tips red alone go back; every tip green
/// alone, the later one goes back (an interaction red).  KNOWN rows (frozen) never count.
async fn reruns(
    on: Batch<'_>,
    red: &[Check],
    tree: &str,
    known: &(dyn Fn(&str) -> bool + Sync),
) -> villa::Result<Gate> {
    let Batch {
        front,
        job,
        dir,
        head,
        batch,
    } = on;
    use vordr::gates::{State, selector_of, state_after};
    use vordr::reruns::{Verdict, verdict};
    // (task, commit, tree): the line's first ("" its task), then each tip alone
    let (d, h, ready) = (dir.to_owned(), head.to_owned(), batch.to_vec());
    let runs: Vec<(String, String, String)> = crate::clock::blocking(move |b| {
        let line = git(b, &d, &["rev-parse", &format!("{h}^{{tree}}")])?
            .trim()
            .to_owned();
        let mut out = vec![(String::new(), h.clone(), line)];
        for m in &ready {
            let (_, c, t) = combined(b, &d, std::slice::from_ref(m))?;
            out.push((m.task.clone(), c, t));
        }
        Ok::<_, villa::Error>(out)
    })
    .await
    .map_err(|e| villa::Error::internal(e.to_string()))??;
    let keys: Vec<String> = runs
        .iter()
        .map(|(_, _, t)| format!("batch:{job}@{t}"))
        .collect();
    let k2 = keys.clone();
    let evidence = front
        .writer()
        .db
        .read(move |c| {
            k2.iter()
                .map(|k| norn::read::evidence::of_task(c, k))
                .collect::<Result<Vec<_>, _>>()
        })
        .await
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let (stamp, platform) = (front.jobs().env_stamp().await, front.jobs().platform());
    let evidence: Vec<_> = evidence
        .iter()
        .map(|e| here(&stamp, &platform, e))
        .collect();
    let mut rows: Vec<Option<Vec<String>>> = Vec::new();
    // a one-member batch's tip alone is the batch's tree: its red groups run there once more first (a pass then is a
    // flake, which holds at the next look; a second fail is the tip's red)
    let alone_again = batch.len() == 1;
    for (i, (_, commit, t)) in runs.iter().enumerate() {
        let mut failed: Option<Vec<String>> = Some(Vec::new());
        let need = if i > 0 && alone_again { 2 } else { 1 };
        for g in red {
            match state_after(&evidence[i], t, &selector_of(g), need) {
                State::Green => {}
                State::Red(r) => {
                    if let Some(f) = failed.as_mut() {
                        f.extend(r.into_iter().filter(|x| !known(x)));
                    }
                }
                State::Missing => {
                    if let Some(why) = start(front, &keys[i], dir, commit, t, &run_of(g))
                        .await
                        .map_err(|e| villa::Error::invalid(e.to_string()))?
                    {
                        return Ok(Gate::Hold(
                            format!("the group {}: {why}", g.name),
                            t.clone(),
                        ));
                    }
                    failed = None;
                }
            }
        }
        rows.push(failed);
    }
    let tips: Vec<(String, Option<Vec<String>>)> = runs[1..]
        .iter()
        .zip(&rows[1..])
        .map(|((task, _, _), r)| (task.clone(), r.clone()))
        .collect();
    let names: Vec<&str> = red.iter().map(|g| g.name.as_str()).collect();
    Ok(match verdict(rows[0].as_deref(), &tips) {
        Verdict::Wait(p) => Gate::Wait(format!(
            "the batch's red groups ({}) run again at {}",
            names.join(", "),
            p.join(", ")
        )),
        Verdict::Line(r) => {
            let why = format!("job/{job} itself fails {}: {}", names.join(", "), r.join(", "));
            follow(front, &why, serde_json::json!({"job": job, "head": head, "rows": r})).await;
            Gate::Hold(format!("{why} (a followup is open)"), tree.to_owned())
        }
        Verdict::Culprits(c) => Gate::Back(
            c.into_iter()
                .map(|(t, r)| {
                    let note = format!(
                        "The affected groups {} fail with your tip alone on job/{job}: {}. Fix them, commit, then \
                         call complete_task.",
                        names.join(", "),
                        r.join(", ")
                    );
                    (t, note)
                })
                .collect(),
        ),
        Verdict::Interaction { back, tips } => {
            let others: Vec<&str> = tips.iter().map(String::as_str).filter(|t| *t != back).collect();
            let note = format!(
                "Your tip and {} each pass the affected groups {} alone on job/{job}, but fail together. Once they \
                 merged, merge job/{job} into your branch, make both work, commit, then call complete_task.",
                others.join(", "),
                names.join(", ")
            );
            Gate::Back(vec![(back, note)])
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::methods::exec::ExecStatus;
    use vordr::rows::Class;

    #[test]
    fn the_groups_listing_is_a_time_boxed_run_whose_timeout_is_no_red() {
        // the line's tool runs as a gate run: its own time box, this machine only, its output to a file in its tree
        let p = listing_params(
            Path::new("/w/line.groups-ab"),
            &["bin/affected".into(), "%r".into()],
            "h..c",
        );
        assert_eq!(p["timebox_s"], serde_json::json!(LISTING_TIMEBOX_S));
        assert_eq!(p["local_only"], serde_json::json!(true));
        assert_eq!(p["cwd"], serde_json::json!("/w/line.groups-ab"));
        let argv: Vec<String> = serde_json::from_value(p["argv"].clone()).unwrap();
        assert_eq!(argv[..2], ["sh", "-c"]);
        assert_eq!(
            argv[2..],
            [
                format!("\"$0\" \"$@\" > {LISTING_OUT}"),
                "/w/line.groups-ab/bin/affected".into(),
                "h..c".into()
            ]
        );
        // how it ended: its groups, or the class of a run without them
        let text = r#"{"groups": [{"id": "unit", "dir": "", "run": ["bin/drgnx", "test"]}]}"#;
        assert_eq!(
            listing_end(ExecStatus::Done, Some(0), Some(text)).map(|g| g.len()),
            Ok(1)
        );
        assert_eq!(
            listing_end(ExecStatus::TimedOut, None, None),
            Err(Class::Timeout)
        );
        assert_eq!(listing_end(ExecStatus::Lost, None, None), Err(Class::Infra));
        assert_eq!(
            listing_end(ExecStatus::Stopped, None, None),
            Err(Class::Stopped)
        );
        let stopped = (Class::Stopped, "said".to_string());
        assert_eq!(listing_hold(&[stopped.clone(), stopped]), None);
        assert_eq!(
            listing_end(ExecStatus::Done, Some(2), Some("")),
            Err(Class::Error)
        );
        assert_eq!(
            listing_end(ExecStatus::Done, Some(0), Some("not json")),
            Err(Class::Error)
        );
        // a timeout or the machine's end lists again once, then holds; an error holds at once
        let end = |c| (c, String::from("said"));
        assert_eq!(listing_hold(&[end(Class::Timeout)]), None);
        assert!(
            listing_hold(&[end(Class::Timeout), end(Class::Infra)])
                .is_some_and(|w| w.contains("twice") && w.contains("infra"))
        );
        assert!(listing_hold(&[end(Class::Error)]).is_some_and(|w| w.contains("(error): said")));
    }

    fn sh(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
        let out = crate::proc::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output(b)
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn commit(b: &saman::Blocking, dir: &Path, file: &str, text: &str) -> String {
        eitri::fs::write(b, dir.join(file), text).unwrap();
        sh(b, dir, &["add", "-A"]);
        sh(b, dir, &["commit", "-q", "-m", file]);
        sh(b, dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn the_combined_commit_is_the_line_with_each_tip_merged_and_moves_no_ref() {
        saman::entry(|b2| {
            let d = tempfile::tempdir().unwrap();
            let p = d.path();
            sh(b2, p, &["init", "-q", "-b", "line"]);
            commit(b2, p, "base", "b\n");
            sh(b2, p, &["checkout", "-q", "-b", "t1"]);
            let a = commit(b2, p, "a", "a\n");
            sh(b2, p, &["checkout", "-q", "line"]);
            sh(b2, p, &["checkout", "-q", "-b", "t2"]);
            let b = commit(b2, p, "b", "b\n");
            sh(b2, p, &["checkout", "-q", "line"]);
            let head = sh(b2, p, &["rev-parse", "HEAD"]);
            let r = |task: &str, tip: &str| Ready {
                task: task.into(),
                tip: tip.into(),
                at: 0.0,
            };
            let (h, c, tree) = combined(b2, p, &[r("t1", &a), r("t2", &b)]).unwrap();
            assert_eq!(h, head);
            assert_eq!(sh(b2, p, &["rev-parse", "HEAD"]), head, "no ref moved");
            assert_eq!(sh(b2, p, &["ls-tree", "--name-only", &c]), "a\nb\nbase");
            assert_eq!(sh(b2, p, &["rev-parse", &format!("{c}^{{tree}}")]), tree);
            // the same members in the other order: the same tree, so the same groups' runs count
            assert_eq!(
                combined(b2, p, &[r("t2", &b), r("t1", &a)]).unwrap().2,
                tree
            );
        })
        .unwrap();
    }

    /// Three tips, the reruns' commits (the line, each tip alone on it) and a stand-in group that fails a tree with
    /// `broken` in it, or with both `x` and `y` (two tips that only fail together): the culprit, then the later tip.
    #[test]
    fn three_tips_rerun_alone_name_the_culprit_or_the_later_of_an_interaction() {
        saman::entry(|b2| {
            use vordr::reruns::{Verdict, verdict};
            let d = tempfile::tempdir().unwrap();
            let p = d.path();
            sh(b2, p, &["init", "-q", "-b", "line"]);
            commit(b2, p, "base", "b\n");
            let tip = |name: &str, file: &str| {
                sh(b2, p, &["checkout", "-q", "-b", name, "line"]);
                let c = commit(b2, p, file, "1\n");
                sh(b2, p, &["checkout", "-q", "line"]);
                Ready {
                    task: name.into(),
                    tip: c,
                    at: 0.0,
                }
            };
            let group = |commit: &str| -> Vec<String> {
                let files = sh(b2, p, &["ls-tree", "--name-only", commit]);
                let has = |f: &str| files.lines().any(|l| l == f);
                if has("broken") || (has("x") && has("y")) {
                    vec!["g::t".into()]
                } else {
                    vec![]
                }
            };
            let rerun = |batch: &[Ready]| {
                let (head, all, _) = combined(b2, p, batch).unwrap();
                assert_eq!(group(&all), vec!["g::t".to_string()], "the batch is red");
                let tips: Vec<(String, Option<Vec<String>>)> = batch
                    .iter()
                    .map(|m| {
                        let (_, c, _) = combined(b2, p, std::slice::from_ref(m)).unwrap();
                        (m.task.clone(), Some(group(&c)))
                    })
                    .collect();
                verdict(Some(&group(&head)), &tips)
            };
            let (a, b, c) = (tip("a", "a"), tip("b", "broken"), tip("c", "c"));
            assert_eq!(
                rerun(&[a, b, c]),
                Verdict::Culprits(vec![("b".into(), vec!["g::t".into()])])
            );
            let (x, m, y) = (tip("x", "x"), tip("m", "m"), tip("y", "y"));
            assert_eq!(
                rerun(&[x, m, y]),
                Verdict::Interaction {
                    back: "y".into(),
                    tips: vec!["x".into(), "m".into(), "y".into()]
                }
            );
        })
        .unwrap();
    }
}

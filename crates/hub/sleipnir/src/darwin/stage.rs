//! A project file's stage on a Mac: what the job's `derived` fields ask, done with the Mac's own folders (no container,
//! no mounts), and one typed line for each thing a Mac does not do. Pure but the folders it makes: the rows run on
//! Linux.

use std::fmt;
use std::path::{Component, Path, PathBuf};

use forseti::Derived;

use super::sandbox;
use crate::artifact::expand::{self, Ctx};

use crate::linux::overlay::ReportFile;
use crate::sync::outputs::Pooled;

/// A thing the job asks for that a Mac does not do, and that cannot make a wrong pass. A field that could is refused by
/// the hub when it plans the stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotOnMac {
    Jobserver,
    TmpDisk,
    DiskCap,
    Stall,
    CpuLimit,
    Progress,
    Units,
    KeptCache,
}

impl fmt::Display for NotOnMac {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self {
            NotOnMac::Jobserver => "no jobserver: the command keeps its own jobs flag",
            NotOnMac::TmpDisk => "`tmp-disk` has no effect: the temporary folder is on the disk",
            NotOnMac::DiskCap => "no disk limit for the job",
            NotOnMac::Stall => "no `stall` or `silent` limit: only the time limit stops the job",
            NotOnMac::CpuLimit => "no CPU time limit: only the time limit stops the job",
            NotOnMac::Progress => "no progress is read",
            NotOnMac::Units => "no unit name is read from the command",
            NotOnMac::KeptCache => "no cache is kept: each cache of the stage starts empty",
        };
        write!(f, "drgnx: on a Mac, {what}")
    }
}

/// What a Mac job runs for one argv of a stage.
pub struct Stage {
    pub argv: Vec<String>,
    /// The stage's variables, over the sandbox's.
    pub env: Vec<(String, String)>,
    /// The folders outside the attempt's that the job writes (the folders the pool lent).
    pub write: Vec<PathBuf>,
    /// Where the stage writes its report.
    pub report: Option<ReportFile>,
    pub notes: Vec<NotOnMac>,
}

/// The job's folders and what its spec says of it.
pub struct Given<'a> {
    /// The attempt's folder.
    pub dir: &'a Path,
    /// The job's source.
    pub src: &'a Path,
    /// The stage's folder, relative to SRC.
    pub cwd: &'a Path,
    pub derived: &'a Derived,
    pub disk_gib: u32,
    pub jobs: u32,
    /// The folders the pool lent for the stage's outputs.
    pub pooled: &'a [Pooled],
}

/// The stage of ARGV (the job's command, or its units listing) as G's Mac runs it: every declared output a folder the job
/// can write at its path (the pool's, else one of the attempt), each cache an empty folder of the attempt, the command
/// and the variables expanded, the tools looked for, and an old report removed.
pub fn prepare(b: &saman::Blocking, g: &Given<'_>, argv: &[String]) -> villa::Result<Stage> {
    let d = g.derived;
    let folder = |at: &Path| {
        eitri::fs::create_dir_all(b, at)
            .map_err(|e| villa::Error::io(format!("{}: {e}", at.display())))
    };
    let mut pooled = g.pooled.to_vec();
    for o in &d.outputs {
        if !pooled.iter().any(|p| p.name == o.name) {
            let path = g.dir.join("outputs").join(&o.name);
            folder(&path)?;
            pooled.push(Pooled {
                name: o.name.clone(),
                path,
                layer: None,
            });
        }
    }
    // the runner does the file steps below as its own account, outside the sandbox: a link of the tree must not lead
    // them out of the source and the folders lent to this attempt
    let within = pooled
        .iter()
        .map(|p| p.path.as_path())
        .chain([g.src])
        .map(|at| {
            eitri::fs::canonicalize(b, at)
                .map_err(|e| villa::Error::io(format!("{}: {e}", at.display())))
        })
        .collect::<villa::Result<Vec<_>>>()?;
    let output_at = |o: &forseti::outputs::OutputDecl| {
        let inside = forseti::outputs::contract(g.cwd, o).inside;
        g.src.join(inside.trim_start_matches("/work/"))
    };
    for o in &d.outputs {
        if let Some(parent) = output_at(o).parent() {
            real_place(b, parent, &within)?;
        }
    }
    let links = sandbox::link_pooled(b, g.dir, g.src, g.cwd, &d.outputs, &pooled)?;
    let mut ctx = Ctx {
        src: g.src.display().to_string(),
        jobs: g.jobs.max(1),
        ..Ctx::default()
    };
    for o in &d.outputs {
        ctx.outputs
            .insert(o.name.clone(), output_at(o).display().to_string());
    }
    // the job writes its temporary folder, not the attempt's
    let caches = sandbox::home_tmp(g.dir).1.join("caches");
    for c in &d.caches {
        let at = caches.join(&c.name);
        folder(&at)?;
        ctx.caches.insert(c.name.clone(), at.display().to_string());
    }
    let argv = if d.expand {
        expand::expand(argv, &ctx)?
    } else {
        argv.to_vec()
    };
    let mut pairs: Vec<(String, String)> = d.caches.iter().flat_map(|c| c.env.clone()).collect();
    pairs.extend(d.env.iter().cloned());
    let mut env = links.env;
    env.extend(expand::expand_env(&pairs, &ctx)?.vars);
    let mut write = links.write;
    let report = match d.report.as_deref() {
        Some(rel) => {
            // its real place: an output is a link, and the report is read following none
            let host = real_place(b, &g.src.join(g.cwd).join(rel), &within)?;
            clear_report(b, &host)?;
            if let Some(parent) = host.parent() {
                folder(parent)?;
            }
            // a report at the top of a read-only tree: the job writes this one path of it
            write.push(host.clone());
            Some(ReportFile {
                rel: rel.into(),
                host,
            })
        }
        None => None,
    };
    Ok(Stage {
        argv: forseti::toolcheck::argv(&d.tools, "this Mac", argv),
        env,
        write,
        report,
        notes: notes(d, g.disk_gib),
    })
}

/// The real place of AT (the links of what exists of it resolved), which must be under one of WITHIN (real places).
/// A link that leads elsewhere, or nowhere, refuses the job and is named.
fn real_place(b: &saman::Blocking, at: &Path, within: &[PathBuf]) -> villa::Result<PathBuf> {
    let refuse = |why: String| {
        villa::Error::invalid(format!(
            "the stage's path {} {why}; a Mac job uses only its source and the folders lent to it",
            at.display()
        ))
    };
    if at.components().any(|c| c == Component::ParentDir) {
        return Err(refuse("has `..`".into()));
    }
    let mut have = at.to_path_buf();
    let mut rest = vec![];
    while eitri::fs::symlink_metadata(b, &have).is_err() {
        let Some(name) = have.file_name().map(std::ffi::OsStr::to_owned) else {
            break;
        };
        rest.push(name);
        have.pop();
    }
    let mut real = eitri::fs::canonicalize(b, &have)
        .map_err(|e| refuse(format!("goes through a link that leads nowhere ({e})")))?;
    real.extend(rest.iter().rev());
    if within.iter().any(|w| real.starts_with(w)) {
        Ok(real)
    } else {
        Err(refuse(format!("goes through a link to {}", real.display())))
    }
}

/// A report that an earlier job left in a lent folder is never read as this job's.
fn clear_report(b: &saman::Blocking, host: &Path) -> villa::Result<()> {
    let gone = match eitri::fs::symlink_metadata(b, host) {
        Ok(m) if m.is_dir() => eitri::fs::remove_dir_all(b, host),
        Ok(_) => eitri::fs::remove_file(b, host),
        Err(e) => Err(e),
    };
    match gone {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(villa::Error::io(format!(
            "an old report {} can't be removed: {e}",
            host.display()
        ))),
        _ => Ok(()),
    }
}

fn notes(d: &Derived, disk_gib: u32) -> Vec<NotOnMac> {
    [
        (d.jobserver, NotOnMac::Jobserver),
        (d.tmp_disk, NotOnMac::TmpDisk),
        (disk_gib > 0, NotOnMac::DiskCap),
        (d.stall_s.is_some() || d.silent_s.is_some(), NotOnMac::Stall),
        (d.cpu_s.is_some() || d.cpu_runs > 0, NotOnMac::CpuLimit),
        (d.progress.is_some(), NotOnMac::Progress),
        (d.unit_from_argv.is_some(), NotOnMac::Units),
        (!d.caches.is_empty(), NotOnMac::KeptCache),
    ]
    .into_iter()
    .filter_map(|(asked, note)| asked.then_some(note))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::outputs::{OutputDecl, Point, Reuse, TrimDecl};

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    fn derived() -> Derived {
        Derived {
            expand: true,
            tools: words(&["cargo"]),
            env: vec![("A".into(), "{out:target}/x".into())],
            outputs: vec![OutputDecl {
                name: "target".into(),
                path: "target".into(),
                point: Point::Mount,
                mtime: true,
                reuse: Reuse::Always,
                trim: TrimDecl::default(),
            }],
            caches: vec![forseti::CacheSpec {
                name: "ccache".into(),
                inside: "/c".into(),
                kind: None,
                sharing: Default::default(),
                budget_gib: None,
                env: vec![("CCACHE_DIR".into(), "{cache:ccache}".into())],
                readonly_env: vec![],
                size_env: None,
                stats: None,
            }],
            ..Derived::default()
        }
    }

    fn var<'a>(s: &'a Stage, name: &str) -> Option<&'a str> {
        s.env
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// [D] A link of the tree that leads out of the source and the lent folders refuses the job before the runner
    /// touches a file: nothing outside changes, for the report and for an output.
    #[test]
    fn a_link_out_of_the_tree_refuses_the_job() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (dir, src, out) = (
                d.path().join("job"),
                d.path().join("src"),
                d.path().join("outside"),
            );
            for p in [&dir, &src, &out.join("target")] {
                eitri::fs::create_dir_all(b, p).unwrap();
            }
            eitri::replace_file(b, &out.join("f"), b"keep").unwrap();
            eitri::replace_file(b, &out.join("target/f"), b"keep").unwrap();
            eitri::fs::symlink(b, &out, src.join("out")).unwrap();
            let report = Derived {
                report: Some("out/f".into()),
                ..Derived::default()
            };
            let mut output = derived();
            output.outputs[0].path = "out/target".into();
            for (what, derived) in [("report", &report), ("output", &output)] {
                let g = Given {
                    dir: &dir,
                    src: &src,
                    cwd: Path::new("."),
                    derived,
                    disk_gib: 0,
                    jobs: 1,
                    pooled: &[],
                };
                let e = prepare(b, &g, &words(&["t"]))
                    .err()
                    .unwrap_or_else(|| panic!("the {what} through a link was taken"));
                assert!(e.message().contains("link"), "{what}: {e}");
                assert!(eitri::fs::present(b, out.join("f")), "{what}");
                assert!(eitri::fs::present(b, out.join("target/f")), "{what}");
                assert!(
                    !eitri::fs::symlink_metadata(b, out.join("target"))
                        .unwrap()
                        .file_type()
                        .is_symlink(),
                    "{what}"
                );
            }
        })
        .unwrap();
    }

    /// [D] A stage's command and variables are expanded with the Mac's folders, its tools are looked for first, each
    /// output is a folder the job can write at its path, and each cache is an empty folder of the attempt.
    #[test]
    fn a_stage_runs_expanded_with_the_macs_folders() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (dir, src) = (d.path().join("job"), d.path().join("src"));
            eitri::fs::create_dir_all(b, &dir).unwrap();
            eitri::fs::create_dir_all(b, &src).unwrap();
            let derived = derived();
            let g = Given {
                dir: &dir,
                src: &src,
                cwd: Path::new("."),
                derived: &derived,
                disk_gib: 0,
                jobs: 4,
                pooled: &[],
            };
            let s = prepare(b, &g, &words(&["t", "{jobs}", "{out:target}", "{src}"])).unwrap();
            let target = src.join("target").display().to_string();
            assert_eq!(s.argv[..2], words(&["sh", "-c"])[..], "{:?}", s.argv);
            assert_eq!(
                s.argv[3..],
                words(&[
                    "toolcheck",
                    "cargo",
                    "this Mac",
                    "t",
                    "4",
                    &target,
                    &src.display().to_string()
                ])[..]
            );
            assert_eq!(var(&s, "A"), Some(format!("{target}/x").as_str()));
            let cache = dir.join("tmp/caches/ccache");
            assert_eq!(var(&s, "CCACHE_DIR"), cache.to_str());
            assert!(eitri::fs::is_dir(b, &cache));
            let lent = dir.join("outputs/target");
            assert_eq!(eitri::fs::read_link(b, &target).unwrap(), lent);
            assert!(s.write.contains(&lent), "{:?}", s.write);
        })
        .unwrap();
    }

    /// [D] Each thing a Mac does not do is one typed line; a stage that asks for none has none.
    #[test]
    fn a_stage_says_what_a_mac_does_not_do() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let all = Derived {
                jobserver: true,
                tmp_disk: true,
                stall_s: Some(1),
                cpu_s: Some(1),
                progress: Some("x".into()),
                unit_from_argv: Some("x".into()),
                ..derived()
            };
            let given = |derived, disk_gib| Given {
                dir: d.path(),
                src: d.path(),
                cwd: Path::new("."),
                derived,
                disk_gib,
                jobs: 2,
                pooled: &[],
            };
            let s = prepare(b, &given(&all, 10), &words(&["make", "-j{jobs}"])).unwrap();
            use NotOnMac::*;
            assert_eq!(
                s.notes,
                [
                    Jobserver, TmpDisk, DiskCap, Stall, CpuLimit, Progress, Units, KeptCache
                ]
            );
            assert_eq!(s.argv.last().map(String::as_str), Some("-j2"));
            let none = Derived::default();
            assert_eq!(
                prepare(b, &given(&none, 0), &words(&["t"])).unwrap().notes,
                []
            );
        })
        .unwrap();
    }

    /// [D] The report is read where the stage writes it, and an old one (in a lent folder) is gone before the job.
    #[test]
    fn an_old_report_is_gone_before_the_job() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (dir, src, lent) = (
                d.path().join("job"),
                d.path().join("src"),
                d.path().join("pool"),
            );
            for p in [&dir, &src, &lent] {
                eitri::fs::create_dir_all(b, p).unwrap();
            }
            eitri::replace_file(b, &lent.join("junit.xml"), b"old").unwrap();
            let derived = Derived {
                report: Some("target/junit.xml".into()),
                ..derived()
            };
            let pooled = [Pooled {
                name: "target".into(),
                path: lent.clone(),
                layer: None,
            }];
            let g = Given {
                dir: &dir,
                src: &src,
                cwd: Path::new("."),
                derived: &derived,
                disk_gib: 0,
                jobs: 1,
                pooled: &pooled,
            };
            let s = prepare(b, &g, &words(&["t"])).unwrap();
            let report = s.report.expect("a report");
            assert!(!eitri::fs::present(b, lent.join("junit.xml")));
            // the runner reads it following no link: the host path is the real place, in the lent folder
            eitri::replace_file(b, &lent.join("junit.xml"), b"new").unwrap();
            let read = eitri::read_file(b, &report.host, eitri::SMALL_FILE);
            assert_eq!(read.expect("the report is read"), b"new");
        })
        .unwrap();
    }
}

//! A stage's own writable layer over its read-only tree (docs/develop/hub.md, "Runners: the tree a stage writes").
//!
//! The slot is the frozen tree, shared read-only by the stages of one slot key. Real projects write all over their tree
//! (a lock file, a junit report at the top, pnpm's `node_modules` in every workspace package, a second build folder), so
//! each container attempt mounts the slot as the lower of the runner's own overlay ([`super::ownmount`]): the
//! slot is the lower layer, and what the stage writes lands in U, the attempt's own, on the runner's disk under its
//! attempt folder (so the disk watch counts it, and `disk_gib` caps it). Nothing written reaches the slot, another stage
//! or the cache keys, which stay the tree's content and the command. The preset's report is read from U (or from the
//! output folder it is under) before U goes with the attempt.

use forseti::outputs::OutputDecl;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use super::podman::OutputMount;

/// The file under an attempt folder that holds its disk cap in bytes (`disk_gib`; none: no cap).
pub const DISK_CAP: &str = "disk-cap";

/// The folder under a traced stage's first output where its script writes the recording's tables ([`tables_folder`]).
pub const TABLES_DIR: &str = "drgnx-trace";

/// An overlay's two host folders, both the attempt's own and on the runner's disk: UPPER holds what the stage wrote,
/// WORK is the kernel's scratch for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overlay {
    pub upper: PathBuf,
    pub work: PathBuf,
    /// More read-only folders under the mount's own lower folder, the top one first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub below: Vec<PathBuf>,
}

/// Where the preset's report is on the host: REL as the preset names it (under the stage's folder), HOST the file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportFile {
    pub rel: String,
    pub host: PathBuf,
}

/// How long removing a layer folder inside podman's user namespace may take.
const UNSHARE_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Layer NAME's folders under the attempt folder DIR, made or not.
pub fn at(dir: &Path, name: &str) -> Overlay {
    Overlay {
        upper: dir.join(format!("{name}.upper")),
        work: dir.join(format!("{name}.work")),
        below: vec![],
    }
}

/// A new layer NAME under the attempt folder DIR (`DIR/NAME.upper`, `DIR/NAME.work`), empty: what an earlier try of
/// the same attempt left there goes first.
pub fn make(b: &saman::Blocking, dir: &Path, name: &str) -> villa::Result<Overlay> {
    let o = at(dir, name);
    remove(b, &o);
    for d in [&o.upper, &o.work] {
        eitri::fs::create_dir_all(b, d)
            .map_err(|e| villa::Error::io(format!("{}: {e}", d.display())))?;
    }
    Ok(o)
}

/// The layer O removed, whatever the stage or the kernel left in it: folders this user owns at mode 0 are opened
/// first, and the kernel's work folder of a rootless overlay (`work/work`, a sub-uid's, mode 0) is removed inside
/// podman's user namespace (`podman unshare rm -r`). A failure is said, never fatal: the runner's cleanup removes the
/// attempt folder later.
pub fn remove(b: &saman::Blocking, o: &Overlay) {
    for d in [&o.upper, &o.work] {
        remove_dir(b, d);
    }
}

/// One folder D of a layer removed, as [`remove`] says.
pub(super) fn remove_dir(b: &saman::Blocking, d: &Path) {
    if eitri::fs::symlink_metadata(b, d).is_err() {
        return;
    }
    open_up(b, d);
    if eitri::fs::remove_dir_all(b, d).is_ok() {
        return;
    }
    let args = [
        std::ffi::OsStr::new("unshare"),
        "rm".as_ref(),
        "-r".as_ref(),
        "--".as_ref(),
        d.as_os_str(),
    ];
    match crate::tool::limited(b, Path::new("podman"), &args, &[], UNSHARE_LIMIT) {
        Ok(out) if out.status.success() => {}
        Ok(out) => annall::eline!(
            "sleipnir: the layer {}: {}",
            d.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(e) => annall::eline!("sleipnir: the layer {}: {e}", d.display()),
    }
}

/// Every folder under DIR (DIR too) made readable, writable and searchable by its owner, never following a link, so a
/// folder left at mode 0 can be removed; one this user can't change is left as it is.
fn open_up(b: &saman::Blocking, dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(m) = eitri::fs::symlink_metadata(b, dir) else {
        return;
    };
    if !m.is_dir() {
        return;
    }
    let mode = m.permissions().mode();
    if mode & 0o700 != 0o700
        && eitri::fs::set_permissions(b, dir, std::fs::Permissions::from_mode(mode | 0o700))
            .is_err()
    {
        return;
    }
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in rd.flatten() {
        open_up(b, &e.path());
    }
}

/// Where declared output D of a stage run in SUBDIR is mounted inside a stage with its own layer: at its path under the
/// stage's folder, where the tool writes it by default (`/work/SUBDIR/target`), whatever its point; the pool's folder
/// is mounted there, inside the layer, so the tool's writes there are the pooled folder's.
pub fn output_inside(subdir: &Path, d: &OutputDecl) -> String {
    forseti::outputs::contract(subdir, d).inside
}

/// The mount that the report REL of a stage run in SUBDIR is under (the output it names by its path, DECLS mounted at
/// MOUNTS by [`output_inside`]), and the report's path under that output; none: the report is in the stage's own layer.
fn mount_of<'m>(
    rel: &str,
    subdir: &Path,
    decls: &[OutputDecl],
    mounts: &'m [OutputMount],
) -> Option<(&'m OutputMount, PathBuf)> {
    decls.iter().find_map(|d| {
        let rest = Path::new(rel)
            .strip_prefix(d.path.trim_start_matches("./"))
            .ok()?;
        let inside = output_inside(subdir, d);
        let m = mounts.iter().find(|m| m.inside == inside)?;
        Some((m, rest.to_path_buf()))
    })
}

/// Where the report REL of a stage run in SUBDIR (relative to the tree's top) is on the host: where THIS attempt writes
/// it. Under an output with a layer over it (a lent folder: the folder is only the lower layer, which an earlier job's
/// report may be in) that is the layer's upper folder; under an output the stage writes directly it is the folder (see
/// [`clear_stale_report`]); else it is in the stage's layer UPPER.
pub fn report_file(
    rel: &str,
    subdir: &Path,
    decls: &[OutputDecl],
    mounts: &[OutputMount],
    upper: &Path,
) -> ReportFile {
    let host = match mount_of(rel, subdir, decls, mounts) {
        Some((m, rest)) => match &m.layer {
            Some(l) => l.upper.join(rest),
            None => m.host.join(rest),
        },
        None => upper.join(subdir).join(rel),
    };
    ReportFile {
        rel: rel.into(),
        host,
    }
}

/// The report of an earlier job that the attempt could read as its own is removed before the attempt starts (a report is
/// only ever read where THIS attempt wrote it): a report under an output whose folder the stage writes directly (no
/// layer over it) is in the pool's folder, which an earlier job wrote into. A report in a layer's upper folder, or under
/// an output with a layer, is read from the upper folder ([`report_file`]), which holds nothing of an earlier job. TREE:
/// the source, when the stage writes it with no layer; a report that came with it goes too.
pub fn clear_stale_report(
    b: &saman::Blocking,
    rel: &str,
    subdir: &Path,
    decls: &[OutputDecl],
    mounts: &[OutputMount],
    tree: Option<&Path>,
) -> villa::Result<()> {
    let (folder, rest) = match (mount_of(rel, subdir, decls, mounts), tree) {
        (Some((m, rest)), _) if m.layer.is_none() => (m.host.as_path(), rest),
        (None, Some(tree)) => (tree, subdir.join(rel)),
        _ => return Ok(()),
    };
    // The folder may hold a link on the way to the report (an earlier job's, or the checkout's): the removal opens each
    // folder without following one, so it cannot leave the folder. With a link in the way the attempt does not start.
    match eitri::remove_tree(b, folder, &rest) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(villa::Error::io(format!(
            "an old report {} can't be removed (a link on the way to it is never followed): {e}",
            folder.join(&rest).display()
        ))),
        _ => Ok(()),
    }
}

/// The folder where the stage's script writes the recording's tables (`drgnx-trace`), under the first output FIRST: a
/// layer's upper folder when it has a layer (what an earlier job wrote is only in the lower folder, which is not read);
/// else the output's own folder, from which the tables of an earlier job are removed first (same rule as
/// [`clear_stale_report`]: the tables are only ever read where THIS attempt wrote them).
#[cfg(target_os = "linux")]
pub fn tables_folder(b: &saman::Blocking, first: &OutputMount) -> villa::Result<PathBuf> {
    let base = first.layer.as_ref().map_or(&first.host, |l| &l.upper);
    let dir = base.join(TABLES_DIR);
    if first.layer.is_none() {
        match eitri::fs::remove_dir_all(b, &dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(villa::Error::io(format!(
                    "the tables of an earlier job in {} can't be removed: {e}",
                    dir.display()
                )));
            }
            _ => {}
        }
    }
    Ok(dir)
}

/// The text the parser reads: the report's (REPORT), or none (the log, LOG, is read then); and, for a report the
/// stage did not write, the line that says so. The report is read never following a link: the stage made the file.
pub fn report_text(
    b: &saman::Blocking,
    report: Option<&ReportFile>,
    _log: &Path,
) -> (Option<Vec<u8>>, Option<String>) {
    let Some(r) = report else {
        return (None, None);
    };
    match eitri::read_file(b, std::path::Path::new(&r.host), eitri::SMALL_FILE) {
        Ok(bytes) => (Some(bytes), None),
        Err(e) => (
            None,
            Some(format!(
                "the stage's report {} (its preset's `report`) was not written or can't be read: {e}",
                r.rel
            )),
        ),
    }
}

/// Writes the attempt folder DIR's disk cap: GIB GiB (0: none, and no file).
pub fn set_disk_cap(b: &saman::Blocking, dir: &Path, gib: u32) -> villa::Result<()> {
    let f = dir.join(DISK_CAP);
    if gib == 0 {
        return match eitri::fs::remove_file(b, &f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(villa::Error::io(format!("{}: {e}", f.display())))
            }
            _ => Ok(()),
        };
    }
    eitri::replace_file(
        b,
        std::path::Path::new(&f),
        AsRef::<[u8]>::as_ref(&(u64::from(gib) << 30).to_string()),
    )
    .map_err(|e| villa::Error::io(format!("{}: {e}", f.display())))
}

/// The attempt folder DIR's disk cap in bytes, if it has one.
pub fn disk_cap(b: &saman::Blocking, dir: &Path) -> Option<u64> {
    eitri::read_string(
        b,
        std::path::Path::new(&dir.join(DISK_CAP)),
        eitri::SMALL_FILE,
    )
    .ok()?
    .trim()
    .parse()
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::outputs::{Point, Reuse, TrimDecl};

    fn decl(name: &str, path: &str, point: Point) -> OutputDecl {
        OutputDecl {
            name: name.into(),
            path: path.into(),
            point,
            mtime: true,
            reuse: Reuse::Always,
            trim: TrimDecl::default(),
        }
    }

    /// [D] (step 9: pytest and gotestsum write `junit.xml` at the tree's top, which the read-only slot refused) a report
    /// at the top is read from the stage's own layer, under its folder
    #[test]
    fn a_report_at_the_top_is_read_from_the_stages_layer() {
        let r = report_file(
            "junit.xml",
            Path::new(""),
            &[],
            &[],
            Path::new("/r/a.1/tree.upper"),
        );
        assert_eq!(r.host, PathBuf::from("/r/a.1/tree.upper/junit.xml"));
        let r = report_file("junit.xml", Path::new("py"), &[], &[], Path::new("/u"));
        assert_eq!(r.host, PathBuf::from("/u/py/junit.xml"));
    }

    /// [D] (step 9: cmake's test stage needs the build stage's `build/`, and every tool writes its output at its own
    /// path in the tree) a declared output is mounted inside the stage's layer at its path under the stage's folder,
    /// whatever its point
    #[test]
    fn an_output_is_mounted_at_its_path_in_the_stages_folder() {
        let target = decl("target", "target", Point::Env("CARGO_TARGET_DIR".into()));
        assert_eq!(output_inside(Path::new(""), &target), "/work/target");
        let build = decl(
            "build",
            "build",
            Point::Flag(vec!["-B".into(), "{dir}".into()]),
        );
        assert_eq!(output_inside(Path::new("c"), &build), "/work/c/build");
        let nm = decl("node_modules", "./node_modules", Point::Mount);
        assert_eq!(output_inside(Path::new(""), &nm), "/work/node_modules");
    }

    /// [D] a report under a declared output (cargo's `target`, pointed at by a variable; cmake's `build`, by a flag) is
    /// read from that output's folder, where the tool wrote it, not from the layer
    #[test]
    fn a_report_under_an_output_is_read_from_its_folder() {
        let decls = [
            decl("target", "target", Point::Env("CARGO_TARGET_DIR".into())),
            decl(
                "build",
                "build",
                Point::Flag(vec!["-B".into(), "{dir}".into()]),
            ),
        ];
        let mounts = [
            OutputMount {
                layer: None,
                host: "/pool/target.3".into(),
                inside: "/work/target".into(),
            },
            OutputMount {
                layer: None,
                host: "/pool/build.1".into(),
                inside: "/work/build".into(),
            },
        ];
        let r = report_file(
            "target/nextest/ci/junit.xml",
            Path::new(""),
            &decls,
            &mounts,
            Path::new("/u"),
        );
        assert_eq!(r.host, PathBuf::from("/pool/target.3/nextest/ci/junit.xml"));
        let r = report_file(
            "build/junit.xml",
            Path::new(""),
            &decls,
            &mounts,
            Path::new("/u"),
        );
        assert_eq!(r.host, PathBuf::from("/pool/build.1/junit.xml"));
        // a folder that only starts with an output's name is not under it
        let r = report_file(
            "targets/x.xml",
            Path::new(""),
            &decls,
            &mounts,
            Path::new("/u"),
        );
        assert_eq!(r.host, PathBuf::from("/u/targets/x.xml"));
    }

    /// A pool folder PARENT/lower that holds an old report at `nextest/ci/junit.xml`, mounted at `/work/target` with a
    /// layer over it (what a warm lent output is: the job's writes land in the layer's upper folder, the folder is the
    /// lower layer), and the stage's declaration of that output.
    fn lent_target(parent: &Path) -> (Vec<OutputDecl>, Vec<OutputMount>, PathBuf) {
        let lay = Overlay {
            upper: parent.join("l1/upper"),
            work: parent.join("l1/work"),
            below: vec![],
        };
        let upper = lay.upper.clone();
        let mounts = vec![OutputMount {
            host: parent.join("lower"),
            inside: "/work/target".into(),
            layer: Some(lay),
        }];
        let decls = vec![decl(
            "target",
            "target",
            Point::Env("CARGO_TARGET_DIR".into()),
        )];
        (decls, mounts, upper)
    }

    fn write_at(b: &saman::Blocking, p: &Path, text: &str) {
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::replace_file(b, p, text.as_bytes()).unwrap();
    }

    /// [D] (false green, 2026-12-18: a stage read the junit report of an earlier job from the warm output's lower folder,
    /// and ended with its rows: stale passes in the result cache, or the earlier job's failures) with a layer over the
    /// output, the report is read from the layer's upper folder, where this attempt wrote it; the old report in the lower
    /// folder is never read, and a stage that wrote none has none
    #[test]
    fn a_report_under_a_lent_output_is_the_attempts_own() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (decls, mounts, upper) = lent_target(d.path());
            let rel = "target/nextest/ci/junit.xml";
            write_at(
                b,
                &d.path().join("lower/nextest/ci/junit.xml"),
                "old report",
            );
            let log = d.path().join("log");
            let r = report_file(rel, Path::new(""), &decls, &mounts, Path::new("/u"));
            // the stage wrote nothing: not written, never the old file
            let (text, missing) = report_text(b, Some(&r), &log);
            assert_eq!(text, None, "the old report was read");
            assert!(missing.is_some(), "no line says the report is missing");
            // the stage wrote a new one: that one is read
            write_at(b, &upper.join("nextest/ci/junit.xml"), "new report");
            let (text, missing) = report_text(b, Some(&r), &log);
            assert_eq!(text, Some(b"new report".to_vec()), "{missing:?}");
        })
        .unwrap();
    }

    /// [D] an output that the stage writes directly (no layer over it: the pool's folder is its own) may hold the report of
    /// an earlier job: it is removed before the attempt starts, so a stage that writes none has none
    #[test]
    fn a_report_under_a_direct_output_is_removed_before_the_attempt() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let decls = vec![decl(
                "target",
                "target",
                Point::Env("CARGO_TARGET_DIR".into()),
            )];
            let mounts = vec![OutputMount {
                host: d.path().join("pool"),
                inside: "/work/target".into(),
                layer: None,
            }];
            let rel = "target/nextest/ci/junit.xml";
            let old = d.path().join("pool/nextest/ci/junit.xml");
            write_at(b, &old, "old report");
            clear_stale_report(b, rel, Path::new(""), &decls, &mounts, None).unwrap();
            let r = report_file(rel, Path::new(""), &decls, &mounts, Path::new("/u"));
            assert_eq!(r.host, old);
            let (text, missing) = report_text(b, Some(&r), &d.path().join("log"));
            assert_eq!(text, None, "the old report was read");
            assert!(missing.is_some());
            // a report that is not there is no failure; one in the layer's upper folder (no output) is left alone
            clear_stale_report(b, rel, Path::new(""), &decls, &mounts, None).unwrap();
            clear_stale_report(b, "junit.xml", Path::new(""), &decls, &mounts, None).unwrap();
        })
        .unwrap();
    }

    /// [D] a stage that writes a copy of the tree (no layer: the file system mounts none) reads its report there, and the
    /// copy may hold a report that came with the checkout: that one goes before the attempt starts
    #[test]
    fn a_report_that_came_with_the_attempts_copy_is_removed() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let tree = d.path().join("tree");
            write_at(b, &tree.join("py/junit.xml"), "old report");
            let sub = Path::new("py");
            clear_stale_report(b, "junit.xml", sub, &[], &[], Some(&tree)).unwrap();
            let r = report_file("junit.xml", sub, &[], &[], &tree);
            let (text, missing) = report_text(b, Some(&r), &d.path().join("log"));
            assert_eq!(text, None, "the old report was read");
            assert!(missing.is_some());
            // one that is not there is no failure
            clear_stale_report(b, "junit.xml", sub, &[], &[], Some(&tree)).unwrap();
        })
        .unwrap();
    }

    /// [D] a link that an earlier job left in a direct output is never followed: the file outside stays, and the attempt
    /// is refused with the report's path
    #[test]
    fn a_link_in_a_direct_output_cannot_lead_the_report_removal_out() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let decls = vec![decl(
                "target",
                "target",
                Point::Env("CARGO_TARGET_DIR".into()),
            )];
            let mounts = vec![OutputMount {
                host: d.path().join("pool"),
                inside: "/work/target".into(),
                layer: None,
            }];
            let outside = d.path().join("outside/ci/junit.xml");
            write_at(b, &outside, "not the job's");
            eitri::fs::create_dir_all(b, d.path().join("pool")).unwrap();
            eitri::fs::symlink(b, d.path().join("outside"), d.path().join("pool/nextest")).unwrap();
            let rel = "target/nextest/ci/junit.xml";
            let e = clear_stale_report(b, rel, Path::new(""), &decls, &mounts, None);
            assert!(
                eitri::fs::present(b, &outside),
                "a file outside was removed"
            );
            let e = e.expect_err("the attempt started").to_string();
            assert!(e.contains("pool/nextest/ci/junit.xml"), "{e}");
        })
        .unwrap();
    }

    /// [D] the recording's tables are read where this attempt's script wrote them: under a layer, from its upper folder;
    /// under an output written directly, from the folder, with the tables of an earlier job removed first
    #[cfg(target_os = "linux")]
    #[test]
    fn the_recordings_tables_are_the_attempts_own() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let table = |dir: &Path| dir.join("exec-units.tsv");
            // a direct output holds the tables of an earlier job
            let direct = OutputMount {
                host: d.path().join("pool"),
                inside: "/work/target".into(),
                layer: None,
            };
            let old = d.path().join("pool").join(TABLES_DIR);
            write_at(b, &table(&old), "old tables");
            let dir = tables_folder(b, &direct).unwrap();
            assert_eq!(dir, old);
            assert!(
                !eitri::fs::present(b, table(&dir)),
                "the tables of an earlier job stayed"
            );
            // a layered output: the upper folder, whatever the lower folder holds
            let (_, mounts, upper) = lent_target(&d.path().join("lent"));
            write_at(
                b,
                &table(&d.path().join("lent/lower").join(TABLES_DIR)),
                "old tables",
            );
            let dir = tables_folder(b, &mounts[0]).unwrap();
            assert_eq!(dir, upper.join(TABLES_DIR));
            assert!(!eitri::fs::present(b, table(&dir)));
        })
        .unwrap();
    }

    /// [D] the parser reads the report the stage wrote; one it did not write is named, and the log is read instead
    #[test]
    fn a_report_the_stage_did_not_write_is_named() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let log = d.path().join("log");
            eitri::replace_file(b, std::path::Path::new(&log), "the log\n".as_bytes()).unwrap();
            let host = d.path().join("junit.xml");
            let r = ReportFile {
                rel: "junit.xml".into(),
                host: host.clone(),
            };
            let (text, missing) = report_text(b, Some(&r), &log);
            assert_eq!(text, None);
            assert!(
                missing.as_deref().is_some_and(|m| m.contains("junit.xml")),
                "{missing:?}"
            );
            eitri::replace_file(b, std::path::Path::new(&host), "<testsuites/>".as_bytes())
                .unwrap();
            assert_eq!(
                report_text(b, Some(&r), &log),
                (Some(b"<testsuites/>".to_vec()), None)
            );
            assert_eq!(report_text(b, None, &log), (None, None));
        })
        .unwrap();
    }

    /// [D] a layer is made empty under the attempt folder, and removed whole, even with the kernel's work folder left
    /// at mode 0
    #[test]
    fn a_layer_is_made_under_the_attempt_and_removed_whole() {
        saman::entry(|b| {
            use std::os::unix::fs::PermissionsExt;
            let d = tempfile::tempdir().unwrap();
            let o = make(b, d.path(), "tree").unwrap();
            assert!(o.upper.starts_with(d.path()) && o.work.starts_with(d.path()));
            assert!(eitri::fs::is_dir(b, &o.upper) && eitri::fs::is_dir(b, &o.work));
            eitri::fs::create_dir_all(b, o.upper.join("packages/app/node_modules")).unwrap();
            let locked = o.work.join("work");
            eitri::fs::create_dir_all(b, locked.join("x")).unwrap();
            eitri::fs::set_permissions(b, &locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            remove(b, &o);
            assert!(
                !eitri::fs::present(b, &o.upper) && !eitri::fs::present(b, &o.work),
                "the layer is gone"
            );
        })
        .unwrap();
    }

    /// [D] the disk cap is written in bytes for a job with `disk_gib`, and not at all without
    #[test]
    fn the_disk_cap_is_the_jobs_disk_gib() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            set_disk_cap(b, d.path(), 3).unwrap();
            assert_eq!(disk_cap(b, d.path()), Some(3 << 30));
            let e = tempfile::tempdir().unwrap();
            set_disk_cap(b, e.path(), 0).unwrap();
            assert_eq!(disk_cap(b, e.path()), None);
        })
        .unwrap();
    }
}

//! A stage's own writable layer over its read-only tree (docs/develop/hub.md, "Runners: the tree a stage writes").
//!
//! The slot is the frozen tree, shared read-only by the stages of one slot key. Real projects write all over their tree
//! (a lock file, a junit report at the top, pnpm's `node_modules` in every workspace package, a second build folder), so
//! each container attempt mounts the slot through podman's overlay volume (`-v SLOT:/work:O,upperdir=U,workdir=W`): the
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

/// An overlay's two host folders, both the attempt's own and on the runner's disk: UPPER holds what the stage wrote,
/// WORK is the kernel's scratch for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overlay {
    pub upper: PathBuf,
    pub work: PathBuf,
}

/// Where the preset's report is on the host: REL as the preset names it (under the stage's folder), HOST the file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportFile {
    pub rel: String,
    pub host: PathBuf,
}

/// A new layer NAME under the attempt folder DIR (`DIR/NAME.upper`, `DIR/NAME.work`), empty.
pub fn make(_dir: &Path, _name: &str) -> villa::Result<Overlay> {
    Ok(Overlay {
        upper: PathBuf::new(),
        work: PathBuf::new(),
    })
}

/// The layer O removed, whatever the kernel left in its work folder (a folder of mode 0); a failure is said, never
/// fatal: the runner's cleanup removes the attempt folder later.
pub fn remove(_o: &Overlay) {}

/// Where declared output D of a stage run in SUBDIR is mounted inside a stage with its own layer: at its path under the
/// stage's folder, where the tool writes it by default (`/work/SUBDIR/target`), whatever its point; the pool's folder
/// is mounted there, inside the layer, so the tool's writes there are the pooled folder's.
pub fn output_inside(_subdir: &Path, d: &OutputDecl) -> String {
    forseti::outputs::inside_of(d)
}

/// Where the report REL of a stage run in SUBDIR (relative to the tree's top) is on the host: under the output it
/// names by its path (DECLS, mounted at MOUNTS by [`output_inside`]), else in the stage's layer UPPER.
pub fn report_file(
    rel: &str,
    _subdir: &Path,
    _decls: &[OutputDecl],
    _mounts: &[OutputMount],
    _upper: &Path,
) -> ReportFile {
    ReportFile {
        rel: rel.into(),
        host: PathBuf::new(),
    }
}

/// The text the parser reads: the report's (REPORT), or none (the log, LOG, is read then); and, for a report the
/// stage did not write, the line that says so.
pub fn report_text(_report: Option<&ReportFile>, _log: &Path) -> (Option<Vec<u8>>, Option<String>) {
    (None, None)
}

/// Writes the attempt folder DIR's disk cap: GIB GiB (0: none, and no file).
pub fn set_disk_cap(_dir: &Path, _gib: u32) -> villa::Result<()> {
    Ok(())
}

/// The attempt folder DIR's disk cap in bytes, if it has one.
pub fn disk_cap(dir: &Path) -> Option<u64> {
    crate::fsio::read_to_string(dir.join(DISK_CAP))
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
                host: "/pool/target.3".into(),
                inside: "/work/target".into(),
            },
            OutputMount {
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

    /// [D] the parser reads the report the stage wrote; one it did not write is named, and the log is read instead
    #[test]
    fn a_report_the_stage_did_not_write_is_named() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("log");
        crate::fsio::write(&log, "the log\n").unwrap();
        let host = d.path().join("junit.xml");
        let r = ReportFile {
            rel: "junit.xml".into(),
            host: host.clone(),
        };
        let (text, missing) = report_text(Some(&r), &log);
        assert_eq!(text, None);
        assert!(
            missing.as_deref().is_some_and(|m| m.contains("junit.xml")),
            "{missing:?}"
        );
        crate::fsio::write(&host, "<testsuites/>").unwrap();
        assert_eq!(
            report_text(Some(&r), &log),
            (Some(b"<testsuites/>".to_vec()), None)
        );
        assert_eq!(report_text(None, &log), (None, None));
    }

    /// [D] a layer is made empty under the attempt folder, and removed whole, even with the kernel's work folder left
    /// at mode 0
    #[test]
    fn a_layer_is_made_under_the_attempt_and_removed_whole() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let o = make(d.path(), "tree").unwrap();
        assert!(o.upper.starts_with(d.path()) && o.work.starts_with(d.path()));
        assert!(o.upper.is_dir() && o.work.is_dir());
        std::fs::create_dir_all(o.upper.join("packages/app/node_modules")).unwrap();
        let locked = o.work.join("work");
        std::fs::create_dir_all(locked.join("x")).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        remove(&o);
        assert!(!o.upper.exists() && !o.work.exists(), "the layer is gone");
    }

    /// [D] the disk cap is written in bytes for a job with `disk_gib`, and not at all without
    #[test]
    fn the_disk_cap_is_the_jobs_disk_gib() {
        let d = tempfile::tempdir().unwrap();
        set_disk_cap(d.path(), 3).unwrap();
        assert_eq!(disk_cap(d.path()), Some(3 << 30));
        let e = tempfile::tempdir().unwrap();
        set_disk_cap(e.path(), 0).unwrap();
        assert_eq!(disk_cap(e.path()), None);
    }
}

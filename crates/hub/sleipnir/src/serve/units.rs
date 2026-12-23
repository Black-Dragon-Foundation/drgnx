//! The build phase of an output-keyed attempt (unit keys, `docs/develop/sleipnir.md`, "The units round trip"): the
//! stage's build in the attempt's container, the listing of the programs it made and their sha256. The runner holds no
//! project logic here: the preset gives the listing command, and the hash is a plain `sha256sum` in the same container,
//! so the files are read as the job reads them (through the output's layers).

use super::launch::append_log;
use super::platform::LaunchReq;
use super::work::Ctx;
use crate::proto::{OutputSpec, ProgramDigest};
use forseti::unitkey::{ProgramKind, Unkeyed};
use std::collections::BTreeMap;

/// Prints `SHA256  PATH` for each path argument: a file by its sha256, a folder by the sha256 of the sha256 lines of its
/// files in path order.
const HASH_SCRIPT: &str = r#"for p; do
  if [ -d "$p" ]; then
    h=$(cd "$p" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 -r sha256sum | sha256sum | cut -d' ' -f1)
  else
    h=$(sha256sum -- "$p" | cut -d' ' -f1)
  fi
  printf '%s  %s\n' "$h" "$p"
done"#;

/// One line of the preset's listing: the unit, what the file is, its path in the container.
pub(super) type Listed = (String, ProgramKind, String);

/// What the hashing phase made: the answer's parts.
pub(super) struct Hashed {
    pub programs: Vec<ProgramDigest>,
    pub no_key: Vec<(String, Unkeyed)>,
    /// The listing or the hashing could not run: no unit has a key (the hub names it for each unit).
    pub err: Option<String>,
}

/// The lines `UNIT<TAB>KIND<TAB>PATH` of the listing. A line of another shape refuses the whole list, and is the error: a
/// program that is left out of the list would be left out of its unit's key.
pub(super) fn parse_listing(text: &str) -> Result<Vec<Listed>, String> {
    text.lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let words: Vec<&str> = l.split('\t').collect();
            let kind = match words.get(1) {
                Some(&"test") => ProgramKind::Test,
                Some(&"bin") => ProgramKind::Bin,
                Some(&"out") => ProgramKind::Out,
                _ => return Err(l.to_string()),
            };
            match words.as_slice() {
                [unit, _, path] if !unit.is_empty() && !path.is_empty() => {
                    Ok((unit.to_string(), kind, path.to_string()))
                }
                _ => Err(l.to_string()),
            }
        })
        .collect()
}

/// The lines `SHA256  PATH` of the hashing, by path.
pub(super) fn parse_hashes(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let (sha, path) = l.split_once("  ")?;
            (sha.len() == 64 && sha.bytes().all(|c| c.is_ascii_hexdigit()))
                .then(|| (path.to_string(), sha.to_string()))
        })
        .collect()
}

/// The argv of the hashing of PATHS.
pub(super) fn hash_argv(paths: &[&str]) -> Vec<String> {
    let mut argv: Vec<String> = ["sh", "-c", HASH_SCRIPT, "sh"].map(String::from).to_vec();
    argv.extend(paths.iter().map(|p| p.to_string()));
    argv
}

/// The digests of LISTED (hashes by path in HASHES) with each path relative to OUT_ROOT, and the units that have no key:
/// a path outside OUT_ROOT, or one the hash did not name, gives its unit `ProgramUnknown(path)` and none of that unit's
/// programs is sent.
pub(super) fn digests(
    listed: &[Listed],
    hashes: &BTreeMap<String, String>,
    out_root: &str,
) -> (Vec<ProgramDigest>, Vec<(String, Unkeyed)>) {
    let root = format!("{}/", out_root.trim_end_matches('/'));
    let mut no_key: Vec<(String, Unkeyed)> = vec![];
    let mut programs = vec![];
    for (unit, kind, path) in listed {
        let rel = path.strip_prefix(&root);
        match (rel, hashes.get(path)) {
            (Some(rel), Some(sha)) => programs.push(ProgramDigest {
                unit: unit.clone(),
                kind: *kind,
                path: rel.to_string(),
                sha256: sha.clone(),
            }),
            _ => {
                if !no_key.iter().any(|(u, _)| u == unit) {
                    no_key.push((unit.clone(), Unkeyed::ProgramUnknown(path.clone())));
                }
            }
        }
    }
    programs.retain(|p| !no_key.iter().any(|(u, _)| *u == p.unit));
    (programs, no_key)
}

impl Ctx {
    /// Phase A: the stage's build in the attempt's container. Its output goes to the attempt's log; the answer is whether
    /// it exited with code 0. An error means the build could not run (the attempt then ends `infra: setup`). First the
    /// program lists of an earlier attempt go (a folder is lent warm): the run step reads those that this attempt makes, or
    /// it finds none and says so. Lists that stay could be of another tree, so no build and no run follow them.
    pub(super) fn run_build(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        output: &OutputSpec,
    ) -> villa::Result<bool> {
        if let Some(lists) = &output.lists {
            let argv = ["rm", "-rf", "--", lists].map(String::from);
            let gone = self.platform.run_phase(b, req, &argv)?;
            if !gone.ok {
                return Err(villa::Error::unavailable(format!(
                    "the program lists of an earlier attempt could not be removed ({lists}): {}",
                    String::from_utf8_lossy(&gone.log).trim()
                )));
            }
        }
        let run = self.platform.run_phase(b, req, &output.build)?;
        append_log(b, &req.dir, &run.log);
        Ok(run.ok)
    }

    /// The programs of the build, by the preset's listing in the attempt's container. The command also leaves the lists that
    /// the run step reads, so it runs before every run of an output-keyed stage.
    pub(super) fn list_programs(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        output: &OutputSpec,
    ) -> villa::Result<Vec<Listed>> {
        let text = self
            .platform
            .list_units(b, req, &output.executables)
            .map_err(|e| villa::Error::unavailable(format!("the programs' listing: {e}")))?;
        let listed = parse_listing(&text).map_err(|line| {
            villa::Error::invalid(format!(
                "the programs' listing has a line that is no `UNIT<TAB>KIND<TAB>PATH`: `{line}`"
            ))
        })?;
        if listed.is_empty() {
            return Err(villa::Error::invalid(
                "the programs' listing printed no program",
            ));
        }
        Ok(listed)
    }

    /// The programs of the build ([`Ctx::list_programs`]), then the hash of each file, both in the attempt's container.
    pub(super) fn hash_programs(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        output: &OutputSpec,
    ) -> Hashed {
        let fail = |why: String| Hashed {
            programs: vec![],
            no_key: vec![],
            err: Some(why),
        };
        // the listing first: the run step needs its lists on a runner that makes no view too
        let listed = match self.list_programs(b, req, output) {
            Ok(l) => l,
            Err(e) => return fail(e.to_string()),
        };
        let classes = match self.platform.view_classes(b, req) {
            Ok(Some(c)) => c,
            Ok(None) => return fail("this runner makes no view for the attempt".into()),
            Err(e) => return fail(format!("the mount classes: {e}")),
        };
        let paths: Vec<&str> = listed.iter().map(|(_, _, p)| p.as_str()).collect();
        let hashes = match self.platform.list_units(b, req, &hash_argv(&paths)) {
            Ok(text) => parse_hashes(&text),
            Err(e) => return fail(format!("the programs' hash: {e}")),
        };
        let (programs, no_key) = digests(&listed, &hashes, &classes.out_root);
        Hashed {
            programs,
            no_key,
            err: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] The listing's lines read as units, kinds and paths; a line of another shape refuses the whole list by name (a
    /// program that is skipped would be in no key, and a change of it would skip the unit's tests).
    #[test]
    fn the_listing_reads_unit_kind_and_path() {
        assert_eq!(
            parse_listing("a\ttest\t/o/a-1\nb\tbin\t/o/b\n\nc\tout\t/o/c-out\n"),
            Ok(vec![
                ("a".to_string(), ProgramKind::Test, "/o/a-1".to_string()),
                ("b".to_string(), ProgramKind::Bin, "/o/b".to_string()),
                ("c".to_string(), ProgramKind::Out, "/o/c-out".to_string()),
            ])
        );
        for bad in [
            "x\tweird\t/o/x",
            "broken line",
            "x\ttest",
            "x\ttest\t",
            "\ttest\t/o/x",
            "x\ttest\t/o/x\tmore",
        ] {
            assert_eq!(
                parse_listing(&format!("a\ttest\t/o/a-1\n{bad}\n")),
                Err(bad.to_string())
            );
        }
    }

    /// [D] A hash line has 64 hex digits and two spaces; anything else is no hash.
    #[test]
    fn a_hash_line_needs_64_hex_digits() {
        let sha = "ab".repeat(32);
        let got = parse_hashes(&format!("{sha}  /o/a\nshort  /o/b\n{sha}\n"));
        assert_eq!(got.len(), 1);
        assert_eq!(got.get("/o/a"), Some(&sha));
    }

    /// [D] A path outside the output folder, and one the hash did not name, give their unit `ProgramUnknown`, and none of
    /// that unit's programs is sent; the other units keep theirs, with paths relative to the output folder.
    #[test]
    fn a_unit_with_an_unknown_program_has_no_programs() {
        let sha = "cd".repeat(32);
        let listed = vec![
            ("a".to_string(), ProgramKind::Test, "/o/x/a-1".to_string()),
            ("a".to_string(), ProgramKind::Bin, "/o/x/a".to_string()),
            ("b".to_string(), ProgramKind::Test, "/else/b-1".to_string()),
            ("c".to_string(), ProgramKind::Test, "/o/x/c-1".to_string()),
            ("d".to_string(), ProgramKind::Test, "/o/x/d-1".to_string()),
        ];
        let hashes: BTreeMap<String, String> = [
            ("/o/x/a-1".to_string(), sha.clone()),
            ("/else/b-1".to_string(), sha.clone()),
            ("/o/x/d-1".to_string(), sha.clone()),
        ]
        .into();
        let (programs, no_key) = digests(&listed, &hashes, "/o/x");
        assert_eq!(
            programs,
            vec![ProgramDigest {
                unit: "d".into(),
                kind: ProgramKind::Test,
                path: "d-1".into(),
                sha256: sha.clone(),
            }]
        );
        assert_eq!(
            no_key,
            vec![
                ("a".to_string(), Unkeyed::ProgramUnknown("/o/x/a".into())),
                ("b".to_string(), Unkeyed::ProgramUnknown("/else/b-1".into())),
                ("c".to_string(), Unkeyed::ProgramUnknown("/o/x/c-1".into())),
            ]
        );
    }
}

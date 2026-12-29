//! `compiles = "WORD"` on a stage (`docs/guide/job-packs.md`, "Stop at a compile error"): stages of one check with the same
//! word compile the same code for the same platform. Pure: the pack's entries in, the pack's entries out.

use forseti::Canon;

use crate::jobs::{Cx, Entry, LintError};

/// Takes `compiles` out of every stage's entry into its typed field: it is not in the stage's key. A refusal names the
/// stage's line.
pub(crate) fn take(cx: &mut Cx, stages: &mut [Entry]) {
    for s in stages.iter_mut() {
        let Some(word) = s.raw.get("compiles").cloned() else {
            continue;
        };
        if let Canon::Plist(kv) = &mut s.raw {
            kv.retain(|(k, _)| k != "compiles");
        }
        match word {
            Canon::Str(w) if !w.is_empty() => s.compiles = w,
            _ => cx.errs.push(LintError {
                file: cx.file.to_string(),
                line: s.line,
                msg: format!("`compiles` in `{}` is a word that is not empty", s.name),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::jobs;

    fn pack(line: &str) -> Result<jobs::JobPack, Vec<jobs::LintError>> {
        let text = format!(
            "jobs = 1\nproject = \"t\"\n\n[[stage]]\nname = \"lint\"\nrun = [\"true\"]\n{line}\n"
        );
        jobs::load(&text, jobs::FILE)
    }

    // [D] pure: `compiles` is no part of a stage's key: the entry with it is the entry without it
    #[test]
    fn the_word_is_not_in_the_key() {
        let (with, without) = (pack("compiles = \"linux\"").unwrap(), pack("").unwrap());
        assert_eq!(with.stages[0].compiles, "linux");
        assert_eq!(without.stages[0].compiles, "");
        assert_eq!(
            with.resolve("lint").unwrap(),
            without.resolve("lint").unwrap()
        );
    }

    // [D] pure: a value that is no word is refused at the stage's line
    #[test]
    fn a_value_that_is_no_word_is_refused() {
        for line in ["compiles = 1", "compiles = \"\""] {
            let errs = pack(line).unwrap_err();
            assert!(
                errs.iter()
                    .any(|e| e.line == 4 && e.msg.contains("`compiles` in `lint` is a word")),
                "{line}: {errs:?}"
            );
        }
    }
}

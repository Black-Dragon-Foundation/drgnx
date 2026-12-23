//! The rules of the keys `trace` and `facts` (recorded keys). Recorded keys are off until after v1: an entry with
//! `trace = true` is refused, not its pack.

use forseti::Canon;

use super::refusal::{Of, Refusal};
use super::{Cx, DECLARED_KEYS, JobPack, LintError, leaves, needs_version, str_of_canon};

impl JobPack {
    /// `trace` and `facts` need format 2, and the facts are known words. With recorded keys off (ON is false) an entry with
    /// `trace = true` is refused, and no other rule of a traced one counts. With them on: a timing stage is never traced; a
    /// traced stage has a preset with a `[trace]` table (a project preset is not read here: the caller sets those after the
    /// load), no declared key and no gate `max-age`.
    pub(super) fn check_trace(&self, cx: &mut Cx, on: bool) {
        for (e, is_stage) in self
            .stages
            .iter()
            .map(|e| (e, true))
            .chain(self.artifacts.iter().map(|e| (e, false)))
        {
            let Ok(merged) = self.merged(&e.name) else {
                continue;
            };
            let error = |msg: String| LintError {
                file: cx.file.to_string(),
                line: e.line,
                msg,
            };
            let mut bad = |msg: String| cx.errs.push(error(msg));
            for key in ["trace", "facts"] {
                if merged.get(key).is_some() && self.version < 2 {
                    bad(needs_version(key, 2));
                }
            }
            let mut words = vec![];
            if let Some(f) = merged.get("facts") {
                leaves(f, &mut words);
            }
            for w in words {
                if forseti::recorded::Fact::from_word(w).is_none() {
                    bad(format!(
                        "no fact \"{w}\" (the facts are {})",
                        forseti::recorded::Fact::WORDS.join(", ")
                    ));
                }
            }
            if !matches!(merged.get("trace"), Some(Canon::Bool(true))) {
                continue;
            }
            if !on {
                cx.refusals.push(Refusal {
                    of: Some(Of::Entry(e.name.clone())),
                    error: error(format!(
                        "`{}`: recorded keys are off until after v1: remove `trace = true`",
                        e.name
                    )),
                });
                continue;
            }
            if str_of_canon(&merged, "lane") == Some("timing") {
                bad("a timing stage is never traced: the recorder's cost is in its numbers".into());
            }
            let table = e
                .preset
                .as_deref()
                .and_then(|n| crate::preset::builtin(n).map(|p| p.trace.is_some()));
            if is_stage && (e.preset.is_none() || table == Some(false)) {
                bad(format!(
                    "`{}` is traced: its preset needs a `[trace]` table (the `cargo` preset has one)",
                    e.name
                ));
            }
            // the keys of a traced stage are what each unit read: a declared key has no use there
            if is_stage {
                for key in DECLARED_KEYS {
                    if merged.get(key).is_some() {
                        bad(format!(
                            "`{key}` has no use on a traced stage: its keys are the files that each unit read"
                        ));
                    }
                }
                if let Some(g) = &self.gate
                    && g.max_age.iter().any(|(s, _)| *s == e.name)
                {
                    bad(format!(
                        "`max-age` of `{}`: a traced stage's record holds until a file that it read changes; remove it",
                        e.name
                    ));
                }
            }
        }
    }
}

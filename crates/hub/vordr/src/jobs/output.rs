//! The rules of the stage keys of unit keys (`keys`, `build`, `view-extra`, `view-extra-all`, `view-git`): a stage with
//! `keys = "output"` has an exact key (the build's programs and the unit's view), so a declared key has no use on it; a
//! stage with `keys = "declared"` has no view to set.

use forseti::Canon;
use toml_edit::TableLike;

use super::{Cx, DECLARED_KEYS, JobPack, LintError, str_of_canon};

/// The keys that only an output-keyed stage uses.
const OUTPUT_ONLY: &[&str] = &["build", "view-extra", "view-extra-all", "view-git"];

/// Reads TEXT (FILE's content): the pack, or every refusal with its line. A stage with `keys = "output"` is refused: output
/// keys are off until after v1.
pub fn load(text: &str, file: &str) -> Result<JobPack, Vec<LintError>> {
    super::read(text, file, false)
}

/// [`load`] for the tests of output keys and recorded keys alone: a stage may have `keys = "output"` or `trace = true`. No
/// product path calls it.
pub fn load_with_output_keys(text: &str, file: &str) -> Result<JobPack, Vec<LintError>> {
    super::read(text, file, true)
}

impl JobPack {
    /// The rules of the stage keys of unit keys: `keys` is `declared` (the default) or `output`; an output-keyed stage has
    /// a `build`, a preset with a `[unit-keys]` table (a project preset is not read here: the caller sets those after the
    /// load) and none of the declared keys, `trace` or a gate `max-age`; a declared stage has no view key. A split stage with
    /// no preset lists its own units (with a preset, [`JobPack::resolve`] reads what lists them, the project's preset too).
    pub(super) fn check_output(&self, cx: &mut Cx, output_keys: bool) {
        for e in &self.stages {
            let Ok(merged) = self.merged(&e.name) else {
                continue;
            };
            let mut bad = |msg: String| {
                cx.errs.push(LintError {
                    file: cx.file.to_string(),
                    line: e.line,
                    msg,
                })
            };
            // what a red run may record is the pack's claim, so a word that is no claim is refused, not read as `false`
            if !matches!(merged.get("keep-going"), None | Some(Canon::Bool(_))) {
                bad(format!("`keep-going` in `{}` is `true` or `false`", e.name));
            }
            if e.preset.is_none()
                && str_of_canon(&merged, "split") == Some("units")
                && let Err(why) = crate::preset::split_units(&e.name, merged.get("units"), None)
            {
                bad(why);
            }
            let output = match str_of_canon(&merged, "keys") {
                None | Some("declared") => false,
                Some("output") => true,
                Some(other) => {
                    bad(format!(
                        "`keys` is \"declared\" or \"output\", not `{other}`"
                    ));
                    continue;
                }
            };
            if output && !output_keys {
                bad(format!(
                    "`{}`: output keys are off until after v1: remove `keys = \"output\"`",
                    e.name
                ));
                continue;
            }
            if !output {
                for key in OUTPUT_ONLY {
                    if merged.get(key).is_some() && !output_keys {
                        bad(format!(
                            "`{key}` is only for a stage with `keys = \"output\"`, and output keys are off until after v1: remove it"
                        ));
                    } else if merged.get(key).is_some() {
                        bad(format!(
                            "`{key}` has no use on a stage with `keys = \"declared\"` (the default): set `keys = \"output\"`"
                        ));
                    }
                }
                continue;
            }
            for key in DECLARED_KEYS {
                if merged.get(key).is_some() {
                    bad(format!(
                        "`{key}` has no use on a stage with `keys = \"output\"`: its key is the build's programs and the unit's view"
                    ));
                }
            }
            if matches!(merged.get("trace"), Some(Canon::Bool(true))) {
                bad("`trace` has no use on a stage with `keys = \"output\"`: its key is the build's programs and the unit's view".into());
            }
            if let Some(g) = &self.gate
                && g.max_age.iter().any(|(s, _)| *s == e.name)
            {
                bad(format!(
                    "`max-age` of `{}`: a stage with `keys = \"output\"` has an exact key, so its record has no age limit; remove it",
                    e.name
                ));
            }
            if str_of_canon(&merged, "lane") == Some("timing") {
                bad(
                    "a timing stage has no `keys = \"output\"`: the view's cost is in its numbers"
                        .into(),
                );
            }
            if merged.get("build").is_none() {
                bad(format!(
                    "`{}` has `keys = \"output\"`: it needs a `build` command (phase A of the job, before the programs are hashed)",
                    e.name
                ));
            }
            let table = e
                .preset
                .as_deref()
                .and_then(|n| crate::preset::builtin(n).map(|p| p.unit_keys.is_some()));
            if e.preset.is_none() || table == Some(false) {
                bad(format!(
                    "`{}` has `keys = \"output\"`: its preset needs a `[unit-keys]` table",
                    e.name
                ));
            }
        }
    }
}

/// The old key `outputs-mode` of the entry NAME in T: its mode, with one line that says what replaces it.
pub(super) fn mode(cx: &mut Cx, t: &dyn TableLike, name: &str) -> forseti::OutputsMode {
    let Some((key, m)) = t.get_key_value("outputs-mode") else {
        return forseti::OutputsMode::Keep;
    };
    let span = key.span();
    cx.note(
        span.clone(),
        format!(
            "`outputs-mode` of `{name}` is an old key, and the next version refuses it: the runners keep the results of \
             builds now, not a pool of folders. A stage names the build it starts from in its place \
             (`outputs-from = \"STAGE\"`); from an artifact, remove it"
        ),
    );
    m.as_str()
        .and_then(forseti::OutputsMode::from_word)
        .unwrap_or_else(|| {
            cx.err(span, "`outputs-mode` is `keep` or `scratch`");
            forseti::OutputsMode::Keep
        })
}

//! What a Mac stage is for the hub: what it needs of its machine (the same for `jobs run` and for a check), what it is
//! refused before it starts, and what its pass key says of the Mac.

use sleipnir::artifact::image::TreeFiles;
use vordr::jobs::{Entry, JobPack};

use super::{Canon, Word, expand, str_of};

/// What a Mac job needs of its machine: the Command Line Tools, a `brew:` feature for each of `runners.mac-tools` and a
/// `tool:` feature for each of `runners.mac-toolchains` (TOOLS and TOOLCHAINS, the settings' values).
pub fn mac_features(
    tools: Option<serde_json::Value>,
    toolchains: Option<serde_json::Value>,
) -> Vec<String> {
    let list = |v: Option<serde_json::Value>| {
        v.and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
            .unwrap_or_default()
    };
    let brew = list(tools).into_iter().map(|t| format!("brew:{t}"));
    let tool = list(toolchains).into_iter().map(|t| format!("tool:{t}"));
    std::iter::once("xcode-clt".to_string())
        .chain(brew)
        .chain(tool)
        .collect()
}

/// Whether a check of WORDS over PACK (none: its default pipeline) has a stage for a Mac. A word or a stage that does
/// not resolve has none here: the plan itself refuses it.
pub fn asks_mac(pack: &JobPack, words: &[Word]) -> bool {
    let default = pack.default_pipeline.as_deref().map(super::parse_word);
    let words = match words {
        [] => default.as_slice(),
        w => w,
    };
    expand(pack, words).is_ok_and(|all| {
        all.iter().any(|w| {
            pack.resolved(&w.stage)
                .is_ok_and(|s| str_of(&s.entry, "os").as_deref() == Some("macos"))
        })
    })
}

/// A Mac gives a job no container, mount or git dir. A field of the stage that needs one, or whose absence could change
/// what a pass means, refuses the stage; what else a Mac does not do is a line in the job's log
/// (`sleipnir::darwin::stage`).
pub(super) fn refuse_on_mac(stage: &str, canon: &Canon, e: &Entry) -> villa::Result<()> {
    let field = [
        ("git", str_of(canon, "git").is_some()),
        ("inputs", !e.inputs.is_empty()),
        ("uses", !e.uses.is_empty()),
        (
            "outputs-mode",
            e.outputs_mode == forseti::OutputsMode::Scratch,
        ),
    ]
    .into_iter()
    .find_map(|(field, named)| named.then_some(field));
    match field {
        Some(field) => Err(villa::Error::invalid(format!(
            "the stage `{stage}` names `os = \"macos\"` and `{field}`: a Mac runner does not do this; remove one of the two"
        ))),
        None => Ok(()),
    }
}

/// A Mac stage that names no toolchain while the tree pins one would run whatever `cargo` or `node` the Mac happens to
/// have, or none: refused before it starts. FEATURES: what the stage asks of its Mac.
pub(super) fn refuse_unnamed_pin(
    b: &saman::Blocking,
    stage: &str,
    features: &[String],
    listing: &[(String, String)],
    tree: &dyn TreeFiles,
) -> villa::Result<()> {
    let named = |lang: &str| features.iter().any(|f| f.starts_with(lang));
    let held = |file: &str| listing.iter().any(|(p, _)| p == file);
    let tools_of = |file: &str| {
        held(file)
            && tree
                .text(b, file)
                .is_some_and(|t| t.lines().any(|l| l.trim() == "[tools]"))
    };
    let pinned = ["rust-toolchain.toml", "rust-toolchain"]
        .into_iter()
        .find(|f| held(f) && !named("tool:rust@"))
        .or_else(|| {
            let mise = ["mise.toml", ".mise.toml"]
                .into_iter()
                .find(|f| tools_of(f));
            mise.or_else(|| Some(".tool-versions").filter(|f| held(f)))
                .filter(|_| !named("tool:"))
        });
    match pinned {
        Some(file) => Err(villa::Error::invalid(format!(
            "the stage `{stage}` runs on a Mac and `{file}` pins a toolchain that `runners.mac-toolchains` does not name: \
             name it in the project's settings (`runners.mac-toolchains`, as `rust@1.95`), then run `ratatoskr runner \
             check NAME` for the Mac"
        ))),
        None => Ok(()),
    }
}

/// The part of a Mac stage's pass key that says which Mac ran it: the Macs' identity MAC_ID (none: no pass is recorded)
/// and what the stage asked of them, so that another pin is another pass.
pub(super) fn env_stamp(mac_id: Option<&str>, features: &[String]) -> String {
    mac_id
        .map(|id| format!("macos {id} {}", features.join(" ")))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree of files with their texts.
    struct Tree(Vec<(&'static str, &'static str)>);

    impl TreeFiles for Tree {
        fn sha256(&self, _b: &saman::Blocking, _path: &str) -> Option<String> {
            None
        }
        fn text(&self, _b: &saman::Blocking, path: &str) -> Option<String> {
            let found = self.0.iter().find(|(p, _)| *p == path);
            found.map(|(_, t)| t.to_string())
        }
        fn is_dir(&self, _path: &str) -> bool {
            false
        }
        fn files_under(&self, _dir: &str) -> Vec<String> {
            vec![]
        }
    }

    // [D] pure (the Mac's Rust project row): a tree that pins a toolchain the settings do not name is refused before the
    // stage starts, naming the file; a named one, and a mise file with no tools, pass
    #[test]
    fn a_mac_stage_with_a_pin_the_settings_do_not_name_is_refused() {
        saman::entry(|b| {
            let asked = |files: Vec<(&'static str, &'static str)>, named: &[&str]| {
                let listing: Vec<_> = files
                    .iter()
                    .map(|(p, _)| (p.to_string(), "b".into()))
                    .collect();
                let named: Vec<String> = named.iter().map(|s| s.to_string()).collect();
                refuse_unnamed_pin(b, "test", &named, &listing, &Tree(files))
                    .err()
                    .map(|e| e.message().to_string())
            };
            for (file, text) in [
                ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.95\"\n"),
                ("mise.toml", "[tools]\nnode = \"22\"\n"),
                (".tool-versions", "nodejs 22\n"),
            ] {
                let why = asked(vec![(file, text)], &["xcode-clt"]).unwrap_or_default();
                assert!(
                    why.contains(file) && why.contains("runners.mac-toolchains"),
                    "{why}"
                );
            }
            let rust = vec![("rust-toolchain", "1.95\n")];
            assert!(asked(rust.clone(), &["tool:node@22"]).is_some());
            assert_eq!(asked(rust, &["tool:rust@1.95"]), None);
            assert_eq!(asked(vec![("mise.toml", "[env]\nA = \"1\"\n")], &[]), None);
        })
        .unwrap();
    }
}

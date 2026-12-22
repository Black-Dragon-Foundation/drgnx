//! Unit keys: the identity of an output-keyed stage and its fixed part.

use super::*;
use crate::unitkey::ViewPath;

fn output(cfg: OutputCfg) -> StageId {
    StageId {
        output: Some(Box::new(cfg)),
        ..id()
    }
}

fn kernel() -> OutputCfg {
    OutputCfg {
        facts: vec![Fact::Kernel],
        ..OutputCfg::default()
    }
}

fn facts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

// [D] pure: an output-keyed stage is another stage than a declared one, and each view setting is in its identity, so
// records of the kinds never mix
#[test]
fn an_output_stage_has_its_own_digest() {
    let base = output(kernel());
    assert_ne!(id().digest(), base.digest());
    let edits = [
        OutputCfg {
            stage_files: vec![".cargo/config.toml".into()],
            ..kernel()
        },
        OutputCfg {
            extra_all: vec![ViewPath::Tree("data".into())],
            ..kernel()
        },
        OutputCfg {
            extra: vec![("x".into(), vec![ViewPath::Output("target/debug/h".into())])],
            ..kernel()
        },
        OutputCfg {
            git: vec!["x".into()],
            ..kernel()
        },
        OutputCfg::default(),
    ];
    for e in edits {
        assert_ne!(output(e.clone()).digest(), base.digest(), "{e:?}");
    }
    assert_eq!(output(kernel()).digest(), base.digest());
}

// [D] pure: an output-keyed stage has a fixed part with the facts it names and no recorder fields; a declared stage has
// none
#[test]
fn the_fixed_part_of_an_output_stage_has_no_recorder_fields() {
    let stage = output(kernel());
    assert_eq!(id().fixed_part(&facts(&[("kernel", "6.1")])), None);
    let part = |f: &[(&str, &str)]| stage.fixed_part(&facts(f));
    assert!(part(&[("kernel", "6.1")]).is_some());
    assert_ne!(part(&[("kernel", "6.1")]), part(&[("kernel", "6.2")]));
    assert_eq!(
        part(&[("kernel", "6.1")]),
        part(&[("kernel", "6.1"), ("recorder", "r2"), ("gpu", "g")])
    );
    assert_eq!(part(&[]), None, "a named fact the machine could not say");
}

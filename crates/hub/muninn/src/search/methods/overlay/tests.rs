use super::lag_line;
use hrafn::aside::{Asides, Body};
use hrafn::files::Caller;
use std::sync::Arc;

fn asides(paths: &[String]) -> Asides {
    let root = tempfile::tempdir().unwrap();
    let overlay = paths
        .iter()
        .map(|p| (p.clone(), Body::Text(Arc::from(b"x".as_slice()))))
        .collect();
    saman::entry(|b| {
        Asides::of(
            b,
            root.path(),
            Caller::Agent,
            overlay,
            Vec::new(),
            &|_, _| true,
        )
    })
    .unwrap()
}

/// A ranked answer for a caller with changed texts names the files it did not rank, as a count and the names (at most ten),
/// never as a silent gap; with none it adds nothing.
#[test]
fn the_lag_line_names_the_files_that_a_ranked_answer_did_not_rank() {
    assert_eq!(lag_line(&Asides::default()), "");
    assert_eq!(
        lag_line(&asides(&["src/a.rs".to_owned()])),
        "; 1 changed file not ranked (the index has their old text; search exact or symbols): src/a.rs"
    );
    let many: Vec<String> = (10..22).map(|i| format!("f{i}.rs")).collect();
    let line = lag_line(&asides(&many));
    assert!(line.starts_with("; 12 changed files not ranked"), "{line}");
    assert!(
        line.contains("f19.rs") && !line.contains("f20.rs"),
        "{line}"
    );
    assert!(line.ends_with(", and 2 more"), "{line}");
}

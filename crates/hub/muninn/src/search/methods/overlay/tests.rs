use super::super::engine::tests::repo;
use super::super::kit_tests::{FakeHost, rig};
use super::super::{Hub, w};
use super::{EDITOR_WAIT, editor_texts, lag_line};
use crate::host::EditorTexts;
use hrafn::aside::{Asides, Body};
use hrafn::files::Caller;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

/// The answer of HOST's hub to a text query for the one line of the repository ROOT, and its outline of that file.
async fn asked(hub: &Hub, host: &Arc<FakeHost>, root: &Path) -> (w::QueryAnswer, w::OutlineAnswer) {
    let text = root.parent().unwrap().to_string_lossy();
    let q = json!({"root": root, "text": text, "mode": "text", "scope": "all"});
    let o = json!({"root": root, "path": "a.txt"});
    (
        hub.query(&**host, &serde_json::from_value(q).unwrap())
            .await
            .unwrap(),
        hub.outline(&**host, serde_json::from_value(o).unwrap())
            .await
            .unwrap(),
    )
}

fn whys(view: &w::QueryView) -> Vec<&str> {
    view.lags.iter().map(|l| l.why.as_str()).collect()
}

/// The editor's unsaved text cannot be read: each answer still comes, from the saved text, and says so. It is not complete,
/// and it does not repeat the error, which names a file that the deny-list can keep out. With texts of no known file the
/// answer stays exact and tells their number.
#[test]
fn an_answer_says_what_it_could_not_read_of_the_editor() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let (hub, host, _runtime, _kept) = rig(dir.path()).await;
            let root = repo(b, dir.path());
            let (before, outline) = asked(&hub, &host, &root).await;
            assert!(before.complete && before.exact.len() == 1, "{before:?}");
            assert_eq!(whys(&before.view), Vec::<&str>::new());
            let parses = whys(&outline.fresh.view).len();

            *saman::lock(&host.editor) = Ok(EditorTexts {
                texts: Vec::new(),
                unplaced: vec![7, 9],
            });
            let (told, outline) = asked(&hub, &host, &root).await;
            assert_eq!((told.view.unplaced, told.complete), (2, true), "{told:?}");
            assert_eq!(whys(&told.view), Vec::<&str>::new());
            assert_eq!(outline.fresh.view.unplaced, 2);
            assert_eq!(whys(&outline.fresh.view).len(), parses);

            *saman::lock(&host.editor) = Err("/r/kept-out.txt: a record is set aside".to_owned());
            let (unread, outline) = asked(&hub, &host, &root).await;
            assert_eq!(unread.exact, before.exact);
            assert_eq!(whys(&unread.view), ["editor-unread"]);
            assert!(!unread.complete, "{unread:?}");
            assert!(
                whys(&outline.fresh.view).contains(&"editor-unread"),
                "{outline:?}"
            );
            for answer in [json!(unread).to_string(), json!(outline).to_string()] {
                assert!(!answer.contains("kept-out"), "{answer}");
            }
            hub.close_projects().await;
            host.end().await;
        })
    })
    .unwrap();
}

/// A read of the editor's texts that does not end holds no query for longer than its limit.
#[test]
fn a_query_waits_for_the_editors_texts_no_longer_than_its_limit() {
    crate::clock::on_virtual(async {
        let asked = crate::clock::spawn("test:editor", async {
            editor_texts(std::future::pending()).await.is_none()
        });
        crate::clock::advance(EDITOR_WAIT - std::time::Duration::from_millis(1)).await;
        assert!(!asked.is_finished(), "the limit is not over");
        crate::clock::advance(std::time::Duration::from_millis(1)).await;
        assert!(asked.is_finished(), "the limit is over");
        assert!(asked.await.unwrap(), "no texts");
    });
}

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

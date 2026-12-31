//! What the views of these pictures do, on the same made-up data.

use super::*;

/// Every word that the views of APP show.
fn words(app: &mut App) -> String {
    let roots: Vec<_> = {
        let docs = app.docs.documents();
        let ids = docs.instances();
        ids.into_iter().filter_map(|i| docs.root(i)).collect()
    };
    let mut all = String::new();
    for root in roots {
        all.push_str(&app.docs.docs().text(&mut app.engine, root));
        all.push('\n');
    }
    all
}

/// A letter on a page stays with the page, and a link opens only by a click: one whose words name another host than
/// it goes to, by the second one.
#[test]
fn a_page_takes_the_keys_and_asks_before_a_link_that_names_another_host() {
    saman::entry(|b| {
        let theme = crate::scene::theme_named("dark").unwrap();
        let mut app = App::new(b).unwrap();
        app.add_window(WINDOW, (1280, 800), 120);
        made::state(b, &mut app, "markdown-page").unwrap();
        draw(b, &mut app, &theme, "markdown-page").unwrap();
        app.keep_outside();
        let rows = app.page_lines(WINDOW);
        let docs = app.docs.docs();
        let focus = docs
            .focused(WINDOW)
            .and_then(|b| docs.tag(b))
            .map(str::to_owned);
        let letter = app.page_key(WINDOW, lykill::KeyEvent::ch('z'));
        assert!(
            letter.is_some(),
            "the letter went past the page: the keys are at {focus:?}, the rows are {rows:?}"
        );
        app.page_link(WINDOW, "the site", "https://a.example/x");
        assert_eq!(app.asked_outside(), ["https://a.example/x"]);
        app.page_link(WINDOW, "https://a.example", "https://b.example/");
        assert_eq!(app.asked_outside().len(), 1, "it opened at once");
        app.page_link(WINDOW, "https://a.example", "https://b.example/");
        assert_eq!(app.asked_outside().len(), 2);
    })
    .unwrap();
}

#[test]
fn a_view_with_rows_draws_them() {
    saman::entry(|b| {
        let theme = crate::scene::theme_named("dark").unwrap();
        for (scene, row) in [
            ("work-tree", "Keep each request until its reply is sent"),
            ("work-board", "Keep each request until its reply is sent"),
            ("cards-tab", "builder says that the guide is written"),
        ] {
            let mut app = App::new(b).unwrap();
            app.add_window(WINDOW, (1280, 800), 120);
            made::state(b, &mut app, scene).unwrap();
            draw(b, &mut app, &theme, scene).unwrap();
            let drawn = words(&mut app);
            assert!(drawn.contains(row), "{scene}: {drawn}");
        }
    })
    .unwrap();
}

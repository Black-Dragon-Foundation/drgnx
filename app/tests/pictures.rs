//! The pictures of a Markdown page (docs/guide/markdown.md, "Pictures"). test-pattern: the `App` of `pieces.rs` on the
//! stub hub, which says what is private, with real files; the page is opened with its command.

use drgnx::frame::App;
use serde_json::json;
use std::path::Path;

use crate::common;
use crate::pane::until_app;
use crate::pieces::stored;

const PAGE: &str = "![in](pic.png)\n\n![out](../out.png)\n\n![web](https://x.test/b.png)\n";

/// A PNG file of two pixels side by side.
fn two_pixels(b: &saman::Blocking, at: &Path) {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, 2, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[255, 0, 0, 0, 255, 0]).unwrap();
    }
    eitri::fs::write(b, at, out).unwrap();
}

/// The page of [`PAGE`], with the hub's word WORD on each file, after its pictures say what IN and OUT they are.
fn shows(word: &str, inside: &str) {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (stub, mut app) = stored(b, &rt, dir.path(), ("a.md", PAGE));
        stub.answer("files/private", json!({ "files": [word, word] }));
        two_pixels(b, &dir.path().join("proj").join("pic.png"));
        two_pixels(b, &dir.path().join("out.png"));
        app.press(1, "view.as-page", None);
        let want = [
            ("../out.png", "This picture is outside the project."),
            ("pic.png", inside),
        ]
        .map(|(to, said)| (to.to_owned(), said.to_owned()));
        until_app(b, &rt, &mut app, |app: &mut App| {
            common::turn(app, b, 1);
            common::draw(app, b, 1);
            app.page_pictures(1) == want
        });
        drop((stub, app, rt));
    })
    .unwrap();
}

#[test]
fn a_picture_of_the_project_is_drawn_and_one_outside_it_is_not_read() {
    shows("normal", "2x1");
}

#[test]
fn a_private_picture_is_not_read() {
    shows("ignored", "This file is private.");
}

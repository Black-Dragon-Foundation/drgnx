//! The pictures of a Markdown page (docs/guide/markdown.md, "Pictures"). test-pattern: the `App` of `pieces.rs` on the
//! stub hub, which says what is private, with real files; the page is opened with its command.

use drgnx::frame::App;
use serde_json::json;
use std::path::Path;

use crate::common;
use crate::explorer::{Wire, until, woken};
use crate::pane::until_app;
use crate::pieces::stored;

const PAGE: &str = "![in](pic.png)\n\n![out](../out.png)\n\n![web](https://x.test/b.png)\n";
const ONE: &str = "![in](pic.png)\n";

/// A PNG file of WIDE by HIGH pixels; with no PIXELS, its header only.
fn png_file(wide: u32, high: u32, pixels: bool) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, wide, high);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        if pixels {
            let data = vec![128; (wide * high * 3) as usize];
            writer.write_image_data(&data).unwrap();
        }
    }
    out
}

/// A PNG file of WIDE by HIGH black and white pixels, whole: it takes little room, and it has more pixels than a page
/// shows.
fn big_png(wide: u32, high: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, wide, high);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::One);
        let mut writer = encoder.write_header().unwrap();
        let data = vec![0; (wide.div_ceil(8) * high) as usize];
        writer.write_image_data(&data).unwrap();
    }
    out
}

fn put(b: &saman::Blocking, dir: &Path, name: &str, bytes: Vec<u8>) {
    eitri::fs::write(b, dir.join(name), bytes).unwrap();
}

/// Runs TEST on an editor with the page TEXT in a project that has the picture `pic.png` of 2 by 1; the hub's word on
/// each file is WORD. TEST gets the stub and the folder that holds the project `proj`.
fn with_page(
    text: &str,
    word: &str,
    test: impl FnOnce(&saman::Blocking, &saman::Executor, &Path, &mut Wire, &mut App),
) {
    saman::entry(|b| {
        let rt = saman::Executor::new(2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (mut stub, mut app) = stored(b, &rt, dir.path(), ("a.md", text));
        stub.answer("files/private", json!({ "files": [word, word] }));
        put(b, &dir.path().join("proj"), "pic.png", png_file(2, 1, true));
        test(b, &rt, dir.path(), &mut stub, &mut app);
        drop((stub, app, rt));
    })
    .unwrap();
}

/// Turns and draws until each picture of the page says WANT: its target, and its size or why not.
fn until_pictures(b: &saman::Blocking, rt: &saman::Executor, app: &mut App, want: &[(&str, &str)]) {
    let want: Vec<(String, String)> = want
        .iter()
        .map(|(to, said)| ((*to).to_owned(), (*said).to_owned()))
        .collect();
    until_app(b, rt, app, |app: &mut App| {
        common::turn(app, b, 1);
        common::draw(app, b, 1);
        app.page_pictures(1) == want
    });
}

/// Whether a request that the stub got names TEXT.
fn asked_about(stub: &mut Wire, text: &str) -> bool {
    let mut found = false;
    while let Some(request) = stub.try_next() {
        found |= request.to_string().contains(text);
    }
    found
}

#[test]
fn a_picture_of_the_project_is_drawn_and_one_outside_it_or_on_the_web_is_not_read() {
    with_page(PAGE, "normal", |b, rt, dir, stub, app| {
        put(b, dir, "out.png", png_file(2, 1, true));
        app.press(1, "view.as-page", None);
        let want = [
            ("../out.png", "This picture is outside the project."),
            ("pic.png", "2x1"),
        ];
        until_pictures(b, rt, app, &want);
        assert!(!asked_about(stub, "x.test"), "the web address");
    });
}

#[test]
fn a_private_picture_is_not_read() {
    with_page(ONE, "ignored", |b, rt, _, _, app| {
        app.press(1, "view.as-page", None);
        until_pictures(b, rt, app, &[("pic.png", "This file is private.")]);
    });
}

#[test]
fn a_file_over_a_limit_or_broken_says_why() {
    let text = "![a](broken.png)\n\n![b](large.png)\n\n![c](wide.png)\n";
    with_page(text, "normal", |b, rt, dir, _, app| {
        let proj = dir.join("proj");
        let mut broken = png_file(2, 1, false);
        broken.truncate(12);
        put(b, &proj, "broken.png", broken);
        put(b, &proj, "large.png", vec![0; (32 << 20) + 1]);
        put(b, &proj, "wide.png", big_png(8_000, 6_000));
        app.press(1, "view.as-page", None);
        let want = [
            ("broken.png", "The file is broken."),
            ("large.png", "The file is larger than 32 MB."),
            ("wide.png", "The picture has too many pixels."),
        ];
        until_pictures(b, rt, app, &want);
    });
}

#[test]
fn a_picture_that_changes_is_shown_again() {
    with_page(ONE, "normal", |b, rt, dir, stub, app| {
        app.press(1, "view.as-page", None);
        until_pictures(b, rt, app, &[("pic.png", "2x1")]);
        while stub.try_next().is_some() {}
        let new = png_file(4, 2, true);
        put(b, &dir.join("proj"), "pic.png", new.clone());
        let on_disk = eitri::fs::metadata(b, dir.join("proj").join("pic.png")).unwrap();
        // each step of the change is kept, so that a failure says which one did not come
        let mut steps = vec![format!("written: {} of {} bytes", on_disk.len(), new.len())];
        let want = vec![("pic.png".to_owned(), "4x2".to_owned())];
        let mut last = app.page_pictures(1);
        steps.push(format!("before: {last:?}"));
        let begun = stund::Instant::now();
        while last != want && begun.elapsed() < std::time::Duration::from_secs(10) {
            let wait = std::time::Duration::from_millis(100);
            let woke = rt.drive(stund::timeout(wait, woken(app))).is_ok();
            let (_, told) = app.poll_hub_told(b).unwrap();
            common::turn(app, b, 1);
            common::draw(app, b, 1);
            let at = begun.elapsed().as_millis();
            if woke {
                steps.push(format!("{at} ms: woken, {told:?}"));
            }
            while let Some(request) = stub.try_next() {
                if request.to_string().contains("pic.png") {
                    steps.push(format!(
                        "{at} ms: the hub is asked about pic.png (a new read)"
                    ));
                }
            }
            let now = app.page_pictures(1);
            if now != last {
                steps.push(format!("{at} ms: the page shows {now:?}"));
                last = now;
            }
        }
        assert_eq!(last, want, "{steps:#?}");
    });
}

#[test]
fn a_picture_is_not_read_while_the_hub_is_away_and_is_asked_for_again() {
    with_page(ONE, "normal", |b, rt, _, stub, app| {
        stub.hold("files/private");
        app.press(1, "view.as-page", None);
        for _ in 0..2 {
            common::turn(app, b, 1);
            common::draw(app, b, 1);
        }
        // the hub does not answer, so no answer wakes the app: the stub waits for the question
        rt.block_on(async {
            while !until(stub, "files/private")
                .await
                .to_string()
                .contains("pic.png")
            {}
        });
        let unread = vec![("pic.png".to_owned(), String::new())];
        assert_eq!(app.page_pictures(1), unread);
        stub.drop_connection();
        stub.answer("files/private", json!({ "files": ["normal", "normal"] }));
        until_pictures(b, rt, app, &[("pic.png", "2x1")]);
    });
}

#[test]
fn the_pixels_of_a_picture_out_of_view_are_given_back() {
    let text = format!("![in](pic.png)\n\n{}", "A line.\n\n".repeat(200));
    with_page(&text, "normal", |b, rt, _, _, app| {
        app.press(1, "view.as-page", None);
        until_pictures(b, rt, app, &[("pic.png", "2x1")]);
        common::wheel(app, b, 1, (720.0, 450.0), 100_000.0, 0);
        until_pictures(b, rt, app, &[("pic.png", "")]);
        common::wheel(app, b, 1, (720.0, 450.0), -100_000.0, 0);
        until_pictures(b, rt, app, &[("pic.png", "2x1")]);
    });
}

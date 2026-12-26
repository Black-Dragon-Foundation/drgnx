//! `drgnx scene`: every look scene renders at scale 1 and 2, as a PNG of the right size and a facts file with the
//! cards' rectangles. test-pattern: one table row per scene and scale.

use drgnx::Args;
use drgnx::scene::{SCENES, SceneArgs, render};
use std::ffi::OsString;

fn os(a: &[&str]) -> Vec<OsString> {
    a.iter().map(OsString::from).collect()
}

/// The width and height a PNG's header holds.
fn png_size(bytes: &[u8]) -> (u32, u32) {
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let be = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    (be(16), be(20))
}

#[test]
fn every_scene_renders_at_s1_and_s2() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        for (name, _) in SCENES {
            // m: the output's multiplier (the scene's own scale option)
            for m in [1u32, 2] {
                let out = dir.path().join(format!("s{m}"));
                eitri::fs::create_dir_all(b, &out).unwrap();
                let a = SceneArgs::parse(os(&[
                    "--out",
                    out.to_str().unwrap(),
                    "--scale",
                    &m.to_string(),
                    name,
                ]))
                .unwrap();
                let _code = drgnx::scene::run(b, &a).unwrap();
                let png = eitri::fs::read(b, out.join(format!("{name}.png"))).unwrap();
                assert_eq!(png_size(&png), (1440 * m, 900 * m), "{name} at {m}");
                let facts: serde_json::Value = serde_json::from_slice(
                    &eitri::fs::read(b, out.join(format!("{name}-facts.json"))).unwrap(),
                )
                .unwrap();
                assert_eq!(facts["scene"], name);
                assert_eq!(facts["scale"], m);
                assert_eq!(facts["gap"], 6 * m);
                assert_eq!(facts["radius"], 10 * m);
                let cards = facts["cards"].as_array().unwrap();
                assert_eq!(cards.len(), 3, "{facts}");
                // the cards sit in a row below the title row, a gap apart
                let m = i64::from(m);
                let g = 6 * m;
                let at = |i: usize, k: &str| cards[i][k].as_i64().unwrap();
                assert_eq!(at(0, "x"), g);
                assert_eq!(at(0, "w"), 248 * m);
                assert_eq!(at(1, "x"), at(0, "x") + at(0, "w") + g);
                assert_eq!(at(2, "x"), at(1, "x") + at(1, "w") + g);
                assert_eq!(at(2, "x") + at(2, "w") + g, 1440 * m);
                assert_eq!(at(0, "y"), 38 * m, "below the title row");
                assert_eq!(at(0, "y") + at(0, "h"), (900 - 24) * m);
            }
        }
    })
    .unwrap();
}

/// The made-up scenes say their state in the frame's text.
#[test]
fn a_start_or_explorer_scene_shows_its_state() {
    saman::entry(|b| {
        for (name, shown) in [
            ("start-ready", "Indexing runs on the GPU"),
            ("start-waiting", "Indexing waits for its engine"),
            ("start-no-gpu", "No GPU for indexing"),
            ("explorer-ready", "index idle"),
            ("explorer-at-work", "index running"),
            ("explorer-paused", "index paused"),
            ("explorer-ready", "main.rs"),
            ("explorer-ready", "docs"),
        ] {
            let text = render(b, name, 1, None).unwrap().facts["text"].to_string();
            assert!(text.contains(shown), "{name} does not say {shown}: {text}");
        }
    })
    .unwrap();
}
#[test]
fn a_scene_takes_its_theme_from_its_name_or_the_option() {
    saman::entry(|b| {
        let dark = render(b, "window-dark", 1, None).unwrap();
        let light = render(b, "window-light", 1, None).unwrap();
        let hc = render(b, "window-hc", 1, None).unwrap();
        assert_ne!(dark.px, light.px);
        assert_ne!(dark.px, hc.px);
        assert_eq!(dark.facts["theme"], "dark");
        assert_eq!(hc.facts["theme"], "high-contrast");
        // `--theme` wins over the name
        let forced = render(b, "window-dark", 1, Some("light")).unwrap();
        assert_eq!(forced.px, light.px);
    })
    .unwrap();
}

#[test]
fn the_command_line_knows_scene_and_refuses_the_rest() {
    saman::entry(|b| {
        let a = Args::parse(os(&["scene", "window-dark", "--out", "x", "--scale", "2"])).unwrap();
        let s = a.scene.unwrap();
        assert_eq!(
            (s.name.as_str(), s.scale, s.theme),
            ("window-dark", 2, None)
        );
        assert!(
            Args::parse(os(&["scene", "--out", "x"])).is_err(),
            "no name"
        );
        assert!(
            Args::parse(os(&["scene", "window-dark"])).is_err(),
            "no --out"
        );
        assert!(Args::parse(os(&["scene", "a", "--out", "x", "--scale", "3"])).is_err());
        assert!(render(b, "no-such-scene", 1, None).is_err());
    })
    .unwrap();
}

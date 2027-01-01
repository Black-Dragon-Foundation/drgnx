//! `drgnx scene`: every look scene renders at scale 1 and 2, as a PNG of the right size and a facts file with the
//! cards' rectangles. test-pattern: one table row per scene and scale, the rows shared by [`PARTS`] tests.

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

/// How many tests share the scenes: nextest runs them side by side.
const PARTS: usize = 16;

/// The scenes that part N draws: every [`PARTS`]th one, so the families, whose costs differ, are spread over the parts.
fn part(n: usize) -> impl Iterator<Item = &'static str> {
    SCENES.iter().skip(n).step_by(PARTS).map(|(name, _)| *name)
}

/// One test for each part number, and [`DRAWN`], the numbers that have a test.
macro_rules! parts {
    ($($test:ident: $n:literal),* $(,)?) => {
        const DRAWN: &[usize] = &[$($n),*];
        $(
            #[test]
            fn $test() {
                renders_at_s1_and_s2($n);
            }
        )*
    };
}

parts! {
    every_scene_renders_at_s1_and_s2_part_0: 0,
    every_scene_renders_at_s1_and_s2_part_1: 1,
    every_scene_renders_at_s1_and_s2_part_2: 2,
    every_scene_renders_at_s1_and_s2_part_3: 3,
    every_scene_renders_at_s1_and_s2_part_4: 4,
    every_scene_renders_at_s1_and_s2_part_5: 5,
    every_scene_renders_at_s1_and_s2_part_6: 6,
    every_scene_renders_at_s1_and_s2_part_7: 7,
    every_scene_renders_at_s1_and_s2_part_8: 8,
    every_scene_renders_at_s1_and_s2_part_9: 9,
    every_scene_renders_at_s1_and_s2_part_10: 10,
    every_scene_renders_at_s1_and_s2_part_11: 11,
    every_scene_renders_at_s1_and_s2_part_12: 12,
    every_scene_renders_at_s1_and_s2_part_13: 13,
    every_scene_renders_at_s1_and_s2_part_14: 14,
    every_scene_renders_at_s1_and_s2_part_15: 15,
}

// Proves: the parts that have a test draw each scene of `SCENES` one time, so a new scene cannot be missed.
#[test]
fn the_parts_draw_every_scene_one_time() {
    let mut drawn: Vec<&str> = DRAWN.iter().flat_map(|&n| part(n)).collect();
    let mut all: Vec<&str> = SCENES.iter().map(|(name, _)| *name).collect();
    drawn.sort_unstable();
    all.sort_unstable();
    assert_eq!(drawn, all);
}

// Proves: each scene of the Extensions view shows its own state. A made state that never reached the page gives the
// picture of the empty page, the same for all of them.
#[test]
fn no_two_scenes_of_the_extensions_give_one_picture() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut seen: Vec<(&str, Vec<u8>)> = Vec::new();
        let names = SCENES.iter().map(|(name, _)| *name);
        for name in names.filter(|n| n.starts_with("extensions-")) {
            let out = dir.path().join(name);
            eitri::fs::create_dir_all(b, &out).unwrap();
            let args = ["--out", out.to_str().unwrap(), "--scale", "1", name];
            let a = SceneArgs::parse(os(&args)).unwrap();
            let _code = drgnx::scene::run(b, &a).unwrap();
            let png = eitri::fs::read(b, out.join(format!("{name}.png"))).unwrap();
            if let Some((other, _)) = seen.iter().find(|(_, p)| *p == png) {
                panic!("{name} and {other} give one picture");
            }
            seen.push((name, png));
        }
        assert!(seen.len() > 1, "{}", seen.len());
    })
    .unwrap();
}

/// The window of the scene NAME of a menu or of the card; none for the others.
fn menus_size(name: &str) -> Option<(u32, u32)> {
    let mut parts = name.split('-');
    Some(match (parts.next()?, parts.next()?) {
        ("menu", "text" | "off" | "offkey") => (1100, 600),
        ("menu", "agent") => (480, 460),
        ("menu", _) => (1100, 500),
        ("card", "400") => (400, 600),
        ("card", "480") => (480, 540),
        ("card", "1920") => (1920, 640),
        ("card", "typed" | "typedfile") => (960, 380),
        ("card", "low") => (960, 340),
        ("card", "tiles") => (1200, 560),
        ("card", _) => (960, 540),
        _ => return None,
    })
}

fn renders_at_s1_and_s2(n: usize) {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        for name in part(n) {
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
                // a narrow window has no room for the docks: the pictures say what its status bar shows
                let narrow = ["unkept", "notsaved", "strip", "drawer", "pack", "rulespage"]
                    .iter()
                    .any(|s| name.contains(&format!("-{s}-narrow")))
                    || name.starts_with("settings-page-narrow")
                    || (name.starts_with("extensions-") && name.contains("-narrow"))
                    || name.starts_with("work-tree-narrow");
                // the question about a forgotten text has a small window in its picture
                let (wide, high) = if narrow {
                    (640, 900)
                } else if name.starts_with("forget") && name.contains("-narrow") {
                    (420, 700)
                } else if name.starts_with("forget") {
                    (900, 700)
                } else if name.starts_with("review") {
                    // the tile of the picture is the window
                    match name.split('-').nth_back(1) {
                        Some("half") => (620, 540),
                        Some("narrow") => (420, 560),
                        _ => (1000, 740),
                    }
                } else {
                    (1440, 900)
                };
                // each menu and each form of the card has the window of its picture
                let own = menus_size(name);
                let (wide, high) = own.unwrap_or((wide, high));
                // the scenes of the title row and of the list of projects say their width
                let low = ["title", "projects", "restore"]
                    .iter()
                    .any(|p| name.starts_with(p));
                let (wide, high) = if low {
                    let says = name.split('-').find_map(|part| part.parse().ok());
                    let high = if name.starts_with("projects") {
                        640
                    } else {
                        480
                    };
                    // the Explorer says that the folder is gone, and has room
                    let wide = if name.starts_with("restore-folder") {
                        1280
                    } else if name.starts_with("restore") {
                        1100
                    } else {
                        960
                    };
                    (says.unwrap_or(wide), high)
                } else {
                    (wide, high)
                };
                assert_eq!(png_size(&png), (wide * m, high * m), "{name} at {m}");
                let facts: serde_json::Value = serde_json::from_slice(
                    &eitri::fs::read(b, out.join(format!("{name}-facts.json"))).unwrap(),
                )
                .unwrap();
                assert_eq!(facts["scene"], name);
                assert_eq!(facts["scale"], f64::from(m));
                assert_eq!(facts["gap"], 6 * m);
                assert_eq!(facts["radius"], 10 * m);
                let cards = facts["cards"].as_array().unwrap();
                // the kit's page takes the whole window: it has no cards
                if name.starts_with("kit") {
                    assert!(cards.is_empty(), "{facts}");
                    continue;
                }
                // more than one tile: the cards are not one row (the tests of the tiles hold their places)
                let tiled = name.starts_with("tiles") || name.starts_with("terminal");
                if narrow || low || tiled || own.is_some() {
                    continue;
                }
                // with no project there is no Explorer card and no Agent card (the views spec)
                // a split centre has one card more
                let shown = if [
                    "file-dock-focus",
                    "file-composing",
                    "file-cursors",
                    "file-changed",
                    "file-names",
                    "file-narrow",
                    "file-lose-secret-narrow",
                    // the Markdown page beside its text
                    "markdown-side",
                    "markdown-long",
                ]
                .iter()
                .any(|p| name.starts_with(p))
                {
                    4
                } else if [
                    "explorer",
                    "file",
                    "goto-line",
                    "work",
                    "markdown-page",
                    "markdown-pictures",
                    "cards",
                    // the README's picture has the Explorer too
                    "agents-readme",
                ]
                .iter()
                .any(|p| name.starts_with(p))
                    // the closed Explorer: the file and the panel
                    && !name.starts_with("explorer-closed")
                {
                    3
                } else if [
                    "history-tile",
                    "history-more",
                    // the small list at the filter of the Explorer
                    "clipboard-smallfield",
                    // the file and the panel
                    "agents",
                    "explorer-closed",
                    // Source Control and Run and Debug: the left view and the file, with the right dock hidden
                    "scm",
                    "rundebug",
                ]
                .iter()
                .any(|p| name.starts_with(p))
                    || name.starts_with("clipboard")
                        && ![
                            "clipboard-empty",
                            "clipboard-on",
                            "clipboard-alone",
                            "clipboard-low",
                            // the small list is over the file, and is no card
                            "clipboard-small",
                        ]
                        .iter()
                        .any(|p| name.starts_with(p))
                {
                    2
                } else {
                    1
                };
                // the cards sit in a row below the title row, a gap apart
                let m = i64::from(m);
                let g = 6 * m;
                assert!(cards.len() >= shown, "{name} has {} cards", cards.len());
                let at = |i: usize, k: &str| cards[i][k].as_i64().unwrap();
                assert_eq!(at(0, "x"), g, "{name}");
                if shown > 2 {
                    // the smallest width of a dock
                    let small = name.starts_with("explorer-away-small");
                    let dock = if small { 200 } else { 248 };
                    assert_eq!(at(0, "w"), dock * m, "{name}");
                }
                for i in 1..shown {
                    assert_eq!(at(i, "x"), at(i - 1, "x") + at(i - 1, "w") + g, "{name}");
                }
                let right = at(shown - 1, "x") + at(shown - 1, "w") + g;
                assert_eq!(right, i64::from(wide) * m, "{name}");
                assert_eq!(at(0, "y"), 38 * m, "{name}: below the title row");
                // the low Clipboard is below the file
                let low = usize::from(name.starts_with("clipboard-low"));
                let bottom = at(low, "y") + at(low, "h");
                assert_eq!(bottom, (i64::from(high) - 24) * m, "{name}");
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
            ("start-no-gpu", "Indexing is off"),
            ("explorer-ready", "index idle"),
            ("explorer-at-work", "index running"),
            ("explorer-paused", "index paused"),
            ("explorer-more", "420 more"),
            ("explorer-changed", "main.rs"),
            ("explorer-ready", "main.rs"),
            ("explorer-ready", "docs"),
            // a project is open and no agent runs
            ("explorer-ready", "No agent is running"),
            ("explorer-empty", "This folder is empty"),
            ("explorer-empty", "New file"),
            ("explorer-listing", "Listing"),
            ("explorer-filter", "rs"),
            ("explorer-away", "Hub away"),
            ("explorer-refused", "Permission denied"),
            ("explorer-refused", "Copy path"),
            ("start-long", "Folder not found"),
        ] {
            let text = render(b, name, 1, None).unwrap().facts["text"].to_string();
            assert!(text.contains(shown), "{name} does not say {shown}: {text}");
        }
        // with the hub away the status bar says nothing about its index
        let text = render(b, "explorer-away", 1, None).unwrap().facts["text"].to_string();
        assert!(!text.contains("index idle"), "explorer-away: {text}");
    })
    .unwrap();
}

/// A `file` scene shows its source: the first line and a line with tabs, with or without colours.
#[test]
fn a_file_scene_shows_the_text_of_its_file() {
    saman::entry(|b| {
        let r = render(b, "file-dark", 1, None).unwrap();
        let text = r.facts["text"].to_string();
        assert!(text.contains("main.rs"), "{text}");
        let rows = r.facts["rows"].to_string();
        assert!(rows.contains("//! The gateway"), "{rows}");
        assert!(rows.contains("    let mut gateway"), "{rows}");
    })
    .unwrap();
}

/// The scenes of the cursor show where their commands left it.
#[test]
fn the_scenes_of_the_cursor_show_it() {
    saman::entry(|b| {
        for (name, said) in [
            ("file-select-dark", "Ln 6, Col 17"),
            ("file-side-light", "Ln 30, Col "),
            ("file-code-select-hc", "Ln 16, Col "),
        ] {
            let text = render(b, name, 1, None).unwrap().facts["text"].to_string();
            assert!(text.contains(said), "{name}: {text}");
        }
    })
    .unwrap();
}

/// Each approved state of a file's tab has its scene, and the scene shows the state.
#[test]
fn the_scenes_of_a_files_states_show_them() {
    saman::entry(|b| {
        for (name, said) in [
            ("file-binary-dark", "This file is not text."),
            (
                "file-unreadable-light",
                "You do not have permission to read this file.",
            ),
            ("file-deleted-hc", "lib.rs was deleted"),
            ("file-unsaved-dark", "Not saved"),
            ("file-window-closed-dark", "Open them"),
            (
                "file-next-start-dark",
                "Your text from the last time is back.",
            ),
            (
                "file-notsaved-light",
                "Not saved: the file changed. Choose in the strip above.",
            ),
            (
                "file-notsaved-narrow-light",
                "Not saved: the file changed. Choose in the strip above.",
            ),
            (
                "file-unkept-narrow-light",
                "Your unsaved text is not protected",
            ),
            ("file-whole-dark", "The two texts cannot be joined."),
            ("file-whole-long-dark", "would replace the whole file"),
            ("file-narrow-dark", "would replace the whole file"),
            ("file-nottext-dark", "would replace the whole file"),
            ("file-whole-dark", "removes the red lines from the file"),
            ("file-undone-dark", "Nothing to undo"),
            ("file-damaged-dark", "Copy the path"),
        ] {
            let facts = render(b, name, 1, None).unwrap().facts;
            // a notice is a document of its own, over the window's
            let text = format!("{} {}", facts["text"], facts["notices"]);
            assert!(text.contains(said), "{name}: {text}");
        }
        let empty = render(b, "file-empty-dark", 1, None).unwrap();
        assert!(
            empty.facts["rows"].to_string().contains("\"\""),
            "{}",
            empty.facts["rows"]
        );
        let loading = render(b, "file-loading-dark", 1, None).unwrap();
        assert_eq!(loading.facts["rows"], serde_json::json!([]));
    })
    .unwrap();
}

/// The scenes of the list of projects hold it, and the hard ones of its rows.
#[test]
fn the_scenes_of_the_projects_show_their_list() {
    saman::entry(|b| {
        for (name, said, not) in [
            ("projects-960-dark", "Folder not found", "Filter projects"),
            ("projects-960-dark", "harbour-tools", "No match"),
            ("projects-many-dark", "weather", "No match"),
            (
                "projects-none-dark",
                "Open folder\u{2026}",
                "Recent projects",
            ),
        ] {
            let list = render(b, name, 1, None).unwrap().facts["projects"].to_string();
            assert!(list.contains(said), "{name} does not say {said}: {list}");
            assert!(!list.contains(not), "{name} says {not}: {list}");
        }
    })
    .unwrap();
}

#[test]
fn the_goto_line_scene_asks_for_its_line() {
    saman::entry(|b| {
        let r = render(b, "goto-line-dark", 1, None).unwrap();
        let text = r.facts["palette"].to_string();
        assert!(text.contains("Go to line 42"), "{text}");
    })
    .unwrap();
}

#[test]
fn the_more_rows_button_stands_inside_the_dock() {
    saman::entry(|b| {
        let boxes = boxes(b, "explorer-more");
        let at = |t: &str| {
            boxes
                .iter()
                .find(|x| x.text == t)
                .unwrap_or_else(|| panic!("no block says {t}"))
        };
        // the dock's right edge is 248 px from the card's left one, 12 px before the head's title
        let (button, name) = (at("Show all"), at("Explorer"));
        assert!(
            button.w > 0.0 && button.x + button.w <= name.x + 240.0,
            "Show all stands at {} with width {}, past the dock",
            button.x,
            button.w
        );
    })
    .unwrap();
}

#[test]
fn a_palette_scene_shows_the_window_under_the_palette() {
    saman::entry(|b| {
        let under = render(b, "window-dark", 1, None).unwrap();
        let over = render(b, "palette-dark", 1, None).unwrap();
        // the app's mark at the title row's start: far from the palette
        let at = 19 * under.size.0 as usize + 22;
        assert_eq!(over.px[at], under.px[at]);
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
            ("window-dark", "2", None)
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
        assert!(render(b, "no-such-dark", 1, None).is_err());
        // a scene is there in the other themes too
        let other = render(b, "clipboard-nohit-hc", 1, None).unwrap();
        assert_eq!(other.facts["theme"], "high-contrast");
    })
    .unwrap();
}

/// The made-up scenes: what they show is set by hand.
const MADE: [&str; 24] = [
    "start-ready",
    "start-light",
    "start-hc",
    "start-long",
    "start-waiting",
    "start-no-gpu",
    "explorer-ready",
    "explorer-light",
    "explorer-hc",
    "explorer-selected",
    "explorer-empty",
    "explorer-focus",
    "explorer-listing",
    "explorer-filter",
    "explorer-away",
    "explorer-at-work",
    "explorer-paused",
    "explorer-more",
    "explorer-changed",
    "clipboard-dark",
    "clipboard-narrow-dark",
    "clipboard-empty-light",
    "clipboard-deleted-hc",
    "clipboard-many-dark",
];

/// A placed block of a scene's facts.
#[derive(Debug)]
struct Bx {
    parent: Option<usize>,
    kind: String,
    text: String,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

fn boxes(b: &saman::Blocking, name: &str) -> Vec<Bx> {
    let facts = render(b, name, 1, None).unwrap().facts;
    facts["boxes"]
        .as_array()
        .expect("the facts list the boxes")
        .iter()
        .map(|v| {
            let n = |k: &str| v[k].as_f64().expect(k);
            let s = |k: &str| v[k].as_str().expect(k).to_owned();
            Bx {
                parent: v["parent"].as_u64().map(|p| p as usize),
                kind: s("kind"),
                text: s("text"),
                x: n("x"),
                y: n("y"),
                w: n("w"),
                h: n("h"),
            }
        })
        .collect()
}

// Proves: the made-up open of a recent project is said on that project's row, not at "Open folder…".
#[test]
fn an_opening_recent_project_says_so_on_its_own_row() {
    saman::entry(|b| {
        for name in [
            "start-opening-dark",
            "start-opening-light",
            "start-opening-hc",
        ] {
            let all = boxes(b, name);
            let row = |said: &str| row_of(&all, text(&all, said));
            assert_eq!(row("Opening\u{2026}"), row("aurora"), "{name}");
        }
    })
    .unwrap();
}
/// The box of the text that reads TEXT.
fn text(all: &[Bx], text: &str) -> usize {
    all.iter()
        .position(|x| x.kind == "text" && x.text == text)
        .unwrap_or_else(|| panic!("no text {text}"))
}

/// The nearest row at or above box I.
fn row_of(all: &[Bx], mut i: usize) -> usize {
    while all[i].kind != "row" {
        i = all[i].parent.expect("a row above");
    }
    i
}

/// The texts and icons under box TOP.
fn leaves(all: &[Bx], top: usize) -> Vec<usize> {
    (0..all.len())
        .filter(|&i| matches!(all[i].kind.as_str(), "text" | "icon") && !all[i].text.is_empty())
        .filter(|&i| std::iter::successors(Some(i), |&j| all[j].parent).any(|j| j == top))
        .collect()
}

// Proves: a head with both chips in a dock of the smallest width has its button inside the card, and a long name of the
// project is not in the head; a folder that git ignores has no sign of a change.
#[test]
fn the_head_of_the_explorer_keeps_its_buttons_in_the_card() {
    saman::entry(|b| {
        for (name, buttons, chips) in [
            ("explorer-long-dark", 3, 0),
            ("explorer-away-small-dark", 1, 2),
        ] {
            let all = boxes(b, name);
            let (x, _, w, _) = card(b, name, 0);
            // the view's name is a row of its own (the button of the list of views) in the head's row
            let title = row_of(&all, text(&all, "Explorer"));
            let head = row_of(&all, all[title].parent.expect("a head"));
            let under = |i: usize| {
                i != title
                    && std::iter::successors(Some(i), |&j| all[j].parent)
                        .any(|j| j == head && j != i)
            };
            let of = |kind: &str| -> Vec<&Bx> {
                let all = all.iter().enumerate();
                all.filter(|(i, x)| x.kind == kind && under(*i))
                    .map(|(_, x)| x)
                    .collect()
            };
            assert_eq!(of("button").len(), buttons, "{name}");
            assert_eq!(of("row").len(), chips, "{name}");
            for part in of("button").into_iter().chain(of("row")) {
                assert!(
                    part.w > 0.0 && part.x >= x && part.x + part.w <= x + w,
                    "{name}: {part:?} is not in the card from {x}, {w} wide"
                );
            }
        }
        let all = boxes(b, "explorer-long-dark");
        // the column of the sign: a row in the row of the folder
        let signs = |folder: &str| {
            let row = row_of(&all, text(&all, folder));
            let column = f64::from(mynd::kit::size::GIT_MARK);
            all.iter()
                .enumerate()
                .filter(|(i, x)| x.kind == "row" && x.w == column && *i != row)
                .filter(|(i, _)| {
                    std::iter::successors(Some(*i), |&j| all[j].parent).any(|j| j == row)
                })
                .count()
        };
        assert_eq!((signs("src"), signs("target")), (1, 0));
    })
    .unwrap();
}

#[test]
fn no_text_leaves_its_box_in_a_made_scene() {
    saman::entry(|b| {
        let mut out = Vec::new();
        for name in MADE {
            let all = boxes(b, name);
            for x in all
                .iter()
                .filter(|x| x.kind == "text" && !x.text.is_empty())
            {
                let p = &all[x.parent.expect("a text has a parent")];
                if x.x < p.x - 0.5
                    || x.y < p.y - 0.5
                    || x.x + x.w > p.x + p.w + 0.5
                    || x.y + x.h > p.y + p.h + 0.5
                {
                    out.push(format!("{name}: {:?} leaves {p:?}", x));
                }
            }
        }
        assert!(out.is_empty(), "{out:#?}");
    })
    .unwrap();
}

#[test]
fn an_explorer_row_is_one_line_with_its_mark_after_the_name() {
    saman::entry(|b| {
        let all = boxes(b, "explorer-ready");
        let names = [
            "assets",
            "docs",
            "src",
            "lib.rs",
            "main.rs",
            "Cargo.toml",
            "README.md",
        ];
        let mut heights = Vec::new();
        for name in names {
            let n = text(&all, name);
            let row = row_of(&all, n);
            let line = &all[n];
            for i in leaves(&all, row) {
                let x = &all[i];
                assert!(
                    x.y < line.y + line.h && line.y < x.y + x.h,
                    "{name}: {x:?} is not on the line of {line:?}"
                );
            }
            heights.push(all[row].h);
            // nothing of the row touches the pane's edge: the kit's tree padding
            let left = leaves(&all, row)
                .iter()
                .fold(f64::MAX, |m, &i| m.min(all[i].x));
            let pad = f64::from(mynd::kit::size::TREE_PAD);
            assert!(left >= all[row].x + pad, "{name}: no padding at the left");
        }
        assert!(
            heights.iter().all(|h| *h == heights[0]),
            "one row height: {heights:?}"
        );
        // names of one level stand in one column, files and folders alike
        let x = |n: &str| all[text(&all, n)].x;
        assert_eq!(x("assets"), x("README.md"));
        assert_eq!(x("lib.rs"), x("main.rs"));
        // the mark is after the name
        let main = text(&all, "main.rs");
        let mark = leaves(&all, row_of(&all, main))
            .into_iter()
            .find(|&i| all[i].text == "M")
            .expect("main.rs is modified");
        assert!(all[main].x + all[main].w <= all[mark].x);
    })
    .unwrap();
}

#[test]
fn a_recent_row_has_room_between_its_parts() {
    saman::entry(|b| {
        let all = boxes(b, "start-ready");
        let name = text(&all, "aurora");
        let row = row_of(&all, name);
        let parts = leaves(&all, row);
        for w in parts.windows(2) {
            let (l, r) = (&all[w[0]], &all[w[1]]);
            assert!(l.x + l.w + 4.0 <= r.x, "{l:?} touches {r:?}");
        }
        assert_eq!(all[row].h, f64::from(mynd::kit::size::LIST_ROW));
    })
    .unwrap();
}

/// The numbers of named parts of the approved mockups (`look.json`): positions and sizes only.
fn mockup(part: &str, item: &str, i: usize, key: &str) -> f64 {
    let all: serde_json::Value =
        serde_json::from_str(include_str!("look.json")).expect("look.json");
    all[part]["items"][item][i][key]
        .as_f64()
        .unwrap_or_else(|| panic!("no {part} {item} {i} {key}"))
}

/// The pixel of room a box may be off the mockup's.
fn near(what: &str, got: f64, want: f64) {
    assert!(
        (got - want).abs() <= 1.0,
        "{what}: {got}, the mockup has {want}"
    );
}

/// Card N of scene NAME, as (x, y, w, h) in logical px.
fn card(b: &saman::Blocking, name: &str, n: usize) -> (f64, f64, f64, f64) {
    let facts = render(b, name, 1, None).unwrap().facts;
    let c = &facts["cards"][n];
    let v = |k: &str| c[k].as_f64().expect(k);
    (v("x"), v("y"), v("w"), v("h"))
}

/// The Clipboard beside a file: each part where the approved picture (`p1b`) has it, in a window of 1440 by 900.
#[test]
fn the_clipboard_has_its_parts_where_the_picture_has_them() {
    saman::entry(|b| {
        let name = "clipboard-dark";
        let (x, _, w, _) = card(b, name, 1);
        near("the tile's left edge", x, 702.0);
        near("the tile's width", w, 732.0);
        let all = boxes(b, name);
        // the words, or the button that has them; a heading comes after the filter with its name
        let of = |words: &str| {
            let found = all.iter().rfind(|x| x.text == words);
            found.unwrap_or_else(|| panic!("no {words}"))
        };
        // the middle of a line of text
        for (words, middle) in [
            ("All projects", 129.5),
            ("Pinned", 166.0),
            ("licence header", 193.0),
            ("Today", 272.0),
            ("store_path", 325.0),
            ("cargo nextest run -p skjal --no-fail-fast", 403.0),
            ("Yesterday", 508.0),
            ("Show the place", 810.0),
            ("Paste into gateway.rs", 853.0),
        ] {
            let line = of(words);
            near(words, line.y + line.h / 2.0, middle);
        }
        for (words, left) in [
            ("licence header", 738.0),
            ("2 lines", 1142.0),
            ("Firefox", 1202.0),
            ("Today", 716.0),
        ] {
            near(words, of(words).x, left);
        }
        // the height of a line of a heading, as its size of 12 px has it
        assert_eq!((of("Pinned").h, of("Today").h), (16.0, 16.0));
        let time = of("14:36");
        near("the time's right edge", time.x + time.w, 1420.0);
    })
    .unwrap();
}

/// The small list over the row of the cursor: each part where the approved picture (`p6b`) has it.
#[test]
fn the_small_list_stands_over_the_row_of_the_cursor() {
    saman::entry(|b| {
        let facts = render(b, "clipboard-small-dark", 1, None).unwrap().facts;
        let all = facts["small"].as_array().expect("the boxes of the list");
        let n = |k: &str| all[0][k].as_f64().expect(k);
        let of = |words: &str| {
            let found = all.iter().find(|x| x["text"] == words);
            let x = found.unwrap_or_else(|| panic!("no {words}"));
            let at = |k: &str| x[k].as_f64().expect(k);
            (at("x") - n("x"), at("y") - n("y") + at("h") / 2.0, at("w"))
        };
        near("the width of the list", n("w"), 420.0);
        near("its height with 8 rows", n("h"), 284.0);
        // from its left upper corner, as the picture has them
        for (words, left, middle) in [
            ("All", 18.0, 18.0),
            ("Deleted", 51.0, 18.0),
            ("store_path", 36.0, 74.0),
            ("9 lines", 234.0, 100.0),
            ("Paste", 14.0, 266.0),
        ] {
            near(words, of(words).0, left);
            near(words, of(words).1, middle);
        }
        let time = of("14:36");
        near("the time's right edge", time.0 + time.2, 406.0);
    })
    .unwrap();
}

/// Each state of the small list has its scene, and the scene shows the state.
#[test]
fn the_scenes_of_the_small_list_show_their_states() {
    saman::entry(|b| {
        for (name, said) in [
            ("clipboard-small-light", "Indent as copied"),
            ("clipboard-small-hc", "ledger.rs:14"),
            ("clipboard-smalllines-dark", "9 lines"),
            ("clipboard-smallreplace-dark", "Replace the last paste"),
            ("clipboard-smallwait-dark", "Pasting from another program"),
            ("clipboard-smalldeleted-dark", "gateway.rs:120"),
            ("clipboard-smallpinned-dark", "licence header"),
            ("clipboard-smallasks-dark", "Keep it"),
            (
                "clipboard-smallnohit-dark",
                "No piece has \u{201c}ledgr\u{201d}.",
            ),
            ("clipboard-smallsearch-light", "retry_after"),
            ("clipboard-smallindent-dark", "Indent as here"),
            ("clipboard-smalllow-dark", "store_path"),
            ("clipboard-smallfield-dark", "store_path"),
            ("clipboard-smallyank-dark", "Older"),
        ] {
            let facts = render(b, name, 1, None).unwrap().facts;
            let all = facts["small"].to_string();
            assert!(all.contains(said), "{name}: {all}");
        }
    })
    .unwrap();
}

/// Each state of the Clipboard has its scene, and the scene shows the state.
#[test]
fn the_scenes_of_the_clipboard_show_their_states() {
    saman::entry(|b| {
        for (name, said) in [
            ("clipboard-dark", "Deleted from gateway.rs, line 120"),
            ("clipboard-narrow-dark", "Bring back"),
            ("clipboard-narrow-dark", "Nothing new is kept now."),
            ("clipboard-empty-light", "Nothing here yet"),
            ("clipboard-empty-light", "On this desktop (GNOME)"),
            ("clipboard-deleted-hc", "config.rs:88"),
            ("clipboard-search-light", "retry_after(&headers)"),
            ("clipboard-text-dark", "Deleted from gateway.rs, line 120"),
            (
                "clipboard-nohit-dark",
                "No piece has \u{201c}ledgr\u{201d}.",
            ),
            ("clipboard-secret-dark", "Secret text \u{b7} not kept"),
            ("clipboard-large-dark", "40 MB \u{b7} too large to keep"),
            ("clipboard-asked-dark", "Not on the disk yet"),
            ("clipboard-failed-dark", "Could not delete: "),
            (
                "clipboard-asks-dark",
                "Delete \u{201c}licence header\u{201d}?",
            ),
            ("clipboard-full-dark", "the disk is full."),
            (
                "clipboard-other-dark",
                "another drgnx has it. New pieces stay only until drgnx closes.",
            ),
            ("clipboard-alone-dark", "Copy"),
            ("clipboard-many-dark", "let slot_999"),
            ("clipboard-on-dark", "Nothing here yet"),
            ("clipboard-nodeleted-dark", "Nothing deleted yet."),
            (
                "clipboard-newer-dark",
                "a newer drgnx wrote it. New pieces stay only until drgnx closes.",
            ),
            ("clipboard-ignored-dark", "git ignores this file"),
            ("clipboard-open-dark", "From outside"),
            ("clipboard-open-dark", "Show the place"),
            ("clipboard-medium-dark", "This project"),
            (
                "clipboard-deletednohit-dark",
                "Deletions below 20 characters are only in History.",
            ),
            ("clipboard-deletednohit-dark", "Look in History"),
            ("clipboard-editasks-dark", "Drop your edit?"),
            ("clipboard-editasks-dark", "there is no way back."),
            ("clipboard-narroweditasks-dark", "Keep editing"),
            ("clipboard-asks-dark", "there is no way back."),
            ("clipboard-nocopied-dark", "Nothing copied yet."),
            ("clipboard-nooutside-dark", "Nothing from outside yet."),
            ("clipboard-nohere-dark", "Nothing from this project yet."),
            (
                "clipboard-undo-dark",
                "It is still in the history of gateway.rs.",
            ),
            // the time of the picture, not of now
            ("clipboard-undo-dark", "today 14:40"),
            ("clipboard-long-dark", "24 lines"),
            (
                "clipboard-readonly-dark",
                "You do not have the permission to write this file.",
            ),
            ("clipboard-name-dark", "Paste into reconnect-after-the"),
            ("clipboard-rtl-dark", "\u{645}\u{631}\u{62d}\u{628}\u{627}"),
            ("clipboard-here-dark", "All, this project"),
            (
                "clipboard-heredeleted-dark",
                "Nothing deleted in this project yet.",
            ),
        ] {
            let facts = render(b, name, 1, None).unwrap().facts;
            let text = facts["text"].as_str().expect("the text");
            assert!(text.contains(said), "{name}: {text}");
        }
        // the time of a piece is a text of its own, which is not cut
        let all = boxes(b, "clipboard-text-dark");
        let time = &all[text(&all, "\u{b7} today 14:31")];
        let (x, _, w, _) = card(b, "clipboard-text-dark", 1);
        assert!(time.w > 60.0 && time.x + time.w < x + w, "{time:?}");
        let rows = |name: &str| render(b, name, 1, None).unwrap().facts["rows"].to_string();
        let (first, last) = ("fn retry_after(", "Some(Duration::from_secs(");
        let normal = rows("clipboard-dark");
        assert_eq!(normal.matches(first).count(), 2, "{normal}");
        assert_eq!(normal.matches(last).count(), 2, "{normal}");
        // at the bottom of the pane the preview has only its first lines
        let bottom = rows("clipboard-bottom-dark");
        assert_eq!(bottom.matches(first).count(), 2, "{bottom}");
        assert_eq!(bottom.matches(last).count(), 1, "{bottom}");
        // a low tile has no text of the piece below its list
        let low = rows("clipboard-low-dark");
        assert_eq!(low.matches(first).count(), 1, "{low}");
        // the text below the list has the colours of its language in each state, not only the file beside it
        let dark = mot::Theme::builtin()
            .into_iter()
            .find(|t| t.name() == "dark")
            .expect("the dark theme");
        let keyword = dark.colour(mot::Token::Kw).to_argb();
        // the pixels of the last card, row by row
        let last_card = |name: &str| -> Vec<Vec<u32>> {
            let r = render(b, name, 1, None).unwrap();
            let cards = r.facts["cards"].as_array().expect("the cards");
            let at = |k: &str| cards.last().expect("a card")[k].as_u64().expect(k) as usize;
            let (x, y, w, h) = (at("x"), at("y"), at("w"), at("h"));
            let wide = usize::try_from(r.size.0).expect("a width");
            (y..y + h)
                .map(|y| r.px[y * wide + x..][..w].to_vec())
                .collect()
        };
        for name in [
            "clipboard-dark",
            "clipboard-full-dark",
            "clipboard-alone-dark",
        ] {
            let found = last_card(name).iter().any(|row| row.contains(&keyword));
            assert!(found, "{name}: the text has no colours");
        }
        // the text that has the keys shows its cursor, before the first key too: an upright line of 17 px
        let ink = dark.colour(mot::Token::Fg).to_argb();
        let card = last_card("clipboard-text-dark");
        let line = |x: usize| {
            card.windows(17)
                .any(|rows| rows.iter().all(|row| row[x] == ink))
        };
        assert!((0..card[0].len()).any(line), "no cursor");
    })
    .unwrap();
}

// Proves: each state of the page that deletes a text says what goes, what went and that there is no way back; no word of a
// question is cut, and a place that goes as a whole says so in a narrow page too.
#[test]
fn the_scenes_of_the_delete_say_what_is_lost() {
    saman::entry(|b| {
        for (name, said) in [
            ("forget-dark", "There is no way back."),
            ("forget-many-dark", "the whole text goes"),
            ("forget-many-dark", "the whole history goes"),
            ("forget-many-dark", "Delete in 3 places"),
            (
                "forget-whole-dark",
                "At 2 places the whole text goes, not only what you look for.",
            ),
            ("forget-whole-narrow-dark", "the whole text goes"),
            ("forget-whole-narrow-dark", "the whole history goes"),
            ("forget-whole-narrow-dark", "There is no way back."),
            (
                "forget-failed-dark",
                "Not deleted: History of config.rs. Try again.",
            ),
            (
                "forget-failed-dark",
                "Deleted: Clipboard, The hub. There is no way back.",
            ),
            ("forget-some-dark", "Deleted in 3 places."),
            ("forget-some-dark", "It can still be at the"),
            ("forget-set-dark", "Delete the whole set of backups?"),
            (
                "forget-set-dark",
                "not only this text. There is no way back.",
            ),
        ] {
            let facts = render(b, name, 1, None).unwrap().facts;
            let text = facts["text"].as_str().expect("the text");
            assert!(text.contains(said), "{name} has no {said}: {text}");
            assert!(!text.contains("pre-9"), "{name}: a folder is no name");
        }
    })
    .unwrap();
}

/// Each state of the History has its scene, and the scene shows the state.
#[test]
fn the_scenes_of_the_history_show_their_states() {
    saman::entry(|b| {
        for (name, said) in [
            ("history-back-dark", "as it was before 14:31"),
            ("history-back-dark", "11 lines in 2 places"),
            ("history-back-dark", "213 tests green"),
            ("history-back-dark", "commit 7310cfb"),
            ("history-back-light", "Go back to before this change"),
            ("history-back-hc", "undone: you typed 3 lines"),
            (
                "history-out-light",
                "without Claude\u{2019}s change of 14:05",
            ),
            ("history-out-dark", "was changed again at 14:22, by you."),
            ("history-out-hc", "Leave this place"),
            ("history-tile-dark", "you deleted 9 lines"),
            ("history-more-dark", "Take out"),
            ("history-compare-dark", "from before 14:31 to now"),
            ("history-selection-dark", "Claude changed 6 lines"),
            ("history-gap-dark", "Nothing was kept from 14:12 to 14:16."),
            ("history-gone-dark", "Older changes are gone: 90 days."),
            ("history-gone-dark", "2 of 213 tests failed"),
            ("history-search-dark", "you deleted 9 lines"),
            ("history-nohit-dark", "No change has this text."),
            ("history-empty-dark", "No change is kept for this file yet."),
            ("history-project-dark", "retry.rs \u{b7} deleted"),
            ("history-deleted-dark", "Make retry.rs again"),
            ("history-asks-dark", "Delete the history of gateway.rs?"),
            ("history-again-dark", "The text changed here. Look again."),
            (
                "history-secret-dark",
                "This change has a secret text that is not kept.",
            ),
            ("history-undone-dark", "This change is undone already."),
            ("clipboard-nohit-dark", "Look in History"),
            // the line of a change is its line in the text that shows
            ("history-out-dark", "line 132"),
            ("history-selection-dark", "line 132"),
            // what the change did, and not a text of its time, which is not known
            ("history-gap-dark", "the change of 14:05"),
            ("history-gap-dark", "nothing kept since 14:12"),
            ("history-undone-dark", "the change of 13:58"),
            // a writer has the same name in the file and in the project, and each row has its file
            ("history-project-dark", "Claude changed 6 lines"),
            ("history-asks-dark", "there is no way back."),
        ] {
            let facts = render(b, name, 1, None).unwrap().facts;
            let text = facts["text"].as_str().expect("the text");
            assert!(text.contains(said), "{name} has no {said}: {text}");
            assert!(!text.contains("line 139"), "{name}: {text}");
            if name == "history-project-dark" {
                assert!(!text.contains("an agent"), "{text}");
            }
        }
    })
    .unwrap();
}

/// The History beside the text: each part where the approved picture (`p7`) has it, in a window of 1440 by 900.
#[test]
fn the_history_has_its_parts_where_the_picture_has_them() {
    saman::entry(|b| {
        let all = boxes(b, "history-back-dark");
        let of = |words: &str| {
            let found = all.iter().find(|x| x.text == words);
            found.unwrap_or_else(|| panic!("no {words}"))
        };
        for (words, middle) in [
            ("File", 94.0),
            ("14:39", 163.0),
            ("14:31", 189.0),
            ("13:40", 371.0),
            ("Yesterday", 397.0),
            ("16:45", 425.0),
            ("Compare", 853.0),
        ] {
            let line = of(words);
            near(words, line.y + line.h / 2.0, middle);
        }
        for (words, left) in [
            ("14:39", 1129.0),
            ("you deleted 9 lines", 1193.0),
            ("commit 7310cfb", 1193.0),
            ("Yesterday", 1129.0),
            ("13:58", 1145.0),
            ("undone: you typed 3 lines", 1209.0),
            ("Compare", 176.0),
        ] {
            near(words, of(words).x, left);
        }
    })
    .unwrap();
}

/// The tab strip is 34 px high and its tabs, 30 px high, stand on its lower edge (the look's `.tabs`).
#[test]
fn the_tabs_stand_on_the_lower_edge_of_their_strip() {
    saman::entry(|b| {
        let all = boxes(b, "file-dark");
        // the Explorer and the breadcrumb say the name too: the tab's is the one in a block of 30 px
        let of_30 = |mut i: usize| loop {
            if all[i].h == 30.0 {
                return Some(i);
            }
            i = all[i].parent?;
        };
        let tab = (0..all.len())
            .filter(|&i| all[i].text == "main.rs")
            .find_map(of_30)
            .expect("a tab of 30 px");
        let mut strip = tab;
        while all[strip].h != 34.0 {
            strip = all[strip].parent.expect("a strip of 34 px");
        }
        near(
            "the tab's lower edge",
            all[tab].y + all[tab].h,
            all[strip].y + all[strip].h,
        );
    })
    .unwrap();
}

/// The state of a file with no text stands in the middle of the editor card, with a 24 px icon.
#[test]
fn a_file_with_no_text_says_why_in_the_middle_of_the_editor() {
    saman::entry(|b| {
        let all = boxes(b, "file-binary-dark");
        let sentence = text(&all, "This file is not text.");
        // the editor's card is the second of the two
        let card = card(b, "file-binary-dark", 1);
        near(
            "the sentence's middle",
            all[sentence].x + all[sentence].w / 2.0,
            card.0 + card.2 / 2.0,
        );
        let icon = all
            .iter()
            .find(|x| x.kind == "icon" && x.text == "file" && x.w == 24.0)
            .expect("an icon of 24 px");
        near(
            "the icon's middle",
            icon.x + icon.w / 2.0,
            card.0 + card.2 / 2.0,
        );
    })
    .unwrap();
}

#[test]
fn the_explorer_rows_and_head_have_the_mockups_sizes() {
    saman::entry(|b| {
        let all = boxes(b, "explorer-ready");
        let m = |item: &str, i: usize, key: &str| mockup("explorer", item, i, key);
        let card = card(b, "explorer-ready", 0);
        let folder = row_of(&all, text(&all, "src"));
        let file = row_of(&all, text(&all, "lib.rs"));
        // the rows stand inside the card, so that a selection touches no edge
        for (what, row) in [("folder", folder), ("file", file)] {
            near(
                &format!("{what} row x"),
                all[row].x - card.0,
                m("row", 0, "x"),
            );
            near(&format!("{what} row width"), all[row].w, m("row", 0, "w"));
            near(&format!("{what} row height"), all[row].h, m("row", 0, "h"));
        }
        // the columns, from the card's edge: a file leaves the chevron's column empty
        let parts = leaves(&all, folder);
        let (chevron, icon, name) = (parts[0], parts[1], parts[2]);
        near("chevron x", all[chevron].x - card.0, m("chevron", 0, "x"));
        near("chevron width", all[chevron].w, m("chevron", 0, "w"));
        near("folder icon x", all[icon].x - card.0, m("icon", 0, "x"));
        near("folder icon width", all[icon].w, m("icon", 0, "w"));
        near("folder name x", all[name].x - card.0, m("name", 0, "x"));
        let parts = leaves(&all, file);
        near("file icon x", all[parts[0]].x - card.0, m("icon", 1, "x"));
        near("file name x", all[parts[1]].x - card.0, m("name", 1, "x"));
        let main = row_of(&all, text(&all, "main.rs"));
        near(
            "row step",
            all[main].y - all[file].y,
            m("row", 1, "y") - m("row", 0, "y"),
        );
        // a mark is a 12 px column at the row's end
        let mark = leaves(&all, main)
            .into_iter()
            .find(|&i| all[i].text == "M")
            .expect("main.rs is modified");
        let column = all[mark].parent.expect("the mark's column");
        near("mark width", all[column].w, m("end", 0, "w"));
        near("mark x", all[column].x - card.0, m("end", 0, "x"));
    })
    .unwrap();
}

#[test]
fn the_start_page_column_has_the_mockups_sizes() {
    saman::entry(|b| {
        let all = boxes(b, "start-ready");
        let m = |item: &str, i: usize, key: &str| mockup("start", item, i, key);
        let first = row_of(&all, text(&all, "aurora"));
        let parts = leaves(&all, first);
        near("row height", all[first].h, m("row", 0, "h"));
        near("row width", all[first].w, m("row", 0, "w"));
        let card = card(b, "start-ready", 0);
        near(
            "row x from the card",
            all[first].x - card.0,
            m("row", 0, "x"),
        );
        near(
            "icon x",
            all[parts[0]].x - all[first].x,
            m("row_icon", 0, "x") - m("row", 0, "x"),
        );
        near(
            "name x",
            all[parts[1]].x - all[first].x,
            m("row_name", 0, "x") - m("row", 0, "x"),
        );
        let section = row_of(&all, text(&all, "Recent"));
        near("section height", all[section].h, m("section", 0, "h"));
        let start = row_of(&all, text(&all, "Start"));
        near(
            "column step",
            all[start].x - all[section].x,
            m("column", 1, "x") - m("column", 0, "x"),
        );
        let open = row_of(&all, text(&all, "Open folder\u{2026}"));
        let commands = row_of(&all, text(&all, "All commands"));
        near(
            "row step",
            all[commands].y - all[open].y,
            m("row", 1, "y") - m("row", 0, "y"),
        );
    })
    .unwrap();
}

#[test]
fn the_title_row_says_who_needs_the_user_and_how_many_agents_there_are() {
    saman::entry(|b| {
        let all = boxes(b, "title-both-dark");
        text(&all, "● 1 needs you");
        text(&all, "4 agents");
        // a page that stands for the text of a file says nothing of its edits
        let says = |name: &str| boxes(b, name).iter().any(|x| x.text == "Read only");
        assert!(says("title-both-dark"));
        assert!(!says("restore-held-dark"));
    })
    .unwrap();
}

#[test]
fn the_title_row_and_the_explorer_head_have_the_mockups_sizes() {
    saman::entry(|b| {
        let all = boxes(b, "explorer-ready");
        let title = (0..all.len())
            .find(|&i| all[i].kind == "row" && all[i].y == 0.0 && all[i].w > 1000.0)
            .expect("the title row");
        let root: serde_json::Value =
            serde_json::from_str(include_str!("look.json")).expect("json");
        near(
            "title height",
            all[title].h,
            root["title_row"]["root"]["h"].as_f64().expect("h"),
        );
        let button = all
            .iter()
            .position(|x| x.kind == "button")
            .expect("a button");
        let head = (0..all.len())
            .filter(|&i| all[i].kind == "button" && all[i].y > 38.0)
            .map(|i| row_of(&all, i))
            .next()
            .unwrap_or(button);
        let m = |item: &str, i: usize, key: &str| mockup("explorer", item, i, key);
        near("head height", all[head].h, m("head", 0, "h"));
        let buttons: Vec<usize> = (0..all.len())
            .filter(|&i| all[i].kind == "button" && row_of(&all, i) == head)
            .collect();
        let last = *buttons.last().expect("a button of the head");
        near("button size", all[last].w, m("head_button", 0, "w"));
        near(
            "room after the buttons",
            all[head].x + all[head].w - (all[last].x + all[last].w),
            m("head", 0, "w") - (m("head_button", 2, "x") + m("head_button", 2, "w")),
        );
    })
    .unwrap();
}

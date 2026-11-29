use super::*;

fn row(twisty: Option<bool>) -> Comp {
    Comp::Row {
        kind: RowKind::Tree,
        depth: 1,
        twisty,
        text: "a".into(),
        state: State::Rest,
        icon: None,
        action: None,
    }
}

#[test]
fn env_glyphs_reach_tty_rows() {
    let glyphs = vec![
        ("chevron-down".to_owned(), "v".to_owned()),
        ("chevron-right".to_owned(), ">".to_owned()),
    ];
    let env = KitEnv {
        scale: 1.0,
        tty: true,
        glyphs: &glyphs,
        ascii: false,
        density: Density::Comfortable,
        icons: None,
    };
    assert_eq!(expand_rows(&env, "k", &row(Some(true)))[0].text, "   v a ");
    assert_eq!(expand_rows(&env, "k", &row(Some(false)))[0].text, "   > a ");
    // no env glyph: the Unicode form
    let env = KitEnv {
        scale: 1.0,
        tty: true,
        glyphs: &[],
        ascii: false,
        density: Density::Comfortable,
        icons: None,
    };
    assert_eq!(expand_rows(&env, "k", &row(Some(true)))[0].text, "   ⌄ a ");
    assert_eq!(expand_rows(&env, "k", &row(None))[0].key, "k/0");
}

fn permission(choices: Vec<Choice>) -> Comp {
    Comp::QuestionCard {
        kind: QuestionKind::Permission,
        title: "Run cargo test?".to_owned(),
        body: "The agent wants to run a command.\nIn the project folder.".to_owned(),
        choices,
    }
}

fn answers() -> Vec<Choice> {
    ["Allow once", "Always", "Deny"]
        .iter()
        .enumerate()
        .map(|(i, l)| Choice {
            label: (*l).to_owned(),
            key: String::new(),
            action: Action {
                kind: "question".to_owned(),
                args: vec![serde_json::json!(i)],
            },
        })
        .collect()
}

#[test]
fn a_question_card_is_a_needs_you_card_of_head_body_and_choices() {
    let rows = expand_rows(&chip_env(1.0, false), "q", &permission(answers()));
    assert_eq!(rows.len(), 5, "head, two body lines, choices, room");
    assert_eq!(rows[0].key, "q/0");
    assert!(rows[0].text.contains("Run cargo test?"));
    // the head is on the attention tint; every row is under the needs-you card's ring face
    assert!(
        rows[0]
            .runs
            .iter()
            .any(|r| r.2 == FaceId::KitQuestionCardHead.name())
    );
    for (i, r) in rows.iter().enumerate() {
        let want = CardShape::of(i, 5);
        let ring = kit_gen::face(CompId::Card, &["needs-you", want.name(), "comfortable"]);
        assert!(r.runs.iter().any(|x| x.2 == ring.name()), "row {i}");
    }
    assert_eq!(rows[1].text.trim(), "The agent wants to run a command.");
}

#[test]
fn a_question_cards_first_button_is_primary_and_each_has_its_key() {
    let rows = expand_rows(&chip_env(1.0, false), "q", &permission(answers()));
    let choices = &rows[3]; // then the room under it
    let primary = kit_gen::face(CompId::Button, &["primary", "md", "comfortable"]);
    let secondary = kit_gen::face(CompId::Button, &["secondary", "md", "comfortable"]);
    let faces: Vec<&str> = choices.runs.iter().map(|r| r.2.as_str()).collect();
    assert!(faces.contains(&primary.name()));
    assert!(faces.contains(&secondary.name()));
    // the first button is the primary one, the others secondary
    let face_at = |word: &str| {
        let at = u32::try_from(
            choices.text[..choices.text.find(word).unwrap()]
                .chars()
                .count(),
        )
        .unwrap();
        choices
            .runs
            .iter()
            .find(|r| r.0 <= at && at < r.1 && (r.2 == primary.name() || r.2 == secondary.name()))
            .map(|r| r.2.as_str())
    };
    assert_eq!(face_at("Allow once"), Some(primary.name()));
    assert_eq!(face_at("Always"), Some(secondary.name()));
    // y, a and n, each through the button's action
    for (word, key) in [("Allow once", "y"), ("Always", "a"), ("Deny", "n")] {
        assert!(
            choices.text.contains(word) && choices.text.contains(key),
            "{word}"
        );
    }
    let acts: Vec<&Value> = choices
        .props
        .iter()
        .filter(|p| p.2 == "drgnx-action")
        .map(|p| &p.3)
        .collect();
    assert_eq!(acts.len(), 3);
    assert_eq!(acts[2], &serde_json::json!(["question", 2]));
}

#[test]
fn a_terminal_question_card_says_who_needs_you_in_words() {
    let rows = expand_rows(&chip_env(1.0, true), "q", &permission(answers()));
    assert!(rows[0].text.contains("●"), "{}", rows[0].text);
    assert!(rows[3].text.contains("[y]"), "{}", rows[3].text);
}

#[test]
fn pads_are_rounded_parts() {
    // 6 + 2 × 12 logical px at 1.75: 11 + 2 × 21 = 53 device px, the sum of rounded parts
    let c = Comp::Row {
        kind: RowKind::Tree,
        depth: 2,
        twisty: None,
        text: "a".into(),
        state: State::Selected,
        icon: None,
        action: None,
    };
    let r = &expand_rows(
        &KitEnv {
            scale: 1.75,
            tty: false,
            glyphs: &[],
            ascii: false,
            density: Density::Comfortable,
            icons: None,
        },
        "k",
        &c,
    )[0];
    assert_eq!(r.spaces, vec![(0, 53, 0), (2, 11, 0)]);
    // the row's own face (the UI font) under the state's
    assert_eq!(
        r.runs,
        vec![
            (0, 3, FaceId::KitRow.name().to_owned()),
            (0, 3, FaceId::Selected.name().to_owned())
        ]
    );
    assert_eq!(r.height, Some(crate::RowHeight { lines: 1, unit: 46 }));
}

#[test]
fn twisty_and_icon_are_images_where_the_env_draws_icons() {
    // a tree row with an open twisty and a folder icon: two images (16 px at 1.25: 20) each with the row's gap
    // after it (6 at 1.25: 8); without icons, the chevron's glyph and a space, and an icon with no glyph is left out
    let c = Comp::Row {
        kind: RowKind::Tree,
        depth: 0,
        twisty: Some(true),
        text: "src".into(),
        state: State::Rest,
        icon: Some("folder".into()),
        action: None,
    };
    let img = |name: &str, px: u32| {
        Some(ImageId {
            hash: if name == "folder" { 2 } else { 1 } * 1000 + u64::from(px),
            epoch: 0,
        })
    };
    let env = |icons| KitEnv {
        scale: 1.25,
        tty: false,
        glyphs: &[],
        ascii: false,
        density: Density::Comfortable,
        icons,
    };
    let r = &expand_rows(&env(Some(Icons(&img))), "k", &c)[0];
    let ids: Vec<u64> = r.images.iter().map(|(_, id, _)| id.hash).collect();
    assert_eq!(ids, vec![1020, 2020]);
    assert_eq!(r.images[0].0, 1);
    assert_eq!(r.spaces, vec![(0, 8, 0), (2, 8, 0), (4, 8, 0), (8, 8, 0)]);
    assert_eq!(r.text, "     src ");
    let plain = &expand_rows(&env(None), "k", &c)[0];
    assert!(plain.images.is_empty());
    assert_eq!(plain.text, " ⌄ src ");
    // the twisty (image or glyph) in the subtle role, the icon in the row's colours (the mockups' chevrons)
    let subtle = |r: &Row| {
        r.runs
            .iter()
            .filter(|x| x.2 == FaceId::TextSubtle.name())
            .map(|x| (x.0, x.1))
            .collect::<Vec<_>>()
    };
    assert_eq!(subtle(r), vec![(1, 2)]);
    assert_eq!(subtle(plain), vec![(1, 2)]);
}

fn chip_env(scale: f32, tty: bool) -> KitEnv<'static> {
    KitEnv {
        scale,
        tty,
        glyphs: &[],
        ascii: false,
        density: Density::Comfortable,
        icons: None,
    }
}

#[test]
fn a_chip_is_its_label_between_two_pads_in_its_kit_face() {
    // 7 + label + 7 logical px at 1.25: 9 device px a side; the tone's soft face over all of it
    let c = Comp::Chip {
        label: "ok".into(),
        tone: Tone::Ok,
        fill: ChipFill::Soft,
        icon: None,
        state: State::Rest,
        action: None,
    };
    let r = &expand_rows(&chip_env(1.25, false), "k", &c)[0];
    assert_eq!(r.text, " ok ");
    assert_eq!(r.spaces, vec![(0, 9, 0), (3, 9, 0)]);
    assert_eq!(
        r.runs,
        vec![(0, 4, FaceId::KitChipOkSoft.name().to_owned())]
    );
    // the solid fill is another face; a terminal is the label between spaces
    let solid = Comp::Chip {
        label: "ok".into(),
        tone: Tone::Ok,
        fill: ChipFill::Solid,
        icon: None,
        state: State::Rest,
        action: None,
    };
    let r = &expand_rows(&chip_env(1.0, true), "k", &solid)[0];
    assert_eq!(r.text, " ok ");
    assert!(r.spaces.is_empty());
    assert_eq!(
        r.runs,
        vec![(0, 4, FaceId::KitChipOkSolid.name().to_owned())]
    );
}

#[test]
fn an_agent_chip_has_the_agents_colour_on_its_text() {
    let c = Comp::Chip {
        label: "fix".into(),
        tone: Tone::Agent(3),
        fill: ChipFill::Soft,
        icon: None,
        state: State::Rest,
        action: None,
    };
    let r = &expand_rows(&chip_env(1.0, false), "k", &c)[0];
    assert_eq!(
        r.runs,
        vec![
            (0, 5, FaceId::KitChipNeutralSoft.name().to_owned()),
            (1, 4, FaceId::Agent3.name().to_owned())
        ]
    );
}

#[test]
fn a_status_dot_has_its_word_when_asked_and_on_a_terminal() {
    let c = |word| Comp::StatusDot {
        status: Status::NeedsYou,
        word,
    };
    let gui = &expand_rows(&chip_env(1.0, false), "k", &c(false))[0];
    assert_eq!(gui.text, "●");
    let gui = &expand_rows(&chip_env(1.0, false), "k", &c(true))[0];
    assert_eq!(gui.text, "● needs you");
    // an ASCII terminal: the dot's ASCII form and its word
    let ascii = vec![("dot".to_owned(), "*".to_owned())];
    let env = KitEnv {
        glyphs: &ascii,
        ..chip_env(1.0, true)
    };
    assert_eq!(expand_rows(&env, "k", &c(false))[0].text, "* needs you");
    assert_eq!(
        expand_rows(&env, "k", &c(true))[0].runs,
        vec![(0, 11, FaceId::KitStatusDotNeedsYou.name().to_owned())]
    );
}

#[test]
fn work_cards_are_kit_cards() {
    // the rows of one card get the ring face of their shape under their own runs: single, top/bottom, top/mid/bottom
    let env = KitEnv {
        scale: 1.0,
        tty: false,
        glyphs: &[],
        ascii: false,
        density: Density::Comfortable,
        icons: None,
    };
    let row = |k: &str| {
        let mut b = RowBuilder::new(k);
        b.push("ab", Some(FaceId::TextMuted.name()));
        b.finish()
    };
    let faces = |kind, n: usize| -> Vec<String> {
        card_rows(&env, kind, (0..n).map(|i| row(&i.to_string())).collect())
            .iter()
            .map(|r| r.runs.last().unwrap().2.clone())
            .collect()
    };
    assert_eq!(
        faces(CardKind::Plain, 1),
        vec![FaceId::KitCardPlainSingle.name()]
    );
    assert_eq!(
        faces(CardKind::Selected, 3),
        vec![
            FaceId::KitCardSelectedTop.name(),
            FaceId::KitCardSelectedMid.name(),
            FaceId::KitCardSelectedBottom.name()
        ]
    );
    // under the row's own run: the row's face stays first, the ring covers the whole text
    let r = &card_rows(&env, CardKind::NeedsYou, vec![row("k")])[0];
    assert_eq!(r.runs[0].2, FaceId::TextMuted.name());
    assert_eq!(
        r.runs[1],
        (0, 2, FaceId::KitCardNeedsYouSingle.name().to_owned())
    );
    assert_eq!(CardShape::of(0, 2), CardShape::Top);
    assert_eq!(CardShape::of(1, 2), CardShape::Bottom);
}

fn range_env(scale: f32, tty: bool) -> KitEnv<'static> {
    KitEnv {
        scale,
        tty,
        glyphs: &[],
        density: Density::Comfortable,
        icons: None,
        ascii: false,
    }
}

fn range(variant: RangeVariant, spans: RangeSpans, state: RangeState) -> Comp {
    Comp::RangeBar {
        variant,
        from: 0.0,
        to: 100.0,
        spans,
        state,
        label: "build: on track".into(),
        width: 200,
    }
}

#[test]
fn range_bar_pixel_stops_at_scale_1_25() {
    // 200 logical px at 1.25 = 250 device px; done to 40, p50 to 60, p90 to 80 of 100: 100, 150, 200 px; the parts
    // are spaces 12.5 -> 13 px tall (10 logical), the rest of the bar a gap
    let c = range(
        RangeVariant::Schedule,
        RangeSpans {
            done_to: Some(40.0),
            p50: Some(60.0),
            p90: Some(80.0),
            ..RangeSpans::default()
        },
        RangeState::OnTrack,
    );
    let r = &expand_rows(&range_env(1.25, false), "k", &c)[0];
    assert_eq!(
        r.spaces,
        vec![(0, 100, 13), (1, 50, 13), (2, 50, 13), (3, 50, 0)]
    );
    assert_eq!(
        r.runs,
        vec![
            (0, 1, FaceId::KitRangeBar.name().to_owned()),
            (1, 2, FaceId::KitRangeBarForecast.name().to_owned()),
            (2, 3, FaceId::KitRangeBarTail.name().to_owned())
        ]
    );
    assert!(r.props.iter().any(|p| p.2 == "help-echo"));
}

#[test]
fn a_tiny_span_is_two_px() {
    // a span of 1 % of 100 px is 1 px: drawn 2
    let c = Comp::RangeBar {
        variant: RangeVariant::Segment(SegKind::Edit),
        from: 0.0,
        to: 100.0,
        spans: RangeSpans::default(),
        state: RangeState::OnTrack,
        label: String::new(),
        width: 100,
    };
    let tiny = Comp::RangeBar {
        variant: RangeVariant::Cost,
        from: 0.0,
        to: 1000.0,
        spans: RangeSpans {
            p50: Some(1.0),
            ..RangeSpans::default()
        },
        state: RangeState::OnTrack,
        label: String::new(),
        width: 100,
    };
    let r = &expand_rows(&range_env(1.0, false), "k", &tiny)[0];
    assert_eq!(r.spaces[0].1, 2, "{:?}", r.spaces);
    let r = &expand_rows(&range_env(1.0, false), "k", &c)[0];
    assert_eq!(r.spaces, vec![(0, 100, 10)]);
}

#[test]
fn seg_face_is_a_kit_face() {
    for (k, f) in [
        (SegKind::Read, FaceId::KitRangeBarSegRead),
        (SegKind::Think, FaceId::KitRangeBarSegThink),
        (SegKind::WaitMachine, FaceId::KitRangeBarSegWait),
        (SegKind::Stalled, FaceId::KitRangeBarLate),
    ] {
        assert_eq!(k.face(), f);
    }
}

#[test]
fn a_terminal_range_bar_is_cells_and_a_late_one_says_so() {
    // 80 logical px: 10 cells; done to 30 %: 3 cells of █, to p50 (50 %) two of ▓, the tail of ░
    let c = range(
        RangeVariant::Schedule,
        RangeSpans {
            done_to: Some(30.0),
            p50: Some(50.0),
            p90: Some(100.0),
            ..RangeSpans::default()
        },
        RangeState::Late,
    );
    let c = match c {
        Comp::RangeBar {
            variant,
            from,
            to,
            spans,
            state,
            label,
            ..
        } => Comp::RangeBar {
            variant,
            from,
            to,
            spans,
            state,
            label,
            width: 80,
        },
        c => c,
    };
    let r = &expand_rows(&range_env(1.0, true), "k", &c)[0];
    assert_eq!(r.text, "███▓▓░░░░░▌ late");
    let ascii = vec![
        ("bar-full".to_owned(), "#".to_owned()),
        ("range-light".to_owned(), "=".to_owned()),
        ("bar-empty".to_owned(), "-".to_owned()),
        ("range-late".to_owned(), "!".to_owned()),
    ];
    let env = KitEnv {
        glyphs: &ascii,
        ..range_env(1.0, true)
    };
    assert_eq!(expand_rows(&env, "k", &c)[0].text, "###==-----! late");
}

#[test]
fn a_terminal_segment_has_its_letter() {
    let c = Comp::RangeBar {
        variant: RangeVariant::Segment(SegKind::WaitYou),
        from: 0.0,
        to: 10.0,
        spans: RangeSpans::default(),
        state: RangeState::OnTrack,
        label: String::new(),
        width: 32,
    };
    assert_eq!(expand_rows(&range_env(1.0, true), "k", &c)[0].text, "Y███");
    let think = Comp::RangeBar {
        variant: RangeVariant::Segment(SegKind::Think),
        from: 0.0,
        to: 10.0,
        spans: RangeSpans::default(),
        state: RangeState::OnTrack,
        label: String::new(),
        width: 16,
    };
    assert_eq!(
        expand_rows(&range_env(1.0, true), "k", &think)[0].text,
        "·█"
    );
}

#[test]
fn a_time_axis_labels_its_ticks_in_the_zone_and_marks_now() {
    // 2026-11-18 00:00 UTC is 1_794_960_000; the zone +05:30 reads 05:30; ticks every hour for 3 hours at 100 px
    let t0 = 1_794_960_000.0;
    let c = Comp::TimeAxis {
        from: t0,
        to: t0 + 10_800.0,
        step: 3600.0,
        zone: Zone(330),
        now: Some(t0 + 5400.0),
        level: AxisLevel::Hour,
        width: 120,
    };
    let r = &expand_rows(&range_env(1.0, false), "k", &c)[0];
    assert_eq!(r.text, " 05:30 06:30 │ 07:30 08:30");
    assert_eq!(
        r.stops.iter().map(|s| s.1).collect::<Vec<_>>(),
        vec![0, 40, 60, 80, 120]
    );
    assert_eq!(axis_label(t0, Zone(0), AxisLevel::Day), "Wed");
    assert_eq!(axis_label(t0, Zone(0), AxisLevel::Week), "Nov 18");
}

#[test]
fn the_now_line_is_a_one_px_focus_stop() {
    let c = Comp::NowStop {
        at: 25.0,
        from: 0.0,
        to: 100.0,
        width: 200,
    };
    let r = &expand_rows(&range_env(2.0, false), "k", &c)[0];
    assert_eq!(r.stops, vec![(0, 100)]);
    assert_eq!(r.spaces, vec![(1, 2, 0)]);
    assert_eq!(r.runs, vec![(1, 2, FaceId::Focus.name().to_owned())]);
}

#[test]
fn diff_block_rows_are_parts_in_the_cards_ring() {
    // head, then each hunk's `@@` row and lines: every row in its part's face, the card's ring over it, open between rows
    let env = KitEnv {
        scale: 1.0,
        tty: false,
        glyphs: &[],
        density: Density::Comfortable,
        icons: None,
        ascii: false,
    };
    let block = Comp::DiffBlock {
        file: "a.rs".into(),
        added: 1,
        removed: 1,
        hunks: vec![Hunk {
            header: "@@ -1 +1 @@".into(),
            lines: vec![
                (DiffLine::Del, 1, "old".into()),
                (DiffLine::Add, 1, "new".into()),
                (DiffLine::Ctx, 2, "same".into()),
            ],
        }],
        buttons: vec![(
            "Accept".into(),
            Action {
                kind: "kit-test".into(),
                args: vec![],
            },
        )],
        icon: None,
        width: None,
    };
    let rows = expand_rows(&env, "d", &block);
    assert_eq!(rows.len(), 5);
    let part_face = |i: usize| {
        rows[i]
            .runs
            .iter()
            .map(|r| r.2.as_str())
            .find(|f| f.contains("diff-block"))
    };
    assert_eq!(part_face(0), Some(FaceId::KitDiffBlockHead.name()));
    assert_eq!(part_face(1), Some(FaceId::KitDiffBlockHunk.name()));
    assert_eq!(part_face(2), Some(FaceId::KitDiffBlockDel.name()));
    assert_eq!(part_face(3), Some(FaceId::KitDiffBlockAdd.name()));
    assert_eq!(part_face(4), Some(FaceId::KitDiffBlockCtx.name()));
    assert_eq!(rows[2].text.trim(), "1 - old");
    assert!(rows[0].text.contains("Accept"));
    assert!(rows[0].props.iter().any(|p| p.2 == "drgnx-action"));
    let ring = |i: usize| rows[i].runs.last().unwrap().2.clone();
    assert_eq!(ring(0), FaceId::KitCardPlainTop.name());
    assert_eq!(ring(2), FaceId::KitCardPlainMid.name());
    assert_eq!(ring(4), FaceId::KitCardPlainBottom.name());
}

#[test]
fn toast_is_a_status_dot_the_text_and_kit_buttons() {
    let env = KitEnv {
        scale: 1.0,
        tty: false,
        glyphs: &[],
        density: Density::Comfortable,
        icons: None,
        ascii: false,
    };
    let act = |k: &str| Action {
        kind: k.into(),
        args: vec![],
    };
    let row = |tone, buttons| {
        let mut b = RowBuilder::new("t");
        expand(
            &mut b,
            &env,
            &Comp::Toast {
                tone,
                text: "Disk is nearly full".into(),
                buttons,
            },
        );
        b.finish()
    };
    let r = row(
        ToastTone::Warn,
        vec![
            ("Show".into(), act("show")),
            ("Dismiss".into(), act("dismiss")),
        ],
    );
    assert!(
        r.text.contains("Disk is nearly full")
            && r.text.contains("Show")
            && r.text.contains("Dismiss")
    );
    // the toast's frame face under the text, a kit button's action on each button
    assert!(r.runs.iter().any(|(_, _, f)| f == FaceId::KitToast.name()));
    assert_eq!(r.props.iter().filter(|p| p.2 == "drgnx-action").count(), 2);
    // each tone's dot is the status dot's: info running, warn needs you, error error
    let dot = |tone| {
        let r = row(tone, vec![]);
        r.runs.iter().map(|(_, _, f)| f.clone()).collect::<Vec<_>>()
    };
    assert!(dot(ToastTone::Info).contains(&FaceId::KitStatusDotRunning.name().to_owned()));
    assert!(dot(ToastTone::Warn).contains(&FaceId::KitStatusDotNeedsYou.name().to_owned()));
    assert!(dot(ToastTone::Error).contains(&FaceId::KitStatusDotError.name().to_owned()));
}

struct Mono;
impl fit::Measure for Mono {
    fn advance(&self, _role: &str, _ch: char) -> Option<f32> {
        Some(8.0)
    }
    fn fallback(&self, _role: &str) -> f32 {
        8.0
    }
}

fn head_block(file: &str, width: Option<u32>) -> Comp {
    Comp::DiffBlock {
        file: file.into(),
        added: 2,
        removed: 1,
        hunks: vec![],
        buttons: ["Reject", "Accept"]
            .iter()
            .map(|l| {
                (
                    (*l).to_owned(),
                    Action {
                        kind: "kit-test".into(),
                        args: vec![],
                    },
                )
            })
            .collect(),
        icon: Some("file-code".into()),
        width,
    }
}

#[test]
fn diff_block_head_has_an_icon_and_fits_its_name_to_the_room() {
    let image = |_: &str, _: u32| Some(ImageId { hash: 7, epoch: 1 });
    let mut env = KitEnv {
        scale: 1.0,
        tty: false,
        glyphs: &[],
        density: Density::Comfortable,
        icons: None,
        ascii: false,
    };
    let name = "core/a-long-directory/drgnx-gateway.el";
    // no icon image: the glyph; room enough: the whole name
    let wide = diff_block_rows(&env, "d", &head_block(name, Some(600)), &Mono);
    assert!(wide[0].text.contains(name) && wide[0].text.contains('\u{25a4}'));
    // an icon image: the row names it
    env.icons = Some(Icons(&image));
    let wide = diff_block_rows(&env, "d", &head_block(name, Some(600)), &Mono);
    assert_eq!(wide[0].images.len(), 1);
    // a narrow window: the name gives way (an ellipsis), the counts and both buttons stay
    let narrow = diff_block_rows(&env, "d", &head_block(name, Some(300)), &Mono);
    let t = &narrow[0].text;
    assert!(!t.contains(name) && t.contains('\u{2026}'), "{t}");
    assert!(
        t.contains("+2") && t.contains("Reject") && t.contains("Accept"),
        "{t}"
    );
    // no room at all: no name, the buttons stay
    let none = diff_block_rows(&env, "d", &head_block(name, Some(100)), &Mono);
    assert!(!none[0].text.contains("core") && none[0].text.contains("Accept"));
    // no width: the whole name, as `expand` draws it
    assert!(
        diff_block_rows(&env, "d", &head_block(name, None), &Mono)[0]
            .text
            .contains(name)
    );
}

#[test]
fn roomy_env_indents_14() {
    // a tree level is the density's `tree-indent`: 12 at comfortable, 14 at roomy
    let at = |density| {
        expand_rows(
            &KitEnv {
                scale: 1.0,
                tty: false,
                glyphs: &[],
                ascii: false,
                density,
                icons: None,
            },
            "k",
            &row(None),
        )[0]
        .spaces[0]
            .1
    };
    assert_eq!(at(Density::Comfortable), 6 + 12);
    assert_eq!(at(Density::Roomy), 6 + 14);
    // on the wire, its name; none is comfortable
    assert_eq!(serde_json::to_value(Density::Roomy).unwrap(), "roomy");
    assert_eq!(
        serde_json::from_value::<Density>("compact".into()).unwrap(),
        Density::Compact
    );
    assert_eq!(Density::default(), Density::Comfortable);
}

fn meter_at(scale: f32, spent: f64, limit: Option<f64>, state: MeterState, text: &str) -> Row {
    let env = KitEnv {
        scale,
        tty: false,
        glyphs: &[],
        ascii: false,
        density: Density::Comfortable,
        icons: None,
    };
    let c = Comp::Meter {
        spent,
        limit,
        unit: MeterUnit::Usd,
        forecast: None,
        state,
        size: MeterSize::Card,
        width: 120,
        text: text.into(),
    };
    expand_rows(&env, "m", &c).remove(0)
}

/// The fill is SPENT over LIMIT of the bar's device px, rounded half up, then the track; a spend past the limit
/// fills it; no limit, no bar.
#[test]
fn meter_fill_follows_spent_over_limit() {
    for scale in [1.0, 1.25, 2.0] {
        let total = px(120, scale);
        let h = px(3, scale);
        for (spent, limit) in [
            (31.0, 40.0),
            (10.0, 40.0),
            (1.0, 3.0),
            (50.0, 40.0),
            (0.0, 7.0),
        ] {
            let r = meter_at(scale, spent, Some(limit), MeterState::Ok, "x");
            let fill = round_half_up(f64::from(total) * (spent / limit).min(1.0));
            let bar: Vec<(u32, u32)> = r
                .spaces
                .iter()
                .filter(|s| s.2 > 0)
                .map(|s| (s.1, s.2))
                .collect();
            let want: Vec<(u32, u32)> = [(fill, h), (total - fill, h)]
                .into_iter()
                .filter(|p| p.0 > 0)
                .collect();
            assert_eq!(bar, want, "{spent} of {limit} at {scale}");
        }
    }
    assert!(
        meter_at(1.0, 12.0, None, MeterState::None, "$12")
            .spaces
            .is_empty()
    );
}

/// The text is the hub's, as it came: the kit adds only its separator and the state's word.
#[test]
fn meter_text_is_never_converted() {
    let r = meter_at(
        1.0,
        36.0,
        Some(40.0),
        MeterState::Nearing,
        "≈$36 / $40 est.",
    );
    assert!(r.text.ends_with("≈$36 / $40 est. · 90 %"), "{}", r.text);
    let r = meter_at(1.0, 12.0, None, MeterState::None, "$12");
    assert_eq!(r.text, "$12 · no limit");
    let r = meter_at(1.0, 31.0, Some(40.0), MeterState::Ok, "31 % wk");
    assert!(r.text.ends_with(" 31 % wk"), "{}", r.text);
}
fn input(lines: InputLines, text: &str) -> Comp {
    Comp::TextInput {
        text: text.into(),
        placeholder: "Request changes".into(),
        lines,
        chips: Vec::new(),
        focused: false,
        state: State::Rest,
    }
}

fn plain_env() -> KitEnv<'static> {
    KitEnv {
        scale: 1.0,
        tty: false,
        glyphs: &[],
        ascii: false,
        density: Density::Comfortable,
        icons: None,
    }
}

#[test]
fn text_input_multi_line_is_rows() {
    let env = plain_env();
    // one line of text still has two rows; three lines have three, in a card's shapes, keys KEY/0, KEY/1…
    let two = expand_rows(&env, "k", &input(InputLines::Multi, "a"));
    assert_eq!(
        two.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        ["k/0", "k/1"]
    );
    let three = expand_rows(&env, "k", &input(InputLines::Multi, "a\nb\nc"));
    let faces: Vec<&str> = three
        .iter()
        .map(|r| r.runs.last().expect("the field's face").2.as_str())
        .collect();
    assert_eq!(
        faces,
        [
            FaceId::KitTextInputMultiTop.name(),
            FaceId::KitTextInputMultiMid.name(),
            FaceId::KitTextInputMultiBottom.name()
        ]
    );
    assert!(three[1].text.contains('b') && three[2].text.contains('c'));
    // a single field is one row, 28 px tall
    let one = expand_rows(&env, "k", &input(InputLines::Single, "a\nb"));
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].height, Some(crate::RowHeight { lines: 1, unit: 28 }));
}

#[test]
fn text_input_chip_close_carries_remove() {
    let remove = Action {
        kind: "composer-chip-remove".into(),
        args: vec![Value::String("kit.rs".into())],
    };
    let c = Comp::TextInput {
        text: String::new(),
        placeholder: "Ask".into(),
        lines: InputLines::Single,
        chips: vec![InputChip {
            label: "kit.rs".into(),
            tone: Tone::Neutral,
            remove: remove.clone(),
        }],
        focused: false,
        state: State::Rest,
    };
    let r = &expand_rows(&plain_env(), "k", &c)[0];
    let (from, to, _, v) = r
        .props
        .iter()
        .find(|p| p.2 == "drgnx-action")
        .expect("the close mark's action");
    assert_eq!(v, &serde_json::json!(["composer-chip-remove", "kit.rs"]));
    // the action covers the gap before the close mark, the mark in its two slots and the chip's end pad: five
    // characters, the mark the middle one, at least 24 px of spaces and mark
    assert_eq!(to - from, 5);
    assert_eq!(r.text.chars().nth(*from as usize + 2), Some('×'));
    let pads: u32 = r
        .spaces
        .iter()
        .filter(|s| (*from..*to).contains(&s.0))
        .map(|s| s.1)
        .sum();
    assert!(pads >= 16, "the remove target's padding: {pads} px");
}

//! An extension's bindings: prefix checks within one context, shadowing between extensions, and the user's own level
//! that rebinds or unbinds an extension's chord without touching the extension.

use std::sync::{Arc, Mutex};

use lykill::{KeyContext, KeyEvent, Keymap, Resolution, WantedState, parse_chord};

fn chord(s: &str) -> Vec<KeyEvent> {
    parse_chord(s).expect("a chord")
}

fn ext(name: &str) -> bod::Origin {
    bod::Origin::Extension(name.into())
}

fn run(k: &Keymap, c: &str) -> Resolution {
    k.resolve(&chord(c), &KeyContext::new())
}

fn rust() -> KeyContext {
    KeyContext::new().with("language", "rust")
}

#[test]
fn a_prefix_in_another_context_does_not_refuse_a_binding() {
    let mut k = Keymap::new();
    k.bind("C-x C-f", "find-file", "language == go")
        .expect("go's");
    // `C-x` in Rust is not a prefix of anything in Rust
    k.bind_by(&ext("vim"), "C-x", "vim-cut", "language == rust")
        .expect("another context");
    assert_eq!(
        k.resolve(&chord("C-x"), &rust()),
        Resolution::Command("vim-cut".into())
    );
    // and the same chord in the same context is refused
    k.bind("C-w C-q", "close-all", "language == rust")
        .expect("rust's");
    let e = k
        .bind_by(&ext("vim"), "C-w", "vim-win", "language == rust")
        .expect_err("a prefix in its own context");
    assert_eq!(e.kind(), villa::Kind::Refused);
}

#[test]
fn a_profile_layered_in_another_context_drops_nothing() {
    let mut k = Keymap::new();
    k.bind_by(&ext("vim"), "C-y", "vim-yank", "language == rust")
        .expect("bound");
    let (go, _) = lykill::Profile::parse(
        "go",
        b"schema = 1\n[[bind]]\ncommand = \"paste\"\nkeys = \"C-y C-z\"\nwhen = \"language == go\"\n",
    )
    .expect("parses");
    assert!(k.layer(&go).is_empty(), "another context");
    assert_eq!(
        k.resolve(&chord("C-y"), &rust()),
        Resolution::Command("vim-yank".into())
    );
    let (rs, _) = lykill::Profile::parse(
        "rs",
        b"schema = 1\n[[bind]]\ncommand = \"paste\"\nkeys = \"C-y C-z\"\nwhen = \"language == rust\"\n",
    )
    .expect("parses");
    assert_eq!(k.layer(&rs).len(), 1, "the same context");
}

#[test]
fn an_extension_cannot_extend_another_extensions_chord() {
    let mut k = Keymap::new();
    k.bind_by(&ext("a"), "C-y", "ext/a/yank", "").expect("A's");
    let e = k
        .bind_by(&ext("b"), "C-y C-z", "ext/b/zap", "")
        .expect_err("B's chord could never be reached");
    assert_eq!(e.kind(), villa::Kind::Refused);
    assert_eq!(run(&k, "C-y C-z"), Resolution::None);
    // a context in which A's chord holds too is refused; one in which it cannot hold is fine
    k.bind_by(&ext("b"), "C-y C-z", "ext/b/zap", "language == rust")
        .expect_err("A's chord holds everywhere");
    k.bind_by(&ext("a"), "C-u", "ext/a/undo", "language == go")
        .expect("in go only");
    k.bind_by(&ext("b"), "C-u C-z", "ext/b/zap", "language == rust")
        .expect("another context");
    assert_eq!(
        k.resolve(&chord("C-u C-z"), &rust()),
        Resolution::Command("ext/b/zap".into())
    );
}

#[test]
fn every_extension_binding_is_kept_with_what_became_of_it() {
    let mut k = Keymap::new();
    k.bind_by(&ext("a"), "C-y", "ext/a/yank", "")
        .expect("bound");
    k.bind_by(&ext("b"), "C-g", "ext/b/evil", "")
        .expect_err("reserved");
    k.bind_by(&ext("b"), "C-y C-z", "ext/b/zap", "")
        .expect_err("clash");
    let (p, _) = lykill::Profile::parse(
        "mine",
        b"schema = 1\n[[bind]]\ncommand = \"x\"\nkeys = \"C-w C-q\"\n",
    )
    .expect("parses");
    k.bind_by(&ext("a"), "C-w", "ext/a/win", "").expect("bound");
    k.layer(&p);
    let state = |ext: &str, c: &str| {
        k.wanted()
            .iter()
            .find(|w| w.extension == ext && w.chord == chord(c))
            .map(|w| w.state.clone())
    };
    assert_eq!(state("a", "C-y"), Some(WantedState::Bound));
    assert!(matches!(state("b", "C-g"), Some(WantedState::Refused(_))));
    assert!(matches!(
        state("b", "C-y C-z"),
        Some(WantedState::Refused(_))
    ));
    assert!(matches!(state("a", "C-w"), Some(WantedState::Dropped(_))));
}

#[test]
fn a_refused_clash_rebound_by_the_user_runs_the_command_on_the_new_chord() {
    saman::entry(|b| {
        let mut k = Keymap::new();
        k.bind_by(&ext("a"), "C-y", "ext/a/yank", "").expect("A's");
        k.bind_by(&ext("b"), "C-y C-z", "ext/b/zap", "")
            .expect_err("clash");
        k.rebind_by_user("ext/b/zap", &chord("C-y C-z"), "C-c z")
            .expect("the user's choice")
            .write(b)
            .expect("no file: nothing to write");
        assert_eq!(run(&k, "C-c z"), Resolution::Command("ext/b/zap".into()));
        assert_eq!(run(&k, "C-y C-z"), Resolution::None);
        let w = k
            .wanted()
            .iter()
            .find(|w| w.command == "ext/b/zap")
            .expect("kept");
        assert_eq!(w.state, WantedState::Rebound(chord("C-c z")));
        assert_eq!(
            w.chord,
            chord("C-y C-z"),
            "what the extension asked is unchanged"
        );
    })
    .unwrap();
}

#[test]
fn the_override_survives_the_extension_reloading() {
    saman::entry(|b| {
        let mut k = Keymap::new();
        k.bind_by(&ext("a"), "C-y", "ext/a/yank", "").expect("A's");
        k.bind_by(&ext("b"), "C-y C-z", "ext/b/zap", "")
            .expect_err("clash");
        k.rebind_by_user("ext/b/zap", &chord("C-y C-z"), "C-c z")
            .expect("rebound")
            .write(b)
            .expect("no file: nothing to write");
        // B reloads and asks again: no refusal, and the command stays on the user's chord
        k.unload_extension("b");
        k.bind_by(&ext("b"), "C-y C-z", "ext/b/zap", "")
            .expect("the user's override applies, there is nothing to refuse");
        assert_eq!(run(&k, "C-c z"), Resolution::Command("ext/b/zap".into()));
        assert_eq!(run(&k, "C-y C-z"), Resolution::None);
        // the keys are the user's, so A's `C-y` is still A's
        assert_eq!(run(&k, "C-y"), Resolution::Command("ext/a/yank".into()));
        // the host that saved the overrides gets them back after a restart
        let saved = k.overrides().to_vec();
        let mut fresh = Keymap::new();
        fresh.set_overrides(saved);
        fresh
            .bind_by(&ext("b"), "C-y C-z", "ext/b/zap", "")
            .expect("applies");
        assert!(matches!(
            fresh.wanted()[0].state,
            WantedState::Rebound(ref to) if *to == chord("C-c z")
        ));
    })
    .unwrap();
}

#[test]
fn the_user_unbinding_an_extension_chord_sticks() {
    saman::entry(|b| {
        let mut k = Keymap::new();
        k.bind_by(&ext("a"), "C-y", "ext/a/yank", "").expect("A's");
        k.unbind_by_user("ext/a/yank", &chord("C-y"))
            .expect("unbound")
            .write(b)
            .expect("no file: nothing to write");
        assert_eq!(run(&k, "C-y"), Resolution::None);
        k.unload_extension("a");
        k.bind_by(&ext("a"), "C-y", "ext/a/yank", "")
            .expect("accepted, not applied");
        assert_eq!(
            run(&k, "C-y"),
            Resolution::None,
            "still unbound after a reload"
        );
        assert_eq!(k.wanted()[0].state, WantedState::Unbound);
    })
    .unwrap();
}

#[test]
fn the_users_level_wins_over_every_extension() {
    saman::entry(|b| {
        let mut k = Keymap::new();
        k.bind_by(&ext("a"), "C-y", "ext/a/yank", "").expect("A's");
        k.bind_by(&ext("b"), "C-t", "ext/b/tab", "").expect("B's");
        k.rebind_by_user("ext/b/tab", &chord("C-t"), "C-y")
            .expect("onto A's chord")
            .write(b)
            .expect("no file: nothing to write");
        assert_eq!(run(&k, "C-y"), Resolution::Command("ext/b/tab".into()));
        assert_eq!(
            run(&k, "C-t"),
            Resolution::None,
            "the extension's own chord is gone"
        );
        // a later extension binding of the same chord is refused
        k.bind_by(&ext("c"), "C-y", "ext/c/other", "")
            .expect_err("the chord is bound");
        assert_eq!(run(&k, "C-y"), Resolution::Command("ext/b/tab".into()));
        // deciding again replaces the earlier decision
        k.rebind_by_user("ext/b/tab", &chord("C-t"), "C-c t")
            .expect("again")
            .write(b)
            .expect("no file: nothing to write");
        assert_eq!(run(&k, "C-c t"), Resolution::Command("ext/b/tab".into()));
        assert_eq!(run(&k, "C-y"), Resolution::Command("ext/a/yank".into()));
        assert_eq!(k.overrides().len(), 1);
    })
    .unwrap();
}

#[test]
fn rebinding_what_no_extension_asked_for_is_not_found() {
    let mut k = Keymap::new();
    let e = k
        .rebind_by_user("ext/a/none", &chord("C-y"), "C-c y")
        .expect_err("nothing asked");
    assert_eq!(e.kind(), villa::Kind::NotFound);
}

#[test]
fn a_decision_is_still_there_after_a_restart() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let file = sb.home().join("config").join("keys.toml");
        {
            let mut k = Keymap::new();
            k.attach_user_file(b, &file).expect("no decisions yet");
            k.bind_by(&ext("a"), "C-y", "ext/a/yank", "").expect("A's");
            k.bind_by(&ext("b"), "C-y C-z", "ext/b/zap", "")
                .expect_err("clash");
            k.bind_by(&ext("c"), "C-t", "ext/c/tab", "language == rust")
                .expect("C's");
            k.rebind_by_user("ext/b/zap", &chord("C-y C-z"), "C-c z")
                .expect("rebound")
                .write(b)
                .expect("written");
            k.unbind_by_user("ext/a/yank", &chord("C-y"))
                .expect("unbound")
                .write(b)
                .expect("written");
            k.rebind_by_user("ext/c/tab", &chord("C-t"), "C-c \"")
                .expect("in its context")
                .write(b)
                .expect("written");
        }
        // a full restart: a fresh keymap from the disk, before any extension has loaded
        let mut k = Keymap::new();
        k.attach_user_file(b, &file).expect("reads");
        assert_eq!(run(&k, "C-c z"), Resolution::Command("ext/b/zap".into()));
        assert_eq!(
            k.resolve(&chord("C-c \""), &rust()),
            Resolution::Command("ext/c/tab".into())
        );
        assert_eq!(
            run(&k, "C-c \""),
            Resolution::None,
            "in the context it was asked for"
        );
        assert_eq!(k.overrides().len(), 3);
        // the extensions load again: nothing is refused and none of their chords is in force
        k.bind_by(&ext("a"), "C-y", "ext/a/yank", "")
            .expect("unbound by the user, accepted");
        k.bind_by(&ext("b"), "C-y C-z", "ext/b/zap", "")
            .expect("rebound, accepted");
        k.bind_by(&ext("c"), "C-t", "ext/c/tab", "language == rust")
            .expect("rebound");
        assert_eq!(run(&k, "C-y"), Resolution::None);
        assert_eq!(run(&k, "C-y C-z"), Resolution::None);
        assert_eq!(k.resolve(&chord("C-t"), &rust()), Resolution::None);
        // a later decision is written too, over the same file
        k.unbind_by_user("ext/b/zap", &chord("C-y C-z"))
            .expect("changed")
            .write(b)
            .expect("written");
        let mut again = Keymap::new();
        again.attach_user_file(b, &file).expect("reads");
        assert_eq!(
            run(&again, "C-c z"),
            Resolution::None,
            "the new decision replaced the old"
        );
    })
    .unwrap();
}

#[test]
fn a_keys_file_that_cannot_be_read_is_refused_not_ignored() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let file = sb.home().join("keys.toml");
    eitri::replace_file(b,
        &file,
        b"schema = 1\n[[override]]\ncommand = \"ext/a/yank\"\nfrom = \"C-y\"\nto = \"nonsense key\"\nwhen = \"\"\n",
    )
    .expect("written");
    let e = Keymap::new()
        .attach_user_file(b, &file)
        .expect_err("a bad chord");
    assert_eq!(e.kind(), villa::Kind::Invalid);
    eitri::replace_file(b, &file, b"not = [keys").expect("written");
    assert!(Keymap::new().attach_user_file(b, &file).is_err());
}).unwrap();
}

#[test]
fn the_user_keys_file_round_trips_in_toml() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let file = sb.home().join("keys.toml");
        {
            let mut k = Keymap::new();
            k.attach_user_file(b, &file).expect("no decisions yet");
            k.bind_by(&ext("a"), "C-y", "ext/a/yank", "").expect("A's");
            k.bind_by(&ext("c"), "C-t", "ext/c/tab", "language == rust")
                .expect("C's");
            k.rebind_by_user("ext/c/tab", &chord("C-t"), "C-c z")
                .expect("rebound")
                .write(b)
                .expect("written");
            k.unbind_by_user("ext/a/yank", &chord("C-y"))
                .expect("unbound")
                .write(b)
                .expect("written");
        }
        let text = eitri::read_string(b, &file, 1 << 16).expect("written");
        let doc: toml_edit::DocumentMut = text.parse().expect("the file is TOML");
        assert_eq!(doc["schema"].as_integer(), Some(1));
        assert_eq!(
            doc["override"].as_array_of_tables().map(|t| t.len()),
            Some(2)
        );
        let mut again = Keymap::new();
        again.attach_user_file(b, &file).expect("reads");
        assert_eq!(again.overrides().len(), 2);
        assert_eq!(
            run(&again, "C-c z"),
            Resolution::None,
            "in its context only"
        );
        assert_eq!(
            again.resolve(&chord("C-c z"), &rust()),
            Resolution::Command("ext/c/tab".into())
        );
    })
    .unwrap();
}

#[test]
fn an_override_named_twice_is_refused_with_both_lines() {
    saman::entry(|b| {
    let sb = raun::Sandbox::new();
    let file = sb.home().join("keys.toml");
    eitri::replace_file(b,
        &file,
        b"schema = 1\n\n[[override]]\ncommand = \"x\"\nfrom = \"C-y\"\nto = \"C-c y\"\nwhen = \"\"\n\n[[override]]\ncommand = \"x\"\nfrom = \"C-t\"\nto = \"C-c t\"\nwhen = \"\"\n",
    )
    .expect("written");
    let e = Keymap::new()
        .attach_user_file(b, &file)
        .expect_err("a command twice");
    let detail = e.detail().unwrap_or_default().to_string();
    assert!(detail.contains("keys.toml:9:"), "{detail}");
    assert!(detail.contains("first at keys.toml:3"), "{detail}");
}).unwrap();
}

#[test]
fn another_schema_is_refused_with_its_line() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let file = sb.home().join("keys.toml");
        eitri::replace_file(b, &file, b"# mine\nschema = 2\n").expect("written");
        let e = Keymap::new()
            .attach_user_file(b, &file)
            .expect_err("schema 2");
        assert!(
            e.detail().unwrap_or_default().contains("keys.toml:2:"),
            "{e:?}"
        );
    })
    .unwrap();
}

/// One decision of the user on a shared keymap, as a host makes it: the change under a short lock, the write with no
/// lock held, both in one turn of the keymap's `user_turn`.
fn rebind_shared(b: &saman::Blocking, k: &Mutex<Keymap>, command: &str, from: &str, to: &str) {
    let turn = saman::lock(k).user_turn();
    let _turn = turn.enter(b);
    let write = saman::lock(k)
        .rebind_by_user(command, &chord(from), to)
        .expect("rebound");
    write.write(b).expect("written");
}

// Catches: `user_keys` that writes only the newest decision, not every override; a `user_turn` that is a new serialiser
// on each call (the second assertion), or not shared by a clone (the third).
#[test]
fn two_rebinds_on_two_threads_both_reach_memory_and_the_file() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let file = sb.home().join("keys.toml");
        let mut k = Keymap::new();
        k.attach_user_file(b, &file).expect("no decisions yet");
        k.bind_by(&ext("a"), "C-y", "ext/a/yank", "").expect("A's");
        k.bind_by(&ext("b"), "C-t", "ext/b/tab", "").expect("B's");
        {
            let turn = k.user_turn();
            let _held = turn.enter(b);
            assert!(k.user_turn().try_enter().is_none(), "one turn per keymap");
            assert!(
                k.clone().user_turn().try_enter().is_none(),
                "a clone writes the same file"
            );
        }
        let k = Arc::new(Mutex::new(k));
        let threads: Vec<_> = [
            ("ext/a/yank", "C-y", "C-c y"),
            ("ext/b/tab", "C-t", "C-c t"),
        ]
        .into_iter()
        .map(|(command, from, to)| {
            let k = Arc::clone(&k);
            saman::spawn_thread("rebind", move |b| rebind_shared(b, &k, command, from, to))
                .expect("spawned")
        })
        .collect();
        for h in threads {
            saman::join(b, h).expect("the rebind ended");
        }
        {
            let k = saman::lock(&k);
            assert_eq!(run(&k, "C-c y"), Resolution::Command("ext/a/yank".into()));
            assert_eq!(run(&k, "C-c t"), Resolution::Command("ext/b/tab".into()));
        }
        let mut again = Keymap::new();
        again.attach_user_file(b, &file).expect("reads");
        assert_eq!(again.overrides().len(), 2, "both decisions are in the file");
        assert_eq!(
            run(&again, "C-c y"),
            Resolution::Command("ext/a/yank".into())
        );
        assert_eq!(
            run(&again, "C-c t"),
            Resolution::Command("ext/b/tab".into())
        );
    })
    .unwrap();
}

// Catches: a `write` that drops the error of a failed write, and a rebind that rolls back or makes no change in memory
// until the write ends (today the decision stays in force and the error says the file was not written).
#[test]
fn a_failed_write_reports_and_the_decision_stays_in_memory() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let plain = sb.home().join("plain");
        eitri::replace_file(b, &plain, b"a file, not a folder").expect("written");
        let file = plain.join("keys.toml");
        let mut k = Keymap::new();
        k.attach_user_file(b, &file).expect("no decisions yet");
        k.bind_by(&ext("a"), "C-y", "ext/a/yank", "").expect("A's");
        let write = k
            .rebind_by_user("ext/a/yank", &chord("C-y"), "C-c y")
            .expect("changed in memory");
        write.write(b).expect_err("the folder is a file");
        assert_eq!(run(&k, "C-c y"), Resolution::Command("ext/a/yank".into()));
        assert_eq!(run(&k, "C-y"), Resolution::None);
        assert_eq!(k.overrides().len(), 1);
    })
    .unwrap();
}

#[test]
fn a_chord_is_written_so_it_reads_back_the_same() {
    for c in [
        "C-x C-f", "M-x", "C-S-a", "s-k", "RET", "TAB", "SPC", "<f5>", "C-<up>", "M-pageup", "C--",
        "C-c \"",
    ] {
        let keys = chord(c);
        assert_eq!(chord(&lykill::format_chord(&keys)), keys, "{c}");
    }
}

#[test]
fn an_extension_cannot_take_a_chord_that_overlaps_a_bound_one() {
    let mut k = Keymap::new();
    k.bind("C-s", "save", "").expect("the editor's");
    k.bind("C-t", "tab", "language == rust").expect("rust's");
    k.bind("C-y", "go", "language == go").expect("go's");
    let mut taken = Vec::new();
    // equal, in the same context, in a narrower one, and in one that can hold at the same time
    for (chord, when) in [
        ("C-s", ""),
        ("C-s", "view == editor"),
        ("C-t", ""),
        ("C-t", "view == editor"),
    ] {
        match k.bind_by(&ext("vim"), chord, "vim-take", when) {
            Err(e) if e.kind() == villa::Kind::Refused => {}
            other => taken.push(format!("{chord} where `{when}`: {other:?}")),
        }
    }
    assert!(taken.is_empty(), "{taken:#?}");
    // contexts that cannot both hold do not clash
    k.bind_by(&ext("vim"), "C-y", "vim-yank", "language == rust")
        .expect("another language");
    // nobody takes another extension's chord either
    let e = k
        .bind_by(&ext("other"), "C-y", "other-yank", "language == rust")
        .expect_err("vim's chord");
    assert_eq!(e.kind(), villa::Kind::Refused);
}

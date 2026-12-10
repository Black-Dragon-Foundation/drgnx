//! `smidja` as functions over data: an intent is one transaction whose changes, written to a store, give the data the
//! intent made, and the crate keeps no state of its own. test-pattern: plain cases over a `Draft` that stands for the
//! store; the scan reads the crate's own sources.
mod fixture;
use fixture::*;
use smidja::read::apply;
use smidja::*;

#[test]
fn an_intent_is_one_transaction_whose_changes_are_the_whole_difference() {
    let (store, w) = wb_1920();
    let (opened, changes) = transact(&store, |d| {
        d.open(w, file("a"), How::Pin, OpenOpts::default(), U)
            .map(|(_, t)| t)
    })
    .expect("the open");
    let tab = opened.expect("a tab");
    assert!(
        changes
            .iter()
            .any(|c| matches!(c, Change::Tab(t) if t.id == tab)),
        "the new tab is a change: {changes:?}"
    );
    assert!(
        changes.iter().any(|c| matches!(c, Change::Group(_))),
        "its group changed too"
    );
    assert_eq!(
        changes
            .iter()
            .filter(|c| matches!(c, Change::Rest(_)))
            .count(),
        1,
        "the version and the shared parts are one change"
    );
    // a store that applies the changes holds what the intent made
    let after = Draft::from_parts(apply(store.clone().into_parts(), &changes));
    let mut direct = store.clone();
    direct
        .open(w, file("a"), How::Pin, OpenOpts::default(), U)
        .expect("the open");
    assert_eq!(after, direct);
}

#[test]
fn a_refused_intent_changes_nothing() {
    let (store, w) = wb_1920();
    let before = store.clone();
    let refused = transact(&store, |d| {
        d.open(w, file("a"), How::Pin, OpenOpts::default(), U)?;
        // the rest of the intent is refused: no such group
        d.close_group(GroupId(9999), U).map(|_| ())
    });
    assert!(refused.is_err());
    assert_eq!(store, before, "the store was only read");
}

#[test]
fn closing_the_last_tab_of_a_group_is_a_gone_change() {
    let (store, w) = wb_1920();
    let (_, changes) = transact(&store, |d| {
        let g = d.active_group(w).expect("a group");
        d.open(w, file("a"), How::Pin, OpenOpts::default(), U)?;
        d.open(w, file("b"), How::Pin, OpenOpts::default(), U)?;
        let (_, g2) = d.split(g, Side::Right, U)?;
        d.close_group(g2, U).map(|_| ())
    })
    .expect("the intents");
    // the group made and closed in one call never reached the store
    let data = apply(store.clone().into_parts(), &changes);
    assert!(
        data.groups.values().all(|g| !g.tabs.is_empty()),
        "{:?}",
        data.groups
    );
}

/// `smidja` keeps no state: no lock, no cell, no static, no global in its sources.
#[test]
fn smidja_holds_no_state() {
    saman::entry(|b| {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = Vec::new();
        for entry in eitri::fs::read_dir(b, &src).expect("the sources") {
            let path = entry.expect("an entry").path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let text = eitri::read_string(b, &path, 4 << 20).expect("a source");
            for (n, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                for banned in [
                    "Mutex",
                    "RwLock",
                    "RefCell",
                    "Cell<",
                    "OnceLock",
                    "OnceCell",
                    "LazyLock",
                    "thread_local!",
                    "static ",
                    "AtomicU",
                    "AtomicI",
                    "AtomicBool",
                ] {
                    // `&'static str` is a lifetime, not a static item
                    let hit = if banned == "static " {
                        code.trim_start().starts_with("static ")
                            || code.trim_start().starts_with("pub static ")
                    } else {
                        code.contains(banned)
                    };
                    if hit {
                        found.push(format!(
                            "{}:{}: {}",
                            path.file_name().and_then(|f| f.to_str()).unwrap_or("?"),
                            n + 1,
                            line.trim()
                        ));
                    }
                }
            }
        }
        assert!(
            found.is_empty(),
            "smidja holds state:\n{}",
            found.join("\n")
        );
    })
    .unwrap();
}

/// The kit rule: `smidja`'s manifest names no editor crate and no store.
#[test]
fn smidja_has_no_editor_dependency() {
    saman::entry(|b| {
        let manifest = eitri::read_string(
            b,
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
            1 << 20,
        )
        .expect("the manifest");
        let deps: Vec<&str> = manifest
            .split("[dependencies]")
            .nth(1)
            .and_then(|d| d.split("\n[").next())
            .expect("a dependencies table")
            .lines()
            .filter_map(|l| l.split('=').next())
            .map(str::trim)
            .filter(|n| !n.is_empty() && !n.starts_with('#'))
            .collect();
        for editor in [
            "sja",
            "hlidskjalf",
            "runstav",
            "erindi",
            "tafl",
            "mynd",
            "ratatoskr",
        ] {
            assert!(
                !deps.contains(&editor),
                "smidja depends on {editor}: {deps:?}"
            );
        }
    })
    .unwrap();
}

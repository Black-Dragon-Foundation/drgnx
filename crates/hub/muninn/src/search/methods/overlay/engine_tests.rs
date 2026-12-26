//! The hub's wiring of meaning search over overlay texts (`methods/overlay.rs`, `methods/denied.rs`) along the real path
//! of the local engine: the real hub, the engine's owner, its pool and a `llama-server` that is the mock. The mock
//! answers the engine's self-check with the reference vector, so the hub takes it for a real engine. No GPU is read or
//! used: the machine is fixed.
//!
//! test-pattern: handshake (C): the waits are on what the hub answers and holds, each with a limit; no sleep.

#[cfg(feature = "test-hooks")]
use super::super::engine::tests::git;
use super::super::engine::tests::repo;
use super::super::kit_tests::{FakeHost, rig};
use super::super::{Hub, w};
use crate::search::download::Consent;
use crate::search::{
    engine_install, engine_pick, install, models_root, needs, store_engine_consent,
};
use hattr::host::Reader;
use hrafn::aside::Body;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How long a wait takes at most before the test fails.
const WAIT: Duration = Duration::from_secs(30);

/// A hub whose engine is consented and installed, on a machine with one GPU, and a session whose overlay holds another
/// `a.txt` than the repository.
struct Rig {
    hub: Arc<Hub>,
    host: Arc<FakeHost>,
    root: PathBuf,
    dir: tempfile::TempDir,
    _stores: (urdr::Store, urdr::Store),
}

impl Rig {
    async fn new(b: &saman::Blocking) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, runtime, kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        let search = hub.search.get().expect("the search is set up").clone();
        let dirs = hub.dirs().unwrap();
        let gguf = hrafn_embed::default_gguf();
        let asset = hrafn_embed::engine_for(std::env::consts::OS, std::env::consts::ARCH)
            .expect("an engine for this machine");
        let models = models_root(&dirs.env);
        let cache = models.parent().unwrap().to_path_buf();

        // the model at its size, with no bytes
        let file = engine_install::gguf_path(&models, gguf);
        eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
        eitri::create_exclusive(b, &file, 0o666)
            .map_err(std::io::Error::from)
            .unwrap()
            .set_len(gguf.bytes)
            .unwrap();

        // the engine's program is the mock
        let mock = skuld::workspace_bin("ratatoskr-mock", None, Some("RATATOSKR_MOCK"));
        assert!(
            eitri::fs::present(b, &mock),
            "{} is missing: build it first or name it in RATATOSKR_MOCK",
            mock.display()
        );
        let (text, vector) = gguf.selfcheck().expect("the self-check data reads");
        let dims = vector.len();
        let check = dir.path().join("selfcheck.json");
        eitri::fs::write(
            b,
            &check,
            json!({"text": text, "vector": vector}).to_string(),
        )
        .unwrap();
        let devices = dir.path().join("devices");
        eitri::fs::write(
            b,
            &devices,
            "  Vulkan0: Intel UHD (8192 MiB, 8000 MiB free)\n",
        )
        .unwrap();
        let exe = engine_install::exe_path(asset, &engine_install::dir_for(&cache, asset));
        eitri::fs::create_dir_all(b, exe.parent().unwrap()).unwrap();
        eitri::fs::write(
            b,
            &exe,
            format!(
                "#!/bin/sh\nexec '{}' embed --as llama-server --dims {dims} --devices '{}' --selfcheck '{}' \"$@\"\n",
                mock.display(),
                devices.display(),
                check.display()
            ),
        )
        .unwrap();
        eitri::fs::set_permissions(b, &exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        store_engine_consent(
            &dirs.kept,
            &Consent {
                model: gguf.id.into(),
                bytes: gguf.bytes,
                at: 0.0,
            },
        )
        .await;
        let installs = search.installs();
        installs
            .apply(gguf.id, install::Event::Start(install::By::Download))
            .await
            .unwrap();
        installs
            .apply(
                gguf.id,
                install::Event::Done {
                    sha: "ab".into(),
                    assets: vec![asset.id()],
                },
            )
            .await
            .unwrap();
        *saman::lock(&search.engine.resolver().fixed) = Some(engine_pick::Machine {
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            gpus: vec![engine_pick::HostGpu {
                vendor: engine_pick::Vendor::Intel,
                name: "Intel UHD".into(),
                vram_mib: None,
                integrated: true,
                gfx: None,
            }],
            ..engine_pick::Machine::default()
        });
        // the hub's own look at this machine may be in already
        search.read_machine().await;
        *saman::lock(&host.overlay) = vec![(
            "a.txt".to_owned(),
            Body::Text(Arc::from(&b"fn zulu_only() {}\n"[..])),
        )];
        Rig {
            hub,
            host,
            root,
            dir,
            _stores: (runtime, kept),
        }
    }

    /// The answer in which the overlay's text of `a.txt` is ranked, and its hit. A query does not wait for the step that
    /// makes the vectors, so it is asked until that step is done.
    async fn ranked(&self) -> (w::QueryAnswer, w::Hit) {
        self.ranked_in(&self.root).await
    }

    /// [`Rig::ranked`] for a question about the checkout at ROOT.
    async fn ranked_in(&self, root: &Path) -> (w::QueryAnswer, w::Hit) {
        // `a.txt` is documentation, and a query with no scope answers from code alone
        let q: w::QueryParams = serde_json::from_value(
            json!({"root": root, "text": "zulu", "mode": "meaning", "session": "s1", "scope": "all"}),
        )
        .unwrap();
        let mut last = None;
        let found = stund::real::timeout(WAIT, async {
            loop {
                let a = self.hub.query(&*self.host, &q).await.unwrap();
                if let Some(hit) = a.hits.iter().find(|h| h.path == "a.txt").cloned() {
                    break (a, hit);
                }
                last = Some(a);
                tokio::task::yield_now().await;
            }
        })
        .await;
        found.unwrap_or_else(|_| panic!("the overlay text is never ranked: {last:?}"))
    }

    /// Waits until the hub holds no overlay vector.
    async fn emptied(&self) {
        stund::real::timeout(WAIT, async {
            while self.hub.meaning.used() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the vectors are still held");
    }

    async fn end(self) {
        self.hub.close_projects().await;
        self.host.end().await;
    }
}

fn run(f: impl AsyncFnOnce(&saman::Blocking)) {
    saman::entry(|b| saman::Executor::new(2).unwrap().block_on(f(b))).unwrap();
}

// [C] handshake: search/overlay-text-ranked-by-the-engine
#[test]
fn a_ranked_answer_has_the_overlay_text_and_says_where_it_is_from() {
    run(async |b| {
        let rig = Rig::new(b).await;
        let (answer, hit) = rig.ranked().await;
        assert_eq!(hit.source, Some(w::TextSource::Overlay), "{hit:?}");
        assert!(
            !answer.lag_line.contains("not ranked by meaning"),
            "{}",
            answer.lag_line
        );
        rig.end().await;
    });
}

/// While the index of a second worktree is made, the vectors of its overlay are kept as the ones of that worktree, not of
/// the main checkout that answers meanwhile: they go when the overlay of their own worktree ends.
// [C] handshake: search/overlay-vectors-of-a-worktree-whose-index-is-made
#[cfg(feature = "test-hooks")]
#[test]
fn the_vectors_of_a_worktree_are_its_own_also_while_its_index_is_made() {
    run(async |b| {
        let rig = Rig::new(b).await;
        let main = eitri::fs::canonicalize(b, &rig.root).unwrap();
        git(b, &main, &["worktree", "add", "-q", "-b", "wt", "../wt"]);
        let tree = eitri::fs::canonicalize(b, main.join("../wt")).unwrap();
        *saman::lock(&rig.host.held_in) = Some(tree.clone());
        let project = rig.hub.project(&*rig.host, &main).await.unwrap();
        project.set_gate_wait(Duration::ZERO);
        let hold = project.hold_tree_job();
        let (answer, hit) = rig.ranked_in(&tree).await;
        let owners = rig.hub.meaning.owners();
        hold.let_go();
        rig.end().await;
        // after the end: a hold that nobody lets go keeps the project from its end
        assert_eq!(answer.view.state, "seeding");
        assert_eq!(hit.source, Some(w::TextSource::Overlay), "{hit:?}");
        let of: Vec<_> = owners.iter().map(|o| o.worktree.as_path()).collect();
        assert_eq!(of, [tree.as_path()]);
    });
}

// [C] handshake: search/overlay-vectors-cleared-by-a-deny-change
#[test]
fn a_change_of_the_deny_list_clears_the_overlay_vectors() {
    run(async |b| {
        let rig = Rig::new(b).await;
        rig.ranked().await;
        assert!(rig.hub.meaning.used() > 0, "the hub holds the vectors");
        let dirs = rig.hub.dirs().unwrap();
        let home = rig.dir.path().join("home");
        let config = runstav::paths::config_dir(&dirs.env);
        eitri::fs::create_dir_all(b, &config).unwrap();
        let file = config.join("personal-notes-deny.json");
        let entry = json!({"kind": "file", "path": rig.root.join("private.txt")});
        eitri::fs::write(
            b,
            &file,
            json!({"version": 1, "entries": [entry]}).to_string(),
        )
        .unwrap();
        eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(0o600)).unwrap();
        dirs.deny
            .set(Arc::new(norn::deny::DenyList::load(b, &home, &config)));
        rig.emptied().await;
        rig.end().await;
    });
}

// [C] handshake: search/overlay-vectors-dropped-with-the-overlay
#[test]
fn an_overlay_that_ends_drops_its_vectors() {
    run(async |b| {
        let rig = Rig::new(b).await;
        rig.ranked().await;
        assert!(rig.hub.meaning.used() > 0, "the hub holds the vectors");
        saman::lock(&rig.host.overlay).clear();
        // the hub's bus, and its link to the process of the search: it carries the stores that the search declares, and
        // no other
        let hub = straumr::Bus::new(straumr::Limits::default());
        let streams = straumr::Volatile::new(&hub, straumr::STREAMS, "of-the-hub".into());
        let followed = needs::FOLLOWS
            .iter()
            .map(|store| straumr::Cursor::start(straumr::StoreId::from(*store)));
        let mut link = hub.subscribe(followed);
        let carried = async {
            loop {
                match link.next().await {
                    straumr::Delivery::Change(change) => {
                        rig.host.bus().publish(change);
                    }
                    straumr::Delivery::Resync(straumr::Resync { store, head, .. }) => {
                        rig.host
                            .bus()
                            .register(store, &head.instance_id, head.version);
                    }
                }
            }
        };
        // what the stream store says of the commit that ended the overlay
        streams.transition(straumr::Delta::Streams {
            streams: Default::default(),
            docs: Default::default(),
        });
        tokio::select! {
            () = carried => {}
            () = rig.emptied() => {}
        }
        rig.end().await;
    });
}

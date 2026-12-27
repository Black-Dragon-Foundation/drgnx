//! The intake of the editors' journals as the hub wires it: the hub's own deny list, asked before a file is read, and
//! the intake again when the list changes.
//!
//! test-pattern: world (a hub front over temp folders).

use super::*;

/// The streams service as the hub starts it: with the hub's own deny list, and the intake again when that list changes.
async fn streams_as_the_hub_has_them(w: &World) -> Arc<laekr::streams::Service> {
    let (f, at) = (w.f.clone(), w.dir.path().join("streams"));
    let svc = crate::clock::blocking(move |b| {
        let (bus, disks) = (f.bus.bus().clone(), urdr::disk::Disks::default());
        f.streams.start(b, &at, bus, &disks, &f.tree)
    })
    .await
    .unwrap()
    .unwrap();
    laekr::streams::wire(&w.f, &svc, &w.f.tree);
    svc
}

/// The journal of an editor that opened `path`, which holds `v0\n`, and typed at its end.
async fn typed_in(svc: &laekr::streams::Service, root: &Path, path: PathBuf) {
    let journals = svc.journal_dir(root);
    crate::clock::blocking(move |b| {
        eitri::fs::write(b, &path, "v0\n").unwrap();
        let doc = skra::doc_id_of(&path);
        let j = skra::Journal::open(b, &journals, doc).unwrap();
        j.base(b, doc, skra::content_hash(b"v0\n"), Some(&path))
            .unwrap();
        j.append(
            b,
            &skra::Event {
                id: skra::EventId {
                    writer: skra::WriterId([7; 16]),
                    seq: 0,
                },
                parents: skra::Version::default(),
                task: None,
                time_ms: 1,
                op: skra::Op::Insert {
                    doc,
                    pos: 3,
                    text: "1".into(),
                },
            },
        )
        .unwrap();
        j.sync(b).unwrap();
    })
    .await
    .unwrap();
}

/// What the trunk has for `mine.rs`, or why it gives none.
async fn mine(svc: &laekr::streams::Service, trunk: skra::StreamId) -> Result<Vec<u8>, String> {
    svc.call(move |b, st| {
        st.text(b, trunk, Path::new("mine.rs"))
            .map(Option::unwrap_or_default)
            .map_err(|e| e.to_string())
    })
    .await
    .unwrap()
}

/// Intake asks the hub's deny list before it reads a file: a file on it is not read, and its text is in no stream.
#[test]
fn intake_reads_no_file_that_the_deny_list_keeps_out() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let _kept = w.search_keeps_out(&[&w.root.join("mine.rs")]).await;
        let svc = streams_as_the_hub_has_them(&w).await;
        let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
        typed_in(&svc, &w.root, w.root.join("mine.rs")).await;
        svc.intake_once().await.unwrap();
        let got = mine(&svc, trunk).await;
        assert!(got.is_err(), "not known, with a reason: {got:?}");
        let events = svc
            .call(move |b, st| st.events(b, trunk, None, &skra::Version::default()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(events, Vec::new(), "nothing of the file, and no typing");
        w.f.end_now().await;
    });
}

/// While the list has a problem no file is read; the change that ends the problem runs the intake again by itself.
#[test]
fn intake_reads_again_when_the_deny_list_is_right() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let _kept = w.search_keeps_out(&[]).await;
        let list = runstav::paths::config_dir(&runstav::paths::Env::new(
            &[(stig::HOME_VAR, w.dir.path().join("home").to_str().unwrap())],
            rustix::process::geteuid().as_raw(),
        ))
        .join(norn::deny::DENY_FILE);
        let svc = streams_as_the_hub_has_them(&w).await;
        let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
        let at = list.clone();
        crate::clock::blocking(move |b| eitri::fs::write(b, at, "{ broken").unwrap())
            .await
            .unwrap();
        typed_in(&svc, &w.root, w.root.join("mine.rs")).await;
        svc.intake_once().await.unwrap();
        let got = mine(&svc, trunk).await;
        assert!(
            matches!(&got, Err(why) if why.contains("deny list")),
            "{got:?}"
        );
        let (instance, version) = svc
            .call(|_b, st| (st.instance().to_owned(), st.version().unwrap()))
            .await
            .unwrap();
        let mut heard = w.f.bus.bus().subscribe([straumr::Cursor {
            store: straumr::StoreId::from("streams"),
            instance_id: instance,
            version,
        }]);
        crate::clock::blocking(move |b| {
            eitri::fs::write(b, list, r#"{"version":1,"entries":[]}"#).unwrap()
        })
        .await
        .unwrap();
        // the look that the hub's watch of the config folder makes at this word
        w.f.search.refusals(Vec::new()).await.unwrap();
        while mine(&svc, trunk).await != Ok(b"v0\n1".to_vec()) {
            heard.next().await;
        }
        w.f.end_now().await;
    });
}

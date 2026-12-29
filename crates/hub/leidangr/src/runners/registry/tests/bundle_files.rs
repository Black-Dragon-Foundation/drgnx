//! The files of the bundle that the hub copies to a remote runner come from the one list in `runners::bundle`, and the
//! folder's version is a hash of every one of them. test-pattern: [D] the rig's registry and its transport double.

use super::*;
use crate::runners::bundle;

/// The file NAME of the hub's x86_64 bundle under BUNDLES, holding BYTES (a bundle made with `hub_bundle` has the
/// `sleipnir` alone).
fn hub_bundle_file(b: &saman::Blocking, bundles: &std::path::Path, name: &str, bytes: &[u8]) {
    eitri::replace_file(b, &bundles.join("x86_64").join(name), bytes).unwrap();
}

// [D] (audit A8): a hub bundle folder that lacks a file of the list copies nothing: the runner keeps the bundle it has, and
// its row says which file is missing and where
#[test]
fn a_bundle_folder_that_lacks_a_listed_file_copies_nothing_and_the_row_says_which() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig_with(b, None, None).await;
            let at = r.reg.cfg.bundles.clone();
            saman::blocking::FS
                .run("leidangr-test-bundle", move |b| {
                    eitri::fs::create_dir_all(b, at.join("x86_64")).unwrap();
                    hub_bundle_file(b, &at, "sleipnir", b"the new sleipnir");
                    hub_bundle_file(b, &at, "drgnx-key", b"the key tool");
                    hub_bundle_file(b, &at, "drgnx-px-x86_64-linux-musl", b"the relay");
                })
                .await
                .unwrap();
            let rec = with_choices(&r).await;
            r.reg.connect(&rec).await.unwrap();
            until_ready(&r.q).await;
            let sent = saman::lock(&r.inputs)
                .iter()
                .any(|(s, _)| s.contains(".part") && !s.contains("wc -c"));
            assert!(!sent, "a file of the incomplete bundle was copied");
            assert_eq!(stored(&r).await.bundle, "b", "the record is as it was");
            let row = r.reg.list().await.unwrap().remove(0);
            let why = row.stale_bundle.unwrap_or_default();
            assert!(why.contains("drgnx-njosn"), "{why}");
            assert!(why.contains("x86_64"), "{why}");
        })
    })
    .unwrap();
}

// [D] (the runner of 2026-12-18 had no `drgnx-njosn`: the hub copied a list of three files): the copy to a remote runner
// names every file of the bundle's list, `drgnx-njosn` too, and the runner's version is the one the list gives
#[test]
fn a_bundle_copy_sends_drgnx_njosn_and_is_versioned_by_every_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig_with(b, Some(b"the new sleipnir"), None).await;
            let at = r.reg.cfg.bundles.clone();
            saman::blocking::FS
                .run("leidangr-test-bundle", move |b| {
                    hub_bundle_file(b, &at, "drgnx-key", b"the key tool");
                    hub_bundle_file(b, &at, "drgnx-njosn", b"the recorder");
                    hub_bundle_file(b, &at, "drgnx-view", b"the view wrapper");
                    hub_bundle_file(b, &at, "drgnx-px-x86_64-linux-musl", b"the relay");
                })
                .await
                .unwrap();
            let rec = with_choices(&r).await;
            r.reg.connect(&rec).await.unwrap();
            let sent = |name: &str| {
                saman::lock(&r.inputs)
                    .iter()
                    .any(|(s, _)| s.contains(&format!("{name}.part")) && !s.contains("wc -c"))
            };
            for name in [
                "sleipnir",
                "drgnx-key",
                "drgnx-njosn",
                "drgnx-view",
                "drgnx-px-x86_64-linux-musl",
            ] {
                assert!(sent(name), "{name} was not copied");
            }
            assert_eq!(
                stored(&r).await.bundle,
                bundle::version(&[
                    ("sleipnir", b"the new sleipnir"),
                    ("drgnx-key", b"the key tool"),
                    ("drgnx-njosn", b"the recorder"),
                    ("drgnx-view", b"the view wrapper"),
                    ("drgnx-px-x86_64-linux-musl", b"the relay"),
                ])
            );
        })
    })
    .unwrap();
}

/// [D] A hub with no Mac bundle names the file it lacks and the page with the steps to make it.
#[test]
fn a_missing_mac_bundle_names_its_file_and_the_guide() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let e = r.reg.hub_sleipnir(MAC_BUNDLE, "aarch64").await.unwrap_err();
            let e = format!("{e:?}");
            let file = r.reg.cfg.bundles.join(MAC_BUNDLE).join("sleipnir");
            for want in [
                file.display().to_string(),
                "docs/guide/runners.md".to_string(),
            ] {
                assert!(e.contains(&want), "{want}: {e}");
            }
        })
    })
    .unwrap();
}

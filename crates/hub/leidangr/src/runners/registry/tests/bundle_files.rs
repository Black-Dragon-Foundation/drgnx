//! The files of the bundle that the hub copies to a remote runner come from the one list in `runners::bundle`, and the
//! folder's version is a hash of every one of them. test-pattern: [D] the rig's registry and its transport double.

use super::*;
use crate::runners::bundle;

/// The file NAME of the hub's x86_64 bundle under BUNDLES, holding BYTES (a bundle made with `hub_bundle` has the
/// `sleipnir` alone).
fn hub_bundle_file(b: &saman::Blocking, bundles: &std::path::Path, name: &str, bytes: &[u8]) {
    eitri::replace_file(b, &bundles.join("x86_64").join(name), bytes).unwrap();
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
                    ("drgnx-px-x86_64-linux-musl", b"the relay"),
                ])
            );
        })
    })
    .unwrap();
}

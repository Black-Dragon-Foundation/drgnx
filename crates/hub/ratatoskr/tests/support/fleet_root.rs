//! A runner root in the fake fleet: the whole bundle and the machine a row's `serve` reports. One list of programs for
//! every fleet file, so a program that joins the bundle is missing from none of them.

use std::path::{Path, PathBuf};

/// The programs of a runner's bundle, as the hub copies them (`runners::bundle::files`): a `serve` whose bundle lacks one
/// refuses the health check's canary, so its runner is never ready.
pub fn programs() -> [String; 5] {
    [
        "sleipnir".into(),
        "drgnx-key".into(),
        "drgnx-njosn".into(),
        "drgnx-view".into(),
        format!("drgnx-px-{}-linux-musl", std::env::consts::ARCH),
    ]
}

/// The fleet's share, which holds every program of the bundle (`/fleet/share` in a runner).
pub fn share(b: &saman::Blocking) -> PathBuf {
    let share =
        stig::var("DRGNX_FLEET_SHARE").expect("DRGNX_FLEET_SHARE: run through fleet.sh test");
    for p in programs() {
        assert!(
            eitri::fs::present(b, Path::new(&share).join(&p)),
            "fleet.sh test puts {p} in the share"
        );
    }
    share.into()
}

/// The script that prints the folder of a runner's roots: its storage volume when there is one, else its home. An
/// overlay's upper folder can't be on the fake runner's own overlay, and without an overlay the pool has no layers.
pub const BASE: &str = "test -w /fleet/storage && echo /fleet/storage || echo $HOME";

/// A fresh runner root NAME on the runner where SH runs a script: the shared programs as bundle `test`, and MACHINE as
/// what its `serve` reports to admission.
pub fn install(
    b: &saman::Blocking,
    name: &str,
    machine: &str,
    sh: impl Fn(&str) -> String,
) -> String {
    share(b);
    let root = format!("{}/{name}", sh(BASE));
    let from = programs().map(|p| format!("/fleet/share/{p}")).join(" ");
    sh(&format!(
        "rm -rf {root} && mkdir -p {root}/bin/test && cp {from} {root}/bin/test/ \
         && printf %s '{machine}' > {root}/test-machine.json"
    ));
    root
}

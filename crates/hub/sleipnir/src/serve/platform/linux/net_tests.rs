//! A networked job's relay on Linux (`net_helper`).

use crate::linux::jobexec::HelperSpec;
use crate::linux::podman::RunnerArgs;
use crate::serve::platform::net_helper;

/// [D] Under Q8 a networked job's `job.json` names its relay: the sidecar `<prefix>-px-<id>` labelled with the hub
/// and the job, and the `podman run` that starts it from the relay image, for the helper; it reads back whole.
#[test]
fn job_json_names_the_sidecar() {
    let ra = RunnerArgs::runner("run", "hub1", "drgnx-runner-work-x1a.slice");
    let (net, argv) = net_helper(&ra, "x1a", "localhost/drgnx-px:0011aabb", false).unwrap();
    assert_eq!(net.sidecar, "run-px-x1a");
    assert!(!argv.iter().any(|a| a == "--keys"), "{argv:?}");
    // a keyed job's sidecar listens for its keys too
    let (_, keyed) = net_helper(&ra, "x1a", "localhost/drgnx-px:0011aabb", true).unwrap();
    assert_eq!(keyed[keyed.len() - 2..], ["--keys", "drgnx-key"]);
    assert_eq!(&argv[..2], ["run", "-i"]);
    assert!(
        argv.contains(&"run-px-x1a".to_string()) || argv.iter().any(|a| a == "--name=run-px-x1a"),
        "{argv:?}"
    );
    assert!(
        argv.iter().any(|a| a.contains("drgnx.runner=hub1")),
        "{argv:?}"
    );
    assert!(argv.iter().any(|a| a.contains("drgnx.job=x1a")), "{argv:?}");
    assert!(
        argv.contains(&"localhost/drgnx-px:0011aabb".to_string()),
        "{argv:?}"
    );
    let h = HelperSpec {
        hub_allow: Some("/r/jobs/x1a/net-allow".into()),
        net: Some(net.clone()),
        sidecar_argv: argv.clone(),
        ..HelperSpec::default()
    };
    let back: HelperSpec = serde_json::from_str(&serde_json::to_string(&h).unwrap()).unwrap();
    assert_eq!(back, h);
    // a helper spec from before the relay still reads, with none
    let old: HelperSpec = serde_json::from_str(r#"{"root":"/r","keys":[]}"#).unwrap();
    assert_eq!((old.net, old.sidecar_argv.len()), (None, 0));
}

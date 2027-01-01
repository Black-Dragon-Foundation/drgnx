//! The services are as closed as the hub, which Linux shows by a process's own files.

use super::*;
use runstav::service::{HELLO, Service};
use std::time::Duration;

/// A service holds keys (`link/secrets`), so its process is as closed as the hub's: no other process of the user reads
/// its memory or its environment (`server::harden`). This holds for each service of the registry, from its hello on.
#[test]
fn each_service_of_the_registry_is_closed_to_other_processes() {
    use std::io::BufRead;
    use std::sync::Arc;
    saman::entry(|b| {
        let root = Root::new(b);
        for service in Service::ALL {
            // a new service does not compile here until it is named: it goes into `Service::ALL` too. One that is no
            // process yet is the probe: each service comes through the same start
            let probe = match service {
                Service::Runners => true,
                Service::Index => false,
            };
            let name = service.name();
            let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
            ours.set_read_timeout(Some(Duration::from_secs(60)))
                .unwrap();
            let spec = draugr::Spec {
                program: env!("CARGO_BIN_EXE_drgnx").into(),
                args: vec![
                    "service".into(),
                    name.into(),
                    root.dir.path().join("d").join(name).into(),
                    root.dir.path().join("r").join(name).into(),
                    "without-state-file".into(),
                ],
                env: root
                    .vars()
                    .into_iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .chain(probe.then(|| ("DRGNX_TEST_PROBE".into(), name.into())))
                    .collect(),
                cwd: None,
                stdin_null: true,
                pass_fds: vec![draugr::spawn::PassFd {
                    fd: Arc::new(theirs.into()),
                    target: 3,
                }],
                new_session: false,
            };
            saman::block_on_current(async {
                let opts = draugr::spawn::Opts::default();
                let mut child = draugr::spawn::spawn_with(spec, &opts).await.unwrap();
                let mut link = std::io::BufReader::new(ours);
                let mut hello = String::new();
                link.read_line(&mut hello).unwrap();
                assert!(hello.contains(HELLO), "{name}: {hello:?}");
                let pid = child.id();
                let environ = crate::support::platform::proc(format!("{pid}/environ"));
                let read = eitri::fs::read_to_string(b, environ);
                assert_eq!(
                    read.map(|_| "it reads").map_err(|e| e.kind()),
                    Err(std::io::ErrorKind::PermissionDenied),
                    "{name}"
                );
                // the end of its link ends it
                drop(link);
                let ended = child.wait_deadline(Duration::from_secs(60)).await.unwrap();
                assert!(ended.is_some(), "{name} did not end with its link");
            });
        }
    })
    .unwrap();
}

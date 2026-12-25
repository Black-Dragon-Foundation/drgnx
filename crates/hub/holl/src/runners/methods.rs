//! What the hub keeps of the `runners/*` methods: the registry's making and its first links. The handlers are
//! `leidangr::runners::methods`, which this module re-exports.

pub use leidangr::runners::methods::*;

use crate::front::Front;
#[cfg(all(unix, not(target_os = "android")))]
use runstav::wire::{Error, ErrorCode};

#[cfg(all(unix, not(target_os = "android")))]
fn error(code: ErrorCode, message: impl ToString) -> Error {
    Error::new(code, message.to_string())
}

/// Where the built bundles are: `DRGNX_RUNNER_BUNDLES`, else `bundle/` beside the hub's own build folder
/// (`runtime/target/bundle`, where `xtask/runner-bundle.sh` puts them).
pub(crate) fn bundles(b: &saman::Blocking) -> std::path::PathBuf {
    if let Some(p) = stig::var_os("DRGNX_RUNNER_BUNDLES") {
        return p.into();
    }
    // the link is followed: the install's stable path leads into `versions/<id>/bin/`, so the bundle is the version's
    std::env::current_exe().map_or_else(
        |_| std::path::PathBuf::from("bundle"),
        |e| crate::update::manifest::own_bundle_set(b, &e).dir,
    )
}

#[cfg(all(unix, not(target_os = "android")))]
mod on {
    use super::*;
    use crate::runners::registry::{Cfg, Registry, UrdrStore};
    use crate::runners::transport::OpensshTransport;
    use leidangr::runners::methods::changed;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, OnceLock};

    /// This machine's boot id, as a runner's `serve` reports its own: `runner add` of the hub's machine is refused.
    /// Linux's `/proc/sys/kernel/random/boot_id`; a Mac's `kern.bootsessionuuid`. Empty when unreadable (no refusal).
    /// A test-hooks build takes `DRGNX_TEST_HUB_BOOT_ID` first: a fleet's hub and runners are containers on one kernel,
    /// so they share its boot id, and the real-path row's hub stands for another machine.
    pub(crate) fn hub_boot_id(b: &saman::Blocking) -> String {
        #[cfg(feature = "test-hooks")]
        if let Some(id) = stig::var("DRGNX_TEST_HUB_BOOT_ID") {
            return id;
        }
        #[cfg(target_os = "macos")]
        {
            // a sysctl, not a file: the token is for the Linux read
            _ = b;
            let mut buf = [0u8; 64];
            let mut len = buf.len();
            // SAFETY: a NUL-terminated name, a buffer of LEN bytes and its length; no new value
            let rc = unsafe {
                libc::sysctlbyname(
                    c"kern.bootsessionuuid".as_ptr(),
                    buf.as_mut_ptr().cast(),
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if rc != 0 {
                return String::new();
            }
            String::from_utf8_lossy(&buf[..len])
                .trim_end_matches('\0')
                .trim()
                .to_string()
        }
        #[cfg(not(target_os = "macos"))]
        {
            eitri::fs::read_to_string(b, "/proc/sys/kernel/random/boot_id")
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        }
    }

    #[cfg(test)]
    #[test]
    fn the_hub_boot_id_is_read() {
        saman::entry(|b| {
            let id = hub_boot_id(b);
            assert!(id.len() >= 32 && id.contains('-'), "{id:?}");
        })
        .unwrap();
    }

    /// The folder of the runners a test plays (a test-hooks build with `DRGNX_TEST_RUNNER_LINK` set): the hub reaches
    /// them by Unix sockets there, not by ssh.
    #[cfg(feature = "test-hooks")]
    pub(crate) fn played_dir() -> Option<PathBuf> {
        stig::var_os(crate::runners::played::LINK_VAR).map(PathBuf::from)
    }

    #[cfg(not(feature = "test-hooks"))]
    pub(crate) fn played_dir() -> Option<PathBuf> {
        None
    }

    /// The hub's registry, made once at the hub's start ([`start`]).
    #[derive(Default)]
    pub struct Hub {
        reg: OnceLock<Arc<Registry>>,
    }

    impl Hub {
        /// The registry, once [`start`] has made it; never made here.
        pub(crate) fn get(&self) -> Option<Arc<Registry>> {
            self.reg.get().cloned()
        }

        /// Makes the registry (the link folder made and checked, the boot id, the executable's path read); a made one
        /// is kept.
        fn open(&self, b: &saman::Blocking, f: &Front) -> Result<Arc<Registry>, Error> {
            if let Some(r) = self.reg.get() {
                return Ok(r.clone());
            }
            let queue = crate::exec::queue(f)?;
            let runtime_dir =
                link_dir(b, stig::var_os(stig::SYSTEM_RUNTIME_VAR).map(PathBuf::from))?;
            let boot_id = hub_boot_id(b);
            let settings = f.settings.clone();
            let pins = f.settings.clone();
            let transport: Arc<dyn crate::runners::transport::Transport> = match played_dir() {
                #[cfg(feature = "test-hooks")]
                Some(dir) => Arc::new(crate::runners::played::Played::new(dir)),
                _ => Arc::new(OpensshTransport::new(runtime_dir.clone())),
            };
            let cfg = Cfg {
                transport,
                store: Arc::new(UrdrStore(f.writer.db.clone())),
                queue,
                hub_id: "hub".into(),
                hub_boot_id: boot_id,
                runtime_dir,
                bundles: bundles(b),
                bundle_foreign: crate::update::manifest::own_bundle_reason(b),
                images: Arc::new(move || {
                    settings
                        .effective("runners.image", None)
                        .and_then(|(v, _)| v.as_str().map(String::from))
                        .filter(|s| !s.is_empty())
                        .into_iter()
                        .collect()
                }),
                toolchains: Arc::new(move || {
                    let mut all: Vec<String> = pins
                        .values_everywhere("runners.mac-toolchains")
                        .into_iter()
                        .filter_map(|v| serde_json::from_value::<Vec<String>>(v).ok())
                        .flatten()
                        .collect();
                    all.sort();
                    all.dedup();
                    all
                }),
            };
            // the reserve for the user is the machine's `jobs.sizing` keys: the registry's flags write them here, into the
            // user's own table, and the hub reads its files again at once
            let owner = f.settings.clone();
            let writer: leidangr::runners::registry::ReserveWriter =
                Arc::new(move |machine, edit| {
                    let settings = owner.clone();
                    Box::pin(async move { super::write_reserve(settings, machine, edit).await })
                });
            Ok(self
                .reg
                .get_or_init(|| Arc::new(Registry::new(cfg).with_reserve_writer(writer)))
                .clone())
        }
    }

    /// Where the runners' ssh configs and masters' sockets go: under the runtime folder, when its path is short enough to
    /// leave room in a Unix socket's path (108 bytes with its NUL on Linux, 104 on macOS) for the runner's name and ssh's
    /// own suffix. A longer one (or none) gives a private folder under the temporary one, as the hub's own socket does;
    /// under `/tmp` when the temporary one is long too (macOS's `/var/folders/…/T/`). A socket that would not fit there
    /// goes to a folder of its own (`ssh_config::control_dir_at`).
    ///
    /// The folder is given by its real path: the files in it are written through no link, and macOS's `/tmp` and `/var`
    /// are links.
    pub(crate) fn link_dir(b: &saman::Blocking, run: Option<PathBuf>) -> Result<PathBuf, Error> {
        link_dir_in(b, run, &std::env::temp_dir())
    }

    /// [`link_dir`] with TMP as the temporary folder.
    pub(super) fn link_dir_in(
        b: &saman::Blocking,
        run: Option<PathBuf>,
        tmp: &Path,
    ) -> Result<PathBuf, Error> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        // Only a folder that holds ours is resolved. Our own folder's name never is: another account can put a link with
        // that name in a shared temporary folder, and that link must be refused, not followed.
        let real = |p: &Path| eitri::fs::canonicalize(b, p).unwrap_or_else(|_| p.to_path_buf());
        if let Some(r) = run.map(|r| real(&r)).filter(|r| r.as_os_str().len() <= 24) {
            return Ok(r);
        }
        let name = format!("drgnx-hub-{}", rustix::process::getuid().as_raw());
        let dir = Some(real(tmp).join(&name))
            .filter(|d| d.as_os_str().len() <= 24)
            .unwrap_or_else(|| real(Path::new("/tmp")).join(&name));
        let fail = |e: std::io::Error| {
            error(
                ErrorCode::Internal,
                format!("runners: {}: {e}", dir.display()),
            )
        };
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)
            .map_err(fail)?;
        let m = eitri::fs::symlink_metadata(b, &dir).map_err(fail)?;
        if !m.is_dir() || m.uid() != rustix::process::getuid().as_raw() || m.mode() & 0o077 != 0 {
            return Err(error(
                ErrorCode::Internal,
                format!("runners: {} is not a private folder of ours", dir.display()),
            ));
        }
        Ok(dir)
    }

    /// The runners linked at the hub's start, in the background: a slow or unreachable runner never delays serving.
    pub fn start(f: &Arc<Front>) {
        let f = f.clone();
        // an owner of the hub's tree: its stop ends the dials, which hold sessions of the queue
        let tree = f.tree.clone();
        crate::clock::spawn_in(&tree, "runners:connect", async move {
            // the registry's first making reads the disk (the link folder made and checked, the boot id, the
            // executable's path): off the hub's workers, before any method asks for it
            let g = f.clone();
            let Ok(Ok(reg)) = crate::clock::blocking(move |b| g.core.runners.open(b, &g)).await
            else {
                return;
            };
            // the owner of the registry's changes, before the first one: a call from a method waits for no one
            reg.start(&f.tree);
            #[cfg(feature = "test-hooks")]
            if let Some(dir) = played_dir() {
                reg.seed_played(&dir).await;
            }
            reg.connect_all().await;
            changed(&*f).await;
            // the hub's own address changes (a laptop that moved) dial the lost runners at once
            reg.redial_lost(f.browser_nevers.host_addrs.subscribe())
                .await;
        });
    }
}

#[cfg(all(test, unix, not(target_os = "android")))]
mod link_dir_tests {
    use super::on::{link_dir, link_dir_in};
    use std::path::PathBuf;

    // [D] pure
    #[test]
    fn a_long_runtime_folder_gets_a_short_private_one_and_a_short_one_stays() {
        saman::entry(|b| {
            assert_eq!(
                link_dir(b, Some("/run/user/1000".into())).unwrap(),
                PathBuf::from("/run/user/1000")
            );
            let long = PathBuf::from("/tmp/a-runtime-folder-far-too-long-for-ssh-sockets");
            let d = link_dir(b, Some(long.clone())).unwrap();
            assert_ne!(d, long);
            assert!(d.as_os_str().len() <= 24, "{d:?}");
        })
        .unwrap();
    }

    // [D] pure: a long temporary folder (macOS's /var/folders/…/T/) is passed over for /tmp
    #[test]
    fn a_long_temporary_folder_gives_one_under_tmp() {
        saman::entry(|b| {
            let long = std::path::Path::new("/var/folders/5n/5t77mfb93jd7q8v9s6f0dn0m0000gn/T");
            let d = link_dir_in(b, None, long).unwrap();
            assert!(d.starts_with("/tmp") && d.as_os_str().len() <= 24, "{d:?}");
        })
        .unwrap();
    }

    /// A short folder under `/tmp`, so that a folder of ours inside it stays under the length limit.
    fn short_tmp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("")
            .rand_bytes(1)
            .tempdir_in("/tmp")
            .unwrap()
    }

    // [D] pure: macOS's `/tmp` is a link, and the files of a link folder are written through no link
    #[test]
    fn a_temporary_folder_behind_a_link_gives_one_that_can_be_written_in() {
        saman::entry(|b| {
            let base = short_tmp();
            let real = base.path().join("r");
            eitri::fs::create_dir(b, &real).unwrap();
            let link = base.path().join("l");
            eitri::fs::symlink(b, &real, &link).unwrap();
            let d = link_dir_in(b, None, &link).unwrap();
            assert!(d.starts_with(&real), "{d:?} is not the real folder");
            eitri::fs::write(b, d.join("ssh_config"), "Host *\n").unwrap();
        })
        .unwrap();
    }

    // [D] pure: another account can put a link with our folder's name in a shared temporary folder
    #[test]
    fn a_link_with_the_folders_name_is_refused_and_not_followed() {
        saman::entry(|b| {
            let base = short_tmp();
            let target = base.path().join("x");
            eitri::fs::create_dir(b, &target).unwrap();
            let name = format!("drgnx-hub-{}", rustix::process::getuid().as_raw());
            eitri::fs::symlink(b, &target, base.path().join(&name)).unwrap();
            link_dir_in(b, None, base.path()).expect_err("the link was taken as our folder");
            let inside = eitri::fs::read_dir(b, &target).unwrap().count();
            assert_eq!(inside, 0, "something was made behind the link");
        })
        .unwrap();
    }
}

#[cfg(not(all(unix, not(target_os = "android"))))]
mod on {
    use super::*;
    use std::sync::Arc;

    #[derive(Default)]
    pub struct Hub;

    pub(super) struct Registry;

    pub fn start(_: &Arc<Front>) {}
}

#[cfg(all(feature = "test-hooks", unix, not(target_os = "android")))]
pub(crate) use on::played_dir;
pub use on::{Hub, start};
#[cfg(all(unix, not(target_os = "android")))]
pub(crate) use on::{hub_boot_id, link_dir};

/// EDIT written into MACHINE's reserve keys (`jobs.sizing`), into the user's own table; the hub reads its files again
/// at once.
pub(crate) async fn write_reserve(
    settings: std::sync::Arc<hattr::Settings>,
    machine: String,
    edit: leidangr::runners::registry::ReserveEdit,
) -> villa::Result<()> {
    let s = settings.clone();
    crate::clock::blocking(move |b| {
        let mut table = s
            .explain(b, "jobs.sizing", None)?
            .layers
            .into_iter()
            .find(|l| l.level == "user")
            .map_or(serde_json::Value::Null, |l| l.value);
        leidangr::runners::registry::apply_reserve(&mut table, &machine, edit)?;
        s.set_level(b, "jobs.sizing", table, "user", None)
            .map(|_| ())
    })
    .await
    .map_err(|e| villa::Error::internal(e.to_string()))??;
    drop(settings.refresh().await);
    Ok(())
}

/// What the Work map shows of runner R: its icon (a cloud machine, a dedicated host, a machine somebody sits at), its
/// state as the list says it and its jobs.
fn map_fact(r: &runstav::methods::runners::Runner) -> vegvisir::RunnerFact {
    use runstav::methods::runners::{Role, Trust};
    let (trust, icon) = match (r.trust, r.role) {
        (Trust::MyCloud, _) => ("my-cloud", "cloud"),
        (Trust::Mine, Role::Shared) => ("mine", "monitor"),
        (Trust::Shared, Role::Shared) => ("shared", "monitor"),
        (Trust::Mine, Role::Dedicated) => ("mine", "server"),
        (Trust::Shared, Role::Dedicated) => ("shared", "server"),
    };
    use runstav::methods::runners::RunnerStatus as S;
    use vegvisir::RunnerLook as L;
    // the dot follows the typed state; its words are for a person
    let look = match &r.state {
        S::Ready => L::Ready,
        S::NeedsLogin { .. } | S::NeedsKeys | S::AwaitingConfirm => L::Attention,
        S::Unreachable => L::Error,
        S::Draining | S::DrainingForUpgrade | S::Preempting | S::Sleeping => L::Subtle,
        S::NotConnected
        | S::Unproven { .. }
        | S::Unanswered { .. }
        | S::OldProtocol { .. }
        | S::Benched { .. }
        | S::Copying { .. } => L::Out,
    };
    vegvisir::RunnerFact {
        trust: trust.into(),
        state: r.state.text(),
        look,
        jobs: r.jobs,
        icon: icon.into(),
        cost: None,
        mac: r.os.starts_with("macos"),
    }
}

/// Publishes LIST as one change of `runners` on the bus and gives it to the machine registry (the hub's side of
/// [`leidangr::host::Host::runners_changed`]).
pub(crate) fn publish(f: &Front, list: &[runstav::methods::runners::Runner]) {
    crate::work::machines::set_runners(
        f,
        list.iter()
            .map(|r| (r.name.clone(), map_fact(r), r.cores))
            .collect(),
    );
    f.bus.runners.transition(straumr::Delta::Runners {
        names: list.iter().map(|r| r.name.clone()).collect(),
    });
}

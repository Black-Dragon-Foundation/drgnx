//! The transport's fleet rows (`#[ignore = "fleet"]`): the hub's `OpensshTransport` reaches a fake runner over real
//! SSH (test/runners/). They run only in a fleet's harness container, never on a developer's machine: each row
//! writes its user's settings into the harness's `$HOME/.ssh/config`, and refuses to start anywhere else. That is the file
//! the hub's generated config includes: ssh expands the `~` of an `Include` by `$HOME`, and only its own default files and
//! keys by the password database. Each row with a setting first shows that ssh reads it there ([`Harness::user_sees`]).
//!
//! ```text
//! cargo test -p ratatoskr --features fleet --test fleet_link --no-run
//! L=$PWD/test/runners/link
//! DRGNX_FLEET_RUNNER_OPTS="-v $L/sshd-agent-forwarding.conf:/etc/ssh/sshd_config.d/05-link.conf:ro" \
//!   fleet.sh up --runners 1 --max-sessions 3
//! DRGNX_FLEET_TEST_BIN=<binary> fleet.sh test --test-threads=1 --skip needs_login_from_a_forcecommand_banner
//! fleet.sh down
//! DRGNX_FLEET_RUNNER_OPTS="-v $L/sshd-tailscale-check.conf:/etc/ssh/sshd_config.d/05-link.conf:ro" \
//!   fleet.sh up --runners 1
//! DRGNX_FLEET_TEST_BIN=<binary> fleet.sh test --exact transport::needs_login_from_a_forcecommand_banner
//! ```

use holl::proc::{Command, Io};
use holl::runners::ssh_config as generated;
use holl::runners::transport::{LinkError, Login, OpensshTransport, Transport, effective};
use holl::runners::{Remote, RunnerCfg};
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Every read waits at most this long: it only bounds a failure.
const READ_BOUND: Duration = Duration::from_secs(90);

/// Set only in the child of a row that needs `SSH_AUTH_SOCK` in its environment (the agent's socket path).
const AGENT_CHILD: &str = "DRGNX_TEST_LINK_AGENT_CHILD";

/// Set only in the child of a row that needs a fake `ssh` first on `PATH` (the fake's folder).
const FAKE_SSH_CHILD: &str = "DRGNX_TEST_LINK_FAKE_SSH_CHILD";

/// One row's setup: the user's ssh config (EXTRA first, then the fleet's hosts) and a runtime dir of its own.
struct Harness {
    user_config: PathBuf,
    /// The fleet's own text of the user's config, put back at the row's end.
    fleet_config: String,
    tmp: tempfile::TempDir,
}

impl Harness {
    fn new(b: &saman::Blocking, extra: &str) -> Harness {
        let home = PathBuf::from(stig::var(stig::HOME_VAR).unwrap());
        assert!(
            eitri::fs::present(b, Path::new("/run/.containerenv"))
                && home.to_string_lossy().contains("/fleet/"),
            "the fleet rows run only in a fleet's harness container (fleet.sh test)"
        );
        let user_config = home.join(".ssh/config");
        let fleet_config = eitri::fs::read_to_string(b, &user_config).unwrap();
        eitri::fs::write(b, &user_config, format!("{extra}\n{fleet_config}")).unwrap();
        Harness {
            user_config,
            fleet_config,
            tmp: tempfile::tempdir().unwrap(),
        }
    }

    /// ssh reads the row's setting for r1 through the line by which the hub's config includes the user's: `ssh -G` with
    /// that line alone prints one line that has all of WORDS. Without it, what the hub overrides would prove nothing.
    async fn user_sees(&self, words: &[&str]) {
        let only = self.tmp.path().join("only-the-users-config");
        eitri::fs::write_async(&only, format!("{}\n", generated::USER_CONFIG))
            .await
            .unwrap();
        let out = Command::new("ssh")
            .arg("-G")
            .arg("-F")
            .arg(&only)
            .arg("r1")
            .stdin(Stdio::null())
            .output_async()
            .await
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            said.lines().any(|l| words.iter().all(|w| l.contains(w))),
            "ssh does not read the user's setting {words:?}: {out:?}"
        );
    }

    fn runtime(&self) -> &Path {
        self.tmp.path()
    }

    /// The user's own ssh to r1 with the same user config and none of the hub's options.
    fn plain_ssh(&self, args: &[&str]) -> Command {
        let mut c = Command::new("ssh");
        c.arg("-F").arg(&self.user_config).arg("r1").args(args);
        c.stdin(Stdio::null());
        c
    }

    /// The master folders the transport made in r1's folder.
    fn masters(&self, b: &saman::Blocking) -> Vec<String> {
        let mut v: Vec<String> = eitri::fs::read_dir(b, generated::dir(self.runtime(), "r1"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".ssh-connection"))
            .collect();
        v.sort();
        v
    }
}

impl Harness {
    /// The fleet's ssh config put back: every row ends with it (a drop does it only while a row panics).
    fn end(self, b: &saman::Blocking) {
        eitri::fs::write(b, &self.user_config, &self.fleet_config).unwrap();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        saman::unwinding(|b| {
            annall::done(
                eitri::fs::write(b, &self.user_config, &self.fleet_config),
                "the fleet's ssh config put back",
            );
        });
    }
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

fn runner(control: &[&str], bulk_in: &[&str], bulk_out: &[&str]) -> RunnerCfg {
    RunnerCfg {
        name: "r1".into(),
        host: "r1".into(),
        linger: true,
        cloud: None,
        pinned: vec![],
        remote: Remote {
            control: argv(control),
            bulk_in: argv(bulk_in),
            bulk_out: argv(bulk_out),
        },
    }
}

const READY_CAT: [&str; 3] = ["sh", "-c", "echo ready; exec cat"];

/// The next line on R, without its newline.
async fn line<R: AsyncBufRead + Unpin>(r: &mut R) -> String {
    let mut s = String::new();
    let n = stund::real::timeout(READ_BOUND, r.read_line(&mut s))
        .await
        .expect("a line within the bound")
        .unwrap();
    assert!(n > 0, "the session ended");
    s.trim_end_matches('\n').to_string()
}

mod ssh_config {
    use super::*;

    // [C] a real ssh into a fake runner whose sshd allows forwarding; the remote command reports its environment
    #[test]
    #[ignore = "fleet"]
    fn no_ssh_auth_sock_on_a_runner_that_allows_forwarding() {
        // the hub's own environment has the agent (the user's, in the real world): this process's never changes, so the
        // row runs in a child of this binary that has `SSH_AUTH_SOCK` named by the parent
        let Some(sock) = stig::var_os(AGENT_CHILD).map(PathBuf::from) else {
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("agent.sock");
            let run = raun::proc::rerun_test_inheriting(
                "ssh_config::no_ssh_auth_sock_on_a_runner_that_allows_forwarding",
                true,
                &[
                    ("SSH_AUTH_SOCK", sock.as_os_str()),
                    (AGENT_CHILD, sock.as_os_str()),
                ],
            )
            .unwrap();
            assert!(
                run.status.success(),
                "the row failed in its child:\n{}",
                run.output
            );
            return;
        };
        saman::entry(|b| {
            saman::block_on_current(async move {
                let h = Harness::new(b, "Host r1\n  ForwardAgent yes\n");
                let mut agent = Command::new("ssh-agent")
                    .arg("-D")
                    .arg("-a")
                    .arg(&sock)
                    .spawn(b, Io::Inherit, Io::Null, Io::Inherit)
                    .unwrap();
                skuld::wait_until("the agent's socket", 30, || {
                    eitri::fs::present(b, &sock).then_some(())
                });

                // the user's own ssh with the same config forwards it: the runner and the config both allow forwarding
                let out = h
                    .plain_ssh(&["echo sock=${SSH_AUTH_SOCK:-}"])
                    .env("SSH_AUTH_SOCK", &sock)
                    .output_async()
                    .await
                    .unwrap();
                let said = String::from_utf8_lossy(&out.stdout);
                assert!(
                    said.starts_with("sock=/"),
                    "the control forwards: {said:?} {out:?}"
                );

                // the hub's master, with the same agent in its environment, forwards nothing
                h.user_sees(&["forwardagent yes"]).await;
                let t = OpensshTransport::for_fleet_row(h.runtime());
                let r = runner(
                    &["sh", "-c", "echo sock=${SSH_AUTH_SOCK:-}"],
                    &["cat"],
                    &["cat"],
                );
                let mut ch = t.open(&r).await.unwrap();
                let mut rx = BufReader::new(&mut ch.control.rx);
                assert_eq!(line(&mut rx).await, "sock=");
                let eff = effective(&generated::path(h.runtime(), "r1"), "r1")
                    .await
                    .unwrap();
                assert!(!eff.forward_agent, "{eff:?}");
                drop(rx);
                drop(ch);
                t.stop("r1").await;
                agent.kill().unwrap();
                agent.wait().unwrap();
                h.end(b);
            })
        })
        .unwrap()
    }

    // [C] a real ssh; the user's config names a remote command, a terminal and a local command
    #[test]
    #[ignore = "fleet"]
    fn a_remote_command_in_the_users_config_is_overridden() {
        saman::entry(|b| saman::block_on_current(async move {
            let marker = tempfile::tempdir().unwrap();
            let ran = marker.path().join("local-command-ran");
            let h = Harness::new(b,&format!(
                "Host r1\n  RemoteCommand echo hijacked\n  RequestTTY force\n  PermitLocalCommand yes\n  \
             LocalCommand touch {}\n",
                ran.display()
            ));
            // the user's own ssh runs their command, on a terminal, and their local command
            let out = h.plain_ssh(&[]).output_async().await.unwrap();
            assert!(
                String::from_utf8_lossy(&out.stdout).contains("hijacked"),
                "the control runs the user's command: {out:?}"
            );
            assert!(eitri::fs::present_async(&ran).await, "the control runs the user's local command");
            eitri::fs::remove_file_async(&ran).await.unwrap();

            h.user_sees(&["remotecommand", "echo hijacked"]).await;
            h.user_sees(&["requesttty force"]).await;
            h.user_sees(&["permitlocalcommand yes"]).await;
            h.user_sees(&["localcommand", "touch", ran.to_str().unwrap()]).await;
            let t = OpensshTransport::for_fleet_row(h.runtime());
            let r = runner(
                &[
                    "sh",
                    "-c",
                    "if [ -t 0 ] || [ -t 1 ]; then echo tty; else echo notty; fi; echo ours",
                ],
                &["cat"],
                &["cat"],
            );
            let mut ch = t.open(&r).await.unwrap();
            let mut rx = BufReader::new(&mut ch.control.rx);
            assert_eq!(line(&mut rx).await, "notty");
            assert_eq!(line(&mut rx).await, "ours");
            // a local command runs while the master connects, long before its sessions answer
            assert!(!eitri::fs::present_async(&ran).await, "the hub's master never runs a local command");
            drop(rx);
            drop(ch);
            t.stop("r1").await;
            h.end(b);
        }))
        .unwrap()
    }

    // [C] a real ssh; the user's config forwards a local port to the runner's sshd
    #[test]
    #[ignore = "fleet"]
    fn local_forwards_in_the_users_config_never_open() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let port = std::net::TcpListener::bind("127.0.0.1:0")
                    .unwrap()
                    .local_addr()
                    .unwrap()
                    .port();
                let h = Harness::new(
                    b,
                    &format!("Host r1\n  LocalForward 127.0.0.1:{port} 127.0.0.1:22\n"),
                );
                // the user's own ssh opens the forward before its session starts
                let mut plain = h.plain_ssh(&["echo ready; exec cat"]);
                let mut child = plain.spawn(b, Io::Pipe, Io::Pipe, Io::Inherit).unwrap();
                let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
                let mut s = String::new();
                out.read_line(&mut s).unwrap();
                assert_eq!(s, "ready\n");
                let mut banner = [0u8; 4];
                eitri::socket::connect_tcp_async(("127.0.0.1", port))
                    .await
                    .expect("the control's forward listens")
                    .read_exact(&mut banner)
                    .unwrap();
                assert_eq!(&banner, b"SSH-");
                drop(child.stdin.take());
                child.wait().unwrap();

                h.user_sees(&["localforward", &port.to_string()]).await;
                let t = OpensshTransport::for_fleet_row(h.runtime());
                let mut ch = t
                    .open(&runner(&READY_CAT, &["cat"], &["cat"]))
                    .await
                    .unwrap();
                let mut rx = BufReader::new(&mut ch.control.rx);
                assert_eq!(line(&mut rx).await, "ready");
                let e = eitri::socket::connect_tcp_async(("127.0.0.1", port))
                    .await
                    .unwrap_err();
                assert_eq!(e.kind(), std::io::ErrorKind::ConnectionRefused, "{e}");
                let eff = effective(&generated::path(h.runtime(), "r1"), "r1")
                    .await
                    .unwrap();
                assert!(eff.forwards.is_empty(), "{eff:?}");
                drop(rx);
                drop(ch);
                t.stop("r1").await;
                h.end(b);
            })
        })
        .unwrap()
    }
}

mod transport {
    use super::*;
    use std::sync::Arc;

    // [C] a real master; a session on it is used across the replacement
    #[test]
    #[ignore = "fleet"]
    fn never_sends_o_exit() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let h = Harness::new(b, "");
                let t = OpensshTransport::for_fleet_row(h.runtime());
                let mut ch = t
                    .open(&runner(&READY_CAT, &["cat"], &["cat"]))
                    .await
                    .unwrap();
                let tx = &mut ch.control.tx;
                let mut rx = BufReader::new(&mut ch.control.rx);
                assert_eq!(line(&mut rx).await, "ready");
                let before = h.masters(b);
                assert_eq!(before.len(), 1, "{before:?}");

                t.replace_master("r1").await.unwrap();
                let after = h.masters(b);
                assert_eq!(
                    after.len(),
                    1,
                    "the old master's folder went, a new one came: {after:?}"
                );
                assert_ne!(before, after);
                // the old master only stopped listening: its session still answers
                tx.write_all(b"still here\n").await.unwrap();
                tx.flush().await.unwrap();
                assert_eq!(line(&mut rx).await, "still here");

                drop(rx);
                drop(ch);
                t.round_trip("r1").await.expect("the new master answers");
                t.stop("r1").await;
                h.end(b);
            })
        })
        .unwrap()
    }

    // [C] a real runner whose sshd allows 3 sessions per connection (fleet.sh up --max-sessions 3)
    #[test]
    #[ignore = "fleet"]
    fn at_most_3_sessions() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let h = Harness::new(b, "");
                let t = Arc::new(OpensshTransport::for_fleet_row(h.runtime()));
                let r = runner(&READY_CAT, &READY_CAT, &READY_CAT);
                let mut ch = t.open(&r).await.unwrap();
                let tx = &mut ch.control.tx;
                let mut rx = BufReader::new(&mut ch.control.rx);
                let mut rx2 = BufReader::new(&mut ch.bulk_in.rx);
                let mut rx3 = BufReader::new(&mut ch.bulk_out.rx);
                assert_eq!(line(&mut rx).await, "ready");
                assert_eq!(line(&mut rx2).await, "ready");
                assert_eq!(line(&mut rx3).await, "ready");
                assert!(
                    matches!(t.open(&r).await, Err(LinkError::Refused(_))),
                    "a second open while the three are open"
                );
                // with all three open, the round trip rides the control channel: a fourth session would be refused by sshd.
                // Lines go back and forth on it until the round trip has seen one; each is a real trip to the runner.
                let t2 = t.clone();
                let rt = saman::spawn("round-trip", async move { t2.round_trip("r1").await });
                let mut n = 0u32;
                while !rt.is_finished() {
                    n += 1;
                    assert!(
                        n < 1000,
                        "the round trip never saw the control channel's bytes"
                    );
                    tx.write_all(format!("p{n}\n").as_bytes()).await.unwrap();
                    tx.flush().await.unwrap();
                    assert_eq!(line(&mut rx).await, format!("p{n}"));
                }
                rt.await
                    .unwrap()
                    .expect("a round trip with three sessions open");
                drop((rx, rx2, rx3));
                drop(ch);
                t.stop("r1").await;
                h.end(b);
            })
        })
        .unwrap()
    }

    // [C] a real runner that answers every session with Tailscale's banner (sshd-tailscale-check.conf)
    #[test]
    #[ignore = "fleet"]
    fn needs_login_from_a_forcecommand_banner() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let h = Harness::new(b, "");
                let t = OpensshTransport::for_fleet_row(h.runtime());
                let want = LinkError::NeedsLogin(Login::Interactive {
                    url: Some("https://login.example.invalid/a/0123abcd".into()),
                });
                match t.open(&runner(&["cat"], &["cat"], &["cat"])).await {
                    Err(e) => assert_eq!(e, want),
                    Ok(_) => panic!("opened past the banner"),
                }
                assert_eq!(t.round_trip("r1").await, Err(want));
                t.stop("r1").await;
                h.end(b);
            })
        })
        .unwrap()
    }

    /// A fake `ssh` that, as ssh does with a Tailscale check, prints the check's text and a URL where its log goes (`-E`
    /// FILE, else its standard error) and then waits for the login: it never answers and never exits. Each start is
    /// counted in `runs` and its pid kept in `pid`; a `-O` (a control command) exits at once.
    fn waiting_ssh(dir: &Path) -> String {
        format!(
            r#"#!/bin/sh
d='{}'
echo "$@" >> "$d/runs"
log=
for a; do
  [ "$prev" = -E ] && log="$a"
  [ "$a" = -O ] && exit 255
  prev="$a"
done
msg='# Tailscale SSH requires an additional check.
# To authenticate, visit: https://login.example.invalid/a/0123abcd'
if [ -n "$log" ]; then printf '%s\n' "$msg" >> "$log"; else printf '%s\n' "$msg" >&2; fi
echo $$ > "$d/pid"
exec sleep 600
"#,
            dir.display()
        )
    }

    // [C] an ssh that prints a login URL and waits: the dial ends as `needs login` within the bound, with the URL, and
    // the hub does not dial again by itself (one start of ssh), and it opens nothing locally
    #[test]
    #[ignore = "fleet"]
    fn an_ssh_login_prompt_reads_as_needs_login() {
        // the fake `ssh` is first on `PATH`: this process's never changes, so the row runs in a child of this binary
        // whose `PATH` starts with the fake's folder (named by the parent)
        let Some(fake) = stig::var_os(FAKE_SSH_CHILD).map(PathBuf::from) else {
            let fake = tempfile::tempdir().unwrap();
            let bin = fake.path().join("bin");
            let mut path = std::ffi::OsString::from(&bin);
            path.push(":");
            path.push(stig::var_os("PATH").unwrap_or_default());
            let run = raun::proc::rerun_test_inheriting(
                "transport::an_ssh_login_prompt_reads_as_needs_login",
                true,
                &[
                    ("PATH", path.as_os_str()),
                    (FAKE_SSH_CHILD, fake.path().as_os_str()),
                ],
            )
            .unwrap();
            assert!(
                run.status.success(),
                "the row failed in its child:\n{}",
                run.output
            );
            return;
        };
        saman::entry(|b| {
            saman::block_on_current(async move {
                let h = Harness::new(b, "");
                let bin = fake.join("bin");
                eitri::fs::create_dir_all_async(&bin).await.unwrap();
                hlaup::write(b, &bin.join("ssh"), waiting_ssh(&fake)).unwrap();
                let t = OpensshTransport::for_fleet_row(h.runtime());
                let r = runner(&["cat"], &["cat"], &["cat"]);
                let opened = stund::real::timeout(Duration::from_secs(60), t.open(&r)).await;
                let want = LinkError::NeedsLogin(Login::Interactive {
                    url: Some("https://login.example.invalid/a/0123abcd".into()),
                });
                match opened {
                    Ok(Err(e)) => assert_eq!(e, want),
                    Ok(Ok(_)) => panic!("opened past a login prompt"),
                    Err(_) => panic!("the dial waits for a login instead of ending as needs login"),
                }
                let runs = eitri::fs::read_to_string_async(fake.join("runs"))
                    .await
                    .unwrap();
                assert_eq!(runs.lines().count(), 1, "ssh started once: {runs:?}");
                if let Ok(pid) = eitri::fs::read_to_string_async(fake.join("pid")).await {
                    Command::new("kill")
                        .arg(pid.trim())
                        .stdin(Stdio::null())
                        .output_async()
                        .await
                        .unwrap();
                }
                t.stop("r1").await;
                h.end(b);
            })
        })
        .unwrap()
    }

    /// The pid of the sshd process that serves this session's connection: the first `sshd*` above the shell.
    const SSHD_PID: &str = "p=$$; while [ \"$p\" -gt 1 ]; do \
                            case $(cat /proc/$p/comm) in sshd*) echo $p; exec cat;; esac; \
                            q=1; while read -r k v; do [ \"$k\" = PPid: ] && q=$v; done < /proc/$p/status; \
                            p=$q; done; echo none";

    // [C] a real master whose link is cut by stopping the runner's sshd for its connection (the harness has no
    // podman to disconnect a network with); the stop is confirmed over a connection of its own
    #[test]
    #[ignore = "fleet"]
    fn a_dead_link_fails_the_round_trip_though_o_check_passes() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let h = Harness::new(b, "");
                let t = OpensshTransport::for_fleet_row(h.runtime());
                let mut ch = t
                    .open(&runner(&["cat"], &["cat"], &["sh", "-c", SSHD_PID]))
                    .await
                    .unwrap();
                let mut rx = BufReader::new(&mut ch.bulk_out.rx);
                let pid = line(&mut rx).await;
                assert!(pid.parse::<u32>().is_ok(), "the session's sshd: {pid}");
                let stop = h
                    .plain_ssh(&["kill", "-STOP", &pid])
                    .status_async()
                    .await
                    .unwrap();
                assert!(stop.success(), "the runner's sshd for the master stopped");

                t.check_master("r1")
                    .await
                    .expect("-O check asks only the local socket, and passes");
                drop(rx);
                drop(ch);
                assert_eq!(t.round_trip("r1").await, Err(LinkError::Lost));

                let cont = h
                    .plain_ssh(&["kill", "-CONT", &pid])
                    .status_async()
                    .await
                    .unwrap();
                assert!(cont.success());
                t.stop("r1").await;
                h.end(b);
            })
        })
        .unwrap()
    }
}

/// A runner reached through a jump host (networking design 1.2, "a runner behind a bastion"): the user's own
/// `ProxyJump` in the user's config. Run with two runners, `fleet.sh up --runners 2`: `r2` is the jump host, `r1` the
/// runner.
mod jump {
    use super::*;
    use holl::runners::hostkey::UserFile;

    /// The fingerprints of r1's own host keys, read over the jump host with a connection that trusts nothing.
    async fn real_fingerprints(h: &Harness) -> Vec<String> {
        let out = Command::new("ssh")
            .arg("-F")
            .arg(&h.user_config)
            .args([
                "-o",
                "StrictHostKeyChecking=no",
                "-o",
                "UserKnownHostsFile=/dev/null",
            ])
            .args(["-o", "BatchMode=yes", "r1"])
            .arg("for k in /etc/ssh/ssh_host_*_key.pub; do ssh-keygen -lf $k; done")
            .stdin(Stdio::null())
            .output_async()
            .await
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .filter(|w| w.starts_with("SHA256:"))
            .map(str::to_string)
            .collect()
    }

    /// A command that prints the address its connection came from.
    const FROM: &str = "echo ${SSH_CONNECTION%% *}";

    // [C] a real ssh through a jump host: the link comes from it, the effective config names it, a host the user's
    // known_hosts knows has nothing to confirm, and one it does not know presents r1's own keys, never the jump host's.
    // The probe goes through the jump too: with one that nothing answers at, it gets no key
    #[test]
    #[ignore = "fleet"]
    fn a_runner_behind_a_jump_host_is_reached_and_its_own_host_key_is_probed_through_it() {
        saman::entry(|b| {
            saman::block_on_current(async move {
                let h = Harness::new(b, "Host r1\n  ProxyJump r2\n");
                h.user_sees(&["proxyjump r2"]).await;
                let direct = Command::new("ssh")
                    .arg("-F")
                    .arg(&h.user_config)
                    .args(["-o", "ProxyJump=none", "-o", "BatchMode=yes", "r1", FROM])
                    .stdin(Stdio::null())
                    .output_async()
                    .await
                    .unwrap();
                let harness = String::from_utf8_lossy(&direct.stdout).trim().to_string();
                assert!(!harness.is_empty(), "{direct:?}");
                let t = OpensshTransport::for_fleet_row(h.runtime());
                let r = runner(&["sh", "-c", FROM], &["cat"], &["cat"]);
                let mut ch = t.open(&r).await.unwrap();
                let mut rx = BufReader::new(&mut ch.control.rx);
                let from = line(&mut rx).await;
                assert!(
                    !from.is_empty() && from != harness,
                    "the link came from {from:?}, and the harness is {harness:?}: no jump"
                );
                let eff = effective(&generated::path(h.runtime(), "r1"), "r1")
                    .await
                    .unwrap();
                assert!(
                    eff.proxy.as_deref().is_some_and(|p| p.contains("r2")),
                    "{eff:?}"
                );
                drop(rx);
                drop(ch);
                t.stop("r1").await;

                // the harness's known_hosts holds r1's keys: nothing to confirm
                let known = t.host_keys(&r).await.unwrap();
                assert_eq!(known.user, UserFile::Known, "{known:?}");
                h.end(b);

                // the user's file for r1 alone is empty: the host is unknown, and its keys come through r2
                let empty = tempfile::NamedTempFile::new().unwrap();
                let h = Harness::new(
                    b,
                    &format!(
                        "Host r1\n  ProxyJump r2\n  UserKnownHostsFile {}\n",
                        empty.path().display()
                    ),
                );
                let t = OpensshTransport::for_fleet_row(h.runtime());
                let found = t.host_keys(&r).await.unwrap();
                assert_eq!(found.user, UserFile::Unknown, "{found:?}");
                let real = real_fingerprints(&h).await;
                assert!(!real.is_empty(), "r1 has host keys");
                assert!(!found.presented.is_empty(), "{found:?}");
                for k in &found.presented {
                    assert!(
                        real.contains(&k.fingerprint()),
                        "{} is no key of r1 ({real:?}): the jump host's key was probed",
                        k.fingerprint()
                    );
                }
                t.stop("r1").await;
                h.end(b);

                // nothing listens on port 1 of the harness: a probe that went past the jump would still get r1's keys
                let h = Harness::new(
                    b,
                    &format!(
                        "Host r1\n  ProxyJump 127.0.0.1:1\n  UserKnownHostsFile {}\n",
                        empty.path().display()
                    ),
                );
                let t = OpensshTransport::for_fleet_row(h.runtime());
                let past = t.host_keys(&r).await;
                assert!(past.is_err(), "the probe went past the jump: {past:?}");
                h.end(b);
            })
        })
        .unwrap()
    }
}

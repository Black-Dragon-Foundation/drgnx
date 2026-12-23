//! The mock's instances: their states against the virtual clock, their containers, their console text.

use super::{Out, State, b64};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use stofn::proc::Command;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Provider {
    Aws,
    Gcp,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum St {
    Pending,
    Running,
    /// Powered off and kept (GCE `stop`, or an AWS shutdown behaviour of `stop`).
    Stopped,
    /// AWS `shutting-down`, GCE `STOPPING` before the delete lands.
    Ending,
    /// AWS `terminated`; for GCE the instance no longer exists.
    Gone,
}

pub(crate) struct Instance {
    pub id: String,
    /// GCE's name; AWS has none (its Name tag, if any, is a tag).
    pub name: String,
    pub provider: Provider,
    pub zone: String,
    pub itype: String,
    pub image: String,
    /// AWS tags, GCE labels.
    pub tags: BTreeMap<String, String>,
    pub state: St,
    pub created: u64,
    pub ready_at: u64,
    pub spot: bool,
    pub shutdown_requested: String,
    pub termination_at: Option<u64>,
    pub termination_raw: Option<String>,
    pub termination_action: String,
    pub notice_at: Option<u64>,
    pub notice_secs: u64,
    pub stuck_start: bool,
    pub stuck_end: bool,
    pub end_at: Option<u64>,
    pub hostkey_gen: u32,
    pub client_token: Option<String>,
    /// GCE's `scheduling`, as sent.
    pub scheduling: Value,
    pub tokens_required: bool,
    pub hop_limit: u32,
    pub seeded: bool,
    /// What `RunInstances` passed as `UserData`, decoded: the machine reads it from the metadata.
    pub user_data: Option<String>,
    /// Its public name (`dnsName`): its container's name with containers on, else its id.
    pub address: String,
    /// Its number among the mock's machines, from [`FIRST_SLOT`]: what `{n}` stands for in `--ip` and `--run-opt`.
    pub slot: usize,
    /// Its public address (`ipAddress`), with `--ip`: the one its container has.
    pub ip: Option<String>,
}

/// The number of the first machine: the numbers are the last part of an address too.
const FIRST_SLOT: usize = 101;

impl Instance {
    pub fn new(provider: Provider, id: &str, name: &str, zone: &str, now: u64) -> Instance {
        Instance {
            id: id.into(),
            name: name.into(),
            provider,
            zone: zone.into(),
            itype: String::new(),
            image: String::new(),
            tags: BTreeMap::new(),
            state: St::Pending,
            created: now,
            ready_at: now,
            spot: false,
            shutdown_requested: "stop".into(),
            termination_at: None,
            termination_raw: None,
            termination_action: "DELETE".into(),
            notice_at: None,
            notice_secs: 120,
            stuck_start: false,
            stuck_end: false,
            end_at: None,
            hostkey_gen: 0,
            client_token: None,
            scheduling: Value::Null,
            tokens_required: false,
            hop_limit: 1,
            seeded: false,
            user_data: None,
            address: id.into(),
            slot: 0,
            ip: None,
        }
    }

    /// The instance's own key for lookups: AWS id, GCE name.
    pub fn key(&self) -> &str {
        match self.provider {
            Provider::Aws => &self.id,
            Provider::Gcp => &self.name,
        }
    }

    pub fn region(&self) -> String {
        match self.provider {
            Provider::Aws => self.zone[..self.zone.len() - 1].to_string(),
            Provider::Gcp => self
                .zone
                .rsplit_once('-')
                .map(|x| x.0.to_string())
                .unwrap_or_default(),
        }
    }

    pub fn aws_state(&self) -> (u32, &'static str) {
        match self.state {
            St::Pending => (0, "pending"),
            St::Running => (16, "running"),
            St::Stopped => (80, "stopped"),
            St::Ending => (32, "shutting-down"),
            St::Gone => (48, "terminated"),
        }
    }

    pub fn gce_state(&self) -> &'static str {
        match self.state {
            St::Pending => "PROVISIONING",
            St::Running => "RUNNING",
            St::Stopped | St::Gone => "TERMINATED",
            St::Ending => "STOPPING",
        }
    }

    /// The instance powers itself off, as its own `shutdown -h` would.
    pub fn poweroff(&mut self, now: u64) {
        if self.shutdown_requested == "terminate" {
            self.state = St::Ending;
            self.end_at = Some(now);
        } else {
            self.state = St::Stopped;
        }
    }

    pub fn notice_active(&self, now: u64) -> bool {
        self.state == St::Running && self.notice_at.is_some_and(|n| now >= n)
    }

    /// A host key's wire blob, shaped like a real one of KIND (`ed25519`, `ecdsa`) and made from the instance and its
    /// key generation: (algorithm, blob).
    fn host_key(&self, kind: &str) -> (&'static str, Vec<u8>) {
        let part =
            |n: u8| Sha256::digest(format!("{}/{}/{kind}/{n}", self.key(), self.hostkey_gen));
        let mut blob = Vec::new();
        let mut put = |b: &[u8]| {
            blob.extend_from_slice(&(b.len() as u32).to_be_bytes());
            blob.extend_from_slice(b);
        };
        let algo = if kind == "ed25519" {
            put(b"ssh-ed25519");
            put(&part(0));
            "ssh-ed25519"
        } else {
            put(b"ecdsa-sha2-nistp256");
            put(b"nistp256");
            let mut point = vec![4u8];
            point.extend_from_slice(&part(0));
            point.extend_from_slice(&part(1));
            put(&point);
            "ecdsa-sha2-nistp256"
        };
        (algo, blob)
    }

    /// What the image prints at first boot, as cloud-init's `write-ssh-key-fingerprints` does: the fingerprints
    /// through `logger -s -t cloud-init` (a syslog prefix on each line), then the public keys as they are. Empty
    /// until the instance runs.
    pub fn console_text(&self) -> String {
        if !matches!(self.state, St::Running | St::Ending) {
            return String::new();
        }
        let host = format!("root@{}", self.key());
        let pre = format!("<14>{} cloud-init: ", syslog_time(self.ready_at));
        let keys = [
            ("ED25519", self.host_key("ed25519")),
            ("ECDSA", self.host_key("ecdsa")),
        ];
        let mut t = String::from("[    0.000000] Linux version mock\n");
        t += &format!("{pre}#############################################################\n");
        t += &format!("{pre}-----BEGIN SSH HOST KEY FINGERPRINTS-----\n");
        for (name, (_, blob)) in &keys {
            let fp = format!(
                "SHA256:{}",
                b64(&Sha256::digest(blob)).trim_end_matches('=')
            );
            t += &format!("{pre}256 {fp} {host} ({name})\n");
        }
        t += &format!("{pre}-----END SSH HOST KEY FINGERPRINTS-----\n");
        t += &format!("{pre}#############################################################\n");
        t += "-----BEGIN SSH HOST KEY KEYS-----\n";
        for (_, (algo, blob)) in &keys {
            t += &format!("{algo} {} {host}\n", b64(blob));
        }
        t += "-----END SSH HOST KEY KEYS-----\n";
        t
    }

    pub fn describe(&self) -> Value {
        json!({
            "provider": if self.provider == Provider::Aws { "aws" } else { "gcp" },
            "id": self.id, "name": self.name, "zone": self.zone, "type": self.itype, "image": self.image,
            "tags": self.tags, "state": if self.provider == Provider::Aws { self.aws_state().1 } else { self.gce_state() },
            "created": self.created, "ready_at": self.ready_at, "spot": self.spot,
            "shutdown_requested": self.shutdown_requested, "notice_at": self.notice_at,
            "termination_at": self.termination_at, "client_token": self.client_token,
            "stuck": {"start": self.stuck_start, "end": self.stuck_end}, "seeded": self.seeded,
        })
    }
}

impl State {
    /// A new instance with the boot delay and the one-shot knobs (`next`) applied.
    pub fn add_instance(&mut self, mut i: Instance) -> usize {
        i.created = self.now;
        i.ready_at = self.now + self.boot_delay;
        if let Some(n) = self.next.notice_at.take() {
            i.notice_at = Some(n);
        }
        i.stuck_start |= std::mem::take(&mut self.next.stuck_start);
        i.stuck_end |= std::mem::take(&mut self.next.stuck_end);
        i.slot = FIRST_SLOT + self.instances.len();
        i.ip = self.podman.ip.as_ref().map(|ip| numbered(ip, i.slot));
        self.instances.push(i);
        self.instances.len() - 1
    }

    pub fn find(&self, provider: Provider, key: &str) -> Option<usize> {
        self.instances.iter().position(|i| {
            i.provider == provider
                && i.key() == key
                && !(provider == Provider::Gcp && i.state == St::Gone)
        })
    }
}

/// `POST /__mock/seed`: an instance the hub did not make (or one with exactly the tags the test wants).
pub(crate) fn seed(st: &mut State, b: &Value) -> Out {
    let provider = match b["provider"].as_str() {
        Some("aws") => Provider::Aws,
        Some("gcp") => Provider::Gcp,
        _ => return Out::json(400, json!({"mock": "\"provider\" is aws or gcp"})),
    };
    let Some(id) = b["id"].as_str() else {
        return Out::json(400, json!({"mock": "\"id\" is needed"}));
    };
    let zone = b["zone"].as_str().unwrap_or(if provider == Provider::Aws {
        "us-east-1a"
    } else {
        "us-central1-a"
    });
    let mut i = Instance::new(provider, id, id, zone, st.now);
    i.itype = b["type"].as_str().unwrap_or("m7g.large").into();
    i.seeded = true;
    i.shutdown_requested = "terminate".into();
    for (k, v) in b["tags"].as_object().into_iter().flatten() {
        i.tags
            .insert(k.clone(), v.as_str().unwrap_or("").to_string());
    }
    // a seeded instance is already running and never stuck
    let n = st.add_instance(i);
    st.instances[n].ready_at = st.now;
    st.instances[n].state = St::Running;
    Out::json(200, json!({"ok": true}))
}

/// The fake-runner container behind an instance: `<prefix>-cloud-<id>`, labelled with the run. Only such names are
/// ever created or removed.
#[derive(Clone)]
pub(crate) struct Podman {
    /// None: instances live in memory only.
    pub sock: Option<String>,
    pub bin: String,
    pub image: String,
    /// `--rootfs DIR`: each machine is an overlay over this root file system (on the podman host), and not of `image`.
    pub rootfs: Option<String>,
    /// `--ip ADDR`: the address of machine `{n}`, for a network with no name server.
    pub ip: Option<String>,
    pub network: String,
    pub prefix: String,
    pub run: String,
    /// The mock's own URL as the containers reach it (`--metadata-url`): each gets its instance's metadata under it.
    pub metadata: Option<String>,
    /// More `podman run` options for each instance (`--run-opt OPT`, repeatable, each one argument such as
    /// `--volume=SRC:DST:ro`, SRC on the podman host): what the fleet's runners have, their share, base image and the
    /// devices and caps rootless podman needs inside. `{n}` is the machine's number, so each can have a folder of its own.
    pub run_opts: Vec<String>,
}

/// TEXT for the machine numbered SLOT.
fn numbered(text: &str, slot: usize) -> String {
    text.replace("{n}", &slot.to_string())
}

impl Podman {
    pub fn container(&self, i: &Instance) -> String {
        format!("{}-cloud-{}", self.prefix, i.key())
    }

    fn cmd(&self, sock: &str) -> Command {
        let mut c = Command::new(&self.bin);
        c.args(["--remote", "--url", &format!("unix://{sock}")]);
        c
    }

    /// The `podman run` of instance I's container.
    fn run_args(&self, i: &Instance) -> Vec<String> {
        let mut a: Vec<String> = ["run", "-d", "--name"].map(String::from).into();
        a.push(self.container(i));
        a.extend(["--label".into(), format!("drgnx.fleet={}", self.run)]);
        a.extend([
            "--label".into(),
            format!("drgnx.cloud-instance={}", i.key()),
        ]);
        a.extend(["--memory", "1g", "--memory-swap", "1g"].map(String::from));
        a.extend(["--security-opt", "label=disable"].map(String::from));
        // the image's stand-in for cloud-init reads the instance's user-data from here (a URL, no secret)
        if let Some(md) = &self.metadata {
            a.extend([
                "--env".into(),
                format!("DRGNX_FAKE_CLOUD_METADATA={md}/__metadata/{}", i.key()),
            ]);
        }
        a.extend(self.run_opts.iter().map(|o| numbered(o, i.slot)));
        a.extend(["--network".into(), self.network.clone()]);
        if let Some(ip) = &i.ip {
            a.extend(["--ip".into(), ip.clone()]);
        }
        match &self.rootfs {
            // an overlay over the folder, which has none of an image's settings: its stop signal and its command are here
            Some(dir) => a.extend([
                "--stop-signal".into(),
                "SIGRTMIN+3".into(),
                "--rootfs".into(),
                format!("{dir}:O"),
                "/sbin/init".into(),
            ]),
            None => a.push(self.image.clone()),
        }
        a
    }

    pub fn start(&self, b: &saman::Blocking, i: &Instance) {
        let Some(sock) = &self.sock else { return };
        if i.seeded {
            return;
        }
        let name = self.container(i);
        match self.cmd(sock).args(self.run_args(i)).output(b) {
            Ok(o) if o.status.success() => {}
            Ok(o) => annall::err_line(&format!(
                "ratatoskr-mock cloud: starting {name} failed: {}",
                String::from_utf8_lossy(&o.stderr)
            )),
            Err(e) => annall::err_line(&format!(
                "ratatoskr-mock cloud: cannot run {}: {e}",
                self.bin
            )),
        }
    }

    pub fn stop(&self, b: &saman::Blocking, i: &Instance) {
        let Some(sock) = &self.sock else { return };
        let name = self.container(i);
        if i.seeded || !name.starts_with(&format!("{}-cloud-", self.prefix)) {
            return;
        }
        // best effort: a container that is gone already is as removed
        annall::done(
            self.cmd(sock)
                .args(["rm", "-f", "-t", "0", &name])
                .output(b),
            "remove an instance's container",
        );
    }

    /// The instance's console, where the image prints its host keys: the fake runner's `/run/fleet-console` (a
    /// container has no serial port, and systemd as its PID 1 sends nothing to `podman logs`). Empty until the image
    /// has written it; None without containers.
    pub fn console(&self, b: &saman::Blocking, i: &Instance) -> Option<String> {
        let sock = self.sock.as_ref().filter(|_| !i.seeded)?;
        let out = self
            .cmd(sock)
            .args(["exec", &self.container(i), "cat", "/run/fleet-console"])
            .output(b)
            .ok()?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// New host keys in the instance's container, its sshd restarted on them; returns once it has. False without
    /// containers.
    pub fn rotate_hostkeys(&self, b: &saman::Blocking, i: &Instance) -> bool {
        let Some(sock) = self.sock.as_ref().filter(|_| !i.seeded) else {
            return false;
        };
        let script = "rm -f /etc/ssh/ssh_host_* && ssh-keygen -A && systemctl restart sshd.service";
        let ok = self
            .cmd(sock)
            .args(["exec", &self.container(i), "sh", "-c", script])
            .status(b)
            .is_ok_and(|s| s.success());
        if !ok {
            annall::err_line(&format!(
                "ratatoskr-mock cloud: new host keys in {} failed",
                self.container(i)
            ));
        }
        true
    }
}

/// `2026-11-06T00:00:00Z`.
pub(crate) fn iso(secs: u64) -> String {
    stund::rfc3339(secs)
}

/// `Nov  6 00:00:00`, a syslog (RFC 3164) time as `logger` prints it.
pub(crate) fn syslog_time(secs: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (_, m, d) = stund::civil_from_days((secs / 86400) as i64);
    let r = secs % 86400;
    format!(
        "{} {d:>2} {:02}:{:02}:{:02}",
        MONTHS[(m - 1) as usize],
        r / 3600,
        r % 3600 / 60,
        r % 60
    )
}

/// Only the `Z` form, with optional fraction.
pub(crate) fn parse_iso(s: &str) -> Option<u64> {
    s.ends_with('Z').then(|| stund::parse_rfc3339(s)).flatten()
}

#[cfg(test)]
mod tests {
    use super::super::ec2::instance_xml;
    use super::*;

    // [D] pure: on a network with no name server each machine has an address of its own, which `DescribeInstances` gives,
    // its own number in each `--run-opt`, and the root file system in place of an image; without the options nothing of
    // it shows
    #[test]
    fn a_machine_has_its_address_its_number_and_the_root_file_system() {
        saman::entry(|b| {
            let podman = |rootfs: Option<&str>, ip: Option<&str>| Podman {
                sock: Some("/run/none.sock".into()),
                bin: "podman".into(),
                image: "img".into(),
                rootfs: rootfs.map(String::from),
                ip: ip.map(String::from),
                network: "net".into(),
                prefix: "p".into(),
                run: "r".into(),
                metadata: None,
                run_opts: vec!["--volume=/v/m{n}:/s".into()],
            };
            let two = |p: Podman| {
                let mut st = State::new(b, None, p, None);
                ["i-1", "i-2"].map(|id| {
                    let i = Instance::new(Provider::Aws, id, id, "us-east-1a", st.now);
                    let n = st.add_instance(i);
                    let i = &st.instances[n];
                    (st.podman.run_args(i), instance_xml(i))
                })
            };
            let has = |a: &[String], x: &str, y: &str| a.windows(2).any(|w| w[0] == x && w[1] == y);
            for ((args, xml), n) in two(podman(Some("/root"), Some("10.9.0.{n}")))
                .iter()
                .zip([101, 102])
            {
                let ip = format!("10.9.0.{n}");
                assert!(has(args, "--ip", &ip), "{args:?}");
                assert!(
                    xml.contains(&format!("<ipAddress>{ip}</ipAddress>")),
                    "{xml}"
                );
                assert!(args.contains(&format!("--volume=/v/m{n}:/s")), "{args:?}");
                assert!(args.ends_with(&["/root:O".into(), "/sbin/init".into()]));
                assert!(args.contains(&"--rootfs".into()) && !args.contains(&"img".into()));
            }
            for (args, xml) in two(podman(None, None)) {
                assert_eq!(args.last().map(String::as_str), Some("img"));
                assert!(!args.iter().any(|a| a == "--ip" || a == "--rootfs"));
                assert!(!xml.contains("ipAddress"), "{xml}");
            }
        })
        .unwrap();
    }
}

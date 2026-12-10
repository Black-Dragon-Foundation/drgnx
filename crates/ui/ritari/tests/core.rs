//! T0 tests of the recorder core: sockets, globals from a profile, the commit log, the control channel.
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};

struct Recorder {
    child: raun::proc::TestChild,
    dir: PathBuf,
    socket: String,
    /// The scratch folder: removed when the recorder goes (after its drop has killed the child).
    _scratch: tempfile::TempDir,
}

impl Recorder {
    fn start(b: &saman::Blocking, profile: &Value) -> Recorder {
        let scratch = tempfile::Builder::new()
            .prefix("nh-test-")
            .tempdir()
            .unwrap();
        let dir = scratch.path().to_path_buf();
        // the wayland socket's name: the scratch folder's own
        let socket = dir.file_name().unwrap().to_string_lossy().into_owned();
        let profile_path = dir.join("profile.json");
        eitri::replace_file(b, &profile_path, profile.to_string().as_bytes()).unwrap();
        let control = dir.join("control");
        let mut child = raun::proc::TestChild::start(
            std::path::Path::new(env!("CARGO_BIN_EXE_nh-recorder")),
            &[
                "--socket".as_ref(),
                socket.as_ref(),
                "--control".as_ref(),
                control.as_ref(),
                "--profile".as_ref(),
                profile_path.as_ref(),
            ],
            &[(stig::SYSTEM_RUNTIME_VAR, dir.as_os_str())],
        )
        .expect("spawn nh-recorder");
        assert_eq!(child.read_line().unwrap(), "READY\n");
        Recorder {
            child,
            dir,
            socket,
            _scratch: scratch,
        }
    }

    fn control(&self, b: &saman::Blocking, req: Value) -> Value {
        let mut s = eitri::socket::connect_unix(b, self.dir.join("control")).unwrap();
        writeln!(s, "{req}").unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn connect(&self, b: &saman::Blocking) -> Connection {
        Connection::from_socket(
            eitri::socket::connect_unix(b, self.dir.join(&self.socket)).unwrap(),
        )
        .unwrap()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.child.kill();
    }
}

fn six() -> Value {
    json!({"name": "t", "globals": {"wl_compositor": 5, "wl_shm": 1, "wl_subcompositor": 1, "wl_seat": 7,
                                    "wl_output": 4, "xdg_wm_base": 5}})
}

#[derive(Default)]
struct Client {
    globals: BTreeMap<String, u32>,
    names: BTreeMap<String, u32>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        s: &mut Self,
        _: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = e
        {
            s.names.insert(interface.clone(), name);
            s.globals.insert(interface, version);
        }
    }
}

macro_rules! ignore_events {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for Client {
            fn event(_: &mut Self, _: &$t, _: <$t as wayland_client::Proxy>::Event, _: &(), _: &Connection,
                     _: &QueueHandle<Self>) {}
        }
    )*};
}
ignore_events!(
    wl_compositor::WlCompositor,
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    wl_surface::WlSurface
);

#[test]
fn core_ready_line_then_both_sockets() {
    saman::entry(|b| {
        let r = Recorder::start(b, &six());
        assert!(eitri::fs::present(b, r.dir.join(&r.socket)));
        assert!(eitri::fs::present(b, r.dir.join("control")));
    })
    .unwrap();
}

#[test]
fn core_globals_follow_profile() {
    saman::entry(|b| {
        let r = Recorder::start(b, &six());
        let conn = r.connect(b);
        let mut queue = conn.new_event_queue::<Client>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Client::default();
        queue.roundtrip(&mut client).unwrap();
        let want: BTreeMap<String, u32> = [
            ("wl_compositor", 5),
            ("wl_shm", 1),
            ("wl_subcompositor", 1),
            ("wl_seat", 7),
            ("wl_output", 4),
            ("xdg_wm_base", 5),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        assert_eq!(client.globals, want);
        let reply = r.control(b, json!({"cmd": "globals"}));
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["globals"], serde_json::to_value(&want).unwrap());
    })
    .unwrap();
}

#[test]
fn core_profiles_serve_a_data_device_manager() {
    saman::entry(|b| {
        // GTK 3 adds no seat until a wl_data_device_manager is bound, and then dies on its first seat lookup
        for p in ["sway", "mutter", "kwin"] {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("profiles/{p}.json"));
            let profile: Value =
                serde_json::from_str(&eitri::read_string(b, &path, 1 << 20).unwrap()).unwrap();
            let r = Recorder::start(b, &profile);
            let conn = r.connect(b);
            let mut queue = conn.new_event_queue::<Client>();
            let _registry = conn.display().get_registry(&queue.handle(), ());
            let mut client = Client::default();
            queue.roundtrip(&mut client).unwrap();
            assert_eq!(
                client.globals.get("wl_data_device_manager"),
                Some(&3),
                "{p}"
            );
        }
    })
    .unwrap();
}

#[test]
fn core_commit_is_logged() {
    saman::entry(|b| {
        let r = Recorder::start(b, &six());
        let conn = r.connect(b);
        let mut queue = conn.new_event_queue::<Client>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut client = Client::default();
        queue.roundtrip(&mut client).unwrap();
        let compositor: wl_compositor::WlCompositor =
            registry.bind(client.names["wl_compositor"], 5, &qh, ());
        let shm: wl_shm::WlShm = registry.bind(client.names["wl_shm"], 1, &qh, ());
        let file = tempfile::tempfile_in(&r.dir).unwrap();
        file.set_len(64 * 32 * 4).unwrap();
        let pool = shm.create_pool(file.as_fd(), 64 * 32 * 4, &qh, ());
        let buffer = pool.create_buffer(0, 64, 32, 256, wl_shm::Format::Argb8888, &qh, ());
        let surface = compositor.create_surface(&qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, 64, 32);
        surface.commit();
        queue.roundtrip(&mut client).unwrap();
        let reply = r.control(b, json!({"cmd": "log", "since": 0}));
        assert_eq!(reply["ok"], true);
        let commits = reply["commits"].as_array().unwrap();
        assert_eq!(commits.len(), 1, "{reply}");
        let c = &commits[0];
        assert_eq!(c["buffer"]["w"], 64);
        assert_eq!(c["buffer"]["h"], 32);
        assert_eq!(c["buffer"]["stride"], 256);
        assert_eq!(
            c["damage"],
            json!([{"kind": "surface", "rect": [0, 0, 64, 32]}])
        );
        assert_eq!(c["role"], "none");
        assert_eq!(c["seq"], 1);
        assert_eq!(reply["next"], 2);
        let later = r.control(b, json!({"cmd": "log", "since": 2}));
        assert_eq!(later["commits"], json!([]));
    })
    .unwrap();
}

#[test]
fn core_quit_exits_zero() {
    saman::entry(|b| {
        let mut r = Recorder::start(b, &six());
        let reply = r.control(b, json!({"cmd": "quit"}));
        assert_eq!(reply["ok"], true);
        let status = r.child.wait().unwrap();
        assert_eq!(status.code(), Some(0));
        assert!(!eitri::fs::present(b, r.dir.join(&r.socket)));
        assert!(!eitri::fs::present(b, r.dir.join("control")));
    })
    .unwrap();
}

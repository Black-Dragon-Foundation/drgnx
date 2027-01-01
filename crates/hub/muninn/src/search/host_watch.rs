//! The host watch (Hrafn B2-b): the kernel's announcements of a change that moves the engine's plan, so the engine's
//! owner is told by an event and no timer or poll finds out. One thread reads the kernel's uevent netlink socket
//! (`NETLINK_KOBJECT_UEVENT`, group 1: the kernel's own messages, never udev's), and calls its owner's function once per
//! kind of change in a burst: [`HostEvent::Devices`] (a GPU driver module came or went, a DRM card came, went or was
//! reset) and [`HostEvent::Power`] (a power supply changed: the charger was plugged or pulled).
//!
//! The message is only a trigger: the owner reads the machine, or the power, again by itself. So a message that is not
//! the kernel's (a process that may write to the group) can cost one read, and never decides anything.
//!
//! What is verified by the kernel's source, and what only by a probe, is in the design
//! (`docs/specs/drgnx/2026-12-15-hrafn-engine-state.md`, "The host watch"). Linux only: macOS has no uevents, and its
//! watch (Metal's device observer, IOKit's power notices) is a separate part of the same name on that platform.

/// What changed on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostEvent {
    /// A GPU or its driver came, went or was reset: the machine's devices are read again.
    Devices,
    /// A power supply changed: whether the host is on battery is read again.
    Power,
}

/// The GPU drivers whose load and unload move the plan (their module names in `/sys/module`).
pub const GPU_MODULES: [&str; 9] = [
    "nvidia",
    "nvidia_modeset",
    "nvidia_uvm",
    "nvidia_drm",
    "amdgpu",
    "radeon",
    "i915",
    "xe",
    "nouveau",
];

/// One kernel uevent message, as the socket gives it: `ACTION@DEVPATH`, a NUL, then `KEY=VALUE` entries each ended by a
/// NUL (`lib/kobject_uevent.c`, `alloc_uevent_skb` and `kobject_uevent_env`).
#[derive(Debug, PartialEq, Eq)]
pub struct Uevent<'a> {
    pub action: &'a str,
    pub devpath: &'a str,
    pub env: Vec<(&'a str, &'a str)>,
}

impl Uevent<'_> {
    /// The value of KEY.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.env.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }
}

/// MESSAGE as an event; none when it is not a kernel uevent (udev's own messages start with `libudev`, and anything
/// else has no `@` header or no `ACTION=`, `DEVPATH=` and `SUBSYSTEM=`).
pub fn parse(message: &[u8]) -> Option<Uevent<'_>> {
    let end = message.iter().position(|&b| b == 0)?;
    let header = std::str::from_utf8(&message[..end]).ok()?;
    let (action, devpath) = header.split_once('@')?;
    let mut env = Vec::new();
    for entry in message[end + 1..].split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let (key, value) = std::str::from_utf8(entry).ok()?.split_once('=')?;
        env.push((key, value));
    }
    let event = Uevent {
        action,
        devpath,
        env,
    };
    // a kernel message names its action, its path and its subsystem in its keys too
    event.get("ACTION")?;
    event.get("DEVPATH")?;
    event.get("SUBSYSTEM")?;
    Some(event)
}

/// The keys of a DRM `change` that is about a monitor (`drm_sysfs_hotplug_event` and the connector forms, a lease): no
/// change of the GPUs.
const MONITOR_KEYS: [&str; 4] = ["HOTPLUG", "CONNECTOR", "PROPERTY", "LEASE"];

/// What EVENT means for the engine, if anything.
pub fn classify(event: &Uevent<'_>) -> Option<HostEvent> {
    let changed = matches!(event.action, "add" | "remove");
    match event.get("SUBSYSTEM")? {
        "module" => {
            let name = event.devpath.strip_prefix("/module/")?;
            (changed && GPU_MODULES.contains(&name)).then_some(HostEvent::Devices)
        }
        "drm" => {
            if event.get("DEVTYPE") != Some("drm_minor") {
                return None;
            }
            let monitor = MONITOR_KEYS.iter().any(|k| event.get(k).is_some());
            let reset = event.action == "change" && !monitor;
            (changed || reset).then_some(HostEvent::Devices)
        }
        "power_supply" => {
            matches!(event.action, "add" | "remove" | "change").then_some(HostEvent::Power)
        }
        _ => None,
    }
}

/// The distinct host events in MESSAGES (each one kernel message), in the order they first came: a burst of messages is
/// one call per kind.
pub fn events_of<'a>(messages: impl IntoIterator<Item = &'a [u8]>) -> Vec<HostEvent> {
    let mut out: Vec<HostEvent> = Vec::new();
    for message in messages {
        if let Some(e) = parse(message).as_ref().and_then(classify)
            && !out.contains(&e)
        {
            out.push(e);
        }
    }
    out
}

pub use crate::platform::HostWatch;

#[cfg(test)]
mod tests {
    use super::*;

    /// A kernel message of ACTION at DEVPATH in SUBSYSTEM with EXTRA keys, as `kobject_uevent_env` builds it.
    fn msg(action: &str, devpath: &str, subsystem: &str, extra: &[&str]) -> Vec<u8> {
        let mut m = format!(
            "{action}@{devpath}\0ACTION={action}\0DEVPATH={devpath}\0SUBSYSTEM={subsystem}\0"
        );
        for e in extra {
            m.push_str(e);
            m.push('\0');
        }
        m.push_str("SEQNUM=4711\0");
        m.into_bytes()
    }

    fn of(message: &[u8]) -> Option<HostEvent> {
        classify(&parse(message)?)
    }

    const CARD: &str = "/devices/pci0000:00/0000:00:01.0/0000:01:00.0/drm/card1";

    /// Kernel source: `do_init_module` sends `KOBJ_ADD` of the module's kobject; `__kobject_del` sends `KOBJ_REMOVE` of a
    /// kobject that sent an add. The path of a module's kobject is `/module/<name>` (`mod_sysfs_init`:
    /// `kobject_init_and_add(&mod->mkobj.kobj, &module_ktype, NULL, "%s", mod->name)`).
    #[test]
    fn a_gpu_driver_module_that_loads_or_unloads_is_a_device_change() {
        for name in GPU_MODULES {
            let path = format!("/module/{name}");
            for action in ["add", "remove"] {
                assert_eq!(
                    of(&msg(action, &path, "module", &[])),
                    Some(HostEvent::Devices),
                    "{action} {name}"
                );
            }
        }
        // a module that is no GPU's, and a change of a module's own attributes, move nothing
        assert_eq!(
            of(&msg("add", "/module/snd_hda_intel", "module", &[])),
            None
        );
        assert_eq!(of(&msg("change", "/module/nvidia", "module", &[])), None);
    }

    /// Kernel source: `drm_sysfs_minor_alloc` makes `card%d` with the device type `drm_minor`; the driver core sends the
    /// add and the remove. A hotplug of a monitor is `KOBJ_CHANGE` with `HOTPLUG=1` (`drm_sysfs_hotplug_event`, with
    /// `CONNECTOR=` and `PROPERTY=` in the connector forms, `LEASE=1` for a lease) and moves nothing here.
    #[test]
    fn a_drm_card_that_comes_goes_or_resets_is_a_device_change_and_a_monitor_is_not() {
        let minor = [
            "DEVTYPE=drm_minor",
            "DEVNAME=dri/card1",
            "MAJOR=226",
            "MINOR=1",
        ];
        for action in ["add", "remove"] {
            assert_eq!(
                of(&msg(action, CARD, "drm", &minor)),
                Some(HostEvent::Devices),
                "{action}"
            );
        }
        // a change with none of the monitor keys (a GPU reset says `RESET=1`)
        assert_eq!(
            of(&msg(
                "change",
                CARD,
                "drm",
                &["DEVTYPE=drm_minor", "RESET=1"]
            )),
            Some(HostEvent::Devices)
        );
        for monitor in ["HOTPLUG=1", "CONNECTOR=77", "PROPERTY=12", "LEASE=1"] {
            assert_eq!(
                of(&msg("change", CARD, "drm", &["DEVTYPE=drm_minor", monitor])),
                None,
                "{monitor}"
            );
        }
        // a connector's device (`card1-DP-1`) and a render node's other kinds are not cards
        assert_eq!(
            of(&msg(
                "add",
                &format!("{CARD}/card1-DP-1"),
                "drm",
                &["DEVTYPE=drm_connector"]
            )),
            None
        );
    }

    /// Kernel source: `power_supply_changed_work` sends `KOBJ_CHANGE` of the supply's device, in the class
    /// `power_supply`.
    #[test]
    fn a_power_supply_that_changes_is_a_power_change() {
        let ac = "/devices/LNXSYSTM:00/LNXSYBUS:00/ACPI0003:00/power_supply/AC";
        assert_eq!(
            of(&msg(
                "change",
                ac,
                "power_supply",
                &["POWER_SUPPLY_ONLINE=0"]
            )),
            Some(HostEvent::Power)
        );
        assert_eq!(
            of(&msg("add", ac, "power_supply", &[])),
            Some(HostEvent::Power)
        );
        assert_eq!(
            of(&msg("remove", ac, "power_supply", &[])),
            Some(HostEvent::Power)
        );
    }

    /// A message that is not a kernel uevent is none: udev's own (group 2), a short one, text with no NUL, a header with
    /// no keys, and one with no `SUBSYSTEM=`.
    #[test]
    fn what_is_not_a_kernel_uevent_is_none() {
        assert_eq!(parse(b"libudev\0\xfe\xed\xca\xfe\0\0\0\0"), None);
        assert_eq!(parse(b""), None);
        assert_eq!(parse(b"add@/module/nvidia"), None);
        assert_eq!(parse(b"add@/module/nvidia\0"), None);
        assert_eq!(
            parse(b"add@/module/nvidia\0ACTION=add\0DEVPATH=/module/nvidia\0"),
            None
        );
        assert_eq!(parse(&[0xff, 0xfe, 0, 0xff]), None);
        let ok = msg("add", "/module/nvidia", "module", &[]);
        let event = parse(&ok).unwrap();
        assert_eq!(event.action, "add");
        assert_eq!(event.devpath, "/module/nvidia");
        assert_eq!(event.get("SUBSYSTEM"), Some("module"));
        assert_eq!(event.get("SEQNUM"), Some("4711"));
    }

    /// A started watch ends at its stop (the eventfd wakes its `poll`), not at the next change of the host. A sandbox with
    /// no uevent socket has nothing to watch: no watch, nothing to stop.
    #[test]
    fn a_started_watch_ends_at_its_stop() {
        saman::entry(|b| {
            if let Some(w) = HostWatch::start("host-watch-test", |_| {}) {
                w.stop(b);
            }
        })
        .unwrap();
    }

    /// A burst is one call per kind, in the order of the first message of each kind.
    #[test]
    fn a_burst_is_one_event_per_kind() {
        let card = msg("add", CARD, "drm", &["DEVTYPE=drm_minor"]);
        let ac = msg("change", "/devices/x/power_supply/AC", "power_supply", &[]);
        let module = msg("add", "/module/nvidia_drm", "module", &[]);
        let junk = msg("add", "/devices/x/usb1", "usb", &[]);
        let burst: Vec<&[u8]> = vec![&junk, &ac, &card, &module, &ac, &card];
        assert_eq!(events_of(burst), vec![HostEvent::Power, HostEvent::Devices]);
        assert_eq!(events_of(Vec::<&[u8]>::new()), vec![]);
        assert_eq!(events_of(vec![junk.as_slice()]), vec![]);
    }
}

//! What a cgroup read and wrote on the disks, from its `io.stat`.
//!
//! test-pattern: [D] a fixture `/sys` in a temp dir (`dev/block/MAJ:MIN`, a link to the device), read by `io_stat`.

use super::super::{Devices, IoBytes, Probe, io_stat};
use std::path::Path;

/// A `/sys` in ROOT whose block devices are DEVICES: the number, and where its link goes under `devices`.
fn sys(b: &saman::Blocking, root: &Path, devices: &[(&str, &str)]) {
    let at = root.join("dev/block");
    eitri::fs::create_dir_all(b, &at).unwrap();
    for (n, to) in devices {
        eitri::fs::symlink(b, format!("../../devices/{to}"), at.join(n)).unwrap();
    }
}

const NVME: (&str, &str) = ("259:0", "pci0000:00/0000:09:00.0/nvme/nvme1/nvme1n1");
const CRYPT: (&str, &str) = ("252:0", "virtual/block/dm-0");
const ZRAM: (&str, &str) = ("251:0", "virtual/block/zram0");

/// [D] (desktop, 2026-12-22) An encrypted disk is two devices, and the kernel counts each byte at both; compressed swap in
/// memory is a third. The job's bytes are the disk's: each once, reads and writes apart.
#[test]
fn a_stacked_devices_bytes_count_once() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        sys(b, d.path(), &[NVME, CRYPT, ZRAM]);
        let text = "251:0 rbytes=7000 wbytes=9000 rios=1 wios=1 dbytes=0 dios=0\n\
                    259:0 rbytes=100 wbytes=900 rios=2 wios=3 dbytes=50 dios=1\n\
                    252:0 rbytes=100 wbytes=900 rios=2 wios=3 dbytes=50 dios=1\n";
        assert_eq!(
            io_stat(b, text, &mut Devices::of(d.path())),
            IoBytes {
                read: 100,
                written: 900
            }
        );
    })
    .unwrap();
}

/// [D] Two disks are two counts, and a device that `/sys` does not name counts as a disk.
#[test]
fn each_disk_counts() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        sys(b, d.path(), &[NVME]);
        let text = "259:0 rbytes=1 wbytes=2\n8:0 rbytes=10 wbytes=20\n";
        assert_eq!(
            io_stat(b, text, &mut Devices::of(d.path())),
            IoBytes {
                read: 11,
                written: 22
            }
        );
    })
    .unwrap();
}

/// [D] A machine whose disk is itself a virtual device (a multipath head) lists no other: the busiest one is the count.
#[test]
fn a_machine_with_virtual_devices_only_counts_the_busiest() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        sys(b, d.path(), &[CRYPT, ZRAM]);
        let text = "252:0 rbytes=30 wbytes=40\n251:0 rbytes=1 wbytes=2\n";
        assert_eq!(
            io_stat(b, text, &mut Devices::of(d.path())),
            IoBytes {
                read: 30,
                written: 40
            }
        );
    })
    .unwrap();
}

/// [D] A reader of many cgroups asks `/sys` for a device once, until it forgets: then a number that is another device's now
/// reads as that one.
#[test]
fn a_device_is_asked_for_once_until_it_is_forgotten() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        sys(b, d.path(), &[NVME, CRYPT]);
        let mut devices = Devices::of(d.path());
        let text = "259:0 rbytes=1 wbytes=2\n252:0 rbytes=1 wbytes=2\n";
        let once = IoBytes {
            read: 1,
            written: 2,
        };
        for _ in 0..5 {
            assert_eq!(io_stat(b, text, &mut devices), once);
        }
        assert_eq!(devices.links, 2, "two devices, five cgroups");
        // the mapper's number is a real disk's from now on
        let at = d.path().join("dev/block/252:0");
        eitri::fs::remove_file(b, &at).unwrap();
        eitri::fs::symlink(b, "../../devices/pci0000:00/ata1/block/sda", &at).unwrap();
        devices.forget();
        assert_eq!(io_stat(b, text, &mut devices).sum(), 6);
    })
    .unwrap();
}

/// [D] The look at the machine has each job's count from its slice, and none for a slice with no `io.stat`: the user's slice
/// has no `io` controller there, and that is not the same as no disk work.
#[test]
fn the_look_has_each_jobs_count_or_says_that_there_is_none() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let write = |path: std::path::PathBuf, text: &str| {
            eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
            eitri::replace_file(b, &path, text.as_bytes()).unwrap();
        };
        let probe = Probe {
            name: "m".into(),
            proc_root: d.path().join("proc"),
            sys_root: d.path().join("sys"),
            manager: d.path().join("mgr"),
            runtime_dir: d.path().join("run"),
            folder: d.path().to_path_buf(),
            slice_root: "t".into(),
        };
        write(
            d.path().join("proc/meminfo"),
            "MemTotal: 2048 kB\nMemAvailable: 1024 kB\n",
        );
        for slice in ["t-a.slice", "t-b.slice"] {
            write(probe.slice_dir(slice).join("memory.current"), "0\n");
        }
        write(
            probe.slice_dir("t-a.slice").join("io.stat"),
            "8:0 rbytes=100 wbytes=900 rios=2 wios=3 dbytes=0 dios=0\n",
        );
        write(
            probe.slice_dir("t-a.slice").join(crate::linux::psi::CGROUP_IO),
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=70\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=30\n",
        );
        write(
            d.path().join("sys/fs/cgroup/io.stat"),
            "8:0 rbytes=500 wbytes=2500 rios=2 wios=3 dbytes=0 dios=0\n",
        );
        let jobs = ["a", "b"].map(|j| (j.to_string(), format!("t-{j}.slice")));
        let read = probe.pressure_read(b, "t-work.slice", &jobs).unwrap();
        assert_eq!(read.jobs["a"].io_bytes, Some(1000));
        assert_eq!(read.jobs["a"].io_written, 900);
        assert_eq!(read.jobs["a"].io_full_us, 30, "all its processes waited");
        assert_eq!(read.machine_io_bytes, Some(3000), "with every program's");
        assert_eq!(read.jobs["b"].io_bytes, None);
    })
    .unwrap();
}

//! What a cgroup read and wrote on the disks, from its `io.stat`.
//!
//! test-pattern: [D] a fixture `/sys` in a temp dir (`dev/block/MAJ:MIN`, a link to the device), read by `io_stat`.

use super::super::{IoBytes, io_stat};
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
            io_stat(b, text, d.path()),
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
            io_stat(b, text, d.path()),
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
            io_stat(b, text, d.path()),
            IoBytes {
                read: 30,
                written: 40
            }
        );
    })
    .unwrap();
}

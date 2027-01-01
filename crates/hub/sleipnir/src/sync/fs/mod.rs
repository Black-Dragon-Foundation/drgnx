//! The filesystem layer of the disk's health (Task 28; `docs/develop/sleipnir.md`, "Disk health on every filesystem").
//!
//! Each registered root (the runner folder, the slot and output folders, the image store's graph root) is mapped to
//! its mount and type from `mountinfo`, and read: the common readings of every type (free and total bytes, free
//! inodes, the root-reserved blocks, a read-only flip, the device's mean latency from `diskstats`, an NVMe's
//! temperature from hwmon, and the quota that applies to the runner's user), then the adapter of the type
//! ([`btrfs`], [`ext4`], [`xfs`], [`zfs`], [`bcachefs`], [`f2fs`], [`apfs`], [`overlay`], [`tmpfs`], [`network`]), which
//! adds its own readings and notes. A type with no adapter keeps the common readings and says so; an unreadable file
//! is an unknown reading, never an error. Nothing here runs a root command: a note carries the command for the user.
//!
//! Every read goes through a [`Ctx`]: the roots of `/proc` and `/sys`, `statvfs`, the quota and the outside tools are
//! injected, so a row drives each adapter over a fixture tree.

pub mod apfs;
pub mod bcachefs;
pub mod btrfs;
#[cfg(target_os = "macos")]
mod darwin;
pub mod ext4;
pub mod f2fs;
#[cfg(not(target_os = "macos"))]
mod linux;
pub mod network;
pub mod overlay;
pub mod provider;
pub mod tmpfs;
pub mod xfs;
pub mod zfs;

#[cfg(target_os = "macos")]
use darwin::mounts;
#[cfg(not(target_os = "macos"))]
use linux::mounts;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use forseti::disk::FsReading;
use forseti::disk::real::Volume;

/// Where the machine's files are read from (a test points them at a fixture tree).
#[derive(Clone, Debug)]
pub struct Roots {
    pub proc: PathBuf,
    pub sys: PathBuf,
}

impl Roots {
    /// This machine's own.
    pub fn machine() -> Roots {
        Roots {
            proc: crate::platform::PROC_ROOT.into(),
            sys: crate::platform::SYS_ROOT.into(),
        }
    }
}

/// One line of `mountinfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub point: String,
    pub fstype: String,
    pub source: String,
    /// The mount's options and its super block's, comma-joined.
    pub options: String,
    /// `major:minor`.
    pub dev: String,
}

/// `statvfs`, in bytes and counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Statv {
    pub total: u64,
    /// What a non-root user may use.
    pub avail: u64,
    /// What root may use.
    pub free: u64,
    pub files: u64,
    pub ffree: u64,
    pub read_only: bool,
}

/// What a read needs from the machine.
pub struct Ctx<'a> {
    pub roots: &'a Roots,
    pub statv: &'a dyn Fn(&Path) -> io::Result<Statv>,
    /// The bytes the runner's user may still write under a quota on MOUNT, when one applies.
    pub quota: &'a dyn Fn(&Mount) -> Option<u64>,
    /// An outside tool's stdout (`zpool`, `zfs`, `tmutil`, `diskutil`), none when it is missing or fails.
    pub tool: &'a dyn Fn(&str, &[&str]) -> Option<String>,
}

/// The mounts in TEXT (`/proc/self/mountinfo`).
pub fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let dash = f.iter().position(|w| *w == "-")?;
            if dash < 6 || f.len() < dash + 3 {
                return None;
            }
            Some(Mount {
                point: unescape(f[4]),
                fstype: f[dash + 1].to_string(),
                source: unescape(f[dash + 2]),
                options: [f[5], f.get(dash + 3).copied().unwrap_or("")]
                    .iter()
                    .filter(|s| !s.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join(","),
                dev: f[2].to_string(),
            })
        })
        .collect()
}

/// `\040` and the like in a `mountinfo` path.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let octal = b
            .get(i + 1..i + 4)
            .filter(|d| d.iter().all(|c| (b'0'..=b'7').contains(c)));
        match (b[i], octal) {
            (b'\\', Some(d)) => {
                let v = d.iter().fold(0u32, |a, c| a * 8 + u32::from(c - b'0'));
                out.push(v as u8);
                i += 4;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The mount that holds PATH: the longest mount point it is under (the later one on a tie: it covers the earlier).
pub fn mount_for<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a Mount> {
    mounts
        .iter()
        .filter(|m| path.starts_with(&m.point))
        .max_by_key(|m| m.point.len())
}

/// PATH's filesystem: the common readings, then its adapter's.
pub fn read(b: &saman::Blocking, path: &Path, mounts: &[Mount], ctx: &Ctx) -> Option<FsReading> {
    let mut at = path.to_path_buf();
    let mut m = mount_for(mounts, &at)?;
    // an overlay holds nothing: the filesystem under its upper layer is the one read
    for _ in 0..4 {
        if m.fstype != "overlay" {
            break;
        }
        let Some(under) = overlay::underlying(m) else {
            break;
        };
        let Some(next) = mount_for(mounts, &under).filter(|n| n.point != m.point) else {
            break;
        };
        at = under;
        m = next;
    }
    let sv = (ctx.statv)(Path::new(&m.point)).ok()?;
    // read-only is asked of the path itself, not of the mount that holds its name: a Mac's `/Users` is under `/` by
    // name, and `/` is the sealed read-only system volume, while the file is on the data volume (a firmlink). The sizes
    // stay the mount's, so a project quota on the folder is not taken for the disk's size. A folder not made yet is
    // judged by its mount.
    let read_only = (ctx.statv)(&at).map_or(sv.read_only, |own| own.read_only);
    let mut r = FsReading {
        mount: m.point.clone(),
        fstype: m.fstype.clone(),
        free: sv.avail,
        total: sv.total,
        inodes_free: (sv.files > 0).then_some(sv.ffree),
        inodes_total: (sv.files > 0).then_some(sv.files),
        reserved: Some(sv.free.saturating_sub(sv.avail)),
        read_only: read_only || m.options.split(',').any(|o| o == "ro"),
        quota_free: (ctx.quota)(m),
        latency_ms: None,
        temp_c: None,
        adapter: true,
        network: network::is_network(&m.fstype),
        memory: false,
        btrfs: None,
        notes: Vec::new(),
    };
    device(b, m, ctx.roots, &mut r);
    match m.fstype.as_str() {
        "btrfs" => btrfs::read(b, m, &at, ctx, &mut r),
        "ext2" | "ext3" | "ext4" => ext4::read(b, m, &at, ctx, &mut r),
        "xfs" => xfs::read(m, &at, ctx, &mut r),
        "zfs" => zfs::read(m, &at, ctx, &mut r),
        "bcachefs" => bcachefs::read(b, m, &at, ctx, &mut r),
        "f2fs" => f2fs::read(b, m, &at, ctx, &mut r),
        "apfs" => apfs::read(m, &at, ctx, &mut r),
        "tmpfs" => tmpfs::read(m, &at, ctx, &mut r),
        t if network::is_network(t) => network::read(m, &at, ctx, &mut r),
        _ => r.adapter = false,
    }
    Some(r)
}

/// The device's mean time per IO from `diskstats` and an NVMe's temperature from hwmon, when they can be read.
fn device(b: &saman::Blocking, m: &Mount, roots: &Roots, r: &mut FsReading) {
    let Ok(stats) = eitri::read_string(
        b,
        std::path::Path::new(&roots.proc.join("diskstats")),
        eitri::SMALL_FILE,
    ) else {
        return;
    };
    let name = block_name(b, &m.source);
    let line = stats
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .find(|f| {
            f.len() >= 11
                && (format!("{}:{}", f[0], f[1]) == m.dev || name.as_deref() == Some(f[2]))
        });
    let Some(f) = line else {
        return;
    };
    let n = |i: usize| f[i].parse::<u64>().unwrap_or(0);
    let ops = n(3) + n(7);
    if ops > 0 {
        r.latency_ms = Some((n(6) + n(10)) as f64 / ops as f64);
    }
    if let Some(ctl) = f[2].strip_prefix("nvme").map(|rest| {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        format!("nvme{digits}")
    }) && let Ok(dir) = eitri::fs::read_dir(b, roots.sys.join("class/nvme").join(&ctl))
    {
        let mut hwmons: Vec<PathBuf> = dir
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("hwmon"))
            })
            .collect();
        hwmons.sort();
        r.temp_c = hwmons.iter().find_map(|p| {
            let milli: f64 = eitri::read_string(
                b,
                std::path::Path::new(&p.join("temp1_input")),
                eitri::SMALL_FILE,
            )
            .ok()?
            .trim()
            .parse()
            .ok()?;
            Some(milli / 1000.0)
        });
    }
}

/// The kernel's name of a mount's source device (`/dev/mapper/luks-1` is `dm-0`, `/dev/sda1` is `sda1`).
pub(crate) fn block_name(b: &saman::Blocking, source: &str) -> Option<String> {
    let p = Path::new(source);
    if !source.starts_with("/dev/") {
        return None;
    }
    let real = eitri::fs::canonicalize(b, p).unwrap_or_else(|_| p.to_path_buf());
    real.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// Each of ROOTS' filesystems once (two roots on one mount are one reading), the first root's first.
pub fn read_roots(
    b: &saman::Blocking,
    roots: &[PathBuf],
    mounts: &[Mount],
    ctx: &Ctx,
) -> Vec<FsReading> {
    let mut out: Vec<FsReading> = Vec::new();
    for root in roots {
        if let Some(r) = read(b, root, mounts, ctx)
            && !out.iter().any(|o| o.mount == r.mount)
        {
            out.push(r);
        }
    }
    out
}

/// The mounts in the output of `mount` (a Mac: `/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)`).
pub fn parse_mount_output(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (source, rest) = line.split_once(" on ")?;
            let (point, opts) = rest.rsplit_once(" (")?;
            let opts = opts.strip_suffix(')')?;
            let mut parts = opts.split(',').map(str::trim);
            let fstype = parts.next().filter(|t| !t.is_empty())?;
            Some(Mount {
                point: point.to_string(),
                fstype: fstype.to_string(),
                source: source.to_string(),
                options: parts.collect::<Vec<_>>().join(","),
                dev: String::new(),
            })
        })
        .collect()
}

/// The stdout of the outside tool PROGRAM with ARGS, at most 10 s; none when it is missing or fails.
fn tool(b: &saman::Blocking, program: &str, args: &[&str]) -> Option<String> {
    let limit = std::time::Duration::from_secs(10);
    let out = jord::tool::limited(b, Path::new(program), args, &[], limit).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn read_statvfs(_b: &saman::Blocking, p: &Path) -> io::Result<Statv> {
    let s = rustix::fs::statvfs(p)?;
    Ok(Statv {
        total: s.f_blocks * s.f_frsize,
        avail: s.f_bavail * s.f_frsize,
        free: s.f_bfree * s.f_frsize,
        files: s.f_files,
        ffree: s.f_ffree,
        read_only: s.f_flag.contains(rustix::fs::StatVfsMountFlags::RDONLY),
    })
}

/// The file systems that hold ITEMS (each an id and its path under ROOT), with their used bytes: one `statvfs` for each, and
/// no walk. Two mounts of one device (a bind mount, two subvolumes) are one file system.
pub fn volumes_in(
    root: &Path,
    items: &[(String, PathBuf)],
    mounts: &[Mount],
    statv: &dyn Fn(&Path) -> io::Result<Statv>,
) -> Vec<Volume> {
    let mut out: BTreeMap<String, Volume> = BTreeMap::new();
    for (id, rel) in items {
        let Some(m) = mount_for(mounts, &root.join(rel)) else {
            continue;
        };
        let key = match m.source.starts_with("/dev/") {
            true => m.source.clone(),
            false => format!("{} {}", m.source, m.point),
        };
        let v = out.entry(key.clone()).or_insert_with(|| {
            // a mount point over ROOT may be a view of the system disk (a Mac's `/`): ROOT itself is asked then
            let at = Path::new(&m.point);
            let at = if at.starts_with(root) { at } else { root };
            let used = statv(at).ok().map(|s| s.total.saturating_sub(s.free));
            Volume {
                key,
                used,
                ids: BTreeSet::new(),
            }
        });
        v.ids.insert(id.clone());
    }
    out.into_values().collect()
}

/// [`volumes_in`] on this machine.
pub fn volumes(b: &saman::Blocking, root: &Path, items: &[(String, PathBuf)]) -> Vec<Volume> {
    let mounts = mounts(b, &Roots::machine(), &|program, args| {
        tool(b, program, args)
    });
    let root = eitri::fs::canonicalize(b, root).unwrap_or_else(|_| root.to_path_buf());
    volumes_in(&root, items, &mounts, &|p| read_statvfs(b, p))
}

/// ROOTS' filesystems on this machine (the first root's first), read with this machine's own `/proc`, `/sys`,
/// `statvfs`, quotas and tools. Quotas are `statvfs`'s (an xfs project's); a user quota (`quotactl`) is not read.
pub fn machine_readings(b: &saman::Blocking, roots: &[PathBuf]) -> Vec<FsReading> {
    let tool = |program: &str, args: &[&str]| tool(b, program, args);
    let statv = |p: &Path| read_statvfs(b, p);
    let quota = |_: &Mount| None;
    let rt = Roots::machine();
    let ctx = Ctx {
        roots: &rt,
        statv: &statv,
        quota: &quota,
        tool: &tool,
    };
    let mounts = mounts(b, &rt, &tool);
    // where each folder really is: behind a link, the mount that holds the name is not the one that is written
    let real: Vec<PathBuf> = roots
        .iter()
        .map(|r| eitri::fs::canonicalize(b, r).unwrap_or_else(|_| r.clone()))
        .collect();
    read_roots(b, &real, &mounts, &ctx)
}

#[cfg(test)]
pub(crate) mod fixture {
    //! A fixture machine for the adapters' rows.
    use super::*;
    use std::collections::BTreeMap;

    pub const GIB: u64 = 1 << 30;

    pub fn roots(dir: &Path) -> Roots {
        Roots {
            proc: dir.join("proc"),
            sys: dir.join("sys"),
        }
    }

    /// Writes TEXT at REL under DIR, making the folders.
    pub fn put(b: &saman::Blocking, dir: &Path, rel: &str, text: &str) {
        let p = dir.join(rel);
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::replace_file(b, std::path::Path::new(&p), AsRef::<[u8]>::as_ref(&text)).unwrap();
    }

    /// A machine's answers: `statvfs` by path prefix (the longest wins), quotas by mount point, tools by program.
    pub struct Machine {
        pub statv: Vec<(String, Statv)>,
        pub quota: BTreeMap<String, u64>,
        pub tools: BTreeMap<String, String>,
    }

    impl Machine {
        /// A machine that answers nothing yet.
        pub fn new() -> Machine {
            Machine {
                statv: Vec::new(),
                quota: BTreeMap::new(),
                tools: BTreeMap::new(),
            }
        }

        pub fn ctx<'a>(&'a self, roots: &'a Roots, f: impl FnOnce(&Ctx)) {
            let statv = |p: &Path| -> io::Result<Statv> {
                self.statv
                    .iter()
                    .filter(|(k, _)| p.starts_with(k))
                    .max_by_key(|(k, _)| k.len())
                    .map(|(_, v)| *v)
                    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
            };
            let quota = |m: &Mount| self.quota.get(&m.point).copied();
            let tool = |p: &str, _a: &[&str]| self.tools.get(p).cloned();
            f(&Ctx {
                roots,
                statv: &statv,
                quota: &quota,
                tool: &tool,
            });
        }
    }

    pub fn statv(total_gib: u64, avail_gib: u64) -> Statv {
        Statv {
            total: total_gib * GIB,
            avail: avail_gib * GIB,
            free: avail_gib * GIB,
            files: 2_000_000,
            ffree: 1_500_000,
            read_only: false,
        }
    }

    pub const MOUNTINFO: &str = "\
22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw,errors=remount-ro\n\
40 22 0:35 / /srv rw,relatime shared:2 - btrfs /dev/mapper/luks-1 rw,ssd,subvolid=5\n\
41 22 0:36 / /mnt/nas rw,relatime shared:3 - nfs4 nas:/export rw,vers=4.2\n\
42 22 0:37 / /dev/shm rw,nosuid,nodev shared:4 - tmpfs tmpfs rw,size=16384000k\n\
43 22 0:38 / /weird rw shared:5 - frobfs /dev/sdz rw\n";
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;

    /// [D] `mountinfo` lines become mounts; a path is on the longest mount point that holds it, and a name that only
    /// shares a prefix (`/srvx`) is not under `/srv`.
    #[test]
    fn every_root_is_mapped_to_its_mount_and_type() {
        saman::entry(|b| {
            let mounts = parse_mountinfo(MOUNTINFO);
            assert_eq!(mounts.len(), 5);
            let at = |p: &str| {
                mount_for(&mounts, Path::new(p)).map(|m| (m.point.as_str(), m.fstype.as_str()))
            };
            assert_eq!(at("/srv/runner/slots"), Some(("/srv", "btrfs")));
            assert_eq!(at("/srvx/y"), Some(("/", "ext4")));
            assert_eq!(at("/mnt/nas/cache"), Some(("/mnt/nas", "nfs4")));
            assert_eq!(at("/home/u"), Some(("/", "ext4")));
            assert_eq!(mounts[1].source, "/dev/mapper/luks-1");
            assert_eq!(mounts[1].dev, "0:35");
            assert!(
                mounts[0].options.contains("errors=remount-ro"),
                "{:?}",
                mounts[0]
            );
            // two roots on one mount are one reading, the first root's first
            let d = tempfile::tempdir().unwrap();
            let roots = roots(d.path());
            let mut m = Machine::new();
            m.statv = vec![("/".into(), statv(900, 400))];
            m.ctx(&roots, |ctx| {
                let got = read_roots(
                    b,
                    &[
                        "/srv/runner".into(),
                        "/srv/runner/slots".into(),
                        "/var/lib/x".into(),
                    ],
                    &mounts,
                    ctx,
                );
                let seen: Vec<(&str, &str)> = got
                    .iter()
                    .map(|r| (r.mount.as_str(), r.fstype.as_str()))
                    .collect();
                assert_eq!(seen, [("/srv", "btrfs"), ("/", "ext4")]);
            });
        })
        .unwrap();
    }

    /// [D] a Mac's `mount` output gives its mounts, with the type, the source and the options; the sealed system
    /// volume's `read-only` is not a flip (the read-only reading is `statvfs`'s, of the path).
    #[test]
    fn a_macs_mount_output_gives_its_mounts() {
        saman::entry(|b| {
            let text = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
                    /dev/disk3s5 on /System/Volumes/Data (apfs, local, journaled, nobrowse)\n\
                    map auto_home on /System/Volumes/Data/home (autofs, automounted, nobrowse)\n\
                    junk without the shape\n";
            let mounts = parse_mount_output(text);
            assert_eq!(mounts.len(), 3, "{mounts:?}");
            assert_eq!(
                (
                    mounts[0].point.as_str(),
                    mounts[0].fstype.as_str(),
                    mounts[0].source.as_str()
                ),
                ("/", "apfs", "/dev/disk3s1s1")
            );
            assert!(mounts[0].options.contains("sealed"), "{:?}", mounts[0]);
            let at = |p: &str| mount_for(&mounts, Path::new(p)).map(|m| m.point.as_str());
            assert_eq!(
                at("/System/Volumes/Data/Users/x"),
                Some("/System/Volumes/Data")
            );
            assert_eq!(at("/Users/x"), Some("/"));
            let d = tempfile::tempdir().unwrap();
            let roots = roots(d.path());
            let mut m = Machine::new();
            // by name `/Users` is under `/`, the sealed read-only system volume; the file is on the data volume (a
            // firmlink), which is what `statvfs` of the path reads
            let sealed = Statv {
                read_only: true,
                ..statv(500, 200)
            };
            m.statv = vec![("/".into(), sealed), ("/Users".into(), statv(500, 200))];
            m.ctx(&roots, |ctx| {
                let r = read(b, Path::new("/Users/x"), &mounts, ctx).unwrap();
                assert!(!r.read_only, "a Mac's home is not on a read-only disk");
            });
        })
        .unwrap();
    }

    /// [D] a type no adapter knows keeps the common readings, says so (`adapter` false), and is no error.
    #[test]
    fn an_unknown_type_gets_the_common_readings_only() {
        saman::entry(|b| {
            let mounts = parse_mountinfo(MOUNTINFO);
            let d = tempfile::tempdir().unwrap();
            let roots = roots(d.path());
            let mut m = Machine::new();
            m.statv = vec![("/".into(), statv(100, 40))];
            m.ctx(&roots, |ctx| {
                let r = read(b, Path::new("/weird/x"), &mounts, ctx).expect("a reading");
                assert_eq!((r.fstype.as_str(), r.adapter), ("frobfs", false));
                assert_eq!((r.total, r.free), (100 * GIB, 40 * GIB));
                assert!(r.notes.is_empty());
                let ext = read(b, Path::new("/home"), &mounts, ctx).unwrap();
                assert!(ext.adapter, "ext4 has an adapter");
            });
        })
        .unwrap();
    }

    /// [D] the common readings: bytes, inodes, the root-reserved blocks, the device's mean time per IO from
    /// `diskstats` (by `major:minor`), an NVMe's temperature from hwmon.
    #[test]
    fn the_common_readings_come_from_statvfs_diskstats_and_hwmon() {
        saman::entry(|b| {
        let mounts = parse_mountinfo(
            "40 22 259:3 / /srv rw - btrfs /dev/nvme0n1p3 rw\n\
             22 1 8:1 / / rw - ext4 /dev/sda1 rw\n",
        );
        let d = tempfile::tempdir().unwrap();
        // 259:3 reads 1000 times in 3000 ms and writes 1000 times in 5000 ms: 4 ms an IO
        put(b,
            d.path(),
            "proc/diskstats",
            " 259 3 nvme0n1p3 1000 0 8000 3000 1000 0 8000 5000 0 100 8000\n   8 1 sda1 5 0 40 10 5 0 40 10 0 1 20\n",
        );
        put(b,
            d.path(),
            "sys/class/nvme/nvme0/hwmon1/temp1_input",
            "47000\n",
        );
        let roots = roots(d.path());
        let mut m = Machine::new();
        m.statv = vec![(
            "/srv".into(),
            Statv {
                total: 900 * GIB,
                avail: 300 * GIB,
                free: 320 * GIB,
                files: 0,
                ffree: 0,
                read_only: false,
            },
        )];
        m.ctx(&roots, |ctx| {
            let r = read(b, Path::new("/srv/runner"), &mounts, ctx).unwrap();
            assert_eq!((r.free, r.total), (300 * GIB, 900 * GIB));
            assert_eq!(r.reserved, Some(20 * GIB));
            assert_eq!(r.latency_ms, Some(4.0));
            assert_eq!(r.temp_c, Some(47.0));
            // a filesystem with no inode count (btrfs) reads none
            assert_eq!((r.inodes_free, r.inodes_total), (None, None));
        });
    }).unwrap();
    }

    /// [D] pure: each item is on the file system that holds its folder: a bind mount and a second subvolume of one disk are
    /// that disk, one time; caches on another disk and a tmpfs are their own. One `statvfs` for each.
    #[test]
    fn items_are_counted_on_the_disk_that_holds_them() {
        let mount = |point: &str, fstype: &str, source: &str| Mount {
            point: point.into(),
            fstype: fstype.into(),
            source: source.into(),
            options: String::new(),
            dev: String::new(),
        };
        let mounts = [
            mount("/", "ext4", "/dev/root"),
            mount("/srv/r", "btrfs", "/dev/sda1"),
            mount("/srv/r/jobs", "btrfs", "/dev/sda1"),
            mount("/srv/r/cache", "xfs", "/dev/sdb1"),
            mount("/srv/r/slots", "tmpfs", "tmpfs"),
        ];
        let items = ["parts/a", "jobs/b", "cache/c", "slots/d"].map(|p| (p.to_string(), p.into()));
        let asked = std::cell::Cell::new(0);
        let statv = |p: &Path| {
            asked.set(asked.get() + 1);
            if p.ends_with("slots") {
                return Err(io::Error::other("no answer"));
            }
            Ok(Statv {
                total: 100,
                avail: 50,
                free: if p.ends_with("cache") { 90 } else { 60 },
                ..Default::default()
            })
        };
        let got = volumes_in(Path::new("/srv/r"), &items, &mounts, &statv);
        let got: Vec<_> = got
            .iter()
            .map(|v| (v.used, v.ids.iter().map(String::as_str).collect::<Vec<_>>()))
            .collect();
        assert_eq!(
            got,
            [
                (Some(40), vec!["jobs/b", "parts/a"]),
                (Some(10), vec!["cache/c"]),
                (None, vec!["slots/d"]),
            ]
        );
        assert_eq!(asked.get(), 3);
    }

    /// [D] the quota that applies to the runner's user lowers the effective free space; none leaves it alone.
    #[test]
    fn a_quota_smaller_than_free_space_wins() {
        saman::entry(|b| {
            let mounts = parse_mountinfo(MOUNTINFO);
            let d = tempfile::tempdir().unwrap();
            let roots = roots(d.path());
            let mut m = Machine::new();
            m.statv = vec![("/".into(), statv(900, 400))];
            m.quota.insert("/".into(), 30 * GIB);
            m.ctx(&roots, |ctx| {
                let r = read(b, Path::new("/home"), &mounts, ctx).unwrap();
                assert_eq!(r.quota_free, Some(30 * GIB));
                assert_eq!(r.effective_free(), 30 * GIB);
                assert_eq!(
                    (r.inodes_free, r.inodes_total),
                    (Some(1_500_000), Some(2_000_000))
                );
            });
            m.quota.clear();
            m.ctx(&roots, |ctx| {
                let r = read(b, Path::new("/home"), &mounts, ctx).unwrap();
                assert_eq!(r.quota_free, None);
                assert_eq!(r.effective_free(), 400 * GIB);
            });
        })
        .unwrap();
    }

    /// [D] a read-only flip: `statvfs`'s flag, or `ro` in the mount's options, reads as read-only.
    #[test]
    fn a_remount_ro_flip_reads_as_read_only() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let roots = roots(d.path());
            let rw =
                parse_mountinfo("22 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw,errors=remount-ro\n");
            let ro =
                parse_mountinfo("22 1 8:1 / / ro,relatime - ext4 /dev/sda1 ro,errors=remount-ro\n");
            let mut m = Machine::new();
            m.statv = vec![("/".into(), statv(100, 50))];
            m.ctx(&roots, |ctx| {
                assert!(!read(b, Path::new("/x"), &rw, ctx).unwrap().read_only);
                assert!(read(b, Path::new("/x"), &ro, ctx).unwrap().read_only);
            });
            m.statv = vec![(
                "/".into(),
                Statv {
                    read_only: true,
                    ..statv(100, 50)
                },
            )];
            m.ctx(&roots, |ctx| {
                assert!(read(b, Path::new("/x"), &rw, ctx).unwrap().read_only)
            });
        })
        .unwrap();
    }
}

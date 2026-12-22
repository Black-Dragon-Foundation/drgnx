use super::*;

fn layer(dir: &Path) -> OwnMount {
    OwnMount {
        lowers: vec![dir.join("data")],
        upper: dir.join("upper"),
        work: dir.join("work"),
    }
}

// [D] A layer's unmount writes none of the file system's dirty pages: the runner's own mount is `volatile`, so the
// kernel's `ovl_sync_fs` at the unmount skips the sync of the upper file system. The test mounts with the option that
// `options` builds (relative paths, in a user and mount namespace of its own), writes 256 MB into the layer, and reads
// the kernel's `Dirty:` before and after the unmount: a sync would write at least the layer's own 256 MB.
#[cfg(target_os = "linux")]
#[test]
fn an_own_layer_unmount_writes_no_dirty_pages() {
    let m = OwnMount {
        lowers: vec![PathBuf::from("l")],
        upper: PathBuf::from("u"),
        work: PathBuf::from("w"),
    };
    let opts = options(&m, None).unwrap();
    let script = r#"set -u
pick=""
for d in "${TMPDIR:-}" /tmp "$PWD" $(awk '{print $5}' /proc/self/mountinfo); do
  [ -n "$d" ] && [ -d "$d" ] && [ -w "$d" ] || continue
  t=$(stat -f -c %T "$d" 2>/dev/null) || continue
  case "$t" in btrfs|ext2/ext3|xfs|ext4) ;; *) continue ;; esac
  w=$(mktemp -d "$d/ownmount.XXXXXX" 2>/dev/null) || continue
  pick=$w; break
done
[ -n "$pick" ] || { echo "no disk file system here"; exit 3; }
cd "$pick" && mkdir l u w m
mount -t overlay overlay -o "$1" m || { echo "the mount failed"; cd /; rm -rf "$pick"; exit 4; }
dd if=/dev/urandom of=m/f bs=1M count=256 status=none
d0=$(awk '/^Dirty:/ {print $2}' /proc/meminfo)
umount m
d1=$(awk '/^Dirty:/ {print $2}' /proc/meminfo)
echo "$d0 $d1"
cd /; rm -rf "$pick""#;
    saman::entry(|b| {
        let out = crate::tool::limited_in(
            b,
            Path::new("unshare"),
            &["-Urm", "sh", "-c", script, "sh", opts.as_str()],
            &[],
            None,
            std::time::Duration::from_secs(120),
        )
        .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "{text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let kb: Vec<u64> = text
            .split_whitespace()
            .filter_map(|w| w.parse().ok())
            .collect();
        let [before, after] = kb[..] else {
            panic!("no Dirty reading: {text}")
        };
        assert!(
            before.saturating_sub(after) < 128 * 1024,
            "the unmount wrote {} kB of dirty pages (options {opts})",
            before.saturating_sub(after)
        );
    })
    .unwrap();
}

// [D] pure: the option names each lower, the upper and the work folder, `userxattr` (podman's namespace), `volatile`,
// and the container's mount label as `context=` when there is one.
#[test]
fn the_own_mount_option_is_volatile_and_carries_the_label() {
    let m = layer(Path::new("/r/pool/p/o1/layers/l1"));
    let lbl = "system_u:object_r:container_file_t:s0:c1,c2";
    assert_eq!(
        options(&m, Some(lbl)).unwrap(),
        format!(
            "lowerdir+=/r/pool/p/o1/layers/l1/data,upperdir=/r/pool/p/o1/layers/l1/upper,\
             workdir=/r/pool/p/o1/layers/l1/work,userxattr,volatile,context=\"{lbl}\""
        )
    );
    assert!(options(&m, None).unwrap().ends_with(",volatile"));
}

// [D] A work folder is mounted once in its life: the kernel refuses one that a `volatile` mount used and a crash left,
// so `mount` refuses a work folder that is not empty, before any process runs.
#[test]
fn a_layer_work_folder_is_mounted_once() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let m = layer(d.path());
        for f in [&m.upper, &m.work] {
            eitri::fs::create_dir_all(b, f).unwrap();
        }
        let at = mount(b, &m, None).unwrap();
        assert_eq!(at, d.path().join("work.mnt"));
        assert!(eitri::fs::present(b, at.join(TEST_MARK)), "mounted");
        unmount(b, &at);
        assert!(!eitri::fs::present(b, at.join(TEST_MARK)), "unmounted");
        let again = mount(b, &m, None);
        assert!(
            again.is_err(),
            "a used work folder is never mounted again: {again:?}"
        );
    })
    .unwrap();
}

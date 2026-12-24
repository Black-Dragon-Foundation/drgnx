use super::*;

fn layer(dir: &Path) -> OwnMount {
    OwnMount {
        lowers: vec![dir.join("data")],
        upper: Some(dir.join("upper")),
        work: dir.join("work"),
        file: None,
    }
}

/// The folders of M that a mount needs, made.
fn made_folders(b: &saman::Blocking, m: &OwnMount) {
    for f in m.upper.iter().chain([&m.work]) {
        eitri::fs::create_dir_all(b, f).unwrap();
    }
}

// [D] pure: a read-only view has no upper folder; its empty work folder is the second lower that the kernel wants, and
// nothing in it is `volatile`, for nothing is written.
#[test]
fn a_view_is_an_overlay_with_no_upper_folder() {
    let m = OwnMount {
        lowers: vec!["/r/artifacts/a".into()],
        upper: None,
        work: "/r/jobs/j.1/ro/0".into(),
        file: None,
    };
    assert_eq!(
        options(&m, None).unwrap(),
        "lowerdir+=/r/artifacts/a,lowerdir+=/r/jobs/j.1/ro/0,ro,userxattr"
    );
}

// [D] The kernel, with the option that `options` builds: root of the namespace that made the mounts takes the read-only
// flag off a bind mount and writes the folder (what a `nested-containers` job did, row 9b of 2026-12-22), and no remount
// and no new bind of a view writes the folder under it.
#[cfg(target_os = "linux")]
#[test]
fn no_remount_makes_a_view_writable() {
    let m = OwnMount {
        lowers: vec![PathBuf::from("l")],
        upper: None,
        work: PathBuf::from("w"),
        file: None,
    };
    let opts = options(&m, None).unwrap();
    let script = r#"cd "$1" && mkdir l w m p b n && echo whole > l/f && echo whole > p/f || exit 3
mount -t overlay overlay -o "$2" m || exit 4
mount --bind p b && mount -o remount,bind,ro b || exit 5
echo bad > b/f && exit 6
for at in m b; do
  mount -o remount,rw $at
  mount -o remount,bind,rw $at
  echo bad > $at/f
  mount --bind $at n && mount -o remount,bind,rw n
  echo bad > n/f; touch n/new
  umount n
done 2>/dev/null
echo "view $(cat l/f) $(ls l | wc -l)"
echo "bind $(cat p/f) $(ls p | wc -l)""#;
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let at = d.path().to_str().unwrap();
        let out = crate::tool::limited(
            b,
            Path::new("unshare"),
            &["-Urm", "sh", "-c", script, "sh", at, opts.as_str()],
            &[],
            std::time::Duration::from_secs(60),
        )
        .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            text,
            "view whole 1\nbind bad 2\n",
            "{:?}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    })
    .unwrap();
}

// [D] An overlay's lower is a folder, so the view of one file has a lower folder of its own with a link to the file. The
// create finds the file's name at the mount point (podman looks at each bind source), and a second create of the same
// attempt finds the link made. `sh` stands for podman and does the same look.
#[test]
fn a_view_of_one_file_has_a_folder_of_its_own() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("drgnx-key");
        eitri::fs::write(b, &file, b"key").unwrap();
        let m = [OwnMount {
            lowers: vec![d.path().join("ro/0.file")],
            upper: None,
            work: d.path().join("ro/0"),
            file: Some(file),
        }];
        let shown = point(&m[0].work).join("drgnx-key");
        let create = [
            "-c".to_string(),
            "[ -f \"$1\" ] || { echo \"$1: no such file\" >&2; exit 125; }; echo id1".to_string(),
            "sh".to_string(),
            shown.display().to_string(),
        ];
        for _ in 0..2 {
            let id = made(b, Path::new("sh"), &create, &[], &m);
            assert_eq!(id.as_deref().map_err(|e| e.to_string()), Ok("id1"));
        }
        let names: Vec<_> = eitri::fs::read_dir(b, &m[0].lowers[0])
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["drgnx-key"], "the lower holds the file and no more");
        assert!(eitri::fs::read_dir(b, &m[0].work).unwrap().next().is_none());
    })
    .unwrap();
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
        upper: Some(PathBuf::from("u")),
        work: PathBuf::from("w"),
        file: None,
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
        made_folders(b, &m);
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

// [D] (the desktop's first job after the install of 2026-12-22 ended `infra: setup`: "podman create: statfs
// tree.work.mnt: no such file or directory") podman looks at each bind source when it makes the container, so the mount
// points are there before that call. `sh` stands for podman here and does the same look.
#[test]
fn the_mount_points_are_there_when_the_container_is_made() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let m = [layer(&d.path().join("a")), layer(&d.path().join("b"))];
        for l in &m {
            eitri::fs::create_dir_all(b, &l.work).unwrap();
        }
        let create = [
            "-c".to_string(),
            "for p; do [ -d \"$p\" ] || { echo \"$p: no such folder\" >&2; exit 125; }; done; echo id1"
                .to_string(),
            "sh".to_string(),
            point(&m[0].work).display().to_string(),
            point(&m[1].work).display().to_string(),
        ];
        let id = made(b, Path::new("sh"), &create, &[], &m);
        assert_eq!(id.as_deref().map_err(|e| e.to_string()), Ok("id1"));
    })
    .unwrap();
}

// [D] The commands that run in the attempt's container before the job (the units listing, a build phase) mount the
// job's own layers, and the job mounts them again: each mount has a new work folder, and what the first one wrote stays
// in the upper.
#[test]
fn a_layer_is_mounted_again_with_a_new_work_folder() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let m = layer(d.path());
        made_folders(b, &m);
        let at = mount(b, &m, None).unwrap();
        let built = m.upper.as_ref().unwrap().join("built");
        eitri::replace_file(b, &built, b"1").unwrap();
        unmount(b, &at);
        renew(b, std::slice::from_ref(&m)).unwrap();
        let again = mount(b, &m, None);
        assert!(again.is_ok(), "the job's own mount: {again:?}");
        assert!(eitri::fs::present(b, &built));
    })
    .unwrap();
}

// [D] pure: the kernel takes a mount option's value of at most 255 bytes (its own error names no option): a longer path
// is refused here, with the path.
#[test]
fn a_path_longer_than_a_mount_option_is_refused() {
    let at = |n: usize| {
        let m = layer(Path::new(&format!("/{}", "a".repeat(n))));
        options(&m, None)
    };
    // `/aaa/upper`: the longest of the three
    assert!(at(255 - "//upper".len()).is_ok());
    let e = at(256 - "//upper".len()).unwrap_err().to_string();
    assert!(e.contains("255") && e.contains("upper"), "{e}");
}

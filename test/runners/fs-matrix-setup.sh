#!/usr/bin/env bash
# One-time setup of the file-system matrix for the runner's disk, pool and seed tests (stage `fsmatrix`): an 8 GiB sparse
# loop image each of ext4 (no reflink), xfs (reflink=1) and btrfs, mounted under DIR/mnt/ and owned by the user.
# ext4, xfs and btrfs cannot be mounted by a user namespace (the kernel allows that only for tmpfs, overlay, fuse and a few
# others), so this is the one place that needs root. The runner and its tests never get root.
#
#   test/runners/fs-matrix-setup.sh DIR            set up (idempotent: a second run changes nothing)
#   test/runners/fs-matrix-setup.sh DIR --status   say what is there, change nothing, run no sudo
#   test/runners/fs-matrix-setup.sh DIR --remove   undo all of it: units, mounts, images, folders
#
# DIR is an absolute path to a folder of your own (it is made if missing). Run it on the runner's machine, as your own
# user (never as root; it asks sudo for each privileged command and prints it first). At the end it prints the line for
# `[features]` of the runner's `runner.conf`: `fs-matrix = "DIR/mnt"`.
#
# What it touches, and nothing else:
#   DIR/                                        the images (<fs>.img) and the mount points (mnt/<fs>)
#   /etc/systemd/system/<escaped mount path>.mount   one mount unit per image (each starts with "# drgnx-fs-matrix")
#   /etc/systemd/system/multi-user.target.wants/<the same names>   the links `systemctl enable` makes
set -eu

die() { echo "fs-matrix-setup: $*" >&2; exit 1; }
usage="usage: $0 DIR [--status|--remove]"

BASE="${1:-}"
[ -n "$BASE" ] || die "$usage"
case "$BASE" in /*) ;; *) die "DIR must be an absolute path: $BASE" ;; esac
BASE="${BASE%/}"
MNT="$BASE/mnt"
FSES="ext4 xfs btrfs"
SIZE=8G
MARK="# drgnx-fs-matrix"

[ "$(id -u)" -ne 0 ] || die "run it as your own user, not as root (it uses sudo for each privileged command)"

mode=setup
case "${2:-}" in
  "") ;;
  --status) mode=status ;;
  --remove) mode=remove ;;
  *) die "$usage" ;;
esac
[ "$#" -le 2 ] || die "$usage"
# the folder must be the user's own, so that --remove never takes away what another user owns
if [ -e "$BASE" ] && [ "$(stat -c %u "$BASE")" != "$(id -u)" ]; then
  die "$BASE is not yours: choose a folder that you own"
fi

# every privileged command is printed, then run
s() { echo "+ sudo $*"; sudo "$@"; }

unit_of() { systemd-escape -p --suffix=mount "$MNT/$1"; }
unit_file() { echo "/etc/systemd/system/$(unit_of "$1")"; }

unit_text() { # the unit of file system $1
  local fs="$1" opts="loop,noatime"
  [ "$fs" = ext4 ] && opts="$opts,user_xattr"
  cat <<EOF
$MARK: a test mount of the runner's file-system matrix; test/runners/fs-matrix-setup.sh $BASE --remove takes it away
[Unit]
Description=drgnx file-system matrix: $fs image

[Mount]
What=$BASE/$fs.img
Where=$MNT/$fs
Type=$fs
Options=$opts

[Install]
WantedBy=multi-user.target
EOF
}

is_mounted() { findmnt -rn -M "$MNT/$1" >/dev/null 2>&1; }

conf_line() {
  echo "the runner offers the matrix with this line under [features] of its runner.conf:"
  echo "fs-matrix = \"$MNT\""
}

if [ "$mode" = status ]; then
  for fs in $FSES; do
    printf '%-6s image=%s mount=%s unit=%s lost+found=%s\n' "$fs" \
      "$([ -f "$BASE/$fs.img" ] && echo yes || echo no)" \
      "$(is_mounted "$fs" && echo "$(findmnt -rn -o FSTYPE -M "$MNT/$fs")" || echo no)" \
      "$([ -f "$(unit_file "$fs")" ] && echo yes || echo no)" \
      "$([ -d "$MNT/$fs/lost+found" ] && echo "yes (podman's z relabel fails: run the setup again)" || echo no)"
  done
  conf_line
  exit 0
fi

command -v sudo >/dev/null || die "sudo is not installed"
command -v systemd-escape >/dev/null || die "systemd-escape is missing"

if [ "$mode" = remove ]; then
  s -v
  for fs in $FSES; do
    u="$(unit_of "$fs")"
    f="$(unit_file "$fs")"
    if [ -f "$f" ]; then
      grep -q "^$MARK" "$f" || die "$f is not ours (no '$MARK' line): not touching it"
      s systemctl disable --now "$u" || true
      s rm -f "$f"
    fi
    # a mount that the unit did not make (a leftover): only if it is exactly ours
    if is_mounted "$fs"; then s umount "$MNT/$fs"; fi
  done
  s systemctl daemon-reload
  for fs in $FSES; do
    rm -f "$BASE/$fs.img"
    rmdir "$MNT/$fs" 2>/dev/null || true
  done
  rmdir "$MNT" "$BASE" 2>/dev/null || true
  echo "removed"
  exit 0
fi

# ---- setup
for t in mkfs.ext4 mkfs.xfs mkfs.btrfs truncate blkid findmnt; do
  command -v "$t" >/dev/null || die "$t is missing (Fedora: sudo dnf install e2fsprogs xfsprogs btrfs-progs util-linux)"
done
s -v

mkdir -p "$BASE" "$MNT"
changed=0
for fs in $FSES; do
  img="$BASE/$fs.img"
  mp="$MNT/$fs"
  unit="$(unit_of "$fs")"
  file="$(unit_file "$fs")"
  mkdir -p "$mp"

  # the image: sparse, owned by the user; formatted once, never when it already holds a file system
  if [ ! -f "$img" ]; then
    echo "+ truncate -s $SIZE $img"
    truncate -s "$SIZE" "$img"
    changed=1
  fi
  have="$(blkid -p -o value -s TYPE "$img" 2>/dev/null || true)"
  if [ -z "$have" ]; then
    case "$fs" in
      # ext4 has no reflink; the root folder is made the user's at mkfs
      ext4) echo "+ mkfs.ext4 $img"; mkfs.ext4 -q -F -E "root_owner=$(id -u):$(id -g)" "$img" ;;
      xfs) echo "+ mkfs.xfs $img (reflink=1)"; mkfs.xfs -q -f -m reflink=1 "$img" ;;
      btrfs) echo "+ mkfs.btrfs $img"; mkfs.btrfs -q -f "$img" ;;
    esac
    changed=1
  elif [ "$have" != "$fs" ]; then
    die "$img holds a $have file system, not $fs: remove it with --remove first"
  fi

  # the mount unit: written only when it differs, so a second run changes nothing
  want="$(unit_text "$fs")"
  if [ ! -f "$file" ] || [ "$(cat "$file")" != "$want" ]; then
    if [ -f "$file" ] && ! grep -q "^$MARK" "$file"; then die "$file exists and is not ours: not touching it"; fi
    echo "+ sudo tee $file   (the unit below)"
    printf '%s\n' "$want" | sed 's/^/    | /'
    printf '%s\n' "$want" | sudo tee "$file" >/dev/null
    s systemctl daemon-reload
    changed=1
  fi
  if ! systemctl is-enabled "$unit" >/dev/null 2>&1; then
    s systemctl enable "$unit"
    changed=1
  fi
  if ! is_mounted "$fs"; then
    s systemctl start "$unit"
    changed=1
  fi
  # the mount point's root belongs to the user (ext4 got it at mkfs; xfs and btrfs start as root's)
  if [ "$(stat -c %u "$mp")" != "$(id -u)" ]; then
    s chown "$(id -u):$(id -g)" "$mp"
    changed=1
  fi
  # ext4's mkfs makes `lost+found` (root's, mode 0700); the runner mounts the matrix with podman's `z` relabel, which
  # must open every folder, so the empty `lost+found` goes (fsck makes it again only when it needs it)
  if [ -d "$mp/lost+found" ]; then
    s rmdir "$mp/lost+found"
    changed=1
  fi
  # user xattrs: overlay on top of the file system needs them (`userxattr`); ext4's option is in its unit, xfs and btrfs
  # always have them. A probe says it:
  if command -v setfattr >/dev/null; then
    p="$mp/.drgnx-xattr-probe"
    : >"$p"
    setfattr -n user.drgnx -v 1 "$p" 2>/dev/null || die "$mp does not take user xattrs"
    rm -f "$p"
  fi
done

[ "$changed" = 1 ] && echo "set up" || echo "nothing to change"
conf_line

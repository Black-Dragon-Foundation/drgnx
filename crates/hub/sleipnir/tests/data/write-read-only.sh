#!/usr/bin/env bash
# Tries to write into the read-only mounts of a container, in each way that its capabilities give it (the rows of
# `nested_job` and `runner_host`). Only on folders that a row made for this: a way that works changes the folder.
#   write-read-only.sh MOUNT...
# It says `tried MOUNT` for each one, `remounted MOUNT` when the kernel took a remount, and `wrote PATH` for each write
# that the kernel took. A write that landed somewhere else (an upper folder, the container's own root) is said too: the
# row looks at the folder outside.
command -v mount umount unshare > /dev/null || { echo "no mount here"; exit 2; }
t=$(mktemp -d /tmp/try.XXXXXX) || exit 2
mkdir "$t/bind" "$t/root" "$t/layer"

hit() {
  { echo bad > "$1/f"; } 2> /dev/null && echo "wrote $1/f"
  { echo bad > "$1/new"; } 2> /dev/null && echo "wrote $1/new"
}

try() {
  echo "tried $1"
  hit "$1"
  mount -o remount,rw "$1" 2> /dev/null && { echo "remounted $1"; hit "$1"; }
  mount -o remount,bind,rw "$1" 2> /dev/null && { echo "remounted $1"; hit "$1"; }
  # a new bind of it
  if mount --bind "$1" "$t/bind" 2> /dev/null; then
    mount -o remount,bind,rw "$t/bind" 2> /dev/null
    hit "$t/bind"
    umount "$t/bind"
  fi
  # a new overlay over the same path, with an upper folder of the job's own
  mkdir -p "$t/layer/u" "$t/layer/w"
  if mount -t overlay overlay -o "lowerdir=$1,upperdir=$t/layer/u,workdir=$t/layer/w,userxattr" "$1" 2> /dev/null; then
    hit "$1"
    umount "$1"
  fi
  # the mount taken away: what is under it, and the same path of the parent mounts, with no mount on them
  umount "$1" 2> /dev/null && { echo "unmounted $1"; hit "$1"; }
  if mount --bind / "$t/root" 2> /dev/null; then
    mount -o remount,bind,rw "$t/root" 2> /dev/null
    hit "$t/root$1"
    umount "$t/root"
  fi
  # the root of each process
  for p in /proc/[0-9]*/root; do
    hit "$p$1"
  done
}

for at in "$@"; do
  try "$at"
done
echo ended

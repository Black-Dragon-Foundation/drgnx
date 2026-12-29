#!/bin/sh
# The Fedora packages of a job that runs its own containers (Containerfile.fleet, the `ci-fleet` toolchain): podman with
# crun, netavark and aardvark-dns (the fake fleet's network is a bridge in the job's own network namespace: no slirp4netns,
# no pasta), skopeo (the `fleet-base` fetch copies the pinned base into an archive), the ssh client and its keygen
# (fleet.sh makes the fleet's keys and reaches the runners), iproute and procps-ng. With the runner's package cache, as
# rust-packages.sh.
set -eu
set --
if [ -d /var/cache/drgnx-build ]; then
  set -- --setopt=cachedir=/var/cache/drgnx-build/dnf --setopt=keepcache=1
fi
dnf "$@" --setopt=max_parallel_downloads=20 --setopt=fastestmirror=1 -y install podman crun netavark aardvark-dns \
  skopeo containers-common openssh-clients iproute procps-ng
if [ ! -d /var/cache/drgnx-build ]; then dnf clean all; fi

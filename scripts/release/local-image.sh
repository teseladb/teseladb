#!/usr/bin/env bash
# Builds a local image of the node from this checkout, for the end-to-end suites of the platform (025 T205 and T209
# run the console and the BI tools against a node with SQL before any release has it). It takes the release's path
# without its publishing steps: the binary is built and checked by `scripts/test-linux.sh --needed` (release profile,
# glibc, in the Linux test image on the hot volume `TESELADB_LINUX_VOLUME`, never on the Mac), and the image is
# `docker/release.Dockerfile` over the base of that same test image, so the binary runs on the glibc it was linked
# against. Nothing is pushed: the image stays in the local Docker engine.
#   TESELADB_LINUX_VOLUME=<volume> scripts/release/local-image.sh [tag]
# The tag is teseladb/teseladb:sql-local unless given. TESELADB_RELEASE_VERSION (default 0.3.0-dev.0, the first
# version with SQL as the platform reads it, 025 FR-096) is the version the binary reports. TESELADB_LINUX_TARGET_DIR
# and TESELADB_LINUX_IMAGE reach scripts/test-linux.sh as usual; LOCAL_IMAGE_BASE replaces the base of the image.
# It stops before building when the Mac has less than LOCAL_IMAGE_MIN_FREE_GIB (40) free or Docker's disk is at
# LOCAL_IMAGE_MAX_DOCKER_USE (75) per cent or more, and checks that disk again after the build.
set -euo pipefail
cd "$(dirname "$0")/../.."

TAG=${1:-teseladb/teseladb:sql-local}
[[ $# -le 1 ]] || { echo "usage: scripts/release/local-image.sh [tag]" >&2; exit 2; }
VOLUME=${TESELADB_LINUX_VOLUME:-}
[[ -n $VOLUME ]] || {
  echo "local-image: set TESELADB_LINUX_VOLUME to the hot volume of the Linux builds (the build is not repeated in a cold one)" >&2
  exit 2
}
export TESELADB_RELEASE_VERSION=${TESELADB_RELEASE_VERSION:-0.3.0-dev.0}
VERSION=$TESELADB_RELEASE_VERSION
TEST_LINUX=${LOCAL_IMAGE_TEST_LINUX:-scripts/test-linux.sh}
LINUX_IMAGE=${TESELADB_LINUX_IMAGE:-teseladb-linux-test:1.98.0-sccache0.20.1}
TARGET_DIR=${TESELADB_LINUX_TARGET_DIR:-/target/test-linux}
MIN_FREE_GIB=${LOCAL_IMAGE_MIN_FREE_GIB:-40}
MAX_DOCKER_USE=${LOCAL_IMAGE_MAX_DOCKER_USE:-75}
# The base of the test image the binary is built in (its last FROM): the same glibc at run time.
BASE=${LOCAL_IMAGE_BASE:-$(sed -n 's/^FROM \([^ ]*\)$/\1/p' scripts/docker/linux-test.Dockerfile | tail -n 1)}
[[ -n $BASE ]] || { echo "local-image: no base image in scripts/docker/linux-test.Dockerfile" >&2; exit 1; }

case $(uname -m) in
  arm64 | aarch64) ARCH=arm64 TRIPLE=aarch64-unknown-linux-gnu ;;
  *) ARCH=amd64 TRIPLE=x86_64-unknown-linux-gnu ;;
esac
STAGE=target-image-local/$ARCH

step() { echo "== local-image: $*"; }
fail() { echo "local-image: $*" >&2; exit 1; }

# The free space of the disk of this checkout, in GiB.
host_free_gib() { df -Pk . | awk 'NR == 2 { print int($4 / 1048576) }'; }

# How full the disk under the volume is, in per cent, read from a container of the test image.
docker_use() {
  docker run --rm -v "$VOLUME:/target" "$LINUX_IMAGE" df -P /target | awk 'NR == 2 { sub(/%/, "", $5); print $5 }'
}

check_docker_disk() {
  local use
  use=$(docker_use)
  [[ $use =~ ^[0-9]+$ ]] || fail "could not read the use of Docker's disk"
  [[ $use -lt $MAX_DOCKER_USE ]] ||
    fail "Docker's disk is at $use %, the limit is $MAX_DOCKER_USE %: free it (docker builder prune) and run again"
  step "Docker's disk at $use %"
}

free=$(host_free_gib)
[[ $free -ge $MIN_FREE_GIB ]] || fail "$free GiB free on this disk, $MIN_FREE_GIB are needed"
# test-linux.sh builds the default test image when the engine lacks it; its disk is checked once it exists.
if docker image inspect "$LINUX_IMAGE" >/dev/null 2>&1; then check_docker_disk; fi

step "release build of teseladb $VERSION for $TRIPLE in $VOLUME:$TARGET_DIR"
TESELADB_LINUX_VOLUME=$VOLUME "$TEST_LINUX" --needed
check_docker_disk

step "image $TAG over $BASE"
rm -rf "$STAGE"
mkdir -p "$STAGE/data"
docker run --rm -v "$VOLUME:/target" "$LINUX_IMAGE" cat "$TARGET_DIR/$TRIPLE/release/teseladb" >"$STAGE/teseladb"
[[ -s $STAGE/teseladb ]] || fail "the build left no binary at $TARGET_DIR/$TRIPLE/release/teseladb"
chmod 0755 "$STAGE/teseladb"
cp LICENSE COMMERCIAL.md "$STAGE/"
# The classic builder, as scripts/release/publish.sh builds the release images: it takes the base from the engine.
DOCKER_BUILDKIT=0 docker build --platform "linux/$ARCH" --build-arg "BASE=$BASE" \
  -f docker/release.Dockerfile -t "$TAG" "$STAGE"
rm -rf "$STAGE"

reported=$(docker run --rm "$TAG" --version)
[[ $reported == "teseladb $VERSION" ]] || fail "$TAG reports «${reported}», not «teseladb ${VERSION}»"
step "done: $TAG runs teseladb $VERSION"

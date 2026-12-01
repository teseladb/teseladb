#!/usr/bin/env bash
# The rolling upgrade from the published 0.2.2 to this checkout's binary (025 FR-056): three nodes in Docker under an MQL
# load, replaced one by one, with a snapshot to a node of 0.2.2 midway, one node rolled back while another still runs
# 0.2.2, the MQL indicators checked at every step, the SQL only once every node runs the new binary, and the way down
# of the feature compatibility version with column pieces in the files (tools/teseladb-upgrade says each step).
#   TESELADB_LINUX_VOLUME=<volume> scripts/upgrade-check.sh [--min-ratio 0.5] [--window-secs 10] [--keep]
# The image of 0.2.2 is pinned below by digest (UPGRADE_OLD_IMAGE replaces it, by digest too) and must be in the local
# engine already (this script downloads nothing: docker pull it first). The new image is built with scripts/release/local-image.sh as teseladb/teseladb:upgrade-local, unless
# UPGRADE_NEW_IMAGE names one already built. It runs on the Mac's Docker: the nodes' clients' ports are published on
# 127.0.0.1:27331-27333, and the network teseladb-upgrade (172.30.23.0/24) and the volumes teseladb-upgrade-data-1..3
# are made for the run and taken away after it (kept with --keep).
set -euo pipefail
cd "$(dirname "$0")/.."

fail() { echo "upgrade-check: $*" >&2; exit 1; }

# The published 0.2.2 (teseladb/teseladb:0.2.2), pinned by the digest of its manifest list.
PUBLISHED_0_2_2=teseladb/teseladb@sha256:59e6b38870d24deea73158c118533de28255373a07bc0535711eaef71c568e4e
OLD=${UPGRADE_OLD_IMAGE:-$PUBLISHED_0_2_2}
[[ $OLD == *@sha256:* ]] || fail "UPGRADE_OLD_IMAGE=$OLD: give it by digest, not by tag"
docker image inspect "$OLD" >/dev/null 2>&1 || fail "$OLD is not in the local engine: docker pull $OLD first"

NEW=${UPGRADE_NEW_IMAGE:-}
if [[ -z $NEW ]]; then
  NEW=teseladb/teseladb:upgrade-local
  echo "== upgrade-check: building $NEW from this checkout"
  scripts/release/local-image.sh "$NEW"
fi
docker image inspect "$NEW" >/dev/null 2>&1 || fail "$NEW is not in the local engine"

echo "== upgrade-check: $OLD -> $NEW"
cargo build -q --offline -p teseladb-upgrade
exec target/debug/teseladb-upgrade --old "$OLD" --new "$NEW" "$@"

#!/usr/bin/env bash
# The rolling upgrade from the published 0.2.2 to this checkout's binary (025 FR-056): three nodes in Docker under an MQL
# load, replaced one by one, with a snapshot to a node of 0.2.2 midway, one node rolled back while another still runs
# 0.2.2, the MQL indicators checked at every step, the SQL only once every node runs the new binary, and the way down
# of the feature compatibility version with column pieces in the files (tools/teseladb-upgrade says each step).
# With --scenario embed (026 FR-115, tasks T116 and T321) the upgrade goes from the published 0.2.3, the version before
# this one: the built-in model enters the catalog only once every node runs the new binary, an autoEmbed index and a
# graph model (which needs the binary's operator set) are refused while a node of 0.2.3 runs and served after, and both
# indexes answer through the next upgrade, node by node, with the built-in model and the indexes' definitions kept.
#   TESELADB_LINUX_VOLUME=<volume> scripts/upgrade-check.sh [--scenario sql|embed] [--min-ratio 0.5] [--window-secs 10]
#     [--keep]
# The image of each scenario's old version is pinned below by digest (UPGRADE_OLD_IMAGE replaces it, by digest too) and
# must be in the local engine already (this script downloads nothing: docker pull it first). The new image is built with scripts/release/local-image.sh as teseladb/teseladb:upgrade-local, unless
# UPGRADE_NEW_IMAGE names one already built; a build that is refused or fails ends the check with status 1 and its
# message (scripts/tests/upgrade_check_test.sh). It runs on the Mac's Docker: the nodes' clients' ports are published on
# 127.0.0.1:27331-27333, and the network teseladb-upgrade (172.30.23.0/24) and the volumes teseladb-upgrade-data-1..3
# are made for the run and taken away after it (kept with --keep).
set -euo pipefail
cd "$(dirname "$0")/.."

fail() { echo "upgrade-check: $*" >&2; exit 1; }

# The published 0.2.2 (teseladb/teseladb:0.2.2), pinned by the digest of its manifest list.
PUBLISHED_0_2_2=teseladb/teseladb@sha256:59e6b38870d24deea73158c118533de28255373a07bc0535711eaef71c568e4e
# The published 0.2.3 (teseladb/teseladb:0.2.3), pinned the same way.
PUBLISHED_0_2_3=teseladb/teseladb@sha256:fdc343afd9845b97ac682e089cebbdce413b7ba974d8549bf5901f887b312946
scenario=sql
previous=
for a in "$@"; do
  [[ $previous == --scenario ]] && scenario=$a
  previous=$a
done
case $scenario in
  embed) DEFAULT_OLD=$PUBLISHED_0_2_3 ;;
  *) DEFAULT_OLD=$PUBLISHED_0_2_2 ;;
esac
OLD=${UPGRADE_OLD_IMAGE:-$DEFAULT_OLD}
[[ $OLD == *@sha256:* ]] || fail "UPGRADE_OLD_IMAGE=$OLD: give it by digest, not by tag"
docker image inspect "$OLD" >/dev/null 2>&1 || fail "$OLD is not in the local engine: docker pull $OLD first"

NEW=${UPGRADE_NEW_IMAGE:-}
if [[ -z $NEW ]]; then
  NEW=teseladb/teseladb:upgrade-local
  echo "== upgrade-check: building $NEW from this checkout"
  # A refusal (the disks' room) or a failed build stops the check here with local-image.sh's reason above: an image
  # of the same tag left by an earlier build must not be taken for this checkout's.
  status=0
  scripts/release/local-image.sh "$NEW" || status=$?
  [[ $status -eq 0 ]] || fail "the new image $NEW did not build (scripts/release/local-image.sh exited $status, its reason above)"
fi
docker image inspect "$NEW" >/dev/null 2>&1 || fail "$NEW is not in the local engine"

echo "== upgrade-check: $OLD -> $NEW"
cargo build -q --offline -p teseladb-upgrade || fail "the upgrade tool tools/teseladb-upgrade did not build"
exec target/debug/teseladb-upgrade --old "$OLD" --new "$NEW" "$@"

#!/usr/bin/env bash
# Runs scripts/final-phase.sh on the Linux kernel of the local Docker engine, in the image of
# scripts/test-linux.sh: the measures of the final phase pin their cores with `taskset` and the
# node is Linux only (D-177), so on another host the `perf-*` phases have nowhere to run.
# The build goes to `TESELADB_LINUX_TARGET_DIR` (default `/target/final-phase`) of the volume
# `TESELADB_LINUX_VOLUME`, which has to be named: a cold volume builds everything again. The data
# of the measures stay in that volume too, on the engine's own disk. The reports are written under
# `FINAL_REPORTS`, by default `target/final-phase-linux` of this checkout, which the container
# sees at its own path.
# Every option goes to final-phase.sh as given, and so do the caller's `FINAL_*` variables and the
# `TESELADB_*` ones that are not this script's (`TESELADB_LINUX_*`). `TESELADB_LINUX_CPUS` pins the
# container to a cpuset, `TESELADB_LINUX_IMAGE` names another image and `TESELADB_LINUX_SCCACHE_SIZE`
# (60G, as in scripts/test-linux.sh) sizes the compiler cache in `/target/sccache`. The status is the run's.
#   TESELADB_LINUX_VOLUME=<volume> scripts/final-phase-linux.sh [options of final-phase.sh]
set -euo pipefail
cd "$(dirname "$0")/.."

VOLUME=${TESELADB_LINUX_VOLUME:-}
if [[ -z $VOLUME ]]; then
  echo "final-phase-linux: set TESELADB_LINUX_VOLUME to the volume that holds the Linux build" >&2
  exit 2
fi
IMAGE=${TESELADB_LINUX_IMAGE:-teseladb-linux-test:1.98.0-sccache0.20.1}
TARGET_DIR=${TESELADB_LINUX_TARGET_DIR:-/target/final-phase}
REPORTS=${FINAL_REPORTS:-$PWD/target/final-phase-linux}
REGISTRY=${CARGO_HOME:-$HOME/.cargo}/registry

cpuset=()
[[ -n ${TESELADB_LINUX_CPUS:-} ]] && cpuset=(--cpuset-cpus "$TESELADB_LINUX_CPUS")
# The caller's variables by name: Docker takes their values. FINAL_REPORTS goes with its value,
# because its default is this script's.
passed_env=()
while IFS= read -r name; do
  passed_env+=(-e "$name")
done < <(env | sed -En 's/^((FINAL|TESELADB)_[A-Za-z0-9_]*)=.*/\1/p' |
  grep -v -e '^TESELADB_LINUX_' -e '^FINAL_REPORTS$' || true)

status=0
docker run --rm --privileged --ulimit memlock=-1 ${cpuset[@]+"${cpuset[@]}"} \
  ${passed_env[@]+"${passed_env[@]}"} -e FINAL_REPORTS="$REPORTS" \
  -e CARGO_HOME=/cargo-home -e CARGO_TARGET_DIR="$TARGET_DIR" \
  -e RUSTC_WRAPPER=sccache -e SCCACHE_DIR=/target/sccache -e SCCACHE_BASEDIRS="$PWD" \
  -e SCCACHE_CACHE_SIZE="${TESELADB_LINUX_SCCACHE_SIZE:-60G}" \
  -v "$REGISTRY:/cargo-home/registry" -v "$VOLUME:/target" -v "$PWD:$PWD" -w "$PWD" \
  "$IMAGE" scripts/final-phase.sh "$@" || status=$?
exit "$status"

#!/usr/bin/env bash
# The fuzzing of the graph executor (026 T332, T376; FR-113, SC-021), from the original's targets (test/fuzzing):
# the reader of the format and the graph section with its load check (crates/teseladb-infer/src/fuzz.rs), and, with
# the binary's kernels and the memory of each reading bounded, the generated and damaged graphs prepared and run within
# a job's budget, damaged graph files through the importer and damaged model files loaded with their preparation
# (crates/teseladb-embed/src/fuzz/graph.rs). Each target runs the given duration (24 hours by default) with seeds that
# change every batch, one target after another so that each has the machine to itself (the tests of one target run
# side by side, a thread each). A failure prints the seed that replays it (TESELADB_FUZZ_SEED=<seed>) and fails its
# test with the input's own message. Logs go to target/fuzz-026/<crate>-<target>.log, ending with the inputs each test
# ran. The seeds read the pinned originals: scripts/fetch-pinned.sh scripts/embed-weights.sha256 first.
# FUZZ_PROFILE=dev runs the debug build (a short check of the script); by default, release.
# Usage: scripts/fuzz-infer-24h.sh [duration] [crate/target ...]   duration: seconds, or a number with s, m or h
#        scripts/fuzz-infer-24h.sh --list
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

# crate target, in the order they run: `lib:<filter>` is the module of the crate's library whose tests run.
targets=(
  "teseladb-infer lib:fuzz::targets"
  "teseladb-embed lib:fuzz::graph"
)

if [[ ${1:-} == --list ]]; then
  for t in "${targets[@]}"; do echo "${t/ //}"; done
  exit 0
fi

duration="${1:-86400}"
case $duration in
  *h) secs=${duration%h}; unit=3600 ;;
  *m) secs=${duration%m}; unit=60 ;;
  *s) secs=${duration%s}; unit=1 ;;
  *) secs=$duration; unit=1 ;;
esac
[[ $secs =~ ^[0-9]+$ ]] || { echo "fuzz: the duration must be a number of seconds, minutes or hours, not '$duration'" >&2; exit 2; }
secs=$((secs * unit))
shift $(($# > 0 ? 1 : 0))
chosen=("$@")
for c in ${chosen[@]+"${chosen[@]}"}; do
  known=0
  for t in "${targets[@]}"; do [[ ${t/ //} == "$c" ]] && known=1; done
  [[ $known == 1 ]] || { echo "fuzz: no target $c (see --list)" >&2; exit 2; }
done

out="${CARGO_TARGET_DIR:-$root/target}/fuzz-026"
mkdir -p "$out"
profile=(--release)
if [[ ${FUZZ_PROFILE:-release} == dev ]]; then
  profile=()
fi

wanted() { # crate/target: whether it runs
  [[ ${#chosen[@]} -eq 0 ]] && return 0
  local c
  for c in "${chosen[@]}"; do [[ $c == "$1" ]] && return 0; done
  return 1
}

failed=0
for t in "${targets[@]}"; do
  read -r crate test <<<"$t"
  wanted "$crate/$test" || continue
  log="$out/$crate-${test//:/_}.log"
  echo "fuzz: $crate/$test for ${secs}s, log $log"
  if ! env TESELADB_FUZZ_SECS="$secs" CARGO_INCREMENTAL=0 cargo test -j "${CARGO_BUILD_JOBS:-4}" \
    ${profile[@]+"${profile[@]}"} -p "$crate" --lib -- "${test#lib:}" --nocapture >"$log" 2>&1; then
    echo "fuzz: $crate/$test FOUND A FAILURE (see $log)"
    failed=1
  fi
done
exit "$failed"

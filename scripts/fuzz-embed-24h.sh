#!/usr/bin/env bash
# The fuzzing of the embeddings (026 T141, T204, T332, T376; FR-113): the tokenizers of level 1 in steps and those of
# the pinned models, damaged tokenizer.json files, the four chunkers, the model file's reader with the tokenizer and
# the static model it holds, the reader of safetensors, the reader of a provider's answers and the encoding of the
# derived writes (crates/teseladb-embed/src/fuzz/). Each target runs the
# given duration (24 hours by default) with seeds that change every batch, one target after another so that each has
# the machine to itself (the tests of one target run side by side, a thread each). A failure prints the seed that
# replays it (TESELADB_FUZZ_SEED=<seed>) and fails its test with the input's own message. Logs go to
# target/fuzz-026/<crate>-<target>.log, ending with the inputs each test ran.
# The seeds read the pinned originals: scripts/fetch-pinned.sh scripts/embed-weights.sha256 first.
# FUZZ_PROFILE=dev runs the debug build (a short check of the script); by default, release.
# Usage: scripts/fuzz-embed-24h.sh [duration] [crate/target ...]   duration: seconds, or a number with s, m or h
#        scripts/fuzz-embed-24h.sh --list
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

# crate target, in the order they run: `lib:<filter>` is the module of the crate's library whose tests run.
targets=(
  "teseladb-embed lib:fuzz::tokenizer"
  "teseladb-embed lib:fuzz::chunk"
  "teseladb-embed lib:fuzz::weights"
  "teseladb-embed lib:fuzz::provider"
  "teseladb-embed lib:fuzz::derived"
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
  if [[ $test == lib:* ]]; then
    sel=(--lib -- "${test#lib:}")
  else
    sel=(--test "$test" --)
  fi
  if ! env TESELADB_FUZZ_SECS="$secs" CARGO_INCREMENTAL=0 cargo test -j "${CARGO_BUILD_JOBS:-4}" \
    ${profile[@]+"${profile[@]}"} -p "$crate" "${sel[@]}" --nocapture >"$log" 2>&1; then
    echo "fuzz: $crate/$test FOUND A FAILURE (see $log)"
    failed=1
  fi
done
exit "$failed"

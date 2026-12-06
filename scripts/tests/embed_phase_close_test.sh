#!/usr/bin/env bash
# Tests of scripts/embed-phase-close.sh (026 FR-048, T028) on a throwaway repository whose gates only record their
# calls: each closing task runs the gates plan.md gives its phase and those of every phase (the crates the phase
# touched, Linux, traceability), on the crates changed since the base; every gate runs even after one fails; the
# evidence is kept under the phase and the commit, with one log per gate and a summary; a tree with changes not
# committed runs nothing; --list runs nothing.
#   scripts/tests/embed_phase_close_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

SCRIPT=$PWD/scripts/embed-phase-close.sh
WORK=$(mktemp -d)
trap 'find "$WORK" -depth -delete' EXIT
passed=0
failed=0
T=$'\t'

check() { # <name> <0 when it holds> [<what to show when it does not>]
  if [[ $2 -eq 0 ]]; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: $1"
    [[ -n ${3:-} ]] && echo "  | ${3//$'\n'/$'\n'  | }"
  fi
  return 0
}
holds() { if "$@"; then echo 0; else echo 1; fi; }

# A recorder: one line with its name and arguments; it fails when that line holds the text of FAKE_FAIL.
recorder() { # <path>
  # shellcheck disable=SC2016 # the lines are the recorder's own code: they expand when it runs.
  printf '%s\n' '#!/usr/bin/env bash' 'line="$(basename "$0")${*:+ $*}"' 'echo "$line" >>"$FAKE_RECORD"' \
    'if [[ -n ${FAKE_FAIL-} && $line == *"$FAKE_FAIL"* ]]; then echo "failed: $line"; exit 1; fi' \
    'echo "ran: $line"' >"$1"
  chmod +x "$1"
}

# A repository with main and a branch that changes teseladb-embed and teseladb-server, beside teseladb-specs.
fixture() { # <name>
  local root=$WORK/$1 dir=$WORK/$1/teseladb gate
  mkdir -p "$dir/scripts" "$root/teseladb-specs/scripts" "$root/bin"
  cp "$SCRIPT" scripts/specs-dir.sh "$dir/scripts/"
  for gate in check-deps.sh check-embed-import.sh check-runtime-import.sh check-sql-import.sh miri-embed.sh \
    miri-infer.sh fetch-pinned.sh check-pinned-present.sh test-x86_64.sh test-linux.sh tlc.sh; do
    recorder "$dir/scripts/$gate"
  done
  recorder "$root/teseladb-specs/scripts/check-traceability.sh"
  recorder "$root/teseladb-specs/scripts/check-product-names.sh"
  recorder "$root/bin/cargo"
  for crate in teseladb-embed teseladb-server teseladb-types; do
    mkdir -p "$dir/crates/$crate/src"
    printf '[package]\nname = "%s"\n' "$crate" >"$dir/crates/$crate/Cargo.toml"
    printf 'pub fn f() {}\n' >"$dir/crates/$crate/src/lib.rs"
  done
  mkdir -p "$dir/crates/teseladb-engine/src"
  printf '[package]\nname = "teseladb"\n' >"$dir/crates/teseladb-engine/Cargo.toml"
  printf 'pub fn f() {}\n' >"$dir/crates/teseladb-engine/src/lib.rs"
  printf '.tools/\n' >"$dir/.gitignore"
  git -C "$dir" init -q -b main
  git -C "$dir" add -A
  git -C "$dir" -c user.name=t -c user.email=t@t commit -q -m base
  git -C "$dir" checkout -q -b work
  printf 'pub fn g() {}\n' >>"$dir/crates/teseladb-embed/src/lib.rs"
  printf 'pub fn g() {}\n' >>"$dir/crates/teseladb-server/src/lib.rs"
  git -C "$dir" -c user.name=t -c user.email=t@t commit -q -am change
  echo "$dir"
}

run() { # <dir> <arguments>...: runs the script with the recorders, its record in <dir>/../record
  local dir=$1
  shift
  env -u TESELADB_SPECS PATH="$dir/../bin:$PATH" FAKE_RECORD="$dir/../record" FAKE_FAIL="${FAKE_FAIL-}" \
    "$dir/scripts/embed-phase-close.sh" "$@"
}
recorded() { [[ -f $1/../record ]] && cat "$1/../record"; return 0; }

# The close of phase 1 (T121).
d=$(fixture phase1)
out=$(run "$d" T121 2>&1) && rc=0 || rc=$?
check "T121 passes when every gate does (exit $rc)" "$rc" "$out"
calls=$(recorded "$d")
for want in "check-deps.sh" "check-embed-import.sh" "miri-embed.sh" "cargo fmt --all -- --check" \
  "cargo clippy --offline -p teseladb-embed --all-targets -- -D warnings" "cargo test --offline -q -p teseladb-embed" \
  "test-x86_64.sh teseladb-embed" "test-linux.sh --lints teseladb-server" "test-linux.sh teseladb-server" \
  "cargo run -q --offline --release -p teseladb-sim -- --seeds 500 --workload embed" \
  "check-traceability.sh" "check-product-names.sh --tree $d"; do
  check "T121 runs '$want'" "$(holds grep -qxF -- "$want" <<<"$calls")" "$calls"
done
check "T121 builds no Linux-only crate on the host" "$(holds test "$(grep -c -- '-p teseladb-server' <<<"$calls")" -eq 0)"
check "T121 leaves out the crates the phase did not touch" "$(holds test "$(grep -c 'teseladb-types' <<<"$calls")" -eq 0)"
head=$(git -C "$d" rev-parse HEAD)
evidence=$d/.tools/evidence/026/phase1/$head
check "the evidence is kept under the phase and the commit" "$(holds test -f "$evidence/summary.tsv")" "$out"
check "the summary names the commit" "$(holds grep -qxF "commit${T}$head" "$evidence/summary.tsv")"
check "the summary names the task" "$(holds grep -qxF "task${T}T121" "$evidence/summary.tsv")"
check "the summary names the crates the phase touched" \
  "$(holds grep -qxF "crates${T}teseladb-embed teseladb-server" "$evidence/summary.tsv")"
gates=$(grep -c "^gate${T}" "$evidence/summary.tsv" || true)
logs=$(find "$evidence" -name '*.log' | grep -c . || true)
check "one log for each gate ($logs logs, $gates gates)" "$(holds test "$logs" -eq "$gates" -a "$gates" -eq "$(grep -c . <<<"$calls")")"
check "every gate passed" "$(holds test "$(grep -c "^gate${T}.*${T}pass${T}" "$evidence/summary.tsv")" -eq "$gates")"
check "a gate's log holds what it printed" "$(holds grep -rq '^ran: miri-embed.sh' "$evidence")"
check "the script ends with its verdict" "$(holds grep -q '^embed-phase-close: phase1 at .*: OK$' <<<"$out")" "$out"

# A gate that fails: the others still run, the summary says which one, and the script fails.
d=$(fixture failing)
out=$(FAKE_FAIL=miri-embed run "$d" T121 2>&1) && rc=0 || rc=$?
check "a failed gate fails the close (exit $rc)" "$(holds test "$rc" -eq 1)" "$out"
check "the gates after it still run" "$(holds grep -q '^check-traceability.sh' "$d/../record")"
evidence=$d/.tools/evidence/026/phase1/$(git -C "$d" rev-parse HEAD)
check "the summary marks the failed gate" "$(holds grep -q "^gate${T}[0-9]*-miri-embed${T}fail${T}" "$evidence/summary.tsv")" \
  "$(cat "$evidence/summary.tsv")"
check "the failed gate is named" "$(holds grep -q 'miri-embed.*FAILED' <<<"$out")" "$out"

# The gates of the other phases.
expect_gates() { # <task> <wanted call>...
  local task=$1 d calls want
  shift
  d=$(fixture "gates-$task")
  run "$d" "$task" >/dev/null 2>&1 || true
  calls=$(recorded "$d")
  for want in "$@"; do
    check "$task runs '$want'" "$(holds grep -qxF -- "$want" <<<"$calls")" "$calls"
  done
}
expect_gates T053 "fetch-pinned.sh scripts/runtime-origin.sha256" "fetch-pinned.sh scripts/embed-weights.sha256" \
  "fetch-pinned.sh scripts/embed-exported.sha256" "check-pinned-present.sh scripts/embed-exported.sha256" \
  "check-embed-import.sh" "check-runtime-import.sh" "check-traceability.sh"

# The exported graphs at the close of phase 0: fetch-pinned.sh skips a local list whose files were not made, so the
# close checks the files themselves and fails, with the way to produce them, until they are there with their SHA-256.
d=$(fixture exported)
cp scripts/check-pinned-present.sh "$d/scripts/"
graph=$WORK/graph.onnx
printf 'graph bytes\n' >"$graph"
graph_sha=$(shasum -a 256 "$graph" | cut -d' ' -f1)
printf '%s\n' '# local exported by a tool of the compat checkout' '# source compat:exported' \
  '# dest .tools/embed-exported' "$graph_sha  m/onnx/model.onnx" >"$d/scripts/embed-exported.sha256"
git -C "$d" add -A
git -C "$d" -c user.name=t -c user.email=t@t commit -q -m list
out=$(run "$d" T053 2>&1) && rc=0 || rc=$?
check "T053 fails while the exported graphs are not there (exit $rc)" "$(holds test "$rc" -eq 1)" "$out"
check "the failed gate names the missing graph" \
  "$(holds grep -q 'embed-exported-present FAILED' <<<"$out")" "$out"
check "the failure says how the graphs are produced" \
  "$(holds grep -q 'produced on this machine (exported by a tool of the compat checkout)' <<<"$out")" "$out"
mkdir -p "$d/.tools/embed-exported/m/onnx"
printf 'other bytes\n' >"$d/.tools/embed-exported/m/onnx/model.onnx"
out=$(run "$d" T053 2>&1) && rc=0 || rc=$?
check "T053 fails on a graph with other bytes (exit $rc)" "$(holds test "$rc" -eq 1)" "$out"
check "the failure names the SHA-256 of the list" "$(holds grep -q "does not have the SHA-256.*$graph_sha" <<<"$out")" \
  "$out"
cp "$graph" "$d/.tools/embed-exported/m/onnx/model.onnx"
out=$(run "$d" T053 2>&1) && rc=0 || rc=$?
check "T053 passes once the graphs match their list (exit $rc)" "$rc" "$out"
expect_gates T143 "cargo run -q --offline --release -p teseladb-sim -- --seeds 500 --workload embed"
expect_gates T166 "check-sql-import.sh" "cargo run -q --offline --release -p teseladb-sim -- --seeds 500 --workload sql"
expect_gates T206 "tlc.sh spec/tla/EmbedDerived.tla" \
  "cargo run -q --offline --release -p teseladb-sim -- --seeds 1000 --workload embed"
expect_gates T339 "miri-embed.sh" "miri-infer.sh" "check-runtime-import.sh" "test-x86_64.sh teseladb-embed" \
  "test-linux.sh teseladb-server"
expect_gates phase6 "check-deps.sh" "check-traceability.sh"

# The base the touched crates are counted from, and a phase that touched no crate.
d=$(fixture since-head)
out=$(run "$d" T353 --since HEAD 2>&1) && rc=0 || rc=$?
check "a phase that touched no crate passes (exit $rc)" "$rc" "$out"
check "it builds and tests no crate" "$(holds test "$(grep -cE '^cargo (clippy|test)|^test-' "$d/../record")" -eq 0)" \
  "$(recorded "$d")"
d=$(fixture engine)
printf 'pub fn h() {}\n' >>"$d/crates/teseladb-engine/src/lib.rs"
git -C "$d" -c user.name=t -c user.email=t@t commit -q -am engine
run "$d" T353 --since HEAD~1 >/dev/null 2>&1 || true
check "a crate is named by its package" "$(holds grep -qxF 'test-linux.sh teseladb' "$d/../record")" "$(recorded "$d")"

# What runs nothing.
d=$(fixture dirty)
printf 'pub fn dirty() {}\n' >>"$d/crates/teseladb-embed/src/lib.rs"
out=$(run "$d" T121 2>&1) && rc=0 || rc=$?
check "changes not committed run nothing (exit $rc)" "$(holds test "$rc" -eq 2 -a ! -f "$d/../record")" "$out"
d=$(fixture list)
out=$(run "$d" T339 --list 2>&1) && rc=0 || rc=$?
check "--list prints the gates (exit $rc)" "$(holds grep -q 'miri-infer' <<<"$out")" "$out"
check "--list runs nothing" "$(holds test ! -f "$d/../record")"
d=$(fixture unknown)
out=$(run "$d" T999 2>&1) && rc=0 || rc=$?
check "a task that closes no phase is a usage error (exit $rc)" "$(holds test "$rc" -eq 2)" "$out"
d=$(fixture specs-elsewhere)
mkdir -p "$WORK/other-specs/scripts"
recorder "$WORK/other-specs/scripts/check-traceability.sh"
recorder "$WORK/other-specs/scripts/check-product-names.sh"
TESELADB_SPECS=$WORK/other-specs PATH="$d/../bin:$PATH" FAKE_RECORD="$WORK/other-record" \
  "$d/scripts/embed-phase-close.sh" phase6 >/dev/null 2>&1 || true
check "the specifications repository that TESELADB_SPECS names" \
  "$(holds grep -qx 'check-traceability.sh' "$WORK/other-record")"

echo "embed_phase_close_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

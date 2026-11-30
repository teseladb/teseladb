#!/usr/bin/env bash
# Tests of scripts/miri-columns.sh (025 FR-010, T212) with a cargo that only records its calls: every stretch
# runs once after the build and is reported OK; the x86_64 stretches name the Linux target the gate's container
# has; the BMI2 stretch builds the bit utilities with `+bmi2` in a directory of its own, given in its environment
# and not as arguments, and no other stretch gets those variables; a stretch that fails is reported FAILED and
# fails the script; a build that fails runs no stretch.
#   scripts/tests/miri_columns_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

SCRIPT=$PWD/scripts/miri-columns.sh
WORK=$(mktemp -d)
trap 'find "$WORK" -depth -delete' EXIT
passed=0
failed=0

check() {
  if [[ $2 -eq 0 ]]; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: $1"
    [[ -n ${3:-} ]] && echo "$3"
  fi
  return 0
}

# The cargo of the test: one line for each call, with the two variables a stretch may set and its arguments.
# It fails when its arguments hold the text of FAKE_FAIL.
FAKE=$WORK/cargo
# shellcheck disable=SC2016 # the lines are the fake's own code: they expand when it runs.
printf '%s\n' '#!/usr/bin/env bash' \
  'echo "rustflags=${RUSTFLAGS-} target_dir=${CARGO_TARGET_DIR-} args=$*" >>"$FAKE_RECORD"' \
  'if [[ -n ${FAKE_FAIL-} && " $* " == *"$FAKE_FAIL"* ]]; then exit 1; fi' \
  'exit 0' >"$FAKE"
chmod +x "$FAKE"

stretches=$(grep -cE '^  "[a-z0-9-]+\|' "$SCRIPT")

run() { # <record> [<text that fails>]
  env -u RUSTFLAGS -u CARGO_TARGET_DIR TESELADB_MIRI_CARGO="$FAKE" FAKE_RECORD="$1" FAKE_FAIL="${2-}" \
    "$SCRIPT" "$WORK/logs-$(basename "$1")"
}

# Every stretch passes.
out=$(run "$WORK/all" 2>&1) && rc=0 || rc=$?
check "the script passes when every stretch does (exit $rc)" "$rc" "$out"
calls=$(grep -c . "$WORK/all")
check "one build and one call for each of the $stretches stretches (made $calls)" \
  "$([[ $calls -eq $((stretches + 1)) ]] && echo 0 || echo 1)"
oks=$(grep -c '^miri-columns: .* OK$' <<<"$out" || true)
check "each stretch is reported OK ($oks of $stretches)" "$([[ $oks -eq $stretches ]] && echo 0 || echo 1)"
check "the build comes first" "$(head -1 "$WORK/all" | grep -q -- '--no-run' && echo 0 || echo 1)"

# The BMI2 stretch.
bmi2=$(grep -- 'buffer::util::bit_util::' "$WORK/all" | grep -- '--target' || true)
check "one call builds the bit utilities for another target" \
  "$([[ $(grep -c . <<<"$bmi2") -eq 1 ]] && echo 0 || echo 1)" "$bmi2"
check "it has BMI2 and its own build directory in its environment" \
  "$([[ $bmi2 == "rustflags=-Ctarget-feature=+bmi2 target_dir=target/miri-bmi2 args="* ]] && echo 0 || echo 1)" \
  "$bmi2"
check "it builds for x86_64 Linux" \
  "$([[ $bmi2 == *"--target x86_64-unknown-linux-gnu --lib -- buffer::util::bit_util::"* ]] && echo 0 || echo 1)" \
  "$bmi2"
check "no variable is passed to cargo as an argument" \
  "$(grep -qE 'args=.*(RUSTFLAGS|CARGO_TARGET_DIR)' "$WORK/all" && echo 1 || echo 0)"
check "no other call gets the stretch's variables" \
  "$([[ $(grep -c 'rustflags=-C' "$WORK/all") -eq 1 && $(grep -c 'target_dir=target' "$WORK/all") -eq 1 ]] &&
    echo 0 || echo 1)"
check "the BMI2 stretch is reported by its name" \
  "$(grep -q '^miri-columns: bmi2 OK$' <<<"$out" && echo 0 || echo 1)"

# The x86_64 search.
x86=$(grep -- 'compute::string::search::' "$WORK/all" | grep -- '--target' || true)
check "the x86_64 search runs for the Linux target" \
  "$([[ $x86 == "rustflags= target_dir= args="*"--target x86_64-unknown-linux-gnu --lib -- compute::string::search::"* ]] &&
    echo 0 || echo 1)" "$x86"
check "no stretch names a target of macOS" "$(grep -q 'apple-darwin' "$WORK/all" && echo 1 || echo 0)"

# A stretch that fails.
out=$(run "$WORK/one-fails" 'row::' 2>&1) && rc=0 || rc=$?
check "a stretch that fails fails the script (exit $rc)" "$([[ $rc -ne 0 ]] && echo 0 || echo 1)"
check "the failed stretch is named" "$(grep -q '^miri-columns: row FAILED$' <<<"$out" && echo 0 || echo 1)" "$out"
check "the other stretches still run and pass" \
  "$(grep -q '^miri-columns: bmi2 OK$' <<<"$out" && echo 0 || echo 1)" "$out"

# A build that fails.
out=$(run "$WORK/no-build" '--no-run' 2>&1) && rc=0 || rc=$?
check "a build that fails runs no stretch (exit $rc)" \
  "$([[ $rc -ne 0 && $(grep -c . "$WORK/no-build") -eq 1 ]] && echo 0 || echo 1)" "$out"

echo "miri_columns_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

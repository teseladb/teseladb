#!/usr/bin/env bash
# Tests of scripts/miri-embed.sh (026 T027) and scripts/miri-infer.sh (026 T051) with a cargo that only records its
# calls: each script builds once for every target and set of crates before its stretches and runs every stretch once,
# never more than MIRI_PROCESSES (two by default) at a time; every crate of the script runs on the host and no call
# names another crate; the crates with SIMD kernels also run in both x86_64 stretches, which name the Linux target the
# gate's container has; every call has Miri's flags (isolation off, floats deterministic); the host stretch runs the
# unit tests and those outside the crates with the host's kernels, through `--tests` and not a pattern of test names,
# which fails on a crate without tests/ (the operators' conformance cases, in tests/ of teseladb-infer-ops, are the one
# pattern, in two stretches of their own split by operator, beside two of the operators' unit tests, split by module);
# teseladb-infer, whose preparation of a model depends on the CPU, runs with its tests outside the crate on the host
# and on x86_64 with and without AVX2, in stretches of its own; the AVX2 stretches have their flags and their own build
# directory in their environment and not as arguments; miri-embed.sh leaves out of its three stretches of tests, by
# name, the ten that compare whole pinned models, and nothing else; a stretch that fails is reported FAILED and fails
# the script; a build that fails runs no stretch.
#   scripts/tests/miri_embed_infer_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

WORK=$(mktemp -d)
trap 'find "$WORK" -depth -delete' EXIT
passed=0
failed=0

check() { # <name> <0 when it holds> [<what to show when it does not>]
  if [[ $2 -eq 0 ]]; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: $1"
    [[ -n ${3:-} ]] && echo "$3"
  fi
  return 0
}
holds() { if "$@"; then echo 0; else echo 1; fi; }

# The cargo of the test: one line for each call, with the two variables a stretch may set and its arguments, and the
# call's MIRIFLAGS in FAKE_RECORD.flags. It fails
# when its arguments hold the text of FAKE_FAIL. A stretch (a call that is not a build) leaves a file in
# FAKE_RUNNING while it lasts and records in FAKE_RECORD.running how many such files it saw.
FAKE=$WORK/cargo
# shellcheck disable=SC2016 # the lines are the fake's own code: they expand when it runs.
printf '%s\n' '#!/usr/bin/env bash' \
  'echo "rustflags=${RUSTFLAGS-} target_dir=${CARGO_TARGET_DIR-} args=$*" >>"$FAKE_RECORD"' \
  'echo "${MIRIFLAGS-}" >>"$FAKE_RECORD.flags"' \
  'if [[ " $* " != *" --no-run "* ]]; then' \
  '  mkdir -p "$FAKE_RUNNING"; touch "$FAKE_RUNNING/$$"; sleep 0.3' \
  '  running=("$FAKE_RUNNING"/*); echo "${#running[@]}" >>"$FAKE_RECORD.running"' \
  '  sleep 0.3; rm -f "$FAKE_RUNNING/$$"' \
  'fi' \
  'if [[ -n ${FAKE_FAIL-} && " $* " == *"$FAKE_FAIL"* ]]; then exit 1; fi' \
  'exit 0' >"$FAKE"
chmod +x "$FAKE"

run() { # <script> <record> [<text that fails>]
  env -u RUSTFLAGS -u CARGO_TARGET_DIR MIRI_PROCESSES="${MIRI_PROCESSES-}" TESELADB_MIRI_CARGO="$FAKE" FAKE_RECORD="$2" \
    FAKE_RUNNING="$2.dir" FAKE_FAIL="${3-}" "$PWD/scripts/$1" "$WORK/logs-$(basename "$2")"
}

# <script>|<label>|<crates>|<crates of the x86_64 stretches>|<stretches>
for case in "miri-embed.sh|miri-embed|teseladb-embed|teseladb-embed|4" \
  "miri-infer.sh|miri-infer|teseladb-infer teseladb-infer-ops teseladb-infer-math|teseladb-infer-math|11"; do
  IFS='|' read -r script label crates x86_crates expected <<<"$case"
  record=$WORK/$label
  stretches=$(grep -cE '^  "[a-z0-9-]+\|' "scripts/$script")
  check "$script declares its stretches ($stretches)" "$(holds test "$stretches" -eq "$expected")"

  out=$(run "$script" "$record-all" 2>&1) && rc=0 || rc=$?
  check "$script passes when every stretch does (exit $rc)" "$rc" "$out"
  builds=$(grep -c -- '--no-run' "$record-all" || true)
  calls=$(grep -c . "$record-all")
  check "$script: one call for each of its $stretches stretches after its builds (made $calls, $builds builds)" \
    "$(holds test "$calls" -eq $((stretches + builds)))"
  flagged=$(grep -c -- '^-Zmiri-disable-isolation -Zmiri-deterministic-floats$' "$record-all.flags" || true)
  check "$script: every call has Miri's flags, isolation off and floats deterministic ($flagged of $calls)" \
    "$(holds test "$flagged" -eq "$calls")" "$(sort -u "$record-all.flags")"
  check "$script: the builds come first" \
    "$(holds test "$(head -"$builds" "$record-all" | grep -c -- '--no-run')" -eq "$builds")"
  oks=$(grep -c "^$label: .* OK$" <<<"$out" || true)
  check "$script: each stretch is reported OK ($oks of $stretches)" "$(holds test "$oks" -eq "$stretches")"
  most=$(sort -n "$record-all.running" | tail -1)
  check "$script: two stretches at a time and never more (at most $most at once)" "$(holds test "$most" -eq 2)"
  out=$(MIRI_PROCESSES=3 run "$script" "$record-three" 2>&1) && rc=0 || rc=$?
  most=$(sort -n "$record-three.running" | tail -1)
  check "$script: MIRI_PROCESSES=3 runs three at a time and never more (exit $rc, at most $most at once)" \
    "$(holds test "$rc" -eq 0 -a "$most" -eq 3)" "$out"

  # Every call names crates of the script and no other; each crate runs on the host, those with SIMD kernels on x86_64.
  stretch_calls=$(grep -v -- '--no-run' "$record-all")
  host=$(grep -v -- '--target' <<<"$stretch_calls")
  x86=$(grep -- '--target x86_64-unknown-linux-gnu --lib' <<<"$stretch_calls" || true)
  for crate in $crates; do
    check "$script: $crate runs on the host" "$(holds grep -q -- "-p $crate\( \|$\)" <<<"$host")"
  done
  for crate in $x86_crates; do
    check "$script: both x86_64 stretches run $crate" \
      "$(holds test "$(grep -c -- "-p $crate\( \|$\)" <<<"$x86")" -eq 2)" "$x86"
  done
  others=$(grep -oE -- '-p [a-z0-9-]+' "$record-all" | sort -u | grep -cvE -- "-p ($(tr ' ' '|' <<<"$crates"))$" || true)
  check "$script: no call names another crate" "$(holds test "$others" -eq 0)"
  check "$script: no call names no crate" \
    "$(holds test "$(grep -c -- ' -p ' "$record-all")" -eq "$calls")"

  # The host, the x86_64 Linux target and AVX2.
  check "$script: the unit tests and those outside the crates run on the host" \
    "$(holds grep -qE '^rustflags= target_dir= args=.* --tests( -- .*)?$' <<<"$stretch_calls")"
  if [[ $script == miri-embed.sh ]]; then
    # The tests over whole pinned models stay out of every stretch, by name, and only they.
    whole=(pinned:: reads_the_configuration_and_the_tokenizer_of_a_published_static_model
      reads_the_tokenizer_of_a_published_cross_encoder
      a_sparse_model_takes_the_vocabulary_limit_and_a_dense_one_the_dimension_limit)
    for tokenizer in wordpiece_uncased_a wordpiece_uncased_b wordpiece_uncased_c wordpiece_multilingual \
      unigram_multilingual bpe_multilingual; do
      whole+=("graph_${tokenizer}_gives_the_reference_ids")
    done
    for name in "${whole[@]}"; do
      skipping=$(grep -c -- "--skip $name\( \|$\)" <<<"$stretch_calls" || true)
      check "$script: the host and both x86_64 stretches leave out $name" "$(holds test "$skipping" -eq 3)" \
        "$stretch_calls"
    done
    skips=$(grep -o -- '--skip [^ ]*' <<<"$stretch_calls" | sort -u | grep -c . || true)
    check "$script: no other test is left out ($skips names)" "$(holds test "$skips" -eq "${#whole[@]}")"
    check "$script: the examples leave out nothing" "$(holds grep -q -- 'args=.* --doc$' <<<"$stretch_calls")"
  fi
  patterns=$(grep -- '--test ' "$record-all" | grep -cv -- '-p teseladb-infer-ops --test conformance\( --\|$\)' || true)
  check "$script: no stretch names a test pattern but the operators' conformance cases" \
    "$(holds test "$patterns" -eq 0)"
  check "$script: the unit tests run for x86_64 Linux, with and without AVX2" \
    "$(holds test "$(grep -c . <<<"$x86")" -eq 2)" "$x86"
  avx2=$(grep -- 'rustflags=-C' "$record-all" | grep -v -- '--no-run' || true)
  avx2_env=$(grep -c '^rustflags=-Ctarget-feature=+avx2,+fma target_dir=target/miri-avx2 args=' <<<"$avx2" || true)
  check "$script: the AVX2 stretches have their flags and their build directory in their environment" \
    "$(holds test -n "$avx2" -a "$avx2_env" -eq "$(grep -c . <<<"$avx2")")" "$avx2"
  check "$script: no variable is passed to cargo as an argument" \
    "$(holds test "$(grep -cE 'args=.*(RUSTFLAGS|CARGO_TARGET_DIR)' "$record-all")" -eq 0)"
  check "$script: no stretch names a target of macOS" "$(holds test "$(grep -c 'apple-darwin' "$record-all")" -eq 0)"
  check "$script: the examples of the documentation run" "$(holds grep -q -- '--doc$' "$record-all")"
  if [[ $script == miri-infer.sh ]]; then
    check "$script: the unit tests of the tensor operators run on the host in a stretch of their own" \
      "$(holds grep -qE '^rustflags= target_dir= args=.* -p teseladb-infer-ops --lib -- tensor::$' <<<"$host")"
    check "$script: the operators' other unit tests run on the host in another" \
      "$(holds grep -qE '^rustflags= target_dir= args=.* -p teseladb-infer-ops --lib -- --skip tensor::$' <<<"$host")"
    check "$script: the conformance cases of the operators from A to L run on the host in a stretch of their own" \
      "$(holds grep -qE '^rustflags= target_dir= args=.* -p teseladb-infer-ops --test conformance -- a_to_l::$' \
        <<<"$host")"
    check "$script: the other conformance tests run on the host in another" \
      "$(holds grep -qE \
        '^rustflags= target_dir= args=.* -p teseladb-infer-ops --test conformance -- --skip a_to_l::$' <<<"$host")"
    check "$script: teseladb-infer runs on the host in a stretch of its own" \
      "$(holds grep -qE '^rustflags= target_dir= args=.* -p teseladb-infer --tests$' <<<"$host")"
    check "$script: the math kernels run on the host in another" \
      "$(holds grep -qE '^rustflags= target_dir= args=.* -p teseladb-infer-math --tests$' <<<"$host")"
    check "$script: no x86_64 stretch of the math kernels runs teseladb-infer, which has stretches of its own" \
      "$(holds test "$(grep -c -- '-p teseladb-infer\( \|$\)' <<<"$x86")" -eq 0)" "$x86"
    infer_x86='args=.* -p teseladb-infer --target x86_64-unknown-linux-gnu --tests$'
    check "$script: teseladb-infer runs on x86_64 Linux without AVX2 in a stretch of its own" \
      "$(holds grep -qE "^rustflags= target_dir= $infer_x86" <<<"$stretch_calls")"
    check "$script: teseladb-infer runs on x86_64 Linux with AVX2 in a stretch of its own" \
      "$(holds grep -qE "^rustflags=-Ctarget-feature=\+avx2,\+fma target_dir=target/miri-avx2 $infer_x86" \
        <<<"$stretch_calls")"
  fi

  # A stretch that fails.
  out=$(run "$script" "$record-one" '--doc' 2>&1) && rc=0 || rc=$?
  check "$script: a stretch that fails fails the script (exit $rc)" "$(holds test "$rc" -ne 0)"
  check "$script: the failed stretch is named" "$(holds grep -q "^$label: examples FAILED$" <<<"$out")" "$out"
  check "$script: the other stretches still run and pass" "$(holds grep -q "^$label: avx2 OK$" <<<"$out")" "$out"

  # A build that fails.
  out=$(run "$script" "$record-build" '--no-run' 2>&1) && rc=0 || rc=$?
  check "$script: a build that fails runs no stretch (exit $rc)" \
    "$(holds test "$rc" -ne 0 -a "$(grep -c . "$record-build")" -eq 1)" "$out"
done

echo "miri_embed_infer_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

#!/usr/bin/env bash
# Tests of scripts/infer-conformance.sh (026 T328) on a small fixture, with a cargo that only records its calls and
# prints the lines of the two listing tests: the script lists the kernels and the registry once, before any forced
# run; it runs the cases once per kernel of the CPU among those of its architecture, each with one variable set to
# that kernel and the other unset; a kernel of the architecture the CPU lacks is named and not run, and no kernel of the
# other architecture runs; --kernels and --tests narrow the runs; a run that fails is named and fails the script while
# the others still run; each in-scope row without a kernel covering its first version, with cases and not in the
# ledger, or without cases and without a unit test is reported and fails the script, and rows out of scope are not
# checked; the script's lists of kernels are the math crate's names.
#   scripts/tests/infer_conformance_test.sh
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

# The cargo of the test: one line per call with the two variables and the arguments. The listing call prints the
# kernels in FAKE_FLOATS and FAKE_QUANTS and the registry in FAKE_REGISTRY; a forced run fails when the kernel it
# forces is FAKE_FAIL.
FAKE=$WORK/cargo
# shellcheck disable=SC2016 # the lines are the fake's own code: they expand when it runs.
printf '%s\n' '#!/usr/bin/env bash' \
  'echo "float=${TESELADB_INFER_FLOAT_KERNEL-} quant=${TESELADB_INFER_QUANT_KERNEL-} args=$*" >>"$FAKE_RECORD"' \
  'if [[ " $* " == *" the_math_kernels_of_this_cpu "* ]]; then' \
  '  for k in $FAKE_FLOATS; do echo "float-kernel $k"; done' \
  '  for k in $FAKE_QUANTS; do echo "quant-kernel $k"; done' \
  '  cat "$FAKE_REGISTRY"; exit 0' \
  'fi' \
  'forced=${TESELADB_INFER_FLOAT_KERNEL-}${TESELADB_INFER_QUANT_KERNEL-}' \
  'if [[ -n ${FAKE_FAIL-} && $forced == "$FAKE_FAIL" ]]; then echo "test m_to_z::gemm ... FAILED"; exit 101; fi' \
  'exit 0' >"$FAKE"
chmod +x "$FAKE"

# The crate of the fixture: a ledger with Abs and Gemm, and unit tests that name Relu and the contrib operator Fused.
OPS=$WORK/ops
mkdir -p "$OPS/tests" "$OPS/src/activation" "$OPS/src/contrib/tests"
printf '%s\n' '# operators whose cases pass' 'Abs' '' 'Gemm' >"$OPS/tests/conformance-kernels.txt"
printf '%s\n' 'fn relu() { run("Relu"); }' >"$OPS/src/activation/tests.rs"
printf '%s\n' 'fn fused() { run("Fused"); }' >"$OPS/src/contrib/tests/fused.rs"
printf '%s\n' 'Constant' >>"$OPS/tests/conformance-kernels.txt"
# The executor's crate, with a test of the control flow that names Loop, and a schema test that names Neg, which does
# not count.
INFER=$WORK/infer
mkdir -p "$INFER/src/exec/controlflow" "$INFER/src/schema"
printf '%s\n' 'fn a_loop() { run("Loop"); }' >"$INFER/src/exec/controlflow/tests.rs"
printf '%s\n' 'fn schema() { run("Neg"); }' >"$INFER/src/schema/tests.rs"
printf '%s\n' 'fn not_a_test() { run("Softsign"); }' >"$OPS/src/activation/mod.rs"

# The registry: Abs from 13, Gemm from 11 to 12, Relu from 14, a contrib operator; tabs between the fields.
REGISTRY=$WORK/registry
printf 'kernel\t\tAbs\t13\t9223372036854775807\nkernel\t\tGemm\t11\t12\nkernel\t\tRelu\t14\t9223372036854775807\n' \
  >"$REGISTRY"
printf 'kernel\tcontrib.domain\tFused\t1\t9223372036854775807\nkernel\t\tLoop\t1\t9223372036854775807\n' \
  >>"$REGISTRY"

# The table: the header of import/runtime-ops.tsv and rows that pass, then rows each with one problem. Gemm 12 has no
# cases of its own and passes by those of Gemm 11; Constant has no kernel by its types column; Loop has its test in the
# executor's crate.
header='domain	operator	since	until	type	condition	scope	reason	family	task	conformance_cases'
row() { # <domain> <operator> <since> <scope> <cases> [<types>]
  printf '%s\t%s\t%s\t\t%s\t\t%s\t\tfamily\tT000\t%s\n' "$1" "$2" "$3" "${6-T}" "$4" "$5"
}
GOOD=$WORK/good.tsv
{
  echo "$header"
  row ai.onnx Abs 13 in 4
  row ai.onnx Gemm 11 in 9
  row ai.onnx Gemm 12 in 0
  row ai.onnx Relu 14 in 0
  row contrib.domain Fused 1 in 0
  row ai.onnx Constant 1 in 1 "no kernel: the graph turns it into a weight"
  row ai.onnx Loop 1 in 0
  row ai.onnx Upsample 9 out 3
} >"$GOOD"
BAD=$WORK/bad.tsv
{
  cat "$GOOD"
  row ai.onnx Gemm 13 in 9
  row ai.onnx Abs 6 in 2
  row ai.onnx Neg 13 in 0
  row ai.onnx Relu 14 in 3
  row ai.onnx Softsign 1 in 0
} >"$BAD"

run() { # <record> <arch> <floats> <quants> [arguments...]
  local record=$1 arch=$2 floats=$3 quants=$4
  shift 4
  env -u TESELADB_INFER_FLOAT_KERNEL -u TESELADB_INFER_QUANT_KERNEL TESELADB_INFER_CARGO="$FAKE" \
    TESELADB_INFER_OPS_DIR="$OPS" TESELADB_INFER_CRATE_DIR="$INFER" TESELADB_INFER_ARCH="$arch" FAKE_RECORD="$record" FAKE_FLOATS="$floats" \
    FAKE_QUANTS="$quants" FAKE_REGISTRY="$REGISTRY" FAKE_FAIL="${FAKE_FAIL-}" scripts/infer-conformance.sh "$@"
}

# aarch64 with every kernel but i8mm.
rec=$WORK/arm
out=$(run "$rec" aarch64 "scalar neon" "scalar neon dot" --table "$GOOD" 2>&1) && rc=0 || rc=$?
check "the fixture passes (exit $rc)" "$rc" "$out"
check "the kernels and the registry are listed first, once" \
  "$(holds test "$(head -1 "$rec" | grep -c 'the_math_kernels_of_this_cpu the_registry_lists_its_kernels')" -eq 1 \
    -a "$(grep -c 'the_math_kernels_of_this_cpu' "$rec")" -eq 1)" "$(cat "$rec")"
forced=$(tail -n +2 "$rec")
check "one run for each kernel of the CPU: two floating-point and three 8-bit" \
  "$(holds test "$(grep -c . <<<"$forced")" -eq 5)" "$forced"
for k in scalar neon; do
  check "the floating-point kernel $k runs alone" "$(holds grep -q "^float=$k quant= args=" <<<"$forced")" "$forced"
done
for k in scalar neon dot; do
  check "the 8-bit kernel $k runs alone" "$(holds grep -q "^float= quant=$k args=" <<<"$forced")" "$forced"
done
check "the forced runs run the whole conformance binary" \
  "$(holds test "$(grep -c -- '-p teseladb-infer-ops --test conformance --$' <<<"$forced")" -eq 5)" "$forced"
check "i8mm, of the architecture and not of the CPU, is named and not run" \
  "$(holds grep -q '^infer-conformance: quant i8mm is not on this CPU$' <<<"$out")" "$out"
check "no kernel of x86_64 runs" "$(holds test "$(grep -cE 'sse|avx|amx' <<<"$forced")" -eq 0)" "$forced"
check "each run is reported OK" "$(holds test "$(grep -cE '^infer-conformance: (float|quant) [a-z0-9]+ OK' <<<"$out")" -eq 5)" \
  "$out"
check "the table's rows in scope are counted" \
  "$(holds grep -q '^infer-conformance: 7 rows in scope, 0 problems$' <<<"$out")" "$out"

# x86_64 runs its own kernels.
rec=$WORK/x86
out=$(run "$rec" x86_64 "scalar sse2 avx fma3" "scalar sse2 sse41 avx2" --table "$GOOD" 2>&1) && rc=0 || rc=$?
forced=$(tail -n +2 "$rec")
check "x86_64 runs the eight kernels of its CPU (exit $rc)" \
  "$(holds test "$rc" -eq 0 -a "$(grep -c . <<<"$forced")" -eq 8)" "$forced"
check "x86_64 runs no kernel of aarch64" "$(holds test "$(grep -cE '=(neon|dot|i8mm) ' <<<"$forced")" -eq 0)" "$forced"
check "x86_64 names avx512f as not on this CPU" \
  "$(holds grep -q '^infer-conformance: float avx512f is not on this CPU$' <<<"$out")" "$out"

# --kernels and --tests.
rec=$WORK/narrow
out=$(run "$rec" aarch64 "scalar neon" "scalar neon dot" --table "$GOOD" --kernels float:neon,quant:dot \
  --tests gemm,softmax 2>&1) && rc=0 || rc=$?
forced=$(tail -n +2 "$rec")
check "--kernels runs those two (exit $rc)" "$(holds test "$rc" -eq 0 -a "$(grep -c . <<<"$forced")" -eq 2)" "$forced"
check "--tests runs those tests exactly, in their modules" \
  "$(holds test "$(grep -c -- '-- --exact a_to_l::gemm m_to_z::softmax$' <<<"$forced")" -eq 2)" "$forced"
out=$(run "$WORK/unknown" aarch64 "scalar" "scalar" --table "$GOOD" --kernels float:avx1024 2>&1) && rc=0 || rc=$?
check "an unknown kernel is refused before any call (exit $rc)" \
  "$(holds test "$rc" -eq 2 -a ! -e "$WORK/unknown")" "$out"

# A run that fails.
rec=$WORK/fail
FAKE_FAIL="dot"
out=$(run "$rec" aarch64 "scalar neon" "scalar neon dot" --table "$GOOD" 2>&1) && rc=0 || rc=$?
FAKE_FAIL=
check "a run that fails fails the script (exit $rc)" "$(holds test "$rc" -ne 0)"
check "the failed run is named" "$(holds grep -q '^infer-conformance: quant dot FAILED' <<<"$out")" "$out"
check "the other runs still run" "$(holds test "$(tail -n +2 "$rec" | grep -c .)" -eq 5)"

# The table's problems.
rec=$WORK/bad
out=$(run "$rec" aarch64 "scalar" "scalar" --table "$BAD" 2>&1) && rc=0 || rc=$?
check "a table with problems fails the script (exit $rc)" "$(holds test "$rc" -ne 0)" "$out"
for line in "ai.onnx Gemm 13: no kernel" "ai.onnx Abs 6: no kernel" "ai.onnx Neg 13: no kernel" \
  "ai.onnx Neg 13: no unit test names it" "ai.onnx Relu 14: 3 cases, not in the ledger" \
  "ai.onnx Softsign 1: no kernel" "ai.onnx Softsign 1: no unit test names it"; do
  check "reported: $line" "$(holds grep -qF "infer-conformance: $line" <<<"$out")" "$out"
done
# Relu has cases now, so both of its rows are reported: eight problems.
check "only those eight problems" "$(holds grep -q '^infer-conformance: 12 rows in scope, 8 problems$' <<<"$out")" \
  "$out"
check "the forced runs still run" "$(holds test "$(tail -n +2 "$rec" | grep -c .)" -eq 2)"

# The script's kernels are the math crate's.
names() { # <file> <constant>: the names of a constant array of strings
  awk -v c="$2" 'index($0, "const " c ":") { on = 1 } on { print } on && /\];/ { exit }' "$1" |
    grep -oE '"[a-z0-9]+"' | tr -d '"' | sort
}
script_names() { # <variable>...: the names in the script's variables
  for v in "$@"; do grep -E "^$v=" scripts/infer-conformance.sh | cut -d'"' -f2; done | tr ' ' '\n' | sort -u
}
math=crates/teseladb-infer-math/src
check "the floating-point kernels are FloatKernel::NAMES" \
  "$(holds test "$(names "$math/platform/mod.rs" NAMES)" == "$(script_names X86_64_FLOAT AARCH64_FLOAT)")"
check "the 8-bit kernels are QuantKernel::NAMES" \
  "$(holds test "$(names "$math/qgemm/kernel.rs" NAMES)" == "$(script_names X86_64_QUANT AARCH64_QUANT)")"

echo "infer_conformance_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

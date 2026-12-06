#!/usr/bin/env bash
# The node conformance cases of every operator in scope with each math kernel forced (026 T328, FR-128, SC-019), and
# the check that every in-scope row of import/runtime-ops.tsv has a kernel, tests and green cases.
#
# How a kernel is forced: the cases' harness (crates/teseladb-infer-ops/tests/support) prepares each case for the
# target of the math kernels that TESELADB_INFER_FLOAT_KERNEL and TESELADB_INFER_QUANT_KERNEL name, by their names in
# the math crate (FloatKernel::NAMES, QuantKernel::NAMES), and for the fastest of the CPU when one is not set. That is
# the target the session hands every kernel (KernelInfo::cpu), so the forced kernel is the one each operator computes
# with, and the product code reads no variable. The script runs the test binary tests/conformance.rs once per kernel,
# with one of the two variables set and the other family at its fastest: one run for each floating-point kernel and
# one for each 8-bit kernel of the architecture. The kernels of x86_64 run on an x86_64 machine and those of aarch64 on
# an aarch64 one; a kernel of the architecture that this CPU lacks is named as such and not run. The kernels of the CPU
# and the registry's kernels come from two tests of the binary (the_math_kernels_of_this_cpu and
# the_registry_lists_its_kernels), which print one line each.
#
# The check of the table, for each in-scope row (domain, operator, first version): a kernel of the registry whose
# versions hold the row's first one, unless its types say the executor runs it with no kernel; and tests: when
# the operator has conformance cases (the counts of its rows in scope), it is in the ledger
# tests/conformance-kernels.txt, whose operators the conformance test requires green, so the forced runs check the
# cases themselves; without cases, a unit test of teseladb-infer-ops, or of the executor of teseladb-infer for the
# operators of control flow, names the operator.
#
#   scripts/infer-conformance.sh [--kernels float:<name>,quant:<name>...] [--tests <test>,<test>...] [--table <tsv>]
# --kernels runs only those kernels (still each on its architecture); --tests runs only those tests of
# tests/conformance.rs, by their names there (gemm, softmax…), instead of every test of the binary; --table names the
# table (by default the one of the specs repository, scripts/specs-dir.sh). TESELADB_INFER_CARGO, TESELADB_INFER_OPS_DIR,
# TESELADB_INFER_CRATE_DIR and TESELADB_INFER_ARCH are for the script's test (scripts/tests/infer_conformance_test.sh).
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

LABEL=infer-conformance
CARGO=${TESELADB_INFER_CARGO:-cargo}
OPS_DIR=${TESELADB_INFER_OPS_DIR:-crates/teseladb-infer-ops}
INFER_DIR=${TESELADB_INFER_CRATE_DIR:-crates/teseladb-infer}
FLOAT_VAR=TESELADB_INFER_FLOAT_KERNEL
QUANT_VAR=TESELADB_INFER_QUANT_KERNEL
# The kernels of each architecture, by their names in the math crate.
X86_64_FLOAT="scalar sse2 avx fma3 avx512f"
X86_64_QUANT="scalar sse2 sse41 avx2 avxvnni avx512core avx512vnni avxvnniint8 amx"
AARCH64_FLOAT="scalar neon"
AARCH64_QUANT="scalar neon dot i8mm"
TEST_BINARY=(test -q --offline -p teseladb-infer-ops --test conformance)
STANDARD_DOMAIN=ai.onnx
SCOPE_IN=in
# How the table's types or condition of a row start when the executor runs it without a kernel (a constant turned into
# a weight, a function expanded into its body).
NO_KERNEL="no kernel:"

usage() {
  echo "usage: scripts/infer-conformance.sh [--kernels float:<name>,quant:<name>...] [--tests <test>,...] [--table <tsv>]" >&2
  exit 2
}

only_kernels=""
only_tests=""
table=""
while [[ $# -gt 0 ]]; do
  case $1 in
    --kernels) [[ $# -ge 2 ]] || usage; only_kernels=$2; shift 2 ;;
    --tests) [[ $# -ge 2 ]] || usage; only_tests=$2; shift 2 ;;
    --table) [[ $# -ge 2 ]] || usage; table=$2; shift 2 ;;
    *) usage ;;
  esac
done
if [[ -z $table ]]; then
  # shellcheck source=scripts/specs-dir.sh
  . scripts/specs-dir.sh
  table="$(specs_dir)/specs/026-incrustaciones/import/runtime-ops.tsv"
fi
[[ -f $table ]] || { echo "$LABEL: no table of operators at $table" >&2; exit 2; }

case ${TESELADB_INFER_ARCH:-$(uname -m)} in
  x86_64 | amd64) arch=x86_64; floats=$X86_64_FLOAT; quants=$X86_64_QUANT; other=aarch64 ;;
  aarch64 | arm64) arch=aarch64; floats=$AARCH64_FLOAT; quants=$AARCH64_QUANT; other=x86_64 ;;
  *) echo "$LABEL: the kernels are those of x86_64 and aarch64, not of $(uname -m)" >&2; exit 2 ;;
esac

# Every kernel named by --kernels must be one of an architecture.
all_floats=" $X86_64_FLOAT $AARCH64_FLOAT "
all_quants=" $X86_64_QUANT $AARCH64_QUANT "
for item in ${only_kernels//,/ }; do
  family=${item%%:*}
  name=${item#*:}
  case $family in
    float) [[ $all_floats == *" $name "* ]] || { echo "$LABEL: no floating-point kernel $name" >&2; exit 2; } ;;
    quant) [[ $all_quants == *" $name "* ]] || { echo "$LABEL: no 8-bit kernel $name" >&2; exit 2; } ;;
    *) echo "$LABEL: a kernel is float:<name> or quant:<name>, not $item" >&2; exit 2 ;;
  esac
done

# The tests of the forced runs: those --tests names, in their module of tests/conformance.rs (a_to_l, m_to_z by the
# first letter), or every test of the binary.
filters=()
if [[ -n $only_tests ]]; then
  filters=(--exact)
  for t in ${only_tests//,/ }; do
    if [[ $t < m ]]; then filters+=("a_to_l::$t"); else filters+=("m_to_z::$t"); fi
  done
fi

WORK=$(mktemp -d)
trap 'find "$WORK" -depth -delete' EXIT
failed=0

# The kernels of this CPU and the registry's kernels.
if ! "$CARGO" "${TEST_BINARY[@]}" -- --exact --nocapture --test-threads 1 \
  the_math_kernels_of_this_cpu the_registry_lists_its_kernels >"$WORK/info" 2>&1; then
  cat "$WORK/info" >&2
  echo "$LABEL: the kernels of the CPU and of the registry could not be listed" >&2
  exit 1
fi
cpu_floats=" $(awk '$1 == "float-kernel" { printf "%s ", $2 }' "$WORK/info")"
cpu_quants=" $(awk '$1 == "quant-kernel" { printf "%s ", $2 }' "$WORK/info")"
awk -F'\t' '$1 == "kernel"' "$WORK/info" >"$WORK/registry"
echo "$LABEL: $arch, floating-point kernels of the CPU:${cpu_floats% }; 8-bit:${cpu_quants% }"

# The check of the table.
find "$OPS_DIR/src" "$INFER_DIR/src/exec" -path '*test*' -name '*.rs' -exec grep -hoE '"[A-Z][A-Za-z0-9]*"' {} + \
  2>/dev/null | tr -d '"' | sort -u >"$WORK/tested"
awk '!/^[[:space:]]*(#|$)/ { print $1 }' "$OPS_DIR/tests/conformance-kernels.txt" >"$WORK/ledger"
awk -F'\t' -v label="$LABEL" -v scope_in="$SCOPE_IN" -v standard="$STANDARD_DOMAIN" -v no_kernel="$NO_KERNEL" '
  FILENAME == ARGV[1] { d = ($2 == "" ? standard : $2); k[d SUBSEP $3] = k[d SUBSEP $3] " " $4 ":" $5; next }
  FILENAME == ARGV[2] { ledger[$1] = 1; next }
  FILENAME == ARGV[3] { tested[$1] = 1; next }
  FNR == 1 { for (i = 1; i <= NF; i++) col[$i] = i; pass++; next }
  # First pass over the table: the cases of each operator, over its versions in scope.
  pass == 1 { if ($col["scope"] == scope_in) cases[$col["domain"] SUBSEP $col["operator"]] += $col["conformance_cases"]; next }
  $col["scope"] == scope_in {
    rows++
    d = $col["domain"]; op = $col["operator"]; since = $col["since"] + 0; n_cases = cases[d SUBSEP op] + 0
    found = index($col["type"], no_kernel) == 1 || index($col["condition"], no_kernel) == 1; n = split(k[d SUBSEP op], ranges, " ")
    for (i = 1; i <= n; i++) { split(ranges[i], r, ":"); if (r[1] + 0 <= since && since <= r[2] + 0) found = 1 }
    if (!found) { print label ": " d " " op " " since ": no kernel"; bad++ }
    if (n_cases > 0 && !(op in ledger)) { print label ": " d " " op " " since ": " n_cases " cases, not in the ledger"; bad++ }
    if (n_cases == 0 && !(op in tested)) { print label ": " d " " op " " since ": no unit test names it"; bad++ }
  }
  END { print label ": " rows + 0 " rows in scope, " bad + 0 " problems"; exit (bad > 0) }
' "$WORK/registry" "$WORK/ledger" "$WORK/tested" "$table" "$table" || failed=1

# The forced runs.
wanted() { # <family> <name>
  [[ -z $only_kernels || ",$only_kernels," == *",$1:$2,"* ]]
}
run_forced() { # <family> <variable> <name> <names of the CPU>
  local start=$SECONDS
  if [[ $4 != *" $3 "* ]]; then
    echo "$LABEL: $1 $3 is not on this CPU"
    return
  fi
  if env "$2=$3" "$CARGO" "${TEST_BINARY[@]}" -- ${filters[@]+"${filters[@]}"} >"$WORK/run-$1-$3" 2>&1; then
    echo "$LABEL: $1 $3 OK ($((SECONDS - start)) s)"
  else
    cat "$WORK/run-$1-$3"
    echo "$LABEL: $1 $3 FAILED ($((SECONDS - start)) s)"
    failed=1
  fi
}
for name in $floats; do
  if wanted float "$name"; then run_forced float "$FLOAT_VAR" "$name" "$cpu_floats"; fi
done
for name in $quants; do
  if wanted quant "$name"; then run_forced quant "$QUANT_VAR" "$name" "$cpu_quants"; fi
done
echo "$LABEL: the kernels of $other run on an $other machine"
exit "$failed"

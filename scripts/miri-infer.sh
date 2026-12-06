#!/usr/bin/env bash
# The tests of the graph executor's crates under Miri (026 FR-130, T051), in stretches of under 15 minutes each:
# teseladb-infer, teseladb-infer-ops and teseladb-infer-math. The executor's unsafe code is the math kernels of
# teseladb-infer-math (D-151, UNSAFE_MODULES of scripts/check-deps.sh); every kernel has a scalar version and its
# tests compare the two, and the operators of teseladb-infer-ops, which have no unsafe code, run on those kernels.
# The interpreter has the SIMD instructions of x86_64 and few of aarch64: on the host the kernels the build chooses
# run, with the tests outside the crates (`--tests`, which needs no tests/ folder), and two stretches interpret the
# x86_64 kernels of teseladb-infer-math, SSE2 by default and AVX2 with FMA in a build directory of their own so that
# the two builds do not rebuild each other's crates with their different flags.
# teseladb-infer runs on the host alone and in neither x86_64 stretch: it forbids unsafe code, has no code for one CPU
# (no `target_arch` or `target_feature`, no build script) and does not depend on teseladb-infer-math, so on x86_64
# Miri would run the same code as on the host, for as long. Before any build the script checks those three things and
# stops when one no longer holds, so that the crate's absence from the x86_64 stretches cannot hide code that differs
# there: such a change brings the crate back to them.
# The operators run on the host in stretches of their own, their unit tests in two (those of the tensor operators, the
# `tensor::` modules, and the rest) and their conformance cases in two more (the operators from A to L, in the module
# `a_to_l` of tests/conformance.rs, and the rest with the harness's own tests): together they took over 15 minutes, and
# on x86_64 they would only reach the kernels that the math crate's own tests check there. The gate runs in the Linux
# container, so the target is the Linux one. How the stretches run: scripts/miri-stretches.sh. Measured on 6-12-2026
# on the development machine (load 14-53): alone, the longest stretch, operators, took 472 s and the nine 2557 s in
# all; the whole script, two at a time, 2171 s, its longest stretch operators again, 789 s.
#   scripts/miri-infer.sh [<dir>]
# TESELADB_INFER_DIR names another copy of teseladb-infer for the check (the scripts' test gives one).
set -uo pipefail

cd "$(dirname "$0")/.." || exit 1
MIRI_LABEL=miri-infer
INFER_DIR=${TESELADB_INFER_DIR:-crates/teseladb-infer}

# Prints a line for each reason teseladb-infer could run other code on x86_64 than on the host. Lines that are only a
# comment do not count; code with a comment after it does.
infer_differs_by_target() {
  local not_comment='^[^:]+:[0-9]+:[[:space:]]*//'
  grep -q '^#!\[forbid(unsafe_code)\]' "$INFER_DIR/src/lib.rs" ||
    echo "src/lib.rs does not forbid unsafe code"
  grep -rnE --include='*.rs' '(^|[^A-Za-z0-9_])unsafe([^A-Za-z0-9_]|$)' "$INFER_DIR/src" | grep -vE "$not_comment" |
    sed 's/^/has unsafe code: /'
  grep -rnE --include='*.rs' 'target_arch|target_feature' "$INFER_DIR/src" | grep -vE "$not_comment" |
    sed 's/^/has code for one CPU: /'
  grep -nE 'target_arch|target_feature' "$INFER_DIR/Cargo.toml" | sed 's/^/has dependencies for one CPU: Cargo.toml:/'
  grep -nE 'teseladb-infer-math' "$INFER_DIR/Cargo.toml" | sed 's/^/depends on teseladb-infer-math: Cargo.toml:/'
  [[ -e $INFER_DIR/build.rs ]] && echo "has a build script, which may set cfgs for one CPU"
  return 0
}
differs=$(infer_differs_by_target)
if [[ -n $differs ]]; then
  while IFS= read -r reason; do echo "$MIRI_LABEL: teseladb-infer $reason" >&2; done <<<"$differs"
  echo "$MIRI_LABEL: teseladb-infer must run in the x86_64 stretches again (see the header of scripts/miri-infer.sh)" >&2
  exit 1
fi

MIRI_PACKAGES=(-p teseladb-infer-math)
INFER="-p teseladb-infer"
OPS="-p teseladb-infer-ops"
X86=x86_64-unknown-linux-gnu
AVX2="RUSTFLAGS=-Ctarget-feature=+avx2,+fma CARGO_TARGET_DIR=target/miri-avx2"
BUILDS=(
  "--tests"
  "$INFER --tests"
  "$OPS --tests"
  "--target $X86 --lib"
  "$AVX2 --target $X86 --lib"
)
# The longest first (scripts/miri-stretches.sh runs two at a time).
STRETCHES=(
  "operators|$OPS --lib -- --skip tensor::"
  "tensors|$OPS --lib -- tensor::"
  "infer|$INFER --tests"
  "conformance-a-l|$OPS --test conformance -- a_to_l::"
  "conformance-m-z|$OPS --test conformance -- --skip a_to_l::"
  "avx2|$AVX2 --target $X86 --lib"
  "sse2|--target $X86 --lib"
  "math|--tests"
  "examples|$INFER $OPS -p teseladb-infer-math --doc"
)
# shellcheck source=scripts/miri-stretches.sh
. scripts/miri-stretches.sh
run_stretches "${1:-$(mktemp -d)}"

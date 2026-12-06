#!/usr/bin/env bash
# The tests of the graph executor's crates under Miri (026 FR-130, T051), in stretches of under 15 minutes each:
# teseladb-infer, teseladb-infer-ops and teseladb-infer-math. The executor's unsafe code is the math kernels of
# teseladb-infer-math (D-151, UNSAFE_MODULES of scripts/check-deps.sh); every kernel has a scalar version and its
# tests compare the two, and the operators of teseladb-infer-ops, which have no unsafe code, run on those kernels.
# The interpreter has the SIMD instructions of x86_64 and few of aarch64: on the host the kernels the build chooses
# run, with the tests outside the crates (`--tests`, which needs no tests/ folder), and two stretches interpret the
# x86_64 kernels of teseladb-infer-math, SSE2 by default and AVX2 with FMA in a build directory of their own so that
# the two builds do not rebuild each other's crates with their different flags.
# teseladb-infer runs on the host and on x86_64 with and without AVX2, in stretches of its own: it depends on
# teseladb-infer-math and prepares a model for the CPU it runs on (which kernels, and on x86_64 the `i8` weights
# turned into `u8` where the product of the two signs saturates), so its code differs between the targets.
# The operators run on the host in stretches of their own, their unit tests in two (those of the tensor operators, the
# `tensor::` modules, and the rest) and their conformance cases in two more (the operators from A to L, in the module
# `a_to_l` of tests/conformance.rs, and the rest with the harness's own tests): together they took over 15 minutes, and
# on x86_64 they would only reach the kernels that the math crate's own tests check there. The gate runs in the Linux
# container, so the target is the Linux one. How the stretches run: scripts/miri-stretches.sh. Measured on 6-12-2026
# on the development machine (load 14-53): alone, the longest stretch, operators, took 472 s and the nine 2557 s in
# all; the whole script, two at a time, 2171 s, its longest stretch operators again, 789 s.
#   scripts/miri-infer.sh [<dir>]
set -uo pipefail

cd "$(dirname "$0")/.." || exit 1
MIRI_LABEL=miri-infer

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
  "$INFER --target $X86 --tests"
  "$AVX2 $INFER --target $X86 --tests"
)
# The longest first (scripts/miri-stretches.sh runs two at a time).
STRETCHES=(
  "operators|$OPS --lib -- --skip tensor::"
  "tensors|$OPS --lib -- tensor::"
  "infer|$INFER --tests"
  "infer-avx2|$AVX2 $INFER --target $X86 --tests"
  "infer-sse2|$INFER --target $X86 --tests"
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

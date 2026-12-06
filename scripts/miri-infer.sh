#!/usr/bin/env bash
# The tests of the graph executor's crates under Miri (026 FR-130, T051), in stretches that run at once:
# teseladb-infer, teseladb-infer-ops and teseladb-infer-math. The executor's unsafe code is the math kernels of
# teseladb-infer-math (D-151, UNSAFE_MODULES of scripts/check-deps.sh); every kernel has a scalar version and its
# tests compare the two, and the operators of teseladb-infer-ops, which have no unsafe code, run on those kernels.
# The interpreter has the SIMD instructions of x86_64 and few of aarch64: on the host the kernels the build chooses
# run, with the tests outside the crates (`--tests`, which needs no tests/ folder), and two stretches interpret the
# x86_64 kernels of teseladb-infer-math and the code of teseladb-infer, SSE2 by default and AVX2 with FMA in a build
# directory of their own so that the two builds do not rebuild each other's crates with their different flags. The
# operators run on the host in stretches of their own, their unit tests in two (those of the tensor operators, the
# `tensor::` modules, and the rest) and their conformance cases in a third: with the other crates in one stretch, the
# host's took over 15 minutes, and on x86_64 they would only reach the kernels that the math crate's own tests check
# there. The gate runs in the Linux container, so the target is the Linux one. How the stretches run:
# scripts/miri-stretches.sh.
#   scripts/miri-infer.sh [<dir>]
set -uo pipefail

cd "$(dirname "$0")/.." || exit 1
MIRI_LABEL=miri-infer
MIRI_PACKAGES=(-p teseladb-infer -p teseladb-infer-math)
OPS="-p teseladb-infer-ops"
X86=x86_64-unknown-linux-gnu
AVX2="RUSTFLAGS=-Ctarget-feature=+avx2,+fma CARGO_TARGET_DIR=target/miri-avx2"
BUILDS=(
  "--tests"
  "$OPS --tests"
  "--target $X86 --lib"
  "$AVX2 --target $X86 --lib"
)
STRETCHES=(
  "host|--tests"
  "operators|$OPS --lib -- --skip tensor::"
  "tensors|$OPS --lib -- tensor::"
  "conformance|$OPS --test conformance"
  "sse2|--target $X86 --lib"
  "avx2|$AVX2 --target $X86 --lib"
  "examples|-p teseladb-infer $OPS -p teseladb-infer-math --doc"
)
# shellcheck source=scripts/miri-stretches.sh
. scripts/miri-stretches.sh
run_stretches "${1:-$(mktemp -d)}"

#!/usr/bin/env bash
# The tests of the graph executor's crates under Miri (026 FR-130, T051), in stretches that run at once:
# teseladb-infer, teseladb-infer-ops and teseladb-infer-math. The executor's unsafe code is the math kernels of
# teseladb-infer-math (D-151, UNSAFE_MODULES of scripts/check-deps.sh); every kernel has a scalar version and its
# tests compare the two, and the operators of the other two crates run on those kernels, so each stretch runs the
# scalar kernels and the SIMD ones of its build. The interpreter has the SIMD instructions of x86_64 and few of
# aarch64: on the host the kernels the build chooses run, with the tests outside the crates (`--tests`, which needs no
# tests/ folder), and two stretches interpret the x86_64 ones, SSE2 by default
# and AVX2 with FMA in a build directory of their own so that the two builds do not rebuild each other's crates with
# their different flags. The gate runs in the Linux container, so the target is the Linux one. How the stretches run:
# scripts/miri-stretches.sh.
#   scripts/miri-infer.sh [<dir>]
set -uo pipefail

cd "$(dirname "$0")/.." || exit 1
MIRI_LABEL=miri-infer
MIRI_PACKAGES=(-p teseladb-infer -p teseladb-infer-ops -p teseladb-infer-math)
X86=x86_64-unknown-linux-gnu
AVX2="RUSTFLAGS=-Ctarget-feature=+avx2,+fma CARGO_TARGET_DIR=target/miri-avx2"
BUILDS=(
  "--tests"
  "--target $X86 --lib"
  "$AVX2 --target $X86 --lib"
)
STRETCHES=(
  "host|--tests"
  "sse2|--target $X86 --lib"
  "avx2|$AVX2 --target $X86 --lib"
  "examples|--doc"
)
# shellcheck source=scripts/miri-stretches.sh
. scripts/miri-stretches.sh
run_stretches "${1:-$(mktemp -d)}"

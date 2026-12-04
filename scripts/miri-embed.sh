#!/usr/bin/env bash
# The tests of teseladb-embed under Miri (026 FR-007, T027), in stretches that run at once. The crate's unsafe code is
# the SIMD kernels of the static model (D-151, UNSAFE_MODULES of scripts/check-deps.sh); every kernel has a scalar
# version and its tests compare the two, so each stretch runs the scalar kernels and the SIMD ones of its build.
# The interpreter has the SIMD instructions of x86_64 and few of aarch64: on the host the kernels the build chooses
# run, with the tests outside the crate (`--tests`, which needs no tests/ folder), and two stretches interpret the
# x86_64 ones, SSE2 by default and AVX2 with FMA in a build directory of their own so that the two builds do not
# rebuild each other's crate with their different flags. The gate runs in the Linux container, so the target is the
# Linux one. How the stretches run: scripts/miri-stretches.sh.
#   scripts/miri-embed.sh [<dir>]
set -uo pipefail

cd "$(dirname "$0")/.." || exit 1
MIRI_LABEL=miri-embed
MIRI_PACKAGES=(-p teseladb-embed)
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

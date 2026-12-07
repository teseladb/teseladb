#!/usr/bin/env bash
# Runs the tests of the given crates (default: every crate of the workspace but the Linux-only ones,
# which scripts/test-linux.sh runs on glibc, 023 FR-007) on x86_64 Linux: they are built for
# `x86_64-unknown-linux-musl` (static, linked with rust-lld) and run with `qemu-x86_64 -cpu max`
# inside a local image (scripts/docker/x86_64-qemu.Dockerfile). That CPU model has SSE4.2, SSSE3,
# SSE4.1 and the SHA extensions on any host, so the x86_64 paths (CRC32C, Adler-32, SHA-NI) run even
# on an AArch64 machine; `TESELADB_EXPECT_ACCEL` makes the tests of teseladb-hash fail if one of the
# hash accelerations is not detected (001 FR-023), and `TESELADB_EXPECT_ROW_SUMS` makes those of
# teseladb-embed fail if the SSE2 and AVX2 kernels of the static model do not run (026 FR-027), and
# `TESELADB_EXPECT_MATH_KERNELS` those of teseladb-infer-math if its SSE2, AVX and FMA3 product kernels
# do not (026 FR-081), and `TESELADB_EXPECT_QUANT_KERNELS` its SSE2, SSE4.1 and AVX2 8-bit product kernels
# (026 T224). The emulator has no AVX-512, so that kernel runs only on a CPU that has it.
# The arguments after `--` (test filters, `--skip`) go to every test binary, and RUST_TEST_THREADS, when it is
# set, reaches the binaries inside the container, as do TESELADB_INFER_FLOAT_KERNEL and TESELADB_INFER_QUANT_KERNEL,
# the kernels that scripts/infer-conformance.sh forces, so that each x86_64 kernel runs alone under the emulator.
# `TESELADB_X86_CPUS` (a cpuset such as `8-11` or `0,2,4-5`) pins the container to those CPUs, as
# `TESELADB_LINUX_CPUS` does for scripts/test-linux.sh, and caps CARGO_BUILD_JOBS and RUST_TEST_THREADS at the
# set's size, so that the emulator does not take every core of a shared machine; a wrong set exits with 2.
# The pinned data of `.tools` (`TESELADB_X86_TOOLS` names another folder, for the script's test) may be links to
# another tree: the container also mounts what each link points to (the folder of a linked file), at its own path and
# read-only, so that the tests find the data through the link.
# `TESELADB_X86_SDE` (a chip of Intel's Software Development Emulator: `spr`, Sapphire Rapids, has AVX-512F, AVX-VNNI,
# AVX512-VNNI and AMX; `dmr`, Diamond Rapids, also AVX-VNNI-INT8) runs the binaries under SDE, which emulates the
# instructions the chip has and the CPU under it lacks, so that the AVX-512, VNNI and AMX kernels, which qemu does not
# emulate, run on any host. SDE needs ptrace, which qemu-x86_64 does not implement, and its launcher stops under
# Rosetta: the binaries run inside a whole x86_64 Linux guest of `qemu-system-x86_64 -cpu max` (TCG), with SDE in its
# root and the repository and the linked data shared over 9p, built by scripts/docker/x86_64-sde.Dockerfile; the
# guest has the CPUs of `TESELADB_X86_CPUS` (four without it). Each binary waits about five minutes for SDE to start.
#   scripts/test-x86_64.sh [crate...] [-- test-args...]
set -euo pipefail
cd "$(dirname "$0")/.."

sde=${TESELADB_X86_SDE:-}
if [[ -n $sde && ! $sde =~ ^[a-z][a-z0-9-]*$ ]]; then
  echo "test-x86_64: TESELADB_X86_SDE=$sde is not a chip of SDE (spr, dmr, ...)" >&2
  exit 2
fi

# The number of CPUs of a cpuset (`a`, `a-b`, joined by commas), or nothing when the set is wrong.
cpuset_size() {
  local item first last size=0
  [[ $1 =~ ^[0-9]+(-[0-9]+)?(,[0-9]+(-[0-9]+)?)*$ ]] || return 0
  for item in ${1//,/ }; do
    first=${item%-*} last=${item#*-}
    ((10#$first <= 10#$last)) || return 0
    size=$((size + 10#$last - 10#$first + 1))
  done
  echo "$size"
}

cpuset=()
if [[ -n ${TESELADB_X86_CPUS:-} ]]; then
  cpus=$(cpuset_size "$TESELADB_X86_CPUS")
  if [[ -z $cpus ]]; then
    echo "test-x86_64: TESELADB_X86_CPUS=$TESELADB_X86_CPUS is not a cpuset (a, a-b, joined by commas)" >&2
    exit 2
  fi
  cpuset=(--cpuset-cpus "$TESELADB_X86_CPUS")
  export CARGO_BUILD_JOBS=$((${CARGO_BUILD_JOBS:-$cpus} < cpus ? ${CARGO_BUILD_JOBS:-$cpus} : cpus))
  export RUST_TEST_THREADS=$((${RUST_TEST_THREADS:-$cpus} < cpus ? ${RUST_TEST_THREADS:-$cpus} : cpus))
fi

TARGET=x86_64-unknown-linux-musl
IMAGE=teseladb-x86_64-qemu
[[ -n $sde ]] && IMAGE=teseladb-x86_64-sde
# The crates (by folder) that build and run only on Linux with glibc (023 FR-007, D-177).
LINUX_CRATES=" teseladb-engine teseladb-sys teseladb-io teseladb-server "
crates=()
while [[ $# -gt 0 && $1 != -- ]]; do crates+=("$1"); shift; done
[[ ${1:-} == -- ]] && shift
test_args=("$@")
passed_env=()
for var in RUST_TEST_THREADS TESELADB_INFER_FLOAT_KERNEL TESELADB_INFER_QUANT_KERNEL; do
  [[ -n ${!var:-} ]] && passed_env+=(-e "$var=${!var}")
done
if [[ ${#crates[@]} -eq 0 ]]; then
  for d in crates/*/; do
    c=$(basename "$d")
    [[ $LINUX_CRATES == *" $c "* ]] || crates+=("$c")
  done
fi
pkgs=()
for c in "${crates[@]}"; do pkgs+=(-p "$c"); done
linked=()
shares=$PWD
for link in "${TESELADB_X86_TOOLS:-.tools}"/*; do
  [[ -L $link ]] || continue
  if [[ -d $link ]]; then
    target=$(cd -P "$link" && pwd)
  else
    to=$(readlink "$link")
    [[ $to == /* ]] || to=$(dirname "$link")/$to
    target=$(cd -P "$(dirname "$to")" && pwd)
  fi
  linked+=(-v "$target:$target:ro")
  shares+=:$target
done
# What runs each binary inside the container: qemu-x86_64, or the guest of SDE with the folders it shares.
runner=(sh -s --)
if [[ -n $sde ]]; then
  passed_env+=(-e "TESELADB_X86_SDE=$sde" -e "TESELADB_X86_SDE_CPUS=${cpus:-4}" -e "TESELADB_X86_SDE_SHARES=$shares")
  runner=(x86_64-sde-run)
fi

export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
docker build -q -t "$IMAGE" -f "scripts/docker/${IMAGE#teseladb-}.Dockerfile" scripts/docker >/dev/null
# Only test binaries, as `crate-dir:binary`: those built with the test profile. A target's own
# `"test":true` only says that it can be tested; the plain binaries that integration tests run
# through `CARGO_BIN_EXE_*`, and examples, are not tests.
runs=()
while IFS= read -r run; do runs+=("$run"); done < <(
  cargo test --offline --target "$TARGET" "${pkgs[@]}" --no-run --message-format=json 2>/dev/null |
    grep -E '"profile":\{[^}]*"test":true' |
    sed -n 's/.*"manifest_path":"\([^"]*\)\/Cargo.toml".*"executable":"\([^"]*\)".*/\1:\2/p'
)
[[ ${#runs[@]} -gt 0 ]] || { echo "test-x86_64: nothing was built" >&2; exit 1; }

# The repository is mounted at its own path: the tests find their files through paths fixed at
# build time (`env!("CARGO_MANIFEST_DIR")`). Every binary runs from its crate's directory, as
# `cargo test` does. The runs go as one argument, a line each, and the test arguments after it.
run_lines=$(printf '%s\n' "${runs[@]}")
docker run --rm -i -e TESELADB_EXPECT_ACCEL=crc32c,sha1,sha256,adler32 -e TESELADB_EXPECT_ROW_SUMS=sse2,avx2 \
  -e TESELADB_EXPECT_MATH_KERNELS=sse2,avx,fma3 -e TESELADB_EXPECT_QUANT_KERNELS=sse2,sse41,avx2 \
  ${cpuset[@]+"${cpuset[@]}"} ${passed_env[@]+"${passed_env[@]}"} ${linked[@]+"${linked[@]}"} -v "$PWD:$PWD" -w "$PWD" \
  "$IMAGE" "${runner[@]}" "$run_lines" ${test_args[@]+"${test_args[@]}"} <<'EOF'
fail=0
# X86_RUNNER: set by the guest of SDE to its launcher with the chip.
run_with=${X86_RUNNER:-qemu-x86_64 -cpu max}
runs=$1
shift
newline='
'
IFS=$newline
for run in $runs; do
  IFS=' '
  dir=${run%%:*}
  bin=${run#*:}
  name=$(basename "$bin")
  if out=$(cd "$dir" && $run_with "$bin" "$@" 2>&1); then
    echo "$out" | grep -E "^test result|^[a-z_]+: ok" | sed "s|^|$name: |"
  else
    echo "$out"
    echo "FAILED: $name"
    fail=1
  fi
done
exit $fail
EOF

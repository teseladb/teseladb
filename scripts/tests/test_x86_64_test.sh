#!/usr/bin/env bash
# Tests of scripts/test-x86_64.sh with cargo, docker and qemu-x86_64 played by local stand-ins: docker runs the
# script it is given on this machine with the variables of its `-e` options, and qemu-x86_64 logs the arguments and
# the number of test threads each test binary gets. RUST_TEST_THREADS set outside reaches every binary, the
# arguments after `--` (filters, --skip) reach every binary, and without either the binaries run as before.
#   scripts/tests/test_x86_64_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

SCRIPT=$PWD/scripts/test-x86_64.sh
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
passed=0
failed=0

mkdir -p "$WORK/bin" "$WORK/crate"
# cargo prints two test binaries of one crate and a plain binary that is not a test.
cat >"$WORK/bin/cargo" <<EOF
#!/usr/bin/env bash
echo "cargo jobs=\${CARGO_BUILD_JOBS:-unset} \$*" >>"\$CALLS"
echo '{"profile":{"test":true},"manifest_path":"$WORK/crate/Cargo.toml","executable":"$WORK/crate/unit-a"}'
echo '{"profile":{"test":true},"manifest_path":"$WORK/crate/Cargo.toml","executable":"$WORK/crate/unit-b"}'
echo '{"profile":{"test":false},"manifest_path":"$WORK/crate/Cargo.toml","executable":"$WORK/crate/plain"}'
EOF
# docker: `build` does nothing; `run` exports its `-e` variables and runs the command after the image here.
cat >"$WORK/bin/docker" <<'EOF'
#!/usr/bin/env bash
echo "docker $*" >>"$CALLS"
[[ $1 == run ]] || exit 0
shift
envs=()
while [[ $# -gt 0 && $1 != teseladb-x86_64-qemu && $1 != teseladb-x86_64-sde ]]; do
  case $1 in
    -e) envs+=("$2"); shift 2 ;;
    -v | -w) shift 2 ;;
    *) shift ;;
  esac
done
shift
# A container sees only the variables given with -e (PATH and CALLS stand for the image and the log).
exec env -i PATH="$PATH" CALLS="$CALLS" ${envs[@]+"${envs[@]}"} "$@"
EOF
cat >"$WORK/bin/qemu-x86_64" <<'EOF'
#!/usr/bin/env bash
shift 2
bin=$1
shift
echo "qemu $(basename "$bin") threads=${RUST_TEST_THREADS:-unset} float=${TESELADB_INFER_FLOAT_KERNEL:-unset} quant=${TESELADB_INFER_QUANT_KERNEL:-unset} args=[$*]" >>"$CALLS"
echo "test result: ok. 1 passed"
EOF
# The guest of the SDE image (scripts/docker/x86_64-sde-run): logs what the guest gets and runs the loop of the script
# here with the runner it would have, SDE's launcher with the chip, which logs as qemu-x86_64 does.
cat >"$WORK/bin/x86_64-sde-run" <<'EOF'
#!/usr/bin/env bash
echo "sde-run chip=${TESELADB_X86_SDE:-unset} cpus=${TESELADB_X86_SDE_CPUS:-unset} shares=${TESELADB_X86_SDE_SHARES:-unset}" >>"$CALLS"
X86_RUNNER="sde64 -$TESELADB_X86_SDE --" exec sh -s "$@"
EOF
cat >"$WORK/bin/sde64" <<'EOF'
#!/usr/bin/env bash
chip=$1
shift 2
bin=$1
shift
echo "sde $chip $(basename "$bin") threads=${RUST_TEST_THREADS:-unset} float=${TESELADB_INFER_FLOAT_KERNEL:-unset} quant=${TESELADB_INFER_QUANT_KERNEL:-unset} args=[$*]" >>"$CALLS"
echo "test result: ok. 1 passed"
EOF
chmod +x "$WORK/bin/cargo" "$WORK/bin/docker" "$WORK/bin/qemu-x86_64" "$WORK/bin/x86_64-sde-run" "$WORK/bin/sde64"
REPO=$PWD

# check <name> <expected status> <expected text in the calls> [env...] [-- script args...]
check() {
  local name=$1 want=$2 text=$3 status=0
  shift 3
  local vars=() args=()
  while [[ $# -gt 0 && $1 != -- ]]; do vars+=("$1"); shift; done
  [[ ${1:-} == -- ]] && { shift; args=("$@"); }
  : >"$WORK/calls"
  env -u RUST_TEST_THREADS -u TESELADB_INFER_FLOAT_KERNEL -u TESELADB_INFER_QUANT_KERNEL -u TESELADB_X86_CPUS \
    -u CARGO_BUILD_JOBS -u TESELADB_X86_TOOLS -u TESELADB_X86_SDE PATH="$WORK/bin:$PATH" CALLS="$WORK/calls" ${vars[@]+"${vars[@]}"} \
    "$SCRIPT" ${args[@]+"${args[@]}"} >"$WORK/out" 2>&1 || status=$?
  if [[ $status -eq $want ]] && grep -qF -- "$text" "$WORK/calls"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAIL $name: status $status (want $want), no «${text}» in:" >&2
    cat "$WORK/out" "$WORK/calls" >&2
  fi
}

check "no threads and no arguments" 0 "qemu unit-a threads=unset float=unset quant=unset args=[]" -- teseladb-infer-math
check "the second binary also runs" 0 "qemu unit-b threads=unset float=unset quant=unset args=[]" -- teseladb-infer-math
check "the threads reach the binaries" 0 "qemu unit-a threads=4 float=unset quant=unset args=[]" RUST_TEST_THREADS=4 \
  -- teseladb-infer-math
check "the threads reach every binary" 0 "qemu unit-b threads=4 float=unset quant=unset args=[]" RUST_TEST_THREADS=4 \
  -- teseladb-infer-math
check "a skip reaches the binaries" 0 "qemu unit-a threads=4 float=unset quant=unset args=[--skip the_long_list]" \
  RUST_TEST_THREADS=4 -- teseladb-infer-math -- --skip the_long_list
check "a filter with a space reaches every binary" 0 "qemu unit-b threads=unset float=unset quant=unset args=[conv one two]" \
  -- teseladb-infer-math -- conv "one two"
# The forced kernels of the executor (scripts/infer-conformance.sh) reach the binaries, so that the x86_64 kernels can
# be forced one at a time under the emulator.
check "a forced floating-point kernel reaches every binary" 0 "qemu unit-b threads=unset float=avx quant=unset args=[]" \
  TESELADB_INFER_FLOAT_KERNEL=avx -- teseladb-infer-ops
check "a forced 8-bit kernel reaches every binary" 0 "qemu unit-a threads=unset float=unset quant=sse41 args=[]" \
  TESELADB_INFER_QUANT_KERNEL=sse41 -- teseladb-infer-ops
check "the crate is still the package" 0 "-p teseladb-infer-math" -- teseladb-infer-math -- --skip x
# TESELADB_X86_CPUS pins the container to a cpuset, as TESELADB_LINUX_CPUS does for scripts/test-linux.sh, and limits
# the build's jobs and the binaries' test threads to the set's size, so that the emulator does not take every core.
check "the cpuset reaches docker" 0 "--cpuset-cpus 8-11" TESELADB_X86_CPUS=8-11 -- teseladb-infer-math
check "the set's size limits the test threads" 0 "qemu unit-a threads=4 " TESELADB_X86_CPUS=8-11 -- teseladb-infer-math
check "the set's size limits more test threads" 0 "qemu unit-b threads=3 " TESELADB_X86_CPUS=0,2,5 \
  RUST_TEST_THREADS=8 -- teseladb-infer-math
check "fewer test threads than the set stay" 0 "qemu unit-a threads=2 " TESELADB_X86_CPUS=8-11 RUST_TEST_THREADS=2 \
  -- teseladb-infer-math
check "the set's size limits the build jobs" 0 "cargo jobs=4 " TESELADB_X86_CPUS=8-11 CARGO_BUILD_JOBS=12 \
  -- teseladb-infer-math
check "fewer build jobs than the set stay" 0 "cargo jobs=2 " TESELADB_X86_CPUS=4-5,8-11 CARGO_BUILD_JOBS=2 \
  -- teseladb-infer-math
check "a set of ranges counts every CPU" 0 "qemu unit-a threads=6 " TESELADB_X86_CPUS=4-5,8-11 -- teseladb-infer-math
# A wrong set stops the script with 2 before it builds or runs anything.
for set in 8-x 11-8 "," "8-11," a; do
  : >"$WORK/calls"
  status=0
  env -u RUST_TEST_THREADS -u CARGO_BUILD_JOBS PATH="$WORK/bin:$PATH" CALLS="$WORK/calls" TESELADB_X86_CPUS="$set" \
    "$SCRIPT" teseladb-infer-math >"$WORK/out" 2>&1 || status=$?
  if [[ $status -eq 2 && ! -s $WORK/calls ]] && grep -q 'TESELADB_X86_CPUS' "$WORK/out"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1)); echo "FAIL the wrong set «$set» was not refused (status $status)" >&2
  fi
done
# The pinned data in .tools may be links to another tree (the lanes link them): the container also mounts what each
# link points to, at its own path and read-only, and nothing for a folder that is not a link.
mkdir -p "$WORK/tools" "$WORK/pinned/embed" "$WORK/pinned/jars" "$WORK/tools/plain"
ln -s "$WORK/pinned/embed" "$WORK/tools/embed"
touch "$WORK/pinned/jars/tool.jar"
ln -s "$WORK/pinned/jars/tool.jar" "$WORK/tools/tool.jar"
pinned=$(cd -P "$WORK/pinned" && pwd)
check "a linked folder of .tools is mounted" 0 "-v $pinned/embed:$pinned/embed:ro" TESELADB_X86_TOOLS="$WORK/tools" \
  -- teseladb-infer
check "the folder of a linked file of .tools is mounted" 0 "-v $pinned/jars:$pinned/jars:ro" \
  TESELADB_X86_TOOLS="$WORK/tools" -- teseladb-infer
if grep -q "/tools/plain" "$WORK/calls"; then
  failed=$((failed + 1)); echo "FAIL a folder that is not a link was mounted" >&2
else
  passed=$((passed + 1))
fi
# TESELADB_X86_SDE names a chip of Intel's Software Development Emulator (`spr`, `dmr`): the binaries run under SDE,
# inside a full x86_64 guest of qemu-system (qemu-user has no ptrace, which SDE needs), so that the AVX-512, VNNI and
# AMX kernels that qemu does not emulate run on any host.
check "SDE has its own image" 0 "docker build -q -t teseladb-x86_64-sde -f scripts/docker/x86_64-sde.Dockerfile" \
  TESELADB_X86_SDE=spr -- teseladb-infer-ops
check "the binaries run under SDE with the chip" 0 "sde -spr unit-a threads=unset float=unset quant=unset args=[]" \
  TESELADB_X86_SDE=spr -- teseladb-infer-ops
check "every binary runs under SDE" 0 "sde -dmr unit-b threads=unset float=unset quant=unset args=[]" \
  TESELADB_X86_SDE=dmr -- teseladb-infer-ops
check "a forced kernel reaches the binaries under SDE" 0 "sde -spr unit-b threads=unset float=unset quant=amx args=[]" \
  TESELADB_X86_SDE=spr TESELADB_INFER_QUANT_KERNEL=amx -- teseladb-infer-ops
check "the arguments reach the binaries under SDE" 0 "sde -spr unit-a threads=2 float=avx512f quant=unset args=[--exact m_to_z::]" \
  TESELADB_X86_SDE=spr RUST_TEST_THREADS=2 TESELADB_INFER_FLOAT_KERNEL=avx512f -- teseladb-infer-ops -- --exact m_to_z::
check "the guest has the set's CPUs" 0 "sde-run chip=spr cpus=4 " TESELADB_X86_SDE=spr TESELADB_X86_CPUS=8-11 \
  -- teseladb-infer-ops
check "the guest has four CPUs without a set" 0 "sde-run chip=spr cpus=4 " TESELADB_X86_SDE=spr -- teseladb-infer-ops
check "the guest shares the repository" 0 "shares=$REPO" TESELADB_X86_SDE=spr -- teseladb-infer-ops
check "the guest shares the targets of linked .tools" 0 "shares=$REPO:$pinned/embed:$pinned/jars" TESELADB_X86_SDE=spr \
  TESELADB_X86_TOOLS="$WORK/tools" -- teseladb-infer
if grep -q '^qemu ' "$WORK/calls"; then
  failed=$((failed + 1)); echo "FAIL a binary ran under qemu-x86_64 with TESELADB_X86_SDE" >&2
else
  passed=$((passed + 1))
fi
# A chip that is not a word of letters and digits stops the script with 2 before it builds or runs anything.
for chip in -spr "spr x" "spr;true" ../spr SPR; do
  : >"$WORK/calls"
  status=0
  env -u RUST_TEST_THREADS -u CARGO_BUILD_JOBS PATH="$WORK/bin:$PATH" CALLS="$WORK/calls" TESELADB_X86_SDE="$chip" \
    "$SCRIPT" teseladb-infer-ops >"$WORK/out" 2>&1 || status=$?
  if [[ $status -eq 2 && ! -s $WORK/calls ]] && grep -q 'TESELADB_X86_SDE' "$WORK/out"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1)); echo "FAIL the wrong chip «${chip}» was not refused (status $status)" >&2
  fi
done
check "without a set there is no cpuset" 0 "cargo jobs=unset " -- teseladb-infer-math
if grep -q 'sde' "$WORK/calls"; then
  failed=$((failed + 1)); echo "FAIL SDE ran without TESELADB_X86_SDE" >&2
else
  passed=$((passed + 1))
fi
if grep -q 'cpuset' "$WORK/calls"; then
  failed=$((failed + 1)); echo "FAIL a cpuset without TESELADB_X86_CPUS" >&2
else
  passed=$((passed + 1))
fi
if grep -q 'qemu plain' "$WORK/calls"; then
  failed=$((failed + 1)); echo "FAIL a plain binary ran as a test" >&2
else
  passed=$((passed + 1))
fi

echo "test_x86_64_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

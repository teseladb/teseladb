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
echo "cargo \$*" >>"\$CALLS"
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
while [[ $# -gt 0 && $1 != teseladb-x86_64-qemu ]]; do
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
chmod +x "$WORK/bin/cargo" "$WORK/bin/docker" "$WORK/bin/qemu-x86_64"

# check <name> <expected status> <expected text in the calls> [env...] [-- script args...]
check() {
  local name=$1 want=$2 text=$3 status=0
  shift 3
  local vars=() args=()
  while [[ $# -gt 0 && $1 != -- ]]; do vars+=("$1"); shift; done
  [[ ${1:-} == -- ]] && { shift; args=("$@"); }
  : >"$WORK/calls"
  env -u RUST_TEST_THREADS -u TESELADB_INFER_FLOAT_KERNEL -u TESELADB_INFER_QUANT_KERNEL PATH="$WORK/bin:$PATH" CALLS="$WORK/calls" ${vars[@]+"${vars[@]}"} \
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
if grep -q 'qemu plain' "$WORK/calls"; then
  failed=$((failed + 1)); echo "FAIL a plain binary ran as a test" >&2
else
  passed=$((passed + 1))
fi

echo "test_x86_64_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

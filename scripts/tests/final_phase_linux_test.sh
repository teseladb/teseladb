#!/usr/bin/env bash
# Tests of scripts/final-phase-linux.sh with docker played by a local stand-in that logs its calls: without the
# volume it stops before any call, the final phase runs in the test image with the checkout and the volume mounted,
# its options go through as given, the caller's FINAL_* and TESELADB_* variables reach it by name, the reports stay
# in the checkout, the cpuset is the caller's and the status of the run is the script's.
#   scripts/tests/final_phase_linux_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

SCRIPT=$PWD/scripts/final-phase-linux.sh
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
passed=0
failed=0

# docker logs each call to $CALLS and ends a `run` with DOCKER_STATUS.
mkdir -p "$WORK/bin"
cat >"$WORK/bin/docker" <<'EOF'
#!/usr/bin/env bash
echo "docker $*" >>"$CALLS"
[[ $1 == run ]] && exit "${DOCKER_STATUS:-0}"
exit 0
EOF
chmod +x "$WORK/bin/docker"

# check <name> <expected status> <expected text in the output or the calls> [env...] [-- args...]
check() {
  local name=$1 want=$2 text=$3 status=0
  shift 3
  local vars=() args=()
  while [[ $# -gt 0 && $1 != -- ]]; do vars+=("$1"); shift; done
  [[ ${1:-} == -- ]] && { shift; args=("$@"); }
  : >"$WORK/calls"
  env PATH="$WORK/bin:$PATH" CALLS="$WORK/calls" ${vars[@]+"${vars[@]}"} "$SCRIPT" ${args[@]+"${args[@]}"} \
    >"$WORK/out" 2>&1 || status=$?
  if [[ $status -eq $want ]] && grep -qF -- "$text" "$WORK/out" "$WORK/calls"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAIL $name: status $status (want $want), no «${text}» in:" >&2
    cat "$WORK/out" "$WORK/calls" >&2
  fi
}

# absent <name> <text that the calls must not have>
absent() {
  if grep -qF -- "$2" "$WORK/calls"; then
    failed=$((failed + 1)); echo "FAIL $1: «$2» in:" >&2; cat "$WORK/calls" >&2
  else
    passed=$((passed + 1))
  fi
}

check "no volume" 2 "set TESELADB_LINUX_VOLUME"
absent "a run without the volume started nothing" "docker run"

check "the final phase in the test image" 0 \
  "teseladb-linux-test:1.98.0-sccache0.20.1 scripts/final-phase.sh --only perf-reference" \
  TESELADB_LINUX_VOLUME=hot -- --only perf-reference
check "the volume holds the build" 0 "-v hot:/target" TESELADB_LINUX_VOLUME=hot
check "the build has its own directory in the volume" 0 "-e CARGO_TARGET_DIR=/target/final-phase" \
  TESELADB_LINUX_VOLUME=hot
check "the checkout is mounted at its own path" 0 "-v $PWD:$PWD -w $PWD" TESELADB_LINUX_VOLUME=hot
check "the reports stay in the checkout" 0 "-e FINAL_REPORTS=$PWD/target/final-phase-linux" \
  TESELADB_LINUX_VOLUME=hot
check "the caller's reports directory wins" 0 "-e FINAL_REPORTS=/elsewhere" \
  TESELADB_LINUX_VOLUME=hot FINAL_REPORTS=/elsewhere
check "a parameter of the plan goes by name" 0 "-e FINAL_PERF_REPEATS " \
  TESELADB_LINUX_VOLUME=hot FINAL_PERF_REPEATS=2
check "a variable of the tests goes by name" 0 "-e TESELADB_FUZZ_SECS " \
  TESELADB_LINUX_VOLUME=hot TESELADB_FUZZ_SECS=5
absent "the script's own variables stay out" "-e TESELADB_LINUX_VOLUME"
check "the container is pinned to the caller's cores" 0 "--cpuset-cpus 2-7" \
  TESELADB_LINUX_VOLUME=hot TESELADB_LINUX_CPUS=2-7
check "without a cpuset the container has every core" 0 "docker run" TESELADB_LINUX_VOLUME=hot
absent "no cpuset was given" "--cpuset-cpus"
check "io_uring and locked memory" 0 "--privileged --ulimit memlock=-1" TESELADB_LINUX_VOLUME=hot
check "another image" 0 " other:1 scripts/final-phase.sh" TESELADB_LINUX_VOLUME=hot TESELADB_LINUX_IMAGE=other:1
check "a failed phase fails the script" 1 "docker run" TESELADB_LINUX_VOLUME=hot DOCKER_STATUS=1
check "a wrong invocation keeps its status" 2 "docker run" TESELADB_LINUX_VOLUME=hot DOCKER_STATUS=2

echo "final-phase-linux: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

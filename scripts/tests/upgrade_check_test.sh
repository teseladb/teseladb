#!/usr/bin/env bash
# Tests of scripts/upgrade-check.sh with docker and scripts/test-linux.sh played by local stand-ins that log their
# calls: an old image given by tag or missing from the engine stops it, and a new image that does not build, because
# scripts/release/local-image.sh refuses (Docker's disk over its limit) or its build fails (a compile error), stops it
# with a status other than 0 and its own message, before the upgrade tool is built or run.
#   scripts/tests/upgrade_check_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

SCRIPT=$PWD/scripts/upgrade-check.sh
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
passed=0
failed=0
OLD_0_2_3=teseladb/teseladb@sha256:fdc343afd9845b97ac682e089cebbdce413b7ba974d8549bf5901f887b312946

# docker logs each call to $CALLS; DOCKER_USE is the use of its disk and MISSING an image the engine lacks.
mkdir -p "$WORK/bin"
cat >"$WORK/bin/docker" <<'EOF'
#!/usr/bin/env bash
echo "docker $*" >>"$CALLS"
case " $* " in
  *" image inspect ${MISSING:-none} "*) exit 1 ;;
  *" df -P /target "*) printf 'Filesystem 1024-blocks Used Available Capacity Mounted\n/dev/vda1 100 50 50 %s%% /target\n' "${DOCKER_USE:-40}" ;;
esac
exit 0
EOF
# test-linux exits with BUILD_STATUS, 101 being cargo's for a compile error.
cat >"$WORK/bin/test-linux" <<'EOF'
#!/usr/bin/env bash
echo "test-linux $*" >>"$CALLS"
[[ ${BUILD_STATUS:-0} -eq 0 ]] || echo "error[E0425]: cannot find value in this scope" >&2
exit "${BUILD_STATUS:-0}"
EOF
# cargo only logs: the upgrade tool must not be built when the new image did not build.
cat >"$WORK/bin/cargo" <<'EOF'
#!/usr/bin/env bash
echo "cargo $*" >>"$CALLS"
exit 1
EOF
chmod +x "$WORK/bin/docker" "$WORK/bin/test-linux" "$WORK/bin/cargo"

# check <name> <expected status> <expected text in the output> [env...]
check() {
  local name=$1 want=$2 text=$3 status=0
  shift 3
  : >"$WORK/calls"
  env PATH="$WORK/bin:$PATH" CALLS="$WORK/calls" LOCAL_IMAGE_TEST_LINUX="$WORK/bin/test-linux" \
    TESELADB_LINUX_VOLUME=hot LOCAL_IMAGE_MIN_FREE_GIB=0 "$@" "$SCRIPT" --scenario embed >"$WORK/out" 2>&1 ||
    status=$?
  if [[ $status -eq $want ]] && grep -qF -- "$text" "$WORK/out"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAIL $name: status $status (want $want), no «${text}» in:" >&2
    cat "$WORK/out" "$WORK/calls" >&2
  fi
}

# no_tool <name>: the upgrade tool was not built.
no_tool() {
  if grep -q '^cargo' "$WORK/calls"; then
    failed=$((failed + 1))
    echo "FAIL $1: the upgrade tool was built" >&2
  else
    passed=$((passed + 1))
  fi
}

check "an old image by tag" 1 "upgrade-check: UPGRADE_OLD_IMAGE=teseladb/teseladb:0.2.3: give it by digest" \
  UPGRADE_OLD_IMAGE=teseladb/teseladb:0.2.3
check "an old image the engine lacks" 1 "upgrade-check: $OLD_0_2_3 is not in the local engine" MISSING="$OLD_0_2_3"
check "a new image given that the engine lacks" 1 "upgrade-check: teseladb/teseladb:given is not in the local engine" \
  UPGRADE_NEW_IMAGE=teseladb/teseladb:given MISSING=teseladb/teseladb:given

check "Docker's disk over its limit" 1 "upgrade-check: the new image teseladb/teseladb:upgrade-local did not build" \
  DOCKER_USE=80
no_tool "Docker's disk over its limit"
check "the refusal's reason kept" 1 "Docker's disk is at 80 %" DOCKER_USE=80

check "a compile error" 1 "upgrade-check: the new image teseladb/teseladb:upgrade-local did not build" BUILD_STATUS=101
no_tool "a compile error"
check "the compiler's error kept" 1 "error[E0425]" BUILD_STATUS=101

echo "upgrade_check_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

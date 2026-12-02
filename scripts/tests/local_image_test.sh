#!/usr/bin/env bash
# Tests of scripts/release/local-image.sh with docker and scripts/test-linux.sh played by local stand-ins that log their
# calls: without the hot volume it stops before building, a full Docker disk stops it before the build, the build goes
# through test-linux.sh --needed with the version, the image is release.Dockerfile over the test image's base under the
# default tag or the one given, and an image that reports another version fails.
#   scripts/tests/local_image_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

SCRIPT=$PWD/scripts/release/local-image.sh
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
passed=0
failed=0

# docker logs each call to $CALLS; DOCKER_USE is the use of its disk and REPORTED what the image says it runs.
mkdir -p "$WORK/bin"
cat >"$WORK/bin/docker" <<'EOF'
#!/usr/bin/env bash
echo "docker $*" >>"$CALLS"
case " $* " in
  *" df -P /target "*) printf 'Filesystem 1024-blocks Used Available Capacity Mounted\n/dev/vda1 100 50 50 %s%% /target\n' "${DOCKER_USE:-40}" ;;
  *" cat "*) printf 'ELF' ;;
  *" --version "*) echo "${REPORTED:-teseladb 0.3.0-dev.0}" ;;
esac
exit 0
EOF
cat >"$WORK/bin/test-linux" <<'EOF'
#!/usr/bin/env bash
echo "test-linux $* volume=$TESELADB_LINUX_VOLUME version=$TESELADB_RELEASE_VERSION" >>"$CALLS"
EOF
chmod +x "$WORK/bin/docker" "$WORK/bin/test-linux"

# check <name> <expected status> <expected text in the output or the calls> [env...] [-- args...]
check() {
  local name=$1 want=$2 text=$3 status=0
  shift 3
  local vars=() args=()
  while [[ $# -gt 0 && $1 != -- ]]; do vars+=("$1"); shift; done
  [[ ${1:-} == -- ]] && { shift; args=("$@"); }
  : >"$WORK/calls"
  env PATH="$WORK/bin:$PATH" CALLS="$WORK/calls" LOCAL_IMAGE_TEST_LINUX="$WORK/bin/test-linux" \
    LOCAL_IMAGE_MIN_FREE_GIB=0 ${vars[@]+"${vars[@]}"} "$SCRIPT" ${args[@]+"${args[@]}"} >"$WORK/out" 2>&1 || status=$?
  if [[ $status -eq $want ]] && grep -qF -- "$text" "$WORK/out" "$WORK/calls"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAIL $name: status $status (want $want), no «${text}» in:" >&2
    cat "$WORK/out" "$WORK/calls" >&2
  fi
}

check "no hot volume" 2 "set TESELADB_LINUX_VOLUME"
if grep -q '^test-linux' "$WORK/calls"; then
  failed=$((failed + 1)); echo "FAIL a run without the volume built" >&2
else
  passed=$((passed + 1))
fi

check "a full Docker disk" 1 "Docker's disk is at 80 %" TESELADB_LINUX_VOLUME=hot DOCKER_USE=80
if grep -q '^test-linux' "$WORK/calls"; then
  failed=$((failed + 1)); echo "FAIL a full Docker disk still built" >&2
else
  passed=$((passed + 1))
fi

check "the build on the hot volume with the version" 0 "test-linux --needed volume=hot version=0.3.0-dev.0" \
  TESELADB_LINUX_VOLUME=hot
check "the binary read from the volume" 0 \
  "docker run --rm -v hot:/target teseladb-linux-test:1.98.0-sccache0.20.1 cat /target/test-linux/" TESELADB_LINUX_VOLUME=hot
check "the release Dockerfile over the test image's base" 0 \
  "--build-arg BASE=ubuntu:24.04 -f docker/release.Dockerfile -t teseladb/teseladb:sql-local" TESELADB_LINUX_VOLUME=hot
check "a tag given" 0 "-t teseladb/teseladb:other" TESELADB_LINUX_VOLUME=hot -- teseladb/teseladb:other
check "a version given" 0 "version=0.3.0-dev.7" TESELADB_LINUX_VOLUME=hot TESELADB_RELEASE_VERSION=0.3.0-dev.7 \
  REPORTED="teseladb 0.3.0-dev.7"
check "an image that reports another version" 1 "reports «teseladb 0.2.2»" TESELADB_LINUX_VOLUME=hot \
  REPORTED="teseladb 0.2.2"

echo "local_image_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

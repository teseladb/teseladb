#!/usr/bin/env bash
# Tests of scripts/check-engine.sh (023 FR-001, T002; 025 FR-084) on throwaway repositories: the engine's crate is the
# one of the commit in scripts/engine-import.txt, except new tests under tests/ and benches/.
#   scripts/tests/check_engine_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

SCRIPT=$PWD/scripts/check-engine.sh
WORK=$(mktemp -d)
trap 'find "$WORK" -depth -delete' EXIT
passed=0
failed=0

# A repository whose engine crate has a core file, another source file, a test and a bench, committed and pinned.
fixture() {
  local dir=$WORK/$1 engine
  engine=$dir/crates/teseladb-engine
  mkdir -p "$dir/scripts" "$engine/src/engine/core" "$engine/src/engine/net" "$engine/tests" "$engine/benches"
  cp "$SCRIPT" "$dir/scripts/check-engine.sh"
  printf 'pub fn reactor() {}\n' > "$engine/src/engine/core/reactor.rs"
  printf 'pub fn tcp() {}\n' > "$engine/src/engine/net/tcp.rs"
  printf '#[test]\nfn t() {}\n' > "$engine/tests/old.rs"
  printf 'fn main() {}\n' > "$engine/benches/old.rs"
  printf 'other\n' > "$dir/scripts/other.txt"
  git -C "$dir" init -q
  git -C "$dir" add -A
  git -C "$dir" -c user.name=t -c user.email=t@t commit -q -m engine
  printf '%s 2026-11-29\n' "$(git -C "$dir" rev-parse HEAD)" > "$dir/scripts/engine-import.txt"
  echo "$dir"
}
expect() { # NAME DIR CODE PATTERN
  local name=$1 dir=$2 code=$3 pattern=$4 out rc=0
  out=$("$dir/scripts/check-engine.sh" 2>&1) || rc=$?
  if [[ $rc -eq $code ]] && grep -Eq -- "$pattern" <<<"$out"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: $name (exit $rc, expected $code; /$pattern/ in output)"
    echo "  | ${out//$'\n'/$'\n'  | }"
  fi
}
engine() { echo "$1/crates/teseladb-engine"; }

d=$(fixture clean)
expect "the engine of the pinned commit" "$d" 0 "^check-engine: OK$"

d=$(fixture outside)
printf 'changed\n' > "$d/scripts/other.txt"
expect "a change outside the engine does not count" "$d" 0 "^check-engine: OK$"

d=$(fixture core)
printf 'pub fn reactor() { let _ = 1; }\n' > "$(engine "$d")/src/engine/core/reactor.rs"
expect "a changed file of the core" "$d" 1 "crates/teseladb-engine/src/engine/core/reactor.rs: differs from"

d=$(fixture source)
printf 'pub fn tcp() { }\n' > "$(engine "$d")/src/engine/net/tcp.rs"
expect "a changed source file outside the core" "$d" 1 "crates/teseladb-engine/src/engine/net/tcp.rs: differs from"

d=$(fixture committed)
printf 'pub fn tcp() { }\n' > "$(engine "$d")/src/engine/net/tcp.rs"
git -C "$d" -c user.name=t -c user.email=t@t commit -q -am later
expect "a change already committed after the pin" "$d" 1 "crates/teseladb-engine/src/engine/net/tcp.rs: differs from"

d=$(fixture removed)
rm "$(engine "$d")/src/engine/net/tcp.rs"
expect "a removed file" "$d" 1 "crates/teseladb-engine/src/engine/net/tcp.rs: differs from"

d=$(fixture new-source)
printf 'pub fn x() {}\n' > "$(engine "$d")/src/engine/net/extra.rs"
expect "a new source file" "$d" 1 "crates/teseladb-engine/src/engine/net/extra.rs: not in"

d=$(fixture new-test)
printf '#[test]\nfn n() {}\n' > "$(engine "$d")/tests/new.rs"
printf 'fn main() {}\n' > "$(engine "$d")/benches/new.rs"
expect "new tests and benches are admitted" "$d" 0 "^check-engine: OK$"

d=$(fixture old-test)
printf '#[test]\nfn t() { assert!(true) }\n' > "$(engine "$d")/tests/old.rs"
expect "an existing test that changes" "$d" 1 "crates/teseladb-engine/tests/old.rs: differs from"

d=$(fixture no-pin)
rm "$d/scripts/engine-import.txt"
expect "without the pinned commit" "$d" 2 "scripts/engine-import.txt"

d=$(fixture bad-pin)
printf '0123456789abcdef0123456789abcdef01234567 2026-11-29\n' > "$d/scripts/engine-import.txt"
expect "a pin that is not a commit of the repository" "$d" 2 "is not a commit"

echo "check_engine_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

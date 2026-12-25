#!/usr/bin/env bash
# Tests of scripts/check-sql-import.sh (025 FR-002) on throwaway repositories: every source file of a crate that holds
# brought code is on the list, every file on the list exists, and a new test needs no line.
#   scripts/tests/check_sql_import_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

SCRIPT=$PWD/scripts/check-sql-import.sh
WORK=$(mktemp -d)
trap 'find "$WORK" -depth -delete' EXIT
passed=0
failed=0

# A repository with one brought crate of two source files, both on the list, and the pins of the three sources.
fixture() {
  local dir=$WORK/$1
  mkdir -p "$dir/scripts" "$dir/crates/teseladb-sqlplan/src/expr" "$dir/crates/teseladb-sqlplan/tests" \
    "$dir/crates/teseladb-sqlwire/src"
  cp "$SCRIPT" "$dir/scripts/check-sql-import.sh"
  printf 'pub mod expr;\n' > "$dir/crates/teseladb-sqlplan/src/lib.rs"
  printf 'pub fn f() {}\n' > "$dir/crates/teseladb-sqlplan/src/expr/mod.rs"
  printf 'pub fn own() {}\n' > "$dir/crates/teseladb-sqlwire/src/lib.rs"
  printf 'brought\tcrates/teseladb-sqlplan/src/lib.rs\nbrought\tcrates/teseladb-sqlplan/src/expr/mod.rs\n' \
    > "$dir/scripts/sql-import-files.txt"
  printf 'plan 0123456789abcdef0123456789abcdef01234567 1.0.0\n' > "$dir/scripts/sql-import.txt"
  echo "$dir"
}
expect() { # NAME DIR CODE PATTERN
  local name=$1 dir=$2 code=$3 pattern=$4 out rc=0
  out=$("$dir/scripts/check-sql-import.sh" 2>&1) || rc=$?
  if [[ $rc -eq $code ]] && grep -Eq -- "$pattern" <<<"$out"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: $name (exit $rc, expected $code; /$pattern/ in output)"
    echo "  | ${out//$'\n'/$'\n'  | }"
  fi
}

d=$(fixture clean)
expect "every source file on the list" "$d" 0 "^check-sql-import: OK$"

d=$(fixture unlisted)
printf 'pub fn g() {}\n' > "$d/crates/teseladb-sqlplan/src/extra.rs"
expect "a source file of a brought crate off the list" "$d" 1 "crates/teseladb-sqlplan/src/extra.rs: not on the list"

d=$(fixture missing)
printf 'brought\tcrates/teseladb-sqlplan/src/gone.rs\n' >> "$d/scripts/sql-import-files.txt"
expect "a line of a file that is not there" "$d" 1 "crates/teseladb-sqlplan/src/gone.rs: on the list and not in the repository"

d=$(fixture test)
printf '#[test]\nfn t() {}\n' > "$d/crates/teseladb-sqlplan/tests/new.rs"
expect "a new test needs no line" "$d" 0 "^check-sql-import: OK$"

d=$(fixture own)
printf 'pub fn h() {}\n' > "$d/crates/teseladb-sqlplan/src/glue.rs"
printf 'own\tcrates/teseladb-sqlplan/src/glue.rs\n' >> "$d/scripts/sql-import-files.txt"
expect "a file of its own inside a brought crate says so" "$d" 0 "^check-sql-import: OK$"

d=$(fixture kind)
printf 'copied\tcrates/teseladb-sqlplan/src/lib.rs\n' > "$d/scripts/sql-import-files.txt"
expect "a line of an unknown kind" "$d" 1 "sql-import-files.txt:1: 'copied'"

d=$(fixture pin)
printf 'plan 0123 1.0.0\n' > "$d/scripts/sql-import.txt"
expect "a pin that is not a commit" "$d" 1 "sql-import.txt:1: "

d=$(fixture other)
printf 'pub fn i() {}\n' > "$d/crates/teseladb-sqlwire/src/more.rs"
expect "a crate of its own is not listed" "$d" 0 "^check-sql-import: OK$"

echo "check_sql_import_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

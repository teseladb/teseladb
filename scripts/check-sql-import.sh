#!/usr/bin/env bash
# The code the native SQL brings is accounted for, file by file (025 FR-002).
#
# Every source file of a crate that holds brought code has a line in scripts/sql-import-files.txt, `brought` or
# `own` and its path, and every line names a file that is there. A new test under `tests/` needs no line. The
# versions the code was brought at are the commits of scripts/sql-import.txt, one line `<source> <commit> <version>`.
# Where each brought file comes from is in the inventory of the specification.
#   scripts/check-sql-import.sh
# Bash 3.2 (macOS) or later.
set -euo pipefail
cd "$(dirname "$0")/.."

# The crates with brought code. The other crates of the native SQL are written here from scratch.
BROUGHT_CRATES=(teseladb-sqlparse teseladb-sqlparse-derive teseladb-sqlplan teseladb-columns teseladb-sqlfn teseladb-sqlexec teseladb-parquet)
LIST=scripts/sql-import-files.txt
PINS=scripts/sql-import.txt

fail=0
finding() {
  echo "check-sql-import: $*" >&2
  fail=1
}

listed=$(mktemp)
trap 'rm -f "$listed"' EXIT
number=0
while IFS=$'\t' read -r kind path || [[ -n $kind ]]; do
  number=$((number + 1))
  [[ -z $kind || $kind == \#* ]] && continue
  case $kind in
    brought | own) ;;
    *) finding "$LIST:$number: '$kind' is neither brought nor own"; continue ;;
  esac
  [[ -f $path ]] || finding "$path: on the list and not in the repository"
  printf '%s\n' "$path" >> "$listed"
done < "$LIST"

for crate in "${BROUGHT_CRATES[@]}"; do
  [[ -d crates/$crate/src ]] || continue
  while IFS= read -r file; do
    grep -Fxq -- "$file" "$listed" || finding "$file: not on the list"
  done < <(find "crates/$crate/src" -type f -name '*.rs' | sort)
done

number=0
while read -r source commit version || [[ -n $source ]]; do
  number=$((number + 1))
  [[ -z $source || $source == \#* ]] && continue
  [[ $commit =~ ^[0-9a-f]{40}$ && -n $version ]] || finding "$PINS:$number: '$source' has no commit of 40 digits and a version"
done < "$PINS"

[[ $fail -eq 0 ]] || exit 1
echo "check-sql-import: OK"

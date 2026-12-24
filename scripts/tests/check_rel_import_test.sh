#!/usr/bin/env bash
# Test of scripts/check-rel-import.sh (027 FR-005): a right list passes and each mistake is told.
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
mkdir -p "$work/specs/028-a" "$work/specs/029-b"
header=$'origin\tdestination\tstate\treason'
list() { printf '%s\n' "$header" "$@"; }
run() { TESELADB_SPECS="$work" bash scripts/check-rel-import.sh "$@" 2>&1; }
expect_fail() {
  local wanted=$1 out
  shift
  if out=$(run "$@"); then echo "it passed: $wanted" >&2; exit 1; fi
  grep -qF "$wanted" <<<"$out" || { echo "no '$wanted' in: $out" >&2; exit 1; }
}
list $'a.c\tCargo.toml\ttranslated\t' $'b.c\t\tpending\t' >"$work/specs/028-a/import.tsv"
list $'c.c\t\tdropped\tnot needed' >"$work/specs/029-b/import.tsv"
[[ $(run) == "check-rel-import: 1 translated, 1 dropped, 1 pending" ]]
expect_fail "b.c is pending" --final
list $'a.c\t\tdropped\t' >"$work/specs/029-b/import.tsv"
expect_fail "a.c is also in"
expect_fail "dropped without a reason"
list $'d.c\tnowhere.rs\ttranslated\t' >"$work/specs/029-b/import.tsv"
expect_fail "has no destination"
list $'d.c\t\tdone\t' >"$work/specs/029-b/import.tsv"
expect_fail "unknown state done"
echo "check_rel_import_test: OK"

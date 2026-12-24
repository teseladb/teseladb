#!/usr/bin/env bash
# Checks the import lists of the relational layer against the code (027 FR-005, SC-002): `import.tsv` of each specification
# says what became of each file of the reference. A translated file has its destination, a dropped one its reason, and no
# file is in two lists.
#   scripts/check-rel-import.sh [--final]
# With --final no file can be pending. TESELADB_SPECS is the checkout of the specifications.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=scripts/specs-dir.sh
source scripts/specs-dir.sh
specs=$(specs_dir)
shopt -s nullglob
lists=("$specs"/specs/0[23]*/import.tsv)
[[ ${#lists[@]} -gt 0 ]] || { echo "check-rel-import: no import.tsv under $specs/specs" >&2; exit 1; }
awk -F'\t' -v final="${1:-}" '
  function bad(text) { print "check-rel-import: " FILENAME ":" FNR ": " text; failed = 1 }
  FNR == 1 { if ($0 != "origin\tdestination\tstate\treason") bad("wrong header"); next }
  !NF { next }
  {
    if ($1 in seen) bad($1 " is also in " seen[$1])
    seen[$1] = FILENAME
    if ($3 == "translated") {
      if ($2 == "" || system("test -e \"" $2 "\"") != 0) bad($1 " has no destination: " $2)
    } else if ($3 == "dropped") {
      if ($4 == "") bad($1 " is dropped without a reason")
    } else if ($3 == "pending") {
      if (final == "--final") bad($1 " is pending")
    } else bad("unknown state " $3)
    states[$3]++
  }
  END {
    printf "check-rel-import: %d translated, %d dropped, %d pending\n", states["translated"], states["dropped"], states["pending"]
    exit failed
  }' "${lists[@]}"

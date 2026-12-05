#!/usr/bin/env bash
# The check that scripts/check-embed-import.sh and scripts/check-runtime-import.sh run (026 FR-006, FR-129, D-231):
# the code brought into or translated for the crates of the embeddings is accounted for, file by file.
#
# The list in scripts/ holds one path per line (`#` starts a comment) of a file whose code comes from elsewhere. Each
# file on the list must be there and carry its origin header within its first ten lines,
#   // Origin: <SHA-256 of the original file, 64 hexadecimal digits>
# and the inventory of the specification (specs/026-incrustaciones/import/<inventory> in teseladb-specs) must hold a
# row with that SHA-256 in its sha256 column: the row says where the file comes from, its licence and its treatment.
# A file translated from several originals carries one origin line per original, and every origin line of the file,
# wherever it is, must be a SHA-256 with its row. The header names the original by its digest alone, so the code
# repository holds no other product's name (D-170). A source file of the crates with an origin header must be on the
# list. An empty list needs no inventory.
#
# teseladb-specs is the repository that TESELADB_SPECS names, or the one beside this repository or beside the parent
# of its worktree (scripts/specs-dir.sh).
#   scripts/import-origin.sh <label> <list> <inventory> <crate>...
# Bash 3.2 (macOS) or later.
set -euo pipefail
cd "$(dirname "$0")/.."

[[ $# -ge 4 ]] || { echo "usage: scripts/import-origin.sh <label> <list> <inventory> <crate>..." >&2; exit 2; }
LABEL=$1 LIST=$2 INVENTORY=$3
shift 3
HEADER_LINES=10
ORIGIN_RE='^// Origin: [0-9a-f]{64}$'

fail=0
finding() {
  echo "$LABEL: $*" >&2
  fail=1
}

# shellcheck source=scripts/specs-dir.sh
. scripts/specs-dir.sh

# The SHA-256 of the origin header of a file, or nothing.
origin_of() {
  head -n "$HEADER_LINES" "$1" | grep -E "$ORIGIN_RE" | head -n 1 | sed 's|^// Origin: ||' || true
}

[[ -f $LIST ]] || { finding "$LIST is missing: it lists the brought files"; exit 1; }
listed=()
while IFS= read -r path || [[ -n $path ]]; do
  [[ -z $path || $path == \#* ]] && continue
  listed+=("$path")
done < "$LIST"

table=$(specs_dir)/specs/026-incrustaciones/import/$INVENTORY
for path in ${listed[@]+"${listed[@]}"}; do
  if [[ ! -f $path ]]; then
    finding "$path: on the list and not in the repository"
    continue
  fi
  digest=$(origin_of "$path")
  if [[ -z $digest ]]; then
    finding "$path: no origin header (// Origin: <SHA-256 of the original file>) in its first $HEADER_LINES lines"
    continue
  fi
  if [[ ! -f $table ]]; then
    finding "$table: no such inventory, and $path names its origin there"
    continue
  fi
  while IFS= read -r line; do
    if [[ ! $line =~ $ORIGIN_RE ]]; then
      finding "$path: origin line '$line' is not a SHA-256"
      continue
    fi
    digest=${line#// Origin: }
    awk -F'\t' -v d="$digest" '
      NR == 1 { for (i = 1; i <= NF; i++) if ($i == "sha256") col = i; next }
      col && $col == d { found = 1 }
      END { exit !found }' "$table" || finding "$path: $digest has no row in $table"
  done < <(grep '^// Origin:' "$path")
done

for crate in "$@"; do
  [[ -d crates/$crate/src ]] || continue
  while IFS= read -r file; do
    head -n "$HEADER_LINES" "$file" | grep -q '^// Origin:' || continue
    for path in ${listed[@]+"${listed[@]}"}; do
      [[ $path == "$file" ]] && continue 2
    done
    finding "$file: has an origin header and is not on the list $LIST"
  done < <(find "crates/$crate/src" -type f -name '*.rs' | sort)
done

[[ $fail -eq 0 ]] || exit 1
echo "$LABEL: OK"

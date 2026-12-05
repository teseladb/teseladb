#!/usr/bin/env bash
# Tests of scripts/check-embed-import.sh (026 FR-006, T043) and scripts/check-runtime-import.sh (026 FR-129, T051) on
# throwaway repositories with a specifications repository beside them: an empty list passes, also with no inventory; a
# file on the list needs to be there, to carry its origin header and to have its row in the inventory; a file of the
# crates with an origin header needs to be on the list.
#   scripts/tests/check_import_origin_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

WORK=$(mktemp -d)
trap 'find "$WORK" -depth -delete' EXIT
passed=0
failed=0
HASH=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
OTHER=fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210

# A repository with the crate of the check and an empty list, beside a specifications repository with no inventory.
#   fixture <name> <script> <list> <crate>
fixture() {
  local dir=$WORK/$1/teseladb
  mkdir -p "$dir/scripts" "$dir/crates/$4/src" "$WORK/$1/teseladb-specs/specs/026-incrustaciones"
  cp "scripts/$2" scripts/import-origin.sh scripts/specs-dir.sh "$dir/scripts/"
  printf '# The files brought into the crates, one path per line.\n' > "$dir/scripts/$3"
  printf '//! The crate.\npub mod kernel;\n' > "$dir/crates/$4/src/lib.rs"
  printf 'pub fn f() {}\n' > "$dir/crates/$4/src/kernel.rs"
  echo "$dir"
}
inventory() { # <dir> <tsv> <row>...: writes the inventory of the specification, each row's fields split by spaces
  local tsv=$1/../teseladb-specs/specs/026-incrustaciones/import/$2
  shift 2
  mkdir -p "$(dirname "$tsv")"
  printf 'path\tbytes\tsha256\tlicence\ttarget\ttreatment\n' > "$tsv"
  printf '%s\n' "$@" | tr ' ' '\t' >> "$tsv"
}
expect() { # <name> <dir> <script> <code> <pattern> [<variable>=<value>...]
  local name=$1 dir=$2 script=$3 code=$4 pattern=$5 out rc=0
  shift 5
  out=$(env -u TESELADB_SPECS "$@" "$dir/scripts/$script" 2>&1) || rc=$?
  if [[ $rc -eq $code ]] && grep -Eq -- "$pattern" <<<"$out"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: $name (exit $rc, expected $code; /$pattern/ in output)"
    echo "  | ${out//$'\n'/$'\n'  | }"
  fi
}

for case in "check-embed-import.sh|embed-import.txt|files.tsv|teseladb-embed|check-embed-import" \
  "check-runtime-import.sh|runtime-import.txt|runtime-files.tsv|teseladb-infer-math|check-runtime-import"; do
  IFS='|' read -r script list tsv crate label <<<"$case"
  file=crates/$crate/src/kernel.rs
  header="// SPDX-License-Identifier: MIT"$'\n'"// Origin: $HASH"$'\n'

  d=$(fixture "$label-empty" "$script" "$list" "$crate")
  expect "$script: an empty list with no inventory" "$d" "$script" 0 "^$label: OK$"

  d=$(fixture "$label-listed" "$script" "$list" "$crate")
  printf '%s%s' "$header" 'pub fn f() {}' > "$d/$file"
  printf '%s\n' "$file" >> "$d/scripts/$list"
  inventory "$d" "$tsv" "core/kernel.cc 120 $HASH MIT $crate translated"
  expect "$script: a listed file with its header and its row" "$d" "$script" 0 "^$label: OK$"

  d=$(fixture "$label-no-header" "$script" "$list" "$crate")
  printf '%s\n' "$file" >> "$d/scripts/$list"
  inventory "$d" "$tsv" "core/kernel.cc 120 $HASH MIT $crate translated"
  expect "$script: a listed file without its origin header" "$d" "$script" 1 "^$label: $file: no origin header"

  d=$(fixture "$label-no-row" "$script" "$list" "$crate")
  printf '%s%s' "$header" 'pub fn f() {}' > "$d/$file"
  printf '%s\n' "$file" >> "$d/scripts/$list"
  inventory "$d" "$tsv" "core/other.cc 120 $OTHER MIT $crate translated"
  expect "$script: a listed file without its row in the inventory" "$d" "$script" 1 \
    "^$label: $file: $HASH has no row in .*import/$tsv"

  d=$(fixture "$label-no-inventory" "$script" "$list" "$crate")
  printf '%s%s' "$header" 'pub fn f() {}' > "$d/$file"
  printf '%s\n' "$file" >> "$d/scripts/$list"
  expect "$script: a listed file with no inventory" "$d" "$script" 1 "^$label: .*import/$tsv: no such inventory"

  d=$(fixture "$label-missing" "$script" "$list" "$crate")
  printf '%s\n' "crates/$crate/src/gone.rs" >> "$d/scripts/$list"
  expect "$script: a listed file that is not there" "$d" "$script" 1 \
    "^$label: crates/$crate/src/gone.rs: on the list and not in the repository"

  d=$(fixture "$label-unlisted" "$script" "$list" "$crate")
  printf '%s%s' "$header" 'pub fn f() {}' > "$d/$file"
  expect "$script: a file with an origin header off the list" "$d" "$script" 1 "^$label: $file: has an origin header and is not on the list"

  d=$(fixture "$label-short-hash" "$script" "$list" "$crate")
  printf '// Origin: 0123abcd\npub fn f() {}\n' > "$d/$file"
  printf '%s\n' "$file" >> "$d/scripts/$list"
  inventory "$d" "$tsv" "core/kernel.cc 120 0123abcd MIT $crate translated"
  expect "$script: an origin that is not a SHA-256" "$d" "$script" 1 "^$label: $file: no origin header"

  # A file translated from several originals carries one origin line per original: every one needs its row.
  d=$(fixture "$label-second-unknown" "$script" "$list" "$crate")
  printf '%s// Origin: %s\n%s' "$header" "$OTHER" 'pub fn f() {}' > "$d/$file"
  printf '%s\n' "$file" >> "$d/scripts/$list"
  inventory "$d" "$tsv" "core/kernel.cc 120 $HASH MIT $crate translated"
  expect "$script: a second origin without its row in the inventory" "$d" "$script" 1 \
    "^$label: $file: $OTHER has no row in .*import/$tsv"

  d=$(fixture "$label-second-both" "$script" "$list" "$crate")
  printf '%s// Origin: %s\n%s' "$header" "$OTHER" 'pub fn f() {}' > "$d/$file"
  printf '%s\n' "$file" >> "$d/scripts/$list"
  inventory "$d" "$tsv" "core/kernel.cc 120 $HASH MIT $crate translated" "core/other.cc 80 $OTHER MIT $crate translated"
  expect "$script: two origins, each with its row" "$d" "$script" 0 "^$label: OK$"

  d=$(fixture "$label-second-malformed" "$script" "$list" "$crate")
  printf '%s// Origin: %s\n%s' "$header" "${OTHER:1}" 'pub fn f() {}' > "$d/$file"
  printf '%s\n' "$file" >> "$d/scripts/$list"
  inventory "$d" "$tsv" "core/kernel.cc 120 $HASH MIT $crate translated"
  expect "$script: a second origin that is not a SHA-256" "$d" "$script" 1 \
    "^$label: $file: origin line '// Origin: ${OTHER:1}' is not a SHA-256"

  d=$(fixture "$label-late" "$script" "$list" "$crate")
  printf '%s%s\n// Origin: %s\n' "$header" 'pub fn f() {}' "$OTHER" > "$d/$file"
  printf '%s\n' "$file" >> "$d/scripts/$list"
  inventory "$d" "$tsv" "core/kernel.cc 120 $HASH MIT $crate translated"
  expect "$script: an origin further down the file without its row" "$d" "$script" 1 \
    "^$label: $file: $OTHER has no row in .*import/$tsv"

  # The digest is looked up in the sha256 column: the same digits in another field are not the original's row.
  d=$(fixture "$label-other-column" "$script" "$list" "$crate")
  printf '%s%s' "$header" 'pub fn f() {}' > "$d/$file"
  printf '%s\n' "$file" >> "$d/scripts/$list"
  inventory "$d" "$tsv" "core/kernel.cc 120 $OTHER MIT $HASH translated"
  expect "$script: the digest only in a field other than sha256" "$d" "$script" 1 \
    "^$label: $file: $HASH has no row in .*import/$tsv"

  d=$(fixture "$label-elsewhere" "$script" "$list" "$crate")
  mkdir -p "$WORK/$label-specs/specs/026-incrustaciones/import"
  printf 'path\tsha256\ncore/kernel.cc\t%s\n' "$HASH" > "$WORK/$label-specs/specs/026-incrustaciones/import/$tsv"
  printf '%s%s' "$header" 'pub fn f() {}' > "$d/$file"
  printf '%s\n' "$file" >> "$d/scripts/$list"
  expect "$script: the specifications repository that TESELADB_SPECS names" "$d" "$script" 0 "^$label: OK$" \
    TESELADB_SPECS="$WORK/$label-specs"
done

# Each check reads its own crates: an origin header in another crate is not its finding.
d=$(fixture cross check-embed-import.sh embed-import.txt teseladb-infer)
printf '// Origin: %s\npub fn f() {}\n' "$HASH" > "$d/crates/teseladb-infer/src/kernel.rs"
expect "check-embed-import.sh: another crate's header" "$d" check-embed-import.sh 0 "^check-embed-import: OK$"
for crate in teseladb-infer teseladb-infer-ops; do
  d=$(fixture "runtime-$crate" check-runtime-import.sh runtime-import.txt "$crate")
  printf '// Origin: %s\npub fn f() {}\n' "$HASH" > "$d/crates/$crate/src/kernel.rs"
  expect "check-runtime-import.sh: a header in $crate off the list" "$d" check-runtime-import.sh 1 \
    "^check-runtime-import: crates/$crate/src/kernel.rs: has an origin header and is not on the list"
done

echo "check_import_origin_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

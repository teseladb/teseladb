#!/usr/bin/env bash
# The engine's crate is the one of the commit pinned in scripts/engine-import.txt (023 FR-001, 025 FR-084).
#
# scripts/engine-import.txt holds one line, `<commit> <date>`: the last state of crates/teseladb-engine that the owner
# accepted (the import, then each authorized change of 023 FR-050, which moves the pin in the same change). Every
# file of the crate, committed or not, must be the one of that commit; a removed file fails too. The only files
# admitted are new tests under tests/ and benches/ (023 FR-040). The script names every file that differs and exits
# 1; it exits 2 when the pin is missing or is not a commit of the repository.
#   scripts/check-engine.sh
# Bash 3.2 (macOS) or later.
set -euo pipefail
cd "$(dirname "$0")/.."

CRATE=crates/teseladb-engine
PIN_FILE=scripts/engine-import.txt

if [[ ! -f $PIN_FILE ]]; then
  echo "check-engine: $PIN_FILE is missing: it pins the engine's commit" >&2
  exit 2
fi
read -r pin _ < "$PIN_FILE" || true
if [[ -z ${pin:-} ]] || ! git rev-parse -q --verify "$pin^{commit}" > /dev/null; then
  echo "check-engine: ${pin:-<empty>} in $PIN_FILE is not a commit of this repository" >&2
  exit 2
fi

fail=0
# Tracked files that differ from the pin, in the work tree (committed or not), added files included.
while IFS=$'\t' read -r status path; do
  [[ -z $status ]] && continue
  case $status in
    A)
      case $path in
        "$CRATE"/tests/* | "$CRATE"/benches/*) continue ;;
      esac
      echo "check-engine: $path: not in the engine of $pin" >&2
      ;;
    *) echo "check-engine: $path: differs from the engine of $pin" >&2 ;;
  esac
  fail=1
done < <(git diff --no-renames --name-status "$pin" -- "$CRATE")
# Files git does not track yet.
while IFS= read -r path; do
  [[ -z $path ]] && continue
  case $path in
    "$CRATE"/tests/* | "$CRATE"/benches/*) continue ;;
  esac
  echo "check-engine: $path: not in the engine of $pin" >&2
  fail=1
done < <(git ls-files --others --exclude-standard -- "$CRATE")

if [[ $fail -ne 0 ]]; then
  exit 1
fi
echo "check-engine: OK"

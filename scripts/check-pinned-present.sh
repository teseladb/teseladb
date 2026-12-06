#!/usr/bin/env bash
# Checks that every file of a pinned list is in its destination with its SHA-256 (026 T028, T053). A list marked
# `# local <how it is produced>` is skipped by scripts/fetch-pinned.sh while its files have not been made, which is
# right for a build but not for the close of a phase: the close needs the files themselves. This check fails, naming
# each file that is missing or holds other bytes and how the list's files are produced.
#   scripts/check-pinned-present.sh scripts/embed-exported.sha256
#   TESELADB_FETCH_DIR=/dir scripts/check-pinned-present.sh <list>   another destination (tests)
# Exit 0 when every file is there, 1 when one is missing or differs, 2 for a wrong invocation or a list without
# `# dest` or without file lines.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [[ $# -ne 1 || ! -f $1 ]]; then
  echo "usage: scripts/check-pinned-present.sh <list>" >&2
  exit 2
fi
LIST=$1
DEST=$(sed -nE 's/^# dest (.+)$/\1/p' "$LIST")
LOCAL=$(sed -nE 's/^# local (.+)$/\1/p' "$LIST")
if [[ -z $DEST ]]; then
  echo "check-pinned-present: $LIST has no '# dest <directory>' line" >&2
  exit 2
fi
DEST=${TESELADB_FETCH_DIR:-$ROOT/$DEST}

sha_of() {
  shasum -a 256 "$1" | cut -d' ' -f1
}

files=0 bad=0
while read -r sha name; do
  [[ -z $sha || $sha == \#* ]] && continue
  files=$((files + 1))
  file=$DEST/$name
  if [[ ! -f $file ]]; then
    echo "check-pinned-present: $file is not there" >&2
    bad=$((bad + 1))
  elif [[ $(sha_of "$file") != "$sha" ]]; then
    echo "check-pinned-present: $file does not have the SHA-256 of $LIST ($sha)" >&2
    bad=$((bad + 1))
  fi
done <"$LIST"

if [[ $files -eq 0 ]]; then
  echo "check-pinned-present: $LIST has no file lines" >&2
  exit 2
fi
if [[ $bad -gt 0 ]]; then
  echo "check-pinned-present: $bad of $files files of $LIST are missing or differ" >&2
  if [[ -n $LOCAL ]]; then
    echo "check-pinned-present: they are produced on this machine ($LOCAL); produce them, then run" \
      "scripts/fetch-pinned.sh $LIST" >&2
  else
    echo "check-pinned-present: run scripts/fetch-pinned.sh $LIST" >&2
  fi
  exit 1
fi
echo "check-pinned-present: the $files files of $LIST are in $DEST"

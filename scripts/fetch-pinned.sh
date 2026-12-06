#!/usr/bin/env bash
# Downloads the files of a pinned list into .tools/ (ignored by git), each checked against its
# SHA-256: test data and source data that the repository does not copy (decisions D-042, D-043).
# A list has a `# source <base URL>` line, a `# dest <directory under the repository>` line and one
# `<sha256>  <path>` line per file; a file is fetched from `<source>/<path>` into `<dest>/<path>`.
# Optional `# mirror <base URL>` lines name other places with the same files, tried in order when
# the source does not answer or serves other bytes; every copy is held to the same SHA-256. Each
# download is retried (TESELADB_FETCH_RETRIES times, 4 by default) before moving on. The files
# are fetched TESELADB_FETCH_JOBS at a time (8 by default): a list of a thousand small files
# otherwise spends its time waiting on one connection after another.
# A file already there with the right SHA-256 is not downloaded again; one that does not match is
# never left in place. Prints the destination directory. A failure names the files and places it
# tried, a file:// place that does not exist, and how many files were not fetched.
# A `# local <how it is produced>` line marks a list whose files are made on this machine: it says
# so and is skipped when it has no source or its source directory is not there yet.
#   scripts/fetch-pinned.sh scripts/unicode-cldr.sha256
#   TESELADB_FETCH_URL=file:///dir scripts/fetch-pinned.sh <list>   another source (tests)
#   TESELADB_FETCH_DIR=/dir scripts/fetch-pinned.sh <list>          another destination (tests)
#   TESELADB_COMPAT_DIR=/dir scripts/fetch-pinned.sh scripts/runtime-origin.sha256
#                                         a teseladb-compat checkout that is not beside the repository
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [[ $# -ne 1 || ! -f $1 ]]; then
  echo "usage: scripts/fetch-pinned.sh <list>" >&2
  exit 2
fi
LIST=$1
if [[ ! -s $LIST ]]; then
  echo "fetch-pinned: $LIST is empty" >&2
  exit 2
fi
SOURCE=$(sed -nE 's/^# source (.+)$/\1/p' "$LIST")
DEST=$(sed -nE 's/^# dest (.+)$/\1/p' "$LIST")
# `# local <how it is produced>` marks a list whose files are made on this machine (by a test, or by a tool of the
# teseladb-compat checkout) rather than downloaded: with no source there is nothing to fetch, and a source directory
# not made yet is skipped instead of failing.
LOCAL=$(sed -nE 's/^# local (.+)$/\1/p' "$LIST")
if [[ -n $LOCAL ]]; then
  echo "fetch-pinned: $LIST is produced locally, not downloaded: $LOCAL" >&2
  if [[ -z $SOURCE ]]; then
    echo "fetch-pinned: $LIST has no source; skipped" >&2
    exit 0
  fi
fi
missing=()
[[ -z $SOURCE ]] && missing+=("'# source <url>'")
[[ -z $DEST ]] && missing+=("'# dest <directory>'")
if [[ ${#missing[@]} -gt 0 ]]; then
  for line in "${missing[@]}"; do
    echo "fetch-pinned: $LIST has no $line line" >&2
  done
  echo "fetch-pinned: a list to download needs both; a list of files made on this machine says so with" \
    "'# local <how it is produced>'" >&2
  exit 2
fi
if ! grep -qvE '^(#|[[:space:]]*$)' "$LIST"; then
  echo "fetch-pinned: $LIST has no file lines" >&2
  exit 2
fi
# `# source compat:<path>` names a directory of the teseladb-compat checkout, the one beside this
# repository or the one at TESELADB_COMPAT_DIR: a copy kept there because its original repository
# went away (026 T045). Its files are held to the list's SHA-256 like any download.
if [[ $SOURCE == compat:* ]]; then
  SOURCE="file://${TESELADB_COMPAT_DIR:-$ROOT/../teseladb-compat}/${SOURCE#compat:}"
fi
URL=${TESELADB_FETCH_URL:-$SOURCE}
if [[ -n $LOCAL && $URL == file://* && ! -d ${URL#file://} ]]; then
  echo "fetch-pinned: ${URL#file://} does not exist; skipped" >&2
  exit 0
fi
PLACES=("$URL")
while read -r mirror; do
  PLACES+=("$mirror")
done < <(sed -nE 's/^# mirror (.+)$/\1/p' "$LIST")
RETRIES=${TESELADB_FETCH_RETRIES:-4}
DEST=${TESELADB_FETCH_DIR:-$ROOT/$DEST}

sha_of() {
  shasum -a 256 "$1" | cut -d' ' -f1
}

JOBS=${TESELADB_FETCH_JOBS:-8}
WORK=$(mktemp -d "${TMPDIR:-/tmp}/fetch-pinned.XXXXXX")
trap 'rm -rf "$WORK"' EXIT

# Fetches file `name` with SHA-256 `sha` unless it is there already; records the download in
# `<WORK>/fetched.<shard>` and a failure in `<WORK>/failed`.
fetch_one() {
  local sha=$1 name=$2 shard=$3 file got place
  file=$DEST/$name
  if [[ -f $file && $(sha_of "$file") == "$sha" ]]; then
    return 0
  fi
  mkdir -p "$(dirname "$file")"
  rm -f "$file"
  for place in "${PLACES[@]}"; do
    if ! curl -fsSL --retry "$RETRIES" --retry-all-errors --retry-delay 5 -o "$file.tmp" "$place/$name" 2>/dev/null; then
      rm -f "$file.tmp"
      continue
    fi
    got=$(sha_of "$file.tmp")
    if [[ $got == "$sha" ]]; then
      mv "$file.tmp" "$file"
      break
    fi
    rm -f "$file.tmp"
    echo "fetch-pinned: $name has SHA-256 $got, not $sha, at $place; not used" >&2
  done
  if [[ ! -f $file ]]; then
    echo "fetch-pinned: cannot download $name from ${PLACES[*]}" >&2
    echo "$name" >>"$WORK/failed"
    return 0
  fi
  echo "$name" >>"$WORK/fetched.$shard"
}

# Shard `k` of `JOBS`: the list's file lines whose number modulo `JOBS` is `k`, one after another.
shard() {
  local k=$1 i=0 sha name
  while read -r sha name; do
    [[ -z $sha || $sha == \#* ]] && continue
    if (( i % JOBS == k )); then
      fetch_one "$sha" "$name" "$k"
    fi
    i=$((i + 1))
  done <"$LIST"
}

for ((k = 0; k < JOBS; k++)); do
  shard "$k" &
done
wait
if [[ -s $WORK/failed ]]; then
  for place in "${PLACES[@]}"; do
    if [[ $place == file://* && ! -d ${place#file://} ]]; then
      echo "fetch-pinned: ${place#file://} does not exist" >&2
    fi
  done
  total=$(grep -cvE '^(#|[[:space:]]*$)' "$LIST")
  echo "fetch-pinned: $(wc -l <"$WORK/failed" | tr -d ' ') of $total files of $LIST not fetched" >&2
  exit 1
fi
fetched=0
for f in "$WORK"/fetched.*; do
  [[ -f $f ]] && fetched=$((fetched + $(wc -l <"$f")))
done
echo "fetch-pinned: $fetched downloaded" >&2
echo "$DEST"

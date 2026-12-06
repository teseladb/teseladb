#!/usr/bin/env bash
# Tests of scripts/fetch-pinned.sh (D-042, D-043) with a local source over file://: the files of
# a list arrive with their SHA-256, in subdirectories too; a second run downloads nothing; a file
# whose SHA-256 does not match is refused and not left in place; a source without the file fails;
# a missing source directory is named; a `# local` list is skipped with its reason; an empty list,
# a list without file lines and a list without its source or destination are usage errors.
#   scripts/tests/fetch_pinned_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

SCRIPT=$PWD/scripts/fetch-pinned.sh
WORK=$(mktemp -d)
trap 'find "$WORK" -depth -delete' EXIT
passed=0
failed=0

check() {
  if [[ $2 -eq 0 ]]; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: $1"
    [[ -n ${3:-} ]] && echo "$3"
  fi
}

# A repository with a two-file list, one of them in a subdirectory, and a source that has both.
mkdir -p "$WORK/repo/scripts" "$WORK/source/sub"
cp "$SCRIPT" "$WORK/repo/scripts/"
printf '{"a": 1}\n' >"$WORK/source/one.json"
printf '{"b": 2}\n' >"$WORK/source/sub/two.json"
LIST=$WORK/repo/scripts/data.sha256
{
  echo "# source https://example.invalid/data"
  echo "# dest .tools/data"
  (cd "$WORK/source" && shasum -a 256 one.json sub/two.json)
} >"$LIST"

fetch() {
  TESELADB_FETCH_URL="file://$WORK/source" "$WORK/repo/scripts/fetch-pinned.sh" "$LIST"
}

dest=$WORK/repo/.tools/data
out=$(fetch 2>&1) && rc=0 || rc=$?
ok=1
[[ $rc -eq 0 ]] && cmp -s "$dest/one.json" "$WORK/source/one.json" &&
  cmp -s "$dest/sub/two.json" "$WORK/source/sub/two.json" && grep -q "2 downloaded" <<<"$out" &&
  [[ $(tail -1 <<<"$out") == "$dest" ]] && ok=0
check "every file arrives under its destination (exit $rc)" "$ok" "$out"

# Already there: nothing is downloaded, even with the source gone.
mv "$WORK/source" "$WORK/away"
out=$(fetch 2>&1) && rc=0 || rc=$?
check "a second run downloads nothing (exit $rc)" "$([[ $rc -eq 0 ]] && grep -q "0 downloaded" <<<"$out" && echo 0 || echo 1)" "$out"
mv "$WORK/away" "$WORK/source"

# A changed file in the source is refused and the local copy goes away with it.
printf '{"b": 3}\n' >"$WORK/source/sub/two.json"
printf 'damaged' >"$dest/sub/two.json"
out=$(fetch 2>&1) && rc=0 || rc=$?
ok=1
[[ $rc -eq 1 && ! -e $dest/sub/two.json && ! -e $dest/sub/two.json.tmp ]] &&
  grep -q "sub/two.json has SHA-256 .*; not used" <<<"$out" && ok=0
check "a file with another SHA-256 is not used (exit $rc)" "$ok" "$out"

# A source that does not have the file fails.
rm "$WORK/source/sub/two.json"
out=$(fetch 2>&1) && rc=0 || rc=$?
check "a missing file fails (exit $rc)" "$([[ $rc -eq 1 ]] && grep -q "cannot download" <<<"$out" && echo 0 || echo 1)" "$out"

# A source that does not answer gives way to the `# mirror` lines of the list, in order; a
# mirror is held to the same SHA-256, so one that serves other bytes is passed over.
printf '{"b": 2}\n' >"$WORK/source/sub/two.json"
mkdir -p "$WORK/bad/sub"
printf '{"a": 9}\n' >"$WORK/bad/one.json"
printf '{"b": 9}\n' >"$WORK/bad/sub/two.json"
MIRRORED=$WORK/repo/scripts/mirrored.sha256
{
  echo "# source file://$WORK/nowhere"
  echo "# mirror file://$WORK/bad"
  echo "# mirror file://$WORK/source"
  echo "# dest .tools/mirrored"
  (cd "$WORK/source" && shasum -a 256 one.json sub/two.json)
} >"$MIRRORED"
out=$(TESELADB_FETCH_RETRIES=0 "$WORK/repo/scripts/fetch-pinned.sh" "$MIRRORED" 2>&1) && rc=0 || rc=$?
mirrored=$WORK/repo/.tools/mirrored
ok=1
[[ $rc -eq 0 ]] && cmp -s "$mirrored/one.json" "$WORK/source/one.json" &&
  cmp -s "$mirrored/sub/two.json" "$WORK/source/sub/two.json" && grep -q "2 downloaded" <<<"$out" && ok=0
check "a mirror with the right SHA-256 stands in for the source (exit $rc)" "$ok" "$out"

# With no source nor mirror that has the file, the error names every place it tried.
grep -v "^# mirror file://$WORK/source$" "$MIRRORED" | sed 's|^# dest .*|# dest .tools/unmirrored|' \
  >"$WORK/repo/scripts/unmirrored.sha256"
out=$(TESELADB_FETCH_RETRIES=0 "$WORK/repo/scripts/fetch-pinned.sh" "$WORK/repo/scripts/unmirrored.sha256" 2>&1) &&
  rc=0 || rc=$?
ok=1
[[ $rc -eq 1 ]] && grep -q "cannot download one.json from file://$WORK/nowhere file://$WORK/bad" <<<"$out" && ok=0
check "no source nor mirror with the file fails and names them (exit $rc)" "$ok" "$out"

# A `# source compat:<path>` list reads the copy kept in teseladb-compat: the checkout beside the
# repository by default, or the one at TESELADB_COMPAT_DIR; a file whose SHA-256 does not match
# the list fails there too (the runtime origin of 026 T045).
mkdir -p "$WORK/teseladb-compat/embed/origin/sub" "$WORK/other-compat/embed/origin/sub"
cp "$WORK/source/one.json" "$WORK/teseladb-compat/embed/origin/one.json"
cp "$WORK/source/sub/two.json" "$WORK/teseladb-compat/embed/origin/sub/two.json"
cp "$WORK/source/one.json" "$WORK/other-compat/embed/origin/one.json"
cp "$WORK/source/sub/two.json" "$WORK/other-compat/embed/origin/sub/two.json"
COMPAT_LIST=$WORK/repo/scripts/origin.sha256
{
  echo "# source compat:embed/origin"
  echo "# dest .tools/origin"
  (cd "$WORK/source" && shasum -a 256 one.json sub/two.json)
} >"$COMPAT_LIST"
origin=$WORK/repo/.tools/origin
out=$("$WORK/repo/scripts/fetch-pinned.sh" "$COMPAT_LIST" 2>&1) && rc=0 || rc=$?
ok=1
[[ $rc -eq 0 ]] && cmp -s "$origin/one.json" "$WORK/source/one.json" &&
  cmp -s "$origin/sub/two.json" "$WORK/source/sub/two.json" && grep -q "2 downloaded" <<<"$out" && ok=0
check "a compat source reads the checkout beside the repository (exit $rc)" "$ok" "$out"

find "$origin" -depth -delete
mv "$WORK/teseladb-compat" "$WORK/compat-away"
out=$(TESELADB_COMPAT_DIR=$WORK/other-compat "$WORK/repo/scripts/fetch-pinned.sh" "$COMPAT_LIST" 2>&1) && rc=0 || rc=$?
ok=1
[[ $rc -eq 0 ]] && cmp -s "$origin/sub/two.json" "$WORK/source/sub/two.json" && grep -q "2 downloaded" <<<"$out" &&
  ok=0
check "a compat source reads TESELADB_COMPAT_DIR (exit $rc)" "$ok" "$out"

printf '{"b": 7}\n' >"$WORK/other-compat/embed/origin/sub/two.json"
find "$origin" -depth -delete
out=$(TESELADB_FETCH_RETRIES=0 TESELADB_COMPAT_DIR=$WORK/other-compat "$WORK/repo/scripts/fetch-pinned.sh" \
  "$COMPAT_LIST" 2>&1) && rc=0 || rc=$?
ok=1
[[ $rc -eq 1 && ! -e $origin/sub/two.json ]] && grep -q "sub/two.json has SHA-256 .*; not used" <<<"$out" && ok=0
check "a compat file with another SHA-256 fails (exit $rc)" "$ok" "$out"

# A file:// source whose directory does not exist fails and says so, besides the files it lacks.
NOWHERE_LIST=$WORK/repo/scripts/nowhere.sha256
{
  echo "# source file://$WORK/nowhere"
  echo "# dest .tools/nowhere"
  (cd "$WORK/source" && shasum -a 256 one.json)
} >"$NOWHERE_LIST"
out=$(TESELADB_FETCH_RETRIES=0 "$WORK/repo/scripts/fetch-pinned.sh" "$NOWHERE_LIST" 2>&1) && rc=0 || rc=$?
ok=1
[[ $rc -eq 1 ]] && grep -q "$WORK/nowhere does not exist" <<<"$out" &&
  grep -q "1 of 1 files of .*nowhere.sha256 not fetched" <<<"$out" && ok=0
check "a missing source directory fails and is named (exit $rc)" "$ok" "$out"

# A `# local <how>` list holds files made on this machine, not downloaded. With no source it is skipped with that
# message; with a source directory that is not there yet it is skipped too, naming the directory; with the
# directory there its files are copied and checked like any other.
LOCAL_ONLY=$WORK/repo/scripts/local-only.sha256
{
  echo "# local the tests compute these digests"
  (cd "$WORK/source" && shasum -a 256 one.json)
} >"$LOCAL_ONLY"
out=$("$WORK/repo/scripts/fetch-pinned.sh" "$LOCAL_ONLY" 2>&1) && rc=0 || rc=$?
ok=1
[[ $rc -eq 0 ]] && grep -q "local-only.sha256 is produced locally, not downloaded: the tests compute these digests" \
  <<<"$out" && grep -q "skipped" <<<"$out" && ok=0
check "a local list without a source is skipped with its reason (exit $rc)" "$ok" "$out"

LOCAL_SOURCE=$WORK/repo/scripts/local-source.sha256
{
  echo "# local written by the export tool"
  echo "# source file://$WORK/exported"
  echo "# dest .tools/exported"
  (cd "$WORK/source" && shasum -a 256 one.json)
} >"$LOCAL_SOURCE"
out=$("$WORK/repo/scripts/fetch-pinned.sh" "$LOCAL_SOURCE" 2>&1) && rc=0 || rc=$?
ok=1
[[ $rc -eq 0 && ! -e $WORK/repo/.tools/exported/one.json ]] &&
  grep -q "local-source.sha256 is produced locally, not downloaded: written by the export tool" <<<"$out" &&
  grep -q "$WORK/exported does not exist; skipped" <<<"$out" && ok=0
check "a local list whose source is not there yet is skipped (exit $rc)" "$ok" "$out"

mkdir -p "$WORK/exported"
cp "$WORK/source/one.json" "$WORK/exported/one.json"
out=$("$WORK/repo/scripts/fetch-pinned.sh" "$LOCAL_SOURCE" 2>&1) && rc=0 || rc=$?
ok=1
[[ $rc -eq 0 ]] && cmp -s "$WORK/repo/.tools/exported/one.json" "$WORK/source/one.json" &&
  grep -q "1 downloaded" <<<"$out" && ok=0
check "a local list whose source is there is copied and checked (exit $rc)" "$ok" "$out"

# An empty list, a list with no file lines and a header-less list are usage errors that say why.
: >"$WORK/empty.sha256"
out=$("$WORK/repo/scripts/fetch-pinned.sh" "$WORK/empty.sha256" 2>&1) && rc=0 || rc=$?
check "an empty list (exit $rc)" "$([[ $rc -eq 2 ]] && grep -q "empty.sha256 is empty" <<<"$out" && echo 0 || echo 1)" \
  "$out"
grep '^#' "$LIST" >"$WORK/headers-only.sha256"
out=$("$WORK/repo/scripts/fetch-pinned.sh" "$WORK/headers-only.sha256" 2>&1) && rc=0 || rc=$?
check "a list with no file lines (exit $rc)" \
  "$([[ $rc -eq 2 ]] && grep -q "headers-only.sha256 has no file lines" <<<"$out" && echo 0 || echo 1)" "$out"
grep -v '^#' "$LIST" >"$WORK/headerless.sha256"
out=$("$WORK/repo/scripts/fetch-pinned.sh" "$WORK/headerless.sha256" 2>&1) && rc=0 || rc=$?
check "a header-less list (exit $rc)" "$([[ $rc -eq 2 ]] && grep -q "headerless.sha256 has no '# source <url>' line" \
  <<<"$out" && grep -q "'# local <how it is produced>'" <<<"$out" && echo 0 || echo 1)" "$out"

# A list without its source or destination, and no list at all, are usage errors.
for header in "# source" "# dest"; do
  grep -v "^$header " "$LIST" >"$WORK/partial.sha256"
  out=$("$WORK/repo/scripts/fetch-pinned.sh" "$WORK/partial.sha256" 2>&1) && rc=0 || rc=$?
  check "a list without '$header' (exit $rc)" "$([[ $rc -eq 2 ]] && grep -q "partial.sha256 has no '$header " <<<"$out" \
    && echo 0 || echo 1)" "$out"
done
out=$("$WORK/repo/scripts/fetch-pinned.sh" 2>&1) && rc=0 || rc=$?
check "no list (exit $rc)" "$([[ $rc -eq 2 ]] && echo 0 || echo 1)" "$out"

echo "fetch_pinned_test: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

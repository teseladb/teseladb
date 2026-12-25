#!/usr/bin/env bash
# Runs files of the reference's regression battery against a node and compares their output with the expected one
# (027 FR-017): the client writes every statement and its answer, and a file passes when one of its expected outputs is
# the same but for spaces. The battery is in teseladb-compat/rel (FR-018), whose checkout is TESELADB_COMPAT_DIR.
#   TESELADB_REL_URL=<url of an empty database> scripts/rel-regress.sh [--results <folder>] <file> ...
#   ... scripts/rel-regress.sh --schedule     every file, in the order of its schedule
#   ... scripts/rel-regress.sh --battery <folder> <file> ...     the files of another folder with its `sql` and `expected`
# A file depends on what `test_setup` makes: name it first on an empty database. Exits 1 if a file differs.
set -euo pipefail
cd "$(dirname "$0")/.."

results=target/rel-regress
own=
names=()
while [[ $# -gt 0 ]]; do
  case $1 in
    --results) results=$2; shift 2 ;;
    --battery) own=$2; shift 2 ;;
    --schedule) names+=(--schedule); shift ;;
    -*) echo "rel-regress: unknown option $1" >&2; exit 2 ;;
    *) names+=("$1"); shift ;;
  esac
done
environment=${TESELADB_COMPAT_DIR:-../teseladb-compat}/rel/environment.sh
battery=${own:-${TESELADB_COMPAT_DIR:-../teseladb-compat}/rel/regress}
[[ -d $battery ]] || { echo "rel-regress: there is no battery in $battery (set TESELADB_COMPAT_DIR)" >&2; exit 2; }
[[ -n ${TESELADB_REL_URL:-} ]] || { echo "rel-regress: set TESELADB_REL_URL" >&2; exit 2; }
[[ ${#names[@]} -gt 0 ]] || { echo "rel-regress: name at least one file" >&2; exit 2; }
battery=$(cd "$battery" && pwd)
mkdir -p "$results"
results=$(cd "$results" && pwd)
if [[ ${names[0]} == --schedule ]]; then
  read -ra names <<<"$(sed -n 's/^test: *//p' "$battery/parallel_schedule" | tr '\n' ' ')"
fi

# What the files expect of the client and of the session: the styles of the dates and of the intervals and the time zone.
# shellcheck source=/dev/null
source "$environment"
export PG_ABS_SRCDIR=$battery PG_ABS_BUILDDIR=$results PG_LIBDIR=$battery/lib PG_DLSUFFIX=.so
mkdir -p "$results/results"
# The files read `data` and write `results` from where the client runs, which is never the folder of the battery.
[[ ! -d $battery/data ]] || ln -sfn "$battery/data" "$results/data"

failed=0
for name in "${names[@]}"; do
  out=$results/$name.out
  [[ -f $battery/sql/$name.sql ]] || { echo "rel-regress: there is no file $name" >&2; exit 2; }
  (cd "$results" && "${TESELADB_REL_DRIVER:-psql}" -X -a -q -d "$TESELADB_REL_URL" -v HIDE_TABLEAM=on -v HIDE_TOAST_COMPRESSION=on \
    <"$battery/sql/$name.sql") >"$out" 2>&1 || true
  best=
  for expected in "$battery/expected/$name.out" "$battery/expected/$name"_[0-9].out; do
    [[ -f $expected ]] || continue
    diff -w -U3 "$expected" "$out" >"$results/$name.new" || true
    if [[ -z $best || $(wc -l <"$results/$name.new") -lt $(wc -l <"$results/$name.diff") ]]; then
      mv "$results/$name.new" "$results/$name.diff"
      best=$expected
    fi
  done
  if [[ -n $best && ! -s $results/$name.diff ]]; then
    echo "ok $name"
  else
    echo "not ok $name: $(grep -c '^[-+][^-+]' "$results/$name.diff" || true) lines differ, $results/$name.diff"
    failed=$((failed + 1))
  fi
done
echo "rel-regress: $((${#names[@]} - failed)) of ${#names[@]} files are the same"
[[ $failed -eq 0 ]]

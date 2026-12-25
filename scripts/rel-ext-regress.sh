#!/usr/bin/env bash
# Runs the battery of each extension against a node, each one in a database of its own (038 SC-001).
#   TESELADB_REL_USER=<superuser> scripts/rel-ext-regress.sh <host> <port> <folder of the extensions> [<extension> ...]
# The folder has one for each extension with its `sql` and its `expected`; the order of the files is that of the REGRESS
# of its Makefile. An extension whose files are in `test` is read there. Exits 1 if a file differs.
set -euo pipefail
cd "$(dirname "$0")/.."

[[ $# -ge 3 ]] || { echo "usage: scripts/rel-ext-regress.sh <host> <port> <folder> [<extension> ...]" >&2; exit 2; }
host=$1 port=$2
folder=$(cd "$3" && pwd)
shift 3
results=${TESELADB_REL_RESULTS:-target/rel-ext-regress}
user=${TESELADB_REL_USER:?the superuser of the node}
client=(-X -q -A -t -v ON_ERROR_STOP=1 -h "$host" -p "$port" -U "$user" -d template1)

if [[ $# -eq 0 ]]; then
  for made in "$folder"/*/; do set -- "$@" "$(basename "$made")"; done
fi
failed=0
for extension in "$@"; do
  battery=$folder/$extension
  [[ -d $battery/expected ]] || battery=$folder/$extension/test
  [[ -d $battery/sql ]] || { echo "rel-ext-regress: $extension has no files" >&2; exit 2; }
  # The names of the Makefile that have a file, in their order; without them, all of the folder.
  names=()
  if [[ -f $folder/$extension/Makefile ]]; then
    line=$(sed -e ':a' -e '/\\$/N' -e 's/\\\n//' -e 'ta' "$folder/$extension/Makefile" | sed -n 's/^REGRESS *= *//p')
    for name in $line; do [[ -f $battery/sql/$name.sql ]] && names+=("$name"); done
  fi
  if [[ ${#names[@]} -eq 0 ]]; then
    for file in "$battery"/sql/*.sql; do names+=("$(basename "$file" .sql)"); done
  fi
  database=ext_${extension//[^a-z0-9]/_}
  "${TESELADB_REL_DRIVER:-psql}" "${client[@]}" -c "DROP DATABASE IF EXISTS $database" 2>/dev/null
  "${TESELADB_REL_DRIVER:-psql}" "${client[@]}" -c "CREATE DATABASE $database TEMPLATE template0"
  echo "== $extension"
  TESELADB_REL_URL="host=$host port=$port user=$user dbname=$database" \
    scripts/rel-regress.sh --battery "$battery" --results "$results/$extension" "${names[@]}" || failed=$((failed + 1))
done
[[ $failed -eq 0 ]]

#!/usr/bin/env bash
# Test of scripts/rel-regress.sh (027 FR-017) with a battery and a client of its own.
set -euo pipefail
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
rel=$work/rel
mkdir -p "$rel/regress/sql" "$rel/regress/expected"
echo "export PGTZ=UTC" >"$rel/environment.sh"
printf 'test: one two\n# comment\ntest: three\n' >"$rel/regress/parallel_schedule"
for name in one two three; do echo "$name;" >"$rel/regress/sql/$name.sql"; done
echo "one;  zone  UTC" >"$rel/regress/expected/one.out"
echo "other" >"$rel/regress/expected/two.out"
echo "two; zone UTC" >"$rel/regress/expected/two_1.out"
echo "bad" >"$rel/regress/expected/three.out"
# The client writes what it reads and the zone the battery sets.
cat >"$work/client" <<'CLIENT'
#!/usr/bin/env bash
read -r line
echo "$line zone $PGTZ"
CLIENT
chmod +x "$work/client"
run() {
  TESELADB_COMPAT_DIR=$work TESELADB_REL_URL=none TESELADB_REL_DRIVER=$work/client \
    bash scripts/rel-regress.sh --results "$work/out" "$@" 2>&1
}
out=$(run one two)
[[ $out == *"ok one"*"ok two"*"2 of 2 files are the same" ]] || { echo "$out" >&2; exit 1; }
if out=$(run --schedule); then echo "a file that differs passed" >&2; exit 1; fi
[[ $out == *"not ok three: 2 lines differ"*"2 of 3 files are the same" ]] || { echo "$out" >&2; exit 1; }
if out=$(run nothing); then echo "a file that does not exist passed" >&2; exit 1; fi
echo "rel_regress_test: OK"

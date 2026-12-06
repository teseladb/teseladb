#!/usr/bin/env bash
# The runner that scripts/miri-embed.sh and scripts/miri-infer.sh source (026 T027, T051): it builds the tests of
# their crates under Miri once for each set of flags, then runs their stretches at once, as scripts/miri-columns.sh
# does for the columns of the SQL. The sourcing script sets:
#   MIRI_LABEL      the name its lines start with;
#   MIRI_PACKAGES   the crates, as `-p <crate>` arguments of cargo, of every stretch and build that names none;
#   STRETCHES       `<name>|[<VARIABLE>=<value> ...] <arguments of cargo test>`; the variables at the front go to the
#                   environment of that stretch alone, and a stretch whose arguments name crates (`-p <crate>`) runs
#                   those alone;
#   BUILDS          `[<VARIABLE>=<value> ...] <arguments of cargo test>`, one build for each set of flags, target and
#                   crates the stretches use, run in order before them; a build that fails runs no stretch.
# Leaves what each stretch said in <dir>/<stretch>.log and prints the end of the log of one that fails.
# TESELADB_MIRI_CARGO names another cargo (the scripts' test gives one that only records its calls).
# Miri ignores opt-level and warns about it: it builds without the optimization of the dev profile.
MIRI=("${TESELADB_MIRI_CARGO:-cargo}" +nightly miri test --config profile.dev.opt-level=0
  --config profile.dev.package.teseladb-crypto.opt-level=0 -q)
export MIRIFLAGS="-Zmiri-disable-isolation"

# Splits `[<VARIABLE>=<value> ...] <arguments>` into the arrays `variables` and `arguments`, and sets `packages` to
# MIRI_PACKAGES unless the arguments name their own crates.
split_words() {
  local word words
  read -r -a words <<<"$1"
  variables=() arguments=()
  packages=("${MIRI_PACKAGES[@]}")
  for word in "${words[@]}"; do
    if [[ ${#arguments[@]} -eq 0 && $word =~ ^[A-Z_][A-Z0-9_]*= ]]; then
      variables+=("$word")
    else
      arguments+=("$word")
      [[ $word == -p ]] && packages=()
    fi
  done
}

# Runs the builds, then the stretches at once; exits with 1 when one fails.
run_stretches() {
  local logs=$1 build stretch name i fail=0 names=() pids=()
  mkdir -p "$logs"
  for build in "${BUILDS[@]}"; do
    split_words "$build"
    env ${variables[@]+"${variables[@]}"} "${MIRI[@]}" ${packages[@]+"${packages[@]}"} \
      ${arguments[@]+"${arguments[@]}"} --no-run || exit 1
  done
  for stretch in "${STRETCHES[@]}"; do
    name=${stretch%%|*}
    split_words "${stretch#*|}"
    env ${variables[@]+"${variables[@]}"} "${MIRI[@]}" ${packages[@]+"${packages[@]}"} \
      ${arguments[@]+"${arguments[@]}"} >"$logs/$name.log" 2>&1 &
    names+=("$name") pids+=("$!")
  done
  for i in "${!pids[@]}"; do
    if wait "${pids[$i]}"; then
      echo "$MIRI_LABEL: ${names[$i]} OK"
    else
      echo "$MIRI_LABEL: ${names[$i]} FAILED" >&2
      tail -40 "$logs/${names[$i]}.log" >&2
      fail=1
    fi
  done
  exit "$fail"
}

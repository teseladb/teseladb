#!/usr/bin/env bash
# The runner that scripts/miri-embed.sh and scripts/miri-infer.sh source (026 T027, T051): it builds the tests of
# their crates under Miri once for each set of flags, as scripts/miri-columns.sh does for the columns of the SQL, then
# runs their stretches in their order, MIRI_PROCESSES at a time (two by default); the longest go first, so that the
# short ones fill the end. The sourcing script sets:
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
# Miri adds a small random error to the results of float operations such as `exp` on purpose, a different one at each
# call; some tests compare two runs of the same computation bit for bit (flash attention over every batch at once and
# one batch at a time), which that error breaks in the last bit. Deterministic floats give each operation one result
# for the same operands, as the hardware does.
export MIRIFLAGS="-Zmiri-disable-isolation -Zmiri-deterministic-floats"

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

# Waits for the stretch `names[$1]`, reports it and sets fail=1 when it failed.
finish_stretch() {
  if wait "${pids[$1]}"; then
    echo "$MIRI_LABEL: ${names[$1]} OK"
  else
    echo "$MIRI_LABEL: ${names[$1]} FAILED" >&2
    tail -40 "$logs/${names[$1]}.log" >&2
    fail=1
  fi
  pids[$1]=
}

# Reports the stretches that ended and sets `running` to the number of those still running. (Without `wait -n`, which
# the bash of macOS lacks.)
count_running() {
  local i
  running=0
  for i in "${!pids[@]}"; do
    [[ -z ${pids[$i]} ]] && continue
    if kill -0 "${pids[$i]}" 2>/dev/null; then
      running=$((running + 1))
    else
      finish_stretch "$i"
    fi
  done
}

# Runs the builds, then the stretches in their order, MIRI_PROCESSES of them at a time (two by default: each Miri
# process takes a core and memory, and more at once lengthen every stretch); exits with 1 when one fails.
run_stretches() {
  local build stretch name i limit=${MIRI_PROCESSES:-2}
  logs=$1 fail=0 running=0 names=() pids=()
  mkdir -p "$logs"
  for build in "${BUILDS[@]}"; do
    split_words "$build"
    env ${variables[@]+"${variables[@]}"} "${MIRI[@]}" ${packages[@]+"${packages[@]}"} \
      ${arguments[@]+"${arguments[@]}"} --no-run || exit 1
  done
  for stretch in "${STRETCHES[@]}"; do
    count_running
    while ((running >= limit)); do
      sleep 1
      count_running
    done
    name=${stretch%%|*}
    split_words "${stretch#*|}"
    env ${variables[@]+"${variables[@]}"} "${MIRI[@]}" ${packages[@]+"${packages[@]}"} \
      ${arguments[@]+"${arguments[@]}"} >"$logs/$name.log" 2>&1 &
    names+=("$name") pids+=("$!")
  done
  for i in "${!pids[@]}"; do
    [[ -n ${pids[$i]} ]] && finish_stretch "$i"
  done
  exit "$fail"
}

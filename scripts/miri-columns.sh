#!/usr/bin/env bash
# The tests of teseladb-columns under Miri (025 FR-010), in stretches that run at once. Interpreted, the crate's
# tests in a row take most of an hour, and no stretch needs another: each one is a part of the unit tests chosen
# by the module of its names, the tests outside the crate or the examples of its documentation. Between them
# they run every test but those of the oracle of the 256-bit integer, which is safe code only the tests use and
# runs with the rest of the crate's in the gate of the tests. No test is skipped when interpreted: one that is too
# long there runs fewer cases, under `cfg!(miri)`, and says so where it does.
# Miri adds an error of rounding to the floating-point operations a platform may round its own way; the tests of
# the conversions to a double compare bits, so it is told not to.
# The search of the string kernels reads sixteen bytes at once with instructions of each architecture. The
# interpreter has those of x86_64 and not those of aarch64: one stretch runs the search for an x86_64 target, and
# on aarch64 the interpreted search is the one without them. The gate runs in the Linux container, so the target is
# the Linux one.
# The compression and expansion of bits use `pext` and `pdep` when the build has BMI2, which no other stretch
# has: one stretch builds the bit utilities for x86_64 with it, in a directory of its own so that it and the
# x86_64 search do not rebuild each other's crate with their different flags.
# Leaves what each stretch said in <dir>/<stretch>.log and prints the end of the log of one that fails.
#   scripts/miri-columns.sh [<dir>]
# TESELADB_MIRI_CARGO names another cargo (the script's test gives one that only records its calls).
set -uo pipefail

cd "$(dirname "$0")/.." || exit 1
LOGS=${1:-$(mktemp -d)}
mkdir -p "$LOGS"
# Miri ignores opt-level and warns about it: it builds without the optimization of the dev profile.
MIRI=("${TESELADB_MIRI_CARGO:-cargo}" +nightly miri test --config profile.dev.opt-level=0
  --config profile.dev.package.teseladb-crypto.opt-level=0 -q -p teseladb-columns)
export MIRIFLAGS="-Zmiri-disable-isolation -Zmiri-no-extra-rounding-error"

# <name>|[<VARIABLE>=<value> ...] <what of the crate it runs, as arguments of cargo test>
# The variables at the front go to the environment of that stretch alone.
STRETCHES=(
  "bigint|--lib -- buffer::bigint:: --skip bigint::oracle:: --skip bigint::tests::test_i256"
  "pairs|--lib -- buffer::bigint::tests::test_i256 --skip test_i256_to_f64"
  "doubles|--lib -- buffer::bigint::tests::test_i256_to_f64"
  "bit-util|--lib -- buffer::util::bit_util::"
  "bits|--lib -- buffer::util:: --skip bit_util::"
  "buffers|--lib -- buffer:: --skip buffer::bigint:: --skip buffer::util::"
  "kinds|--lib -- array::kinds::"
  "builders|--lib -- array::builder::"
  "arrays|--lib -- array:: --skip array::kinds:: --skip array::builder::"
  "filtered|--lib -- compute::select::coalesce::tests::test_coalesce"
  "views|--lib -- compute::select::coalesce::tests::test_string_view"
  "coalesce|--lib -- compute::select::coalesce:: --skip coalesce::tests::test_coalesce --skip coalesce::tests::test_string_view"
  "filter|--lib -- compute::select::filter:: compute::select::take:: compute::select::zip::"
  "select|--lib -- compute::select:: --skip select::coalesce:: --skip select::filter:: --skip select::take:: --skip select::zip::"
  "ord|--lib -- compute::ord::"
  "arith|--lib -- compute::arith::"
  "cast-kernels|--lib -- compute::cast::kernels::"
  "cast-text|--lib -- compute::cast:: --skip compute::cast::kernels::"
  "string|--lib -- compute::string::"
  "string-x86|--target x86_64-unknown-linux-gnu --lib -- compute::string::search:: compute::string::like_pattern::"
  "bmi2|RUSTFLAGS=-Ctarget-feature=+bmi2 CARGO_TARGET_DIR=target/miri-bmi2 --target x86_64-unknown-linux-gnu --lib -- buffer::util::bit_util::"
  "row|--lib -- row::"
  "rest|--lib -- --skip buffer:: --skip array:: --skip compute::select:: --skip compute::ord:: --skip compute::arith:: --skip compute::cast:: --skip compute::string:: --skip row::"
  "outside|--test *"
  "examples|--doc"
)

# One build before the stretches, which then find it done.
"${MIRI[@]}" --lib --test '*' --no-run || exit 1

names=() pids=()
for stretch in "${STRETCHES[@]}"; do
  name=${stretch%%|*}
  read -r -a words <<<"${stretch#*|}"
  variables=() arguments=()
  for word in "${words[@]}"; do
    if [[ ${#arguments[@]} -eq 0 && $word =~ ^[A-Z_][A-Z0-9_]*= ]]; then
      variables+=("$word")
    else
      arguments+=("$word")
    fi
  done
  env ${variables[@]+"${variables[@]}"} "${MIRI[@]}" ${arguments[@]+"${arguments[@]}"} >"$LOGS/$name.log" 2>&1 &
  names+=("$name") pids+=("$!")
done

fail=0
for i in "${!pids[@]}"; do
  if wait "${pids[$i]}"; then
    echo "miri-columns: ${names[$i]} OK"
  else
    echo "miri-columns: ${names[$i]} FAILED" >&2
    tail -40 "$LOGS/${names[$i]}.log" >&2
    fail=1
  fi
done
exit "$fail"

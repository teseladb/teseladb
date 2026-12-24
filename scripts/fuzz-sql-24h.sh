#!/usr/bin/env bash
# The 24-hour fuzzing of the decoders of the native SQL (025 T211, FR-092, SC-014): the SQL analyser, the BI
# protocol (its messages, the start of a connection with its SCRAM exchange, and a session's messages in any
# order), Flight SQL, the format's reader and the node's reader of archived files (plain and sealed), the stream
# of the exchange format, the receiver of an exchange, the fragment specifications and the SQL frames between
# nodes; and, after them, the rewrites of the BI tools' syntax, the session's variables, the mapper of `?` placeholders, the start's
# negotiation and ParameterStatus of the BI port, the table of failed attempts, the ALPN of direct TLS, the
# credentials and tokens of Flight SQL, the archive's records and key ring in Group 0 (with `droppedAt`), the
# restore's catalog and entry, the routes of the backup and the restore, and the counts key's three layouts; and the inputs of the types of the
# relational layer.
# Each target runs TESELADB_FUZZ_SECS seconds (86400 by default) with seeds that change every batch, one
# target after another so that each has the machine to itself (the tests of one target file run side by side,
# a thread each). A failure prints the seed that replays it (TESELADB_FUZZ_SEED=<seed>) and fails its test with
# the input's own message. Logs go to target/fuzz-025/<crate>-<target>.log.
# The frames between nodes are read by teseladb-io, which builds only on Linux: elsewhere that target runs in
# Docker through scripts/test-linux.sh, with its build under TESELADB_LINUX_TARGET_DIR (/target/fuzz-025 by
# default).
# FUZZ_PROFILE=dev runs the debug build (a short check of the script); by default, release.
# Usage: scripts/fuzz-sql-24h.sh [seconds] [crate/target ...]    (no targets: all of them)
#        scripts/fuzz-sql-24h.sh --list
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

# crate target-file, in the order they run. A target `lib:<filter>` is a module of unit tests of the crate's
# library: the tests whose name holds <filter>.
targets=(
  "teseladb-sqlparse parse_fuzz"
  "teseladb-sqlwire messages_fuzz"
  "teseladb-sqlwire start_fuzz"
  "teseladb-sqlwire connection_fuzz"
  "teseladb-sqlwire flight_fuzz"
  "teseladb-parquet format_fuzz"
  "teseladb-parquet reader_fuzz"
  "teseladb-parquet sealed_chunks_fuzz"
  "teseladb-columns ipc_fuzz"
  "teseladb-sqlexec exchange_fuzz"
  "teseladb-sqlexec fragment_fuzz"
  "teseladb-sqlexec stage_spec_fuzz"
  "teseladb-sqlexec exchange_marks_fuzz"
  "teseladb-sqlexec counters_fuzz"
  "teseladb-io sql_frames_fuzz"
  "teseladb-sql syntax_fuzz"
  "teseladb-sql vars_fuzz"
  "teseladb-sql archive_nans_fuzz"
  "teseladb-sqlwire placeholders_fuzz"
  "teseladb-sqlwire negotiation_fuzz"
  "teseladb-sqlwire bind_formats_fuzz"
  "teseladb-auth throttle_fuzz"
  "teseladb-auth throttle_ipv6_fuzz"
  "teseladb-tls alpn_fuzz"
  "teseladb-meta archive_fuzz"
  "teseladb-meta restore_fuzz"
  "teseladb-range counts_fuzz"
  "teseladb-server lib:flight_auth::fuzz"
  "teseladb-server lib:backup::fuzz"
  "teseladb-server sql_filters_fuzz"
  "teseladb-server store_response_fuzz"
  "teseladb-rel-parse parse_fuzz"
  "teseladb-rel-data input_fuzz"
  "teseladb-rel-types input_fuzz"
)
# The crates that build only on Linux (023 FR-007).
linux_only=" teseladb-io teseladb-server "

if [[ ${1:-} == --list ]]; then
  for t in "${targets[@]}"; do echo "${t/ //}"; done
  exit 0
fi

secs="${1:-86400}"
[[ $secs =~ ^[0-9]+$ ]] || { echo "fuzz: the seconds must be a number, not '$secs'" >&2; exit 2; }
shift $(($# > 0 ? 1 : 0))
chosen=("$@")
for c in ${chosen[@]+"${chosen[@]}"}; do
  known=0
  for t in "${targets[@]}"; do [[ ${t/ //} == "$c" ]] && known=1; done
  [[ $known == 1 ]] || { echo "fuzz: no target $c (see --list)" >&2; exit 2; }
done

out="${CARGO_TARGET_DIR:-$root/target}/fuzz-025"
mkdir -p "$out"
profile=(--release)
if [[ ${FUZZ_PROFILE:-release} == dev ]]; then
  profile=()
fi

wanted() { # crate/target: whether it runs
  [[ ${#chosen[@]} -eq 0 ]] && return 0
  local c
  for c in "${chosen[@]}"; do [[ $c == "$1" ]] && return 0; done
  return 1
}

failed=0
for t in "${targets[@]}"; do
  read -r crate test <<<"$t"
  wanted "$crate/$test" || continue
  log="$out/$crate-${test//:/_}.log"
  echo "fuzz: $crate/$test for ${secs}s, log $log"
  # What runs: a test file, or the library's tests whose name holds the filter.
  filter=""
  if [[ $test == lib:* ]]; then
    filter=${test#lib:}
    linux_sel=(--lib --filter "$filter")
    cargo_sel=(--lib -- "$filter")
  else
    linux_sel=(--test "$test")
    cargo_sel=(--test "$test" --)
  fi
  if [[ $linux_only == *" $crate "* && $(uname -s) != Linux ]]; then
    run=(env TESELADB_FUZZ_SECS="$secs"
      TESELADB_LINUX_TARGET_DIR="${TESELADB_LINUX_TARGET_DIR:-/target/fuzz-025}"
      scripts/test-linux.sh ${profile[@]+"${profile[@]}"} "${linux_sel[@]}" "$crate")
  else
    run=(env TESELADB_FUZZ_SECS="$secs" CARGO_INCREMENTAL=0 cargo test -j 4
      ${profile[@]+"${profile[@]}"} -p "$crate" "${cargo_sel[@]}" --nocapture)
  fi
  if ! "${run[@]}" >"$log" 2>&1; then
    echo "fuzz: $crate/$test FOUND A FAILURE (see $log)"
    failed=1
  fi
done
exit "$failed"

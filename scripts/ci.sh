#!/usr/bin/env bash
# The constitution's quality gates, in its order (001 FR-013). Stops at the first failure and
# prints the time of each gate.
#   scripts/ci.sh            every gate
#   scripts/ci.sh --quick    format, lints, dependencies and tests
#   TESELADB_BENCH=1 scripts/ci.sh   also the reference benchmark (gate 8)
#   TESELADB_CI_LONG=0 scripts/ci.sh  every gate but the long runs of coverage, faulty variants and TLC,
#     which scripts/final-phase.sh runs as phases of their own (coverage crate by crate)
# Bash 3.2 (macOS) or later. The full run needs Docker (x86_64 tests, the Linux-only packages'
# lints, tests and coverage, and shellcheck).
set -euo pipefail
cd "$(dirname "$0")/.."

QUICK=0
case ${1:-} in
  "") ;;
  --quick) QUICK=1 ;;
  *)
    echo "usage: scripts/ci.sh [--quick]" >&2
    exit 2
    ;;
esac

if [[ "${RUSTFLAGS:-}${CARGO_ENCODED_RUSTFLAGS:-}" == *_bug=* ]]; then
  echo "ci: RUSTFLAGS contains teseladb_bug; faulty variants cannot reach CI" >&2
  exit 1
fi

SHELLCHECK_IMAGE=koalaman/shellcheck:v0.10.0

gate() {
  local name=$1 start=$SECONDS
  shift
  echo "== gate: $name"
  "$@"
  echo "== $name: OK ($((SECONDS - start)) s)"
}

shell_scripts() {
  find scripts -name '*.sh' | sort
}

shellcheck_all() {
  local files=()
  while IFS= read -r f; do files+=("$f"); done < <(shell_scripts)
  docker run --rm -v "$PWD:/mnt" -w /mnt "$SHELLCHECK_IMAGE" -x "${files[@]}"
}

# The packages that build and run only on Linux (023 FR-007, D-177): the engine, teseladb-sys,
# teseladb-io, teseladb-server and teseladb-bench. Outside Linux the workspace's gates leave them
# out, and their lints and tests run on Linux through scripts/test-linux.sh
# (`<arch>-unknown-linux-gnu`, 023 R10).
LINUX_CRATES=(teseladb teseladb-sys teseladb-io teseladb-server teseladb-bench)
LINUX_EXCLUDE=()
for c in "${LINUX_CRATES[@]}"; do LINUX_EXCLUDE+=(--exclude "$c"); done
HOST_EXCLUDE=()
[[ $(uname -s) == Linux ]] || HOST_EXCLUDE=("${LINUX_EXCLUDE[@]}")

# Cargo.lock only holds workspace packages (001 FR-023): every step runs offline and without a registry.
gate "1. format" cargo fmt --all -- --check
gate "1. lints" cargo clippy --workspace ${HOST_EXCLUDE[@]+"${HOST_EXCLUDE[@]}"} --all-targets --offline -- -D warnings
gate "2. dependencies" scripts/check-deps.sh
gate "2. the brought code of the native SQL" scripts/check-sql-import.sh
gate "2. the import lists of the relational layer" scripts/check-rel-import.sh
gate "2. the engine is the pinned one (023 FR-001)" scripts/check-engine.sh
gate "2. the brought code of the embeddings (026 FR-006)" scripts/check-embed-import.sh
gate "2. the translated code of the graph executor (026 FR-129)" scripts/check-runtime-import.sh
gate "2. Unicode 8.0 data (D-043)" scripts/fetch-pinned.sh scripts/unicode-ucd.sha256
gate "2. CLDR 29 data (D-043)" scripts/fetch-pinned.sh scripts/unicode-cldr.sha256
gate "2. ICU 57.1 collation data (D-043)" scripts/fetch-pinned.sh scripts/icu-coll.sha256
gate "2. Unicode 16.0 data of the regex engine (D-049)" scripts/fetch-pinned.sh crates/teseladb-regex/unicode/ucd.sha256
gate "2. PCRE2 10.43 test data (006 T058)" scripts/fetch-pinned.sh crates/teseladb-regex/tests/pcre2.sha256
gate "2. test262 subset of the JavaScript engine (016 T002)" scripts/fetch-pinned.sh crates/teseladb-js/tests/test262.sha256
gate "2. Unicode 15.1 data of the search analyzers (011)" scripts/fetch-pinned.sh scripts/unicode-search.sha256
gate "2. Unicode 12.1 data of the standard tokenizer (011)" scripts/fetch-pinned.sh scripts/unicode-tokenizer.sha256
gate "2. emoji 12.1 data of the standard tokenizer (011)" scripts/fetch-pinned.sh scripts/unicode-emoji-tokenizer.sha256
gate "2. morfologik dictionaries of the search analyzers (011)" scripts/fetch-pinned.sh scripts/morfologik.sha256
gate "2. Snowball vocabularies of the search stemmers (011)" \
  scripts/fetch-pinned.sh scripts/snowball-vocabularies.sha256
gate "2. collation tables match their generator (D-043)" cargo run -q --offline -p teseladb-unicodegen -- --check
gate "2. Unicode data of the embedding tokenizers (026)" scripts/fetch-pinned.sh scripts/unicode-embed.sha256
gate "2. tokenizer tables match their generator (026 T064)" \
  cargo run -q --offline -p teseladb-unicodegen -- embed --check
gate "2. originals of the embedding models (026)" scripts/fetch-pinned.sh scripts/embed-weights.sha256
gate "2. exported graphs of the sparse models (026, D-234)" scripts/fetch-pinned.sh scripts/embed-exported.sha256
gate "2. closed list and default model match their generator (026 T060)" \
  cargo run -q --offline -p teseladb-embedgen -- --check
gate "2. IANA time zone database 2024a (D-169)" scripts/fetch-pinned.sh scripts/tzdata.sha256
gate "2. time zone tables match their generator (D-169)" \
  cargo run -q --offline -p teseladb-tzgen -- .tools/tzdata/tzdata2024a.tar.gz --check
# The Parquet format's shared test files (025): the archive of the pinned commit, unpacked once next to it. The
# tests of teseladb-parquet find them through PARQUET_TEST_DATA, here and in every gate after this one.
PARQUET_TESTING_LIST=scripts/parquet-testing.sha256
PARQUET_TESTING_COMMIT=$(sed -nE 's/^[0-9a-f]{64}  ([0-9a-f]{40})\.tar\.gz$/\1/p' "$PARQUET_TESTING_LIST")
PARQUET_TESTING_DIR=.tools/parquet-testing/parquet-testing-$PARQUET_TESTING_COMMIT
unpack_parquet_testing() {
  local work
  [[ -d $PARQUET_TESTING_DIR/data ]] && return 0
  # Unpacked aside and moved in whole, so that an interrupted run never leaves half a tree behind.
  work=$(mktemp -d .tools/parquet-testing/unpack.XXXXXX)
  tar -xzf ".tools/parquet-testing/$PARQUET_TESTING_COMMIT.tar.gz" -C "$work"
  mv "$work/parquet-testing-$PARQUET_TESTING_COMMIT" "$PARQUET_TESTING_DIR"
  rmdir "$work"
}
gate "2. Parquet shared test files (025)" scripts/fetch-pinned.sh "$PARQUET_TESTING_LIST"
gate "2. Parquet shared test files unpacked (025)" unpack_parquet_testing
export PARQUET_TEST_DATA=$PWD/$PARQUET_TESTING_DIR/data
gate "3. tests" cargo test --workspace ${HOST_EXCLUDE[@]+"${HOST_EXCLUDE[@]}"} --offline -q
[[ $QUICK -eq 1 ]] && exit 0

# The logic crates' x86_64 paths, cross-checked; the Linux-only packages link glibc and the
# engine's libraries, so theirs run natively on Linux below.
gate "1. lints for x86_64 Linux" cargo clippy --workspace "${LINUX_EXCLUDE[@]}" --all-targets --offline \
  --target x86_64-unknown-linux-musl -- -D warnings
gate "1. lints of the Linux-only packages (023 FR-007)" scripts/test-linux.sh --lints "${LINUX_CRATES[@]}"
gate "1. shell scripts" shellcheck_all
# Miri ignores opt-level and warns about it: its runs build the workspace without the optimization of
# the dev profile (Cargo.toml), which only speeds up the native tests.
MIRI_TEST=(cargo +nightly miri test --config profile.dev.opt-level=0
  --config profile.dev.package.teseladb-crypto.opt-level=0)
# The unsafe modules of D-151 (UNSAFE_MODULES of scripts/check-deps.sh), under Miri.
gate "1. Miri on the unsafe modules of D-151" env MIRIFLAGS=-Zmiri-disable-isolation \
  "${MIRI_TEST[@]}" -q -p teseladb-lsm --lib -- skiplist:: shared:: memtable:: art:: sst::lz4::
# The translation of liblz4 (004 FR-037), also on damaged blocks.
gate "1. Miri on the LZ4 block format of D-151" env MIRIFLAGS=-Zmiri-disable-isolation \
  "${MIRI_TEST[@]}" -q -p teseladb-lz4 --lib -- block::
# The prefetch of 009 FR-024: under Miri it runs no instruction, so the test checks the calls.
gate "1. Miri on the prefetch of D-151" env MIRIFLAGS=-Zmiri-disable-isolation \
  "${MIRI_TEST[@]}" -q -p teseladb-keys --lib -- prefetch::
# The vector kernels of the query engine (010 FR-030): NEON on the host, and the x86_64 ones
# interpreted, SSE2 by default and AVX2 with the feature on.
gate "1. Miri on the vector kernels (host)" env MIRIFLAGS=-Zmiri-disable-isolation \
  "${MIRI_TEST[@]}" -q -p teseladb-mql --lib -- simd::
gate "1. Miri on the vector kernels (x86_64, SSE2)" env MIRIFLAGS=-Zmiri-disable-isolation \
  "${MIRI_TEST[@]}" -q -p teseladb-mql --lib --target x86_64-unknown-linux-gnu -- simd::
gate "1. Miri on the vector kernels (x86_64, AVX2)" env MIRIFLAGS=-Zmiri-disable-isolation \
  RUSTFLAGS="-C target-feature=+avx2" \
  "${MIRI_TEST[@]}" -q -p teseladb-mql --lib --target x86_64-unknown-linux-gnu -- simd::
# The unpacking of the posting blocks in four lanes (011 FR-027), on the same three kernels.
gate "1. Miri on the posting lanes (host)" env MIRIFLAGS=-Zmiri-disable-isolation \
  "${MIRI_TEST[@]}" -q -p teseladb-search --lib -- segment::lanes segment::bitpack
gate "1. Miri on the posting lanes (x86_64, SSE2)" env MIRIFLAGS=-Zmiri-disable-isolation \
  "${MIRI_TEST[@]}" -q -p teseladb-search --lib --target x86_64-unknown-linux-gnu -- segment::lanes segment::bitpack
gate "1. Miri on the posting lanes (x86_64, AVX2)" env MIRIFLAGS=-Zmiri-disable-isolation \
  RUSTFLAGS="-C target-feature=+avx2" \
  "${MIRI_TEST[@]}" -q -p teseladb-search --lib --target x86_64-unknown-linux-gnu -- segment::lanes segment::bitpack
# The byte kernels of text analysis (011 FR-028), on the host and interpreted on x86_64.
gate "1. Miri on the byte kernels of search (host)" env MIRIFLAGS=-Zmiri-disable-isolation \
  "${MIRI_TEST[@]}" -q -p teseladb-search --lib -- byte_simd::
gate "1. Miri on the byte kernels of search (x86_64, SSE2)" env MIRIFLAGS=-Zmiri-disable-isolation \
  "${MIRI_TEST[@]}" -q -p teseladb-search --lib --target x86_64-unknown-linux-gnu -- byte_simd::
gate "1. Miri on the byte kernels of search (x86_64, AVX2)" env MIRIFLAGS=-Zmiri-disable-isolation \
  RUSTFLAGS="-C target-feature=+avx2" \
  "${MIRI_TEST[@]}" -q -p teseladb-search --lib --target x86_64-unknown-linux-gnu -- byte_simd::
# The CPU paths of the generic crates (D-169): hashes, AES and carry-less multiplication, and the
# BSON search for the end of a name, on the host and interpreted for x86_64.
miri_arch() { # [target]
  local c
  for c in teseladb-hash teseladb-bson; do
    # Interpreted x86_64 has AVX2 only when the target asks for it, as the CPUs of the releases have.
    MIRIFLAGS=-Zmiri-disable-isolation RUSTFLAGS=${1:+-Ctarget-feature=+avx2} \
      "${MIRI_TEST[@]}" -q -p "$c" --lib ${1:+--target "$1"} -- arch:: || return 1
  done
  # crypto's arch module has no tests of its own: its accelerated paths are compared with the portable ones there.
  # Miri has no AArch64 crypto instructions (AES, SHA, CRC32), so those run only interpreted for x86_64.
  [[ -n ${1:-} ]] || return 0
  for c in teseladb-hash teseladb-crypto; do
    MIRIFLAGS=-Zmiri-disable-isolation "${MIRI_TEST[@]}" -q -p "$c" --test accel --target "$1" || return 1
  done
}
gate "1. Miri on the arch modules of hash, crypto and BSON (host)" miri_arch
gate "1. Miri on the arch modules of hash, crypto and BSON (x86_64)" miri_arch x86_64-unknown-linux-gnu
# The columns of the native SQL (025 FR-010): a system crate, whose buffers and kernels are unsafe code. Its
# tests run in stretches at once (scripts/miri-columns.sh).
gate "1. Miri on the columns of the SQL" scripts/miri-columns.sh
# The two modules of the plan with unsafe code (D-151), under Miri: the hashing of the values of a column and the
# spreading of selected values back to their places.
gate "1. Miri on the hashing of columns of the SQL plan" env MIRIFLAGS=-Zmiri-disable-isolation \
  "${MIRI_TEST[@]}" -q -p teseladb-sqlplan --lib -- common::hash_utils:: physical_common::utils::
# The SIMD kernels of the static model and the math kernels of the graph executor (026 FR-007, FR-130), with the
# scalar kernels, on the host and interpreted on x86_64 with SSE2 and with AVX2.
gate "1. Miri on the embeddings (026)" scripts/miri-embed.sh
gate "1. Miri on the graph executor (026)" scripts/miri-infer.sh
gate "2. tests of check-deps" scripts/tests/check_deps_test.sh
gate "2. tests of miri-embed and miri-infer" scripts/tests/miri_embed_infer_test.sh
gate "2. tests of infer-conformance" scripts/tests/infer_conformance_test.sh
gate "2. tests of embed-phase-close" scripts/tests/embed_phase_close_test.sh
gate "2. tests of check-sql-import" scripts/tests/check_sql_import_test.sh
gate "2. tests of check-rel-import" scripts/tests/check_rel_import_test.sh
gate "2. tests of rel-regress" scripts/tests/rel_regress_test.sh
gate "2. tests of check-engine" scripts/tests/check_engine_test.sh
gate "2. tests of check-embed-import and check-runtime-import" scripts/tests/check_import_origin_test.sh
gate "2. tests of fetch-pinned" scripts/tests/fetch_pinned_test.sh
gate "2. tests of the list of embedding weights" scripts/tests/embed_weights_test.sh
gate "2. tests of the list of exported embedding graphs" scripts/tests/embed_exported_test.sh
gate "2. tests of miri-columns" scripts/tests/miri_columns_test.sh
gate "2. tests of the check of the release images" scripts/tests/check_image_test.sh
gate "2. tests of the GitHub release" scripts/tests/github_release_test.sh
gate "2. tests of the local image of the node" scripts/tests/local_image_test.sh
gate "2. tests of the rolling upgrade's check" scripts/tests/upgrade_check_test.sh
gate "2. tests of test-x86_64" scripts/tests/test_x86_64_test.sh
gate "2. tests of the platform check of the install script" scripts/tests/install_platform_test.sh
gate "2. tests of final-phase" scripts/tests/final_phase_test.sh
gate "2. tests of final-phase on Linux" scripts/tests/final_phase_linux_test.sh
gate "2. tests of the cleanup of earlier test builds" scripts/tests/prune_test_builds_test.sh
gate "2. tests of the room made for a build of tests" scripts/tests/free_test_builds_test.sh
gate "3. simulated crashes of teseladb-raftlog (2,000 seeds × 3 lives)" env TESELADB_RAFTLOG_CRASH_SEEDS=2000 \
  cargo test -q --offline --release -p teseladb-raftlog --test crash_sim
gate "3. LSM crashes (10,000 seeds × 3 lives, 004 SC-001)" env TESELADB_LSM_CRASH_SEEDS=10000 \
  cargo test -q --offline --release -p teseladb-lsm --test crash
gate "3. real crashes with SIGKILL (50 kills)" env TESELADB_KILL_ROUNDS=50 \
  scripts/test-linux.sh --release --test crash_real teseladb-io
gate "3. real crashes of log and LSM with SIGKILL (50 kills, 004)" env TESELADB_KILL_ROUNDS=50 \
  scripts/test-linux.sh --release --test crash_real_lsm teseladb-io
gate "3. tests on x86_64 Linux" scripts/test-x86_64.sh
gate "3. conformance cases with each math kernel forced, and the table of operators (026 FR-128, SC-019)" \
  scripts/infer-conformance.sh
gate "3. vectors of the static model with each kernel on Linux (026 FR-026, FR-027)" \
  scripts/test-linux.sh --test vectors --test row_sums teseladb-embed
gate "3. tests on the Linux kernel, io_uring included (012, 023 FR-007)" \
  scripts/test-linux.sh "${LINUX_CRATES[@]}"
gate "3. the release binary links no gnutls, c-ares, hwloc or DPDK (023 SC-015)" scripts/test-linux.sh --needed
gate "3. TLS interoperability with openssl and curl (013 FR-019)" scripts/tls-interop.sh
gate "4. tests of coverage" scripts/tests/coverage_test.sh
gate "4. tests of the coverage of a set of commits" scripts/tests/coverage_of_commits_test.sh
long_gate() {
  if [[ ${TESELADB_CI_LONG:-1} == 0 ]]; then
    echo "== gate: $1: run by scripts/final-phase.sh (TESELADB_CI_LONG=0)"
  else
    gate "$@"
  fi
}
long_gate "4. coverage (95 % per crate)" env TESELADB_COV_MIN=95 scripts/coverage.sh
if [[ $(uname -s) != Linux ]]; then
  long_gate "4. coverage of the Linux-only crates, the engine included (95 %, 023 FR-040)" \
    env TESELADB_COV_MIN=95 TESELADB_COV_LINUX=1 scripts/coverage.sh
fi

gate "5. tests of sim-mutants" scripts/tests/sim_mutants_test.sh
long_gate "5. faulty variants, each caught by its checker (002 SC-002)" scripts/sim-mutants.sh
gate "5. simulator (200 seeds of every workload)" cargo run -q --offline --release -p teseladb-sim -- \
  --seeds 200 --workload all --jobs "$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)"
# The end-to-end battery with the real drivers and the chaos runs live in teseladb-compat (D-170).
gate "7. tests of tlc" scripts/tests/tlc_test.sh
long_gate "7. TLC (every model, writes spec/tla/RESULTS.md)" scripts/tlc.sh --all
if [[ ${TESELADB_BENCH:-0} == 1 ]]; then
  # 002 replaces it with `reference` and its baseline. The bench runs on Linux only (023 FR-007).
  if [[ $(uname -s) != Linux ]]; then
    echo "ci: TESELADB_BENCH=1 measures on a Linux host with NVMe and io_uring, not on $(uname -s)" >&2
    exit 1
  fi
  gate "8. performance" cargo run -q --offline --release -p teseladb-bench -- --scenario raftlog
fi
echo "ci: all gates OK"

#!/usr/bin/env bash
# The tests of teseladb-embed under Miri (026 FR-007, T027), in stretches that run at once. The crate's unsafe code is
# the SIMD kernels of the static model (D-151, UNSAFE_MODULES of scripts/check-deps.sh); every kernel has a scalar
# version and its tests compare the two, so each stretch runs the scalar kernels and the SIMD ones of its build.
# The interpreter has the SIMD instructions of x86_64 and few of aarch64: on the host the kernels the build chooses
# run, with the tests outside the crate (`--tests`, which needs no tests/ folder), and two stretches interpret the
# x86_64 ones, SSE2 by default and AVX2 with FMA in a build directory of their own so that the two builds do not
# rebuild each other's crate with their different flags. The gate runs in the Linux container, so the target is the
# Linux one. How the stretches run: scripts/miri-stretches.sh.
# Four sets of tests stay out of the stretches, by name (WHOLE_MODEL_TESTS), and run natively in every gate: they
# compare whole pinned models, which the interpreter would take months over. tests/pinned_originals.rs (`pinned::`)
# and tests/import_sources.rs read the originals of hundreds of megabytes; the `graph_*_gives_the_reference_ids` tests
# of tests/tokenizer_reference.rs hash every pinned `tokenizer.json` to find theirs and read files of up to 25 MB (the
# BPE one took 1,048 s natively at opt-level 0); import::tests::a_sparse_model_takes_the_vocabulary_limit… imports a
# sparse model of 30,522 terms, over the dimension limit by its rule. Their unsafe paths are covered under Miri by
# smaller tests: the kernels of the static model by static_model::kernels::tests, static_model::file::tests and
# static_model::tests; the conversion of a row of the list (digests, import, the graph's run on the kernels of the
# binary) by import::tests::listed_convert over a static, a graph and a sparse row built in the test; the import of
# graphs with dynamic quantization by import::tests; the graph tokenizers by import::tests::graph_tokenizer and the
# fuzz targets; SHA-256 by cache::tests and weights::tests; and the kernels of the graph executor by
# scripts/miri-infer.sh.
#   scripts/miri-embed.sh [<dir>]
set -uo pipefail

cd "$(dirname "$0")/.." || exit 1
MIRI_LABEL=miri-embed
MIRI_PACKAGES=(-p teseladb-embed)
X86=x86_64-unknown-linux-gnu
AVX2="RUSTFLAGS=-Ctarget-feature=+avx2,+fma CARGO_TARGET_DIR=target/miri-avx2"
WHOLE_MODEL_TESTS=(
  pinned::
  reads_the_configuration_and_the_tokenizer_of_a_published_static_model
  reads_the_tokenizer_of_a_published_cross_encoder
  graph_wordpiece_uncased_a_gives_the_reference_ids
  graph_wordpiece_uncased_b_gives_the_reference_ids
  graph_wordpiece_uncased_c_gives_the_reference_ids
  graph_wordpiece_multilingual_gives_the_reference_ids
  graph_unigram_multilingual_gives_the_reference_ids
  graph_bpe_multilingual_gives_the_reference_ids
  a_sparse_model_takes_the_vocabulary_limit_and_a_dense_one_the_dimension_limit
)
WHOLE_MODELS=$(printf -- '--skip %s ' "${WHOLE_MODEL_TESTS[@]}")
WHOLE_MODELS=${WHOLE_MODELS% }
BUILDS=(
  "--tests"
  "--target $X86 --lib"
  "$AVX2 --target $X86 --lib"
)
STRETCHES=(
  "host|--tests -- $WHOLE_MODELS"
  "sse2|--target $X86 --lib -- $WHOLE_MODELS"
  "avx2|$AVX2 --target $X86 --lib -- $WHOLE_MODELS"
  "examples|--doc"
)
# shellcheck source=scripts/miri-stretches.sh
. scripts/miri-stretches.sh
run_stretches "${1:-$(mktemp -d)}"

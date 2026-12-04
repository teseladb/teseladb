#!/usr/bin/env bash
# The code translated for the graph executor is accounted for, file by file (026 FR-116, FR-129, T051): every file of
# scripts/runtime-import.txt carries its origin header and has its row in import/runtime-files.tsv of the
# specification, and every file of teseladb-infer, teseladb-infer-ops and teseladb-infer-math with an origin header is
# on that list. How: scripts/import-origin.sh.
#   scripts/check-runtime-import.sh
set -euo pipefail
exec "$(dirname "$0")/import-origin.sh" check-runtime-import scripts/runtime-import.txt runtime-files.tsv \
  teseladb-infer teseladb-infer-ops teseladb-infer-math

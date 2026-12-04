#!/usr/bin/env bash
# The code brought into teseladb-embed is accounted for, file by file (026 FR-006, T043): every file of
# scripts/embed-import.txt carries its origin header and has its row in import/files.tsv of the specification, and
# every file of the crate with an origin header is on that list. How: scripts/import-origin.sh.
#   scripts/check-embed-import.sh
set -euo pipefail
exec "$(dirname "$0")/import-origin.sh" check-embed-import scripts/embed-import.txt files.tsv teseladb-embed

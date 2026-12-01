#!/usr/bin/env bash
# The closure of a phase of the native SQL (025 T013, T044, T092, T124, T164) or of its final tasks (T211 to T214,
# T216, T217), development only, or the closing criteria of its performance campaign (`campaign`, or one campaign
# task such as T089), in one command: it reads the results the long jobs left (the runners' series in
# teseladb-runs, the measures, sqllogictest's report, the differentials, the coverage reports, the simulator's and
# the fuzzing's logs, the gates' logs), runs none of them, and prints a pass/fail table of every clause of the task,
# naming the evidence a failed clause misses. Where each result is read from, and how to point elsewhere:
# scripts/sql_phase_close.py.
#   scripts/sql-phase-close.sh <task|phase0..phase4|final|development|campaign|all>... [options]
# Exit 0 when every clause passes, 1 when one fails, 2 for a wrong invocation.
set -euo pipefail
exec python3 -I "$(cd "$(dirname "$0")" && pwd)/sql_phase_close.py" "$@"

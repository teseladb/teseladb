#!/usr/bin/env bash
# Tests of scripts/final-phase.sh: the dry run lists every long job of the final phase in the
# order of the plan with its parameters and estimate, the jobs it names exist in the tree (fuzzing
# targets, simulator workloads, benchmark scenarios, scripts), nothing it runs starts a CI runner
# or a deployment, and a run keeps its state so that a second run resumes where the first stopped.
# The runs use a table of fake phases (FINAL_PHASE_TABLE) in a temporary directory under target/.
#   scripts/tests/final_phase_test.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

mkdir -p target
WORK=$(mktemp -d "$PWD/target/final-phase-test.XXXXXX")
trap 'find "$WORK" -depth -delete' EXIT
passed=0
failed=0

check() {
  if [[ $2 -eq 0 ]]; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAILED: $1"
    [[ -n ${3:-} ]] && echo "$3"
  fi
}
yes_if() { if "$@"; then echo 0; else echo 1; fi; }

# The dry run: every phase, in the plan's order, and no run directory.
out=$(FINAL_REPORTS="$WORK/dry" scripts/final-phase.sh --dry-run 2>&1) && rc=0 || rc=$?
check "the dry run ends with 0 (exit $rc)" "$rc" "$out"
check "the dry run writes nothing" "$(yes_if test ! -e "$WORK/dry")"
steps=$(awk -F'\t' '$1 ~ /^[0-9]+$/ {print $1}' <<<"$out")
check "the phases follow the plan's steps" "$(yes_if test "$steps" = "$(sort -n <<<"$steps")")" "$steps"
for p in build fuzz mutants tlc ci perf-reference perf-txn perf-contention perf-txn-readers \
  integrity-sim-heavy-200; do
  check "the dry run lists $p" "$(yes_if grep -q "	$p	" <<<"$out")"
done
# 002 T034 and 008 T014, T025: the scenarios of their measures, repeated on an idle machine.
for s in reference txn contention txn-readers; do
  check "the performance phase measures $s with its repetitions" \
    "$(yes_if grep -qE "perf_bench [0-9]+ 5 $s --duration 60s" <<<"$out")"
done
while IFS= read -r w; do
  for plan in none light default heavy; do
    check "the dry run sweeps $w with $plan" "$(yes_if grep -q "	sim-$w-$plan	" <<<"$out")"
  done
done < <(grep -o 'register_workload("[a-z0-9-]*"' tools/teseladb-sim/src/registry.rs | cut -d'"' -f2)
for d in crates/*/ tools/*/; do
  [[ -f $d/Cargo.toml ]] || continue
  c=$(basename "$d")
  check "the dry run measures the coverage of $c" "$(yes_if grep -q "	coverage-$c	" <<<"$out")"
done
check "the fuzzing lasts 24 h per target" "$(yes_if grep -q "fuzz_run 86400 " <<<"$out")"
check "special-collections takes 5000 seeds (015 T018)" \
  "$(yes_if grep -q -- "--workload special-collections --plan default --seeds 5000" <<<"$out")"
for w in sql sql-exchange sql-archive non-voting; do
  check "$w takes 5000 seeds (025 T213)" "$(yes_if grep -q -- "--workload $w --plan default --seeds 5000" <<<"$out")"
done
check "the dry run gives a total estimate" "$(yes_if grep -q "^total: " <<<"$out")"

# Every fuzzing target of the tree is in the table with FINAL_FUZZ_ALL=1.
all=$(FINAL_FUZZ_ALL=1 scripts/final-phase.sh --dry-run 2>&1)
while IFS= read -r f; do
  crate=$(cut -d/ -f2 <<<"$f")
  name=$(basename "$f" .rs)
  [[ $f == */src/* ]] && name=lib
  check "the fuzzing target $f is in the table" "$(yes_if grep -q "$crate:$name" <<<"$all")"
done < <(grep -rl TESELADB_FUZZ_SECS crates tools | grep '\.rs$' | sort)

# What the phases name exists: benchmark scenarios and scripts.
while IFS= read -r s; do
  check "the benchmark has the scenario $s" "$(yes_if grep -q "\"$s\"" tools/teseladb-bench/src/scenarios/mod.rs)"
done < <(grep -oE 'perf_bench [0-9]+ [^ ]+ [a-z0-9-]+' <<<"$all" | cut -d' ' -f4 | sort -u)
while IFS= read -r s; do
  check "$s is an executable script" "$(yes_if test -x "$s")"
done < <(grep -oE 'scripts/[A-Za-z0-9_/.-]+\.sh' <<<"$all" | sort -u)

# Nothing starts a runner or a deployment, in the commands nor in the script.
forbidden='git push|gh (workflow|run|pr|release)|docker push|terraform|tofu |nomad |kubectl|helm |aws |vault |consul '
check "no command starts a runner or a deployment" "$(yes_if test -z "$(grep -E "$forbidden" <<<"$all" || true)")"
check "the script has no such command" \
  "$(yes_if test -z "$(grep -vE '^\s*#' scripts/final-phase.sh | grep -E "$forbidden" || true)")"

# --quick: minimal parameters for a short check of each kind.
quick=$(scripts/final-phase.sh --dry-run --quick 2>&1)
check "--quick fuzzes for seconds" "$(yes_if grep -q "fuzz_run 5 " <<<"$quick")"
check "--quick sweeps two seeds" "$(yes_if grep -q -- "--plan heavy --seeds 2 " <<<"$quick")"

# A run of fake phases: b fails the first time; the run goes on, keeps the state and resumes.
table=$WORK/table.tsv
printf '%s\t%s\t%s\t%s\n' \
  1 a 1 "echo a >>$WORK/count; echo ran-a >\"\$PHASE_DIR/out.txt\"" \
  2 b 1 "echo b >>$WORK/count; test -e $WORK/fixed" \
  3 c 1 "echo c >>$WORK/count" >"$table"
run() { FINAL_PHASE_TABLE=$table FINAL_REPORTS="$WORK/reports" scripts/final-phase.sh "$@" 2>&1; }
out=$(run) && rc=0 || rc=$?
first=$(basename "$(find "$WORK/reports" -mindepth 1 -maxdepth 1)")
check "a failed phase makes the run fail (exit $rc)" "$(yes_if test "$rc" = 1)" "$out"
check "the run goes on after a failure" "$(yes_if test "$(tr -d '\n' <"$WORK/count")" = abc)"
check "the run directory carries the date" "$(yes_if grep -qE '^[0-9]{4}-[0-9]{2}-[0-9]{2}_[0-9]{6}$' <<<"$first")" "$first"
check "each phase leaves its log" "$(yes_if test -f "$WORK/reports/$first/b.log")"
check "a phase writes into its own folder" "$(yes_if grep -q ran-a "$WORK/reports/$first/a/out.txt")"
check "the state says which phase failed" "$(yes_if grep -qE '^b	failed' "$WORK/reports/$first/state.tsv")"
touch "$WORK/fixed"
out=$(run) && rc=0 || rc=$?
check "the resumed run ends with 0 (exit $rc)" "$rc" "$out"
check "the resumed run only repeats the failed phase" "$(yes_if test "$(tr -d '\n' <"$WORK/count")" = abcb)"
check "the resumed run uses the same directory" "$(yes_if test "$(find "$WORK/reports" -mindepth 1 -maxdepth 1)" = "$WORK/reports/$first")"
check "a finished run is marked" "$(yes_if test -f "$WORK/reports/$first/finished")"
check "the summary lists every phase" "$(yes_if test "$(grep -cE '	ok	' "$WORK/reports/$first/summary.txt")" = 3)"
rm "$WORK/fixed"
sleep 1
out=$(run --stop-on-failure) && rc=0 || rc=$?
check "after a finished run a new one starts" "$(yes_if test "$(find "$WORK/reports" -mindepth 1 -maxdepth 1 | wc -l | tr -d ' ')" = 2)"
check "--stop-on-failure stops at the failure" "$(yes_if test "$(tr -d '\n' <"$WORK/count")" = abcbab)"
out=$(run --new --only c) && rc=0 || rc=$?
check "--only runs that phase (exit $rc)" "$(yes_if test "$(tr -d '\n' <"$WORK/count")" = abcbabc)" "$out"
out=$(run --new --from b) && rc=0 || rc=$?
check "--from starts there" "$(yes_if test "$(tr -d '\n' <"$WORK/count")" = abcbabcbc)"
out=$(run --only nope) && rc=0 || rc=$?
check "an unknown phase is a usage error (exit $rc)" "$(yes_if test "$rc" = 2)"
out=$(run --bogus) && rc=0 || rc=$?
check "an unknown option is a usage error (exit $rc)" "$(yes_if test "$rc" = 2)"

# The closures of 025 (scripts/sql-phase-close.sh) read the results the long jobs leave and run none of them:
# with a complete set of result files every clause passes; with one piece missing or wrong, its closure fails and
# names what is missing. The sets come from scripts/tests/sql_phase_close_fixtures.py.
fixtures() { # dir [--break name]...: a set of result files, and the options that point at it in close_args
  local dir=$1
  shift
  python3 -I scripts/tests/sql_phase_close_fixtures.py "$dir" "$@"
  close_args=()
  while IFS= read -r a; do close_args+=("$a"); done <"$dir/args"
}
row_says() { # closure text: a failed row of that closure in $out holds the text
  grep -E "^$1 +FAIL " <<<"$out" | grep -F -- "$2" >/dev/null
}
fixtures "$WORK/close-ok"
out=$(scripts/sql-phase-close.sh all "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "every closure passes with every result there (exit $rc)" "$rc" "$out"
check "the table has a row for each clause, all passed" \
  "$(yes_if test "$(grep -cE '^T[0-9]{3} +pass ' <<<"$out")" = 41)" "$out"
check "the table names no failure" "$(yes_if test -z "$(grep -E '^T[0-9]{3} +FAIL ' <<<"$out" || true)")" "$out"
for closure in T013 T044 T092 T124 T164 T211 T212 T213 T214 T216 T217 \
  T005 T042 T087 T088 T089 T118 T119 T121 T123 T127 T129 T131 T163 T215; do
  check "the table has the clauses of $closure" "$(yes_if grep -qE "^$closure +pass " <<<"$out")"
done
out=$(scripts/sql-phase-close.sh phase2 "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "a phase names its closure (exit $rc)" "$(yes_if test "$rc" = 0 -a "$(grep -cE '^T092 ' <<<"$out")" = 2)" "$out"
check "a phase lists only its closure" "$(yes_if test "$(grep -cE '^T[0-9]{3} ' <<<"$out")" = 2)" "$out"
out=$(scripts/sql-phase-close.sh final "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "final takes T211 to T214, T216 and T217 (exit $rc)" \
  "$(yes_if test "$rc" = 0 -a "$(grep -cE '^T21[1-46-7] ' <<<"$out")" = 10 -a "$(grep -cE '^T[0-9]{3} ' <<<"$out")" = 10)" "$out"

# The closures of tasks.md check the development only; the measurement clauses they named are the campaign's
# closing criteria, each under the campaign task whose measure it reads and naming the closure it came from.
out=$(scripts/sql-phase-close.sh development "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "development takes the 21 clauses of the closures of tasks.md (exit $rc)" \
  "$(yes_if test "$rc" = 0 -a "$(grep -cE '^T[0-9]{3} +pass ' <<<"$out")" = 21)" "$out"
check "development names no campaign task" \
  "$(yes_if test -z "$(grep -E '^T(005|042|087|088|089|118|119|121|123|127|129|131|163|215) ' <<<"$out" || true)")" "$out"
check "development names no measurement clause" \
  "$(yes_if test -z "$(grep -E 'reference published|equal or better|not worse|scale with|volume:|R12:|cycle under|research.md:|a non-voting node|node at rest'<<<"$out" || true)")" "$out"
out=$(scripts/sql-phase-close.sh campaign "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "campaign takes the 20 closing criteria of the campaign (exit $rc)" \
  "$(yes_if test "$rc" = 0 -a "$(grep -cE '^T[0-9]{3} +pass ' <<<"$out")" = 20)" "$out"
check "campaign names no closure of tasks.md as its task" \
  "$(yes_if test -z "$(grep -E '^T(013|044|092|124|164|21[1-46-7]) ' <<<"$out" || true)")" "$out"
while IFS='|' read -r task origin text; do
  check "$task holds '$text' from $origin" "$(yes_if grep -qE "^$task +pass +$text.*, from $origin " <<<"$out")" "$out"
done <<'MOVED'
T005|T013|reference published
T042|T044|compile-and-test cycle
T087|T092|time equal or better
T088|T092|R12: sqlStepBudgetMicros
T088|T092|R12: sqlShares
T089|T092|the load with SQL not worse
T118|T124|scale with cores and nodes
T119|T124|volume: four times the memory
T121|T124|R12: sqlExchangeCreditBytes
T123|T124|the load with the join not worse
T127|T164|dump and compaction with nested
T129|T164|dump and compaction with dictionary
T131|T164|dump and compaction with wide
T163|T164|the load with the archive's work
T215|T217|research.md: results of the measures
MOVED
check "T215's own criteria name no other closure" \
  "$(yes_if test "$(grep -E '^T215 ' <<<"$out" | grep -vc ', from ')" = 4)" "$out"
for closure in T013 T044 T092 T124 T164 T217; do
  out=$(scripts/sql-phase-close.sh "$closure" "${close_args[@]}" 2>&1) && rc=0 || rc=$?
  check "$closure lists no clause from another task (exit $rc)" \
    "$(yes_if test "$rc" = 0 -a -z "$(grep -E '^T[0-9]{3} ' <<<"$out" | grep -vE "^$closure " || true)")" "$out"
done
out=$(scripts/sql-phase-close.sh T088 T215 "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "campaign tasks are selected one by one (exit $rc)" \
  "$(yes_if test "$rc" = 0 -a "$(grep -cE '^T088 ' <<<"$out")" = 2 -a "$(grep -cE '^T215 ' <<<"$out")" = 5)" "$out"
# Without any measure the development closures still close, and the campaign names each missing series.
fixtures "$WORK/close-no-measures" --break no-measures
out=$(scripts/sql-phase-close.sh development "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "the development closes without the campaign's measures (exit $rc)" "$rc" "$out"
out=$(scripts/sql-phase-close.sh campaign "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "the campaign fails without its measures (exit $rc)" "$(yes_if test "$rc" = 1)" "$out"
check "without measures no campaign criterion passes" \
  "$(yes_if test "$(grep -cE '^T[0-9]{3} +FAIL ' <<<"$out")" = 20)" "$out"
out=$(scripts/sql-phase-close.sh T999 "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "an unknown closure is a usage error (exit $rc)" "$(yes_if test "$rc" = 2)" "$out"
out=$(scripts/sql-phase-close.sh T164 --left-out cheese "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "an unknown piece is a usage error (exit $rc)" "$(yes_if test "$rc" = 2)" "$out"

# Nothing at all: each clause fails and says what is missing, and the script still ends with its table.
out=$(scripts/sql-phase-close.sh all --runs "$WORK/none" --compat "$WORK/none" --specs "$WORK/none" \
  --final-run "$WORK/none" --evidence "$WORK/none" --sim "$WORK/none" --fuzz "$WORK/none" \
  --coverage "$WORK/none/report.txt" --log "$WORK/none/x.log" --code "$WORK/none" 2>&1) && rc=0 || rc=$?
check "without results every closure fails (exit $rc)" "$(yes_if test "$rc" = 1)" "$out"
check "without results no clause passes" "$(yes_if test "$(grep -cE '^T[0-9]{3} +FAIL ' <<<"$out")" = 41)" "$out"
check "a missing result is named as missing" "$(yes_if grep -q 'missing: ' <<<"$out")" "$out"

# One piece broken: <break> <closure> <text its row names>.
while IFS='|' read -r broken closure says; do
  fixtures "$WORK/close-$broken" --break "$broken"
  out=$(scripts/sql-phase-close.sh "$closure" "${close_args[@]}" 2>&1) && rc=0 || rc=$?
  check "$broken fails $closure (exit $rc)" "$(yes_if test "$rc" = 1)" "$out"
  check "$broken: the failed row of $closure names $says" "$(yes_if row_says "$closure" "$says")" "$out"
done <<'CASES'
reference-c8|T005|operators-s1-c8 not published
plan-differs|T044|plans differ for op_scan_filter
coverage-low|T044|teseladb-sqlfn
cycle-slow|T042|700.1 s
lock-third-party|T044|itoa
slow-operator|T087|slower than the reference in op_scan_filter
sim-fail|T092|sim-sql-default.log seed 7
sim-short|T124|sql-exchange has 150 seeds
slt-failure|T124|b.slt
scale|T118|more than a fifth
piece-worse|T129|--left-out dictionary
fuzz-short|T211|teseladb-sqlparse/parse_fuzz: ran 3600 s
fuzz-missing|T211|teseladb-io/sql_frames_fuzz: no log
miri-failed|T212|failed: bigint
mutant-undetected|T213|NOT DETECTED learner_counts
battery-new-difference|T214|crud-read step 2 n
battery-rerun-new|T214|search-timing step 0 code
no-nonvoting|T215|non-voting node
parser-defect|T216|1 defect
traceability|T217|check-traceability.sh
budget-steps|T088|sqlStepBudgetMicros = 400: its steps break SC-006
options-starting|T088|does not give sqlShares = 100 as its value
credit-missing|T121|credit16777216
CASES
# A measure that fails leaves the development closure it came from closed.
while IFS='|' read -r broken closure; do
  fixtures "$WORK/close-dev-$broken" --break "$broken"
  out=$(scripts/sql-phase-close.sh "$closure" "${close_args[@]}" 2>&1) && rc=0 || rc=$?
  check "$broken does not fail $closure (exit $rc)" "$rc" "$out"
done <<'CASES'
reference-c8|T013
cycle-slow|T044
slow-operator|T092
budget-steps|T092
scale|T124
credit-missing|T124
piece-worse|T164
CASES
# The values R12 fixes are read from the sweeps: the largest budget that keeps find_id within the noise, the most
# shares with no indicator worse, and the credit of the fastest join.
fixtures "$WORK/close-r12"
out=$(scripts/sql-phase-close.sh T088 T121 "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "the sweeps fix the budget at 400 (exit $rc)" "$(yes_if grep -qE '^T088 +pass .*sqlStepBudgetMicros = 400 ' <<<"$out")" "$out"
check "the sweeps fix the shares at 100" "$(yes_if grep -qE '^T088 +pass .*sqlShares = 100 ' <<<"$out")" "$out"
check "the sweep fixes the credit at 4 MiB" "$(yes_if grep -qE '^T121 +pass .*sqlExchangeCreditBytes = 4194304 ' <<<"$out")" "$out"
# A piece that comes out worse closes its campaign task once it is declared left out (FR-059).
fixtures "$WORK/close-left-out" --break piece-worse
out=$(scripts/sql-phase-close.sh T129 --left-out dictionary "${close_args[@]}" 2>&1) && rc=0 || rc=$?
check "a worse piece left out closes its campaign task (exit $rc)" "$rc" "$out"
check "the piece left out is named" "$(yes_if grep -q 'dictionary left out' <<<"$out")" "$out"
# The only command the closures start is git, to read the history of the ported fixes.
check "the closures run no long job" \
  "$(yes_if test -z "$(grep -E 'subprocess\.|os\.system|os\.exec' scripts/sql_phase_close.py | grep -vE '^import|"git"' || true)")"

echo "final-phase tests: $passed passed, $failed failed"
[[ $failed -eq 0 ]]

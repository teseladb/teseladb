#!/usr/bin/env python3
"""The closures of the phases of the native SQL (025 T013, T044, T092, T124, T164) and of its final tasks (T211 to
T214, T216, T217), and the closing criteria of its performance campaign, each one command: it reads the results the
long jobs left, runs none of them, checks every clause and prints a table with each clause passed or failed and, for
a failed one, the evidence missing.

    scripts/sql-phase-close.sh <closure>... [options]

The closures of tasks.md check the development only (rows equal to the original, plans, seeds, sqllogictest,
coverage, Miri, the drivers' battery, scope, origin, traceability). Their measurement clauses (the reference, time
against it, the load against its control, scale, volume, the R12 sweeps, the compile-and-test cycle, the campaign's
series in research.md) are the closing criteria of the campaign (teseladb-specs docs/campanas/
025-campana-rendimiento.md): each runs under the campaign task whose measure it reads and names the closure it came
from.

<closure> is a closure of tasks.md (T013, T044, T092, T124, T164, T211 ... T214, T216, T217), a phase (phase0 ...
phase4), `final` (T211 to T214, T216, T217), `development` (every closure of tasks.md), a campaign task (T005, T042,
T087, T088, T089, T118, T119, T121, T123, T127, T129, T131, T163, T215), `campaign` (all of them) or `all`
(development and campaign). Where the results are, each overridable (repeatable options replace their defaults):

  --runs DIR          teseladb-runs (TESELADB_RUNS, or beside this repository): sql/reference, sql/series and
                      sql/load, as sql_record.py of teseladb-runs publishes the runners' series
  --compat DIR        teseladb-compat (TESELADB_COMPAT_DIR, or beside): the corpus's list of queries
  --specs DIR         teseladb-specs (TESELADB_SPECS, or beside): files.tsv, slt-scope.tsv, import-scope.md,
                      options-metrics.md, docs/origen.md and research.md of spec 025
  --measures DIR      what the runners leave outside teseladb-runs (<compat>/out/sql/measures): t088's steps,
                      t090, t119
  --slt FILE          sqllogictest's report of sql/slt/slt.py --out (<compat>/out/sql/slt/report.json)
  --differential DIR  the differential's reports (<compat>/out/sql/differential/differential-<group>-c<n>.json)
  --plans DIR         the plans of sql/plans/plans.sh (<compat>/sql/plans/out)
  --parser-diff FILE  parser-differential.tsv (<compat>/sql/reference/differential/parser/out)
  --final-run DIR     a run of scripts/final-phase.sh (the latest under FINAL_REPORTS or target/final-phase)
  --evidence DIR      the logs kept by hand (target/sql-close): *.log (gates, Miri, faulty variants,
                      traceability), cycle.txt (`time -p` of the cycle), battery-before.txt, battery-after.txt
  --sim DIR           logs of teseladb-sim (the final run and <evidence>/sim)
  --fuzz DIR          logs of the fuzzing (the final run's fuzz/ and target/fuzz-025)
  --coverage FILE     report.txt of scripts/coverage.sh (the final run's, target/coverage, target/coverage-linux)
  --log FILE          logs whose lines say what passed (<evidence>/*.log, the final run's ci.log and mutants.log)
  --cycle FILE        the compile-and-test cycle as `time -p` prints it (<evidence>/cycle.txt)
  --battery-before FILE, --battery-after FILE   report.txt of tests/compat/run.sh before 025 and now
  --battery-reruns DIR  reruns of single scenarios, <before|after>-<n>-<scenario>.txt (<evidence>/battery-reruns)
  --code DIR          the code checkout whose history holds the ported fixes (this repository)
  --left-out PIECE    a piece of the column blocks (nested, dictionary, wide) that stays out (FR-059)

Exit 0 when every clause passes, 1 when one fails, 2 for a wrong invocation.
"""

import argparse
import re
import subprocess
import sys
from pathlib import Path
from typing import Callable, NamedTuple

sys.path.insert(0, str(Path(__file__).resolve().parent))  # -I leaves the script's folder out

from sql_close_evidence import (ROOT, Evidence, missing, read_json, read_text,  # noqa: E402
                                read_tsv, spanish)

PHASE1_CRATES = ("teseladb-sqlparse", "teseladb-sqlplan", "teseladb-columns", "teseladb-sqlfn")
NINE_CRATES = PHASE1_CRATES + ("teseladb-sqlexec", "teseladb-parquet", "teseladb-objstore", "teseladb-sql",
                               "teseladb-sqlwire")
BROUGHT_CRATES = PHASE1_CRATES + ("teseladb-sqlexec", "teseladb-parquet")
COVERAGE_MIN = 95.0
CYCLE_MAX_SECONDS = 600
FUZZ_SECONDS = 86400
PHASE_SEEDS, FINAL_SEEDS = 200, 5000
# The simulator's SQL family (FR-088): the statements against their aggregation, the exchange between nodes, the
# archive and the permanent learners; and the faulty variants it has to catch.
SQL_WORKLOADS = ("sql", "sql-exchange", "sql-archive", "non-voting")
SQL_VARIANTS = ("sql_fragment_other_mark", "sql_exchange_loses_batch", "sql_receiver_ignores_credit",
                "sql_chunk_applied_twice", "archive_read_before_release", "learner_counts",
                "archive_local_rewrite_loses", "sql_footer_cache_ignores_version", "sql_chunk_unmatched_bit_lost",
                "sql_chunk_end_skipped", "sql_gate_counts_unrecorded_nodes", "sql_open_bottom_up")
CORES = (1, 2, 4, 8)
REFERENCE_SETS = (("operators", "s1"), ("tpch", "sf1"), ("tpch", "sf10"), ("clickbench", "hits"))
PIECES = (("T127", "nested"), ("T129", "dictionary"), ("T131", "wide"))
GATES = ("check-deps: OK", "check-product-names: OK", "check-sql-import: OK", "check-engine: OK")
STAMP = r"\d{8}-\d{4}"
FUZZ_DONE = re.compile(r"^fuzz: \d+ inputs in ([0-9.]+)(s|ms|µs|us|ns)\s*$", re.MULTILINE)
UNITS = {"s": 1.0, "ms": 1e-3, "µs": 1e-6, "us": 1e-6, "ns": 1e-9}
COVERAGE_LINE = re.compile(r"^(\S+)\s+lines\s+([\d.]+) %\s+functions\s+([\d.]+) %\s+branches\s+([\d.]+) %")


# --- clauses shared by several closures ---

def node_label(series):
    configs = [e for e in series.get("entries", []) if e != "reference"]
    return "node" if "node" in configs else (configs[0] if configs else "node")


def against_reference(sid, series, cores, per_query):
    """The problems of a series's node against the reference: SC-004 for each processor count asked."""
    problems = []
    if series.get("clean") is False:
        problems.append(f"{sid} is noisy ({len(series.get('noisy_rounds', []))} measures): measure it at rest again")
    label = node_label(series)
    comparisons = {int(c["cores"]): c for c in series.get("comparisons", [])
                   if c.get("new") == label and str(c.get("base", "")).split(":")[-1] == "reference"}
    for n in cores:
        c = comparisons.get(n)
        if c is None:
            problems.append(f"{sid}: no comparison of {label} with the reference at {n} cores")
            continue
        rows = c.get("rows", [])
        differ = [r["query"] for r in rows if r.get("rows_differ")]
        worse = [r["query"] for r in rows if r.get("verdict") == "worse"]
        if differ:
            problems.append(f"{sid} c{n}: rows differ in {', '.join(differ)}")
        if per_query and worse:
            problems.append(f"{sid} c{n}: slower than the reference in {', '.join(worse)}")
        if c.get("new_sum_ms", 0) > c.get("base_sum_ms", 0):
            problems.append(f"{sid} c{n}: sum {c.get('new_sum_ms')} ms over the reference's {c.get('base_sum_ms')} ms")
    return problems


def check_series_vs_reference(ev, pattern, runner, cores, per_query):
    sid, series = ev.series(pattern)
    if series is None:
        return missing(f"no series {pattern} in {ev.runs}/sql/series", f"run {runner} and publish it")
    problems = against_reference(sid, series, cores, per_query)
    if problems:
        return False, "; ".join(problems)
    return True, f"{sid}: node at or under the reference with {','.join(map(str, cores))} cores"


def load_problems(link):
    comparisons = link.get("comparisons", [])
    if not comparisons:
        return [f"{link.get('id')}: no comparison with its control"]
    return [f"{c['new']} vs {c['base']}: {w['kind']} {w['field']} {w['change_pct']:+.1f} %"
            for c in comparisons for w in c.get("worse", [])]


def check_load(ev, task, runner):
    link = ev.load(task)
    if link is None:
        return missing(f"no load series of {task} in {ev.runs}/sql/load", f"run {runner}")
    problems = load_problems(link)
    if problems:
        return False, f"{link.get('id')} worse than its control: " + "; ".join(problems)
    return True, f"{link.get('id')}: no indicator worse than its control"


def check_sim(ev, workloads, minimum):
    best, fails = ev.sim()
    problems = []
    for w in workloads:
        if fails.get(w):
            problems.append(f"{w} failed ({', '.join(fails[w][:3])})")
        n = best.get(w, (0, None))[0]
        if n < minimum:
            problems.append(f"{w} has {n} seeds passed in one run, {minimum} needed")
    if problems:
        return False, "; ".join(problems) + f" (teseladb-sim --workload <w> --seeds {minimum}, logs in --sim)"
    return True, ", ".join(f"{w} {best[w][0]} seeds ({best[w][1].name})" for w in workloads)


def coverage_rows(ev):
    rows = {}
    for report in ev.coverage:
        for line in (read_text(report) or "").splitlines():
            match = COVERAGE_LINE.match(line)
            if match:
                rows[match.group(1)] = tuple(float(x) for x in match.groups()[1:])
    return rows


def check_coverage(ev, crates):
    rows = coverage_rows(ev)
    absent = [c for c in crates if c not in rows]
    low = [f"{c} ({'/'.join(f'{x:g}' for x in rows[c])})" for c in crates if c in rows
           and min(rows[c]) < COVERAGE_MIN]
    if absent or low:
        parts = ([f"no report of {', '.join(absent)}"] if absent else []) + (
            [f"under {COVERAGE_MIN:g} % (lines/functions/branches): {', '.join(low)}"] if low else [])
        return False, "; ".join(parts) + " (scripts/coverage.sh <crate>)"
    return True, f"{len(crates)} crates at {COVERAGE_MIN:g} % or more of lines, functions and branches"


def check_gates(ev):
    lock = read_text(ev.code / "Cargo.lock")
    if lock is None:
        return missing(f"{ev.code}/Cargo.lock", "the code checkout")
    third = re.findall(r'^name = "([^"]+)"\nversion = "[^"]*"\nsource = ', lock, re.MULTILINE)
    text = ev.logs_text()
    absent = [g for g in GATES if g not in text]
    problems = ([f"Cargo.lock holds packages from outside the workspace: {', '.join(third)}"] if third else []) + (
        [f"no '{g}' in the logs" for g in absent])
    if problems:
        return False, "; ".join(problems) + " (scripts/ci.sh or the gates' chain, its log in --log)"
    return True, "Cargo.lock of the workspace only; " + ", ".join(g.split(":")[0] for g in GATES) + " clean"


# --- T013, phase 0 ---

def check_inventory(ev):
    path = ev.spec / "import/files.tsv"
    rows = read_tsv(path)
    if rows is None:
        return missing(str(path), "scripts/gen-sql-inventory.py of teseladb-specs")
    bad = []
    for r in rows:
        treatment = r.get("treatment") or ""
        if treatment not in ("brought", "rewritten", "out"):
            bad.append(f"{r.get('path')}: treatment '{treatment}'")
        elif treatment == "out" and not r.get("reason"):
            bad.append(f"{r.get('path')}: out without a reason")
        elif treatment != "out" and not (r.get("destination") and r.get("phase")):
            bad.append(f"{r.get('path')}: no destination or phase")
    if bad:
        return False, f"{len(bad)} rows of {path} without their destination, phase or reason, first {bad[0]}"
    return True, f"{len(rows)} files of the original, each with its destination and phase or its reason"


def check_scope_figures(ev):
    scope = read_text(ev.spec / "contracts/import-scope.md")
    files, slt = read_tsv(ev.spec / "import/files.tsv"), read_tsv(ev.spec / "import/slt-scope.tsv")
    if scope is None or files is None or slt is None:
        return missing("contracts/import-scope.md, import/files.tsv or import/slt-scope.tsv", f"under {ev.spec}")
    whole = [r for r in slt if ":" not in (r.get("file") or "")]
    inside = [r for r in whole if r.get("scope") == "in"]
    lines = sum(int(r.get("lines") or 0) for r in inside)
    outside = len(whole) - len(inside)
    wanted = [(rf"\b{spanish(len(files))}\s+ficheros", f"{len(files)} files of files.tsv"),
              (rf"entran\s+{spanish(len(inside))}\s+ficheros\s+con\s+{spanish(lines)}\s+líneas",
               f"{len(inside)} sqllogictest files in scope with {lines} lines"),
              (rf"quedan\s+fuera\s+{spanish(outside)}\b", f"{outside} sqllogictest files out")]
    absent = [what for pattern, what in wanted if not re.search(pattern, scope)]
    if absent:
        return False, "contracts/import-scope.md does not give " + "; ".join(absent)
    return True, f"import-scope.md gives {len(files)} files and {len(inside)} sqllogictest files ({lines} lines)"


def check_reference(ev):
    folder = ev.runs / "sql" / "reference"
    problems, noted = [], 0
    for group, scale in REFERENCE_SETS:
        for n in CORES:
            rid = f"{group}-{scale}-c{n}"
            record = read_json(folder / f"{rid}.json")
            if record is None:
                problems.append(f"{rid} not published")
            elif int(record.get("rounds", 0)) < 3:
                problems.append(f"{rid} has {record.get('rounds')} rounds, 3 needed")
            elif record.get("clean") is False:
                problems.append(f"{rid} measured with noise")
            elif "clean" not in record:
                noted += 1
    if problems:
        return False, "; ".join(problems) + f" (sql/bench/sqlsteady.sh --reference, published in {folder})"
    note = f"; {noted} without recorded conditions" if noted else ""
    return True, f"{len(REFERENCE_SETS) * len(CORES)} records of the reference with 3 rounds{note}"


# --- T044, phase 1 ---

def check_plans(ev):
    queries = read_tsv(ev.compat / "sql/reference/queries/queries.tsv")
    if queries is None:
        return missing(f"{ev.compat}/sql/reference/queries/queries.tsv", "the corpus of teseladb-compat")
    absent, differ = [], []
    for q in queries:
        name = q.get("name")
        ours, theirs = read_text(ev.plans / f"{name}.node.txt"), read_text(ev.plans / f"{name}.reference.txt")
        if ours is None or theirs is None:
            absent.append(name)
        elif ours != theirs:
            differ.append(name)
    if absent or differ:
        parts = ([f"no plans of {', '.join(absent[:5])}{' ...' if len(absent) > 5 else ''}"] if absent else []) + (
            [f"plans differ for {', '.join(differ)}"] if differ else [])
        return False, "; ".join(parts) + f" (sql/plans/plans.sh --out {ev.plans})"
    return True, f"{len(queries)} statements give the reference's optimized plan"


def check_cycle(ev):
    text = read_text(ev.cycle)
    if text is None:
        return missing(str(ev.cycle), "`time -p` of building and testing a change of a logic crate, warm cache")
    times = [float(x) for x in re.findall(r"^real\s+([0-9.]+)", text, re.MULTILINE)]
    if not times:
        return False, f"{ev.cycle} holds no `real <seconds>` line of `time -p`"
    if max(times) >= CYCLE_MAX_SECONDS:
        return False, f"the cycle took {max(times):g} s, {CYCLE_MAX_SECONDS} s at most (FR-014)"
    return True, f"{len(times)} cycles, the longest {max(times):g} s"


# --- T092, T124, T164: phases 2, 3 and 4 ---

def check_differential(ev, group, cores):
    path = ev.differential / f"differential-{group}-c{cores}.json"
    report = read_json(path)
    if report is None:
        return missing(str(path), f"sql/differential/differential.py --group {group} --cores {cores}")
    statements = report.get("statements", [])
    differ = [s.get("name") for s in statements if s.get("difference")]
    if not statements or differ:
        return False, f"{path.name}: " + (f"rows differ in {', '.join(differ)}" if differ else "no statements")
    return True, f"{path.name}: the {len(statements)} statements give the reference's rows"


def check_slt(ev):
    report, scope = read_json(ev.slt), read_tsv(ev.spec / "import/slt-scope.tsv")
    if report is None:
        return missing(str(ev.slt), "sql/slt/slt.py --out")
    if scope is None:
        return missing(f"{ev.spec}/import/slt-scope.tsv", "the scope of sqllogictest")
    inside = {r["file"] for r in scope if r.get("scope") == "in" and ":" not in r["file"]}
    absent = sorted(inside - set(report))
    failing = sorted(f for f, v in report.items() if v.get("failures"))
    if absent or failing:
        parts = ([f"{len(absent)} files in scope not run, first {absent[0]}"] if absent else []) + (
            [f"{len(failing)} files fail: {', '.join(failing[:5])}"] if failing else [])
        return False, "; ".join(parts)
    skipped = sum(len(v.get("skipped", [])) for v in report.values())
    return True, f"{len(inside)} files in scope pass, {skipped} records left out by the scope"


def check_scale(ev):
    sid, one = ev.series(rf"t118-{STAMP}-[a-z0-9]+-n1")
    if one is None:
        return missing(f"no t118 series in {ev.runs}/sql/series", "run sql/bench/runners/t118.sh")
    label = node_label(one)
    recs = one.get("records", {}).get(label, {})
    problems = []
    if "1" not in recs or "8" not in recs:
        problems.append(f"{sid} lacks 1 or 8 cores")
    elif recs["8"]["sum_median_ms"] > recs["1"]["sum_median_ms"] / 5:
        problems.append(f"{sid}: 8 cores {recs['8']['sum_median_ms']} ms, more than a fifth of "
                        f"{recs['1']['sum_median_ms']} ms")
    three = read_json(ev.runs / "sql" / "series" / f"{sid[:-2]}n3.json")
    if three is None:
        problems.append(f"no series {sid[:-2]}n3 of three nodes")
    else:
        cluster = three.get("records", {}).get(label, {})
        for cores, rec in sorted(cluster.items(), key=lambda kv: int(kv[0])):
            single = recs.get(cores)
            if single and rec["sum_median_ms"] > single["sum_median_ms"] / 2:
                problems.append(f"three nodes of {cores} cores take {rec['sum_median_ms']} ms, more than half of "
                                f"{single['sum_median_ms']} ms")
        if not cluster:
            problems.append(f"{sid[:-2]}n3 has no records of {label}")
    if problems:
        return False, "; ".join(problems)
    return True, f"{sid} and its three-node series within SC-007"


def check_volume(ev):
    path = ev.measure("t119-*/t119-volume.json")
    result = read_json(path) if path else None
    if result is None:
        return missing(f"t119-*/t119-volume.json under {ev.measures}", "run sql/bench/runners/t119.sh")
    problems = ([] if result.get("four_times") else [f"data {result.get('ratio')} times the memory, 4 needed"]) + (
        [] if result.get("peaks_within_memory") else ["the peak memory passed the limit"])
    if problems:
        return False, f"{path}: " + "; ".join(problems)
    return True, f"{result.get('series')}: data {result.get('ratio')} times the memory, peaks within it"


def check_pieces(ev, pieces=PIECES):
    problems, notes = [], []
    for task, piece in pieces:
        link = ev.load(task)
        if link is None:
            problems.append(f"no load series of {task} ({piece}): run sql/bench/runners/{task.lower()}.sh")
            continue
        worse = load_problems(link)
        if worse and piece not in ev.left_out:
            problems.append(f"{piece} worse ({'; '.join(worse)}): it cannot enter; close with --left-out {piece}")
        else:
            notes.append(f"{piece} {'left out' if piece in ev.left_out else 'not worse'}")
    if problems:
        return False, "; ".join(problems)
    return True, ", ".join(notes)


# The server's tests that read released windows through SQL and compare their rows with the cluster's MQL reads at
# the same mark (025 T150-T158): their Linux run must have passed.
ARCHIVE_TESTS = ("sql_archive_reads", "sql_archive_job")


def check_archive_tests(ev):
    text = ev.logs_text()
    failed = [t for t in ARCHIVE_TESTS if re.search(rf"^FAILED: {t}-", text, re.MULTILINE)]
    passed = [t for t in ARCHIVE_TESTS if re.search(rf"^{t}-\w+: test result: ok", text, re.MULTILINE)]
    if failed or len(passed) < len(ARCHIVE_TESTS):
        absent = [t for t in ARCHIVE_TESTS if t not in passed and t not in failed]
        problems = [f"{t} failed" for t in failed] + [f"no passing run of {t}" for t in absent]
        return False, "; ".join(problems) + " (scripts/test-linux.sh teseladb-server, its log in --log)"
    return True, "the archive gives the cluster's rows at its mark: " + ", ".join(passed) + " passed on Linux"


def check_archive_rows(ev):
    sid, series = ev.series(rf"t162-{STAMP}-archive-sf\d+")
    if series is None:
        return missing(f"no t162 archive series in {ev.runs}/sql/series", "run sql/bench/runners/t162.sh")
    comparisons = [c for c in series.get("comparisons", []) if c.get("new") == "archived" and c.get("base") == "control"]
    differ = [f"c{c['cores']} {r['query']}" for c in comparisons for r in c.get("rows", []) if r.get("rows_differ")]
    if not comparisons or differ:
        return False, f"{sid}: " + (f"rows differ: {', '.join(differ)}" if differ else "no archived against control")
    return True, f"{sid}: the archive gives the cluster's rows at {len(comparisons)} core counts"


# --- research.md R12: the values the measures of phases 2 and 3 fix ---

BUDGET, SHARES, CREDIT = "sqlStepBudgetMicros", "sqlShares", "sqlExchangeCreditBytes"
# The credits R12 sweeps: 1, 4 and 16 MiB.
R12_CREDITS = (1 << 20, 4 << 20, 16 << 20)
MIB = 1 << 20


def recorded(ev, parameter, value):
    """Where the value a measure fixed is not yet written: the parameter's row of contracts/options-metrics.md,
    which must give it and no longer its starting value, and a line of research.md R12 that names it."""
    forms = spanish(value) if value % MIB else f"(?:{spanish(value)}|{value // MIB}\\s*MiB)"
    number = rf"(?<![\d.]){forms}(?!\d|\.\d)"
    problems = []
    options = read_text(ev.spec / "contracts/options-metrics.md") or ""
    row = next((line for line in options.splitlines() if line.startswith("|") and f"`{parameter}`" in line), None)
    if row is None:
        problems.append(f"contracts/options-metrics.md has no row of {parameter}")
    elif "de partida" in row or not re.search(number, row):
        problems.append(f"contracts/options-metrics.md does not give {parameter} = {value} as its value")
    research = read_text(ev.spec / "research.md") or ""
    section = re.search(r"^## R12\..*?(?=^## |\Z)", research, re.MULTILINE | re.DOTALL)
    lines = section.group(0).splitlines() if section else []
    if not any(parameter in line and re.search(number, line) for line in lines):
        problems.append(f"research.md R12 does not record {parameter} = {value}")
    return problems


def swept(link, letter):
    """The value of each configuration of a sweep (b400, s50...) with its comparison against the control."""
    return {int(c["new"][1:]): c for c in link.get("comparisons", [])
            if c.get("base") == "control" and re.fullmatch(rf"{letter}\d+", str(c.get("new", "")))}


def check_budget(ev):
    link = ev.load("T088", prefix="t088b-")
    if link is None:
        return missing(f"no t088b load series in {ev.runs}/sql/load", "run sql/bench/runners/t088.sh")
    sweep = swept(link, "b")
    quiet = [v for v, c in sweep.items()
             if not any(w["kind"] == "find_id" and w["field"] == "p99_ms" for w in c.get("worse", []))]
    if not quiet:
        return False, f"{link['id']}: " + ("no budget swept" if not sweep else
                                           "every budget moves the p99 of find_id out of the noise")
    chosen = max(quiet)
    path = ev.measure(f"t088-*/{link['id']}.steps.json")
    steps = read_json(path) if path else None
    if steps is None:
        return missing(f"t088-*/{link['id']}.steps.json under {ev.measures}", "step_budget.py of t088.sh")
    row = steps.get(f"b{chosen}") or {}
    if not (row.get("p99_within_budget") and row.get("p999_within_twice")):
        return False, (f"{BUDGET} = {chosen}: its steps break SC-006 (p99 within the budget "
                       f"{row.get('p99_within_budget')}, p99.9 within twice {row.get('p999_within_twice')})")
    problems = recorded(ev, BUDGET, chosen)
    if problems:
        return False, f"{BUDGET} = {chosen} by {link['id']}: " + "; ".join(problems)
    return True, f"{BUDGET} = {chosen} ({link['id']}): find_id within the noise, steps within SC-006, recorded"


def check_shares(ev):
    link = ev.load("T088", prefix="t088s-")
    if link is None:
        return missing(f"no t088s load series in {ev.runs}/sql/load", "run sql/bench/runners/t088.sh")
    sweep = swept(link, "s")
    quiet = [v for v, c in sweep.items() if not c.get("worse")]
    if not quiet:
        return False, f"{link['id']}: " + ("no shares swept" if not sweep else
                                           "every share makes an indicator worse than the control")
    chosen = max(quiet)
    problems = recorded(ev, SHARES, chosen)
    if problems:
        return False, f"{SHARES} = {chosen} by {link['id']}: " + "; ".join(problems)
    return True, f"{SHARES} = {chosen} ({link['id']}): the most shares with no indicator worse, recorded"


def check_credit(ev):
    sid, _ = ev.series(rf"t121-{STAMP}-credit\d+")
    if sid is None:
        return missing(f"no t121 series in {ev.runs}/sql/series", "run sql/bench/runners/t121.sh")
    stamp = sid.rsplit("-credit", 1)[0]
    sums, problems = {}, []
    for credit in R12_CREDITS:
        series = read_json(ev.runs / "sql" / "series" / f"{stamp}-credit{credit}.json")
        if series is None:
            problems.append(f"no {stamp}-credit{credit}")
            continue
        if series.get("clean") is False:
            problems.append(f"{stamp}-credit{credit} is noisy")
        records = series.get("records", {}).get(node_label(series), {})
        if records:
            sums[credit] = sum(r["sum_median_ms"] for r in records.values())
        else:
            problems.append(f"{stamp}-credit{credit} has no records")
    if problems:
        return False, "; ".join(problems) + " (sql/bench/runners/t121.sh)"
    chosen = min(sums, key=lambda c: (sums[c], c))
    problems = recorded(ev, CREDIT, chosen)
    if problems:
        return False, f"{CREDIT} = {chosen} by {stamp}: " + "; ".join(problems)
    return True, f"{CREDIT} = {chosen} ({stamp}): the fastest join of the sweep, recorded"


# --- T211 to T217 ---

def fuzz_targets():
    text = read_text(ROOT / "scripts/fuzz-sql-24h.sh") or ""
    block = re.search(r"^targets=\((.*?)^\)", text, re.MULTILINE | re.DOTALL)
    return re.findall(r'"(\S+) (\S+)"', block.group(1)) if block else []


def fuzz_log_state(text):
    """Whether a fuzzing log passed and the shortest time of its tests, in seconds."""
    times = [float(v) * UNITS[u] for v, u in FUZZ_DONE.findall(text)]
    failed = "test result: FAILED" in text or "that seed replays it" in text or "test result: ok" not in text
    return (not failed and bool(times)), (min(times) if times else 0.0)


def check_fuzz(ev):
    targets = fuzz_targets()
    if not targets:
        return False, "scripts/fuzz-sql-24h.sh lists no targets"
    problems = []
    for crate, test in targets:
        names = (f"{crate}-{test}.log", f"{crate}:{test}.log")
        logs = [d / n for d in ev.fuzz_dirs for n in names if (d / n).is_file()]
        if not logs:
            problems.append(f"{crate}/{test}: no log")
            continue
        states = [fuzz_log_state(read_text(log) or "") for log in logs]
        if not any(ok and secs >= FUZZ_SECONDS for ok, secs in states):
            ok, secs = max(states, key=lambda s: (s[0], s[1]))
            problems.append(f"{crate}/{test}: {'ran ' + format(secs, '.0f') + ' s' if ok else 'failed or unfinished'}")
    if problems:
        return False, "; ".join(problems) + f" ({FUZZ_SECONDS} s each, scripts/fuzz-sql-24h.sh)"
    return True, f"{len(targets)} targets for {FUZZ_SECONDS} s or more without a failure"


def check_miri(ev):
    script = read_text(ROOT / "scripts/miri-columns.sh") or ""
    stretches = re.findall(r'^\s+"([a-z0-9-]+)\|', script, re.MULTILINE)
    text = ev.logs_text()
    failed = [s for s in stretches if f"miri-columns: {s} FAILED" in text]
    absent = [s for s in stretches if f"miri-columns: {s} OK" not in text]
    if not stretches or failed or absent:
        parts = ([f"failed: {', '.join(failed)}"] if failed else []) + (
            [f"no result of {', '.join(absent)}"] if absent else []) or ["no stretches in miri-columns.sh"]
        return False, "; ".join(parts) + " (scripts/miri-columns.sh, its output in --log)"
    return True, f"{len(stretches)} stretches of teseladb-columns clean under Miri"


def check_mutants(ev):
    text = ev.logs_text()
    problems = []
    for v in SQL_VARIANTS:
        bad = re.search(rf"^(NOT DETECTED|WRONG CHECKER|NOT BUILT|NOT RUN) {v}\b.*$", text, re.MULTILINE)
        if bad:
            problems.append(bad.group(0))
        elif not re.search(rf"^detected\s+{v} ", text, re.MULTILINE):
            problems.append(f"{v}: no result")
    if problems:
        return False, "; ".join(problems) + " (scripts/sim-mutants.sh --only <variant>, its output in --log)"
    return True, f"the {len(SQL_VARIANTS)} faulty variants of FR-088 detected"


def battery(text):
    """The client and scenario pairs a battery's report names, and the differences that are not a pass, each one by
    its client, scenario, step and field: the values are left out, because a value a run makes anew (an ObjectId, a
    host name, an index's id) would make the same difference look new in every run."""
    pairs, bad = set(), set()
    for line in text.splitlines():
        match = re.match(r"^\[([^\]]+)\] (\S+?):? ", line + " ")
        if match:
            pairs.add(match.groups())
            if not line.endswith(": no differences") and "(accepted: " not in line:
                bad.add(line.split(": teseladb: ", 1)[0])
        elif " the runner failed against " in line or "malformed requires" in line:
            bad.add(line)
    return pairs, bad


def check_battery(ev):
    before, after = read_text(ev.battery_before), read_text(ev.battery_after)
    if before is None or after is None:
        return missing(f"{ev.battery_before} and {ev.battery_after}",
                       "tests/compat/run.sh's report.txt before this specification and now")
    pairs_before, bad_before = battery(before)
    pairs_after, bad_after = battery(after)
    lost = sorted(pairs_before - pairs_after)
    new, by_reruns = rerun_verdict(ev.battery_reruns, sorted(bad_after - bad_before))
    if not pairs_after or lost or new:
        parts = ([f"{len(lost)} scenarios not run now, first {lost[0]}"] if lost else []) + (
            [f"{len(new)} new differences, first: {new[0]}"] if new else []) or ["the report names no scenario"]
        return False, "; ".join(parts)
    reruns = f"; {by_reruns} of the moment, as the reruns of their scenarios show" if by_reruns else ""
    return True, f"{len(pairs_after)} scenario runs, no difference that was not there before{reruns}"


def rerun_verdict(folder, new):
    """The differences of `new` that stay new once the reruns in `folder` are read, and how many the reruns cleared.
    `<before|after>-<n>-<scenario>.txt` is the report of the n-th rerun of one scenario with the build before 025 or
    with 025. A difference of a scenario with reruns of both builds is new only when a rerun with 025 has it and no
    rerun before 025 does; the long run alone cannot tell it from a moment the run hit, such as a reference whose
    search index was not ready yet."""
    reruns = {}
    for path in sorted(folder.glob("*-*-*.txt")) if folder.is_dir() else []:
        match = re.match(r"^(before|after)-\d+-(.+)\.txt$", path.name)
        if match:
            side, scenario = match.groups()
            reruns.setdefault(scenario, {}).setdefault(side, set()).update(battery(read_text(path) or "")[1])
    kept = []
    for line in new:
        scenario = re.match(r"^\[[^\]]+\] (\S+)", line).group(1)
        sides = reruns.get(scenario, {})
        if "before" in sides and "after" in sides and (line not in sides["after"] or line in sides["before"]):
            continue
        kept.append(line)
    return kept, len(new) - len(kept)


def check_corpus(ev):
    problems, ids = [], []
    for group in ("operators", "tpch-sf1", "tpch-sf10", "clickbench"):
        sid, series = ev.series(rf"t122-{STAMP}-{group}")
        if series is None:
            problems.append(f"no t122 series of {group} (sql/bench/runners/t122.sh)")
            continue
        ids.append(sid)
        problems += against_reference(sid, series, CORES, per_query=group == "operators")
    if problems:
        return False, "; ".join(problems)
    return True, f"{', '.join(ids)}: at or under the reference with 1, 2, 4 and 8 cores"


def check_non_voting(ev):
    link = ev.load(None, r"non-?voting")
    if link is None:
        return missing(f"no load series with a non-voting node in {ev.runs}/sql/load",
                       "a configuration labelled non-voting in a steady series; no runner writes one yet")
    problems = load_problems(link)
    if problems:
        return False, f"{link.get('id')}: " + "; ".join(problems)
    return True, f"{link.get('id')}: no indicator worse than its control"


def check_idle(ev):
    path = ev.measure("t090-*/t090-*.json")
    result = read_json(path) if path else None
    if result is None:
        return missing(f"t090-*/t090-*.json under {ev.measures}", "run sql/bench/runners/t090.sh")
    comparisons = result.get("comparisons", [])
    broken = [c.get("label", "?") for c in comparisons if not c.get("keeps_sc015")]
    if not comparisons or broken:
        return False, f"{path.name}: " + (f"SC-015 does not hold for {', '.join(broken)}" if broken else "no comparison")
    return True, f"{path.name}: SC-015 holds"


def check_ported_fix(ev):
    try:
        out = subprocess.run(["git", "-C", str(ev.code), "log", "--format=%s", "--grep=T216"],
                             capture_output=True, text=True, check=False)
    except OSError as error:
        return False, f"git: {error}"
    if out.returncode != 0:
        return False, f"git log in {ev.code}: {out.stderr.strip()}"
    subjects = out.stdout.splitlines()
    fixes = [s for s in subjects if s.startswith("fix")]
    tests = [s for s in subjects if s.startswith("test")]
    if not fixes or not tests:
        return False, f"commits citing T216: {len(fixes)} fixes and {len(tests)} with their tests, one of each needed"
    return True, f"{len(fixes)} ported fixes and {len(tests)} commits of their tests"


def check_parser_diff(ev):
    rows = read_tsv(ev.parser_diff)
    if rows is None:
        return missing(str(ev.parser_diff), "sql/reference/parser-differential.sh of teseladb-compat")
    open_classes = ("defect", "changed-in-0.64.0-without-a-flag")
    left = [r for r in rows if r.get("class") in open_classes]
    if left:
        counts = {k: sum(1 for r in left if r["class"] == k) for k in open_classes}
        first = left[0]
        return False, (", ".join(f"{n} {k}" for k, n in counts.items() if n)
                       + f" not annotated, first {first.get('source')} {first.get('place')}")
    return True, f"{len(rows)} differences, each expected or new grammar behind a flag"


def check_origin(ev):
    text = read_text(ev.specs / "docs/origen.md")
    if text is None:
        return missing(f"{ev.specs}/docs/origen.md", "the table of translations")
    problems = []
    for crate in BROUGHT_CRATES:
        row = re.search(rf"^\| crates/{crate}\b.*$", text, re.MULTILINE)
        if not row:
            problems.append(f"{crate}: no row")
        elif not re.search(r"\d+\.\d+\.\d+ \(commit `[0-9a-f]{40}`\)", row.group(0)):
            problems.append(f"{crate}: no version with its commit")
        elif not re.search(r"\| \d{4}-\d{2}-\d{2} \|", row.group(0)):
            problems.append(f"{crate}: no date")
    if problems:
        return False, "docs/origen.md: " + "; ".join(problems)
    return True, f"{len(BROUGHT_CRATES)} brought crates with version, commit and date"


def check_research(ev):
    text = read_text(ev.spec / "research.md")
    if text is None:
        return missing(f"{ev.spec}/research.md", "the research of spec 025")
    wanted = [ev.series(rf"t122-{STAMP}-{g}")[0] for g in ("operators", "tpch-sf1", "tpch-sf10", "clickbench")]
    link = ev.load("T089")
    idle = ev.measure("t090-*/t090-*.json")
    wanted += [link.get("id") if link else None, idle.stem if idle else None]
    if None in wanted:
        return False, "missing: the final campaign's series (t122, T089 load, t090) to cite in research.md"
    absent = [w for w in wanted if w not in text]
    if absent:
        return False, f"research.md does not cite {', '.join(absent)}"
    return True, f"research.md cites the {len(wanted)} series of the final campaign"


def check_traceability(ev):
    if re.search(r"^\d+ specifications, \d+ requirements and criteria, \d+ tasks\nOK$", ev.logs_text(), re.MULTILINE):
        return True, "scripts/check-traceability.sh: OK"
    return missing("an OK of scripts/check-traceability.sh in the logs", "its output in --log")


# --- the closures ---

class Clause(NamedTuple):
    """One clause: the task it closes, the closure of tasks.md it comes from (the same task for a development
    clause; for a campaign clause, the closure that named it before the measures left the spec), its text and its
    check."""
    task: str
    origin: str
    text: str
    check: Callable[[], tuple]


def development_clauses(ev):
    """The closures of tasks.md: what the development proves without a measurement campaign (rows equal to the
    original, plans, seeds, sqllogictest, coverage, Miri, the battery, scope, inventory, origin, traceability)."""
    rows = [
        ("T013", "scope fixed file by file (FR-002)", lambda: check_inventory(ev)),
        ("T013", "import-scope.md with the final figures (FR-002)", lambda: check_scope_figures(ev)),
        ("T044", "every statement gives the original's plan (SC-002)", lambda: check_plans(ev)),
        ("T044", "check-deps, product names and lock clean (SC-001)", lambda: check_gates(ev)),
        ("T044", "coverage of the four crates (FR-013)", lambda: check_coverage(ev, PHASE1_CRATES)),
        ("T092", "same rows as the original, one core (FR-090)", lambda: check_differential(ev, "operators", 1)),
        ("T092", f"{PHASE_SEEDS} seeds of the SQL family (FR-088)", lambda: check_sim(ev, ("sql",), PHASE_SEEDS)),
        ("T124", "the whole sqllogictest in scope (SC-003)", lambda: check_slt(ev)),
        ("T124", f"{PHASE_SEEDS} seeds with the exchange (FR-088)",
         lambda: check_sim(ev, ("sql", "sql-exchange"), PHASE_SEEDS)),
        ("T164", "the archive equals the cluster, real node (SC-010)", lambda: check_archive_tests(ev)),
        ("T164", f"{PHASE_SEEDS} seeds of the archive (SC-010)", lambda: check_sim(ev, ("sql-archive",), PHASE_SEEDS)),
        ("T211", "24 h of fuzzing per target (FR-092)", lambda: check_fuzz(ev)),
        ("T212", "coverage of the nine crates (FR-013)", lambda: check_coverage(ev, NINE_CRATES)),
        ("T212", "Miri clean on teseladb-columns (SC-014)", lambda: check_miri(ev)),
        ("T213", f"{FINAL_SEEDS} seeds of the SQL family (SC-013)",
         lambda: check_sim(ev, SQL_WORKLOADS, FINAL_SEEDS)),
        ("T213", "every faulty variant detected (SC-013)", lambda: check_mutants(ev)),
        ("T214", "the drivers' battery as before (SC-012)", lambda: check_battery(ev)),
        ("T216", "a later fix ported with its test (FR-017)", lambda: check_ported_fix(ev)),
        ("T216", "differential against the latest version annotated", lambda: check_parser_diff(ev)),
        ("T217", "docs/origen.md: versions and dates (FR-001)", lambda: check_origin(ev)),
        ("T217", "traceability OK (FR-099)", lambda: check_traceability(ev)),
    ]
    return [Clause(task, task, text, check) for task, text, check in rows]


def campaign_clauses(ev):
    """The closing criteria of the performance campaign (teseladb-specs docs/campanas/025-campana-rendimiento.md):
    the measurement clauses the closures of tasks.md named until 1-12-2026, each under the campaign task whose
    measure it reads and with the closure it came from."""
    rows = [
        ("T005", "T013", "reference published: 3 rounds, 1-8 cores (FR-016)", lambda: check_reference(ev)),
        ("T042", "T044", "compile-and-test cycle under 10 min (SC-016)", lambda: check_cycle(ev)),
        ("T087", "T092", "time equal or better with one core (FR-091)",
         lambda: check_series_vs_reference(ev, rf"t087-{STAMP}", "sql/bench/runners/t087.sh", (1,), True)),
        ("T088", "T092", "R12: sqlStepBudgetMicros fixed by its sweep (SC-006)", lambda: check_budget(ev)),
        ("T088", "T092", "R12: sqlShares fixed by its sweep (FR-094)", lambda: check_shares(ev)),
        ("T089", "T092", "the load with SQL not worse (SC-005)",
         lambda: check_load(ev, "T089", "sql/bench/runners/t089.sh")),
        ("T118", "T124", "scale with cores and nodes (SC-007)", lambda: check_scale(ev)),
        ("T119", "T124", "volume: four times the memory (SC-008)", lambda: check_volume(ev)),
        ("T121", "T124", "R12: sqlExchangeCreditBytes fixed by its sweep (FR-094)", lambda: check_credit(ev)),
        ("T123", "T124", "the load with the join not worse (FR-100)",
         lambda: check_load(ev, "T123", "sql/bench/runners/t123.sh")),
    ] + [
        (task, "T164", f"dump and compaction with {piece} not worse (SC-009)",
         lambda piece_row=(task, piece): check_pieces(ev, (piece_row,)))
        for task, piece in PIECES
    ] + [
        ("T162", "T164", "ClickBench and a query over the archive equal the cluster's rows (SC-010)",
         lambda: check_archive_rows(ev)),
        ("T163", "T164", "the load with the archive's work not worse (FR-100)",
         lambda: check_load(ev, "T163", "sql/bench/runners/t163.sh")),
        ("T215", "T215", "the corpus against the reference, 1-8 cores (SC-004)", lambda: check_corpus(ev)),
        ("T215", "T215", "the load with SQL against its control (SC-005)",
         lambda: check_load(ev, "T089", "sql/bench/runners/t089.sh")),
        ("T215", "T215", "the load with a non-voting node (FR-080)", lambda: check_non_voting(ev)),
        ("T215", "T215", "the node at rest (SC-015)", lambda: check_idle(ev)),
        ("T215", "T217", "research.md: results of the measures (FR-099)", lambda: check_research(ev)),
    ]
    return [Clause(task, origin, text, check) for task, origin, text, check in rows]


def clauses(ev):
    """Every clause: the development closures first, then the campaign's closing criteria."""
    return development_clauses(ev) + campaign_clauses(ev)


DEVELOPMENT = ["T013", "T044", "T092", "T124", "T164", "T211", "T212", "T213", "T214", "T216", "T217"]
CAMPAIGN = ["T005", "T042", "T087", "T088", "T089", "T118", "T119", "T121", "T123", "T127", "T129", "T131", "T162", "T163",
            "T215"]
ALIASES = {"phase0": ["T013"], "phase1": ["T044"], "phase2": ["T092"], "phase3": ["T124"], "phase4": ["T164"],
           "final": ["T211", "T212", "T213", "T214", "T216", "T217"], "development": DEVELOPMENT,
           "campaign": CAMPAIGN, "all": DEVELOPMENT + CAMPAIGN}
CLOSURES = DEVELOPMENT + CAMPAIGN


def selected(names):
    """The tasks named, in their order, or None when a name is unknown."""
    wanted = set()
    for name in names:
        if name in ALIASES:
            wanted.update(ALIASES[name])
        elif name in CLOSURES:
            wanted.add(name)
        else:
            return None
    return [c for c in CLOSURES if c in wanted]


class Parser(argparse.ArgumentParser):
    def error(self, message):
        self.print_usage(sys.stderr)
        print(f"sql-phase-close: {message}", file=sys.stderr)
        sys.exit(2)


def main(argv=None):
    parser = Parser(prog="sql-phase-close.sh", description=__doc__.splitlines()[0])
    parser.add_argument("closures", nargs="+")
    for name in ("runs", "compat", "specs", "measures", "slt", "differential", "plans", "parser-diff", "final-run",
                 "evidence", "cycle", "battery-before", "battery-after", "battery-reruns", "code"):
        parser.add_argument(f"--{name}")
    for name in ("sim", "fuzz", "coverage", "log", "left-out"):
        parser.add_argument(f"--{name}", action="append", default=[])
    args = parser.parse_args(argv)
    chosen = selected(args.closures)
    if chosen is None:
        parser.error(f"unknown closure in {' '.join(args.closures)}: {', '.join(CLOSURES)}, phase0-phase4, "
                     "final, development, campaign or all")
    bad_pieces = sorted(set(args.left_out) - {p for _, p in PIECES})
    if bad_pieces:
        parser.error(f"--left-out takes nested, dictionary or wide, not {', '.join(bad_pieces)}")
    ev = Evidence(args)
    rows = []
    for clause in clauses(ev):
        if clause.task in chosen:
            ok, detail = clause.check()
            text = clause.text if clause.origin == clause.task else f"{clause.text}, from {clause.origin}"
            rows.append((clause.task, "pass" if ok else "FAIL", text, detail))
    width = max(len(r[2]) for r in rows)
    print(f"{'task':<5} {'result':<6} {'clause':<{width}} evidence")
    for closure, result, clause, detail in rows:
        print(f"{closure:<5} {result:<6} {clause:<{width}} {detail}")
    failed = sum(1 for r in rows if r[1] == "FAIL")
    print(f"sql-phase-close: {len(rows) - failed} of {len(rows)} clauses pass"
          + (f"; {failed} fail, each naming its missing evidence" if failed else ""))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())

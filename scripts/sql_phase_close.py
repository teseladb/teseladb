#!/usr/bin/env python3
"""The closures of the phases of the native SQL (025 T013, T044, T092, T124, T164) and of its final tasks (T211 to
T217), each one command: it reads the results the long jobs left, runs none of them, checks every clause of the
closure task and prints a table with each clause passed or failed and, for a failed one, the evidence missing.

    scripts/sql-phase-close.sh <closure>... [options]

<closure> is a task (T013, T044, T092, T124, T164, T211 ... T217), a phase (phase0 ... phase4), `final` (T211 to
T217) or `all`. Where the results are, each overridable (repeatable options replace their defaults):

  --runs DIR          teseladb-runs (TESELADB_RUNS, or beside this repository): sql/reference, sql/series and
                      sql/load, as sql_record.py of teseladb-runs publishes the runners' series
  --compat DIR        teseladb-compat (TESELADB_COMPAT_DIR, or beside): the corpus's list of queries
  --specs DIR         teseladb-specs (TESELADB_SPECS, or beside): files.tsv, slt-scope.tsv, import-scope.md,
                      docs/origen.md and research.md of spec 025
  --measures DIR      what the runners leave outside teseladb-runs (<compat>/out/sql/measures): t090, t119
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
  --code DIR          the code checkout whose history holds the ported fixes (this repository)
  --left-out PIECE    a piece of the column blocks (nested, dictionary, wide) that stays out (FR-059)

Exit 0 when every clause passes, 1 when one fails, 2 for a wrong invocation.
"""

import argparse
import csv
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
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
                "sql_chunk_applied_twice", "archive_read_before_release", "learner_counts")
CORES = (1, 2, 4, 8)
REFERENCE_SETS = (("operators", "s1"), ("tpch", "sf1"), ("tpch", "sf10"), ("clickbench", "hits"))
PIECES = (("T127", "nested"), ("T129", "dictionary"), ("T131", "wide"))
GATES = ("check-deps: OK", "check-product-names: OK", "check-sql-import: OK", "check-engine: OK")
STAMP = r"\d{8}-\d{4}"
SEED_LINE = re.compile(r"^(ok|FAIL) seed=(\d+) workload=(\S+)")
FUZZ_DONE = re.compile(r"^fuzz: \d+ inputs in ([0-9.]+)(s|ms|µs|us|ns)\s*$", re.MULTILINE)
UNITS = {"s": 1.0, "ms": 1e-3, "µs": 1e-6, "us": 1e-6, "ns": 1e-9}
COVERAGE_LINE = re.compile(r"^(\S+)\s+lines\s+([\d.]+) %\s+functions\s+([\d.]+) %\s+branches\s+([\d.]+) %")


def sibling(name, variable):
    """A repository beside this one (or beside the parent of a worktree), or the one the variable names."""
    if os.environ.get(variable):
        return Path(os.environ[variable])
    for candidate in (ROOT.parent / name, ROOT.parent.parent / name):
        if candidate.is_dir():
            return candidate
    return ROOT.parent / name


def target_dir():
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    return target if target.is_absolute() else ROOT / target


def latest_final_run():
    reports = Path(os.environ.get("FINAL_REPORTS", target_dir() / "final-phase"))
    runs = sorted(p for p in reports.glob("*") if (p / "state.tsv").is_file()) if reports.is_dir() else []
    return runs[-1] if runs else None


def read_text(path):
    try:
        return Path(path).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None


def read_json(path):
    text = read_text(path)
    if text is None:
        return None
    try:
        return json.loads(text)
    except ValueError:
        return None


def read_tsv(path):
    text = read_text(path)
    if text is None:
        return None
    return list(csv.DictReader(text.splitlines(), delimiter="\t", quoting=csv.QUOTE_NONE))


def spanish(n):
    """A whole number as the specification may write it: 3176 or 3.176."""
    plain = str(n)
    grouped = f"{n:,}".replace(",", ".")
    return f"(?:{plain}|{re.escape(grouped)})"


class Evidence:
    """Where each kind of result is, and the results read once."""

    def __init__(self, args):
        self.code = Path(args.code) if args.code else ROOT
        self.runs = Path(args.runs) if args.runs else sibling("teseladb-runs", "TESELADB_RUNS")
        self.compat = Path(args.compat) if args.compat else sibling("teseladb-compat", "TESELADB_COMPAT_DIR")
        specs = Path(args.specs) if args.specs else sibling("teseladb-specs", "TESELADB_SPECS")
        self.specs, self.spec = specs, specs / "specs" / "025-sql-nativo"
        self.measures = Path(args.measures) if args.measures else self.compat / "out/sql/measures"
        self.slt = Path(args.slt) if args.slt else self.compat / "out/sql/slt/report.json"
        self.differential = Path(args.differential) if args.differential else self.compat / "out/sql/differential"
        self.plans = Path(args.plans) if args.plans else self.compat / "sql/plans/out"
        self.parser_diff = (Path(args.parser_diff) if args.parser_diff else
                            self.compat / "sql/reference/differential/parser/out/parser-differential.tsv")
        self.final_run = Path(args.final_run) if args.final_run else latest_final_run()
        self.evidence = Path(args.evidence) if args.evidence else target_dir() / "sql-close"
        run = [self.final_run] if self.final_run else []
        self.sim_dirs = [Path(p) for p in args.sim] or run + [self.evidence / "sim"]
        self.fuzz_dirs = [Path(p) for p in args.fuzz] or [d / "fuzz" for d in run] + [target_dir() / "fuzz-025"]
        self.coverage = [Path(p) for p in args.coverage] or (
            [r for d in run for r in sorted(d.glob("coverage-*/report.txt"))]
            + [target_dir() / "coverage/report.txt", target_dir() / "coverage-linux/report.txt"]
            + sorted(self.evidence.glob("coverage/*.txt")))
        self.logs = [Path(p) for p in args.log] or (
            sorted(self.evidence.glob("*.log")) + [f for d in run for f in (d / "ci.log", d / "mutants.log")])
        self.cycle = Path(args.cycle) if args.cycle else self.evidence / "cycle.txt"
        self.battery_before = Path(args.battery_before) if args.battery_before else self.evidence / "battery-before.txt"
        self.battery_after = Path(args.battery_after) if args.battery_after else self.evidence / "battery-after.txt"
        self.left_out = set(args.left_out)
        self._logs_text = None
        self._sim = None

    def logs_text(self):
        if self._logs_text is None:
            self._logs_text = "\n".join(t for t in (read_text(p) for p in self.logs) if t is not None)
        return self._logs_text

    def sim(self):
        """For each workload, the largest run of seeds that passed in one log, and every failed seed."""
        if self._sim is None:
            best, fails = {}, {}
            for folder in self.sim_dirs:
                for log in sorted(folder.glob("*.log")) if folder.is_dir() else []:
                    counts = {}
                    for line in (read_text(log) or "").splitlines():
                        match = SEED_LINE.match(line)
                        if not match:
                            continue
                        kind, seed, workload = match.groups()
                        if kind == "ok":
                            counts[workload] = counts.get(workload, 0) + 1
                        else:
                            fails.setdefault(workload, []).append(f"{log.name} seed {seed}")
                    for workload, n in counts.items():
                        if n > best.get(workload, (0, None))[0]:
                            best[workload] = (n, log)
            self._sim = (best, fails)
        return self._sim

    def series(self, pattern):
        """The latest series of the SQL section whose id matches, as (id, record), or (None, None)."""
        folder = self.runs / "sql" / "series"
        ids = sorted(p.stem for p in folder.glob("*.json") if re.fullmatch(pattern, p.stem)) if folder.is_dir() else []
        for sid in reversed(ids):
            record = read_json(folder / f"{sid}.json")
            if record is not None:
                return sid, record
        return None, None

    def load(self, task, wanted=None):
        """The latest link of a series of the document load measured for `task` (and with a label `wanted`)."""
        folder = self.runs / "sql" / "load"
        links = [read_json(p) for p in sorted(folder.glob("*.json"))] if folder.is_dir() else []
        links = [link for link in links if isinstance(link, dict) and (task is None or link.get("task") == task)]
        if wanted:
            links = [link for link in links if any(re.search(wanted, label) for label in link.get("labels", []))]
        return links[-1] if links else None

    def measure(self, pattern):
        files = sorted(self.measures.glob(pattern)) if self.measures.is_dir() else []
        return files[-1] if files else None


def missing(what, how):
    return False, f"missing: {what} ({how})"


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


def check_pieces(ev):
    problems, notes = [], []
    for task, piece in PIECES:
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


def check_archive_rows(ev):
    sid, series = ev.series(rf"t162-{STAMP}-archive-sf\d+")
    if series is None:
        return missing(f"no t162 archive series in {ev.runs}/sql/series", "run sql/bench/runners/t162.sh")
    comparisons = [c for c in series.get("comparisons", []) if c.get("new") == "archived" and c.get("base") == "control"]
    differ = [f"c{c['cores']} {r['query']}" for c in comparisons for r in c.get("rows", []) if r.get("rows_differ")]
    if not comparisons or differ:
        return False, f"{sid}: " + (f"rows differ: {', '.join(differ)}" if differ else "no archived against control")
    return True, f"{sid}: the archive gives the cluster's rows at {len(comparisons)} core counts"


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
    """The client and scenario pairs a battery's report names, and its lines that are not a pass."""
    pairs, bad = set(), set()
    for line in text.splitlines():
        match = re.match(r"^\[([^\]]+)\] (\S+?):? ", line + " ")
        if match:
            pairs.add(match.groups())
            if not line.endswith(": no differences") and "(accepted: " not in line:
                bad.add(line)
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
    new = sorted(bad_after - bad_before)
    if not pairs_after or lost or new:
        parts = ([f"{len(lost)} scenarios not run now, first {lost[0]}"] if lost else []) + (
            [f"{len(new)} new differences, first: {new[0]}"] if new else []) or ["the report names no scenario"]
        return False, "; ".join(parts)
    return True, f"{len(pairs_after)} scenario runs, no difference that was not there before"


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

def clauses(ev):
    """Each closure with its clauses: (closure, clause, check)."""
    return [
        ("T013", "scope fixed file by file (FR-002)", lambda: check_inventory(ev)),
        ("T013", "reference published: 3 rounds, 1-8 cores (FR-016)", lambda: check_reference(ev)),
        ("T013", "import-scope.md with the final figures", lambda: check_scope_figures(ev)),
        ("T044", "every statement gives the original's plan (SC-002)", lambda: check_plans(ev)),
        ("T044", "check-deps, product names and lock clean (SC-001)", lambda: check_gates(ev)),
        ("T044", "coverage of the four crates (FR-013)", lambda: check_coverage(ev, PHASE1_CRATES)),
        ("T044", "compile-and-test cycle under 10 min (SC-016)", lambda: check_cycle(ev)),
        ("T092", "same rows as the original, one core (FR-090)", lambda: check_differential(ev, "operators", 1)),
        ("T092", "time equal or better with one core (FR-091)",
         lambda: check_series_vs_reference(ev, rf"t087-{STAMP}", "sql/bench/runners/t087.sh", (1,), True)),
        ("T092", f"{PHASE_SEEDS} seeds of the SQL family (FR-088)", lambda: check_sim(ev, ("sql",), PHASE_SEEDS)),
        ("T092", "the load with SQL not worse (SC-005)",
         lambda: check_load(ev, "T089", "sql/bench/runners/t089.sh")),
        ("T124", "the whole sqllogictest in scope (SC-003)", lambda: check_slt(ev)),
        ("T124", "scale with cores and nodes (SC-007)", lambda: check_scale(ev)),
        ("T124", "volume: four times the memory (SC-008)", lambda: check_volume(ev)),
        ("T124", f"{PHASE_SEEDS} seeds with the exchange (FR-088)",
         lambda: check_sim(ev, ("sql", "sql-exchange"), PHASE_SEEDS)),
        ("T124", "the load with the join not worse (FR-100)",
         lambda: check_load(ev, "T123", "sql/bench/runners/t123.sh")),
        ("T164", "dump and compaction not worse (SC-009)", lambda: check_pieces(ev)),
        ("T164", "the archive equals the cluster, real node (SC-010)", lambda: check_archive_rows(ev)),
        ("T164", f"{PHASE_SEEDS} seeds of the archive (SC-010)", lambda: check_sim(ev, ("sql-archive",), PHASE_SEEDS)),
        ("T164", "the load with the archive's work not worse (FR-100)",
         lambda: check_load(ev, "T163", "sql/bench/runners/t163.sh")),
        ("T211", "24 h of fuzzing per target (FR-092)", lambda: check_fuzz(ev)),
        ("T212", "coverage of the nine crates (FR-013)", lambda: check_coverage(ev, NINE_CRATES)),
        ("T212", "Miri clean on teseladb-columns (SC-014)", lambda: check_miri(ev)),
        ("T213", f"{FINAL_SEEDS} seeds of the SQL family (SC-013)",
         lambda: check_sim(ev, SQL_WORKLOADS, FINAL_SEEDS)),
        ("T213", "every faulty variant detected (SC-013)", lambda: check_mutants(ev)),
        ("T214", "the drivers' battery as before (SC-012)", lambda: check_battery(ev)),
        ("T215", "the corpus against the reference, 1-8 cores (SC-004)", lambda: check_corpus(ev)),
        ("T215", "the load with SQL against its control (SC-005)",
         lambda: check_load(ev, "T089", "sql/bench/runners/t089.sh")),
        ("T215", "the load with a non-voting node (FR-080)", lambda: check_non_voting(ev)),
        ("T215", "the node at rest (SC-015)", lambda: check_idle(ev)),
        ("T216", "a later fix ported with its test (FR-017)", lambda: check_ported_fix(ev)),
        ("T216", "differential against the latest version annotated", lambda: check_parser_diff(ev)),
        ("T217", "docs/origen.md: versions and dates (FR-001)", lambda: check_origin(ev)),
        ("T217", "research.md: results of the measures (FR-099)", lambda: check_research(ev)),
        ("T217", "traceability OK (FR-099)", lambda: check_traceability(ev)),
    ]


ALIASES = {"phase0": ["T013"], "phase1": ["T044"], "phase2": ["T092"], "phase3": ["T124"], "phase4": ["T164"],
           "final": [f"T21{i}" for i in range(1, 8)]}
CLOSURES = ["T013", "T044", "T092", "T124", "T164"] + ALIASES["final"]


def selected(names):
    """The closures named, in their order, or None when a name is unknown."""
    wanted = set()
    for name in names:
        if name == "all":
            wanted.update(CLOSURES)
        elif name in ALIASES:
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
                 "evidence", "cycle", "battery-before", "battery-after", "code"):
        parser.add_argument(f"--{name}")
    for name in ("sim", "fuzz", "coverage", "log", "left-out"):
        parser.add_argument(f"--{name}", action="append", default=[])
    args = parser.parse_args(argv)
    chosen = selected(args.closures)
    if chosen is None:
        parser.error(f"unknown closure in {' '.join(args.closures)}: {', '.join(CLOSURES)}, phase0-phase4, "
                     "final or all")
    bad_pieces = sorted(set(args.left_out) - {p for _, p in PIECES})
    if bad_pieces:
        parser.error(f"--left-out takes nested, dictionary or wide, not {', '.join(bad_pieces)}")
    ev = Evidence(args)
    rows = []
    for closure, clause, check in clauses(ev):
        if closure in chosen:
            ok, detail = check()
            rows.append((closure, "pass" if ok else "FAIL", clause, detail))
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

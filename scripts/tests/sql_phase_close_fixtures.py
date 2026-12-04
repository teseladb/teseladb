#!/usr/bin/env python3
"""Result files for the tests of scripts/sql-phase-close.sh (scripts/tests/final_phase_test.sh): a complete set of
the results every closure of 025 reads, in the formats the tools write them, with which every clause passes; and,
with --break, the same set with one piece missing or wrong.

    sql_phase_close_fixtures.py <dir> [--break <name>]...

Writes <dir>/args: the options of sql-phase-close.sh that point at the set, one a line.
"""

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
BREAKS = ("reference-c8", "plan-differs", "coverage-low", "cycle-slow", "lock-third-party", "slow-operator",
          "sim-fail", "sim-short", "slt-failure", "scale", "piece-worse", "fuzz-short", "fuzz-missing",
          "miri-failed", "mutant-undetected", "battery-new-difference", "battery-rerun-new", "no-nonvoting", "parser-defect",
          "traceability", "budget-steps", "options-starting", "credit-missing", "no-measures")
NINE = ("teseladb-sqlparse", "teseladb-sqlplan", "teseladb-columns", "teseladb-sqlfn", "teseladb-sqlexec",
        "teseladb-parquet", "teseladb-objstore", "teseladb-sql", "teseladb-sqlwire")
BROUGHT = NINE[:6]
VARIANTS = ("sql_fragment_other_mark", "sql_exchange_loses_batch", "sql_receiver_ignores_credit",
            "sql_chunk_applied_twice", "archive_read_before_release", "learner_counts",
            "archive_local_rewrite_loses", "sql_footer_cache_ignores_version", "sql_chunk_unmatched_bit_lost",
            "sql_chunk_end_skipped", "sql_gate_counts_unrecorded_nodes", "sql_open_bottom_up")
STAMP = "20261201-1000"
CORES = (1, 2, 4, 8)


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def write_json(path, value):
    write(path, json.dumps(value, indent=1) + "\n")


def comparison(new, base, cores, queries, worse=(), new_sum=90.0, base_sum=100.0, differ=()):
    rows = [{"query": q, "new_ms": 9.0, "base_ms": 10.0, "ratio": 0.9, "rows_differ": q in differ,
             "verdict": "worse" if q in worse else "tie"} for q in queries]
    return {"new": new, "base": base, "group": "g", "scale": "s", "cores": cores, "rows": rows,
            "counts": {"better": 0, "worse": len(worse), "tie": len(queries) - len(worse)},
            "new_sum_ms": new_sum, "base_sum_ms": base_sum}


def series(sid, comparisons, records=None, entries=("reference", "node")):
    return {"id": sid, "date": "2026-12-01", "entries": list(entries), "records": records or {},
            "comparisons": comparisons, "conditions": [], "clean": True, "noisy_rounds": []}


def load_link(lid, task, labels=("control", "sql"), worse=()):
    return {"id": lid, "task": task, "when": "2026-12-01", "labels": list(labels), "href": "/",
            "comparisons": [{"new": labels[-1], "base": labels[0], "rounds": 3, "counts": {},
                             "worse": [{"kind": "operation", "field": f, "change_pct": 4.2} for f in worse],
                             "total_ops_s": {}, "sql": []}]}


def specs(d, broken):
    spec = d / "specs/specs/025-sql-nativo"
    write(spec / "import/files.tsv", "path\tdestination\ttreatment\tphase\tlines\treason\n"
          "a/x.rs\tteseladb-sqlparse/src/x.rs\tbrought\t1\t10\t\n"
          "a/y.rs\tteseladb-sqlexec/src/y.rs\trewritten\t2\t20\t\n"
          "a/z.rs\t\tout\t\t0\ta benchmark\n")
    write(spec / "import/slt-scope.tsv", "file\tscope\tlines\treason\na.slt\tin\t10\t\nb.slt\tin\t5\t\n"
          "c.slt\tout\t7\tanother product\na.slt:3\tout\t2\treads back a file\n")
    write(spec / "contracts/import-scope.md", "Las cuenta el inventario: 3 ficheros, cada uno con su fila.\n"
          "La lista: entran 2 ficheros con 15 líneas\ny quedan fuera 1, cada uno con su motivo.\n")
    cited = [f"t122-{STAMP}-{g}" for g in ("operators", "tpch-sf1", "tpch-sf10", "clickbench")]
    # The values the sweeps of the fixtures fix (runs()): the budget 400, the shares 100 and the credit 4 MiB.
    shares = "100 de partida" if broken("options-starting") else "100"
    write(spec / "contracts/options-metrics.md", "| Parámetro | Valor | Qué es |\n|---|---|---|\n"
          "| `sqlExchangeCreditBytes` | 4.194.304 | crédito de un receptor |\n"
          "| `sqlStepBudgetMicros` | 400 | trabajo máximo de un paso |\n"
          f"| `sqlShares` | {shares} | cuota del SQL |\n")
    write(spec / "research.md", "## R12. Valores que fija la medida\n\n"
          "| Parámetro | Valor de partida | Valor fijado |\n|---|---|---|\n"
          "| `sqlStepBudgetMicros` | 200 | 400 |\n| `sqlShares` | 100 | 100 |\n"
          "| `sqlExchangeCreditBytes` | 4 MiB | 4 MiB |\n\n"
          "## R27. Campaña final\n\n" + ", ".join(cited + [f"t089-{STAMP}", f"t090-{STAMP}"]) + "\n")
    rows = "".join(f"| crates/{c} | origen | 1.2.3 (commit `{'a' * 40}`) | Apache-2.0 | 2026-11-29 | cambios |\n"
                   for c in BROUGHT)
    write(d / "specs/docs/origen.md", "| Destino | Origen | Versión | Licencia | Fecha | Cambios |\n" + rows)
    return ["--specs", str(d / "specs")]


def compat(d, broken):
    queries = ("op_scan_filter", "tpch_q1")
    write(d / "compat/sql/reference/queries/queries.tsv", "name\tgroup\toperator\tfile\n"
          + "".join(f"{q}\tg\top\t{q}.sql\n" for q in queries))
    plans = d / "plans"
    for q in queries:
        write(plans / f"{q}.reference.txt", f"Projection: {q}\n")
        write(plans / f"{q}.node.txt", f"Projection: {q}{' extra' if broken('plan-differs') and q == queries[0] else ''}\n")
    slt = {"a.slt": {"failures": [], "skipped": ["a.slt:3: skipped: reads back a file"]},
           "b.slt": {"failures": ["b.slt:4: 2 rows, 3 expected"] if broken("slt-failure") else [], "skipped": []}}
    write_json(d / "slt.json", slt)
    write_json(d / "differential/differential-operators-c1.json",
               {"group": "operators", "scale": "s1", "cores": 1, "times": {},
                "statements": [{"name": q, "rows": 3, "difference": None} for q in queries]})
    parser_rows = "class\tdetail\tsource\tplace\tsql\tnode\toriginal 0.64.0\toriginal 0.63.0\n" \
                  "expected\tR26\tslt\ta.slt:1\tSELECT 1\tok\tok\tok\n"
    if broken("parser-defect"):
        parser_rows += "defect\tneither\tslt\tb.slt:2\tSELECT 2\terr\tok\tok\n"
    write(d / "parser-differential.tsv", parser_rows)
    options = ["--compat", str(d / "compat"), "--plans", str(plans), "--slt", str(d / "slt.json"),
               "--differential", str(d / "differential"), "--parser-diff", str(d / "parser-differential.tsv"),
               "--measures", str(d / "measures")]
    if broken("no-measures"):
        return options
    write_json(d / f"measures/t119-{STAMP}/t119-volume.json",
               {"series": f"t119-{STAMP}", "ratio": 4.5, "four_times": True, "peaks_within_memory": True})
    steps = {f"b{b}": {"budget_micros": b, "p99_within_budget": True, "p999_within_twice": True}
             for b in (100, 200, 400, 800)}
    if broken("budget-steps"):
        steps["b400"]["p999_within_twice"] = False
    write_json(d / f"measures/t088-{STAMP}/t088b-{STAMP}.steps.json", steps)
    write_json(d / f"measures/t090-{STAMP}/t090-{STAMP}.json",
               {"labels": {}, "comparisons": [{"label": "node", "keeps_sc015": True}]})
    return options


def runs(d, broken):
    sql = d / "runs/sql"
    if broken("no-measures"):
        return ["--runs", str(d / "runs")]
    # The campaign's archive against the cluster (T162) reads the rows of t162's series.
    write_json(sql / f"series/t162-{STAMP}-archive-sf1.json",
               series(f"t162-{STAMP}-archive-sf1", [comparison("archived", "control", n, ("tpch_q1",))
                                                    for n in CORES], entries=("reference", "control", "archived")))
    for group, scale in (("operators", "s1"), ("tpch", "sf1"), ("tpch", "sf10"), ("clickbench", "hits")):
        for n in CORES:
            if broken("reference-c8") and (group, n) == ("operators", 8):
                continue
            rid = f"{group}-{scale}-c{n}"
            write_json(sql / f"reference/{rid}.json", {"id": rid, "group": group, "scale": scale, "cores": n,
                                                       "rounds": 3, "queries": {}, "sum_median_ms": 100.0,
                                                       "clean": True, "conditions": []})
    ops = ("op_scan_filter", "op_top_k")
    worse = ("op_scan_filter",) if broken("slow-operator") else ()
    write_json(sql / f"series/t087-{STAMP}.json",
               series(f"t087-{STAMP}", [comparison("node", "reference", 1, ops, worse)]))
    for group in ("operators", "tpch-sf1", "tpch-sf10", "clickbench"):
        sid = f"t122-{STAMP}-{group}"
        write_json(sql / f"series/{sid}.json",
                   series(sid, [comparison("node", "reference", n, ops) for n in CORES], entries=(
                       "reference", "control", "node")))
    sums = {1: 1000.0, 2: 520.0, 4: 270.0, 8: 300.0 if broken("scale") else 150.0}
    one = {str(n): {"sum_median_ms": s} for n, s in sums.items()}
    write_json(sql / f"series/t118-{STAMP}-node-n1.json", series(f"t118-{STAMP}-node-n1", [], {"node": one}))
    write_json(sql / f"series/t118-{STAMP}-node-n3.json",
               series(f"t118-{STAMP}-node-n3", [], {"node": {"2": {"sum_median_ms": 250.0}}}))
    links =[("t089", "T089", ()), ("t123", "T123", ()), ("t163", "T163", ()), ("t127", "T127", ()),
             ("t129", "T129", ("insert_one p99_ms",) if broken("piece-worse") else ()), ("t131", "T131", ())]
    for prefix, task, worse in links:
        write_json(sql / f"load/{prefix}-{STAMP}.json", load_link(f"{prefix}-{STAMP}", task, worse=worse))
    # T088's sweeps: b800 moves the p99 of find_id out of the noise, so the budget is 400; s200 makes an indicator
    # worse, so the shares are 100.
    for prefix, sweep in (("t088b", {"b100": (), "b200": (), "b400": (), "b800": ("find_id",)}),
                          ("t088s", {"s50": (), "s100": (), "s200": ("insert_one",)})):
        link = load_link(f"{prefix}-{STAMP}", "T088", ("control", *sweep))
        link["comparisons"] = [
            {"new": label, "base": "control", "rounds": 3, "counts": {}, "total_ops_s": {}, "sql": [],
             "worse": [{"kind": kind, "field": "p99_ms", "change_pct": 6.0} for kind in worse]}
            for label, worse in sweep.items()]
        write_json(sql / f"load/{prefix}-{STAMP}.json", link)
    # T121's sweep: 4 MiB gives the fastest join.
    for credit, ms in ((1 << 20, 900.0), (4 << 20, 700.0), (16 << 20, 720.0)):
        if broken("credit-missing") and credit == 16 << 20:
            continue
        sid = f"t121-{STAMP}-credit{credit}"
        write_json(sql / f"series/{sid}.json", series(sid, [], {"node": {"2": {"sum_median_ms": ms}}}, ("node",)))
    if not broken("no-nonvoting"):
        write_json(sql / f"load/t215-{STAMP}.json", load_link(f"t215-{STAMP}", "T215", ("control", "non-voting")))
    return ["--runs", str(d / "runs")]


def code_side(d, broken):
    sim = d / "sim"
    lines = []
    for workload in ("sql", "sql-exchange", "sql-archive", "non-voting"):
        seeds = 150 if broken("sim-short") and workload == "sql-exchange" else 5000
        lines += [f"ok seed={s} workload={workload} events=10 lost=- trace=00ff" for s in range(seeds)]
    if broken("sim-fail"):
        lines.append("FAIL seed=7 workload=sql step=3 checker=sql_equivalence detail=x trace=t.log")
    write(sim / "sim-sql-default.log", "\n".join(lines) + "\nseeds=0 pass=0 fail=0 events=0 elapsed=1.0\n")
    fuzz = d / "fuzz"
    script = (ROOT / "scripts/fuzz-sql-24h.sh").read_text(encoding="utf-8")
    block = re.search(r"^targets=\((.*?)^\)", script, re.MULTILINE | re.DOTALL).group(1)
    for i, (crate, test) in enumerate(re.findall(r'"(\S+) (\S+)"', block)):
        if broken("fuzz-missing") and test == "sql_frames_fuzz":
            continue
        secs = "3600.25s" if broken("fuzz-short") and i == 0 else "86400.5s"
        write(fuzz / f"{crate}-{test}.log", f"running 1 test\nfuzz: 1234 inputs in {secs}\n"
              "test result: ok. 1 passed; 0 failed; 0 ignored\n")
    low = {"teseladb-sqlfn": "94.90"} if broken("coverage-low") else {}
    write(d / "coverage/report.txt", "".join(
        f"{c:<18}  lines  97.00 %  functions  98.00 %  branches  {low.get(c, '96.00'):>6} %\n" for c in NINE))
    miri = (ROOT / "scripts/miri-columns.sh").read_text(encoding="utf-8")
    stretches = re.findall(r'^\s+"([a-z0-9-]+)\|', miri, re.MULTILINE)
    gates = "".join(f"{g}: OK\n" for g in ("check-deps", "check-product-names", "check-sql-import", "check-engine"))
    gates += "".join(f"miri-columns: {s} {'FAILED' if broken('miri-failed') and i == 0 else 'OK'}\n"
                     for i, s in enumerate(stretches))
    # The server's archive tests on Linux, as scripts/test-linux.sh prints each binary's result.
    archive = "FAILED: sql_archive_reads-0a1b\n" if broken("archive-test-failed") else (
        "sql_archive_reads-0a1b: test result: ok. 2 passed; 0 failed; 0 ignored\n")
    gates += archive + "sql_archive_job-2c3d: test result: ok. 13 passed; 0 failed; 0 ignored\n"
    write(d / "logs/gates.log", gates)
    mutants ="".join(f"detected  {v} (12 s): FAIL seed=3 workload=sql step=1 checker=sql_equivalence detail=x\n"
                      for v in VARIANTS if not (broken("mutant-undetected") and v == "learner_counts"))
    if broken("mutant-undetected"):
        mutants += "NOT DETECTED learner_counts in 1000 seeds\n"
    write(d / "logs/mutants.log", mutants)
    write(d / "logs/traceability.log", "26 specifications, 900 requirements and criteria, 2000 tasks\n"
          + ("1 problems\n" if broken("traceability") else "OK\n"))
    if not broken("no-measures"):
        write(d / "cycle.txt", f"real {'700.10' if broken('cycle-slow') else '312.40'}\nuser 900.00\nsys 40.00\n")
    # A difference both batteries have, whose value is one each run makes anew (an ObjectId): the same difference.
    common = "[python] crud-read: no differences\n[go] crud-read: no differences\n"
    before = common + '[go] crud-write step 1 _id: teseladb: {"$oid":"aa"}, reference: missing\n'
    # A difference of the timing: the long run with 025 has it, and the scenario's reruns with each build tell whether
    # it is new (only reruns of the build with 025 have it) or of the moment the long run hit.
    timing = "[shell] search-timing step 0 code: teseladb: missing, reference: 8\n"
    after = common + '[go] crud-write step 1 _id: teseladb: {"$oid":"bb"}, reference: missing\n' + timing + (
        "[python] crud-read step 2 n: teseladb: 2, reference: 1\n" if broken("battery-new-difference") else "")
    write(d / "battery-before.txt", before)
    write(d / "battery-after.txt", after)
    for n in (1, 2):
        write(d / f"battery-reruns/before-{n}-search-timing.txt", "[shell] search-timing: no differences\n")
        write(d / f"battery-reruns/after-{n}-search-timing.txt",
              timing if broken("battery-rerun-new") else "[shell] search-timing: no differences\n")
    return ["--sim", str(sim), "--fuzz", str(fuzz), "--coverage", str(d / "coverage/report.txt"),
            "--log", str(d / "logs/gates.log"), "--log", str(d / "logs/mutants.log"),
            "--log", str(d / "logs/traceability.log"), "--cycle", str(d / "cycle.txt"),
            "--battery-before", str(d / "battery-before.txt"), "--battery-after", str(d / "battery-after.txt"),
            "--battery-reruns", str(d / "battery-reruns"),
            "--evidence", str(d / "logs"), "--final-run", str(d / "no-final-run")]


def code_repo(d, broken):
    repo = d / "code"
    lock = 'version = 4\n\n[[package]]\nname = "teseladb-sqlparse"\nversion = "0.1.0"\n'
    if broken("lock-third-party"):
        lock += '\n[[package]]\nname = "itoa"\nversion = "1.0.0"\nsource = "registry+https://example.invalid"\n'
    write(repo / "Cargo.lock", lock)
    git = ["git", "-C", str(repo), "-c", "user.name=fixture", "-c", "user.email=fixture@example.invalid",
           "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"]
    subprocess.run(git + ["init", "-q"], check=True)
    for subject in ("fix(sqlparse): a fix of the original's later version (025 T216)",
                    "test(sqlparse): the original's test of that fix (025 T216)"):
        subprocess.run(git + ["commit", "-q", "--allow-empty", "--no-verify", "-m", subject], check=True)
    return ["--code", str(repo)]


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("dir", type=Path)
    parser.add_argument("--break", dest="breaks", action="append", default=[], choices=BREAKS)
    args = parser.parse_args()
    d = args.dir.resolve()
    d.mkdir(parents=True, exist_ok=True)

    def broken(name):
        return name in args.breaks

    options = specs(d, broken) + compat(d, broken) + runs(d, broken) + code_side(d, broken) + code_repo(d, broken)
    write(d / "args", "\n".join(options) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())

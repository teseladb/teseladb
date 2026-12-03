"""What the closures of the native SQL read (scripts/sql_phase_close.py): where each kind of result is, by default
and by option, and the readers of its files, each of which gives None for a file that is missing or unreadable."""

import csv
import json
import os
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SEED_LINE = re.compile(r"^(ok|FAIL) seed=(\d+) workload=(\S+)")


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
        self.battery_reruns = (Path(args.battery_reruns) if args.battery_reruns
                               else self.evidence / "battery-reruns")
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

    def load(self, task, wanted=None, prefix=None):
        """The latest link of a series of the document load measured for `task` (and with a label `wanted`, or an id
        that starts with `prefix`)."""
        folder = self.runs / "sql" / "load"
        links = [read_json(p) for p in sorted(folder.glob("*.json"))] if folder.is_dir() else []
        links = [link for link in links if isinstance(link, dict) and (task is None or link.get("task") == task)]
        if prefix:
            links = [link for link in links if str(link.get("id", "")).startswith(prefix)]
        if wanted:
            links = [link for link in links if any(re.search(wanted, label) for label in link.get("labels", []))]
        return links[-1] if links else None

    def measure(self, pattern):
        files = sorted(self.measures.glob(pattern)) if self.measures.is_dir() else []
        return files[-1] if files else None


def missing(what, how):
    return False, f"missing: {what} ({how})"

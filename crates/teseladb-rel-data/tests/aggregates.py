#!/usr/bin/env python3
"""Asks a server of the reference that was built with XML for the results of every aggregate over rows made at random.

    tests/aggregates.py "psql -h 127.0.0.1 -p 5530 -U ref -d cases" > src/agg/cases/answers.tsv

Each line has the identifiers of the aggregate, of its state and of its result, those of its arguments, how many of them are
direct, the operators of its order, the direct arguments, the rows, the result, and those of a frame of three rows for each row
when the aggregate can take rows out. `|` is between values, `;;` between rows and `\\N` is a null.
"""
import random
import re
import shlex
import subprocess
import sys

# The types that the tests do not know yet.
MISSING = {"anyenum"}
VALUES = {
    "smallint": ["1", "-3", "7", "300", "-32768", "32767"],
    "integer": ["1", "-3", "7", "300", "2147483647", "-5"],
    "bigint": ["1", "-3", "7", "4611686018427387904", "-5", "300"],
    "numeric": ["1.5", "-3", "0.001", "NaN", "12345678901234567890.123", "7", "Infinity"],
    # A server on arm64 multiplies and adds in one step, without the rounding between the two that there is on x86_64 and here. The
    # products of these numbers are exact, so that all give the same.
    "real": ["1.5", "-3", "0.125", "4096", "7"],
    "double precision": ["1.5", "-3", "0.125", "65536", "7", "2.25"],
    "interval": ["1 day", "-2 hours", "1 mon 3 days", "00:00:01.5", "10 days"],
    "text": ["a", "b", "b c", "ñ", ""],
    "bytea": ["\\x01", "\\xff00", "\\x"],
    "bpchar": ["a", "b "],
    "boolean": ["t", "f"],
    "date": ["2026-12-24", "1999-01-01", "infinity"],
    "time without time zone": ["10:00:00", "23:59:59.5"],
    "time with time zone": ["10:00:00+02", "09:00:00+00"],
    "timestamp without time zone": ["2026-12-24 10:00:00", "1999-01-01 00:00:00"],
    "timestamp with time zone": ["2026-12-24 10:00:00+00", "1999-01-01 00:00:00+00"],
    "oid": ["1", "4000000000", "26"],
    "oid8": ["1", "4000000000", "26"],
    "xid8": ["1", "4000000000", "26"],
    "tid": ["(0,1)", "(2,3)", "(0,7)"],
    "pg_lsn": ["0/1", "A/FF", "1/0"],
    "money": ["$1.50", "-$3.00", "$12.25"],
    "inet": ["10.0.0.1/8", "192.168.1.5", "::1"],
    "bit": ["1", "0"],
    "xml": ["<a/>", "x&amp;y", "<?xml version=\"1.1\" standalone=\"yes\"?><b/>"],
    "integer[]": ["{1,2}", "{3,NULL}", "{1}"],
    "text[]": ['{a,b}', '{"b c",NULL}'],
    "int4range": ["[1,5)", "[3,9)", "empty", "[20,30)"],
    "int4multirange": ["{[1,5),[7,9)}", "{[3,8)}", "{}"],
    "jsonb": ['{"a": 1}', "[1, 2]", "null", '"x"'],
    "double precision[]": ["{0.5}", "{0,0.25,1}", "{{0.125,NULL},{0.875,0.375}}", "{}", "{0.5,2}"],
}
ANY = ["integer", "text", "numeric", "boolean", "jsonb", "interval", "date"]
POLYMORPHIC = {
    "anyelement": ANY,
    "anynonarray": ANY,
    '"any"': ANY,
    "anyarray": ["integer[]", "text[]"],
    "anyrange": ["int4range"],
    "anymultirange": ["int4multirange"],
}
SORTABLE = ["integer", "text", "numeric", "date", "double precision"]
NULL = "\\N"
# With the function that writes the type, and not with its conversion to text.
SHOWN = f"case when x is null then '{NULL}' else format('%s', x) end"
random.seed(30)


def literal(value, of):
    return f"null::{of}" if value == NULL else "'" + value.replace("'", "''") + f"'::{of}"


def value(of, nulls=0.2):
    return NULL if random.random() < nulls else random.choice(VALUES[of])


def direct(kind, of):
    if of == "double precision":
        return NULL if random.random() < 0.1 else random.choice(["0", "0.5", "1", "0.375", "0.8125", "-1", "1.5"])
    return value(of, 0.1)


class Server:
    def __init__(self, command):
        self.command = shlex.split(command) + ["-X", "-q", "-A", "-t", "-F", "|", "-P", f"null={NULL}", "-f", "-"]

    def ask(self, queries):
        text = "set timezone = 'UTC'; set extra_float_digits = 1;\n" + "\n\\echo %%\n".join(queries) + "\n"
        said = subprocess.run(self.command, input=text.encode(), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=True)
        return [a.strip("\n") for a in said.stdout.decode("utf8").split("%%\n")]


def plan(kind, directs, types):
    """The types of the arguments, or None if the tests do not know one of them."""
    chosen = {}
    given = []
    for t in types:
        if t in POLYMORPHIC:
            of = random.choice(SORTABLE if kind != "n" else POLYMORPHIC[t])
            t = of if t == '"any"' else chosen.setdefault("any", of)
        t = "bpchar" if t == "character" else t
        if t in MISSING or t not in VALUES:
            return None
        given.append(t)
    if kind == "h":
        given = [random.choice(SORTABLE) for _ in range(random.randint(1, 2))]
        given = given + given
        directs = len(given) // 2
    return directs, given


def main():
    server = Server(sys.argv[1])
    listed = server.ask([
        "select p.oid, proname, aggkind, aggnumdirectargs, aggtranstype, aggmtransfn <> 0, coalesce((select string_agg("
        "t::regtype::text, ';' order by n) from unnest(proargtypes) with ordinality u(t, n)), '') from pg_aggregate join pg_proc p"
        " on p.oid = aggfnoid where p.oid < 16384 order by p.oid"])[0]
    cases, queries = [], []
    for line in listed.split("\n"):
        oid, name, kind, directs, state, moving, types = line.split("|")
        for n in range(6):
            planned = plan(kind, int(directs), types.split(";") if types else [])
            if planned is None:
                break
            count, given = planned
            aggregated = given[count:]
            args = [direct(kind, t) for t in given[:count]]
            # Half of the time there are few different values, so that some are equal.
            nulls = random.choice([0, 0.3])
            rows = [[value(t, nulls) for t in aggregated] for _ in range(0 if n == 0 else random.randint(1, 9))]
            columns = [f"c{i}" for i in range(len(aggregated))]
            cells = lambda i, row: ", ".join([str(i)] + [literal(v, t) for v, t in zip(row, aggregated)])
            body = ", ".join(f"({cells(i, r)})" for i, r in enumerate(rows))
            source = f"(values {body}) v({', '.join(['n'] + columns)})" if rows else \
                f"(select {cells(0, [NULL] * len(columns))}) v({', '.join(['n'] + columns)}) where false"
            called = ", ".join(literal(v, t) for v, t in zip(args, given))
            order = []
            if kind == "n":
                call = f"{name}({', '.join(columns) or '*'} order by n)" if columns else f"{name}(*)"
            else:
                order = [random.choice(["", " desc", " nulls first"]) for _ in columns]
                call = f"{name}({called}) within group (order by {', '.join(c + o for c, o in zip(columns, order))})"
            frames = ""
            if moving == "t" and rows:
                over = f"{name}({', '.join(columns) or '*'}) over (order by n rows between 2 preceding and current row)"
                frames = f"select string_agg({SHOWN}, ';;' order by n) from (select n, {over} x from {source}) q;"
            cases.append((oid, state, given, count, order, args, rows, frames))
            queries += [f"select pg_typeof(x)::oid, {SHOWN} from (select {call} x from {source}) q;", frames]
    answers = server.ask(queries)
    assert len(answers) == len(queries), (len(answers), len(queries))
    # The identifiers of the types and of the operators that sort them.
    names = sorted({t for c in cases for t in c[2]})
    found = server.ask([
        "select t::regtype::oid, coalesce((select amopopr from pg_amop join pg_opclass on opcfamily = amopfamily where opcdefault and"
        " opcmethod = 403 and opcintype = t::regtype and amoplefttype = opcintype and amoprighttype = opcintype and"
        f" amopstrategy = {s}), 0::oid) from (select '{n}' t) q;" for n in names for s in (1, 3, 5)])
    oids = {n: [f.split("|") for f in found[i * 3:i * 3 + 3]] for i, n in enumerate(names)}
    for (oid, state, given, count, order, args, rows, frames), result, moved in zip(cases, answers[::2], answers[1::2]):
        types = [oids[t][0][0] for t in given]
        columns = []
        for t, o in zip(given[count:], order):
            less, equal, greater = (oids[t][i][1] for i in range(3))
            first = "f" if o == " nulls first" or o == " desc" else "l"
            columns.append(f"{greater if o == ' desc' else less}:{equal}:{first}")
        if state in ("2283", "2277", "3831", "4537"):
            state = types[0]
        error = re.match(r"psql:\S* ERROR:  (.*)", result)
        kind, result = ("0", "!" + error[1]) if error else result.split("|", 1)
        assert "\n" not in result and "\n" not in moved and "ERROR" not in moved, (result, moved)
        body = ";;".join("|".join(r) for r in rows)
        print(oid, state, kind, " ".join(types), count, " ".join(columns), "|".join(args), len(rows), body, result, moved, sep="\t")


if __name__ == "__main__":
    main()

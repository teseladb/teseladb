#!/usr/bin/env python3
"""Asks a server of the reference for the results of the functions of windows over partitions made at random.

    tests/windows.py "psql -h 127.0.0.1 -p 5519 -U ref -d lane030" > src/window/cases/answers.tsv

Each line has the identifier of the function, the type of its result, its arguments for each row after what the row is sorted
by, and the results. The arguments are of type `integer`; `|` is between values, `;;` between rows and `\\N` is a null.
"""
import random
import re

from aggregates import NULL, Server

random.seed(8)
FUNCTIONS = [(3100, "row_number", 0), (3101, "rank", 0), (3102, "dense_rank", 0), (3103, "percent_rank", 0),
             (3104, "cume_dist", 0), (3105, "ntile", 1), (3106, "lag", 1), (3107, "lag", 2), (3108, "lag", 3),
             (3109, "lead", 1), (3110, "lead", 2), (3111, "lead", 3), (3112, "first_value", 1), (3113, "last_value", 1),
             (3114, "nth_value", 2)]


def argument(name, n, rows):
    if name == "ntile":
        return random.choice([NULL, "1", "2", "3", "4", str(rows + 3), "0" if random.random() < 0.6 else "5"])
    if n == 1 and name == "nth_value":
        return random.choice([NULL, "1", "2", "3", "0" if random.random() < 0.6 else "4"])
    if n == 1:
        return random.choice([NULL, "0", "1", "2", "-1", "-2", "5", "-2147483648"])
    return random.choice([NULL, "10", "20", "30", "40"])


def main():
    import sys
    server = Server(sys.argv[1])
    cases, queries = [], []
    for oid, name, count in FUNCTIONS:
        for _ in range(20):
            size = random.randint(1, 9)
            keys = sorted(random.randint(1, 5) for _ in range(size))
            same = random.random() < 0.5
            fixed = [argument(name, n, size) for n in range(count)]
            rows = [[str(k)] + [fixed[n] if same and (n > 0 or name == "ntile") else argument(name, n, size)
                                for n in range(count)] for k in keys]
            body = ", ".join(f"({i}, {', '.join('null::int' if v == NULL else v + '::int' for v in r)})" for i, r in enumerate(rows))
            body = body.replace("-2147483648::int", "'-2147483648'::int")
            columns = [f"c{i}" for i in range(count)]
            cases.append((oid, rows))
            queries.append(
                f"select max(pg_typeof(x)::oid::int), string_agg(case when x is null then '{NULL}' else format('%s', x) end, ';;' order by n)"
                f" from (select n, {name}({', '.join(columns)}) over (order by k) x"
                f" from (values {body}) v({', '.join(['n', 'k'] + columns)})) q;")
    for (oid, rows), answer in zip(cases, server.ask(queries), strict=True):
        error = re.match(r"psql:\S* ERROR:  (.*)", answer)
        kind, result = ("0", "!" + error[1]) if error else answer.split("|", 1)
        assert "\n" not in result, result
        print(oid, kind, ";;".join("|".join(r) for r in rows), result, sep="\t")


if __name__ == "__main__":
    main()

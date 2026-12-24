#!/usr/bin/env python3
"""Writes the vectors of the scalar types from a server of the reference (029 SC-001).

    python3 scripts/rel-vectors.py <psql of the reference> <connection string> <name>...

It runs crates/teseladb-rel-types/tests/vectors/<name>.sql after common.sql, in a transaction that is undone, and leaves
in <name>.tsv one call in each line: function, type of the result, types of the arguments, settings, answer (after a `=`,
or a `!` when it is an error) and arguments. The first line is the instant of the transaction. The fields are written as COPY does.
"""
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
DIR = pathlib.Path(__file__).resolve().parent.parent / "crates/teseladb-rel-types/tests/vectors"
# The style of dates and intervals that has the name of the product, which only teseladb-names has.
STYLE = re.search(r'PRODUCT_LOWER: &str = "(\w+)"', (ROOT / "crates/teseladb-names/src/rel.rs").read_text()).group(1)
LAST = """select E'now\\t' || (extract(epoch from now() - '2000-01-01 00:00:00+00'::timestamptz) * 1000000)::int8;
copy (select distinct on (source, types, settings, args) source, result::oid, types, coalesce(settings, ''),
  coalesce(answer, 'null'), array_to_string(args, E'\\x01', E'\\x02')
  from vectors.answer order by source, types, settings, args) to stdout;
rollback;
"""


def main():
    psql, connection, names = sys.argv[1], sys.argv[2], sys.argv[3:]
    for name in names:
        script = "\n".join([(DIR / "common.sql").read_text(), (DIR / f"{name}.sql").read_text(), LAST])
        script = script.replace("{style}", STYLE)
        done = subprocess.run([psql, "-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1", "-d", connection, "-f", "-"],
                              input=script, capture_output=True, text=True)
        if done.returncode:
            sys.exit(done.stderr)
        lines = [line for line in done.stdout.split("\n") if "\t" in line]
        (DIR / f"{name}.tsv").write_text("\n".join(lines).replace(STYLE, "{style}") + "\n")
        print(name, len(lines), "calls of", len({line.split("\t")[0] for line in lines}), "functions")


if __name__ == "__main__":
    main()

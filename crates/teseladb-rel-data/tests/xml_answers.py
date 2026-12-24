#!/usr/bin/env python3
"""Asks a server of the reference that was built with XML for the results of the statements of files of cases, and writes them
in the files with all their lines.

    PGTZ=GMT tests/xml_answers.py "psql -h 127.0.0.1 -p 5530 -U ref -d cases" src/xml/cases/values.txt

A case is a statement, then its warnings after `~`, its rows after `>` or its error after `!`, and a line with `%%`. When the
first one has `$$`, the others are what goes in its place, as the text of a constant.
"""
import re
import shlex
import subprocess
import sys

BREAK = "\n%%\n"


def messages(text):
    """The errors and the warnings, without the places of the statement they are of."""
    out = []
    lines = iter(text.split("\n")[:-1])
    for line in lines:
        found = re.match(r"(ERROR|WARNING|NOTICE):  (.*)", line)
        more = re.match(r"(DETAIL|HINT):  (.*)", line)
        if found:
            out.append(("!" if found[1] == "ERROR" else "~") + found[2])
        elif re.match(r"LINE \d+: ", line):
            next(lines)
        elif more:
            out[-1] += f" {more[1]}: {more[2]}"
        elif not line.startswith("CONTEXT:  "):
            out.append(out[-1][0] + line)
    return out


def answer(client, sql):
    said = subprocess.run([*client, sql], capture_output=True, check=False)
    rows = said.stdout.decode("utf8").split("\n")[:-1]
    out = messages(said.stderr.decode("utf8"))
    return out if any(line[0] == "!" for line in out) else out + [">" + row for row in rows]


def main():
    client = shlex.split(sys.argv[1]) + ["-XAtqc"]
    for path in sys.argv[2:]:
        with open(path, encoding="utf8", newline="") as file:
            cases = file.read().rstrip("\n").split(BREAK)
        frame = cases.pop(0) if "$$" in cases[0] else None
        out = [] if frame is None else [frame]
        for case in cases:
            statement = "\n".join(line for line in case.split("\n") if not re.match("[>!~]", line))
            sql = statement if frame is None else frame.replace("$$", statement.replace("'", "''"))
            out.append("\n".join([statement, *answer(client, sql)]))
        with open(path, "w", encoding="utf8", newline="") as file:
            file.write(BREAK.join(out) + "\n")


if __name__ == "__main__":
    main()

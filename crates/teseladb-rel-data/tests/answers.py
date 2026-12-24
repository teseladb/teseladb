#!/usr/bin/env python3
"""Asks a server of the reference for the results of the statements of files of cases, and writes them in the files.

    tests/answers.py "psql -h 127.0.0.1 -p 5519 -U ref -d lane030" src/range/cases/answers.txt

A case is a statement, then its rows after `>` or its error after `!`, and a line with `%%`.
"""
import re
import shlex
import subprocess
import sys

SETTINGS = "\\pset tuples_only on\n\\pset format unaligned\n\\pset fieldsep |\n"
BREAK = "\n%%\n"


def statement(case):
    return "\n".join(l for l in case.split("\n") if l and not re.match("[>!]", l))


def answer(lines):
    error = None
    rows = []
    for line in lines:
        found = re.match(r"psql:\S* ERROR:  (.*)", line)
        if found:
            error = "!" + found[1]
        elif error is None:
            if not re.match(r"psql:|LINE \d+: |\s*\^$", line):
                rows.append(">" + line)
        else:
            more = re.match(r"(DETAIL|HINT):  (.*)", line)
            if more:
                error += f" {more[1]}: {more[2]}"
    return rows if error is None else [error]


def main():
    client = shlex.split(sys.argv[1]) + ["-X", "-q", "-f", "-"]
    for path in sys.argv[2:]:
        with open(path, encoding="utf8") as file:
            statements = [statement(c) for c in file.read().split("\n%%\n")]
        ask = SETTINGS + "\n\\echo %%\n".join(statements) + "\n"
        said = subprocess.run(client, input=ask.encode(), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
        answers = [[]]
        for line in said.stdout.decode("utf8").split("\n")[:-1]:
            if line == "%%":
                answers.append([])
            else:
                answers[-1].append(line)
        if len(answers) != len(statements):
            sys.exit(f"{path}: {len(statements)} statements and {len(answers)} answers")
        cases = ["\n".join([sql, *answer(lines)]) for sql, lines in zip(statements, answers)]
        with open(path, "w", encoding="utf8") as file:
            file.write(BREAK.join(cases) + "\n")


if __name__ == "__main__":
    main()

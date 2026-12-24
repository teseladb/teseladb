#!/usr/bin/env python3
"""Writes the cases of the regular expressions from the tests of the reference (029 FR-007).

    python3 scripts/rel-regex-cases.py <psql of the reference> <connection string> <test_regex/expected>

It reads the files of expected results, asks the server only for the values of the arguments, and leaves in
crates/teseladb-rel-types/src/regex/cases.tsv one case in each line: expression, text, options, collation and answer.
The answer is `!` and the message, or `=` and the rows that the expected results have, one in each field: the first is
the number of groups with the notes on the expression. The values of a row are separated by \\x01 and a null is \\x02.
"""
import pathlib
import re
import subprocess
import sys

OUT = pathlib.Path(__file__).resolve().parent.parent / "crates/teseladb-rel-types/src/regex/cases.tsv"
CALL = "select * from test_regex("


def statements(lines):
    """Each call with the lines that it printed."""
    at = 0
    while at < len(lines):
        if not lines[at].startswith(CALL):
            at += 1
            continue
        call = [lines[at]]
        while not call[-1].endswith(";"):
            at += 1
            call.append(lines[at])
        at += 1
        printed = []
        while at < len(lines) and not re.match("-- |--$|select|SELECT", lines[at]):
            printed.append(lines[at])
            at += 1
        yield "\n".join(call), printed


def rows(printed):
    """The rows of a table, with the lines of a value that has more than one put together."""
    out, more = [], False
    for line in printed[2:]:
        if re.fullmatch(r"\(\d+ rows?\)", line):
            return out
        is_continued = line.endswith("+")
        text = line[1:-1].rstrip(" ") if is_continued else line[1:]
        if more:
            out[-1] += "\n" + text
        else:
            out.append(text)
        more = is_continued
    raise ValueError(printed)


def values(array):
    # A backslash of a value is doubled, and the others are of a character that does not show.
    names = {"r": "\r", "b": "\b", "f": "\f", "v": "\v"}
    array = re.sub(r"\\\\|\\\"|\\x([0-9A-F]{2})|\\([rbfv])",
                   lambda m: chr(int(m[1], 16)) if m[1] else names[m[2]] if m[2] else m[0], array)
    out, at = [], 1
    while at < len(array):
        if array[at] == '"':
            value, at = "", at + 1
            while array[at] != '"':
                at += array[at] == "\\"
                value += array[at]
                at += 1
            at += 1
        else:
            end = min(i for i in (array.find(",", at), array.rfind("}")) if i >= 0)
            value, at = array[at:end], end
            value = "\x02" if value == "NULL" else value
        out.append(value)
        at += 1
    return out


def escape(value):
    for a, b in (("\\", "\\\\"), ("\n", "\\n"), ("\t", "\\t"), ("\r", "\\r"), ("\b", "\\b"), ("\f", "\\f"),
                 ("\v", "\\v")):
        value = value.replace(a, b)
    return value


def unescape(value):
    names = {"n": "\n", "t": "\t", "r": "\r", "b": "\b", "f": "\f", "v": "\v"}
    return re.sub(r"\\(.)", lambda m: names.get(m[1], m[1]), value)


def literal(value):
    return "E'" + value.replace("\\", "\\\\").replace("'", "''") + "'"


def place(pattern, text, options, match, group):
    """Asks where a value is, for those whose spaces a table does not show as they are."""
    flags = "".join(c for c in options if c in "inpwxbeq")
    ends = (f"regexp_instr({literal(text)} collate \"C\", {literal(pattern)}, 1, {match}, {end}, '{flags}', {group})"
            for end in (0, 1))
    return "copy (select " + ", ".join(ends) + ") to stdout;\n"


def ask(psql, connection, script):
    done = subprocess.run([psql, "-X", "-q", "-v", "ON_ERROR_STOP=1", "-d", connection, "-f", "-"], input=script,
                          capture_output=True, text=True)
    if done.returncode:
        sys.exit(done.stderr)
    return done.stdout.splitlines()


def main():
    psql, connection, expected = sys.argv[1:4]
    cases = []
    for name in ("test_regex.out", "test_regex_utf8.out"):
        cases += statements((pathlib.Path(expected) / name).read_text().split("\n"))
    lines = ask(psql, connection, "".join(
        f"copy (select * from (values ({call[len(CALL):-2]})) v) to stdout;\n" for call, _ in cases))
    out, unsure = [], []
    for (call, printed), line in zip(cases, lines, strict=True):
        pattern, text, options = map(unescape, line.split("\t"))
        fields = [pattern, text, options, "pg_c_utf8" if "COLLATE pg_c_utf8" in call else "C"]
        out.append(fields)
        if printed[0].startswith("ERROR:"):
            fields.append(["!" + printed[0].removeprefix("ERROR:  ")])
            continue
        head, *matches = map(values, rows(printed))
        fields += [["=" + head[0], *head[1:]], *matches]
        if "0" in options or "c" in options:
            continue
        for n, match in enumerate(matches, 1):
            for group, value in enumerate(match):
                if re.search(r"\s", value):
                    unsure.append((match, group, text, place(pattern, text, options, n, group)))
    places = ask(psql, connection, "".join(query for *_, query in unsure))
    for (match, group, text, _), line in zip(unsure, places, strict=True):
        start, end = map(int, line.split("\t"))
        match[group] = text[start - 1:end - 1]
    lines = ["\t".join(escape("\x01".join(f) if isinstance(f, list) else f) for f in fields) for fields in out]
    OUT.write_text("\n".join(lines) + "\n")
    print(len(out), "cases,", len(unsure), "values with spaces")


if __name__ == "__main__":
    main()

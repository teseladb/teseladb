#!/usr/bin/env python3
"""Writes what a server of the reference answers to the files of its battery that are of the types (029 SC-001, 030 SC-001).

    python3 scripts/rel-battery-cases.py <psql of the reference> <connection string> <folder of the .sql files> [file ...]

The files run in the order of the list, in the database `rel_battery` of that server, which is made again. Each one leaves in
tests/battery/cases/<file>.txt of the crate of its types its statements, with a line `%%` after each: the text, a line `%=`
and the answer. An answer has the notices and the rows, unaligned, or the error after `!` with its code, and `detail` and
`hint` in their own lines. A null is `<null>`.
"""
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = "crates/{}/tests/battery/cases"
DATABASE = "rel_battery"
FILES = """boolean char name varchar text int2 int4 int8 oid float4 float8 bit numeric txid uuid money pg_lsn regproc strings md5
numerology point lseg line box path polygon circle date time timetz timestamp timestamptz interval inet macaddr macaddr8
geometry horology regex comments unicode xid oid8 hash_func collate collate.utf8 collate.icu.utf8 numeric_big random
conversion""".split()
# Those of the composite types. A server with XML has to answer the last two.
COMPOSITE = """aggregates arrays domain enum groupingsets json json_encoding jsonb jsonb_jsonpath jsonpath jsonpath_encoding
multirangetypes rangetypes sqljson sqljson_jsontable sqljson_queryfuncs tsdicts tsearch tsrf tstypes window xml xmlmap""".split()
# The names of the product, which only teseladb-names has: a case has the name of the constant between braces. The longest goes first.
NAMES = dict(sorted(re.findall(r'(PRODUCT\w*): &str = "(\w+)"', (ROOT / "crates/teseladb-names/src/rel.rs").read_text()),
                    key=lambda name: -len(name[1])))
# The name with one letter in capitals and the next one not, as a test of dictionaries writes it.
MIXED = "".join(c.upper() if i % 2 == 0 else c for i, c in enumerate(NAMES["PRODUCT_LOWER"]))
# The environment of the battery.
SETTINGS = {
    "PGTZ": "America/Los_Angeles",
    "PGDATESTYLE": f"{NAMES['PRODUCT_SHORT']}, MDY",
    "PGOPTIONS": f"-c intervalstyle={NAMES['PRODUCT_LOWER']}_verbose",
}
SHOWN = "\\pset tuples_only on\n\\pset format unaligned\n\\pset null <null>\n\\set VERBOSITY verbose\n"
SETUP = re.compile(r"(CREATE TABLE|INSERT INTO) (CHAR|FLOAT8|INT2|INT4|INT8|POINT|TEXT|VARCHAR)_TBL")
QUOTED = re.compile(r"--[^\n]*|/\*.*?\*/|[eE]?'(?:[^'\\]|\\.|'')*'|\"[^\"]*\"|\$(\w*)\$.*?\$\1\$", re.S)


def skip(text, at):
    """Where the quoted text or the comment that starts here ends."""
    if text[at] in "eE" and at and (text[at - 1].isalnum() or text[at - 1] == "_"):
        return None
    if text[at] == "'":
        end = at + 1
        while end < len(text):
            if text.startswith("''", end):
                end += 2
            elif text[end] == "'":
                return end + 1
            else:
                end += 1
        return end
    found = QUOTED.match(text, at)
    return found and found.end()


def statements(text):
    """The statements of a file and the commands of its client."""
    at, start, depth = 0, None, 0
    while at < len(text):
        c = text[at]
        if start is None and c == "\\":
            end = text.find("\n", at)
            if re.match(r"\\copy\s.*\sfrom\s+stdin\b", text[at:end], re.I):
                end = text.index("\n\\.", at) + len("\n\\.")
            yield text[at:end]
            at = end
            continue
        if start is not None and c == "\\":
            # A command of the client ends the statement: it runs, but it is not a case.
            end = text.find("\n", at)
            yield text[start:end]
            at, start, depth = end, None, 0
            continue
        comment = text.startswith(("--", "/*"), at)
        if start is None and not c.isspace() and not comment:
            start = at
        end = skip(text, at) if c in "-/'\"$eE" else None
        if end:
            at = end
            continue
        depth += (c == "(") - (c == ")")
        at += 1
        if c == ";" and depth <= 0 and start is not None and not is_in_body(text[start:at]):
            if re.match(r"copy\s.*\sfrom\s+stdin\b", text[start:at], re.I | re.S):
                # Its rows come after it, and only a client can send them.
                at = text.index("\n\\.", at) + len("\n\\.")
            yield text[start:at]
            start, depth = None, 0


def inserted(text):
    """A plain COPY of rows that a client sends, as the INSERT of the same rows: a case has no client to send them."""
    found = re.match(r"copy\s+(\w+\s*(?:\([^)]*\))?)\s*from\s+stdin\s*;[^\n]*\n(.*)\n\\\.$", text, re.I | re.S)
    if not found:
        return text

    def value(field):
        if field == "\\N":
            return "null"
        quoted = field.replace("'", "''")
        return f"E'{quoted}'" if "\\" in field else f"'{quoted}'"

    rows = ["(" + ", ".join(map(value, line.split("\t"))) + ")" for line in found[2].split("\n")]
    return f"INSERT INTO {found[1].strip()} VALUES\n  " + ",\n  ".join(rows) + ";"


def is_in_body(text):
    """Whether a statement that got to a semicolon is still in the body of a function in SQL."""
    plain = QUOTED.sub("''", text)
    return re.search(r"\bbegin\s+atomic\b", plain, re.I) and not re.search(r"(;|\batomic)\s*end\s*;$", plain, re.I)


def run(psql, conn, script, **settings):
    command = [psql, "-X", "-q", conn, "-f", "-"]
    env = dict(os.environ, **settings)
    done = subprocess.run(command, input=script.encode(), env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    return done.stdout.decode("utf-8", "replace")


def answer(lines):
    """The answer of a statement, without the places of its errors."""
    out, shown = [], True
    for line in lines:
        found = re.match(r"psql:<stdin>:\d+: ([A-Z]+):  (?:(\w{5}): )?(.*)", line)
        if found:
            shown = True
            level, code, message = found.groups()
            out.append(("!" + code if level == "ERROR" else level) + " " + message)
        elif line.startswith("LOCATION:  "):
            # The last line of a message: what comes next is of the statement.
            shown = True
        elif re.match(r"LINE \d+: ", line):
            shown = False
        elif found := re.match(r"(DETAIL|HINT):  (.*)", line):
            shown = True
            out.append(f"{found[1].lower()} {found[2]}")
        elif re.match(r"(CONTEXT|QUERY):  ", line):
            shown = False
        elif shown:
            out.append(line)
    return out


def is_for_client(text):
    """Whether a statement has commands or variables of the client of the reference."""
    plain = QUOTED.sub("''", text)
    return "\\" in plain or re.search(r"(?<!:):['\"a-z_]", plain) is not None


def cases(psql, conn, texts):
    texts = list(texts)
    script = SHOWN + "".join(t + "\n" if t.startswith("\\") else f"\\echo %%%{i}\n{t}\n" for i, t in enumerate(texts))
    parts = re.split(r"^%%%(\d+)\n", run(psql, conn, script, **SETTINGS), flags=re.M)
    for i, printed in zip(parts[1::2], parts[2::2]):
        if not is_for_client(texts[int(i)]):
            yield texts[int(i)], answer(printed.split("\n")[:-1])


def main():
    psql, conn, folder, *only = sys.argv[1:]
    # With the tables of another run in it the answers would be others.
    made = run(psql, conn, f"\\set ON_ERROR_STOP on\ndrop database if exists {DATABASE};\ncreate database {DATABASE};\n\\echo made\n")
    if not made.endswith("made\n"):
        sys.exit(f"{DATABASE} could not be made again: {made}")
    conn += f" dbname={DATABASE}"
    run(psql, conn, "grant all on schema public to public;")
    for name in ["test_setup"] + FILES + COMPOSITE:
        texts = list(statements(pathlib.Path(folder, name + ".sql").read_text()))
        if name == "test_setup":
            texts = [t for t in texts if SETUP.match(t)]
        else:
            # The client of the tests is not this one.
            texts = [t for t in texts if not re.match(r"\\(pset|d|sf|x|a|t|echo|set VERB|set ECHO)", t)]
        found = list(cases(psql, conn, map(inserted, texts)))
        if only and name not in only:
            continue
        written = "".join(f"{text}\n%=\n" + "".join(a + "\n" for a in lines) + "%%\n" for text, lines in found)
        for constant, text in NAMES.items():
            written = written.replace(text, f"{{{constant}}}")
        written = written.replace(MIXED, "{PRODUCT_MIXED}")
        out = ROOT / OUT.format("teseladb-rel-data" if name in COMPOSITE else "teseladb-rel-types")
        out.mkdir(parents=True, exist_ok=True)
        (out / f"{name}.txt").write_text(written)
        print(name, len(found))


main()

#!/usr/bin/env python3
"""Asks a server of the reference for the plans of some statements, and writes them as the tests read them.

    tests/answers.py "psql -h 127.0.0.1 -p 5519 -U ref -d plans034" [joins ...]

With an empty database, `--tables` runs `plans/tables.sql`, or the file of the name after it, and writes the rows of its
tables in the catalogs, and their sizes, in `plans/tables.txt`. A file of statements `plans/<name>.sql` gives `plans/<name>.txt`: each
statement, a line with its settings, the query after its analysis, the plan and what a person reads of it. Those of `explain.sql` and `analyze.sql` have
their `EXPLAIN` and the whole plan, and no query. The trees are in
the text form of `teseladb-rel-nodes`, those of the plans without the fields that have their default. `--predicates` and
the expected output of the module of the reference that tries its proofs between conditions write `plans/predicates.txt`.
"""
import pathlib
import re
import shlex
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent / "plans"
NODES = HERE.parent.parent.parent / "teseladb-rel-nodes/src/generated"
OURS = "(select oid from pg_class where relnamespace = 'public'::regnamespace)"
CATALOGS = {
    "pg_am": "oid >= 16384",
    "pg_collation": "collnamespace = 'public'::regnamespace",
    "pg_operator": "oprnamespace = 'public'::regnamespace",
    "pg_opfamily": "opfnamespace = 'public'::regnamespace",
    "pg_opclass": "opcnamespace = 'public'::regnamespace",
    "pg_amop": "oid >= 16384",
    "pg_amproc": "oid >= 16384",
    "pg_cast": "oid >= 16384",
    "pg_type": f"typrelid in {OURS} or typrelid = 0 and typnamespace = 'public'::regnamespace"
    " and not exists (select from pg_type e where e.oid = t.typelem and e.typrelid <> 0)",
    "pg_enum": "true",
    "pg_class": f"t.oid in {OURS}",
    "pg_attribute": f"attrelid in {OURS}",
    "pg_index": f"indrelid in {OURS}",
    "pg_statistic": f"starelid in {OURS}",
    "pg_inherits": f"inhrelid in {OURS}",
    "pg_partitioned_table": f"partrelid in {OURS}",
    "pg_constraint": f"conrelid in {OURS} or contypid >= 16384",
    "pg_attrdef": f"adrelid in {OURS}",
    "pg_proc": "pronamespace = 'public'::regnamespace",
    "pg_statistic_ext": f"stxrelid in {OURS}",
    "pg_statistic_ext_data": f"stxoid in (select oid from pg_statistic_ext where stxrelid in {OURS})",
}
# The fields nobody compares.
IGNORED = {"location", "parallel_safe", "queryId", "planId", "planOrigin", "stmt_location", "stmt_len", "jitFlags"}
ARRAYS = {1000, 1005, 1007, 1009, 1010, 1015, 1016, 1021, 1022, 1028, 1182, 1231, 3645, 3807}
# The types whose values have their length before them.
TEXTS = {25, 1042, 1043, 1700, 3615, 3802}
OIDS = {24, 26, 2202, 2203, 2204, 2205, 2206, 3734, 3769, 4089, 4096}
MACADDR8 = 774
FIRST_OF_A_USER = 16384
MISSING = "<>"


def read_definitions():
    """The fields of each struct, with their name in the text and their type."""
    structs = {}
    for name, body in re.findall(r"^pub struct (\w+) \{\n(.*?)^\}", (NODES / "structs.rs").read_text(), re.S | re.M):
        structs[name] = dict(re.findall(r"^    pub (\w+): (.*?),$", body, re.M))
    found = {}
    pattern = r"^impl Text for (\w+) \{\n    fn write.*?out\.open\(\"(\w+)\"\);(.*?)out\.close"
    for name, tag, body in re.findall(pattern, (NODES / "support.rs").read_text(), re.S | re.M):
        fields = re.findall(r"out\.(?:field|location)\(\s*\"([\w.]+)\",\s*&?self\.(\w+)", body)
        found[name] = (tag, [(text, structs[name][rust]) for text, rust in fields])
    return found


DEFS = read_definitions()
CONST = ["consttype", "consttypmod", "constcollid", "constlen", "constbyval", "location", "constvalue"]
DEFS["Const"] = ("CONST", [(name, "bool" if name == "constbyval" else "i32") for name in CONST])
BY_TAG = {tag: name for name, (tag, _) in DEFS.items()}
BY_TAG["RESULT"] = "ResultPlan"


class Reader:
    """The text form of the reference taken apart: a struct is a dict, a list a list, a value its bytes."""

    def __init__(self, text):
        self.tokens = re.findall(r"\"(?:[^\"\\]|\\.)*\"|[(){}\[\]]|(?:[^\s(){}\[\]\\]|\\.)+", text)
        self.at = 0

    def next(self):
        self.at += 1
        return self.tokens[self.at - 1]

    def peek(self):
        return self.tokens[self.at] if self.at < len(self.tokens) else ""

    def value(self):
        token = self.next()
        if token == "(":
            items = []
            while self.peek() != ")":
                items.append(self.value())
            self.at += 1
            return items
        if token == "{":
            return self.fields()
        if self.peek() != "[":
            return token
        end = self.tokens.index("]", self.at)
        data = bytes(int(b) % 256 for b in self.tokens[self.at + 1 : end])
        self.at = end + 1
        return data

    def fields(self):
        fields = {"": self.next()}
        while self.peek() != "}":
            name = self.next()
            assert name.startswith(":"), name
            missing = self.peek().startswith(":") or self.peek() == "}"
            fields[name[1:]] = MISSING if missing else self.value()
        self.at += 1
        return fields


def plain(token):
    """A string without its marks."""
    return re.sub(r"\\(.)", r"\1", token[1:-1] if token.startswith('"') else token)


def quoted(text):
    return '"' + re.sub(r'(["\\])', r"\\\1", text) + '"'


def number(data, signed=True):
    return int.from_bytes(data, "little", signed=signed)


def varlena(data):
    return data[1:] if data[0] & 1 else data[4:]


def padded(size, to):
    return (size + to - 1) // to * to


def array(data):
    """An array of the reference in our layout. The places of theirs count the four bytes of its length."""
    data = data[4:]
    dims, offset, element = (number(data[i : i + 4]) for i in (0, 4, 8))
    header = 12 + dims * 8
    count = 1 if dims else 0
    for i in range(dims):
        count *= number(data[12 + i * 4 : 16 + i * 4])
    if offset:
        # The map of the nulls goes after the header, and ours says where the values start without the length.
        size = header + (count + 7) // 8
        start = padded(size, 8)
        out = bytearray(data[:4] + start.to_bytes(4, "little") + data[8:size] + bytes(start - size))
        at = offset - 4
        count = sum(data[header + i // 8] >> i % 8 & 1 for i in range(count))
    else:
        out = bytearray(data[:header]) + bytes(padded(header, 8) - header)
        at = padded(header + 4, 8) - 4
    if element not in TEXTS:
        return bytes(out + data[at:])
    for _ in range(count):
        if data[at] == 0:
            at = padded(at + 4, 4) - 4
        short = data[at] & 1
        length = data[at] >> 1 if short else number(data[at : at + 4]) >> 2
        text = data[at + (1 if short else 4) : at + length]
        out += bytes(padded(len(out), 4) - len(out)) + len(text).to_bytes(4, "little") + text
        at += length
    return bytes(out)


def int4_multirange(data):
    """Several ranges as our value has them, without the places of the bounds."""
    count = number(data[4:8])
    flags = 8 + 4 * max(count - 1, 0)
    return data[:8] + data[flags : flags + count] + bytes(padded(count, 4) - count) + data[padded(flags + count, 4) :]


def constant(fields):
    """The value of a constant."""
    if fields["constisnull"] == "true":
        return MISSING
    data, of, length = fields["constvalue"], int(fields["consttype"]), int(fields["constlen"])
    if of == 16:
        return f"bool:{'true' if data[0] else 'false'}"
    if of == 18:
        return f"char:{data[0]}"
    if of in (700, 701):
        return f"float{length}:{number(data[:length], False)}"
    if of in OIDS or length == 4 and of >= FIRST_OF_A_USER:
        # The only types of a user with four bytes are the enumerated ones.
        return f"oid:{number(data[:4], False)}"
    if length in (2, 4, 8) and of != MACADDR8:
        return f"int{length}:{number(data[:length])}"
    if of in ARRAYS:
        data = array(data)
    elif length == -1:
        data = VALUES.get(of, bytes)(varlena(data))
    elif length == -2 or of == 19:
        data = data.split(b"\0")[0]
    return "bytes:" + data.hex()


def numeric_range(data):
    """A range whose bounds have a length of one byte before them, as ours has them."""
    out, at = data[:4], 4
    while at < len(data) - 1:
        length = data[at] >> 1
        bound = data[at + 1 : at + length]
        out += bytes(padded(len(out), 4) - len(out)) + len(bound).to_bytes(4, "little") + bound
        at += length
    return out + data[-1:]


VALUES = {3906: numeric_range, 4451: int4_multirange}


def convert(value, of, short):
    """A value as our text form has it for a field of a type; `None` when it is the default and `short` leaves it out."""
    inside = re.fullmatch(r"(Option|Box|Vec)<(.*)>", of)
    kind, inner = inside.groups() if inside else ("", of)
    if of == "Bitmapset":
        members = [] if value == MISSING else value[1:]
        return None if short and not members else "(b" + "".join(" " + m for m in members) + ")"
    if value == MISSING:
        return default(kind, inner, short)
    if kind in ("Option", "Box"):
        return convert(value, inner, short)
    if kind == "Vec" and inner == "Node":
        return nodes(value, short)
    if kind == "Vec":
        return None if short and not value else "(" + " ".join(convert(v, inner, False) for v in value) + ")"
    if of == "Node":
        return node(value, short)
    if of == "String":
        return quoted(plain(value))
    if of in DEFS:
        return struct(of, value, "", short)
    if of == "u8":
        value = str(ord(plain(value)))
    value = {"and": "0", "or": "1", "not": "2"}.get(value, value)
    return None if short and value in ("0", "false") else value


def default(kind, inner, short):
    if short:
        return None
    if kind == "Vec":
        return "()"
    if kind == "Option" or inner == "Node":
        return MISSING
    if inner in DEFS:
        return struct(inner, {}, "", short)
    return {"bool": "false", "String": '""'}.get(inner, "0")


def nodes(value, short):
    if short and not value:
        return None
    if value and value[0] == "b":
        # A set inside a list is one of numbers.
        return "(" + " ".join(f"i:{v}" for v in value[1:]) + ")"
    if value and isinstance(value[0], str) and value[0] in ("i", "o", "x"):
        return "(" + " ".join(f"{value[0]}:{v}" for v in value[1:]) + ")"
    return "(" + " ".join(node(v, short) for v in value) + ")"


def node(value, short):
    if isinstance(value, dict):
        return struct(BY_TAG[value[""]], value, "", short)
    if isinstance(value, list):
        return nodes(value, short) or "()"
    if value == MISSING or value.startswith('"') or re.fullmatch(r"-?\d+|true|false", value):
        return value
    return f"f:{value}"


def struct(name, fields, prefix, short):
    tag, known = DEFS[name]
    out = [tag]
    if name == "RangeTblEntry" and isinstance(fields.get("tablefunc"), dict):
        # The reference takes the types of the columns from the function when it reads the entry.
        kept = ("coltypes", "coltypmods", "colcollations")
        fields = {**fields, **{field: fields["tablefunc"][field] for field in kept}}
    for text, of in known:
        if short and text in IGNORED:
            continue
        if text == "constvalue":
            value = constant(fields) if fields else MISSING
            value = None if short and value == MISSING else value
        elif of in DEFS:
            value = struct(of, fields, f"{prefix}{text}.", short)
            value = None if short and value == f"{{{DEFS[of][0]}}}" else value
        elif text == "location":
            value = "-1"
        else:
            value = convert(fields.get(prefix + text, MISSING), of, short)
        if value is not None:
            out.append(f":{text} {value}")
    return "{" + " ".join(out) + "}"


def tree(text, short):
    return node(Reader(text).value(), short)


class Server:
    def __init__(self, client):
        self.client = shlex.split(client) + ["-X", "-q", "-v", "ON_ERROR_STOP=1"]

    def ask(self, text, *options):
        command = [*self.client, *options, "-f", "-"]
        pipes = {"stdout": subprocess.PIPE, "stderr": subprocess.STDOUT}
        said = subprocess.run(command, input=text.encode(), check=False, **pipes)
        if said.returncode:
            sys.exit(said.stdout.decode()[-3000:] + "\n" + text[-2000:])
        return said.stdout.decode()

    def rows(self, query):
        text = self.ask(query, "-A", "-t", "-F", "\x1f", "-R", "\x1e", "-P", "null=\x1d")
        return [line.split("\x1f") for line in text.rstrip("\n").split("\x1e") if line]


def escape(value):
    if value == "\x1d":
        return "\\N"
    return value.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n")


def shown(name, of):
    """A column as text: the name of a function of an extension is not of one alone, and the statistics of several columns
    are their bytes. Those of expressions go in lines of their own."""
    if of in ("pg_ndistinct", "pg_dependencies", "pg_mcv_list"):
        return f"{name}::bytea::text"
    if of == "pg_statistic[]":
        return "null"
    if of != "regproc":
        return f"{name}::text"
    return f"case when {name}::oid >= 16384 then {name}::oid::text else {name}::text end"


def tables(server, file="tables"):
    server.ask((HERE / f"{file}.sql").read_text())
    out = expressions(server)
    for catalog, where in CATALOGS.items():
        columns = server.rows(
            "select attname, atttypid::regtype from pg_attribute where attnum > 0 and not attisdropped"
            f" and attrelid = '{catalog}'::regclass order by attnum"
        )
        names = ", ".join(shown(*column) for column in columns)
        for row in server.rows(f"select {names} from {catalog} t where {where} order by 1, 2, 3"):
            for i, (_, of) in enumerate(columns):
                if of == "pg_node_tree" and row[i] != "\x1d":
                    row[i] = tree(row[i], False)
            out.append("\t".join([catalog, *map(escape, row)]))
    sizes = "select oid, pg_relation_size(oid) / 8192, reltuples::int8 from pg_class"
    for row in server.rows(f"{sizes} where oid in {OURS} and relkind in ('r', 'i', 'm') order by 1"):
        out.append("\t".join(["size", *row]))
    out += ends(server)
    (HERE / f"{file}.txt").write_text("\n".join(out) + "\n")


def expressions(server):
    """The statistics of each expression of `CREATE STATISTICS`: the object, whether they are of the children too, and a row."""
    columns = server.rows(
        "select attname, atttypid::regtype from pg_attribute where attnum > 0 and not attisdropped"
        " and attrelid = 'pg_statistic'::regclass order by attnum"
    )
    names = ", ".join(shown(*column) for column in columns)
    rows = server.rows(
        f"select stxoid, stxdinherit::text, {names} from pg_statistic_ext_data, unnest(stxdexpr) with ordinality e"
        f" where {CATALOGS['pg_statistic_ext_data']} order by stxoid, stxdinherit, ordinality"
    )
    return ["\t".join(["expression", *map(escape, row)]) for row in rows]


def ends(server):
    """The least and the greatest value of the first column of each index, which are all a planning reads of a table."""
    columns = server.rows(
        "select distinct attrelid, attrelid::regclass, attnum, quote_ident(attname)"
        " from pg_index join pg_attribute on attrelid = indrelid and attnum = indkey[0]"
        " join pg_class i on i.oid = indexrelid join pg_class r on r.oid = indrelid"
        " join pg_am a on a.oid = i.relam join pg_type t on t.oid = atttypid"
        f" where amname = 'btree' and indpred is null and i.relkind = 'i' and typtype = 'b' and indrelid in {OURS}"
        " order by 1, 3"
    )
    out = []
    for relid, table, number, name in columns:
        end = f"select {name}::text as shown from only {table} where {name} is not null order by {name}"
        found = server.rows(f"{end} limit 1") + server.rows(f"{end} desc limit 1")
        if found:
            out.append("\t".join(["ends", relid, number, *(escape(row[0]) for row in found)]))
    # Of an index over an expression of one column, the value of the column in the first row and in the last one.
    expressions = server.rows(
        "select indrelid, indrelid::regclass, attnum, quote_ident(attname), pg_get_indexdef(indexrelid, 1, true)"
        " from pg_index join pg_attribute on attrelid = indrelid"
        " join pg_class i on i.oid = indexrelid join pg_am a on a.oid = i.relam"
        " where amname = 'btree' and indpred is null and i.relkind = 'i' and indkey[0] = 0"
        " and (select array_agg(distinct refobjsubid) from pg_depend where classid = 'pg_class'::regclass"
        " and objid = indexrelid and refobjid = indrelid and refobjsubid > 0) = array[attnum::int]"
        f" and indrelid in {OURS} order by 1, 3"
    )
    for relid, table, number, name, expression in expressions:
        end = f"select {name}::text as shown from only {table} where ({expression}) is not null order by {expression}"
        found = server.rows(f"{end} limit 1") + server.rows(f"{end} desc limit 1")
        if found:
            out.append("\t".join(["ends", relid, number, *(escape(row[0]) for row in found)]))
    return out


def logged(text, title):
    return re.findall(rf"LOG:  {title}:\nDETAIL:  (.*?)\n\n", text, re.S)


def case_of(server, case):
    lines = re.findall(r"^set .*$", case, re.M)
    settings = [found for line in lines for found in re.findall(r"\bset ([\w.]+) = (\S+?);", line)]
    statement = re.sub(r"^set .*\n", "", case, flags=re.M).strip()
    types = re.match(r"-- params \((.*?)\) \((.*?)\)\n", statement)
    params, values = (f" ({types[1]})", f"({types[2]})") if types else ("", "")
    statement = re.sub(r"^--.*\n", "", statement, flags=re.M)
    ask = [
        "set client_min_messages = log",
        "set debug_pretty_print = off",
        "set max_parallel_workers_per_gather = 0",
        "set plan_cache_mode = force_generic_plan",
        *(f"set {k} = {v}" for k, v in settings),
        "set debug_print_rewritten = on",
        f"prepare q{params} as {statement}",
        "set debug_print_rewritten = off",
        "set debug_print_plan = on",
        f"explain execute q{values}",
    ]
    said = server.ask(";\n".join(ask) + ";\n", "-A", "-t")
    queries = [q for q in logged(said, "rewritten parse tree") if ":commandType 6" not in q[:40]]
    plans = logged(said, "plan")
    assert len(queries) == 1 and len(plans) == 1, said
    header = " ".join(f"{k}={v}" for k, v in settings)
    shown = said.rstrip("\n").split("\n\n")[-1]
    return "\n--\n".join([statement, header, tree(queries[0], False), tree(plans[0], True), shown])


def explained(server, case):
    """A statement with `EXPLAIN`, its settings, its plan and what it gives."""
    settings = re.findall(r"^set (\w+) = (\S+);$", case, re.M)
    statement = re.sub(r"^set .*\n", "", case, flags=re.M).strip()
    ask = [
        "set client_min_messages = log",
        "set debug_pretty_print = off",
        *(f"set {k} = {v}" for k, v in [("max_parallel_workers_per_gather", 0), *settings]),
        "set debug_print_plan = on",
        statement,
    ]
    said = server.ask(";\n".join(ask) + ";\n", "-A", "-t")
    [plan] = logged(said, "plan")
    header = " ".join(f"{k}={v}" for k, v in settings)
    shown = said.rstrip("\n").split("\n\n")[-1]
    # The namespace of the format is a name that only one crate has.
    shown = re.sub(r'xmlns="[^"]*"', 'xmlns="@"', shown)
    return "\n--\n".join([statement, header, tree(plan, False), shown])


def predicates(server, expected):
    """The cases of the reference for what a condition says of another, from the output it expects."""
    found = []
    ask = "set client_min_messages = log;\nset debug_pretty_print = off;\nset debug_print_rewritten = on;\n"
    text = re.sub(r"^--.*\n", "", pathlib.Path(expected).read_text(), flags=re.M)
    for query, said in re.findall(r"test_predtest\(\$\$\n(.*?)\n\$\$\);\n-\[ RECORD.*?\n(.*?)\n\n", text + "\n\n", re.S):
        answers = re.findall(r"^\w+_by +\| (\w)$", said, re.M)
        assert len(answers) == 4, said
        [tree_text] = logged(server.ask(ask + query + ";\n", "-A", "-t"), "rewritten parse tree")
        found.append("\n--\n".join([query, "".join(answers), tree(tree_text, False)]))
    (HERE / "predicates.txt").write_text("\n%%\n".join(found) + "\n")


def main():
    server = Server(sys.argv[1])
    names = sys.argv[2:]
    if names[:1] == ["--tables"]:
        tables(server, *names[1:])
        return
    if names[:1] == ["--predicates"]:
        predicates(server, names[1])
        return
    for name in names or sorted(p.stem for p in HERE.glob("*.sql") if not p.stem.endswith("tables")):
        cases = re.split(r"^%%\n", (HERE / f"{name}.sql").read_text(), flags=re.M)
        ask = explained if name in ("explain", "analyze") else case_of
        found = [ask(server, case.strip()) for case in cases if case.strip()]
        (HERE / f"{name}.txt").write_text("\n%%\n".join(found) + "\n")


if __name__ == "__main__":
    main()

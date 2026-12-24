#!/usr/bin/env python3
"""Writes the functions of the catalog that the files of the scalar types of the reference have (029).

    python3 scripts/gen-rel-scalar-functions.py <tree of the reference>

It leaves in crates/teseladb-rel-types/tests/functions.txt a line for each file: its name and the functions, by `prosrc`,
that pg_proc.dat has in the language of the server.
"""
import pathlib
import re
import sys

OUT = pathlib.Path(__file__).resolve().parent.parent / "crates/teseladb-rel-types/tests/functions.txt"
ADT = """ascii bool bytea cash char cryptohashfuncs date datetime datum dbsize encode float formatting geo_ops int int8 like mac
mac8 misc name network numeric numutils oid oid8 oracle_compat pg_lsn pseudorandomfuncs pseudotypes quote regexp tid
timestamp uuid varbit varchar varlena version xid""".split()
OTHERS = ["access/hash/hashfunc.c", "access/nbtree/nbtcompare.c", "utils/hash/pg_crc.c", "utils/mb/mbutils.c"]


def main():
    source = pathlib.Path(sys.argv[1]) / "src"
    names = set()
    for entry in re.findall(r"\{ oid => .*?\},\n", (source / "include/catalog/pg_proc.dat").read_text(), re.S):
        found = re.search(r"prosrc => '(\w+)'", entry)
        if found and not re.search(r"prolang => '(sql|c|plpgsql)'", entry):
            names.add(found.group(1))
    lines = []
    for file in sorted([f"utils/adt/{name}.c" for name in ADT] + OTHERS):
        text = (source / "backend" / file).read_text()
        defined = set(re.findall(r"^(\w+)\(PG_FUNCTION_ARGS\)", text, re.M))
        for macro, functions in re.findall(r"^PSEUDOTYPE_DUMMY_(\w+)_FUNCS?\((\w+)\);", text, re.M):
            ends = {"INPUT": ["in"], "IO": ["in", "out"], "RECEIVE": ["recv"], "BINARY_IO": ["recv", "send"]}[macro]
            defined |= {f"{functions}_{end}" for end in ends}
        if defined & names:
            lines.append(" ".join([file.split("/")[-1], *sorted(defined & names)]))
    OUT.write_text("\n".join(lines) + "\n")


if __name__ == "__main__":
    main()

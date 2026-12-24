#!/usr/bin/env python3
"""Writes the typed rows of the catalogs (031) from the seed of teseladb-rel-core.

    scripts/gen-rel-forms.py            writes crates/teseladb-rel-catalog/src/forms/{first,second}.rs
"""
import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parent.parent
DATA = ROOT / "crates/teseladb-rel-core/src/catalog_data"
OUT = ROOT / "crates/teseladb-rel-catalog/src/forms"
FIXED = {"bool": "bool", "char": "u8", "int2": "i16", "int4": "i32", "int8": "i64", "float4": "f32", "float8": "f64",
         "oid": "Oid", "regproc": "Oid", "xid": "Oid", "pg_lsn": "i64", "timestamptz": "i64", "name": "String"}
VARIABLE = {"text": "String", "pg_node_tree": "String", "int2vector": "Vec<i16>", "oidvector": "Vec<Oid>",
            "_oid": "Vec<Oid>", "_int2": "Vec<i16>", "_text": "Vec<String>", "_char": "Vec<u8>", "_float4": "Vec<f32>"}
VECTORS = {"int2vector", "oidvector"}
KEYWORDS = {"type", "ref"}


def catalogs():
    lines = iter((DATA / "seed.txt").read_text().splitlines())
    for line in lines:
        if not line.startswith("create "):
            continue
        name, columns, fixed = line.split()[1], [], True
        next(lines)
        for column in lines:
            if column.strip() == ")":
                break
            column, _, rest = column.strip().rstrip(", ").partition(" = ")
            kind, _, null = rest.partition(" ")
            if null:
                filled = null == "FORCE NOT NULL"
            else:
                filled = fixed and kind in FIXED
            fixed = fixed and kind in FIXED and filled
            columns.append((column, kind, filled))
        yield name, columns


def main():
    ids = (DATA / "ids.rs").read_text()
    pieces = []
    for name, columns in catalogs():
        module = re.search(rf"pub mod {name} \{{(.*?)\n\}}", ids, re.S).group(1)
        relation = re.search(r"pub const (\w+_RELATION_ID): Oid", module).group(1)
        title = "".join(p.capitalize() for p in name.split("_"))
        body = []
        for column, kind, filled in columns:
            rust = FIXED.get(kind) or VARIABLE.get(kind) or "Datum"
            if kind in VECTORS:
                rust = "Vector<i16>" if kind == "int2vector" else "Vector<Oid>"
            field = f"r#{column}" if column in KEYWORDS else column
            # A value without a type of its own has no empty one, so it is always an option.
            optional = not filled or rust == "Datum"
            body.append(f"    {field}: {f'Option<{rust}>' if optional else rust},")
        pieces.append(f"form!({title}, {name}, {relation}, {{\n" + "\n".join(body) + "\n});\n")
    half = len(pieces) // 2 + 4
    for file, part in (("first", pieces[:half]), ("second", pieces[half:])):
        text = "//! Written by `scripts/gen-rel-forms.py`: do not edit.\n\nuse super::*;\n\n" + "\n".join(part)
        (OUT / f"{file}.rs").write_text(text)


main()

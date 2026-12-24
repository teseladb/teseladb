#!/usr/bin/env python3
"""Writes the words of the grammar that pg_get_keywords lists (029).

    python3 scripts/gen-rel-keywords.py <tree of the reference>

It reads src/include/parser/kwlist.h and leaves crates/teseladb-rel-types/src/generated/keywords.rs.
"""
import pathlib
import re
import sys

OUT = pathlib.Path(__file__).resolve().parent.parent / "crates/teseladb-rel-types/src/generated/keywords.rs"
CODES = {"UNRESERVED": "U", "COL_NAME": "C", "TYPE_FUNC_NAME": "T", "RESERVED": "R"}


def main():
    text = (pathlib.Path(sys.argv[1]) / "src/include/parser/kwlist.h").read_text()
    words = re.findall(r'^PG_KEYWORD\("(\w+)", \w+, (\w+)_KEYWORD, (\w+)\)', text, re.M)
    lines = [f'    ("{word}", b\'{CODES[kind]}\', {str(label == "BARE_LABEL").lower()}),' for word, kind, label in words]
    head = ["//! The words of the grammar. Written by scripts/gen-rel-keywords.py.", "",
            "/// Each word, the letter of its category and whether it is a label without `AS`.",
            "pub const KEYWORDS: &[(&str, u8, bool)] = &["]
    OUT.write_text("\n".join(head + lines + ["];", ""]))


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Writes crates/teseladb-rel-catalog/src/system_views/generated/ from the statements of the reference (031 FR-009).

    python3 scripts/gen-rel-system-views.py <source tree of the reference>

The statements are the same, without the comments between them; the bodies of the functions keep theirs.
"""
import pathlib
import re
import sys

OUT = pathlib.Path(__file__).resolve().parent.parent / "crates/teseladb-rel-catalog/src/system_views/generated"
FILES = {"system_functions.sql": "functions.sql", "system_views.sql": "views.sql",
         "information_schema.sql": "information_schema.sql"}
PIECE = re.compile(r"(?P<keep>\$(\w*)\$.*?\$\2\$|[eE]'(?:\\.|''|[^'\\])*'|'(?:''|[^'])*'|\"[^\"]*\")|/\*.*?\*/|--[^\n]*", re.S)
FEATURES = ("INSERT INTO information_schema.sql_features (feature_id, feature_name, sub_feature_id, "
            "sub_feature_name, is_supported, comments) VALUES\n")


def without_comments(text):
    text = PIECE.sub(lambda m: m["keep"] or "", text)
    text = re.sub(r"[ \t]+\n", "\n", text)
    return re.sub(r"\n{3,}", "\n\n", text).strip() + "\n"


def features(text):
    rows = []
    for line in text.splitlines():
        fields = line.split("\t")
        assert len(fields) == 6 and "\\" not in line, line
        rows.append("(" + ", ".join("'" + f.replace("'", "''") + "'" for f in fields) + ")")
    return FEATURES + ",\n".join(rows) + ";\n"


def main():
    source = pathlib.Path(sys.argv[1]) / "src/backend/catalog"
    OUT.mkdir(parents=True, exist_ok=True)
    for name, out in FILES.items():
        (OUT / out).write_text(without_comments((source / name).read_text()))
    (OUT / "features.sql").write_text(features((source / "sql_features.txt").read_text()))


main()

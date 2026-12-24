#!/usr/bin/env python3
"""Writes the tables of the encodings of crates/teseladb-rel-types from those of the reference (029 FR-009): the trees that
go from and to UTF-8 in data/encodings.bin, and where each one is, with the smaller tables, in src/generated/encodings.rs.

    python3 scripts/gen-rel-encodings.py <source tree of the reference>
"""
import pathlib
import re
import struct
import sys

CRATE = pathlib.Path(__file__).resolve().parent.parent / "crates/teseladb-rel-types"
HEAD = """//! The tables of the encodings. Written by scripts/gen-rel-encodings.py: change it there.

use crate::encoding::convert::Radix;

"""


def clean(path):
    return re.sub(r"/\*.*?\*/", "", path.read_text(), flags=re.S)


def numbers(text):
    return [int(n, 0) for n in re.findall(r"\b0[xX][0-9a-fA-F]+|\b\d+\b", text)]


def body(text, name):
    """The values of an array."""
    return numbers(re.search(r"\b" + name + r"(?:\[[^\]]*\])+\s*=\s*\{(.*?)\n\};", text, re.S).group(1))


def write(out, doc, name, kind, items):
    out.append(f"/// {doc}\n#[rustfmt::skip]\npub static {name}: &[{kind}] = &[")
    line = "   "
    for item in items:
        if len(line) + len(item) + 2 > 118:
            out.append(line)
            line = "   "
        line += f" {item},"
    out += [line, "];\n"]


def groups(values, size):
    return [f"({', '.join(f'0x{v:x}' for v in values[at:at + size])})" for at in range(0, len(values), size)]


def tree(out, data, path):
    """Where a tree is and its limits. Its values go to the data."""
    text = clean(path)
    fields = re.search(r"pg_mb_radix_tree \w+ =\s*\{(.*?)\};", text, re.S).group(1)
    wide, table = re.search(r"NULL,\s*(\w+_table)", fields), re.search(r"(\w+_table)", fields).group(1)
    values = numbers(re.sub(r"\w+_table", "", fields))
    entries = body(text, table)
    name = path.stem.upper()
    roots, limits, at = [], [], 0
    for length in range(1, 5):
        roots.append(f"0x{values[at]:x}")
        pairs = [f"(0x{values[at + 1 + 2 * n]:x}, 0x{values[at + 2 + 2 * n]:x})" for n in range(length)]
        limits.append(f"[{', '.join(pairs + ['(0, 0)'] * (4 - length))}]")
        at += 1 + 2 * length
    assert at == len(values), path
    out.append(f"/// The tree of {path.name}.\n#[rustfmt::skip]\npub static {name}: Radix = Radix {{")
    out.append(f"    wide: {'true' if wide else 'false'}, offset: {len(data)}, roots: [{', '.join(roots)}],")
    out.append("    limits: [\n" + "".join(f"        {each},\n" for each in limits) + "    ],\n};\n")
    data += struct.pack(f"<{len(entries)}{'I' if wide else 'H'}", *entries)
    combined = re.search(r"\b((?:LU|UL)map\w+_combined)\b", text)
    if combined:
        write(out, f"The pairs of characters of {path.name}.", f"{name}_PAIRS", "(u32, u32, u32)",
              groups(body(text, combined.group(1)), 3))


def main():
    source = pathlib.Path(sys.argv[1]) / "src/backend/utils/mb"
    procs, out, data = source / "conversion_procs", [], bytearray()
    for path in sorted((source / "Unicode").glob("*.map")):
        tree(out, data, path)
    for path in ("cyrillic/cyrillic.c", "latin2_and_win1250/latin2_and_win1250.c"):
        text = clean(procs / path)
        for name in re.findall(r"static const unsigned char (\w+)\[\]", text):
            values = body(text, name)
            assert len(values) == 128, name
            changed = re.sub(r"_?2_?", "_TO_", name.replace("iso88592", "LATIN_TWO").replace("1251", "ONE").replace("1250", "FIFTY"), count=1)
            changed = changed.replace("LATIN_TWO", "latin2").replace("ONE", "1251").replace("FIFTY", "1250")
            write(out, f"The bytes from 128 of `{name}`.", changed.upper(), "u8", [f"0x{v:02x}" for v in values])
    values = body(clean(procs / "euc_jp_and_sjis/sjis.map"), "ibmkanji")
    write(out, "The characters of a maker: as one selects them, in SJIS and in EUC_JP.", "IBM_KANJI", "(i32, i32, i32)",
          groups(values[:-3], 3))
    text = clean(procs / "euc_tw_and_big5/big5.c")
    for name, changed in (("big5Level1ToCnsPlane1", "BIG5_TO_PLANE_1"), ("cnsPlane1ToBig5Level1", "PLANE_1_TO_BIG5"),
                          ("big5Level2ToCnsPlane2", "BIG5_TO_PLANE_2"), ("cnsPlane2ToBig5Level2", "PLANE_2_TO_BIG5"),
                          ("b1c4", "BIG5_AND_PLANE_4"), ("b2c3", "BIG5_AND_PLANE_3")):
        write(out, f"`{name}`.", changed, "(u16, u16)", groups(body(text, name), 2))
    (CRATE / "src/generated/encodings.rs").write_text(HEAD + "\n".join(out).rstrip() + "\n")
    (CRATE / "data/encodings.bin").write_bytes(data)


if __name__ == "__main__":
    main()

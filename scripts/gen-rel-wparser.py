#!/usr/bin/env python3
"""Writes crates/teseladb-rel-data/src/fts/parser/table.rs from the parser of texts of the reference (030 FR-008).

    python3 scripts/gen-rel-wparser.py <source tree of the reference>
"""
import pathlib
import re
import subprocess
import sys

OUT = pathlib.Path(__file__).resolve().parent.parent / "crates/teseladb-rel-data/src/fts/parser/table.rs"
TESTS = {"p_isEOF": "End", "p_isignore": "Ignored", "p_isasclet": "AsciiLetter", "p_isalpha": "Alpha",
         "p_isnotalnum": "NotAlnum", "p_isalnum": "Alnum", "p_isdigit": "Digit", "p_isxdigit": "HexDigit",
         "p_isspace": "Space", "p_isspecial": "Mark", "p_isstophost": "HostWanted", "p_ishost": "Host",
         "p_isURLPath": "UrlPath", "p_isurlchar": "UrlChar", "NULL": "Any"}
KINDS = {"ASCIIWORD": "ASCII_WORD", "WORD_T": "WORD", "NUMWORD": "NUM_WORD", "EMAIL": "EMAIL", "URL_T": "URL",
         "HOST": "HOST", "SCIENTIFIC": "SCIENTIFIC", "VERSIONNUMBER": "VERSION", "NUMPARTHWORD": "NUM_PART",
         "PARTHWORD": "PART", "ASCIIPARTHWORD": "ASCII_PART", "SPACE": "SPACE", "TAG_T": "TAG", "PROTOCOL": "PROTOCOL",
         "NUMHWORD": "NUM_HYPHENATED", "ASCIIHWORD": "ASCII_HYPHENATED", "HWORD": "HYPHENATED", "URLPATH": "URL_PATH",
         "FILEPATH": "FILE", "DECIMAL_T": "DECIMAL", "SIGNEDINT": "SIGNED", "UNSIGNEDINT": "UNSIGNED",
         "XMLENTITY": "ENTITY"}
SPECIAL = {"SpecialTags": "Tags", "SpecialFURL": "FullUrl", "SpecialHyphen": "Hyphen", "SpecialVerVersion": "Version"}


def rust_name(state):
    name = state.removeprefix("TPS_")
    return name.replace("XML", "Xml").replace("URL", "Url").replace("FURL", "FullUrl").replace("AN", "Alnum") \
        .replace("EscapeKK", "EscapeTwo").replace("EscapeK", "EscapeOne").replace("BackSleshed", "Backslash")


def rule(text):
    test, char, flags, state, kind, special = re.fullmatch(
        r"\s*(\w+), ('(?:\\.|.)'|0), ([\w | ]+), (\w+), (\w+), (\w+)\s*", text).groups()
    test = f"Test::Is(b{char})" if test == "p_iseqC" else f"Test::{TESTS[test]}"
    flags = " | ".join(flags.split(" | ")).replace("A_", "")
    state = "None" if state == "TPS_Null" else f"Some(State::{rust_name(state)})"
    kind = "0" if kind == "0" else f"kind::{KINDS[kind]}"
    special = "None" if special == "NULL" else f"Some(Special::{SPECIAL[special]})"
    return f"rule({test}, {flags}, {state}, {kind}, {special})"


def main(tree):
    text = (tree / "src/backend/tsearch/wparser_def.c").read_text()
    states = re.search(r"TPS_Base = 0,(.*?)TPS_Null", text, re.S)[1]
    states = ["TPS_Base"] + re.findall(r"TPS_\w+", states)
    tables = dict(re.findall(r"TParserStateActionItem action(TPS_\w+)\[\] = \{\n(.*?)\n\};", text, re.S))
    marks = re.search(r"strange_letter\[\] = \{(.*?)\};", text, re.S)[1]
    marks = re.findall(r"^\s*0x([0-9A-F]+)", marks, re.M)
    widths = (tree / "src/include/common/unicode_nonspacing_table.h").read_text()
    widths = re.findall(r"\{0x([0-9A-F]+), 0x([0-9A-F]+)\}", widths)
    out = ["//! What the parser of texts does in each state. Written by scripts/gen-rel-wparser.py from the tables of the",
           "//! reference (see NOTICE): do not edit it.", "", "use super::machine::*;", "use super::kind;", "",
           "/// The states.", "#[derive(Clone, Copy, Debug, PartialEq, Eq)]", "pub enum State {"]
    out += [f"    {rust_name(s)}," for s in states]
    out += ["}", "", "/// The rules of each state, of which the first one whose test passes is followed.",
            f"pub static RULES: [&[Rule]; {len(states)}] = ["]
    for state in states:
        rules = re.findall(r"^\s*\{(.*)\},?$", tables[state], re.M)
        out += [f"    // {rust_name(state)}", "    &["] + [f"        {rule(r)}," for r in rules] + ["    ],"]
    out += ["];", "", "/// Marks that take a place of their own, which are not letters and do not end a word.",
            f"pub static SPACING_MARKS: [u32; {len(marks)}] = ["] + [f"    0x{m}," for m in marks]
    out += ["];", "", "/// The characters that take no place: the first and the last of each run.",
            f"pub static NO_WIDTH: [(u32, u32); {len(widths)}] = ["] + [f"    (0x{a}, 0x{b})," for a, b in widths] + ["];", ""]
    OUT.write_text("\n".join(out))
    subprocess.run(["rustfmt", "--edition", "2024", str(OUT)], check=True)


main(pathlib.Path(sys.argv[1]))

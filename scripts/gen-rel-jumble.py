#!/usr/bin/env python3
"""Generates what each node adds to the identifier of a query (028 FR-009) from what the build of the reference generates.

  python3 scripts/gen-rel-jumble.py <build of the reference>

It reads `src/backend/nodes/queryjumblefuncs.{funcs,switch}.c` and `nodetags.h` of the build, and the types of the fields from
the nodes of this repository.
"""

import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
NODES = ROOT / "crates/teseladb-rel-nodes/src"
OUT = ROOT / "crates/teseladb-rel-parse/src/jumble/generated.rs"
# Written by hand in jumble/mod.rs, as in the reference.
CUSTOM = {"A_Const": "a_const", "Param": "param", "VariableSetStmt": "variable_set_stmt"}
# Values, which are variants of `Node` here.
VALUES = {"Integer", "Float", "Boolean", "String", "BitString"}
# A query does not reach them: the first holds what has no function in the reference either, and the other is of a plan.
UNREACHED = {"RTEPermissionInfo", "ElidedNode"}
NUMBERS = {"bool", "u8", "i8", "i16", "u16", "i32", "u32", "i64", "u64", "f64", "Oid"}


def plain(name: str) -> str:
    return name.replace("_", "").lower()


def snake(name: str) -> str:
    return "jumble_" + re.sub(r"(?<=[a-z0-9])([A-Z])", r"_\1", name).lower()


def main() -> None:
    build = pathlib.Path(sys.argv[1]) / "src/backend/nodes"
    tags = dict(re.findall(r"T_(\w+) = (\d+)", (build / "nodetags.h").read_text()))
    functions = (build / "queryjumblefuncs.funcs.c").read_text()
    switch = re.findall(r"case T_(\w+):", (build / "queryjumblefuncs.switch.c").read_text())
    text = (NODES / "generated/structs.rs").read_text() + (NODES / "value.rs").read_text()
    structs = {}
    for m in re.finditer(r"pub struct (\w+) \{(.*?)\}", text, re.S):
        structs[m[1]] = {plain(n): (n, t) for n, t in re.findall(r"pub (\w+): (.+),", m[2])}
    enums = set(re.findall(r"pub enum (\w+)", (NODES / "generated/enums.rs").read_text()))
    bodies = {m[1]: m[2] for m in re.finditer(r"^_jumble(\w+)\(JumbleState \*jstate, Node \*node\)\n\{(.*?)^\}", functions, re.S | re.M)}

    def field(struct: str, path: str) -> tuple[str, str]:
        out = []
        for part in path.split("."):
            name, kind = structs[struct][plain(part)]
            out.append(name)
            struct = kind
        return ".".join(out), kind

    code, arms, absent = [], [], []
    for name in switch:
        if name in VALUES | UNREACHED:
            continue
        if name not in structs:
            absent.append(name)
            continue
        if name in CUSTOM:
            arms.append(f"        Node::{name}(n) => super::{CUSTOM[name]}(j, n),")
            continue
        arms.append(f"        Node::{name}(n) => {snake(name)}(j, n),")
        steps = []
        for what, args in re.findall(r"JUMBLE_(\w+)\((.*?)\);", bodies[name]):
            if what == "CUSTOM":
                steps.append(f"super::range_table_eref(j, n.{field(name, args.split(', ')[1])[0]}.as_deref());")
                continue
            path, kind = field(name, args.split(",")[0])
            if what == "FIELD" and kind in enums:
                steps.append(f"j.append(&(n.{path} as i32).to_le_bytes());")
            elif what == "FIELD" and kind in NUMBERS:
                value = {"bool": f"u8::from(n.{path})", "Oid": f"n.{path}.0"}.get(kind, f"n.{path}")
                steps.append(f"j.append(&{value}.to_le_bytes());")
            elif what == "STRING" and kind == "Option<String>":
                steps.append(f"j.string(n.{path}.as_deref());")
            elif what == "LOCATION":
                steps.append(f"j.location(false, n.{path}, None);")
            elif what == "ELEMENTS":
                steps.append(f"super::elements(j, &n.{path}, n)?;")
            elif what == "NODE" and kind == "Vec<Node>":
                steps.append(f"j.list(&n.{path})?;")
            elif what == "NODE" and kind == "Option<Node>":
                steps.append(f"j.optional(n.{path}.as_ref())?;")
            elif what == "NODE" and (inner := re.fullmatch(r"Option<Box<(\w+)>>", kind)):
                steps += [f"match &n.{path} {{", f"    Some(n) => {'super::' + CUSTOM[inner[1]] if inner[1] in CUSTOM else snake(inner[1])}(j, n)?,", "    None => j.null(),", "}"]
            else:
                raise SystemExit(f"{name}.{path}: {what} of {kind}")
        used = "n" if any("n." in s for s in steps) else "_"
        code += [f"fn {snake(name)}(j: &mut Jumble<'_>, {used}: &{name}) -> SqlResult<()> {{", f"    j.tag({tags[name]})?;",
                 *("    " + s for s in steps), "    Ok(())", "}", ""]
    constants = [f"pub(super) const {n}: i32 = {tags[t]};" for n, t in
                 [("LIST", "List"), ("INT_LIST", "IntList"), ("OID_LIST", "OidList"), ("XID_LIST", "XidList"), ("INTEGER", "Integer"),
                  ("FLOAT", "Float"), ("BOOLEAN", "Boolean"), ("STRING", "String"), ("BIT_STRING", "BitString"), ("A_CONST", "A_Const"),
                  ("PARAM", "Param"), ("VARIABLE_SET_STMT", "VariableSetStmt"), ("ALIAS", "Alias")]]
    OUT.write_text("\n".join([
        "//! Generated by scripts/gen-rel-jumble.py from the build of the reference (see NOTICE). Do not edit.", "",
        "use teseladb_rel_core::SqlResult;", "use teseladb_rel_nodes::*;", "", "use super::Jumble;", "", *constants, "",
        "/// Adds a node that is not a value nor a list; `false` when its kind is not known.",
        "pub(super) fn node(j: &mut Jumble<'_>, n: &Node) -> SqlResult<bool> {", "    match n {", *arms,
        "        _ => return Ok(false),", "    }?;", "    Ok(true)", "}", "",
        "/// Adds a query.", "pub(super) fn query(j: &mut Jumble<'_>, n: &Query) -> SqlResult<()> {", "    jumble_query(j, n)", "}", "", *code]) + "\n")
    subprocess.run(["rustfmt", "--edition", "2024", "--config-path", str(ROOT), str(OUT)], check=True)
    print(f"{len(arms)} nodes; these are not nodes here: {' '.join(absent)}")


main()

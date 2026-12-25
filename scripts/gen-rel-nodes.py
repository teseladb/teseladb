#!/usr/bin/env python3
"""Generates the nodes of teseladb-rel-nodes from the headers of the reference (027 FR-009, D-249).

  python3 scripts/gen-rel-nodes.py <checkout of the reference>

Rules: a struct pointer is `Option<Box<T>>`, a pointer to `Node` or to an abstract struct is `Option<Node>`, `List *` is
`Vec<Node>`, `char *` is `Option<String>`, an array is a `Vec` and an embedded base keeps its field. Fields are in snake case and enumeration
variants in camel case; the text form of a node keeps the names of the reference.
"""

import pathlib
import re
import subprocess
import sys

OUT = pathlib.Path(__file__).resolve().parent.parent / "crates/teseladb-rel-nodes/src/generated"
HEADERS = ["nodes/nodes.h", "nodes/lockoptions.h", "nodes/primnodes.h", "nodes/parsenodes.h", "nodes/plannodes.h"]
EXTRA = {"nodes/pathnodes.h": ["PlaceHolderVar", "PlaceHolderInfo", "AppendRelInfo"], "access/cmptype.h": ["CompareType"],
         "access/sdir.h": ["ScanDirection"]}
SCALARS = {
    "bool": "bool", "char": "u8", "int": "i32", "int8": "i8", "int16": "i16", "int32": "i32", "int64": "i64", "long": "i64",
    "uint8": "u8", "bits8": "u8", "uint16": "u16", "uint32": "u32", "bits32": "u32", "uint64": "u64", "double": "f64",
    "AttrNumber": "i16", "Index": "u32", "Oid": "Oid", "ParseLoc": "i32", "Cost": "f64", "Selectivity": "f64",
    "Cardinality": "f64", "AclMode": "u64", "StrategyNumber": "u16", "SubTransactionId": "u32", "RelFileNumber": "u32",
    "LOCKMODE": "i32", "Relids": "Bitmapset", "Bitmapset": "Bitmapset", "Size": "usize", "RegProcedure": "Oid",
}
KEYWORDS = {"type", "use", "match", "ref", "where", "in", "move", "mod", "loop", "final", "box", "self", "yield", "override", "as"}
SKIP = {"Node", "ErrorSaveContext", "A_Const", "Const", "Alias_", "Bitmapset"}
# What a node keeps only to be written back, which no walk goes through.
NOT_WALKED = {("JsonConstructorExpr", "orig_query")}
IGNORE_EQ = {"ParseLoc"}
NODE_POINTERS = {"Node", "Expr"}
# The nodes of a plan the reference does not have (034 FR-006).
OWN = """
/* Reads a table where its rows are, which sends only those that meet remotequal. With a plan below, which groups in the first of
 * two phases, it sends the groups instead; that plan runs when the ranges do not do it. */
typedef struct RemoteScan
{
    Scan scan;
    List *remotequal;
} RemoteScan;

/* A nested loop whose inner side is found by its whole key, for up to batchrows rows of the outer side at a time. */
typedef struct LookupJoin
{
    NestLoop nest;
    int batchrows;
} LookupJoin;

/* Gives the rows whose keys fall to this worker: those of its own plan and those the other workers send it. */
typedef struct Exchange
{
    Plan plan;
    List *hashkeys;
    List *hashoperators;
    List *hashcollations;
    bool isinner;
} Exchange;
"""


def snake(name: str) -> str:
    name = name.replace("IDs", "Ids")
    name = re.sub(r"(?<=[a-z0-9])([A-Z])", r"_\1", name)
    name = re.sub(r"(?<=[A-Z])([A-Z][a-z])", r"_\1", name).lower()
    return name + "_" if name in KEYWORDS else name


def camel(name: str) -> str:
    if "_" not in name:
        return name[0].upper() + name[1:]
    parts = [p for p in name.split("_") if p]
    out = "".join(p[0].upper() + (p[1:].lower() if p.isupper() or p[1:].isdigit() else p[1:]) for p in parts)
    return out if out[0].isalpha() else "V" + out


def strip(text: str) -> str:
    text = re.sub(r"/\*.*?\*/", " ", text, flags=re.S)
    return re.sub(r"\\\n", " ", text)


class Field:
    def __init__(self, ctype, pointer, name, attrs, array):
        self.ctype, self.pointer, self.name, self.attrs, self.array = ctype, pointer, name, attrs, array
        self.rust = snake(name)


def attrs_of(text: str) -> set[str]:
    return {a.strip() for a in re.split(r",(?![^(]*\))", text)} if text else set()


def parse(text: str):
    # A type of Rust has this name: the node of the plan takes another one.
    text = re.sub(r"\bResult\b", "ResultPlan", text)
    enums, structs, defines = [], [], []
    for m in re.finditer(r"^#define\s+([A-Z_][A-Z0-9_]*)\s+(.+)$", text, re.M):
        defines.append((m[1], m[2].strip()))
    text = re.sub(r"^\s*#.*$", "", text, flags=re.M)
    for m in re.finditer(r"typedef enum(?:\s+\w+)?\s*\{(.*?)\}\s*(\w+)\s*;", text, re.S):
        enums.append((m.start(), m[2], [v.strip() for v in m[1].split(",") if v.strip()]))
    for m in re.finditer(r"(?:typedef\s+)?struct\s+(\w+)\s*\{(.*?)\n\}\s*(\w+)?\s*;", text, re.S):
        name, body = m[3] or m[1], m[2]
        base = re.match(r"\s*pg_node_attr\(((?:[^()]|\([^()]*\))*)\)", body)
        node_attrs = attrs_of(base[1]) if base else set()
        body = body[base.end():] if base else body
        fields = []
        for line in (part.strip() for part in body.split(";")):
            if not line:
                continue
            attr = re.search(r"pg_node_attr\(((?:[^()]|\([^()]*\))*)\)", line)
            line = re.sub(r"pg_node_attr\((?:[^()]|\([^()]*\))*\)", "", line).strip()
            line = re.sub(r"\b(struct|const|union|pg_restrict)\b", "", line)
            if re.search(r"\(\s*\*", line):
                continue  # a pointer to a function
            fm = re.match(r"(\w+)\s*(\**)\s*(\w+)\s*(\[.*\])?$", " ".join(line.split()))
            if not fm:
                raise SystemExit(f"{name}: cannot read the field {line!r}")
            fields.append(Field(fm[1], len(fm[2]), fm[3], attrs_of(attr[1] if attr else ""), fm[4]))
        structs.append((name, node_attrs, fields))
    return enums, structs, defines


def main() -> None:
    root = pathlib.Path(sys.argv[1]) / "src/include"
    enums, structs, defines = [], [], []
    for header in HEADERS:
        e, s, d = parse(strip((root / header).read_text()))
        enums, structs, defines = enums + e, structs + s, defines + d
    for header, wanted in EXTRA.items():
        e, s, _ = parse(strip((root / header).read_text()))
        enums += [x for x in e if x[1] in wanted]
        structs += [x for x in s if x[0] in wanted]
    structs += parse(strip(OWN))[1]
    enums = [e for e in enums if e[1] != "NodeTag"]
    # What points to an abstract struct points to any of the nodes that start with it.
    NODE_POINTERS.update(name for name, attrs, _ in structs if "abstract" in attrs)
    # A node with the fields of another and its own tag.
    for alias in ("DistinctExpr", "NullIfExpr"):
        structs += [(alias, attrs, fields) for name, attrs, fields in structs if name == "OpExpr"]
    enum_names = {e[1] for e in enums}
    structs = [s for s in structs if s[0] not in SKIP]
    names = {s[0] for s in structs} | {"A_Const", "Const"}
    # A struct is a node when it starts with a tag or with another struct.
    nodes = [s[0] for s in structs if s[2] and "abstract" not in s[1]
             and (s[2][0].ctype == "NodeTag" or (s[2][0].ctype in names and not s[2][0].pointer))]
    lines = ["//! Generated by scripts/gen-rel-nodes.py from the node headers of the reference (see NOTICE). Do not edit.", "",
             "#![allow(missing_docs, non_camel_case_types, clippy::enum_variant_names, clippy::large_enum_variant, clippy::derivable_impls)]", ""]
    macros = {n: int(v.strip('() '), 0) for n, v in ((n, re.sub(r'/\*.*', '', v)) for n, v in defines) if re.fullmatch(r'\(?(-?\d+|0x[0-9A-Fa-f]+)\)?', v.strip())}
    macros["PG_INT32_MAX"] = 2**31 - 1
    enum_lines = lines + ["use crate::support::{ReadError, Reader, Text, TextEnum, Writer};", ""]
    for _, name, values in enums:
        variants, constants, current, seen = [], [], -1, {}
        for value in values:
            vm = re.match(r"(\w+)\s*(?:=\s*(.+))?$", " ".join(value.split()))
            if vm[2]:
                expr = vm[2].strip()
                current = seen[expr] if expr in seen else eval(expr.replace("'", '"') if "'" not in expr else str(ord(expr[1])), {}, {**macros, **seen})
            else:
                current += 1
            (constants if current in seen.values() else variants).append((vm[1], current))
            seen[vm[1]] = current
        enum_lines += ["#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]", "#[repr(i32)]", f"pub enum {name} {{"]
        for i, (v, n) in enumerate(variants):
            enum_lines += (["    #[default]"] if i == 0 else []) + [f"    {camel(v)} = {n},"]
        enum_lines += ["}", ""]
        if constants:
            enum_lines += [f"impl {name} {{"]
            for v, n in constants:
                target = next(camel(o) for o, k in variants if k == n)
                enum_lines += [f"    pub const {v.upper()}: {name} = {name}::{target};"]
            enum_lines += ["}", ""]
        enum_lines += [f"impl TextEnum for {name} {{", "    fn number(self) -> i32 {", "        self as i32", "    }",
                       "    fn from_number(n: i32) -> Option<Self> {", "        Some(match n {"]
        enum_lines += [f"            {n} => {name}::{camel(v)}," for v, n in variants]
        enum_lines += ["            _ => return None,", "        })", "    }", "}", "",
                       f"impl Text for {name} {{", "    fn write(&self, out: &mut Writer) {", "        self.number().write(out);", "    }",
                       "    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {", "        let n = i32::read(input)?;",
                       "        Self::from_number(n).ok_or_else(|| ReadError::new(format!(\"{n} is not a value of its enumeration\")))", "    }", "}", ""]
    known = {}
    for name, value in defines:
        value = re.sub(r"/\*.*", "", value).strip()
        if re.fullmatch(r"\(?\s*(-?\d+|0x[0-9A-Fa-f]+|\d+\s*<<\s*\d+)\s*\)?", value):
            known[name] = value.strip("() ")
        elif re.fullmatch(r"'.'", value):
            known[name] = f"b{value}"
        elif re.fullmatch(r"\(?[A-Z_ |]+\)?", value) and all(p.strip() in known for p in value.strip("()").split("|")):
            known[name] = value.strip("() ")
    for name, value in known.items():
        kind = "u8" if value.startswith("b'") else "u64" if name.startswith(("ACL_",)) else "i32"
        enum_lines += [f"pub const {name}: {kind} = {' '.join(value.split())};"]
    (OUT / "enums.rs").write_text("\n".join(enum_lines) + "\n")

    body = lines + ["use teseladb_rel_core::Oid;", "", "use super::enums::*;", "use crate::bitmapset::Bitmapset;", "use crate::value::{A_Const, Const};", "", "#[derive(Clone, Debug, Default, PartialEq)]",
                    "pub enum Node {", "    /// A null pointer inside a list.", "    #[default]", "    Null,", "    IntItem(i32),", "    OidItem(Oid),", "    XidItem(u32),",
                    "    Integer(i32),", "    Float(String),", "    Boolean(bool),", "    String(String),", "    BitString(String),",
                    "    List(Vec<Node>),", "    A_Const(Box<A_Const>),", "    Const(Box<Const>),"]
    body += [f"    {n}(Box<{n}>)," for n in nodes] + ["}", ""]
    all_nodes = ["A_Const", "Const", *nodes]
    support = []
    for name, node_attrs, fields in structs:
        if name == "Expr":
            continue
        decl, eq, visit, visit_mut, write, read = [], [], [], [], [], []
        for f in fields:
            if f.ctype == "NodeTag" or (f.ctype == "Expr" and not f.pointer):
                continue
            array = f.array or any(a.startswith("array_size") for a in f.attrs)
            depth = f.pointer - (1 if array and not f.array else 0)
            optional_query = False
            if f.ctype == "void" or f.ctype.endswith("Methods") or f.ctype in {"ExtensibleNodeMethods", "HTAB"}:
                continue
            if f.ctype == "char" and f.pointer:
                rust = "Option<String>"
            elif f.ctype == "Datum":
                rust = "Option<Datum>"
            elif f.ctype == "List":
                rust = "Vec<Node>"
            elif f.ctype in NODE_POINTERS and depth:
                rust = "Option<Node>"
            elif f.ctype == "Bitmapset" or f.ctype == "Relids":
                rust = "Bitmapset"
            elif f.ctype in SCALARS:
                rust = SCALARS[f.ctype]
            elif f.ctype in enum_names:
                rust = f.ctype
            elif f.ctype in names:
                rust = f"Option<Box<{f.ctype}>>" if depth else f.ctype
                optional_query = f.ctype == "Query"
            elif f.ctype in {"String", "Integer", "Float", "Boolean", "BitString"}:
                rust = "Option<Node>"
            elif f.ctype == "ValUnion":
                rust = "Node"
            else:
                print(f"{name}.{f.name}: {f.ctype} left out", file=sys.stderr)
                continue
            if array and not (f.ctype == "char" and f.pointer == 1):
                rust = f"Vec<{rust}>"
            decl.append(f"    pub {f.rust}: {rust},")
            ignore = "equal_ignore" in f.attrs or f.ctype in IGNORE_EQ or (f.ctype == "CoercionForm")
            if "equal_ignore_if_zero" in f.attrs:
                eq.append(f"(self.{f.rust} == other.{f.rust} || !self.{f.rust}.is_valid() || !other.{f.rust}.is_valid())")
            elif not ignore:
                eq.append(f"self.{f.rust} == other.{f.rust}")
            walks = ("Node" in rust or f.ctype in names) and (name, f.rust) not in NOT_WALKED
            if walks:
                visit.append(f"        self.{f.rust}.visit(v)?;")
                visit_mut.append(f"        self.{f.rust}.visit_mut(v)?;")
            if not any(a.startswith("read_write_ignore") for a in f.attrs):
                write.append(f"        out.location(\"{f.name}\", self.{f.rust});" if f.ctype == "ParseLoc" and not array else f"        out.field(\"{f.name}\", &self.{f.rust});")
                read.append(f"            {f.rust}: input.field(\"{f.name}\")?,")
            else:
                read.append(f"            {f.rust}: Default::default(),")
        body += ["#[derive(Clone, Debug, Default)]", f"pub struct {name} {{", *decl, "}", "",
                 f"impl PartialEq for {name} {{", f"    fn eq(&self, {'other' if eq else '_other'}: &Self) -> bool {{",
                 "        " + ("\n            && ".join(eq) if eq else "true"), "    }", "}", ""]
        inner = name == "Query"
        support += [f"impl Visit for {name} {{", f"    fn visit(&self, {'v' if visit else '_v'}: &mut dyn Visitor) -> Flow {{"]
        support += ["        if !v.enter_query(self)? {", "            return Flow::Continue(());", "        }"] if inner else []
        support += [*visit, "        Flow::Continue(())", "    }",
                    f"    fn visit_mut(&mut self, {'v' if visit_mut else '_v'}: &mut dyn VisitorMut) -> Flow {{"]
        support += ["        if !v.enter_query(self)? {", "            return Flow::Continue(());", "        }"] if inner else []
        support += [*visit_mut, "        Flow::Continue(())", "    }", "}", "",
                    f"impl Text for {name} {{", "    fn write(&self, out: &mut Writer) {",
                    f"        out.open(\"{name.upper()}\");", *write, "        out.close();", "    }",
                    "    fn read(input: &mut Reader<'_>) -> Result<Self, ReadError> {", f"        input.open(\"{name.upper()}\")?;",
                    f"        let node = {name} {{", *read, "        };", "        input.close()?;", "        Ok(node)", "    }", "}", ""]
    for n in all_nodes:
        body += [f"impl From<{n}> for Node {{", f"    fn from(n: {n}) -> Node {{", f"        Node::{n}(Box::new(n))", "    }", "}", ""]
        body += [f"impl TryFrom<Node> for {n} {{", "    type Error = Node;", "", f"    fn try_from(n: Node) -> Result<{n}, Node> {{",
                 "        match n {", f"            Node::{n}(n) => Ok(*n),", "            n => Err(n),", "        }", "    }", "}", ""]
    support += ["impl Node {", "    /// Visits what this node holds, without the node itself.", "    pub fn visit_children(&self, v: &mut dyn Visitor) -> Flow {",
                "        match self {", "            Node::List(n) => n.visit(v),"]
    support += [f"            Node::{n}(n) => n.visit(v)," for n in all_nodes] + ["            _ => Flow::Continue(()),", "        }", "    }",
                "    /// Visits what this node holds and lets the visitor change it.", "    pub fn visit_children_mut(&mut self, v: &mut dyn VisitorMut) -> Flow {",
                "        match self {", "            Node::List(n) => n.visit_mut(v),"]
    support += [f"            Node::{n}(n) => n.visit_mut(v)," for n in all_nodes] + ["            _ => Flow::Continue(()),", "        }", "    }",
                "    /// The name of the node's kind in its text form.", "    pub fn tag(&self) -> &'static str {", "        match self {",
                '            Node::Null => "<>",', '            Node::IntItem(_) => "IntList",', '            Node::OidItem(_) => "OidList",',
                '            Node::XidItem(_) => "XidList",', '            Node::Integer(_) => "Integer",', '            Node::Float(_) => "Float",',
                '            Node::Boolean(_) => "Boolean",', '            Node::String(_) => "String",', '            Node::BitString(_) => "BitString",',
                '            Node::List(_) => "List",']
    support += [f'            Node::{n}(_) => "{n}",' for n in all_nodes] + ["        }", "    }",
                "    pub(crate) fn write_struct(&self, out: &mut Writer) {", "        match self {"]
    support += [f"            Node::{n}(n) => n.write(out)," for n in all_nodes] + ["            _ => {}", "        }", "    }",
                "    pub(crate) fn read_struct(input: &mut Reader<'_>, tag: &str) -> Result<Node, ReadError> {", "        Ok(match tag {"]
    support += [f'            "{n.upper()}" => Node::{n}(super::support::read_boxed(input)?),' for n in all_nodes]
    support += ["            _ => return Err(ReadError::new(format!(\"unrecognized node type: {tag}\"))),", "        })", "    }"]
    first = {s[0]: s[2][0] for s in structs if s[2]}

    def base_of(name: str) -> str | None:
        """The path of the `Plan` a node of the plan starts with."""
        path = []
        while name != "Plan":
            field = first.get(name)
            if field is None or field.pointer or field.ctype not in names:
                return None
            path.append(field.rust)
            name = field.ctype
        return ".".join(path)

    plans = [(n, path) for n in nodes if (path := base_of(n)) is not None]
    for name, mark in (("plan", ""), ("plan_mut", "mut ")):
        support += ["    /// What every node of a plan starts with; `None` for a node of another kind.",
                    f"    pub fn {name}(&{mark}self) -> Option<&{mark}Plan> {{", "        Some(match self {"]
        support += [f"            Node::{n}(n) => {f'&{mark}n.{path}' if path else 'n'}," for n, path in plans]
        support += ["            _ => return None,", "        })", "    }"]
    support += ["}"]
    (OUT / "structs.rs").write_text("\n".join(body) + "\n")
    (OUT / "support.rs").write_text("\n".join([*lines, "use super::structs::*;", "use crate::support::*;", "", *support]) + "\n")
    (OUT / "mod.rs").write_text("//! Generated by scripts/gen-rel-nodes.py. Do not edit.\n\npub mod enums;\npub mod structs;\nmod support;\n")
    subprocess.run(["rustfmt", "--edition", "2024", "--config-path", str(OUT.parents[3]), *(str(OUT / f) for f in ("enums.rs", "structs.rs", "support.rs"))], check=True)
    print(f"{len(enums)} enumerations, {len(structs)} structs, {len(all_nodes)} nodes, {len(known)} constants")


main()

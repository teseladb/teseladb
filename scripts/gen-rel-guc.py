#!/usr/bin/env python3
"""Generates the table of configuration variables of teseladb-rel-session from the reference (036 FR-003).

  python3 scripts/gen-rel-guc.py <checkout of the reference> <settings.json>

The second file has the values the reference works out when it is built (`boot_val`, `min_val`, `max_val`), as a server of
it gives them:

  select json_agg(row_to_json(s) order by s.name) from
    (select name, min_val, max_val, enumvals, boot_val from pg_settings) s

A variable that view does not show takes its values from the text of the table. The names of the product in a text are
left as marks, which `guc::text` fills in from teseladb-names.
"""

import json
import pathlib
import re
import subprocess
import sys

OUT = pathlib.Path(__file__).resolve().parent.parent / "crates/teseladb-rel-session/src/guc/generated.rs"
TABLE = "src/backend/utils/misc/guc_parameters.dat"
OPTIONS = ["src/backend/utils/misc/guc_tables.c", "src/backend/access/transam/xlogrecovery.c",
           "src/backend/access/transam/xlog.c", "src/backend/access/rmgrdesc/xlogdesc.c",
           "src/backend/storage/aio/aio.c", "src/backend/storage/ipc/dsm_impl.c"]
GROUPS = "src/backend/utils/misc/guc_tables.c"
CONTEXTS = {"PGC_INTERNAL": "Internal", "PGC_POSTMASTER": "Postmaster", "PGC_SIGHUP": "Sighup",
            "PGC_SU_BACKEND": "SuBackend", "PGC_BACKEND": "Backend", "PGC_SUSET": "Suset", "PGC_USERSET": "Userset"}
UNITS = {"GUC_UNIT_KB": "Kb", "GUC_UNIT_BLOCKS": "Blocks", "GUC_UNIT_XBLOCKS": "XBlocks", "GUC_UNIT_MB": "Mb",
         "GUC_UNIT_BYTE": "Byte", "GUC_UNIT_MS": "Ms", "GUC_UNIT_S": "S", "GUC_UNIT_MIN": "Min"}
# What the build of a Linux server defines, for the options that depend on it.
DEFINED = {"HAVE_SYSLOG", "HAVE_SYNCFS", "USE_LZ4", "USE_ZSTD", "HAVE_POSIX_FALLOCATE", "O_SYNC", "O_DSYNC",
           "USE_DSM_POSIX", "USE_DSM_SYSV", "USE_DSM_MMAP", "IOMETHOD_IO_URING_ENABLED"}
SYMBOLS = {"INT_MAX": 2147483647, "INT_MIN": -2147483648, "MAX_KILOBYTES": 2147483647}


def product(text: str) -> str:
    """Leaves a mark where a text names the product."""
    upper, lower = "Postgre" + "SQL", "post" + "gres"
    return text.replace(upper, "\x01").replace(lower, "\x02")


def quoted(text: str) -> str:
    text = product(text).replace("\\", "\\\\").replace('"', '\\"')
    return '"' + text.replace("\x01", "\\u{1}").replace("\x02", "\\u{2}").replace("\n", "\\n") + '"'


def unquoted(text: str) -> str:
    """The text of a string of the table, where a quote has its escape."""
    return text.replace("\\'", "'").replace('\\"', '"').replace("\\\\", "\\")


def rows_of(text: str) -> list[dict[str, str]]:
    text = "\n".join(line for line in text.split("\n") if not line.lstrip().startswith("#"))
    pair = re.compile(r"(\w+)\s*=>\s*'((?:[^'\\]|\\.)*)'", flags=re.S)
    return [dict(pair.findall(entry)) for entry in re.findall(r"^\{(.*?)^\},", text, flags=re.S | re.M)]


def preprocessed(text: str) -> str:
    """Keeps the branches of the conditions a Linux build takes."""
    out, stack = [], []
    for line in text.split("\n"):
        word = re.match(r"\s*#\s*(ifdef|ifndef|if|else|endif)\b\s*(.*)", line)
        if not word:
            if all(stack):
                out.append(line)
            continue
        kind, rest = word.groups()
        if kind == "ifdef":
            stack.append(rest.split()[0] in DEFINED)
        elif kind == "ifndef":
            stack.append(rest.split()[0] not in DEFINED)
        elif kind == "if":
            stack.append("PG_INSTR_TSC_CLOCK" in rest or "HAVE_COPY_FILE_RANGE" in rest)
        elif kind == "else":
            stack[-1] = not stack[-1]
        else:
            stack.pop()
    return "\n".join(out)


def options_of(root: pathlib.Path) -> dict[str, list[tuple[str, str, bool]]]:
    found: dict[str, list[tuple[str, str, bool]]] = {}
    for name in OPTIONS:
        text = (root / name).read_text()
        for array, body in re.findall(r"config_enum_entry (\w+)\[\] = \{(.*?)^\};", text, flags=re.S | re.M):
            entries = re.findall(r'\{"([^"]*)",\s*([^,}]+?)\s*,\s*(true|false)\}', preprocessed(body))
            found[array] = [(label, value, hidden == "true") for label, value, hidden in entries]
    return found


def groups_of(root: pathlib.Path) -> dict[str, str]:
    text = (root / GROUPS).read_text()
    body = text[text.index("config_group_names[]"):]
    return dict(re.findall(r'\[(\w+)\] = gettext_noop\("([^"]*)"\)', body[:body.index("};")]))


def number(text: str) -> str:
    text = re.sub(r"/\*.*?\*/", "", text).strip()
    if re.fullmatch(r"-?[0-9.]+", text):
        return text
    if text in SYMBOLS:
        return str(SYMBOLS[text])
    raise SystemExit(f"cannot work out {text!r}")


def string_boot(row: dict[str, str], known: dict | None) -> str:
    boot = row["boot_val"]
    if boot.startswith('"'):
        return f"Some({quoted(unquoted(boot[1:-1]))})"
    if boot == "NULL" or known is None or known["boot_val"] is None:
        return "None"
    if boot in ("PG_VERSION", "DEFAULT_PGSOCKET_DIR", "SSL_LIBRARY", "PG_KRB_SRVTAB"):
        return "None"
    return f"Some({quoted(known['boot_val'])})"


def kind_of(row: dict[str, str], known: dict | None, options: dict) -> str:
    kind = row["type"]
    if kind == "bool":
        boot = known["boot_val"] == "on" if known else row["boot_val"] == "true"
        return f"Kind::Bool({str(boot).lower()})"
    if kind == "string":
        return f"Kind::Text({string_boot(row, known)})"
    if kind == "enum":
        name = row["options"].split()[0]
        skip = 1 if "+ 1" in row["options"] else 0
        entries = options[name][skip:]
        boot = known["boot_val"] if known else next(l for l, v, _ in options[name] if v == row["boot_val"])
        at = next(i for i, (label, _, _) in enumerate(entries) if label == boot)
        return f"Kind::Enum({at}, &{name.upper()}{'_BUT_FIRST' if skip else ''})"
    pick = [known[k] if known else number(row[v]) for k, v in
            (("boot_val", "boot_val"), ("min_val", "min"), ("max_val", "max"))]
    if kind == "real":
        return "Kind::Real(" + ", ".join(repr(float(v)) for v in pick) + ")"
    return "Kind::Int(" + ", ".join(pick) + ")"


def main() -> None:
    root = pathlib.Path(sys.argv[1])
    known = {row["name"]: row for row in json.loads(pathlib.Path(sys.argv[2]).read_text())}
    options, groups = options_of(root), groups_of(root)
    rows = [row for row in rows_of((root / TABLE).read_text()) if "ifdef" not in row]
    rows.sort(key=lambda row: row["name"].lower())
    out = ["// Generated by scripts/gen-rel-guc.py from the reference (see NOTICE). Do not edit.", "",
           "use std::borrow::Cow;", "", "use super::table::{Choice, Context, Kind, Unit, Variable, flag};", ""]
    for expression in sorted({row["options"] for row in rows if "options" in row}):
        # `options + 1` leaves the first one out.
        name, skips = expression.split()[0], "+ 1" in expression
        entries = options[name][skips:]
        name += "_but_first" if skips else ""
        first = [next(i for i, (_, other, _) in enumerate(entries) if other == value) for _, value, _ in entries]
        out.append(f"static {name.upper()}: [Choice; {len(entries)}] = [")
        for (label, _, hidden), same in zip(entries, first):
            out.append(f"    Choice {{ name: {quoted(label)}, value: {same}, hidden: {str(hidden).lower()} }},")
        out.append("];")
    out += ["", "/// The variables, by name in lower case.", f"pub static VARIABLES: [Variable; {len(rows)}] = ["]
    for row in rows:
        flags = [f.strip() for f in row.get("flags", "").split("|") if f.strip()]
        unit = next((UNITS[f] for f in flags if f in UNITS), None)
        rest = [f"flag::{f.removeprefix('GUC_')}" for f in flags if f not in UNITS]
        long_desc = f"Some({quoted(unquoted(row['long_desc']))})" if "long_desc" in row else "None"
        out += ["    Variable {", f"        name: Cow::Borrowed({quoted(row['name'])}),",
                f"        context: Context::{CONTEXTS[row['context']]},", f"        group: {quoted(groups[row['group']])},",
                f"        short: {quoted(unquoted(row['short_desc']))},", f"        long: {long_desc},",
                f"        flags: {' | '.join(rest) or '0'},",
                f"        unit: {f'Some(Unit::{unit})' if unit else 'None'},",
                f"        kind: {kind_of(row, known.get(row['name']), options)},", "    },"]
    out.append("];")
    OUT.write_text("\n".join(out) + "\n")
    subprocess.run(["rustfmt", "--edition", "2024", str(OUT)], check=True)
    print(f"{len(rows)} variables")


if __name__ == "__main__":
    main()

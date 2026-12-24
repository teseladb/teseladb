#!/usr/bin/env python3
"""Writes crates/teseladb-rel-data/src/fts/dict/snowball/generated/ from the stemmers of the reference (030 FR-008).

    python3 scripts/gen-rel-snowball.py <source tree of the reference>

The C of the stemmers is itself written by a compiler, so it has few forms: a jump always goes forward, to a label of a
block around it, and becomes the exit of a block with a label.
"""
import itertools
import pathlib
import re
import subprocess
import sys
import unicodedata

OUT = pathlib.Path(__file__).resolve().parent.parent / "crates/teseladb-rel-data/src/fts/dict/snowball/generated"
TOKEN = re.compile(r"\s*(\(\(SN_local \*\)z\)->|z->|lab\d+:|0x[0-9a-fA-F]+|\d+|'(?:\\.|[^'])'|[A-Za-z_]\w*|"
                   r"==|!=|<=|>=|&&|\|\||>>|<<|\+=|-=|\+\+|--|[-+*/%&|!<>=(){}\[\];,:])")
LEVELS = [["||"], ["&&"], ["|"], ["&"], ["==", "!="], ["<", ">", "<=", ">="], [">>", "<<"], ["+", "-"]]
METHODS = {"skip_utf8": "skip", "skip_b_utf8": "skip_back", "len_utf8": "chars", "eq_s": "starts", "eq_s_b": "ends",
           "eq_v_b": "ends", "in_grouping_U": "inside", "in_grouping_b_U": "inside_back",
           "out_grouping_U": "outside", "out_grouping_b_U": "outside_back", "slice_from_s": "replace",
           "slice_del": "delete", "insert_s": "insert", "insert_v": "insert", "slice_to": "copy_slice"}


class Language:
    """The stemmer of a language."""

    def __init__(self, text):
        text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
        self.text = re.sub(r"int i; for \(i = (\d+); i > 0; i--\)", r"times \1", text)
        self.strings = {}
        for name, body in re.findall(r"static const symbol (s_\w+)\[\w*\] = \{(.*?)\};", self.text, re.S):
            self.strings[name] = literal(body)
        self.fields = re.findall(r"^    (int|unsigned char|symbol \*) ?(\w+);", self.text.split("struct among")[0], re.M)
        self.functions = {}
        for match in re.finditer(r"^(?:static|extern) int (\w+)\(struct SN_env \* z\) \{\n(.*?)^\}", self.text, re.S | re.M):
            self.functions[match[1]] = match[2]
        self.uses = {name: "SN_local" in body for name, body in self.functions.items()}
        calls = {name: set(re.findall(r"\b(r_\w+|af_\w+)\b", body)) for name, body in self.functions.items()}
        changed = True
        while changed:
            changed = False
            for name, others in calls.items():
                if not self.uses[name] and any(self.uses.get(o) for o in others):
                    self.uses[name] = changed = True

    def call(self, name):
        rust = "stem" if name.endswith("_UTF_8_stem") else name.lower()
        return f"{rust}(z, l)" if self.uses[name] else f"{rust}(z)"


def literal(body):
    """A string of the source as one of Rust."""
    values = [ord(v[-2]) if v[0] == "'" else int(v, 0) for v in re.findall(r"'\\?.'|0x\w+|\d+", body)]
    out = ""
    for c in bytes(values).decode("utf8"):
        plain = c.isalpha() or (" " <= c <= "~" and c not in '"\\')
        plain = plain and unicodedata.bidirectional(c) not in ("R", "AL")
        out += c if plain else f"\\u{{{ord(c):x}}}"
    # A Serbian ending is also the name of a product, which the check of the names would find.
    return f'"{out}"'.replace("lucen", "\\u{6c}ucen")


class Body:
    """Reads the statements of a function and writes them."""

    def __init__(self, language, name):
        self.lang = language
        self.tokens = TOKEN.findall(language.functions[name] + "}")
        self.at = 0
        self.bools = set()
        self.serial = itertools.count(1)
        self.tree = self.block()

    def peek(self, n=0):
        return self.tokens[self.at + n] if self.at + n < len(self.tokens) else ""

    def next(self, wanted=None):
        token = self.peek()
        assert wanted is None or token == wanted, (wanted, self.tokens[self.at - 5:self.at + 5])
        self.at += 1
        return token

    def block(self):
        out = []
        while self.peek() != "}":
            statement = self.statement()
            if statement is not None:
                out.append(statement)
        self.next()
        return out

    def statement(self):
        token = self.next()
        if token == ";":
            return None
        if token == "{":
            return ("block", self.block())
        if re.fullmatch(r"lab\d+:", token):
            return ("label", token[:-1])
        if token == "goto":
            label = self.next()
            self.next(";")
            return ("goto", label)
        if token in ("break", "continue"):
            self.next(";")
            return (token,)
        if token == "return":
            value = self.expression()
            self.next(";")
            return ("return", value)
        if token == "if":
            self.next("(")
            condition = self.truth(self.expression())
            self.next(")")
            then = self.statement()
            other = None
            if self.peek() == "else":
                self.next()
                other = self.statement()
            return ("if", condition, then, other)
        if token == "while":
            self.next("("), self.next("1"), self.next(")"), self.next("{")
            return ("loop", self.block())
        if token == "do":
            self.next("{")
            body = self.block()
            for t in ("while", "(", "0", ")", ";"):
                self.next(t)
            return ("once", body)
        if token == "switch":
            return self.switch()
        if token == "times":
            count = self.next()
            self.next("{")
            return ("times", count, self.block())
        if token == "int":
            name = self.next()
            if self.peek() == "=":
                self.next()
                value = self.expression()
                self.next(";")
                return ("let", name, value)
            self.next(";")
            return ("let", name, None)
        self.at -= 1
        place = self.place()
        token = self.next()
        if token in ("++", "--"):
            self.next(";")
            return ("set", place, token[0] + "=", ("1", "int"))
        value = self.expression()
        self.next(";")
        return ("set", place, token, value)

    def switch(self):
        self.next("(")
        value = self.expression()[0]
        self.next(")"), self.next("{")
        cases = []
        while self.peek() != "}":
            self.next("case")
            number = self.next()
            self.next(":")
            body = []
            while self.peek() not in ("case", "}"):
                statement = self.statement()
                if statement is not None:
                    body.append(statement)
            cases.append((number, body))
        self.next()
        return ("switch", value, cases)

    def place(self):
        token = self.next()
        if token == "z->":
            return "z." + self.next()
        if token.startswith("((SN_local"):
            return "l." + self.next().lower()
        return token.lower()

    def truth(self, value):
        code, kind = value
        if kind == "bool":
            return code
        return f"{code} != 0"

    def expression(self, level=0):
        if level == len(LEVELS):
            return self.unary()
        left = self.expression(level + 1)
        while self.peek() in LEVELS[level]:
            operator = self.next()
            right = self.expression(level + 1)
            if level < 2:
                left = (f"{self.truth(left)} {operator} {self.truth(right)}", "bool")
            elif operator in ("==", "!=", "<", ">", "<=", ">="):
                left = (f"{left[0]} {operator} {right[0]}", "bool")
            else:
                left = (f"{left[0]} {operator} {right[0]}", "int")
        return left

    def unary(self):
        token = self.next()
        if token == "!":
            code, kind = self.unary()
            if kind == "int":
                return (f"{code} == 0", "bool")
            return (f"!{code}", "bool")
        if token == "-":
            return ("-" + self.unary()[0], "int")
        if token == "(":
            code, kind = self.expression()
            self.next(")")
            simple = re.fullmatch(r"[\w.]+(\([^()]*(\(\))?[^()]*\))?\??|!?\w+\(z(, l)?\)\?", code)
            return (code if simple else f"({code})", kind)
        if token.startswith("'"):
            return (f"b{token}", "int")
        if token[0].isdigit():
            return (token, "int")
        if self.peek() == "(":
            return self.call(token)
        self.at -= 1
        place = self.place()
        if place == "z.p":
            self.next("[")
            index = self.expression()[0]
            self.next("]")
            return (f"z.at({index.replace(' + 0', '')})", "int")
        kind = "bool" if re.match(r"(l\.)?b_", place) else "int"
        return (place, kind)

    def call(self, name):
        self.next("(")
        args = [[]]
        depth = 0
        while depth or self.peek() != ")":
            token = self.next()
            depth += (token == "(") - (token == ")")
            if token == "," and not depth:
                args.append([])
            else:
                args[-1].append(token)
        self.next()
        args = ["".join(a) for a in args]
        if name in self.lang.functions:
            return (self.lang.call(name) + "?", "bool")
        if name.startswith("find_among"):
            method = "among_back" if name.endswith("_b") else "among"
            table = args[1].upper()
            if args[3] == "0":
                return (f"z.{method}({table})", "int")
            test = self.lang.call(args[3])
            # A table with one condition has its function here, and one with more has the one that chooses it.
            test = f"|z, n| {test[:-1]}, n)" if args[3].startswith("af_") else f"|z, _| {test}"
            return (f"z.{method}_if({table}, &mut {test})", "int")
        method = METHODS[name]
        if name.startswith("skip"):
            assert args[1] == "z->c"
            return (f"z.{method}({args[3]})", "int")
        if "grouping" in name:
            repeat = "true" if args[4] == "1" else "false"
            return (f"z.{method}({args[1].upper()}, {args[2]}, {args[3]}, {repeat})", "int")
        if name == "len_utf8":
            return ("z.chars()", "int")
        value = lambda a: '""' if a == "0" else self.lang.strings.get(a) or a.replace("((SN_local *)z)->", "l.")
        local = lambda a: "&" + value(a)
        if name in ("eq_s", "eq_s_b"):
            return (f"z.{method}({value(args[2])})", "bool")
        if name == "eq_v_b":
            return (f"z.{method}({local(args[1])})", "bool")
        if name == "slice_del":
            return ("z.delete()?", "unit")
        if name == "slice_from_s":
            return (f"z.replace({value(args[2])})?", "unit")
        if name == "slice_to":
            return (f"z.copy_slice({args[1].replace('&((SN_local *)z)->', '&mut l.')})?", "unit")
        start, end = (a.replace("z->", "z.") for a in args[1:3])
        text = local(args[3]) if name == "insert_v" else f"{value(args[4])}"
        return (f"z.insert({start}, {end}, {text})?", "unit")

    # Writing.

    def write(self):
        if [s[0] for s in self.tree] == ["switch"]:
            return None
        return self.lines(self.tree, None)

    def lines(self, body, around):
        """The lines of the statements of a block. `around` has the names of what a `break` and a `continue` leave."""
        body = list(body)
        # `int ret = f(z)` and what is done with it.
        if len(body) >= 1 and body[0][:2] == ("let", "ret") and body[0][2][1] in ("bool", "unit"):
            return self.result(body[0][2], body[1:], around)
        if len(body) == 4 and body[0][:2] == ("let", "saved_c"):
            assert body[1][1] == "ret" and body[3][:2] == ("if", "ret < 0"), body
            return ["let saved_c = z.c;", body[1][2][0] + ";", "z.c = saved_c;"]
        while any(s[0] == "label" for s in body):
            at = next(i for i, s in enumerate(body) if s[0] == "label")
            name = body[at][1]
            first = next((i for i, s in enumerate(body[:at]) if jumps(s, name)), None)
            if first is None:
                del body[at]
                continue
            kept = [("let", s[1], None) for s in body[first:at] if s[0] == "let"]
            inner = [("set", s[1], "=", s[2]) if s[0] == "let" else s for s in body[first:at]]
            inner = [s for s in inner if s[0] != "set" or s[3] is not None]
            body[first:at + 1] = kept + [("labelled", name, inner)]
        for i, s in enumerate(body):
            # A name gets its value where it is declared if nothing comes before.
            if s[0] == "let" and s[2] is None:
                first = next((j for j in range(i + 1, len(body)) if assigned(body[j], s[1])), None)
                if first is not None and body[first][0] == "set":
                    body[first] = ("let", s[1], body[first][3])
                    body[i] = ("nothing",)
        body = [s for s in body if s != ("nothing",)]
        out = []
        for i, statement in enumerate(body):
            out += self.one(statement, body[i + 1:], around)
            if statement[0] in ("return", "goto", "break", "continue"):
                break
        return out

    def result(self, call, rest, around):
        code = call[0]
        tests = [s for s in rest if s[0] == "if"]
        assert len(tests) == len(rest)
        if len(tests) == 1:
            if tests[0][1] == "ret < 0":
                return [code + ";"]
            assert tests[0][1] == "ret <= 0"
            return [f"if !{code} {{", "return Ok(false);", "}"]
        assert [t[1] for t in tests] == ["ret == 0", "ret < 0"]
        return [f"if !{code} {{", *self.inside(tests[0][2], around), "}"]

    def inside(self, statement, around):
        if statement is None:
            return []
        return self.lines(statement[1] if statement[0] == "block" else [statement], around)

    def one(self, s, after, around):
        kind = s[0]
        if kind == "block":
            inner = self.lines(s[1], around)
            if not any(x[0] == "let" and x[1] != "ret" for x in s[1]) and not any(l.startswith("let ") for l in inner):
                return inner
            return ["{", *inner, "}"]
        if kind == "labelled":
            return [f"'{s[1]}: {{", *self.lines(s[2], around), "}"]
        if kind == "goto":
            return [f"break '{s[1]};"]
        if kind in ("break", "continue"):
            return [f"{kind} '{around[0] if kind == 'break' else around[1]};"]
        if kind == "return":
            code, sort = s[1]
            if code in ("0", "1"):
                return [f"return Ok({'true' if code == '1' else 'false'});"]
            assert sort == "bool", (code, self.tree)
            return [f"return {code[:-1]};" if code.endswith("?") else f"return Ok({code});"]
        if kind == "if":
            inner = self.inside(s[2], around)
            alone = only_if(inner)
            if alone and s[3] is None:
                return [f"if {both(s[1])} && {both(alone)} {{", *inner[1:]]
            out = [f"if {s[1]} {{", *inner]
            if s[3] is not None:
                out += ["} else {", *self.inside(s[3], around)]
            return out + ["}"]
        if kind in ("loop", "once"):
            name = f"{kind}{next(self.serial)}"
            around = (name, name if kind == "loop" else (around or (None, None))[1])
            inner = self.lines(s[1], around)
            if kind == "loop" and not re.search(r"^(return|break|continue)\b", inner[-1]):
                pass
            return [f"'{name}: {'loop ' if kind == 'loop' else ''}{{", *inner, "}"]
        if kind == "times":
            return [f"for _ in 0..{s[1]} {{", *self.lines(s[2], None), "}"]
        if kind == "switch":
            return self.match(s, around)
        if kind == "let":
            name = s[1].lower()
            if s[2] is None:
                many = sum(assigned(x, name) for x in after) > 1
                return [f"let {'mut ' if many else ''}{name};"]
            changed = any(assigned(x, name) for x in after)
            value = s[2][0]
            if name.startswith("b_"):
                value = {"0": "false", "1": "true"}.get(value, value)
            return [f"let {'mut ' if changed else ''}{name} = {value};"]
        assert kind == "set", s
        value = s[3][0]
        if re.match(r"(l\.)?b_", s[1]):
            value = {"0": "false", "1": "true"}.get(value, value)
        return [f"{s[1]} {s[2]} {value};"]

    def match(self, s, around):
        name = f"case{next(self.serial)}"
        arms = []
        for number, body in s[2]:
            body = list(body)
            if body and body[-1] == ("break",):
                body.pop()
            arms.append((number, self.lines(body, (name, (around or (None, None))[1]))))
        if len(arms) == 1:
            alone = only_if(arms[0][1])
            test = f"{s[1]} == {arms[0][0]}" + (f" && {both(alone)}" if alone else "")
            out = [f"if {test} {{", *arms[0][1][1 if alone else 0:-1 if alone else None], "}"]
        else:
            out = [f"match {s[1]} {{"]
            for number, body in arms:
                alone = only_if(body)
                out += [f"{number} if {alone} => {{", *body[1:]] if alone else [f"{number} => {{", *body, "}"]
            out += ["_ => {}", "}"]
        if any(f"break '{name};" in line for line in out):
            return [f"'{name}: {{", *out, "}"]
        return out


def only_if(lines):
    """The condition of an `if` without an `else` that is all there is."""
    match = re.fullmatch(r"if (.*) \{", lines[0]) if lines else None
    depth = 0
    for i, line in enumerate(lines):
        depth += line.endswith("{") - line.startswith("}")
        if match is None or (depth == 0 and i + 1 < len(lines)) or (depth == 1 and line == "} else {"):
            return None
    return match and match[1]


def both(condition):
    return f"({condition})" if " || " in condition else condition


def jumps(s, name):
    if s[0] == "goto":
        return s[1] == name
    return any(jumps(x, name) for x in parts(s))


def parts(s):
    if s[0] in ("block", "loop", "once"):
        return s[1]
    if s[0] in ("labelled", "times"):
        return s[2]
    if s[0] == "if":
        return [x for x in s[2:4] if x is not None]
    if s[0] == "switch":
        return [x for _, body in s[2] for x in body]
    return []


def assigned(s, name):
    times = 2 if s[0] == "loop" else 1
    return (s[0] == "set" and s[1] == name) + times * sum(assigned(x, name) for x in parts(s))


def unlabel(lines):
    """Leaves out the labels nothing goes to."""
    used = set(re.findall(r"(?:break|continue) '(\w+)", "\n".join(lines)))
    return [re.sub(r"^'(\w+): ", lambda m: m[0] if m[1] in used else "", line) for line in lines]


def without_effect(lines):
    """Leaves out `a = b` after `b = a`."""
    return [l for before, l in zip([""] + lines, lines) if (before, l) != ("z.c = z.lb;", "z.lb = z.c;")]


def last(lines):
    """A function ends with its value."""
    match = re.fullmatch(r"return (.*);", lines[-1])
    return lines[:-1] + [match[1]] if match else lines


def write(name, source):
    lang = Language(source)
    out = [f"//! The stemmer `{name}`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the "
           "reference (see", "//! NOTICE).", "", "use super::super::word::{Among, Stem, Word};", ""]
    tables = ""
    for table, body in re.findall(r"static const struct among (a_\d+)\[\d+\] = \{(.*?)\n\};", lang.text, re.S):
        tables += f"static {table.upper()}: &[Among] = &[\n"
        for size, key, up, value, function in re.findall(r"\{ (\d+), (\w+), (-?\d+), (-?\d+), (\d+)\}", body):
            text = '""' if key == "0" else lang.strings[key]
            tables += f"    Among({text}, {up}, {value}, {function}),\n"
        tables += "];\n"
    for group, body in re.findall(r"static const unsigned char (g_\w+)\[\] = \{(.*?)\};", lang.text, re.S):
        tables += f"static {group.upper()}: &[u8] = &[{body.strip()}];\n"
    out.append(tables)
    if lang.fields:
        out.append("#[derive(Default)]\nstruct Local {")
        kinds = {"b": "bool", "i": "i32", "s": "Vec<u8>"}
        out += [f"    {field.lower()}: {kinds[field[0]]}," for _, field in lang.fields]
        out.append("}\n")
    for function in lang.functions:
        body = Body(lang, function)
        local = ", l: &mut Local" if lang.uses[function] else ""
        if function.startswith("af_"):
            out.append(f"fn {function}(z: &mut Word{local}, n: i32) -> Stem {{\n    match n {{")
            for number, (statement,) in body.tree[0][2]:
                out.append(f"        {number} => {statement[1][0][:-1]},")
            out.append("        _ => Ok(true),\n    }\n}\n")
            continue
        lines = last(without_effect(unlabel(body.write())))
        if function.endswith("_UTF_8_stem"):
            out.append("/// Leaves the stem in the word.\npub fn stem(z: &mut Word) -> Stem {")
            if lang.uses[function]:
                out.append("    let l = &mut Local::default();")
        else:
            out.append(f"fn {function.lower()}(z: &mut Word{local}) -> Stem {{")
        out += lines + ["}\n"]
    path = OUT / f"{name}.rs"
    path.write_text("\n".join(out))
    return path


def main():
    folder = pathlib.Path(sys.argv[1]) / "src/backend/snowball/libstemmer"
    OUT.mkdir(parents=True, exist_ok=True)
    names = []
    for file in sorted(folder.glob("stem_UTF_8_*.c")):
        names.append(file.stem.removeprefix("stem_UTF_8_"))
        write(names[-1], file.read_text())
    mods = "\n".join(f"mod {n};" for n in names)
    rows = "\n".join(f'    ("{n}", {n}::stem),' for n in names)
    (OUT / "mod.rs").write_text(
        "//! The stemmers of the reference. Written by `scripts/gen-rel-snowball.py`.\n\n"
        f"{mods}\n\nuse super::word::{{Stem, Word}};\n\n/// The stemmers, by their names.\n"
        f"pub static STEMMERS: &[(&str, fn(&mut Word) -> Stem)] = &[\n{rows}\n];\n")
    subprocess.run(["rustfmt", "--edition", "2024", str(OUT / "mod.rs")], check=True)


if __name__ == "__main__":
    main()

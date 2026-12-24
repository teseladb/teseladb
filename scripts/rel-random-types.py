#!/usr/bin/env python3
"""Compares the text of values at random of the scalar types with that of a server of the reference (029 SC-002).

    python3 scripts/rel-random-types.py <psql of the reference> <connection string> <folder> <values> [seed] [type]...

It draws so many texts of each type, half of them written as a value and half broken at random, and asks the reference what
it writes for each one, or its error. The answers go to <folder>/<type>.tsv, and the example `random_types` of
teseladb-rel-types answers to the same texts and shows the differences.
"""
import pathlib
import random
import re
import subprocess
import sys

R = random.Random()
# Texts that are read at once and that a server answers in one statement.
BATCH = 50_000
SETTINGS = "set timezone = 'America/New_York'; set datestyle = 'ISO, MDY'; set client_min_messages = error;"
PROBE = """create function pg_temp.probe(v text, t oid, modifier int) returns text language plpgsql as $$
declare result text; code text; reader text;
begin
  select format('select %s(%s($1::cstring%s))', o.oid::regproc, i.oid::regproc,
      case i.pronargs when 3 then format(', 0::oid, %s', modifier) else '' end) into strict reader
    from pg_type y join pg_proc i on i.oid = y.typinput join pg_proc o on o.oid = y.typoutput where y.oid = t;
  execute reader into result using v;
  return '=' || result;
exception when others then
  get stacked diagnostics code = returned_sqlstate, result = message_text;
  return '!' || code || ' ' || result;
end $$;
"""


def digits(most):
    return "".join(R.choice("0123456789") for _ in range(R.randint(1, most)))


def number(most=20):
    text = R.choice(["", "", "-", "+"]) + digits(most)
    kind = R.randrange(4)
    if kind > 1:
        text += "." + digits(most)
    if kind > 2:
        text += R.choice("eE") + R.choice(["", "-", "+"]) + digits(2)
    return text


def integer():
    around = [0, 2**7, 2**15, 2**16, 2**31, 2**32, 2**63, 2**64]
    value = R.choice([R.randint(-(2**64), 2**64), R.choice(around) + R.randint(-3, 3), R.randint(-999, 999)])
    value *= R.choice([1, -1])
    sign, size = ("-" if value < 0 else ""), abs(value)
    return R.choice([str(value), f"{sign}0x{size:x}", f"{sign}0o{size:o}", f"{sign}0b{size:b}", f"{value:_}", f" {value} "])


def real():
    shapes = [lambda: number(), lambda: repr(R.uniform(-1, 1) * 10 ** R.randint(-320, 308)),
              lambda: repr(R.random()), lambda: str(R.randint(-10**17, 10**17)), lambda: R.choice(["NaN", "inf", "-Infinity", "-0"])]
    return R.choice(shapes)()


def clock():
    text = f"{R.randint(0, 24):02}:{R.randint(0, 60):02}"
    if R.random() < 0.8:
        text += f":{R.randint(0, 60):02}"
        if R.random() < 0.5:
            text += "." + digits(7)
    text = R.choice([text, text, text.replace(":", ""), text + R.choice([" AM", " PM", "am", "pm"])])
    return text


ZONES = ["Z", "UTC", "+02", "-05:30", "+1530", "EST", "PDT", "MSK", "America/New_York", "Europe/Madrid", "Asia/Kolkata",
         "<+0330>-3:30", "EST5EDT", "-15:59:59", "+16", "zulu", "GMT", "CET", "BRST", "LMT"]
MONTHS = ["Jan", "February", "mar", "Apr", "May", "June", "Jul", "aug", "Sept", "Oct", "Nov", "December"]


def day():
    year = R.choice([R.randint(1, 9999), R.randint(1900, 2100), R.randint(0, 99), R.randint(9999, 5874899), R.randint(4700, 4716)])
    month, of_month = R.randint(1, 12), R.randint(1, 31)
    name = R.choice(MONTHS)
    text = R.choice([
        f"{year:04}-{month:02}-{of_month:02}", f"{month}/{of_month}/{year}", f"{year:04}{month:02}{of_month:02}",
        f"{name} {of_month}, {year}", f"{of_month} {name} {year}", f"{of_month}-{name}-{year}", f"{year}.{R.randint(1, 366):03}",
        f"J{R.randint(0, 2500000)}", f"{of_month}.{month}.{year}", f"{year}-{name}-{of_month}",
        R.choice(["today", "tomorrow", "epoch", "infinity", "-infinity", "yesterday", "now"]),
        f"{R.choice(['Mon', 'Sunday', 'thu'])} {name} {of_month} {clock()} {year}"])
    return text + R.choice(["", "", "", " BC", " AD"])


def instant():
    return day() + R.choice([" ", " ", "T", "  "]) + clock() + zone()


def zone():
    return R.choice(["", " "]) + R.choice(ZONES) if R.random() < 0.6 else ""


def interval():
    units = ["year", "years", "y", "mons", "month", "week", "days", "d", "hours", "h", "min", "m", "sec", "s", "ms", "us",
             "decade", "century", "millennium", "microseconds", "weeks", "quarter"]
    kind = R.randrange(4)
    if kind == 0:
        parts = "".join(f"{number(3)}{u}" for u in "YMWD" if R.random() < 0.6)
        times = "".join(f"{number(3)}{u}" for u in "HMS" if R.random() < 0.6)
        return f"P{parts}" + (f"T{times}" if times else "")
    if kind == 1:
        return f"{number(3)}-{digits(2)} {number(3)} {R.choice(['', '-', '+'])}{clock()}"
    text = " ".join(f"{number(4)} {R.choice(units)}" for _ in range(R.randint(1, 4)))
    return text + R.choice(["", "", " ago", " " + clock(), " infinity"])


def address():
    if R.random() < 0.5:
        text = ".".join(str(R.randint(0, 260 if R.random() < 0.1 else 255)) for _ in range(R.choice([4, 4, 4, 3, 2, 1])))
        return text + (f"/{R.randint(0, 33)}" if R.random() < 0.6 else "")
    parts = [f"{R.choice([0, 0, R.randrange(65536)]):x}" for _ in range(8)]
    text = ":".join(parts)
    if R.random() < 0.5:
        at, end = sorted(R.sample(range(9), 2))
        text = ":".join(parts[:at]) + "::" + ":".join(parts[end:])
    if R.random() < 0.2:
        text = text.rsplit(":", 1)[0] + f":{R.randrange(256)}.{R.randrange(256)}.{R.randrange(256)}.{R.randrange(256)}"
    return text + (f"/{R.randint(0, 129)}" if R.random() < 0.5 else "")


def card(size):
    raw = "".join(R.choice("0123456789abcdefABCDEF") for _ in range(2 * size))
    pairs = [raw[i:i + 2] for i in range(0, len(raw), 2)]
    half = size
    return R.choice([":".join(pairs), "-".join(pairs), raw, raw[:half] + R.choice(":-") + raw[half:],
                     ".".join(raw[i:i + 4] for i in range(0, len(raw), 4))])


def point():
    return R.choice(["({},{})", "{},{}", "( {} , {} )"]).format(real(), real())


def points(least, most):
    text = ",".join(point() for _ in range(R.randint(least, most)))
    return R.choice(["{}", "({})", "[{}]"]).format(text)


def chars(most):
    return "".join(R.choice("abcXYZ 019ñé日\\'\"%_,;") for _ in range(R.randint(0, most)))


def bits(most):
    return R.choice([lambda: "".join(R.choice("01") for _ in range(R.randint(0, most))),
                     lambda: "x" + "".join(R.choice("0123456789abcdefABCDEF") for _ in range(R.randint(0, most // 4)))])()


def identifier():
    raw = "".join(R.choice("0123456789abcdefABCDEF") for _ in range(32))
    plain = f"{raw[:8]}-{raw[8:12]}-{raw[12:16]}-{raw[16:20]}-{raw[20:]}"
    return R.choice([plain, raw, "{" + plain + "}", "-".join(raw[i:i + 4] for i in range(0, 32, 4))])


def raw_bytes():
    return R.choice([lambda: "\\x" + "".join(f"{R.randrange(256):02x}" for _ in range(R.randint(0, 12))),
                     lambda: "".join(R.choice(["a", "\\\\", f"\\{R.randrange(256):03o}", " "]) for _ in range(R.randint(0, 9)))])()


def money():
    return R.choice(["{}", "${}", "-${}", "({})", "$ {}"]).format(R.choice([number(17), f"{R.randint(0, 10**15):,}.{R.randint(0, 999)}"]))


# The number of the type, the modifier that its input function is given, and what draws a value.
TYPES = {
    "bool": (16, -1, lambda: R.choice(["true", "FALSE", "t", "f", "yes", "no", "on", "off", "1", "0", "tr", "o"])),
    "bytea": (17, -1, raw_bytes), "char": (18, -1, lambda: R.choice([chars(3), f"\\{R.randrange(512):03o}"])),
    "name": (19, -1, lambda: chars(80)), "int8": (20, -1, integer), "int2": (21, -1, integer), "int4": (23, -1, integer),
    "oid": (26, -1, integer), "tid": (27, -1, lambda: f"({abs(R.choice([0, 7, 2**32 - 1, 2**32]))},{R.randint(0, 65537)})"),
    "xid": (28, -1, integer), "cid": (29, -1, integer), "xid8": (5069, -1, integer), "oid8": (6437, -1, integer),
    "float4": (700, -1, real), "float8": (701, -1, real), "money": (790, -1, money),
    "point": (600, -1, point), "lseg": (601, -1, lambda: points(2, 2)), "path": (602, -1, lambda: points(1, 5)),
    "box": (603, -1, lambda: points(2, 2)), "polygon": (604, -1, lambda: points(1, 5)),
    "line": (628, -1, lambda: R.choice([points(2, 2), f"{{{real()},{real()},{real()}}}"])),
    "circle": (718, -1, lambda: R.choice([f"<{point()},{real()}>", f"({point()},{real()})", f"{point()},{real()}"])),
    "macaddr": (829, -1, lambda: card(6)), "macaddr8": (774, -1, lambda: card(R.choice([6, 8]))),
    "inet": (869, -1, address), "cidr": (650, -1, address),
    "bpchar(5)": (1042, 9, lambda: chars(8)), "varchar(5)": (1043, 9, lambda: chars(8)),
    "date": (1082, -1, day), "time": (1083, -1, lambda: clock() + zone()), "time(2)": (1083, 2, clock),
    "timestamp": (1114, -1, instant), "timestamp(3)": (1114, 3, instant),
    "timestamptz": (1184, -1, instant), "timestamptz(0)": (1184, 0, instant),
    "interval": (1186, -1, interval), "interval day to second(1)": (1186, (7176 << 16) + 1, interval),
    "timetz": (1266, -1, lambda: R.choice(["", day() + " "]) + clock() + zone()),
    "bit(8)": (1560, 8, lambda: bits(12)), "varbit(8)": (1562, 8, lambda: bits(12)), "varbit": (1562, -1, lambda: bits(80)),
    "numeric": (1700, -1, lambda: R.choice([number(60), integer(), real()])),
    "numeric(10,3)": (1700, ((10 << 16) | 3) + 4, lambda: number(8)),
    "uuid": (2950, -1, identifier), "pg_lsn": (3220, -1, lambda: f"{R.randrange(2**33):X}/{R.randrange(2**33):x}"),
}


def broken(text):
    for _ in range(R.randint(1, 2)):
        at = R.randint(0, len(text))
        piece = R.choice(["", "", R.choice("0123456789 -+.:/,()abTPz\\_"), text[at:at + 3], R.choice(ZONES[:8])])
        text = text[:at] + piece + text[at + R.randint(0, 2):]
    return text


def escaped(text):
    return text.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n").replace("\r", "\\r")


def ask(psql, connection, number_of, modifier, texts):
    lines = "\n".join(escaped(text) for text in texts)
    script = (f"{SETTINGS}\n{PROBE}create temp table drawn(i serial, v text);\nbegin;\n"
              "select E'now\\t' || (extract(epoch from now() - '2000-01-01 00:00:00+00'::timestamptz) * 1000000)::int8;\n"
              f"copy drawn(v) from stdin;\n{lines}\n\\.\n"
              f"copy (select pg_temp.probe(v, {number_of}, {modifier}), v from drawn order by i) to stdout;\ncommit;\n")
    run = subprocess.run([psql, "-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1", "-d", connection, "-f", "-"],
                         input=script, capture_output=True, text=True)
    if run.returncode:
        sys.exit(run.stderr)
    return run.stdout


def main():
    psql, connection, folder, count = sys.argv[1], sys.argv[2], pathlib.Path(sys.argv[3]), int(sys.argv[4])
    seed, names = int(sys.argv[5]) if len(sys.argv) > 5 else 1, sys.argv[6:] or list(TYPES)
    folder.mkdir(parents=True, exist_ok=True)
    root, failed = pathlib.Path(__file__).resolve().parent.parent, []
    for name in names:
        R.seed(f"{seed} {name}")
        number_of, modifier, draw = TYPES[name]
        out = folder / (name.replace(" ", "_") + ".tsv")
        with out.open("w") as file:
            file.write(f"type\t{number_of}\t{modifier}\n")
            for start in range(0, count, BATCH):
                texts = [draw() for _ in range(min(BATCH, count - start))]
                texts = [text if R.random() < 0.5 else broken(text) for text in texts]
                # A number without digits is an error or a zero as the C library of the server says.
                texts = [text for text in texts if name != "tid" or not re.search(r"[(,]\s*[-+]?(?![\s\d+-])", text)]
                # What follows a NaN in parentheses is also of that library.
                texts = [text for text in texts if not re.search(r"nan\(", text, re.I)]
                file.write(ask(psql, connection, number_of, modifier, texts))
        with out.open() as file:
            command = ["cargo", "run", "-q", "-p", "teseladb-rel-types", "--example", "random_types"]
            run = subprocess.run(command, stdin=file, capture_output=True, text=True, cwd=root)
        print(name, run.stdout.strip() or run.stderr.strip(), flush=True)
        if run.returncode:
            failed.append(name)
        else:
            out.unlink()
    sys.exit(f"different: {', '.join(failed)}" if failed else 0)


if __name__ == "__main__":
    main()

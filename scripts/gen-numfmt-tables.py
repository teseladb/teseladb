"""Writes the tables of powers of five that the shortest digits of a float are computed with (025 FR-012, R19).

    python3 -I scripts/gen-numfmt-tables.py > crates/teseladb-columns/src/compute/numfmt/tables.rs

The method that writes a float (Adams, "Ryu: fast float-to-string conversion", PLDI 2018) multiplies the mantissa by
a power of five or by the inverse of one, kept to 125 bits. Each row is the two halves of 64 bits of that number, low
half first. The method that reads one (Lemire, "Number Parsing at a Gigabyte per Second", 2021) multiplies the digits
by a power of five from 5^-342 to 5^308, kept to 128 bits, high half first.
"""

BITS = 125


def power(i):
    """5^i to 125 bits: cut on the right when it is longer and filled with zeros when it is shorter."""
    value = 5 ** i
    length = value.bit_length()
    return value >> (length - BITS) if length >= BITS else value << (BITS - length)


def inverse(i):
    """The inverse of 5^i to 125 bits, rounded up."""
    value = 5 ** i
    return (1 << (value.bit_length() - 1 + BITS)) // value + 1


def wide(q):
    """5^q to 128 bits with its top bit set: cut on the right when q is positive, and the inverse rounded up when
    it is negative."""
    if q >= 0:
        value = 5 ** q
        length = value.bit_length()
        return value >> (length - 128) if length >= 128 else value << (128 - length)
    power = 5 ** -q
    bits = (power - 1).bit_length()
    if q >= -27:
        return (1 << (bits + 127)) // power + 1
    value = (1 << (2 * bits + 128)) // power + 1
    return value >> (value.bit_length() - 128)


def table(name, about, values, high_first=False):
    halves = [(value >> 64, value & (2 ** 64 - 1)) if high_first else (value & (2 ** 64 - 1), value >> 64) for value in values]
    rows = "\n".join(f"    ({first}, {second})," for first, second in halves)
    return f"/// {about}\npub(super) static {name}: [(u64, u64); {len(values)}] = [\n{rows}\n];\n"


print("//! Powers of five, written by `scripts/gen-numfmt-tables.py`: edit the script and not this file.\n")
print(table("POWERS", "5^i for every power a double with a negative binary exponent needs.", [power(i) for i in range(326)]))
print(table("INVERSES", "The inverse of 5^i for every power a double with a positive binary exponent needs.",
            [inverse(i) for i in range(342)]))
print("/// The exponent of the first row of `FIVES`.\npub(super) const FIRST: i64 = -342;\n")
print(table("FIVES", "5^q to 128 bits for every power of ten a double may be written with, high half first.",
            [wide(q) for q in range(-342, 309)], high_first=True), end="")

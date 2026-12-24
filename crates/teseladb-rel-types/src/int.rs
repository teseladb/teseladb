//! Translated from utils/adt/int.c, utils/adt/int8.c and the comparisons of access/nbtree/nbtcompare.c of the reference
//! (see NOTICE): `smallint`, `integer` and `bigint`.

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, FnTable, Oid, SqlResult};

use crate::numutils::{parse_i16, parse_i32, parse_i64, skip_spaces};
use crate::support::{
    bad_frame_size, bad_parameter, bad_syntax, compare, division_by_zero, f, get, get_opt,
    next_of_set, out_of_range, soft, text_out_of_range,
};
use crate::vector;
use crate::wire::binary;

const INT2: &str = "smallint";
const INT4: &str = "integer";
const INT8: &str = "bigint";

fn range<T>(value: Option<T>, name: &str) -> SqlResult<T> {
    value.ok_or_else(|| out_of_range(name))
}

/// The arithmetic of a type, given what it widens its arguments from.
macro_rules! arithmetic {
    ($a:ty, $b:ty, $t:ty, $name:ident, [$add:literal, $sub:literal, $mul:literal, $div:literal]) => {
        [
            ($add, f!(|a: $a, b: $b| range(<$t>::from(a).checked_add(b.into()), $name)?)),
            ($sub, f!(|a: $a, b: $b| range(<$t>::from(a).checked_sub(b.into()), $name)?)),
            ($mul, f!(|a: $a, b: $b| range(<$t>::from(a).checked_mul(b.into()), $name)?)),
            (
                $div,
                f!(|a: $a, b: $b| {
                    if b == 0 {
                        return Err(division_by_zero());
                    }
                    range(<$t>::from(a).checked_div(b.into()), $name)?
                }),
            ),
        ]
    };
}

/// The functions of one integer alone.
macro_rules! unary {
    ($t:ty, $name:ident, [$um:literal, $up:literal, $abs:literal, $mod:literal, $and:literal, $or:literal, $xor:literal,
        $not:literal, $shl:literal, $shr:literal, $larger:literal, $smaller:literal]) => {
        [
            ($um, f!(|a: $t| range(a.checked_neg(), $name)?)),
            ($up, f!(|a: $t| a)),
            ($abs, f!(|a: $t| range(a.checked_abs(), $name)?)),
            (
                $mod,
                f!(|a: $t, b: $t| {
                    if b == 0 {
                        return Err(division_by_zero());
                    }
                    a.wrapping_rem(b)
                }),
            ),
            ($and, f!(|a: $t, b: $t| a & b)),
            ($or, f!(|a: $t, b: $t| a | b)),
            ($xor, f!(|a: $t, b: $t| a ^ b)),
            ($not, f!(|a: $t| !a)),
            // The processor takes the count modulo the bits of the register, 32 for the two-byte type.
            ($shl, f!(|a: $t, b: i32| shift_left(a.into(), b, <$t>::BITS) as $t)),
            ($shr, f!(|a: $t, b: i32| shift_right(a.into(), b, <$t>::BITS) as $t)),
            ($larger, f!(|a: $t, b: $t| a.max(b))),
            ($smaller, f!(|a: $t, b: $t| a.min(b))),
        ]
    };
}

fn register_bits(bits: u32) -> i32 {
    if bits == 64 { 63 } else { 31 }
}

fn shift_left(a: i64, by: i32, bits: u32) -> i64 {
    a.wrapping_shl((by & register_bits(bits)) as u32)
}

fn shift_right(a: i64, by: i32, bits: u32) -> i64 {
    a >> (by & register_bits(bits))
}

/// The greatest common divisor. The two smallest numbers of a type have none that fits.
fn gcd(a: i64, b: i64) -> u64 {
    let (mut a, mut b) = (a.unsigned_abs(), b.unsigned_abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn lcm(a: i64, b: i64) -> Option<i64> {
    if a == 0 || b == 0 {
        return Some(0);
    }
    let gcd = i64::try_from(gcd(a, b)).ok()?;
    (a / gcd).checked_mul(b).and_then(i64::checked_abs)
}

/// Whether `value` is on this side of `base` moved by `offset`; the sum that does not fit is beyond every value.
fn in_range(
    value: i64,
    base: i64,
    offset: i64,
    sub: bool,
    less: bool,
    bits: u32,
) -> SqlResult<bool> {
    if offset < 0 {
        return Err(bad_frame_size());
    }
    let offset = if sub { -offset } else { offset };
    let sum = base.checked_add(offset).filter(|s| bits == 64 || i32::try_from(*s).is_ok());
    Ok(match sum {
        None => sub != less,
        Some(sum) if less => value <= sum,
        Some(sum) => value >= sum,
    })
}

macro_rules! frame {
    ($t:ty, $offset:ty, $bits:literal) => {
        f!(|v: $t, base: $t, offset: $offset, sub: bool, less: bool| in_range(
            v.into(),
            base.into(),
            offset.into(),
            sub,
            less,
            $bits
        )?)
    };
}

struct Series<T> {
    next: Option<T>,
    finish: T,
    step: T,
}

macro_rules! series {
    ($t:ty) => {
        impl Iterator for Series<$t> {
            type Item = Datum;

            fn next(&mut self) -> Option<Datum> {
                let value = self.next?;
                let inside =
                    if self.step > 0 { value <= self.finish } else { value >= self.finish };
                self.next = value.checked_add(self.step).filter(|_| inside);
                inside.then(|| value.into())
            }
        }
    };
    ($t:ty, call) => {
        |_, c| {
            let args = c.args;
            next_of_set(c, || {
                let step = get_opt::<$t>(args, 2)?.unwrap_or(1);
                if step == 0 {
                    return Err(bad_parameter("step size cannot equal zero"));
                }
                Ok(Series::<$t> { next: Some(get(args, 0)?), finish: get(args, 1)?, step })
            })
        }
    };
}
series!(i32);
series!(i64);

fn int2_vector(text: &str) -> SqlResult<Datum> {
    let (mut rest, mut values) = (text.as_bytes(), Vec::new());
    loop {
        rest = skip_spaces(rest);
        if rest.is_empty() {
            return vector::build(pg_type::INT2OID, values);
        }
        let shown = || String::from_utf8_lossy(rest);
        let sign = usize::from(matches!(rest[0], b'-' | b'+'));
        let end =
            rest[sign..].iter().position(|b| !b.is_ascii_digit()).map_or(rest.len(), |p| p + sign);
        if end == sign {
            return Err(bad_syntax(INT2, &shown()));
        }
        let value = std::str::from_utf8(&rest[..end]).ok().and_then(|t| t.parse::<i16>().ok());
        values.push(value.ok_or_else(|| text_out_of_range(INT2, &shown()))?);
        if rest.get(end).is_some_and(|b| *b != b' ') {
            return Err(bad_syntax(INT2, &shown()));
        }
        rest = &rest[end..];
    }
}

pub(crate) fn to_i64(value: f64) -> SqlResult<i64> {
    let value = value.round_ties_even();
    // 2^63 is the first float that does not fit; the lowest number does.
    if (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&value) {
        return Ok(value as i64);
    }
    Err(out_of_range(INT8))
}

fn input_output(table: &mut FnTable) {
    table.add(&[
        ("int2in", soft!(|t: &str| parse_i16(t))),
        ("int4in", soft!(|t: &str| parse_i32(t))),
        ("int8in", soft!(|t: &str| parse_i64(t))),
        ("int2out", f!(|v: i16| v.to_string())),
        ("int4out", f!(|v: i32| v.to_string())),
        ("int8out", f!(|v: i64| v.to_string())),
        ("int2vectorin", soft!(|t: &str| int2_vector(t))),
        (
            "int2vectorout",
            f!(|v: &Datum| {
                let values: Vec<i16> = vector::values(v, pg_type::INT2OID)?;
                values.iter().map(i16::to_string).collect::<Vec<_>>().join(" ")
            }),
        ),
        (
            "int2vectorrecv",
            f!(|m: &[u8]| vector::receive::<i16>(m, pg_type::INT2OID, "int2vector")?),
        ),
        ("int2vectorsend", f!(|v: &Datum| vector::send::<i16>(v, pg_type::INT2OID)?)),
    ]);
    table.add(&binary!(i16, i16, "int2recv", "int2send"));
    table.add(&binary!(i32, i32, "int4recv", "int4send"));
    table.add(&binary!(i64, i64, "int8recv", "int8send"));
}

fn casts(table: &mut FnTable) {
    table.add(&[
        ("i2toi4", f!(|v: i16| i32::from(v))),
        ("i4toi2", soft!(|v: i32| i16::try_from(v).map_err(|_| out_of_range(INT2)))),
        ("int4_bool", f!(|v: i32| v != 0)),
        ("bool_int4", f!(|v: bool| i32::from(v))),
        ("int84", soft!(|v: i64| i32::try_from(v).map_err(|_| out_of_range(INT4)))),
        ("int48", f!(|v: i32| i64::from(v))),
        ("int82", soft!(|v: i64| i16::try_from(v).map_err(|_| out_of_range(INT2)))),
        ("int28", f!(|v: i16| i64::from(v))),
        ("i8tod", f!(|v: i64| v as f64)),
        ("i8tof", f!(|v: i64| v as f32)),
        ("dtoi8", soft!(|v: f64| to_i64(v))),
        ("ftoi8", soft!(|v: f32| to_i64(v.into()))),
        ("i8tooid", soft!(|v: i64| u32::try_from(v).map(Oid).map_err(|_| out_of_range("OID")))),
        ("oidtoi8", f!(|v: Oid| i64::from(v.0))),
        ("oidtooid8", f!(|v: Oid| i64::from(v.0))),
    ]);
}

fn operators(table: &mut FnTable) {
    table.add(&arithmetic!(i16, i16, i16, INT2, ["int2pl", "int2mi", "int2mul", "int2div"]));
    table.add(&arithmetic!(i16, i32, i32, INT4, ["int24pl", "int24mi", "int24mul", "int24div"]));
    table.add(&arithmetic!(i32, i16, i32, INT4, ["int42pl", "int42mi", "int42mul", "int42div"]));
    table.add(&arithmetic!(i32, i32, i32, INT4, ["int4pl", "int4mi", "int4mul", "int4div"]));
    table.add(&arithmetic!(i64, i64, i64, INT8, ["int8pl", "int8mi", "int8mul", "int8div"]));
    table.add(&arithmetic!(i64, i32, i64, INT8, ["int84pl", "int84mi", "int84mul", "int84div"]));
    table.add(&arithmetic!(i32, i64, i64, INT8, ["int48pl", "int48mi", "int48mul", "int48div"]));
    table.add(&arithmetic!(i64, i16, i64, INT8, ["int82pl", "int82mi", "int82mul", "int82div"]));
    table.add(&arithmetic!(i16, i64, i64, INT8, ["int28pl", "int28mi", "int28mul", "int28div"]));
    table.add(&unary!(
        i16,
        INT2,
        [
            "int2um",
            "int2up",
            "int2abs",
            "int2mod",
            "int2and",
            "int2or",
            "int2xor",
            "int2not",
            "int2shl",
            "int2shr",
            "int2larger",
            "int2smaller"
        ]
    ));
    table.add(&unary!(
        i32,
        INT4,
        [
            "int4um",
            "int4up",
            "int4abs",
            "int4mod",
            "int4and",
            "int4or",
            "int4xor",
            "int4not",
            "int4shl",
            "int4shr",
            "int4larger",
            "int4smaller"
        ]
    ));
    table.add(&unary!(
        i64,
        INT8,
        [
            "int8um",
            "int8up",
            "int8abs",
            "int8mod",
            "int8and",
            "int8or",
            "int8xor",
            "int8not",
            "int8shl",
            "int8shr",
            "int8larger",
            "int8smaller"
        ]
    ));
    let inc = f!(|v: i64| range(v.checked_add(1), INT8)?);
    let dec = f!(|v: i64| range(v.checked_sub(1), INT8)?);
    table.add(&[
        ("int4inc", f!(|v: i32| range(v.checked_add(1), INT4)?)),
        ("int8inc", inc),
        ("int8inc_any", inc),
        ("int8inc_float8_float8", inc),
        ("int8dec", dec),
        ("int8dec_any", dec),
        ("int4gcd", f!(|a: i32, b: i32| range(i32::try_from(gcd(a.into(), b.into())).ok(), INT4)?)),
        ("int8gcd", f!(|a: i64, b: i64| range(i64::try_from(gcd(a, b)).ok(), INT8)?)),
        (
            "int4lcm",
            f!(|a: i32, b: i32| range(
                lcm(a.into(), b.into()).and_then(|v| i32::try_from(v).ok()),
                INT4
            )?),
        ),
        ("int8lcm", f!(|a: i64, b: i64| range(lcm(a, b), INT8)?)),
    ]);
}

fn comparisons(table: &mut FnTable) {
    fn two<T: Ord>(a: T, b: T) -> std::cmp::Ordering {
        a.cmp(&b)
    }
    macro_rules! mixed {
        ($a:ty, $b:ty, $names:tt) => {
            table.add(&compare!($a, $b, |a, b| two(i64::from(a), i64::from(b)), $names))
        };
    }
    mixed!(i16, i16, ["int2eq", "int2ne", "int2lt", "int2le", "int2gt", "int2ge"]);
    mixed!(i32, i32, ["int4eq", "int4ne", "int4lt", "int4le", "int4gt", "int4ge"]);
    mixed!(i64, i64, ["int8eq", "int8ne", "int8lt", "int8le", "int8gt", "int8ge"]);
    mixed!(i16, i32, ["int24eq", "int24ne", "int24lt", "int24le", "int24gt", "int24ge"]);
    mixed!(i32, i16, ["int42eq", "int42ne", "int42lt", "int42le", "int42gt", "int42ge"]);
    mixed!(i64, i32, ["int84eq", "int84ne", "int84lt", "int84le", "int84gt", "int84ge"]);
    mixed!(i32, i64, ["int48eq", "int48ne", "int48lt", "int48le", "int48gt", "int48ge"]);
    mixed!(i64, i16, ["int82eq", "int82ne", "int82lt", "int82le", "int82gt", "int82ge"]);
    mixed!(i16, i64, ["int28eq", "int28ne", "int28lt", "int28le", "int28gt", "int28ge"]);
    macro_rules! order {
        ($a:ty, $b:ty) => {
            f!(|a: $a, b: $b| two(i64::from(a), i64::from(b)) as i32)
        };
    }
    table.add(&[
        ("btint2cmp", f!(|a: i16, b: i16| i32::from(a) - i32::from(b))),
        ("btint4cmp", order!(i32, i32)),
        ("btint8cmp", order!(i64, i64)),
        ("btint24cmp", order!(i16, i32)),
        ("btint42cmp", order!(i32, i16)),
        ("btint28cmp", order!(i16, i64)),
        ("btint82cmp", order!(i64, i16)),
        ("btint48cmp", order!(i32, i64)),
        ("btint84cmp", order!(i64, i32)),
        ("in_range_int2_int2", frame!(i16, i16, 32)),
        ("in_range_int2_int4", frame!(i16, i32, 32)),
        ("in_range_int2_int8", frame!(i16, i64, 64)),
        ("in_range_int4_int2", frame!(i32, i16, 32)),
        ("in_range_int4_int4", frame!(i32, i32, 32)),
        ("in_range_int4_int8", frame!(i32, i64, 64)),
        ("in_range_int8_int8", frame!(i64, i64, 64)),
        ("generate_series_int4", series!(i32, call)),
        ("generate_series_step_int4", series!(i32, call)),
        ("generate_series_int8", series!(i64, call)),
        ("generate_series_step_int8", series!(i64, call)),
    ]);
}

pub(crate) fn register(table: &mut FnTable) {
    input_output(table);
    casts(table);
    operators(table);
    comparisons(table);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divisors_and_multiples_stop_at_the_end_of_the_type() {
        assert_eq!(gcd(i64::from(i32::MIN), 1_073_741_824), 1_073_741_824);
        assert!(i32::try_from(gcd(i64::from(i32::MIN), 0)).is_err());
        assert_eq!(lcm(-330, 462), Some(2310));
        assert_eq!(lcm(i64::MAX, i64::MAX - 1), None);
    }

    #[test]
    fn a_frame_that_leaves_the_type_holds_every_value() {
        assert_eq!(in_range(5, i64::MAX, 10, false, true, 64), Ok(true));
        assert_eq!(in_range(5, i64::from(i32::MAX), 10, false, true, 32), Ok(true));
        assert_eq!(in_range(5, i64::from(i32::MIN), 10, true, true, 32), Ok(false));
        assert!(in_range(5, 1, -1, false, true, 64).is_err());
    }

    #[test]
    fn vectors_name_what_they_could_not_read() {
        assert_eq!(
            int2_vector(" 1  asdf").unwrap_err().message,
            "invalid input syntax for type smallint: \"asdf\""
        );
        assert_eq!(
            int2_vector("50000").unwrap_err().message,
            "value \"50000\" is out of range for type smallint"
        );
        assert!(int2_vector("1 2").is_ok());
    }
}

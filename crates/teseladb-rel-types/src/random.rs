//! Translated from utils/adt/pseudorandomfuncs.c and common/pg_prng.c of the reference (see NOTICE): random values.

use std::f64::consts::PI;

use teseladb_rel_core::{FnCall, FnTable, Session, SqlError, SqlResult, states};

use crate::float::percent_g;
use crate::numeric::{self, Numeric};
use crate::support::{Ret, bad_parameter, get, ok};

/// The generator of the reference, xoroshiro128**, so that the same seed gives the same values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prng {
    s0: u64,
    s1: u64,
}

fn split_mix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let value = (*state ^ (*state >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

impl Prng {
    /// From an integer.
    pub fn new(mut seed: u64) -> Prng {
        Prng { s0: split_mix(&mut seed), s1: split_mix(&mut seed) }.checked()
    }

    /// From a number between minus one and one.
    pub fn from_f64(seed: f64) -> Prng {
        Prng::new((((1u64 << 52) - 1) as f64 * seed) as i64 as u64)
    }

    /// A state of zeros would only give zeros.
    fn checked(self) -> Prng {
        if self.s0 == 0 && self.s1 == 0 {
            return Prng { s0: 0x5851_f42d_4c95_7f2d, s1: 0x1405_7b7e_f767_814f };
        }
        self
    }

    /// Any integer.
    pub fn next_u64(&mut self) -> u64 {
        let (s0, mixed) = (self.s0, self.s1 ^ self.s0);
        self.s0 = s0.rotate_left(24) ^ mixed ^ (mixed << 16);
        self.s1 = mixed.rotate_left(37);
        s0.wrapping_mul(5).rotate_left(7).wrapping_mul(9)
    }

    /// An integer between two, both included.
    pub fn range(&mut self, least: u64, most: u64) -> u64 {
        if most <= least {
            return least;
        }
        let range = most - least;
        loop {
            let value = self.next_u64() >> range.leading_zeros();
            if value <= range {
                return least + value;
            }
        }
    }

    /// The same with sign.
    pub fn range_i64(&mut self, least: i64, most: i64) -> i64 {
        if most <= least {
            return least;
        }
        least.wrapping_add(self.range(0, most.wrapping_sub(least) as u64) as i64)
    }

    /// A number from zero to one, without it.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 12) as f64 / (1u64 << 52) as f64
    }

    /// A number of the normal distribution.
    pub fn normal(&mut self) -> f64 {
        let (a, b) = (1.0 - self.unit(), 1.0 - self.unit());
        (-2.0 * a.ln()).sqrt() * (2.0 * PI * b).sin()
    }
}

/// The generator of the session, which the first use seeds.
#[derive(Default)]
struct Seeded(Option<Prng>);

/// The generator of the session, which `setseed` sets.
pub fn prng(s: &mut Session) -> &mut Prng {
    let first = match s.slot::<Seeded>().0 {
        Some(_) => None,
        None => Some(Prng { s0: s.env().random(), s1: s.env().random() }.checked()),
    };
    let Seeded(state) = s.slot::<Seeded>();
    state.get_or_insert_with(|| first.unwrap_or_else(|| Prng::new(0)))
}

fn set_seed(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let seed: f64 = get(c.args, 0)?;
    if !(-1.0..=1.0).contains(&seed) {
        let shown = match seed {
            f64::INFINITY => "inf".into(),
            f64::NEG_INFINITY => "-inf".into(),
            _ if seed.is_nan() => "nan".into(),
            _ => percent_g(seed, 6),
        };
        return Err(bad_parameter(format!(
            "setseed parameter {shown} is out of allowed range [-1,1]"
        )));
    }
    *s.slot::<Seeded>() = Seeded(Some(Prng::from_f64(seed)));
    ok(Vec::<u8>::new())
}

#[cold]
fn bad_bounds() -> SqlError {
    bad_parameter("lower bound must be less than or equal to upper bound")
}

/// An integer between two that are in order and, for the types with infinities, are not these.
fn between(s: &mut Session, least: i64, most: i64, infinities: [i64; 2]) -> SqlResult<i64> {
    if least > most {
        return Err(bad_bounds());
    }
    if least == infinities[0] || most == infinities[1] {
        return Err(bad_parameter("lower and upper bounds must be finite"));
    }
    Ok(prng(s).range_i64(least, most))
}

fn numeric_between(s: &mut Session, least: &Numeric, most: &Numeric) -> SqlResult<Numeric> {
    for (value, which) in [(least, "lower"), (most, "upper")] {
        if value.is_special() {
            let what = if value.is_nan() { "NaN" } else { "infinity" };
            return Err(SqlError::new(
                states::INVALID_PARAMETER_VALUE,
                format!("{which} bound cannot be {what}"),
            ));
        }
    }
    let state = prng(s);
    numeric::random(least, most, |a, b| state.range(a, b)).ok_or_else(bad_bounds)?.fit()
}

/// Registers the functions.
pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        ("setseed", set_seed),
        ("drandom", |s, _| ok(prng(s).unit())),
        ("drandom_normal", |s, c| {
            let (mean, deviation): (f64, f64) = (get(c.args, 0)?, get(c.args, 1)?);
            ok(deviation * prng(s).normal() + mean)
        }),
        ("int4random", |s, c| {
            let (least, most): (i32, i32) = (get(c.args, 0)?, get(c.args, 1)?);
            if least > most {
                return Err(bad_bounds());
            }
            ok(prng(s).range_i64(least.into(), most.into()) as i32)
        }),
        ("int8random", |s, c| {
            let (least, most): (i64, i64) = (get(c.args, 0)?, get(c.args, 1)?);
            if least > most {
                return Err(bad_bounds());
            }
            ok(prng(s).range_i64(least, most))
        }),
        ("numeric_random", |s, c| ok(numeric_between(s, &get(c.args, 0)?, &get(c.args, 1)?)?)),
        ("date_random", |s, c| {
            let (least, most): (i32, i32) = (get(c.args, 0)?, get(c.args, 1)?);
            let infinities = [i32::MIN.into(), i32::MAX.into()];
            ok(between(s, least.into(), most.into(), infinities)? as i32)
        }),
        ("timestamp_random", |s, c| {
            ok(between(s, get(c.args, 0)?, get(c.args, 1)?, [i64::MIN, i64::MAX])?)
        }),
        ("timestamptz_random", |s, c| {
            ok(between(s, get(c.args, 0)?, get(c.args, 1)?, [i64::MIN, i64::MAX])?)
        }),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the reference gives after `setseed(0.5)`, in this order.
    #[test]
    fn a_seed_gives_the_values_of_the_reference() {
        let mut state = Prng::from_f64(0.5);
        let mut shown = vec![state.unit().to_string(), state.unit().to_string()];
        shown.push(state.normal().to_string());
        shown.push(state.range_i64(1, 1000).to_string());
        shown.push(state.range_i64(i64::MIN, i64::MAX).to_string());
        for (least, most) in
            [("0", "1.00"), ("-5.5", "1e30"), ("0", "123456789012345678901234567890.12345")]
        {
            let [least, most] = [least, most].map(|t| numeric::parse(t, -1).unwrap());
            let value = numeric::random(&least, &most, |a, b| state.range(a, b)).unwrap();
            shown.push(value.to_text());
        }
        assert_eq!(shown.join("\n"), include_str!("../tests/vectors/random.txt").trim_end());
    }
}

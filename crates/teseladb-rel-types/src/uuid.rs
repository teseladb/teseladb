//! Translated from utils/adt/uuid.c of the reference (see NOTICE): `uuid` (029 FR-008, FR-012).

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, FnTable, Session, SqlError, SqlResult, states};

use crate::datetime::{Interval, out_of_range, settings};
use crate::encode::to_hex;
use crate::hash::{hash_bytes, hash_bytes_extended};
use crate::support::{Ret, bad_syntax, compare, f, ok, soft, with};
use crate::timestamp::add_interval;
use crate::wire::{Message, bad_binary};

const LENGTH: usize = 16;
/// The microseconds from 1970-01-01 and from 1582-10-15 to 2000-01-01.
const UNIX_EPOCH: i64 = 10_957 * 86_400_000_000;
const GREGORIAN_EPOCH: i64 = 152_384 * 86_400_000_000;

/// Reads the value: pairs of digits, with a dash or not after each second pair, and between braces or not.
pub fn parse(text: &str) -> SqlResult<[u8; LENGTH]> {
    let read = || {
        let mut rest = match text.strip_prefix('{') {
            Some(inside) => inside.strip_suffix('}')?,
            None => text,
        }
        .as_bytes();
        let mut out = [0; LENGTH];
        for (i, byte) in out.iter_mut().enumerate() {
            let digit = |b: u8| char::from(b).to_digit(16).map(|d| d as u8);
            let [high, low, after @ ..] = rest else { return None };
            *byte = digit(*high)? << 4 | digit(*low)?;
            rest = after;
            if i % 2 == 1 && i < LENGTH - 1 {
                rest = rest.strip_prefix(b"-").unwrap_or(rest);
            }
        }
        rest.is_empty().then_some(out)
    };
    read().ok_or_else(|| bad_syntax("uuid", text))
}

/// The text of the value.
pub fn format(value: &[u8]) -> String {
    let hex = to_hex(value);
    let part = |from: usize, to: usize| hex.get(from..to).unwrap_or_default();
    [part(0, 8), part(8, 12), part(12, 16), part(16, 20), part(20, 32)].join("-")
}

fn set_version(value: &mut [u8; LENGTH], version: u8) {
    value[6] = value[6] & 0x0f | version << 4;
    value[8] = value[8] & 0x3f | 0x80;
}

fn random(s: &Session) -> [u8; LENGTH] {
    let env = s.env();
    (u128::from(env.random()) << 64 | u128::from(env.random())).to_be_bytes()
}

/// The last instant given, in nanoseconds: the next one is later even in the same tick of the clock.
#[derive(Default)]
struct LastInstant(i64);

/// The least a value of version 7 goes forward: what its 12 bits below the millisecond tell apart.
const STEP: i64 = 1_000_000 / (1 << 12) + 1;

fn next_instant(s: &mut Session) -> i64 {
    let now = (s.env().now() + UNIX_EPOCH) * 1000;
    let last = s.slot::<LastInstant>();
    last.0 = now.max(last.0 + STEP);
    last.0
}

/// A value of version 7 of an instant, in microseconds from 1970 and the nanoseconds after them.
fn version_7(s: &Session, micros: i64, nanos: i64) -> Datum {
    let mut value = random(s);
    let below = ((micros % 1000 * 1000 + nanos) * (1 << 12) / 1_000_000) as u16;
    value[..6].copy_from_slice(&(micros / 1000).to_be_bytes()[2..]);
    value[6..8].copy_from_slice(&below.to_be_bytes());
    set_version(&mut value, 7);
    Datum::bytes(value)
}

/// A value of version 7 of the instant that is at some distance from now.
fn shifted(s: &mut Session, shift: Interval) -> SqlResult<Datum> {
    let nanos = next_instant(s);
    if !shift.is_finite() {
        return Err(out_of_range("interval out of range for UUID version 7")
            .detail("UUID version 7 does not support infinite intervals."));
    }
    let zone = settings(s)?.zone.clone();
    let value = add_interval(nanos / 1000 - UNIX_EPOCH, shift, Some(&zone))?;
    // The milliseconds have 48 bits.
    let micros = value + UNIX_EPOCH;
    if !(0..=((1 << 48) - 1) * 1000).contains(&micros) {
        return Err(out_of_range("timestamp out of range for UUID version 7").detail(
            "UUID version 7 supports timestamps from 1970-01-01 to approximately year 10889.",
        ));
    }
    Ok(version_7(s, micros, nanos % 1000))
}

fn version(value: &[u8; LENGTH]) -> Option<u8> {
    (value[8] & 0xc0 == 0x80).then_some(value[6] >> 4)
}

/// The instant a value was made, if its version has it.
fn timestamp(value: &[u8; LENGTH]) -> Option<i64> {
    let [a, b, c, d, e, f, g, h, ..] = *value;
    match version(value)? {
        1 => {
            let ticks = u64::from_be_bytes([g & 0x0f, h, e, f, a, b, c, d]);
            Some((ticks / 10) as i64 - GREGORIAN_EPOCH)
        }
        7 => Some(i64::from_be_bytes([0, 0, a, b, c, d, e, f]) * 1000 - UNIX_EPOCH),
        _ => None,
    }
}

fn whole(value: &[u8]) -> SqlResult<[u8; LENGTH]> {
    value
        .try_into()
        .map_err(|_| SqlError::new(states::DATA_CORRUPTED, "a uuid does not have sixteen bytes"))
}

fn optional<T: Into<Datum>>(value: Option<T>) -> Ret {
    Ok(value.map(Into::into))
}

pub(crate) fn register(table: &mut FnTable) {
    fn cmp(a: &[u8], b: &[u8]) -> Ordering {
        a.cmp(b)
    }
    table.add(&compare!(
        &[u8],
        cmp,
        ["uuid_eq", "uuid_ne", "uuid_lt", "uuid_le", "uuid_gt", "uuid_ge"]
    ));
    table.add(&[
        ("uuid_in", soft!(|t: &str| parse(t).map(Datum::bytes))),
        ("uuid_out", f!(|v: &[u8]| format(v))),
        ("uuid_recv", f!(|m: &[u8]| Message::whole(m, |m| m.array::<LENGTH>())?.to_vec())),
        ("uuid_send", f!(|v: &Datum| v.clone())),
        ("uuid_bytea", f!(|v: &Datum| v.clone())),
        (
            "bytea_uuid",
            f!(|v: &Datum| {
                let length = v.as_bytes()?.len();
                if length != LENGTH {
                    return Err(bad_binary("invalid input length for type uuid")
                        .detail(format!("Expected {LENGTH} bytes, got {length}.")));
                }
                v.clone()
            }),
        ),
        ("uuid_cmp", f!(|a: &[u8], b: &[u8]| a.cmp(b) as i32)),
        ("uuid_hash", f!(|v: &[u8]| hash_bytes(v) as i32)),
        ("uuid_hash_extended", f!(|v: &[u8], seed: u64| hash_bytes_extended(v, seed) as i64)),
        ("gen_random_uuid", |s, _| {
            let mut value = random(s);
            set_version(&mut value, 4);
            ok(Datum::bytes(value))
        }),
        ("uuidv7", |s, _| {
            let now = next_instant(s);
            ok(version_7(s, now / 1000, now % 1000))
        }),
        ("uuidv7_interval", with!(|s, shift: Interval| shifted(s, shift)?)),
        ("uuid_extract_timestamp", |_, c| optional(timestamp(&whole(c.arg_bytes(0)?)?))),
        ("uuid_extract_version", |_, c| optional(version(&whole(c.arg_bytes(0)?)?).map(i16::from))),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashes_go_after_each_two_bytes() {
        let value = parse("{a0ee-bc99-9c0b-4ef8-bb6d-6bb9-bd38-0a11}").unwrap();
        assert_eq!(format(&value), "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11");
        assert_eq!(parse("A0EEBC999C0B4EF8BB6D6BB9BD380A11").unwrap(), value);
        for bad in [
            "",
            "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a1",
            "{a0eebc999c0b4ef8bb6d6bb9bd380a11",
            "a0e-ebc999c0b4ef8bb6d6bb9bd380a11",
            "a0eebc999c0b4ef8bb6d6bb9bd380a11-",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn values_of_version_7_are_in_order() {
        let mut kit = teseladb_rel_testkit::Kit::new(&[]);
        let mut make = || {
            let now = next_instant(&mut kit.session);
            version_7(&kit.session, now / 1000, now % 1000).as_bytes().unwrap().to_vec()
        };
        let values = [make(), make(), make()];
        assert!(values[0] < values[1] && values[1] < values[2]);
        assert_eq!(version(&whole(&values[0]).unwrap()), Some(7));
    }
}

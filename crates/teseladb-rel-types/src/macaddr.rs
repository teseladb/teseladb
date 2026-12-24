//! Translated from utils/adt/mac.c and utils/adt/mac8.c of the reference (see NOTICE): `macaddr` and `macaddr8` (029
//! FR-008, FR-012).

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, FnTable, SqlError, SqlResult, states};

use crate::hash::{hash_bytes, hash_bytes_extended};
use crate::numutils::is_space;
use crate::support::{Arg, bad_syntax, compare, f, soft};
use crate::wire::Message;

/// The bytes between the halves of an address of six in one of eight.
const MIDDLE: [u8; 2] = [0xff, 0xfe];

/// An address of six bytes or of eight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mac<const N: usize>(pub [u8; N]);

impl<'a, const N: usize> Arg<'a> for Mac<N> {
    fn read(value: &'a Datum) -> SqlResult<Self> {
        let bytes = value.as_bytes()?.try_into();
        bytes.map(Mac).map_err(|_| {
            SqlError::new(states::DATA_CORRUPTED, "an address does not have the bytes of its type")
        })
    }
}

impl<const N: usize> From<Mac<N>> for Datum {
    fn from(value: Mac<N>) -> Datum {
        Datum::bytes(value.0)
    }
}

impl<const N: usize> Mac<N> {
    fn map(self, change: impl Fn(u8) -> u8) -> Mac<N> {
        Mac(self.0.map(change))
    }

    fn zip(self, other: Mac<N>, join: impl Fn(u8, u8) -> u8) -> Mac<N> {
        let mut out = self.0;
        for (byte, other) in out.iter_mut().zip(other.0) {
            *byte = join(*byte, other);
        }
        Mac(out)
    }

    /// The address with only the three bytes of its maker.
    fn maker(self) -> Mac<N> {
        let mut out = [0; N];
        out[..3].copy_from_slice(&self.0[..3]);
        Mac(out)
    }

    /// The text of the address.
    pub fn to_text(self) -> String {
        self.0.map(|byte| format!("{byte:02x}")).join(":")
    }

    /// A number in the order of the values, for the estimates of the planner.
    pub fn to_scalar(self) -> f64 {
        self.0.iter().fold(0.0, |all, byte| all * 256.0 + f64::from(*byte))
    }
}

/// How an address of six bytes is written: the most digits of each byte, if there is a limit, and what goes between them.
const SHAPES: [(usize, [&str; 5]); 7] = [
    (usize::MAX, [":"; 5]),
    (usize::MAX, ["-"; 5]),
    (2, ["", "", ":", "", ""]),
    (2, ["", "", "-", "", ""]),
    (2, ["", ".", "", ".", ""]),
    (2, ["", "-", "", "-", ""]),
    (2, [""; 5]),
];

fn skip_spaces(text: &[u8]) -> &[u8] {
    let spaces = text.iter().take_while(|b| is_space(**b)).count();
    &text[spaces..]
}

/// A number in base 16 of up to some characters, as `scanf` reads it, and what follows it.
fn scan(text: &[u8], width: usize) -> Option<(u32, &[u8])> {
    let text = skip_spaces(text);
    let sign = usize::from(matches!(text.first(), Some(b'+' | b'-')));
    let mut at = sign;
    if width - sign > 2
        && let [b'0', b'x' | b'X', digit, ..] = &text[at..]
        && digit.is_ascii_hexdigit()
    {
        at += 2;
    }
    let (mut value, start) = (Some(0u64), at);
    while let Some(digit) = text.get(at).and_then(|b| char::from(*b).to_digit(16)) {
        if at == width {
            break;
        }
        value = value.and_then(|v| v.checked_mul(16)).map(|v| v | u64::from(digit));
        at += 1;
    }
    let value = match value {
        Some(value) if text.first() == Some(&b'-') => value.wrapping_neg(),
        value => value.unwrap_or(u64::MAX),
    };
    (at > start).then(|| (value as u32, &text[at..]))
}

fn parse_shape(text: &[u8], width: usize, between: [&str; 5]) -> Option<[u32; 6]> {
    let (mut out, mut rest) = ([0; 6], text);
    for (at, value) in out.iter_mut().enumerate() {
        if at > 0 {
            rest = rest.strip_prefix(between[at - 1].as_bytes())?;
        }
        (*value, rest) = scan(rest, width)?;
    }
    skip_spaces(rest).is_empty().then_some(out)
}

/// Reads the text of `macaddr`.
pub fn parse(text: &str) -> SqlResult<Mac<6>> {
    let shape = |(width, between)| parse_shape(text.as_bytes(), width, between);
    let values = SHAPES.into_iter().find_map(shape).ok_or_else(|| bad_syntax("macaddr", text))?;
    let mut out = [0; 6];
    for (byte, value) in out.iter_mut().zip(values) {
        *byte = u8::try_from(value).map_err(|_| {
            let message = format!("invalid octet value in \"macaddr\" value: \"{text}\"");
            SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, message)
        })?;
    }
    Ok(Mac(out))
}

/// The address of eight bytes of one of six.
fn widen(value: Mac<6>) -> Mac<8> {
    let [a, b, c, d, e, f] = value.0;
    Mac([a, b, c, MIDDLE[0], MIDDLE[1], d, e, f])
}

/// Reads the text of `macaddr8`, which can have six bytes.
pub fn parse_8(text: &str) -> SqlResult<Mac<8>> {
    let read = || {
        let mut rest = skip_spaces(text.as_bytes());
        let (mut bytes, mut spacer) = (vec![], None);
        let digit = |b: u8| char::from(b).to_digit(16).map(|d| d as u8);
        // One character alone at the end is not looked at.
        while let [high, low, after @ ..] = rest {
            if bytes.len() == 8 {
                return None;
            }
            bytes.push(digit(*high)? << 4 | digit(*low)?);
            rest = after;
            if let [mark @ (b':' | b'-' | b'.'), after @ ..] = rest {
                if *spacer.get_or_insert(*mark) != *mark {
                    return None;
                }
                rest = after;
            }
            if matches!(bytes.len(), 6 | 8) && rest.first().is_some_and(|b| is_space(*b)) {
                rest = skip_spaces(rest);
                if !rest.is_empty() {
                    return None;
                }
            }
        }
        match <[u8; 6]>::try_from(bytes.as_slice()) {
            Ok(six) => Some(widen(Mac(six))),
            Err(_) => bytes.try_into().ok().map(Mac),
        }
    };
    read().ok_or_else(|| bad_syntax("macaddr8", text))
}

fn receive_8(message: &[u8]) -> SqlResult<Mac<8>> {
    if message.len() == 6 {
        return Ok(widen(Mac(Message::whole(message, Message::array)?)));
    }
    Message::whole(message, Message::array).map(Mac)
}

fn narrow(value: Mac<8>) -> SqlResult<Mac<6>> {
    let [a, b, c, d, e, f, g, h] = value.0;
    if [d, e] != MIDDLE {
        return Err(SqlError::new(
            states::NUMERIC_VALUE_OUT_OF_RANGE,
            "macaddr8 data out of range to convert to macaddr",
        )
        .hint(
            "Only addresses that have FF and FE as values in the 4th and 5th bytes from the left, for example \
             xx:xx:xx:ff:fe:xx:xx:xx, are eligible to be converted from macaddr8 to macaddr.",
        ));
    }
    Ok(Mac([a, b, c, f, g, h]))
}

fn universal(value: Mac<8>) -> Mac<8> {
    let mut out = value.0;
    out[0] |= 0x02;
    Mac(out)
}

/// What the two types share.
macro_rules! shared {
    ($n:literal, $compare:tt, [$cmp:literal, $out:literal, $send:literal, $hash:literal, $hash_extended:literal,
        $not:literal, $and:literal, $or:literal, $trunc:literal]) => {{
        fn cmp(a: Mac<$n>, b: Mac<$n>) -> Ordering {
            a.0.cmp(&b.0)
        }
        let functions: [(&str, teseladb_rel_core::PgFn); 9] = [
            ($cmp, f!(|a: Mac<$n>, b: Mac<$n>| cmp(a, b) as i32)),
            ($out, f!(|v: Mac<$n>| v.to_text())),
            ($send, f!(|v: Mac<$n>| v.0.to_vec())),
            ($hash, f!(|v: &[u8]| hash_bytes(v) as i32)),
            ($hash_extended, f!(|v: &[u8], seed: i64| hash_bytes_extended(v, seed as u64) as i64)),
            ($not, f!(|v: Mac<$n>| v.map(|byte| !byte))),
            ($and, f!(|a: Mac<$n>, b: Mac<$n>| a.zip(b, |a, b| a & b))),
            ($or, f!(|a: Mac<$n>, b: Mac<$n>| a.zip(b, |a, b| a | b))),
            ($trunc, f!(|v: Mac<$n>| v.maker())),
        ];
        (compare!(Mac<$n>, cmp, $compare), functions)
    }};
}

pub(crate) fn register(table: &mut FnTable) {
    let (comparisons, functions) = shared!(
        6,
        ["macaddr_eq", "macaddr_ne", "macaddr_lt", "macaddr_le", "macaddr_gt", "macaddr_ge"],
        [
            "macaddr_cmp",
            "macaddr_out",
            "macaddr_send",
            "hashmacaddr",
            "hashmacaddrextended",
            "macaddr_not",
            "macaddr_and",
            "macaddr_or",
            "macaddr_trunc"
        ]
    );
    table.add(&comparisons);
    table.add(&functions);
    let (comparisons, functions) = shared!(
        8,
        ["macaddr8_eq", "macaddr8_ne", "macaddr8_lt", "macaddr8_le", "macaddr8_gt", "macaddr8_ge"],
        [
            "macaddr8_cmp",
            "macaddr8_out",
            "macaddr8_send",
            "hashmacaddr8",
            "hashmacaddr8extended",
            "macaddr8_not",
            "macaddr8_and",
            "macaddr8_or",
            "macaddr8_trunc"
        ]
    );
    table.add(&comparisons);
    table.add(&functions);
    table.add(&[
        ("macaddr_in", soft!(|t: &str| parse(t))),
        ("macaddr8_in", soft!(|t: &str| parse_8(t))),
        ("macaddr_recv", f!(|m: &[u8]| Mac::<6>(Message::whole(m, Message::array)?))),
        ("macaddr8_recv", f!(|m: &[u8]| receive_8(m)?)),
        ("macaddr8_set7bit", f!(|v: Mac<8>| universal(v))),
        ("macaddrtomacaddr8", f!(|v: Mac<6>| widen(v))),
        ("macaddr8tomacaddr", soft!(|v: Mac<8>| narrow(v))),
    ]);
}

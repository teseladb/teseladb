//! Translated from utils/adt/network.c of the reference (see NOTICE): `inet` and `cidr` (029 FR-008, FR-012).

mod text;

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, FnTable, Session, SqlError, SqlResult, states};

use crate::hash::{hash_bytes, hash_bytes_extended};
use crate::support::{Arg, Ret, bad_parameter, bad_syntax, compare, f, soft};
use crate::wire::{Message, bad_binary};

/// The families in a value and in the protocol.
const V4: u8 = 2;
const V6: u8 = 3;

/// An address and the bits of its mask. A value is its family, its bits and its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Inet {
    /// Whether it is of version 6.
    pub is_v6: bool,
    /// The bits of its network.
    pub bits: u8,
    /// Its bytes, of which one of version 4 has the first four.
    pub address: [u8; 16],
}

impl<'a> Arg<'a> for Inet {
    fn read(value: &'a Datum) -> SqlResult<Self> {
        let read = |value: &[u8]| {
            let [family @ (V4 | V6), bits, bytes @ ..] = value else { return None };
            let mut address = [0; 16];
            address.get_mut(..bytes.len())?.copy_from_slice(bytes);
            let this = Inet { is_v6: *family == V6, bits: *bits, address };
            (this.bytes().len() == bytes.len() && this.bits <= this.max_bits()).then_some(this)
        };
        read(value.as_bytes()?)
            .ok_or_else(|| SqlError::new(states::DATA_CORRUPTED, "an address is not well made"))
    }
}

impl From<Inet> for Datum {
    fn from(value: Inet) -> Datum {
        Datum::bytes([&[value.family(), value.bits], value.bytes()].concat())
    }
}

/// Which ends the connection of the session has. Who makes a session of a client over a network fills it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Connection {
    /// The address and the port of the client.
    pub client: Option<(Inet, u16)>,
    /// The address and the port that the client connected to.
    pub server: Option<(Inet, u16)>,
}

/// The bits set from a position of a byte.
fn low_mask(from: usize) -> u8 {
    0xffu8.checked_shr(from as u32).unwrap_or(0)
}

impl Inet {
    /// An address of version 4, with a whole mask.
    pub fn v4(bytes: [u8; 4]) -> Inet {
        let mut address = [0; 16];
        address[..4].copy_from_slice(&bytes);
        Inet { is_v6: false, bits: 32, address }
    }

    /// An address of version 6, with a whole mask.
    pub fn v6(address: [u8; 16]) -> Inet {
        Inet { is_v6: true, bits: 128, address }
    }

    /// The number of its family.
    pub fn family(&self) -> u8 {
        if self.is_v6 { V6 } else { V4 }
    }

    /// The bytes of the address.
    pub fn bytes(&self) -> &[u8] {
        &self.address[..if self.is_v6 { 16 } else { 4 }]
    }

    /// The bits of the address.
    pub fn max_bits(&self) -> u8 {
        if self.is_v6 { 128 } else { 32 }
    }

    /// Changes each byte with its position.
    fn map(&self, change: impl Fn(usize, u8) -> u8) -> Inet {
        let mut out = *self;
        let length = self.bytes().len();
        for (at, byte) in out.address[..length].iter_mut().enumerate() {
            *byte = change(at, *byte);
        }
        out
    }

    /// The bits of the host in a byte of the address.
    fn host_mask(&self, at: usize) -> u8 {
        low_mask(usize::from(self.bits).saturating_sub(at * 8))
    }

    /// The address with the bits of the host at 0.
    pub fn network(&self) -> Inet {
        self.map(|at, byte| byte & !self.host_mask(at))
    }

    /// The address with the bits of the host at 1.
    pub fn broadcast(&self) -> Inet {
        self.map(|at, byte| byte | self.host_mask(at))
    }

    /// The last address of the network, with a whole mask.
    pub fn last(&self) -> Inet {
        self.broadcast().with_bits(self.max_bits())
    }

    fn with_bits(self, bits: u8) -> Inet {
        Inet { bits, ..self }
    }

    /// The bits that are the same at the start of two addresses, up to a number of them.
    pub fn common_bits(&self, other: &Inet, limit: u8) -> u8 {
        let mut common = 0;
        for (a, b) in self.address.iter().zip(&other.address) {
            let same = (a ^ b).leading_zeros() as u8;
            common += same;
            if same < 8 || common >= limit {
                break;
            }
        }
        common.min(limit)
    }

    /// Whether the network has this address, or this network.
    pub fn contains(&self, other: &Inet) -> bool {
        self.is_v6 == other.is_v6
            && self.bits <= other.bits
            && self.common_bits(other, self.bits) == self.bits
    }

    /// A number in the order of the values, for the estimates of the planner.
    pub fn to_scalar(&self) -> f64 {
        let used = if self.is_v6 { 5 } else { 4 };
        let first = f64::from(self.family());
        self.address[..used].iter().fold(first, |all, byte| all * 256.0 + f64::from(*byte))
    }
}

/// The order: by network, by mask and by address.
pub fn cmp(a: Inet, b: Inet) -> Ordering {
    let bits = a.bits.min(b.bits);
    let shared = |v: Inet| v.with_bits(bits).network().address;
    a.is_v6
        .cmp(&b.is_v6)
        .then_with(|| shared(a).cmp(&shared(b)))
        .then_with(|| a.bits.cmp(&b.bits))
        .then_with(|| a.address.cmp(&b.address))
}

const NOT_A_NETWORK: &str = "Value has bits set to right of mask.";

/// Reads the text of `inet`, or of `cidr`.
pub fn parse(input: &str, is_cidr: bool) -> SqlResult<Inet> {
    let value = if input.contains(':') {
        text::parse_v6(input)
    } else if is_cidr {
        text::parse_cidr_v4(input)
    } else {
        text::parse_v4(input)
    };
    let type_name = if is_cidr { "cidr" } else { "inet" };
    let value = value.ok_or_else(|| bad_syntax(type_name, input))?;
    if is_cidr && value != value.network() {
        let message = format!("invalid cidr value: \"{input}\"");
        return Err(
            SqlError::new(states::INVALID_TEXT_REPRESENTATION, message).detail(NOT_A_NETWORK)
        );
    }
    Ok(value)
}

/// The text of `inet`, which has no mask if it is whole, or of `cidr`.
pub fn to_text(value: &Inet, is_cidr: bool) -> String {
    let host = text::host(value);
    if value.bits == value.max_bits() && !is_cidr { host } else { format!("{host}/{}", value.bits) }
}

fn receive(message: &[u8], is_cidr: bool) -> SqlResult<Inet> {
    let type_name = if is_cidr { "cidr" } else { "inet" };
    let bad = |what: &str| bad_binary(format!("invalid {what} in external \"{type_name}\" value"));
    Message::whole(message, |m| {
        let family = m.u8()?;
        if !matches!(family, V4 | V6) {
            return Err(bad("address family"));
        }
        let bits = m.u8()?;
        let mut value = Inet { is_v6: family == V6, bits, address: [0; 16] };
        if bits > value.max_bits() {
            return Err(bad("bits"));
        }
        // Whether it is of `cidr`, which the type says.
        m.u8()?;
        let length = value.bytes().len();
        if usize::from(m.u8()?) != length {
            return Err(bad("length"));
        }
        value.address[..length].copy_from_slice(m.take(length)?);
        if is_cidr && value != value.network() {
            return Err(bad_binary("invalid external \"cidr\" value").detail(NOT_A_NETWORK));
        }
        Ok(value)
    })
}

fn send(value: &Inet, is_cidr: bool) -> Vec<u8> {
    let bytes = value.bytes();
    let head = [value.family(), value.bits, u8::from(is_cidr), bytes.len() as u8];
    [&head, bytes].concat()
}

/// The bits of a mask, where -1 is all of them.
fn mask_length(value: &Inet, bits: i32) -> SqlResult<u8> {
    if bits == -1 {
        return Ok(value.max_bits());
    }
    u8::try_from(bits)
        .ok()
        .filter(|bits| *bits <= value.max_bits())
        .ok_or_else(|| bad_parameter(format!("invalid mask length: {bits}")))
}

fn combine(a: Inet, b: Inet, name: &str, join: impl Fn(u8, u8) -> u8) -> SqlResult<Inet> {
    if a.is_v6 != b.is_v6 {
        return Err(bad_parameter(format!("cannot {name} inet values of different sizes")));
    }
    Ok(a.map(|at, byte| join(byte, b.address[at])).with_bits(a.bits.max(b.bits)))
}

#[cold]
fn bad_result() -> SqlError {
    SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "result is out of range")
}

/// The address as a number.
fn number(value: &Inet) -> u128 {
    value.bytes().iter().fold(0, |all, byte| all << 8 | u128::from(*byte))
}

fn add(value: Inet, distance: i64) -> SqlResult<Inet> {
    let sum = number(&value).checked_add_signed(distance.into()).ok_or_else(bad_result)?;
    let mut out = value;
    if value.is_v6 {
        out.address = sum.to_be_bytes();
    } else {
        let sum = u32::try_from(sum).map_err(|_| bad_result())?;
        out.address[..4].copy_from_slice(&sum.to_be_bytes());
    }
    Ok(out)
}

fn subtract(a: Inet, b: Inet) -> SqlResult<i64> {
    if a.is_v6 != b.is_v6 {
        return Err(bad_parameter("cannot subtract inet values of different sizes"));
    }
    // The distance between the ends of version 6 goes round, as in the reference.
    let distance = number(&a).wrapping_sub(number(&b)) as i128;
    i64::try_from(distance).map_err(|_| bad_result())
}

fn merge(a: Inet, b: Inet) -> SqlResult<Inet> {
    if a.is_v6 != b.is_v6 {
        return Err(bad_parameter("cannot merge addresses from different families"));
    }
    Ok(a.with_bits(a.common_bits(&b, a.bits.min(b.bits))).network())
}

/// One end of the connection of the session, if it is over a network.
fn end<T: Into<Datum>>(
    s: &mut Session,
    which: fn(&Connection) -> Option<(Inet, u16)>,
    part: fn((Inet, u16)) -> T,
) -> Ret {
    Ok(which(s.slot::<Connection>()).map(|end| part(end).into()))
}

pub(crate) fn register(table: &mut FnTable) {
    table.add(&compare!(
        Inet,
        cmp,
        ["network_eq", "network_ne", "network_lt", "network_le", "network_gt", "network_ge"]
    ));
    table.add(&[
        ("inet_in", soft!(|t: &str| parse(t, false))),
        ("cidr_in", soft!(|t: &str| parse(t, true))),
        ("inet_out", f!(|v: Inet| to_text(&v, false))),
        ("cidr_out", f!(|v: Inet| to_text(&v, true))),
        ("inet_recv", f!(|m: &[u8]| receive(m, false)?)),
        ("cidr_recv", f!(|m: &[u8]| receive(m, true)?)),
        ("inet_send", f!(|v: Inet| send(&v, false))),
        ("cidr_send", f!(|v: Inet| send(&v, true))),
        ("inet_to_cidr", f!(|v: Inet| v.network())),
        ("inet_set_masklen", f!(|v: Inet, bits: i32| v.with_bits(mask_length(&v, bits)?))),
        (
            "cidr_set_masklen",
            f!(|v: Inet, bits: i32| v.with_bits(mask_length(&v, bits)?).network()),
        ),
        ("network_cmp", f!(|a: Inet, b: Inet| cmp(a, b) as i32)),
        ("network_smaller", f!(|a: Inet, b: Inet| if cmp(a, b).is_lt() { a } else { b })),
        ("network_larger", f!(|a: Inet, b: Inet| if cmp(a, b).is_gt() { a } else { b })),
        ("hashinet", f!(|v: &[u8]| hash_bytes(v) as i32)),
        ("hashinetextended", f!(|v: &[u8], seed: i64| hash_bytes_extended(v, seed as u64) as i64)),
        ("network_sub", f!(|a: Inet, b: Inet| a.bits > b.bits && b.contains(&a))),
        ("network_subeq", f!(|a: Inet, b: Inet| b.contains(&a))),
        ("network_sup", f!(|a: Inet, b: Inet| a.bits < b.bits && a.contains(&b))),
        ("network_supeq", f!(|a: Inet, b: Inet| a.contains(&b))),
        ("network_overlap", f!(|a: Inet, b: Inet| a.contains(&b) || b.contains(&a))),
        ("network_host", f!(|v: Inet| text::host(&v))),
        ("network_show", f!(|v: Inet| to_text(&v, true))),
        ("inet_abbrev", f!(|v: Inet| to_text(&v, false))),
        ("cidr_abbrev", f!(|v: Inet| text::short(&v))),
        ("network_masklen", f!(|v: Inet| i32::from(v.bits))),
        ("network_family", f!(|v: Inet| if v.is_v6 { 6 } else { 4 })),
        ("network_broadcast", f!(|v: Inet| v.broadcast())),
        ("network_network", f!(|v: Inet| v.network())),
        ("network_netmask", f!(|v: Inet| v.map(|at, _| !v.host_mask(at)).with_bits(v.max_bits()))),
        ("network_hostmask", f!(|v: Inet| v.map(|at, _| v.host_mask(at)).with_bits(v.max_bits()))),
        ("inet_same_family", f!(|a: Inet, b: Inet| a.is_v6 == b.is_v6)),
        ("inet_merge", f!(|a: Inet, b: Inet| merge(a, b)?)),
        ("inetnot", f!(|v: Inet| v.map(|_, byte| !byte))),
        ("inetand", f!(|a: Inet, b: Inet| combine(a, b, "AND", |a, b| a & b)?)),
        ("inetor", f!(|a: Inet, b: Inet| combine(a, b, "OR", |a, b| a | b)?)),
        ("inetpl", f!(|v: Inet, n: i64| add(v, n)?)),
        ("inetmi_int8", f!(|v: Inet, n: i64| add(v, n.wrapping_neg())?)),
        ("inetmi", f!(|a: Inet, b: Inet| subtract(a, b)?)),
        ("inet_client_addr", |s, _| end(s, |c| c.client, |end| end.0)),
        ("inet_client_port", |s, _| end(s, |c| c.client, |end| i32::from(end.1))),
        ("inet_server_addr", |s, _| end(s, |c| c.server, |end| end.0)),
        ("inet_server_port", |s, _| end(s, |c| c.server, |end| i32::from(end.1))),
    ]);
}

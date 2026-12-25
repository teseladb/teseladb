//! The encodings of the scalar types held as bytes. Each one reads the internal layout of its type.

use teseladb_keys::rel::order::{put_bytes, put_int, put_uint, take_int, take_uint};
use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::{Datum, Oid, SqlResult};

use super::{Codec, corrupted};

const MICROS_PER_DAY: i128 = 86_400_000_000;
const MICROS_PER_SECOND: i64 = 1_000_000;

/// A text without the spaces at its end.
pub fn trimmed(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().rposition(|b| *b != b' ').map_or(0, |i| i + 1);
    &bytes[..end]
}

/// The classes of a `numeric`, in order.
pub mod class {
    pub const MINUS_INFINITY: u8 = 0;
    pub const NEGATIVE: u8 = 1;
    pub const ZERO: u8 = 2;
    pub const POSITIVE: u8 = 3;
    pub const INFINITY: u8 = 4;
    pub const NAN: u8 = 5;
}

/// `numeric`: its class, its weight and its digits in base 10000. The scale is not part of the value.
pub fn put_numeric(bytes: &[u8], out: &mut Vec<u8>) -> SqlResult<()> {
    let mut r = ByteReader::new(bytes);
    let header = r.u16()?;
    let (negative, weight) = match header & 0xC000 {
        0xC000 => {
            out.push(match header & 0xF000 {
                0xD000 => class::INFINITY,
                0xF000 => class::MINUS_INFINITY,
                _ => class::NAN,
            });
            return Ok(());
        }
        0x8000 => {
            let weight = i64::from(header & 0x3F) - if header & 0x40 != 0 { 64 } else { 0 };
            (header & 0x2000 != 0, weight)
        }
        sign => (sign == 0x4000, i64::from(r.i16()?)),
    };
    let digits: Vec<u16> =
        r.rest().as_chunks::<2>().0.iter().map(|d| u16::from_le_bytes(*d)).collect();
    let Some(first) = digits.iter().position(|d| *d != 0) else {
        out.push(class::ZERO);
        return Ok(());
    };
    let last = digits.iter().rposition(|d| *d != 0).unwrap_or(first);
    out.push(if negative { class::NEGATIVE } else { class::POSITIVE });
    let from = out.len();
    put_int(weight - first as i64, out);
    // A digit is above 0, so that the end is below any digit.
    digits[first..=last].iter().for_each(|d| out.extend_from_slice(&(d + 1).to_be_bytes()));
    out.extend_from_slice(&[0, 0]);
    if negative {
        out[from..].iter_mut().for_each(|b| *b = !*b);
    }
    Ok(())
}

/// `interval`, as the microseconds it takes with months of 30 days.
pub fn put_interval(bytes: &[u8], out: &mut Vec<u8>) -> SqlResult<()> {
    let mut r = ByteReader::new(bytes);
    let (time, day, month) = (r.i64()?, r.i32()?, r.i32()?);
    let days = i128::from(month) * 30 + i128::from(day);
    let span = days * MICROS_PER_DAY + i128::from(time);
    out.extend_from_slice(&(span as u128 ^ 1 << 127).to_be_bytes());
    Ok(())
}

/// `time with time zone`: the moment in UTC and the zone, which breaks the ties.
pub fn put_timetz(bytes: &[u8], out: &mut Vec<u8>) -> SqlResult<()> {
    let mut r = ByteReader::new(bytes);
    let (time, zone) = (r.i64()?, r.i32()?);
    put_int(time.wrapping_add(i64::from(zone) * MICROS_PER_SECOND), out);
    put_int(i64::from(zone), out);
    Ok(())
}

/// `inet` and `cidr`: the family, the network, the length of its mask and the whole address.
pub fn put_network(bytes: &[u8], out: &mut Vec<u8>) -> SqlResult<()> {
    let [family, bits, address @ ..] = bytes else { return Err(corrupted("an address")) };
    out.push(*family);
    for (i, byte) in address.iter().enumerate() {
        let kept = usize::from(*bits).saturating_sub(i * 8).min(8);
        out.push(byte & !(0xFFu16 >> kept) as u8);
    }
    out.push(*bits);
    out.extend_from_slice(address);
    Ok(())
}

/// `bit` and `varbit`: the bits and how many there are.
pub fn put_bits(bytes: &[u8], out: &mut Vec<u8>) -> SqlResult<()> {
    let mut r = ByteReader::new(bytes);
    let length = r.i32()?;
    put_bytes(r.rest(), out);
    put_int(i64::from(length), out);
    Ok(())
}

/// `tid`: the block, whose two halves are apart, and the place in it.
pub fn put_tid(bytes: &[u8], out: &mut Vec<u8>) -> SqlResult<()> {
    let (block, place) = tid(bytes)?;
    put_uint(u64::from(block), out);
    put_uint(u64::from(place), out);
    Ok(())
}

/// A `tid` taken apart.
pub fn tid(bytes: &[u8]) -> SqlResult<(u32, u16)> {
    let mut r = ByteReader::new(bytes);
    let (high, low, place) = (r.u16()?, r.u16()?, r.u16()?);
    Ok((u32::from(high) << 16 | u32::from(low), place))
}

/// A `tid`.
pub fn tid_datum((block, place): (u32, u16)) -> Datum {
    let halves = [(block >> 16) as u16, block as u16, place];
    Datum::from(halves.iter().flat_map(|h| h.to_le_bytes()).collect::<Vec<u8>>())
}

/// Reads back the values that are not numbers nor texts.
pub fn take(codec: &Codec, bytes: &mut &[u8]) -> SqlResult<Datum> {
    let cut = || corrupted("a key");
    Ok(match codec {
        Codec::TimeTz => {
            let (moment, zone) =
                (take_int(bytes).ok_or_else(cut)?, take_int(bytes).ok_or_else(cut)?);
            let time = moment.wrapping_sub(zone * MICROS_PER_SECOND);
            let mut out = time.to_le_bytes().to_vec();
            out.extend_from_slice(&(zone as i32).to_le_bytes());
            Datum::from(out)
        }
        Codec::Tid => {
            let (block, place) =
                (take_uint(bytes).ok_or_else(cut)?, take_uint(bytes).ok_or_else(cut)?);
            tid_datum((block as u32, place as u16))
        }
        Codec::Enum => {
            let (value, rest) = bytes.split_at_checked(12).ok_or_else(cut)?;
            *bytes = rest;
            Datum::Oid(Oid(u32::from_be_bytes([value[8], value[9], value[10], value[11]])))
        }
        Codec::Raw(length) => {
            let (value, rest) = bytes.split_at_checked(usize::from(*length)).ok_or_else(cut)?;
            *bytes = rest;
            Datum::bytes(value)
        }
        _ => return Err(cut()),
    })
}

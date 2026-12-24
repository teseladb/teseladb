//! Translated from utils/adt/inet_net_pton.c, utils/adt/inet_cidr_ntop.c and port/inet_net_ntop.c of the reference (see
//! NOTICE): the text of the addresses.

use std::fmt::Write;

use super::Inet;

/// The text left, whose end reads as a zero.
struct Text<'a>(&'a [u8]);

impl Text<'_> {
    fn peek(&self) -> u8 {
        self.0.first().copied().unwrap_or(0)
    }

    fn next(&mut self) -> u8 {
        let byte = self.peek();
        self.0 = self.0.get(1..).unwrap_or_default();
        byte
    }

    /// The bits of the mask, which end the text. A number that is too large goes round.
    fn mask(&mut self) -> Option<i32> {
        let mut bits = 0i32;
        while self.peek().is_ascii_digit() {
            bits = bits.wrapping_mul(10).wrapping_add(i32::from(self.next() - b'0'));
        }
        (self.0.is_empty() && bits <= 32).then_some(bits)
    }
}

/// The bytes read of an address of version 4.
#[derive(Default)]
struct Bytes {
    bytes: [u8; 4],
    length: usize,
}

impl Bytes {
    fn push(&mut self, byte: u8) -> Option<()> {
        *self.bytes.get_mut(self.length)? = byte;
        self.length += 1;
        Some(())
    }

    fn give(&self, bits: i32) -> Option<Inet> {
        let bits = u8::try_from(bits).ok().filter(|bits| *bits <= 32)?;
        let mut address = [0; 16];
        address[..4].copy_from_slice(&self.bytes);
        Some(Inet { is_v6: false, bits, address })
    }
}

/// A number of up to 255 whose first digit was read, and the character after it.
fn octet(first: u8, text: &mut Text<'_>) -> Option<(u8, u8)> {
    let (mut value, mut next) = (0u32, first);
    while next.is_ascii_digit() {
        value = value * 10 + u32::from(next - b'0');
        if value > 255 {
            return None;
        }
        next = text.next();
    }
    Some((value as u8, next))
}

/// The mask after a slash, or -1 without it.
fn mask_after(next: u8, text: &mut Text<'_>, bytes: &Bytes) -> Option<i32> {
    match next {
        b'/' if text.peek().is_ascii_digit() && bytes.length > 0 => text.mask(),
        0 => Some(-1),
        _ => None,
    }
}

/// An address of version 4 of `inet`.
pub fn parse_v4(text: &str) -> Option<Inet> {
    let mut text = Text(text.as_bytes());
    let mut bytes = Bytes::default();
    let mut next = text.next();
    while next.is_ascii_digit() {
        let (byte, after) = octet(next, &mut text)?;
        bytes.push(byte)?;
        next = after;
        if matches!(next, 0 | b'/') {
            break;
        }
        if next != b'.' {
            return None;
        }
        next = text.next();
    }
    let mut bits = mask_after(next, &mut text, &bytes)?;
    if bits == -1 {
        if bytes.length != 4 {
            return None;
        }
        bits = 32;
    }
    if bytes.length == 0 || bits / 8 > bytes.length as i32 {
        return None;
    }
    bytes.give(bits)
}

/// The pairs of digits of an address in base 16, and the character after them.
fn hex_bytes(text: &mut Text<'_>, bytes: &mut Bytes) -> Option<u8> {
    let mut high = None;
    loop {
        let next = text.next();
        let Some(digit) = char::from(next).to_digit(16) else {
            if let Some(high) = high {
                bytes.push(high << 4)?;
            }
            return Some(next);
        };
        let digit = digit as u8;
        high = match high {
            None => Some(digit),
            Some(high) => {
                bytes.push(high << 4 | digit)?;
                None
            }
        };
    }
}

/// The bits of the class of an address, or of the bytes that were given if they are more.
fn class_bits(bytes: &Bytes) -> i32 {
    let first = bytes.bytes[0];
    let bits = match first {
        240.. => 32,
        224.. => 8,
        192.. => 24,
        128.. => 16,
        _ => 8,
    };
    match bits.max(bytes.length as i32 * 8) {
        8 if first == 224 => 4,
        bits => bits,
    }
}

/// An address of version 4 of `cidr`.
pub fn parse_cidr_v4(text: &str) -> Option<Inet> {
    let mut text = Text(text.as_bytes());
    let mut bytes = Bytes::default();
    let mut next = text.next();
    let is_hex = |b: Option<&u8>| b.is_some_and(u8::is_ascii_hexdigit);
    if next == b'0' && matches!(text.peek(), b'x' | b'X') && is_hex(text.0.get(1)) {
        text.next();
        next = hex_bytes(&mut text, &mut bytes)?;
    } else {
        loop {
            if !next.is_ascii_digit() {
                return None;
            }
            let (byte, after) = octet(next, &mut text)?;
            bytes.push(byte)?;
            next = after;
            if matches!(next, 0 | b'/') {
                break;
            }
            if next != b'.' {
                return None;
            }
            next = text.next();
        }
    }
    let mut bits = mask_after(next, &mut text, &bytes)?;
    if bytes.length == 0 {
        return None;
    }
    if bits == -1 {
        bits = class_bits(&bytes);
    }
    bytes.give(bits)
}

/// A number without zeros before it.
fn number(text: &[u8], limit: u32) -> Option<u32> {
    if text.len() > 1 && text[0] == b'0' || text.is_empty() {
        return None;
    }
    text.iter().try_fold(0, |value, b| {
        let digit = char::from(*b).to_digit(10)?;
        Some(value * 10 + digit).filter(|v| *v <= limit)
    })
}

/// The last four bytes of an address of version 6 in the shape of version 4, and its mask. A part can be empty but for the
/// last one, and there can be fewer than four.
fn parse_tail(text: &[u8]) -> Option<([u8; 4], Option<u32>)> {
    let (text, mask) = match text.iter().position(|b| *b == b'/') {
        Some(at) => (&text[..at], Some(number(&text[at + 1..], 128)?)),
        None if text.last() == Some(&b'.') => return None,
        None => (text, None),
    };
    let mut bytes = Bytes::default();
    for part in text.split(|b| *b == b'.') {
        bytes.push(if part.is_empty() { 0 } else { number(part, 255)? as u8 })?;
    }
    Some((bytes.bytes, mask))
}

/// An address of version 6.
pub fn parse_v6(text: &str) -> Option<Inet> {
    let mut text = Text(text.as_bytes());
    if text.peek() == b':' {
        text.next();
        if text.peek() != b':' {
            return None;
        }
    }
    let (mut address, mut at) = ([0u8; 16], 0);
    let (mut gap, mut bits) = (None, None);
    let (mut value, mut digits) = (0u16, 0);
    let mut token = text.0;
    while !text.0.is_empty() {
        let next = text.next();
        if let Some(digit) = char::from(next).to_digit(16) {
            value = value << 4 | digit as u16;
            digits += 1;
            if digits > 4 {
                return None;
            }
        } else if next == b':' {
            token = text.0;
            if digits == 0 {
                if gap.replace(at).is_some() {
                    return None;
                }
                continue;
            }
            if text.0.is_empty() {
                return None;
            }
            address.get_mut(at..at + 2)?.copy_from_slice(&value.to_be_bytes());
            at += 2;
            (value, digits) = (0, 0);
        } else if next == b'.' {
            let place = address.get_mut(at..at + 4)?;
            let (bytes, mask) = parse_tail(token)?;
            place.copy_from_slice(&bytes);
            (at, digits, bits) = (at + 4, 0, mask);
            break;
        } else if next == b'/' {
            bits = Some(number(text.0, 128)?);
            break;
        } else {
            return None;
        }
    }
    if digits > 0 {
        address.get_mut(at..at + 2)?.copy_from_slice(&value.to_be_bytes());
        at += 2;
    }
    if let Some(gap) = gap {
        if at == 16 {
            return None;
        }
        address.copy_within(gap..at, 16 - (at - gap));
        address[gap..16 - (at - gap)].fill(0);
    } else if at != 16 {
        return None;
    }
    Some(Inet { is_v6: true, bits: bits.unwrap_or(128) as u8, address })
}

/// Bytes in base 10 with points between them.
fn decimal(bytes: &[u8]) -> String {
    bytes.iter().map(u8::to_string).collect::<Vec<_>>().join(".")
}

fn word(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at * 2], bytes[at * 2 + 1]])
}

/// Where the longest run of zeros is, if it has two words at least.
fn longest_gap(address: &[u8; 16]) -> (usize, usize) {
    let (mut best, mut start) = ((0, 0), 0);
    for at in 0..8 {
        if word(address, at) != 0 {
            start = at + 1;
        } else if at + 1 - start > best.1 {
            best = (start, at + 1 - start);
        }
    }
    if best.1 < 2 { (0, 0) } else { best }
}

/// The text of an address, without its mask.
pub fn host(value: &Inet) -> String {
    if !value.is_v6 {
        return decimal(value.bytes());
    }
    let address = &value.address;
    let (start, length) = longest_gap(address);
    let mut out = String::new();
    for at in 0..8 {
        if (start..start + length).contains(&at) {
            if at == start {
                out.push(':');
            }
            continue;
        }
        if at != 0 {
            out.push(':');
        }
        let is_v4 = match length {
            6 => true,
            7 => word(address, 7) != 1,
            5 => word(address, 5) == 0xffff,
            _ => false,
        };
        if at == 6 && start == 0 && is_v4 {
            out.push_str(&decimal(&address[12..]));
            break;
        }
        // A `String` does not fail.
        let _ = write!(out, "{:x}", word(address, at));
    }
    if length > 0 && start + length == 8 {
        out.push(':');
    }
    out
}

/// The text of a network without the bytes past its mask.
pub fn short(value: &Inet) -> String {
    let network = value.network();
    let bits = usize::from(value.bits);
    let text = match (value.is_v6, bits) {
        (true, 0) => "::".into(),
        (true, _) => short_v6(&network.address, bits),
        (false, 0) => "0".into(),
        (false, _) => decimal(&network.address[..bits.div_ceil(8)]),
    };
    format!("{text}/{bits}")
}

/// Where the zeros to leave out are. A run that is not longer than the last one adds to the next one, as in the reference.
fn short_gap(address: &[u8; 16], words: usize) -> (usize, usize) {
    let (mut best, mut run) = ((0, 0), (0, 0));
    for at in 0..words {
        if word(address, at) == 0 {
            if run.1 == 0 {
                run.0 = at;
            }
            run.1 += 1;
        } else if run.1 > best.1 {
            (best, run.1) = (run, 0);
        }
    }
    if run.1 > best.1 { run } else { best }
}

fn short_v6(address: &[u8; 16], bits: usize) -> String {
    let words = bits.div_ceil(16).max(2);
    let (start, length) = short_gap(address, words);
    let is_v4 = length != words
        && start == 0
        && match length {
            6 => true,
            5 => word(address, 5) == 0xffff,
            7 => address[14] != 0 && address[15] != 1,
            _ => false,
        };
    let mut out = String::new();
    // The bytes are read one after another, so a word in the shape of version 4 that is cut leaves the next one behind.
    let mut at = 0;
    for part in 0..words {
        if (start..start + length).contains(&part) {
            if part == start {
                out.push(':');
            }
            if part == words - 1 {
                out.push(':');
            }
            at += 2;
        } else if is_v4 && part > 5 {
            out.push(if part == 6 { ':' } else { '.' });
            out.push_str(&address[at].to_string());
            at += 1;
            if part != 7 || bits > 120 {
                out.push('.');
                out.push_str(&address[at].to_string());
                at += 1;
            }
        } else {
            if !out.is_empty() {
                out.push(':');
            }
            // A `String` does not fail.
            let _ = write!(out, "{:x}", u16::from_be_bytes([address[at], address[at + 1]]));
            at += 2;
        }
    }
    out
}

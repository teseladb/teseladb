//! Messages as text. Translated from contrib/pgcrypto/pgp-armor.c of the reference (see NOTICE).

use super::super::error::{Px, PxResult};

const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
/// The bytes of a line.
const LINE: usize = 57;
const START: &[u8] = b"-----BEGIN";
const END: &[u8] = b"-----END";

fn encode(out: &mut Vec<u8>, bytes: &[u8]) {
    for three in bytes.chunks(3) {
        let at = |i: usize| three.get(i).map_or(0, |b| u32::from(*b));
        let value = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            let digit = DIGITS[(value >> (18 - 6 * i) & 0x3f) as usize];
            out.push(if i <= three.len() { digit } else { b'=' });
        }
    }
}

fn decode(text: &[u8]) -> PxResult<Vec<u8>> {
    let (mut out, mut value, mut digits) = (Vec::new(), 0u32, 0);
    // How many bytes the last group has, from the first sign of its end.
    let mut last = None;
    for b in text {
        let digit = match b {
            b'=' => {
                if last.is_none() {
                    last = Some(if digits == 2 || digits == 3 { digits - 1 } else { 0 })
                        .filter(|n| *n > 0);
                    last.ok_or(Px::CorruptArmor)?;
                }
                0
            }
            b' ' | b'\t' | b'\n' | b'\r' => continue,
            b => DIGITS.iter().position(|d| d == b).ok_or(Px::CorruptArmor)?,
        };
        value = value << 6 | digit as u32;
        digits += 1;
        if digits == 4 {
            out.extend(&value.to_be_bytes()[1..=last.unwrap_or(3)]);
            (value, digits) = (0, 0);
        }
    }
    if digits == 0 { Ok(out) } else { Err(Px::CorruptArmor) }
}

/// The check of the format: a remainder of 24 bits.
fn check(data: &[u8]) -> [u8; 3] {
    const FIRST: u32 = 0x00b7_04ce;
    const DIVISOR: u32 = 0x0186_4cfb;
    let sum = data.iter().fold(FIRST, |sum, b| {
        (0..8).fold(sum ^ u32::from(*b) << 16, |sum, _| {
            let next = sum << 1;
            if next & 0x0100_0000 == 0 { next } else { next ^ DIVISOR }
        })
    });
    let [_, a, b, c] = sum.to_be_bytes();
    [a, b, c]
}

/// The data as text, with some headers.
pub(super) fn armor(data: &[u8], headers: &[(String, String)]) -> Vec<u8> {
    let mut out = b"-----BEGIN PGP MESSAGE-----\n".to_vec();
    headers.iter().for_each(|(key, value)| out.extend(format!("{key}: {value}\n").bytes()));
    out.push(b'\n');
    for line in data.chunks(LINE) {
        encode(&mut out, line);
        out.push(b'\n');
    }
    out.push(b'=');
    encode(&mut out, &check(data));
    out.extend(b"\n-----END PGP MESSAGE-----\n");
    out
}

/// Where the line starts and where the next one does, of the first one that starts by a mark.
fn find_line(text: &[u8], from: usize, mark: &[u8]) -> PxResult<(usize, usize)> {
    let mut at = from;
    let start = loop {
        let found = text[at..].windows(mark.len()).position(|w| w == mark);
        let found = at + found.ok_or(Px::CorruptArmor)?;
        if found == from || text[found - 1] == b'\n' {
            break found;
        }
        at = found + mark.len();
    };
    // Anything can follow in the line, up to the other dashes.
    let mut at = start + mark.len();
    while let Some(b) = text.get(at).filter(|b| **b != b'-') {
        if *b < b' ' {
            return Err(Px::CorruptArmor);
        }
        at += 1;
    }
    if !text[at..].starts_with(b"-----") {
        return Err(Px::CorruptArmor);
    }
    at += 5;
    let end = match &text[at..] {
        [] => 0,
        [b'\r', b'\n', ..] => 2,
        [b'\r' | b'\n', ..] => 1,
        _ => return Err(Px::CorruptArmor),
    };
    Ok((start, at + end))
}

/// Where the headers start, where they end and where the data does.
fn find_parts(text: &[u8]) -> PxResult<[usize; 3]> {
    let (_, headers) = find_line(text, 0, START)?;
    let (end, _) = find_line(text, headers, END)?;
    let mut data = headers;
    while data < end && !matches!(text[data], b'\n' | b'\r') {
        let line = text[data..end].iter().position(|b| *b == b'\n');
        data += line.ok_or(Px::CorruptArmor)? + 1;
    }
    Ok([headers, data, end])
}

/// The data of a text.
pub(super) fn dearmor(text: &[u8]) -> PxResult<Vec<u8>> {
    let [_, start, end] = find_parts(text)?;
    let sum = start + text[start..end].iter().rposition(|b| *b == b'=').ok_or(Px::CorruptArmor)?;
    let expected = decode(text.get(sum + 1..sum + 5).ok_or(Px::CorruptArmor)?)?;
    // The end of the line before the sum is not looked at.
    let data = decode(text.get(start..sum.wrapping_sub(1)).ok_or(Px::CorruptArmor)?)?;
    if check(&data) == expected[..] { Ok(data) } else { Err(Px::CorruptArmor) }
}

/// The headers of a text.
pub(super) fn headers(text: &[u8]) -> PxResult<Vec<(Vec<u8>, Vec<u8>)>> {
    let [start, end, _] = find_parts(text)?;
    let lines = text[start..end].split_inclusive(|b| *b == b'\n');
    let header = |line: &[u8]| {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let colon = line.windows(2).position(|w| w == b": ").ok_or(Px::CorruptArmor)?;
        Ok((line[..colon].to_vec(), line[colon + 2..].to_vec()))
    };
    lines.map(header).collect()
}

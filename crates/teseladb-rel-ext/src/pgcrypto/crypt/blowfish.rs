//! Passwords by Blowfish. Translated from contrib/pgcrypto/crypt-blowfish.c of the reference (see NOTICE).

use teseladb_rel_core::{Session, SqlResult};

use super::super::blowfish::{Blowfish, Subkeys};
use super::invalid_salt;

const DIGITS: &[u8; 64] = b"./ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
/// What is encrypted by the state that the password makes.
const TEXT: &[u8; 24] = b"OrpheanBeholderScryDoubt";
/// Where the salt starts and where it ends.
const SALT: std::ops::Range<usize> = 7..29;

/// Writes bytes in digits of six bits, the highest first.
pub(super) fn encode(out: &mut Vec<u8>, bytes: &[u8]) {
    for three in bytes.chunks(3) {
        let at = |i: usize| three.get(i).map_or(0, |b| u32::from(*b));
        let value = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..=three.len() {
            out.push(DIGITS[(value >> (18 - 6 * i) & 0x3f) as usize]);
        }
    }
}

fn digit(b: u8) -> Option<u32> {
    DIGITS.iter().position(|d| *d == b).map(|i| i as u32)
}

/// Reads the sixteen bytes of a salt.
fn decode(text: &[u8]) -> Option<[u32; 4]> {
    let mut bytes = Vec::new();
    for four in text.chunks(4) {
        let mut value = 0;
        for i in 0..4 {
            value = value << 6 | four.get(i).map_or(Some(0), |b| digit(*b))?;
        }
        bytes.extend(&value.to_be_bytes()[1..]);
    }
    let words = bytes.as_chunks::<4>().0.get(..4)?;
    Some(std::array::from_fn(|i| u32::from_be_bytes(words[i])))
}

/// The password with the zero that ends it, over and over. The forms marked with an x were made by a library that took
/// each byte as a number with a sign.
fn expand(password: &[u8], signed: bool) -> Subkeys {
    let mut bytes = password.iter().copied().chain([0]).cycle();
    let mut word = || {
        (0..4).fold(0, |w: u32, _| {
            let b = bytes.next().unwrap_or(0);
            let b = if signed { i32::from(b.cast_signed()).cast_unsigned() } else { b.into() };
            w << 8 | b
        })
    };
    std::array::from_fn(|_| word())
}

pub(super) fn crypt(s: &mut Session, password: &[u8], setting: &[u8]) -> SqlResult<Vec<u8>> {
    let whole = setting.get(..SALT.end).ok_or_else(invalid_salt)?;
    let cost = match (whole[4], whole[5], whole[6]) {
        (tens @ b'0'..=b'3', ones @ b'0'..=b'9', b'$') => (tens - b'0') * 10 + (ones - b'0'),
        _ => return Err(invalid_salt()),
    };
    let salt = decode(&whole[SALT]).filter(|_| (4..=31).contains(&cost));
    let salt = salt.ok_or_else(invalid_salt)?;

    let key = expand(password, whole[2] == b'x');
    let salted: Subkeys = std::array::from_fn(|i| salt[i % 4]);
    let mut state = Blowfish::initial();
    state.mix(&key);
    state.expand(salt);
    for _ in 0..1u32 << cost {
        s.check()?;
        state.mix(&key);
        state.expand([0; 4]);
        state.mix(&salted);
        state.expand([0; 4]);
    }

    let mut made = Vec::new();
    for [l, r] in TEXT.as_chunks::<4>().0.as_chunks::<2>().0 {
        let start = (u32::from_be_bytes(*l), u32::from_be_bytes(*r));
        let (l, r) = (0..64).fold(start, |(l, r), _| state.encrypt(l, r));
        made.extend(l.to_be_bytes());
        made.extend(r.to_be_bytes());
    }
    let mut out = whole[..SALT.end - 1].to_vec();
    // Only two bits of the last digit of the salt are used.
    let last = digit(whole[SALT.end - 1]).unwrap_or(0) & 0x30;
    out.push(DIGITS[last as usize]);
    // The first library forgot the last byte, and so do all since.
    encode(&mut out, &made[..23]);
    Ok(out)
}

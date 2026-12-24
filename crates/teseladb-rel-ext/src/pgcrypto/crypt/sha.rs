//! Passwords by SHA-256 and SHA-512. Translated from contrib/pgcrypto/crypt-sha.c of the reference (see NOTICE).

use teseladb_rel_core::error::Severity;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};

use super::super::digest::{Algorithm, Md};
use super::super::number::read_number;
use super::{DIGITS, write64};

/// The rounds of a salt that does not say them.
pub(super) const ROUNDS: i32 = 5000;
pub(super) const MIN_ROUNDS: i32 = 1000;
pub(super) const MAX_ROUNDS: i32 = 999_999_999;
const MAX_SALT: usize = 16;
const ROUNDS_MARK: &[u8] = b"rounds=";

/// The rounds that a salt says, within what they can be, and the salt after them.
fn read_rounds<'a>(s: &mut Session, text: &'a [u8]) -> SqlResult<(i32, &'a [u8])> {
    let (rounds, rest) = read_number(text);
    let Some(rest) = rest.strip_prefix(b"$") else {
        return Err(SqlError::new(states::SYNTAX_ERROR, "could not parse salt options"));
    };
    let (said, limit) = if rounds > MAX_ROUNDS {
        ("exceeds maximum supported value", MAX_ROUNDS)
    } else if rounds < MIN_ROUNDS {
        ("is below supported value", MIN_ROUNDS)
    } else {
        return Ok((rounds, rest));
    };
    s.notice(SqlError::message(
        Severity::Notice,
        states::NUMERIC_VALUE_OUT_OF_RANGE,
        format!("rounds={rounds} {said} ({limit}), using {limit} instead"),
    ));
    Ok((limit, rest))
}

/// The salt itself: what there is before the next mark, which has to be made of digits.
fn read_salt(text: &[u8]) -> SqlResult<Vec<u8>> {
    let has = |part: &[u8]| text.windows(part.len()).any(|w| w == part);
    if has(b"$5$") || has(b"$6$") {
        return Err(SqlError::internal("bogus magic byte found in salt string"));
    }
    if has(ROUNDS_MARK) {
        return Err(SqlError::internal("invalid rounds option specified in salt string"));
    }
    let mut salt = Vec::new();
    for (i, b) in text.iter().enumerate().take(MAX_SALT) {
        if *b == b'$' {
            if !salt.is_empty() {
                break;
            }
        } else if DIGITS.contains(b) {
            salt.push(*b);
        } else {
            let rest = String::from_utf8_lossy(&text[i..]);
            let wrong: String = rest.chars().take(1).collect();
            let message = format!("invalid character in salt string: \"{wrong}\"");
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
        }
    }
    Ok(salt)
}

/// The password with a salt that has lost its mark and may go on with a password already kept.
pub(super) fn crypt(
    s: &mut Session,
    algorithm: Algorithm,
    password: &[u8],
    text: &[u8],
) -> SqlResult<Vec<u8>> {
    let long = algorithm == Algorithm::Sha512;
    let mut out = if long { b"$6$" } else { b"$5$" }.to_vec();
    let (rounds, text) = match text.strip_prefix(ROUNDS_MARK) {
        Some(number) => {
            let (rounds, text) = read_rounds(s, number)?;
            out.extend(format!("rounds={rounds}$").bytes());
            (rounds, text)
        }
        None => (ROUNDS, text),
    };
    let salt = read_salt(text)?;
    out.extend(&salt);
    out.push(b'$');
    // All the digests but the first take as many bytes of the text as the salt has, although it may start by a mark.
    let raw = &text[..salt.len()];
    let made = mix(s, algorithm, rounds, password, &salt, raw)?;
    let digits = |a: usize, b: usize, c: usize| u32::from_be_bytes([0, made[a], made[b], made[c]]);
    if long {
        let (mut a, mut b, mut c) = (0, 21, 42);
        for _ in 0..21 {
            write64(&mut out, digits(a, b, c), 4);
            (a, b, c) = (b + 1, c + 1, a + 1);
        }
        write64(&mut out, u32::from(made[63]), 2);
    } else {
        let (mut a, mut b, mut c) = (0, 10, 20);
        for _ in 0..10 {
            write64(&mut out, digits(a, b, c), 4);
            (a, b, c) = (c + 1, a + 1, b + 1);
        }
        write64(&mut out, u32::from_be_bytes([0, 0, made[31], made[30]]), 3);
    }
    Ok(out)
}

fn mix(
    s: &mut Session,
    algorithm: Algorithm,
    rounds: i32,
    password: &[u8],
    salt: &[u8],
    raw: &[u8],
) -> SqlResult<Vec<u8>> {
    let digest = |parts: &[&[u8]]| algorithm.digest_parts(parts).as_ref().to_vec();
    let stretch = |made: &[u8], size| made.iter().copied().cycle().take(size).collect::<Vec<u8>>();

    let other = digest(&[password, raw, password]);
    let mut first = Md::new(algorithm);
    first.update(password);
    first.update(salt);
    first.update(&stretch(&other, password.len()));
    let mut bits = password.len();
    while bits > 0 {
        first.update(if bits & 1 == 1 { &other } else { password });
        bits >>= 1;
    }
    let mut made = first.finish().as_ref().to_vec();

    let mut many = Md::new(algorithm);
    password.iter().for_each(|_| many.update(password));
    let password = stretch(many.finish().as_ref(), password.len());
    let mut many = Md::new(algorithm);
    (0..16 + u32::from(made[0])).for_each(|_| many.update(raw));
    let salt = stretch(many.finish().as_ref(), salt.len());

    for i in 0..rounds {
        s.check()?;
        let (one, other) = if i % 2 == 1 { (&password, &made) } else { (&made, &password) };
        let salt = if i % 3 == 0 { &[][..] } else { &salt };
        let again = if i % 7 == 0 { &[][..] } else { &password };
        made = digest(&[one, salt, again, other]);
    }
    Ok(made)
}

//! Passwords: what `crypt` makes of one, and the salts of `gen_salt`. Translated from contrib/pgcrypto/px-crypt.c and
//! contrib/pgcrypto/crypt-gensalt.c of the reference (see NOTICE).

mod blowfish;
mod des;
mod md5;
mod sha;

use teseladb_rel_core::{Session, SqlError, SqlResult, states};

use super::digest::Algorithm;
use super::error::{Px, PxResult};

/// The digits of the forms that are not of Blowfish.
const DIGITS: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Writes a number in digits of six bits, the lowest first.
fn write64(out: &mut Vec<u8>, mut value: u32, digits: usize) {
    for _ in 0..digits {
        out.push(DIGITS[(value & 0x3f) as usize]);
        value >>= 6;
    }
}

fn invalid_salt() -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, "invalid salt")
}

/// What is kept of a password by the way that its salt says; `None` for one that is not known.
pub(super) fn crypt(s: &mut Session, password: &[u8], salt: &[u8]) -> SqlResult<Option<Vec<u8>>> {
    if salt.starts_with(b"$2a$") || salt.starts_with(b"$2x$") {
        blowfish::crypt(s, password, salt).map(Some)
    } else if salt.starts_with(b"$2$") {
        Ok(None)
    } else if let Some(rest) = salt.strip_prefix(b"$1$") {
        Ok(Some(md5::crypt(password, rest)))
    } else if let Some(rest) = salt.strip_prefix(b"$5$") {
        sha::crypt(s, Algorithm::Sha256, password, rest).map(Some)
    } else if let Some(rest) = salt.strip_prefix(b"$6$") {
        sha::crypt(s, Algorithm::Sha512, password, rest).map(Some)
    } else {
        des::crypt(s, password, salt)
    }
}

/// Makes a salt from sixteen random bytes. No rounds are those of each way.
pub(super) fn gen_salt(name: &str, rounds: i32, random: [u8; 16]) -> PxResult<Vec<u8>> {
    let within = |default, valid: std::ops::RangeInclusive<i32>| {
        let rounds = if rounds == 0 { default } else { rounds };
        if valid.contains(&rounds) { Ok(rounds) } else { Err(Px::BadRounds) }
    };
    // Those with nothing to choose take only what they do.
    let only = |fixed| if rounds == 0 || rounds == fixed { Ok(()) } else { Err(Px::BadRounds) };
    let three = |at: usize| u32::from_le_bytes([random[at], random[at + 1], random[at + 2], 0]);
    let mut out = Vec::new();
    match name.to_ascii_lowercase().as_str() {
        "des" => {
            only(25)?;
            random[..2].iter().for_each(|b| write64(&mut out, u32::from(*b), 1));
        }
        "md5" => {
            only(1000)?;
            out.extend(b"$1$");
            write64(&mut out, three(0), 4);
            write64(&mut out, three(3), 4);
        }
        "xdes" => {
            let rounds = within(29 * 25, 1..=0xff_ffff)?;
            // An even number makes it easier to see from outside that the key is weak.
            if rounds % 2 == 0 {
                return Err(Px::BadRounds);
            }
            out.push(b'_');
            write64(&mut out, rounds.cast_unsigned(), 4);
            write64(&mut out, three(0), 4);
        }
        "bf" => {
            out.extend(format!("$2a${:02}$", within(6, 4..=31)?).bytes());
            blowfish::encode(&mut out, &random);
        }
        name @ ("sha256crypt" | "sha512crypt") => {
            let rounds = within(sha::ROUNDS, sha::MIN_ROUNDS..=sha::MAX_ROUNDS)?;
            let magic = if name == "sha256crypt" { 5 } else { 6 };
            out.extend(format!("${magic}$rounds={rounds}$").bytes());
            random.iter().for_each(|b| write64(&mut out, u32::from(*b), 1));
        }
        _ => return Err(Px::UnknownSalt),
    }
    Ok(out)
}

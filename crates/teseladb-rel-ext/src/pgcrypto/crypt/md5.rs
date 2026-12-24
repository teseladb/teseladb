//! Passwords by MD5. Translated from contrib/pgcrypto/crypt-md5.c of the reference (see NOTICE).

use super::super::digest::Algorithm;
use super::write64;

const MAGIC: &[u8] = b"$1$";
const MAX_SALT: usize = 8;

/// The password with a salt that has lost its mark and may go on with a password already kept.
pub(super) fn crypt(password: &[u8], salt: &[u8]) -> Vec<u8> {
    let end = salt.iter().take(MAX_SALT).position(|b| *b == b'$');
    let salt = &salt[..end.unwrap_or(salt.len().min(MAX_SALT))];
    let digest = |parts: &[&[u8]]| Algorithm::Md5.digest_parts(parts).as_ref().to_vec();

    let inner = digest(&[password, salt, password]);
    let mut first = [password, MAGIC, salt].concat();
    first.extend(inner.iter().cycle().take(password.len()));
    let mut bits = password.len();
    while bits > 0 {
        first.push(if bits & 1 == 1 { 0 } else { password[0] });
        bits >>= 1;
    }
    let mut made = digest(&[&first]);
    for i in 0..1000 {
        let (one, other) = if i % 2 == 1 { (password, &made[..]) } else { (&made[..], password) };
        let salt = if i % 3 == 0 { &[] } else { salt };
        let again = if i % 7 == 0 { &[] } else { password };
        made = digest(&[one, salt, again, other]);
    }

    let mut out = [MAGIC, salt, b"$"].concat();
    for [a, b, c] in [[0, 6, 12], [1, 7, 13], [2, 8, 14], [3, 9, 15], [4, 10, 5]] {
        write64(&mut out, u32::from_be_bytes([0, made[a], made[b], made[c]]), 4);
    }
    write64(&mut out, u32::from(made[11]), 2);
    out
}

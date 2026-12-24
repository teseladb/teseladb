//! The options of the functions. Translated from contrib/pgcrypto/pgp-pgsql.c and contrib/pgcrypto/pgp.c of the reference
//! (see NOTICE).

use super::super::error::{Px, PxResult};
use super::super::number::read_number;
use super::{Context, cipher_code, compression, digest_code, s2k};

/// What a message is expected to have: what each one is called when it is not so.
const EXPECTED: [(&str, &str); 9] = [
    ("expect-cipher-algo", "cipher_algo"),
    ("expect-s2k-mode", "s2k_mode"),
    ("expect-s2k-count", "s2k_count"),
    ("expect-s2k-digest-algo", "s2k_digest_algo"),
    ("expect-sess-key", "use_sess_key"),
    ("expect-s2k-cipher-algo", "s2k_cipher_algo"),
    ("expect-disable-mdc", "disable_mdc"),
    ("expect-compress-algo", "compress_algo"),
    ("expect-unicode-mode", "unicode_mode"),
];

/// The options that are not of the message, which are there for the tests.
#[derive(Default)]
pub(super) struct Watch {
    pub(super) debug: bool,
    expected: [Option<i32>; EXPECTED.len()],
}

impl Watch {
    /// What the message has that was not expected.
    pub(super) fn unexpected(&self, ctx: &Context) -> Vec<String> {
        // What is not known yet is a number that no option has.
        let got = [
            ctx.cipher,
            ctx.s2k_mode,
            ctx.s2k_count.unwrap_or(-1),
            ctx.s2k_digest,
            i32::from(ctx.own_session_key),
            ctx.s2k_cipher.unwrap_or(-1),
            i32::from(ctx.without_check),
            ctx.compression,
            i32::from(ctx.unicode),
        ];
        let checks = EXPECTED.iter().zip(self.expected).zip(got);
        let wrong = checks.filter_map(|(((_, name), expected), got)| {
            // The cipher of the password matters only if it encrypts the key of the message.
            let asked = *name != "s2k_cipher_algo" || ctx.own_session_key;
            let expected = expected.filter(|e| asked && *e >= 0 && *e != got)?;
            Some(format!("pgp_decrypt: unexpected {name}: expected {expected} got {got}"))
        });
        wrong.collect()
    }
}

fn within(value: i32, valid: std::ops::RangeInclusive<i32>) -> PxResult<i32> {
    if valid.contains(&value) { Ok(value) } else { Err(Px::Argument) }
}

fn set(ctx: &mut Context, watch: &mut Watch, key: &str, value: &str) -> PxResult<()> {
    let number = read_number(value.as_bytes()).0;
    match key {
        "cipher-algo" => ctx.cipher = cipher_code(value)?,
        "disable-mdc" => ctx.without_check = number != 0,
        "sess-key" => ctx.own_session_key = number != 0,
        "s2k-mode" if !matches!(number, s2k::SIMPLE | s2k::SALTED | s2k::ITERATED) => {
            return Err(Px::Argument);
        }
        "s2k-mode" => ctx.s2k_mode = number,
        "s2k-count" if ctx.s2k_mode != s2k::ITERATED => return Err(Px::Argument),
        "s2k-count" => ctx.s2k_count = Some(within(number, 1024..=65_011_712)?),
        "s2k-digest-algo" => ctx.s2k_digest = digest_code(value)?,
        "s2k-cipher-algo" => ctx.s2k_cipher = Some(cipher_code(value)?),
        "compress-algo" => {
            ctx.compression = within(number, compression::NONE..=compression::BZIP2)?;
        }
        "compress-level" => ctx.compression_level = within(number, 0..=9)?,
        "convert-crlf" => ctx.convert_ends = number != 0,
        "unicode-mode" => ctx.unicode = number != 0,
        // The ciphers of this library do not fail once they have a key.
        "ignore-cipher-failure" => {}
        "debug" => watch.debug = number != 0,
        key => {
            let at = EXPECTED.iter().position(|(name, _)| *name == key).ok_or(Px::Argument)?;
            watch.expected[at] = match key {
                "expect-cipher-algo" | "expect-s2k-cipher-algo" => cipher_code(value).ok(),
                "expect-s2k-digest-algo" => digest_code(value).ok(),
                _ => Some(number),
            };
        }
    }
    Ok(())
}

/// The next word of a text and what follows it. A comma and an equals sign are words.
fn next_word(text: &str) -> (&str, &str) {
    const BLANK: [char; 3] = [' ', '\t', '\n'];
    let text = text.trim_start_matches(BLANK);
    let end = match text.chars().next() {
        Some('=' | ',') => 1,
        _ => text.find([' ', '\t', '\n', '=', ',']).unwrap_or(text.len()),
    };
    (&text[..end], text[end..].trim_start_matches(BLANK))
}

/// Reads `key=value, …`.
pub(super) fn read(ctx: &mut Context, text: &str) -> PxResult<Watch> {
    let mut watch = Watch::default();
    let text = text.to_ascii_lowercase();
    let mut rest = &text[..];
    while !rest.is_empty() {
        let (key, after) = next_word(rest);
        let (value, after) = next_word(after.strip_prefix('=').ok_or(Px::Argument)?);
        rest =
            if after.is_empty() { after } else { after.strip_prefix(',').ok_or(Px::Argument)? };
        if key.is_empty() || value.is_empty() {
            return Err(Px::Argument);
        }
        set(ctx, &mut watch, key, value)?;
    }
    Ok(watch)
}

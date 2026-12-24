//! Translated from part of utils/mb/mbutils.c of the reference (see NOTICE): the text of a client in the encoding it speaks.
//! The server keeps its texts in UTF8.

use std::borrow::Cow;

use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_types::encoding::{self, names, verify};

/// An encoding, by its number in the catalogs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Encoding(i32);

impl Default for Encoding {
    fn default() -> Encoding {
        Encoding(names::UTF8)
    }
}

impl Encoding {
    /// The encoding of a name, however it is written.
    pub fn named(name: &str) -> Option<Encoding> {
        names::by_name(name).map(Encoding)
    }

    /// The encoding of a number.
    pub fn numbered(number: i32) -> Option<Encoding> {
        names::name(number).map(|_| Encoding(number))
    }

    /// Its name.
    pub fn name(self) -> &'static str {
        names::name(self.0).unwrap_or_default()
    }

    /// Its number, as `pg_conversion` and `pg_database` keep it.
    pub fn number(self) -> i32 {
        self.0
    }

    /// Whether a character of several bytes can have some of ASCII in it. No server has such an encoding.
    pub fn embeds_ascii(self) -> bool {
        self.0 > names::LAST_OF_SERVER
    }

    /// How many bytes the first character has, in an encoding that embeds ASCII.
    pub fn character(self, bytes: &[u8]) -> usize {
        verify::char_length(self.0, bytes).unwrap_or(2)
    }

    /// How many bytes the characters that are whole take.
    pub fn whole_characters(self, bytes: &[u8]) -> usize {
        let mut at = 0;
        // A character whose length its second byte says is not whole without it.
        while let Some(length) = verify::char_length(self.0, &bytes[at..]) {
            if at + length > bytes.len() {
                break;
            }
            at += length;
        }
        at
    }

    /// Whether the texts of the server need no change for it.
    pub fn is_server(self) -> bool {
        matches!(self.0, names::UTF8 | names::SQL_ASCII)
    }
}

/// The error of bytes that are no text of an encoding.
#[cold]
pub fn invalid(bytes: &[u8], encoding: Encoding) -> SqlError {
    encoding::invalid_bytes(encoding.0, bytes)
}

/// Bytes that have to be text of the server already.
pub fn verify(bytes: &[u8]) -> SqlResult<&str> {
    encoding::verify_utf8(bytes)
}

/// What a client wrote, as the server keeps it.
pub fn to_server<'a>(
    s: &mut Session,
    encoding: Encoding,
    bytes: &'a [u8],
) -> SqlResult<Cow<'a, str>> {
    if encoding.is_server() || bytes.is_ascii() {
        return verify(bytes).map(Cow::Borrowed);
    }
    match encoding::convert(s, bytes, encoding.0, names::UTF8)? {
        Cow::Borrowed(bytes) => verify(bytes).map(Cow::Borrowed),
        Cow::Owned(text) => verify(&text).map(|t| Cow::Owned(t.to_owned())),
    }
}

/// A text of the server, as a client reads it.
pub fn to_client<'a>(
    s: &mut Session,
    encoding: &Encoding,
    text: &'a str,
) -> SqlResult<Cow<'a, [u8]>> {
    if encoding.is_server() || text.is_ascii() {
        return Ok(Cow::Borrowed(text.as_bytes()));
    }
    encoding::convert(s, text.as_bytes(), names::UTF8, encoding.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_encoding_has_the_number_and_the_name_of_the_catalogs() {
        let known = |n| Encoding::named(n).map(|e| (e.number(), e.name()));
        assert_eq!(known("utf-8"), Some((6, "UTF8")));
        assert_eq!(known("Unicode"), Some((6, "UTF8")));
        assert_eq!(known("ISO-8859-1"), Some((8, "LATIN1")));
        assert_eq!(known("shift-jis"), Some((35, "SJIS")));
        assert_eq!(known("win"), Some((23, "WIN1251")));
        assert_eq!(known("foo"), None);
        assert_eq!(Encoding::numbered(8), Encoding::named("latin1"));
        assert_eq!(Encoding::numbered(35), Encoding::named("sjis"));
        assert_eq!((Encoding::numbered(7), Encoding::numbered(-1)), (None, None));
        let embeds = |n| Encoding::named(n).unwrap().embeds_ascii();
        assert_eq!((embeds("latin1"), embeds("koi8u"), embeds("sjis")), (false, false, true));
    }

    #[test]
    fn only_whole_characters_count() {
        let whole = |n, bytes: &[u8]| Encoding::named(n).unwrap().whole_characters(bytes);
        assert_eq!(whole("sjis", b"a\x83\x5c\x83"), 3);
        assert_eq!(whole("sjis", b"\xb1\x83\x5c"), 3);
        assert_eq!(whole("gb18030", b"a\x81"), 1);
        assert_eq!(whole("gb18030", b"\x81\x30\x81\x30\x81\x30"), 4);
        assert_eq!(whole("johab", b"\x8f\xa1"), 0);
    }

    #[test]
    fn bytes_that_are_no_text_are_told() {
        let message = |b| verify(b).unwrap_err().message;
        assert_eq!(message(b"a\xff"), "invalid byte sequence for encoding \"UTF8\": 0xff");
        assert_eq!(message(b"\xc3("), "invalid byte sequence for encoding \"UTF8\": 0xc3 0x28");
        assert_eq!(message(b"a\0"), "invalid byte sequence for encoding \"UTF8\": 0x00");
        assert_eq!(verify("a\u{f1}o".as_bytes()).unwrap(), "a\u{f1}o");
    }
}

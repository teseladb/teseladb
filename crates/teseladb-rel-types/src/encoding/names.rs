//! Translated from common/encnames.c of the reference (see NOTICE): the encodings and their names.

/// `SQL_ASCII`.
pub const SQL_ASCII: i32 = 0;
/// `EUC_JP`.
pub const EUC_JP: i32 = 1;
/// `EUC_CN`.
pub const EUC_CN: i32 = 2;
/// `EUC_KR`.
pub const EUC_KR: i32 = 3;
/// `EUC_TW`.
pub const EUC_TW: i32 = 4;
/// `EUC_JIS_2004`.
pub const EUC_JIS_2004: i32 = 5;
/// `UTF8`.
pub const UTF8: i32 = 6;
/// `LATIN1`.
pub const LATIN1: i32 = 8;
/// `LATIN2`.
pub const LATIN2: i32 = 9;
/// `LATIN3`.
pub const LATIN3: i32 = 10;
/// `LATIN4`.
pub const LATIN4: i32 = 11;
/// `LATIN5`.
pub const LATIN5: i32 = 12;
/// `LATIN6`.
pub const LATIN6: i32 = 13;
/// `LATIN7`.
pub const LATIN7: i32 = 14;
/// `LATIN8`.
pub const LATIN8: i32 = 15;
/// `LATIN9`.
pub const LATIN9: i32 = 16;
/// `LATIN10`.
pub const LATIN10: i32 = 17;
/// `WIN1256`.
pub const WIN1256: i32 = 18;
/// `WIN1258`.
pub const WIN1258: i32 = 19;
/// `WIN866`.
pub const WIN866: i32 = 20;
/// `WIN874`.
pub const WIN874: i32 = 21;
/// `KOI8R`.
pub const KOI8R: i32 = 22;
/// `WIN1251`.
pub const WIN1251: i32 = 23;
/// `WIN1252`.
pub const WIN1252: i32 = 24;
/// `ISO_8859_5`.
pub const ISO_8859_5: i32 = 25;
/// `ISO_8859_6`.
pub const ISO_8859_6: i32 = 26;
/// `ISO_8859_7`.
pub const ISO_8859_7: i32 = 27;
/// `ISO_8859_8`.
pub const ISO_8859_8: i32 = 28;
/// `WIN1250`.
pub const WIN1250: i32 = 29;
/// `WIN1253`.
pub const WIN1253: i32 = 30;
/// `WIN1254`.
pub const WIN1254: i32 = 31;
/// `WIN1255`.
pub const WIN1255: i32 = 32;
/// `WIN1257`.
pub const WIN1257: i32 = 33;
/// `KOI8U`.
pub const KOI8U: i32 = 34;
/// `SJIS`.
pub const SJIS: i32 = 35;
/// `BIG5`.
pub const BIG5: i32 = 36;
/// `GBK`.
pub const GBK: i32 = 37;
/// `UHC`.
pub const UHC: i32 = 38;
/// `GB18030`.
pub const GB18030: i32 = 39;
/// `JOHAB`.
pub const JOHAB: i32 = 40;
/// `SHIFT_JIS_2004`.
pub const SHIFT_JIS_2004: i32 = 41;

/// The names, by number. The one that is no longer used has none.
const NAMES: &[&str] = &[
    "SQL_ASCII",
    "EUC_JP",
    "EUC_CN",
    "EUC_KR",
    "EUC_TW",
    "EUC_JIS_2004",
    "UTF8",
    "",
    "LATIN1",
    "LATIN2",
    "LATIN3",
    "LATIN4",
    "LATIN5",
    "LATIN6",
    "LATIN7",
    "LATIN8",
    "LATIN9",
    "LATIN10",
    "WIN1256",
    "WIN1258",
    "WIN866",
    "WIN874",
    "KOI8R",
    "WIN1251",
    "WIN1252",
    "ISO_8859_5",
    "ISO_8859_6",
    "ISO_8859_7",
    "ISO_8859_8",
    "WIN1250",
    "WIN1253",
    "WIN1254",
    "WIN1255",
    "WIN1257",
    "KOI8U",
    "SJIS",
    "BIG5",
    "GBK",
    "UHC",
    "GB18030",
    "JOHAB",
    "SHIFT_JIS_2004",
];

/// The other names, in order and without punctuation.
const ALIASES: &[(&str, i32)] = &[
    ("abc", WIN1258),
    ("alt", WIN866),
    ("big5", BIG5),
    ("euccn", EUC_CN),
    ("eucjis2004", EUC_JIS_2004),
    ("eucjp", EUC_JP),
    ("euckr", EUC_KR),
    ("euctw", EUC_TW),
    ("gb18030", GB18030),
    ("gbk", GBK),
    ("iso88591", LATIN1),
    ("iso885910", LATIN6),
    ("iso885913", LATIN7),
    ("iso885914", LATIN8),
    ("iso885915", LATIN9),
    ("iso885916", LATIN10),
    ("iso88592", LATIN2),
    ("iso88593", LATIN3),
    ("iso88594", LATIN4),
    ("iso88595", ISO_8859_5),
    ("iso88596", ISO_8859_6),
    ("iso88597", ISO_8859_7),
    ("iso88598", ISO_8859_8),
    ("iso88599", LATIN5),
    ("johab", JOHAB),
    ("koi8", KOI8R),
    ("koi8r", KOI8R),
    ("koi8u", KOI8U),
    ("latin1", LATIN1),
    ("latin10", LATIN10),
    ("latin2", LATIN2),
    ("latin3", LATIN3),
    ("latin4", LATIN4),
    ("latin5", LATIN5),
    ("latin6", LATIN6),
    ("latin7", LATIN7),
    ("latin8", LATIN8),
    ("latin9", LATIN9),
    ("mskanji", SJIS),
    ("shiftjis", SJIS),
    ("shiftjis2004", SHIFT_JIS_2004),
    ("sjis", SJIS),
    ("sqlascii", SQL_ASCII),
    ("tcvn", WIN1258),
    ("tcvn5712", WIN1258),
    ("uhc", UHC),
    ("unicode", UTF8),
    ("utf8", UTF8),
    ("vscii", WIN1258),
    ("win", WIN1251),
    ("win1250", WIN1250),
    ("win1251", WIN1251),
    ("win1252", WIN1252),
    ("win1253", WIN1253),
    ("win1254", WIN1254),
    ("win1255", WIN1255),
    ("win1256", WIN1256),
    ("win1257", WIN1257),
    ("win1258", WIN1258),
    ("win866", WIN866),
    ("win874", WIN874),
    ("win932", SJIS),
    ("win936", GBK),
    ("win949", UHC),
    ("win950", BIG5),
    ("windows1250", WIN1250),
    ("windows1251", WIN1251),
    ("windows1252", WIN1252),
    ("windows1253", WIN1253),
    ("windows1254", WIN1254),
    ("windows1255", WIN1255),
    ("windows1256", WIN1256),
    ("windows1257", WIN1257),
    ("windows1258", WIN1258),
    ("windows866", WIN866),
    ("windows874", WIN874),
    ("windows932", SJIS),
    ("windows936", GBK),
    ("windows949", UHC),
    ("windows950", BIG5),
];

/// The last encoding a database can have.
pub const LAST_OF_SERVER: i32 = KOI8U;

/// The number of an encoding, whatever the case and the punctuation of its name.
pub fn by_name(name: &str) -> Option<i32> {
    if name.len() > 63 {
        return None;
    }
    let key: String = name
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|b| b.to_ascii_lowercase() as char)
        .collect();
    ALIASES.binary_search_by_key(&key.as_str(), |a| a.0).ok().map(|at| ALIASES[at].1)
}

/// The name of an encoding.
pub fn name(encoding: i32) -> Option<&'static str> {
    let name = usize::try_from(encoding).ok().and_then(|n| NAMES.get(n).copied());
    name.filter(|n| !n.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_found_however_it_is_written() {
        assert_eq!(
            (by_name("utf-8"), by_name("ISO 8859-1"), by_name("x")),
            (Some(UTF8), Some(LATIN1), None)
        );
        assert_eq!((name(UTF8), name(7), name(-1)), (Some("UTF8"), None, None));
        assert!(ALIASES.is_sorted());
    }
}

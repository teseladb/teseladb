//! Translated from common/wchar.c of the reference (see NOTICE): how long the characters of each encoding are and which
//! ones are valid (029 FR-009).

use super::names::*;

/// What a character starts with in the encodings of EUC that have more than one set.
pub(super) const SS2: u8 = 0x8e;
/// The same, of the third set.
pub(super) const SS3: u8 = 0x8f;

/// The bytes that the longest character of an encoding has.
pub fn max_length(encoding: i32) -> i32 {
    match encoding {
        UTF8 | EUC_TW | GB18030 => 4,
        EUC_JP | EUC_CN | EUC_KR | EUC_JIS_2004 | JOHAB => 3,
        SJIS | BIG5 | GBK | UHC | SHIFT_JIS_2004 => 2,
        _ => 1,
    }
}

/// How long the character that some bytes start with says it is. `None` when they are too few to say it.
pub fn char_length(encoding: i32, bytes: &[u8]) -> Option<usize> {
    let first = *bytes.first()?;
    Some(match encoding {
        UTF8 => match first {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => 1,
        },
        _ if first < 0x80 || max_length(encoding) == 1 => 1,
        EUC_JP | EUC_KR | EUC_JIS_2004 | JOHAB if first == SS3 => 3,
        EUC_CN if matches!(first, SS2 | SS3) => 3,
        EUC_TW if first == SS2 => 4,
        EUC_TW if first == SS3 => 3,
        SJIS | SHIFT_JIS_2004 if (0xa1..=0xdf).contains(&first) => 1,
        GB18030 if bytes.get(1)?.is_ascii_digit() => 4,
        _ => 2,
    })
}

/// Whether a byte is of a set of EUC.
fn is_euc(byte: u8) -> bool {
    (0xa1..=0xfe).contains(&byte)
}

/// The length of the character that some bytes start with, if it is valid.
pub fn verify_char(encoding: i32, bytes: &[u8]) -> Option<usize> {
    let first = *bytes.first()?;
    if max_length(encoding) == 1 {
        return Some(1);
    }
    if first < 0x80 {
        return (encoding != UTF8 || first != 0).then_some(1);
    }
    if encoding == GB18030 {
        return match bytes {
            [0x81..=0xfe, b'0'..=b'9', 0x81..=0xfe, b'0'..=b'9', ..] => Some(4),
            [_, b'0'..=b'9', _, _, ..] => None,
            [0x81..=0xfe, 0x40..=0x7e | 0x80..=0xfe, ..] => Some(2),
            _ => None,
        };
    }
    // EUC_KR and EUC_CN have only one set, whatever their first byte says.
    let length = match encoding {
        EUC_KR | EUC_CN => 2,
        _ => char_length(encoding, bytes)?,
    };
    let bytes = bytes.get(..length)?;
    let is_valid = match encoding {
        UTF8 => std::str::from_utf8(bytes).is_ok(),
        EUC_JP | EUC_JIS_2004 if first == SS2 => (0xa1..=0xdf).contains(&bytes[1]),
        EUC_JP | EUC_JIS_2004 if first == SS3 => is_euc(bytes[1]) && is_euc(bytes[2]),
        EUC_JP | EUC_JIS_2004 | EUC_KR | EUC_CN => is_euc(first) && is_euc(bytes[1]),
        EUC_TW if first == SS2 => {
            (0xa1..=0xa7).contains(&bytes[1]) && is_euc(bytes[2]) && is_euc(bytes[3])
        }
        EUC_TW => first != SS3 && is_euc(bytes[1]),
        JOHAB => bytes[1..].iter().all(|b| is_euc(*b)),
        SJIS | SHIFT_JIS_2004 => {
            length == 1
                || matches!(first, 0x81..=0x9f | 0xe0..=0xfc)
                    && matches!(bytes[1], 0x40..=0x7e | 0x80..=0xfc)
        }
        // BIG5, GBK and UHC. These two bytes are what the reference leaves in place of a character that is not one.
        _ => bytes[1] != 0 && bytes != [0x8d, b' '],
    };
    is_valid.then_some(length)
}

/// How many bytes are valid text, which has no zero.
pub fn verify_text(encoding: i32, bytes: &[u8]) -> usize {
    let mut at = 0;
    while let Some(first) = bytes.get(at) {
        match *first {
            0 => break,
            1..0x80 => at += 1,
            _ => match verify_char(encoding, &bytes[at..]) {
                Some(length) => at += length,
                None => break,
            },
        }
    }
    at
}

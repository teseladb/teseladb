//! Translated from utils/mb/conv.c, utils/mb/conversion_procs/ and part of utils/mb/mbutils.c of the reference (see
//! NOTICE): the functions that go from an encoding to another (029 FR-009).
//!
//! They have the arguments of the reference, but the text they give goes to `FnState::extra`, as a `Converted`, and not to
//! the fourth one.

use teseladb_rel_core::{FnCall, FnTable, SqlError};

use super::names::*;
use super::verify::{char_length, verify_char};
use super::{east_asia, invalid_bytes, untranslatable};
use crate::generated::encodings::*;
use crate::support::{Ret, get, ok};

/// The values of the trees.
const DATA: &[u8] = include_bytes!("../../data/encodings.bin");

/// A tree with the character that each one of an encoding is in another. It has a level for each byte.
#[derive(Debug)]
pub struct Radix {
    /// Whether the values have four bytes and not two.
    pub wide: bool,
    /// Where they are in the data.
    pub offset: usize,
    /// The first level of the characters of each length.
    pub roots: [u32; 4],
    /// The first and the last value of each byte of the characters of each length.
    pub limits: [[(u8, u8); 4]; 4],
}

impl Radix {
    fn value(&self, at: usize) -> u32 {
        let read = |size: usize| DATA.get(self.offset + at * size..).unwrap_or_default();
        if self.wide {
            read(4).first_chunk().map_or(0, |b| u32::from_le_bytes(*b))
        } else {
            read(2).first_chunk().map_or(0, |b| u16::from_le_bytes(*b).into())
        }
    }

    /// The character that one is, as a number with its bytes, or 0.
    fn find(&self, character: &[u8]) -> u32 {
        let level = character.len() - 1;
        let limits = &self.limits[level];
        if character.iter().zip(limits).any(|(b, (first, last))| b < first || b > last) {
            return 0;
        }
        let root = self.roots[level];
        character
            .iter()
            .zip(limits)
            .fold(root, |at, (b, (first, _))| self.value(at as usize + usize::from(b - first)))
    }
}

/// What a conversion gave.
#[derive(Debug, Default)]
pub struct Output {
    /// The text.
    pub text: Vec<u8>,
    /// How many bytes it is of.
    pub read: usize,
    /// Why it did not go on.
    pub fault: Option<SqlError>,
}

impl Output {
    /// Stops before a character.
    pub(super) fn stop(self, fault: SqlError) -> Output {
        Output { fault: Some(fault), ..self }
    }

    /// Adds a character, a number with its bytes.
    fn push(&mut self, character: u32) {
        self.text.extend(character.to_be_bytes().iter().filter(|b| **b != 0));
    }
}

/// The text that a conversion leaves in `FnState::extra`.
#[derive(Debug)]
pub struct Converted(pub Vec<u8>);

/// Goes over a text. ASCII is the same in every encoding, and `character` converts the rest: it adds a character and says
/// how many bytes it had.
pub(super) fn each(
    text: &[u8],
    encoding: i32,
    mut character: impl FnMut(&mut Output, &[u8]) -> Result<usize, SqlError>,
) -> Output {
    let mut out = Output { text: Vec::with_capacity(text.len()), ..Output::default() };
    while let Some(first) = text.get(out.read) {
        let rest = &text[out.read..];
        let step = match *first {
            0 => Err(invalid_bytes(encoding, rest)),
            1..0x80 => {
                out.text.push(*first);
                Ok(1)
            }
            _ => character(&mut out, rest),
        };
        match step {
            Ok(length) => out.read += length,
            Err(fault) => return out.stop(fault),
        }
    }
    out
}

/// Between two encodings of one byte.
fn by_table(text: &[u8], from: i32, to: i32, table: &[u8]) -> Output {
    each(text, from, |out, rest| match table[usize::from(rest[0]) - 128] {
        0 => Err(untranslatable(from, to, rest)),
        byte => {
            out.text.push(byte);
            Ok(1)
        }
    })
}

/// The character of some bytes as a number.
fn number(character: &[u8]) -> u32 {
    character.iter().fold(0, |all, byte| all << 8 | u32::from(*byte))
}

/// What a conversion with UTF-8 uses: a tree, the characters that are two in UTF-8 and those that a formula gives.
#[derive(Clone, Copy)]
struct Map {
    tree: &'static Radix,
    pairs: &'static [(u32, u32, u32)],
    formula: fn(u32) -> u32,
}

const fn tree(tree: &'static Radix) -> Map {
    Map { tree, pairs: &[], formula: |_| 0 }
}

fn to_utf8(text: &[u8], from: i32, map: Map) -> Output {
    each(text, from, |out, rest| {
        let length = verify_char(from, rest).ok_or_else(|| invalid_bytes(from, rest))?;
        let character = &rest[..length];
        let (found, code) = (map.tree.find(character), number(character));
        if found != 0 {
            out.push(found);
        } else if let Ok(at) = map.pairs.binary_search_by_key(&code, |p| p.0) {
            out.push(map.pairs[at].1);
            out.push(map.pairs[at].2);
        } else {
            match (map.formula)(code) {
                0 => return Err(untranslatable(from, UTF8, rest)),
                found => out.push(found),
            }
        }
        Ok(length)
    })
}

/// The character that one of UTF-8 and the next one are together.
fn pair(map: Map, first: &[u8], next: &[u8]) -> Result<Option<(u32, usize)>, SqlError> {
    if map.pairs.is_empty() || next.is_empty() {
        return Ok(None);
    }
    let length = char_length(UTF8, next).unwrap_or(1);
    if next.len() < length {
        // The reference has already counted the first one, so it tells only as many bytes as there are after it.
        return Err(invalid_bytes(UTF8, &first[..first.len().min(next.len())]));
    }
    if next[0] < 0x80 {
        return Ok(None);
    }
    verify_char(UTF8, next).ok_or_else(|| invalid_bytes(UTF8, next))?;
    let key = (number(first), number(&next[..length]));
    let found = map.pairs.binary_search_by_key(&key, |p| (p.0, p.1)).ok();
    Ok(found.map(|at| (map.pairs[at].2, first.len() + length)))
}

fn from_utf8(text: &[u8], to: i32, map: Map) -> Output {
    each(text, UTF8, |out, rest| {
        let length = verify_char(UTF8, rest).ok_or_else(|| invalid_bytes(UTF8, rest))?;
        let (character, next) = rest.split_at(length);
        if let Some((found, length)) = pair(map, character, next)? {
            out.push(found);
            return Ok(length);
        }
        let found = match map.tree.find(character) {
            0 => (map.formula)(number(character)),
            found => found,
        };
        if found == 0 {
            return Err(untranslatable(UTF8, to, rest));
        }
        out.push(found);
        Ok(length)
    })
}

fn latin1_to_utf8(text: &[u8]) -> Output {
    each(text, LATIN1, |out, rest| {
        out.text.extend([rest[0] >> 6 | 0xc0, rest[0] & 0x3f | 0x80]);
        Ok(1)
    })
}

fn utf8_to_latin1(text: &[u8]) -> Output {
    each(text, UTF8, |out, rest| {
        let length = verify_char(UTF8, rest).ok_or_else(|| invalid_bytes(UTF8, rest))?;
        if length != 2 || rest[0] > 0xc3 {
            return Err(untranslatable(UTF8, LATIN1, rest));
        }
        out.text.push(rest[0] << 6 | rest[1] & 0x3f);
        Ok(length)
    })
}

/// The characters of GB18030 of four bytes, in order: the first one of UTF-8, and the first and the last one, of each part.
const GB18030_PARTS: [(u32, u32, u32); 13] = [
    (0x0452, 0x8130_d330, 0x8136_a531),
    (0x2643, 0x8137_a839, 0x8138_fd38),
    (0x361b, 0x8230_a633, 0x8230_f237),
    (0x3ce1, 0x8231_d438, 0x8232_af32),
    (0x4160, 0x8232_c937, 0x8232_f837),
    (0x44d7, 0x8233_a339, 0x8233_c931),
    (0x478e, 0x8233_e838, 0x8234_9638),
    (0x49b8, 0x8234_a131, 0x8234_e733),
    (0x9fa6, 0x8235_8f33, 0x8336_c738),
    (0xe865, 0x8336_d030, 0x8430_8534),
    (0xfa2a, 0x8430_9c38, 0x8431_8537),
    (0xffe6, 0x8431_a234, 0x8431_a439),
    (0x10000, 0x9030_8130, 0xe332_9a35),
];

/// The place of a character of four bytes among all those there can be.
fn gb18030_place(code: u32) -> u32 {
    let [a, b, c, d] = code.to_be_bytes().map(u32::from);
    (a * 12600 + b * 1260 + c * 10 + d).wrapping_sub(0x81 * 12600 + 0x30 * 1260 + 0x81 * 10 + 0x30)
}

fn gb18030_formula(code: u32) -> u32 {
    let part = GB18030_PARTS.iter().find(|p| (p.1..=p.2).contains(&code));
    part.and_then(|p| char::from_u32(gb18030_place(code) - gb18030_place(p.1) + p.0))
        .map_or(0, |c| number(c.encode_utf8(&mut [0; 4]).as_bytes()))
}

fn utf8_formula(code: u32) -> u32 {
    let bytes = code.to_be_bytes();
    let start = bytes.iter().position(|b| *b != 0).unwrap_or(3);
    let text = std::str::from_utf8(&bytes[start..]).ok();
    let Some(point) = text.and_then(|t| t.chars().next()).map(u32::from) else { return 0 };
    let last = |p: &(u32, u32, u32)| p.0 + gb18030_place(p.2) - gb18030_place(p.1);
    let part = GB18030_PARTS.iter().find(|p| (p.0..=last(p)).contains(&point));
    part.map_or(0, |p| {
        let place = point - p.0 + gb18030_place(p.1);
        u32::from_be_bytes([
            (0x81 + place / 12600) as u8,
            (0x30 + place / 1260 % 10) as u8,
            (0x81 + place / 10 % 126) as u8,
            (0x30 + place % 10) as u8,
        ])
    })
}

/// The trees of the encodings of one byte that share a function, from and to UTF-8.
type Family = &'static [(i32, &'static Radix, &'static Radix)];

const ISO_8859: Family = &[
    (LATIN2, &ISO8859_2_TO_UTF8, &UTF8_TO_ISO8859_2),
    (LATIN3, &ISO8859_3_TO_UTF8, &UTF8_TO_ISO8859_3),
    (LATIN4, &ISO8859_4_TO_UTF8, &UTF8_TO_ISO8859_4),
    (LATIN5, &ISO8859_9_TO_UTF8, &UTF8_TO_ISO8859_9),
    (LATIN6, &ISO8859_10_TO_UTF8, &UTF8_TO_ISO8859_10),
    (LATIN7, &ISO8859_13_TO_UTF8, &UTF8_TO_ISO8859_13),
    (LATIN8, &ISO8859_14_TO_UTF8, &UTF8_TO_ISO8859_14),
    (LATIN9, &ISO8859_15_TO_UTF8, &UTF8_TO_ISO8859_15),
    (LATIN10, &ISO8859_16_TO_UTF8, &UTF8_TO_ISO8859_16),
    (ISO_8859_5, &ISO8859_5_TO_UTF8, &UTF8_TO_ISO8859_5),
    (ISO_8859_6, &ISO8859_6_TO_UTF8, &UTF8_TO_ISO8859_6),
    (ISO_8859_7, &ISO8859_7_TO_UTF8, &UTF8_TO_ISO8859_7),
    (ISO_8859_8, &ISO8859_8_TO_UTF8, &UTF8_TO_ISO8859_8),
];

const WIN: Family = &[
    (WIN866, &WIN866_TO_UTF8, &UTF8_TO_WIN866),
    (WIN874, &WIN874_TO_UTF8, &UTF8_TO_WIN874),
    (WIN1250, &WIN1250_TO_UTF8, &UTF8_TO_WIN1250),
    (WIN1251, &WIN1251_TO_UTF8, &UTF8_TO_WIN1251),
    (WIN1252, &WIN1252_TO_UTF8, &UTF8_TO_WIN1252),
    (WIN1253, &WIN1253_TO_UTF8, &UTF8_TO_WIN1253),
    (WIN1254, &WIN1254_TO_UTF8, &UTF8_TO_WIN1254),
    (WIN1255, &WIN1255_TO_UTF8, &UTF8_TO_WIN1255),
    (WIN1256, &WIN1256_TO_UTF8, &UTF8_TO_WIN1256),
    (WIN1257, &WIN1257_TO_UTF8, &UTF8_TO_WIN1257),
    (WIN1258, &WIN1258_TO_UTF8, &UTF8_TO_WIN1258),
];

/// An encoding that is any for the function that is called with it.
const ANY: i32 = -1;

fn check_encoding(encoding: i32, expected: i32, noun: &str) -> Result<(), SqlError> {
    let Some(found) = name(encoding) else {
        return Err(SqlError::internal(format!("invalid {noun} encoding ID: {encoding}")));
    };
    match name(expected) {
        Some(expected) if expected != found => Err(SqlError::internal(format!(
            "expected {noun} encoding \"{expected}\", but got \"{found}\""
        ))),
        _ => Ok(()),
    }
}

/// Runs a conversion with the arguments of a call.
fn run(
    c: &mut FnCall<'_>,
    from: i32,
    to: i32,
    convert: impl FnOnce(&[u8], i32, i32) -> Result<Output, SqlError>,
) -> Ret {
    let (source, target): (i32, i32) = (get(c.args, 0)?, get(c.args, 1)?);
    let (text, length, no_error): (&[u8], i32, bool) =
        (get(c.args, 2)?, get(c.args, 4)?, get(c.args, 5)?);
    check_encoding(source, from, "source")?;
    check_encoding(target, to, "destination")?;
    let length = usize::try_from(length)
        .map_err(|_| SqlError::internal("encoding conversion length must not be negative"))?;
    let output = convert(&text[..length.min(text.len())], source, target)?;
    match output.fault {
        Some(fault) if !no_error => Err(fault),
        _ => {
            c.state.extra = Some(Box::new(Converted(output.text)));
            ok(output.read as i32)
        }
    }
}

/// The trees of an encoding of a family.
fn of_family(
    family: Family,
    encoding: i32,
    sets: &str,
) -> Result<(&'static Radix, &'static Radix), SqlError> {
    let found = family.iter().find(|each| each.0 == encoding).map(|each| (each.1, each.2));
    found.ok_or_else(|| {
        let message = format!("unexpected encoding ID {encoding} for {sets} character sets");
        SqlError::internal(message)
    })
}

macro_rules! library {
    ($table:ident, $library:literal, $($name:literal: $from:ident => $to:ident, $convert:expr;)+) => {
        $table.add_library($library, &[$(($name, |_, c| run(c, $from, $to, $convert))),+]);
    };
}

/// A library that goes from an encoding to UTF-8 and back.
macro_rules! with_utf8 {
    ($table:ident, $library:literal, $encoding:ident, $to:literal: $to_map:expr, $from:literal: $from_map:expr) => {
        library!($table, $library,
            $to: $encoding => UTF8, |t, from, _| Ok(to_utf8(t, from, $to_map));
            $from: UTF8 => $encoding, |t, _, to| Ok(from_utf8(t, to, $from_map));
        );
    };
}

fn of_one_byte(table: &mut FnTable) {
    library!(table, "cyrillic",
        "koi8r_to_win1251": KOI8R => WIN1251, |t, a, b| Ok(by_table(t, a, b, KOI_TO_WIN1251));
        "win1251_to_koi8r": WIN1251 => KOI8R, |t, a, b| Ok(by_table(t, a, b, WIN1251_TO_KOI));
        "koi8r_to_win866": KOI8R => WIN866, |t, a, b| Ok(by_table(t, a, b, KOI_TO_WIN866));
        "win866_to_koi8r": WIN866 => KOI8R, |t, a, b| Ok(by_table(t, a, b, WIN866_TO_KOI));
        "win866_to_win1251": WIN866 => WIN1251, |t, a, b| Ok(by_table(t, a, b, WIN866_TO_WIN1251));
        "win1251_to_win866": WIN1251 => WIN866, |t, a, b| Ok(by_table(t, a, b, WIN1251_TO_WIN866));
        "iso_to_koi8r": ISO_8859_5 => KOI8R, |t, a, b| Ok(by_table(t, a, b, ISO_TO_KOI));
        "koi8r_to_iso": KOI8R => ISO_8859_5, |t, a, b| Ok(by_table(t, a, b, KOI_TO_ISO));
        "iso_to_win1251": ISO_8859_5 => WIN1251, |t, a, b| Ok(by_table(t, a, b, ISO_TO_WIN1251));
        "win1251_to_iso": WIN1251 => ISO_8859_5, |t, a, b| Ok(by_table(t, a, b, WIN1251_TO_ISO));
        "iso_to_win866": ISO_8859_5 => WIN866, |t, a, b| Ok(by_table(t, a, b, ISO_TO_WIN866));
        "win866_to_iso": WIN866 => ISO_8859_5, |t, a, b| Ok(by_table(t, a, b, WIN866_TO_ISO));
    );
    library!(table, "latin2_and_win1250",
        "latin2_to_win1250": LATIN2 => WIN1250, |t, a, b| Ok(by_table(t, a, b, LATIN2_TO_WIN1250));
        "win1250_to_latin2": WIN1250 => LATIN2, |t, a, b| Ok(by_table(t, a, b, WIN1250_TO_LATIN2));
    );
    library!(table, "utf8_and_iso8859_1",
        "iso8859_1_to_utf8": LATIN1 => UTF8, |t, _, _| Ok(latin1_to_utf8(t));
        "utf8_to_iso8859_1": UTF8 => LATIN1, |t, _, _| Ok(utf8_to_latin1(t));
    );
    library!(table, "utf8_and_iso8859",
        "iso8859_to_utf8": ANY => UTF8, |t, from, _| {
            of_family(ISO_8859, from, "ISO 8859").map(|(map, _)| to_utf8(t, from, tree(map)))
        };
        "utf8_to_iso8859": UTF8 => ANY, |t, _, to| {
            of_family(ISO_8859, to, "ISO 8859").map(|(_, map)| from_utf8(t, to, tree(map)))
        };
    );
    library!(table, "utf8_and_win",
        "win_to_utf8": ANY => UTF8, |t, from, _| {
            of_family(WIN, from, "WIN").map(|(map, _)| to_utf8(t, from, tree(map)))
        };
        "utf8_to_win": UTF8 => ANY, |t, _, to| {
            of_family(WIN, to, "WIN").map(|(_, map)| from_utf8(t, to, tree(map)))
        };
    );
    with_utf8!(table, "utf8_and_cyrillic", KOI8R,
        "koi8r_to_utf8": tree(&KOI8R_TO_UTF8), "utf8_to_koi8r": tree(&UTF8_TO_KOI8R));
    with_utf8!(table, "utf8_and_cyrillic", KOI8U,
        "koi8u_to_utf8": tree(&KOI8U_TO_UTF8), "utf8_to_koi8u": tree(&UTF8_TO_KOI8U));
}

fn of_several_bytes(table: &mut FnTable) {
    library!(table, "euc_jp_and_sjis",
        "euc_jp_to_sjis": EUC_JP => SJIS, |t, _, _| Ok(east_asia::euc_jp_to_sjis(t));
        "sjis_to_euc_jp": SJIS => EUC_JP, |t, _, _| Ok(east_asia::sjis_to_euc_jp(t));
    );
    library!(table, "euc_tw_and_big5",
        "euc_tw_to_big5": EUC_TW => BIG5, |t, _, _| Ok(east_asia::euc_tw_to_big5(t));
        "big5_to_euc_tw": BIG5 => EUC_TW, |t, _, _| Ok(east_asia::big5_to_euc_tw(t));
    );
    library!(table, "euc2004_sjis2004",
        "euc_jis_2004_to_shift_jis_2004": EUC_JIS_2004 => SHIFT_JIS_2004,
            |t, _, _| Ok(east_asia::euc_to_shift_2004(t));
        "shift_jis_2004_to_euc_jis_2004": SHIFT_JIS_2004 => EUC_JIS_2004,
            |t, _, _| Ok(east_asia::shift_to_euc_2004(t));
    );
    with_utf8!(table, "utf8_and_big5", BIG5,
        "big5_to_utf8": tree(&BIG5_TO_UTF8), "utf8_to_big5": tree(&UTF8_TO_BIG5));
    with_utf8!(table, "utf8_and_euc_cn", EUC_CN,
        "euc_cn_to_utf8": tree(&EUC_CN_TO_UTF8), "utf8_to_euc_cn": tree(&UTF8_TO_EUC_CN));
    with_utf8!(table, "utf8_and_euc_jp", EUC_JP,
        "euc_jp_to_utf8": tree(&EUC_JP_TO_UTF8), "utf8_to_euc_jp": tree(&UTF8_TO_EUC_JP));
    with_utf8!(table, "utf8_and_euc_kr", EUC_KR,
        "euc_kr_to_utf8": tree(&EUC_KR_TO_UTF8), "utf8_to_euc_kr": tree(&UTF8_TO_EUC_KR));
    with_utf8!(table, "utf8_and_euc_tw", EUC_TW,
        "euc_tw_to_utf8": tree(&EUC_TW_TO_UTF8), "utf8_to_euc_tw": tree(&UTF8_TO_EUC_TW));
    with_utf8!(table, "utf8_and_gbk", GBK,
        "gbk_to_utf8": tree(&GBK_TO_UTF8), "utf8_to_gbk": tree(&UTF8_TO_GBK));
    with_utf8!(table, "utf8_and_johab", JOHAB,
        "johab_to_utf8": tree(&JOHAB_TO_UTF8), "utf8_to_johab": tree(&UTF8_TO_JOHAB));
    with_utf8!(table, "utf8_and_sjis", SJIS,
        "sjis_to_utf8": tree(&SJIS_TO_UTF8), "utf8_to_sjis": tree(&UTF8_TO_SJIS));
    with_utf8!(table, "utf8_and_uhc", UHC,
        "uhc_to_utf8": tree(&UHC_TO_UTF8), "utf8_to_uhc": tree(&UTF8_TO_UHC));
    with_utf8!(table, "utf8_and_gb18030", GB18030,
        "gb18030_to_utf8": Map { formula: gb18030_formula, ..tree(&GB18030_TO_UTF8) },
        "utf8_to_gb18030": Map { formula: utf8_formula, ..tree(&UTF8_TO_GB18030) });
    with_utf8!(table, "utf8_and_euc2004", EUC_JIS_2004,
        "euc_jis_2004_to_utf8":
            Map { pairs: EUC_JIS_2004_TO_UTF8_PAIRS, ..tree(&EUC_JIS_2004_TO_UTF8) },
        "utf8_to_euc_jis_2004":
            Map { pairs: UTF8_TO_EUC_JIS_2004_PAIRS, ..tree(&UTF8_TO_EUC_JIS_2004) });
    with_utf8!(table, "utf8_and_sjis2004", SHIFT_JIS_2004,
        "shift_jis_2004_to_utf8":
            Map { pairs: SHIFT_JIS_2004_TO_UTF8_PAIRS, ..tree(&SHIFT_JIS_2004_TO_UTF8) },
        "utf8_to_shift_jis_2004":
            Map { pairs: UTF8_TO_SHIFT_JIS_2004_PAIRS, ..tree(&UTF8_TO_SHIFT_JIS_2004) });
}

/// Registers the conversions, each one in the library that `pg_proc` says.
pub(super) fn register(table: &mut FnTable) {
    of_one_byte(table);
    of_several_bytes(table);
}

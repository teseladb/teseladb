//! Translated from euc_jp_and_sjis.c, big5.c, euc_tw_and_big5.c and euc2004_sjis2004.c, of utils/mb/conversion_procs/ of the
//! reference (see NOTICE): the conversions of Japan and Taiwan that do not go through UTF-8.

use super::convert::{Output, each};
use super::names::*;
use super::verify::{SS2, SS3, verify_char};
use super::{invalid_bytes, untranslatable};
use crate::generated::encodings::*;

/// What a character without another goes to.
const NO_SJIS: i32 = 0x81ac;
const NO_EUC: i32 = 0xa2ae;

fn push(out: &mut Output, code: i32) {
    out.text.extend([(code >> 8) as u8, code as u8]);
}

/// The two bytes of SJIS of a character of the sets of EUC. `more` moves it to those of the user.
fn push_shifted(out: &mut Output, c1: i32, c2: i32, more: i32) {
    let c1 = if more == 0 { c1 } else { c1 - 0x54 };
    let first = ((c1 - 0xa1) >> 1) + if c1 < 0xdf { 0x81 } else { 0xc1 } + more;
    let second = match (c1 & 1, c2) {
        (0, _) => c2 - 2,
        (_, ..0xe0) => c2 - 0x61,
        _ => c2 - 0x60,
    };
    out.text.extend([first as u8, second as u8]);
}

pub(super) fn euc_jp_to_sjis(text: &[u8]) -> Output {
    each(text, EUC_JP, |out, rest| {
        let length = verify_char(EUC_JP, rest).ok_or_else(|| invalid_bytes(EUC_JP, rest))?;
        let at = |n: usize| i32::from(rest[n]);
        match rest[0] {
            SS2 => out.text.push(rest[1]),
            SS3 => {
                let code = at(1) << 8 | at(2);
                if code >= 0xf5a1 {
                    push_shifted(out, at(1), at(2), 0x74);
                } else {
                    let found = IBM_KANJI.iter().find(|k| k.2 & 0xffff == code);
                    push(out, found.map_or(NO_SJIS, |k| k.1));
                }
            }
            _ => {
                let more = if at(0) << 8 | at(1) >= 0xf5a1 { 0x6f } else { 0 };
                push_shifted(out, at(0), at(1), more);
            }
        }
        Ok(length)
    })
}

/// The two bytes of EUC of a character of SJIS.
fn push_unshifted(out: &mut Output, c1: i32, c2: i32, base: i32) {
    let is_second = c2 > 0x9e;
    let first = ((c1 & 0x3f) << 1) + base + i32::from(is_second);
    let second = c2 + if is_second { 2 } else { 0x60 } + i32::from(c2 < 0x80);
    out.text.extend([first as u8, second as u8]);
}

fn sjis_character(out: &mut Output, mut code: i32) {
    if (0xed40..0xf040).contains(&code) {
        // What one maker selected goes to where the other has it.
        code = IBM_KANJI.iter().find(|k| k.0 == code).map_or(code, |k| k.1);
    }
    let (c1, c2) = (code >> 8, code & 0xff);
    match code {
        ..=0xeb3f => push_unshifted(out, c1, c2, 0x9f),
        0xeb40..0xf040 | 0xfc4c..=0xfcfc => push(out, NO_EUC),
        0xf040..0xf540 => push_unshifted(out, c1 - 0x6f, c2, 0xf3),
        0xf540..0xfa40 => {
            out.text.push(SS3);
            push_unshifted(out, c1 - 0x74, c2, 0xf3);
        }
        0xfa40.. => {
            if let Some((.., found)) = IBM_KANJI.iter().find(|k| k.1 == code) {
                if *found >= 0x8f_0000 {
                    out.text.push(SS3);
                }
                push(out, found | 0x8080);
            }
        }
    }
}

pub(super) fn sjis_to_euc_jp(text: &[u8]) -> Output {
    each(text, SJIS, |out, rest| {
        let length = verify_char(SJIS, rest).ok_or_else(|| invalid_bytes(SJIS, rest))?;
        if length == 1 {
            out.text.extend([SS2, rest[0]]);
        } else {
            sjis_character(out, i32::from(rest[0]) << 8 | i32::from(rest[1]));
        }
        Ok(length)
    })
}

/// The character that one is in a table of the first of each run, in the order the reference looks for it. 0 if none.
fn in_runs(runs: &[(u16, u16)], code: u16) -> i32 {
    let (mut low, mut high) = (0, runs.len() as i32 - 2);
    while low <= high {
        let middle = (low + high) >> 1;
        let (first, peer) = runs[middle as usize];
        if first <= code && runs[middle as usize + 1].0 > code {
            return if peer == 0 { 0 } else { of_run(code.into(), first.into(), peer.into()) };
        }
        if first > code {
            high = middle - 1;
        } else {
            low = middle + 1;
        }
    }
    0
}

/// The character at the distance from the first of a run that another has.
fn of_run(code: i32, first: i32, peer: i32) -> i32 {
    let rows = (code >> 8) - (first >> 8);
    let (code_low, first_low, peer_low) = (code & 0xff, first & 0xff, peer & 0xff);
    if code >= 0xa140 {
        let gap = match (code_low >= 0xa1, first_low >= 0xa1) {
            (true, false) => -0x22,
            (false, true) => 0x22,
            _ => 0,
        };
        let place = peer_low + rows * 0x9d + code_low - first_low + gap - 0x21;
        (peer & 0xff00) + ((place / 0x5e) << 8) + 0x21 + place % 0x5e
    } else {
        let distance = rows * 0x5e + code_low - first_low;
        let place = peer_low + distance - if peer_low >= 0xa1 { 0x62 } else { 0x40 };
        let low = place % 0x9d;
        (peer & 0xff00) + ((place / 0x9d) << 8) + if low > 0x3e { 0x62 } else { 0x40 } + low
    }
}

/// The plane and the character of a character of BIG5.
fn to_plane(big5: u16) -> Option<(u8, i32)> {
    let listed = |list: &[(u16, u16)]| list.iter().find(|p| p.0 == big5).map(|p| i32::from(p.1));
    let (plane, found) = match big5 {
        ..0xc940 => match listed(BIG5_AND_PLANE_4) {
            Some(found) => (4, found),
            None => (1, in_runs(BIG5_TO_PLANE_1, big5)),
        },
        0xc94a => (1, 0x4442),
        _ => match listed(BIG5_AND_PLANE_3) {
            Some(found) => (3, found),
            None => (2, in_runs(BIG5_TO_PLANE_2, big5)),
        },
    };
    (found != 0).then_some((plane, found | 0x8080))
}

/// The character of BIG5 of a character of a plane, or 0.
fn from_plane(plane: u8, code: u16) -> i32 {
    let code = code & 0x7f7f;
    let listed =
        |list: &[(u16, u16)]| list.iter().find(|p| p.1 == code).map_or(0, |p| i32::from(p.0));
    match plane {
        1 => in_runs(PLANE_1_TO_BIG5, code),
        2 => in_runs(PLANE_2_TO_BIG5, code),
        3 => listed(BIG5_AND_PLANE_3),
        4 => listed(BIG5_AND_PLANE_4),
        _ => 0,
    }
}

pub(super) fn euc_tw_to_big5(text: &[u8]) -> Output {
    each(text, EUC_TW, |out, rest| {
        let length = verify_char(EUC_TW, rest).ok_or_else(|| invalid_bytes(EUC_TW, rest))?;
        let (plane, code) = match rest {
            [SS2, plane, a, b, ..] => (plane - 0xa0, [*a, *b]),
            _ => (1, [rest[0], rest[1]]),
        };
        match from_plane(plane, u16::from_be_bytes(code)) {
            0 => Err(untranslatable(EUC_TW, BIG5, rest)),
            found => {
                push(out, found);
                Ok(length)
            }
        }
    })
}

pub(super) fn big5_to_euc_tw(text: &[u8]) -> Output {
    each(text, BIG5, |out, rest| {
        let length = verify_char(BIG5, rest).ok_or_else(|| invalid_bytes(BIG5, rest))?;
        let (plane, found) = to_plane(u16::from_be_bytes([rest[0], rest[1]]))
            .ok_or_else(|| untranslatable(BIG5, EUC_TW, rest))?;
        if plane > 1 {
            out.text.extend([SS2, 0xa0 + plane]);
        }
        push(out, found);
        Ok(length)
    })
}

/// The second byte of a character of SHIFT_JIS_2004, from its row and its cell.
fn shifted_cell(row: i32, cell: i32) -> u8 {
    let base = match (row % 2, cell) {
        (0, _) => 0x9e,
        (_, ..64) => 0x3f,
        _ => 0x40,
    };
    (cell + base) as u8
}

pub(super) fn euc_to_shift_2004(text: &[u8]) -> Output {
    each(text, EUC_JIS_2004, |out, rest| {
        let bad = || invalid_bytes(EUC_JIS_2004, rest);
        let length = verify_char(EUC_JIS_2004, rest).ok_or_else(bad)?;
        let at = |n: usize| i32::from(rest[n]) - 0xa0;
        match rest[0] {
            SS2 => out.text.push(rest[1]),
            SS3 => {
                let row = at(1);
                let first = match row {
                    1 | 3 | 4 | 5 | 8 | 12..=15 => ((row + 0x1df) >> 1) - (row >> 3) * 3,
                    78..=94 => (row + 0x19b) >> 1,
                    _ => return Err(bad()),
                };
                out.text.extend([first as u8, shifted_cell(row, at(2))]);
            }
            _ => {
                let row = at(0);
                let first = (row + if row <= 62 { 0x101 } else { 0x181 }) >> 1;
                out.text.extend([first as u8, shifted_cell(row, at(1))]);
            }
        }
        Ok(length)
    })
}

pub(super) fn shift_to_euc_2004(text: &[u8]) -> Output {
    each(text, SHIFT_JIS_2004, |out, rest| {
        let bad = || invalid_bytes(SHIFT_JIS_2004, rest);
        let length = verify_char(SHIFT_JIS_2004, rest).ok_or_else(bad)?;
        if length == 1 {
            out.text.extend([SS2, rest[0]]);
            return Ok(length);
        }
        // The second byte says the cell and which of the two rows of the first one it is.
        let c1 = i32::from(rest[0]);
        let (cell, is_first) = match i32::from(rest[1]) {
            c2 @ ..=0x7e => (c2 - 0x3f, 1),
            c2 @ ..=0x9e => (c2 - 0x40, 1),
            c2 => (c2 - 0x9e, 0),
        };
        let row = match (c1, is_first) {
            (..=0x9f, _) => (c1 << 1) - 0x100 - is_first,
            (..=0xef, _) => (c1 << 1) - 0x180 - is_first,
            (0xf0, 0) => 8,
            (0xf0, _) => 1,
            (0xf1, 0) => 4,
            (0xf1, _) => 3,
            (0xf2, 0) => 12,
            (0xf2, _) => 5,
            (0xf3, 0) => 14,
            (0xf3, _) => 13,
            (0xf4, 1) => 15,
            _ => (c1 << 1) - 0x19a - is_first,
        };
        if c1 >= 0xf0 {
            out.text.push(SS3);
        }
        out.text.extend([(row + 0xa0) as u8, (cell + 0xa0) as u8]);
        Ok(length)
    })
}

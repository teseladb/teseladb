//! Translated from common/unicode_norm.c of the reference (see NOTICE): the four normal forms of Unicode.

use crate::generated::unicode::{COMPOSITION, DECOMPOSITION};

/// A normal form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Form {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

const S_BASE: u32 = 0xac00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11a7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const S_COUNT: u32 = L_COUNT * V_COUNT * T_COUNT;

type Entry = (u32, u8, bool, &'static [u32]);

fn entry(code: u32) -> Option<&'static Entry> {
    DECOMPOSITION.binary_search_by_key(&code, |e| e.0).ok().map(|i| &DECOMPOSITION[i])
}

/// The canonical combining class of a character.
fn class(code: u32) -> u8 {
    entry(code).map_or(0, |e| e.1)
}

fn decompose(code: u32, compat: bool, out: &mut Vec<u32>) {
    if (S_BASE..S_BASE + S_COUNT).contains(&code) {
        let index = code - S_BASE;
        out.push(L_BASE + index / (V_COUNT * T_COUNT));
        out.push(V_BASE + (index % (V_COUNT * T_COUNT)) / T_COUNT);
        if !index.is_multiple_of(T_COUNT) {
            out.push(T_BASE + index % T_COUNT);
        }
        return;
    }
    match entry(code) {
        Some((_, _, of_compat, parts)) if !parts.is_empty() && (compat || !of_compat) => {
            parts.iter().for_each(|c| decompose(*c, compat, out));
        }
        _ => out.push(code),
    }
}

fn compose(start: u32, code: u32) -> Option<u32> {
    if (L_BASE..L_BASE + L_COUNT).contains(&start) && (V_BASE..V_BASE + V_COUNT).contains(&code) {
        return Some(S_BASE + ((start - L_BASE) * V_COUNT + (code - V_BASE)) * T_COUNT);
    }
    if (S_BASE..S_BASE + S_COUNT).contains(&start)
        && (start - S_BASE).is_multiple_of(T_COUNT)
        && (T_BASE + 1..T_BASE + T_COUNT).contains(&code)
    {
        return Some(start + (code - T_BASE));
    }
    let at = COMPOSITION.binary_search_by_key(&(start, code), |e| (e.0, e.1)).ok()?;
    Some(COMPOSITION[at].2)
}

/// A text in a normal form.
pub fn normalize(text: &str, form: Form) -> String {
    let compat = matches!(form, Form::Nfkc | Form::Nfkd);
    let mut codes = Vec::with_capacity(text.len());
    text.chars().for_each(|c| decompose(c.into(), compat, &mut codes));
    // The marks between two characters that start go in the order of their classes.
    for run in codes.chunk_by_mut(|_, b| class(*b) != 0) {
        let marks = usize::from(class(run[0]) == 0);
        run[marks..].sort_by_key(|c| class(*c));
    }
    if matches!(form, Form::Nfd | Form::Nfkd) {
        return codes.into_iter().filter_map(char::from_u32).collect();
    }
    let mut out: Vec<u32> = Vec::with_capacity(codes.len());
    let (mut start, mut last_class) = (None, -1i32);
    for code in codes {
        let code_class = i32::from(class(code));
        if let Some(at) = start
            && last_class < code_class
            && let Some(whole) = compose(out[at], code)
        {
            out[at] = whole;
            continue;
        }
        if code_class == 0 {
            (start, last_class) = (Some(out.len()), -1);
        } else {
            last_class = code_class;
        }
        out.push(code);
    }
    out.into_iter().filter_map(char::from_u32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_are_ordered_and_joined() {
        assert_eq!(normalize("\u{61}\u{308}bc", Form::Nfc), "\u{e4}bc");
        assert_eq!(normalize("\u{e4}bc", Form::Nfd), "a\u{308}bc");
        assert_eq!(normalize("\u{1e9b}\u{323}", Form::Nfkc), "\u{1e69}");
        assert_eq!(normalize("\u{1e9b}\u{323}", Form::Nfkd), "s\u{323}\u{307}");
        assert_eq!(normalize("a\u{302}\u{323}", Form::Nfc), "\u{1ead}");
        assert_eq!(normalize("ﬀ", Form::Nfkc), "ff");
        assert_eq!(normalize("각", Form::Nfd).chars().count(), 3);
        assert_eq!(normalize(&normalize("각", Form::Nfd), Form::Nfc), "각");
    }
}

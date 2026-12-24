//! The stemmer `nepali`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("क\u{940}", 0, 2, 0),
    Among("ल\u{93e}इ", 0, 1, 0),
    Among("ल\u{947}", 0, 1, 0),
    Among("ल\u{93e}ई", 0, 1, 0),
    Among("क\u{948}", 0, 2, 0),
    Among("स\u{901}ग\u{948}", 0, 1, 0),
    Among("म\u{948}", 0, 1, 0),
    Among("क\u{94b}", 0, 2, 0),
    Among("स\u{901}ग", 0, 1, 0),
    Among("स\u{902}ग", 0, 1, 0),
    Among("म\u{93e}र\u{94d}फत", 0, 1, 0),
    Among("रत", 0, 1, 0),
    Among("क\u{93e}", 0, 2, 0),
    Among("म\u{93e}", 0, 1, 0),
    Among("द\u{94d}व\u{93e}र\u{93e}", 0, 1, 0),
    Among("क\u{93f}", 0, 2, 0),
    Among("पछ\u{93f}", 0, 1, 0),
];
static A_1: &[Among] =
    &[Among("\u{901}", 0, 1, 0), Among("\u{902}", 0, 1, 0), Among("\u{948}", 0, 2, 0)];
static A_2: &[Among] = &[
    Among("\u{947}क\u{940}", 0, 1, 0),
    Among("एक\u{940}", 0, 1, 0),
    Among("इएक\u{940}", -1, 1, 0),
    Among("\u{93f}एक\u{940}", -2, 1, 0),
    Among("द\u{947}ख\u{940}", 0, 1, 0),
    Among("थ\u{940}", 0, 1, 0),
    Among("द\u{940}", 0, 1, 0),
    Among("छ\u{941}", 0, 1, 0),
    Among("\u{947}छ\u{941}", -1, 1, 0),
    Among("न\u{947}छ\u{941}", -1, 1, 0),
    Among("एछ\u{941}", -3, 1, 0),
    Among("न\u{941}", 0, 1, 0),
    Among("हर\u{941}", 0, 1, 0),
    Among("हर\u{942}", 0, 1, 0),
    Among("छ\u{947}", 0, 1, 0),
    Among("थ\u{947}", 0, 1, 0),
    Among("न\u{947}", 0, 1, 0),
    Among("\u{947}क\u{948}", 0, 1, 0),
    Among("न\u{947}क\u{948}", -1, 1, 0),
    Among("एक\u{948}", 0, 1, 0),
    Among("द\u{948}", 0, 1, 0),
    Among("इद\u{948}", -1, 1, 0),
    Among("\u{93f}द\u{948}", -2, 1, 0),
    Among("\u{947}क\u{94b}", 0, 1, 0),
    Among("न\u{947}क\u{94b}", -1, 1, 0),
    Among("एक\u{94b}", 0, 1, 0),
    Among("इएक\u{94b}", -1, 1, 0),
    Among("\u{93f}एक\u{94b}", -2, 1, 0),
    Among("द\u{94b}", 0, 1, 0),
    Among("इद\u{94b}", -1, 1, 0),
    Among("\u{93f}द\u{94b}", -2, 1, 0),
    Among("य\u{94b}", 0, 1, 0),
    Among("इय\u{94b}", -1, 1, 0),
    Among("थ\u{94d}य\u{94b}", -2, 1, 0),
    Among("भय\u{94b}", -3, 1, 0),
    Among("\u{93f}य\u{94b}", -4, 1, 0),
    Among("थ\u{93f}य\u{94b}", -1, 1, 0),
    Among("द\u{93f}य\u{94b}", -2, 1, 0),
    Among("छ\u{94c}", 0, 1, 0),
    Among("इछ\u{94c}", -1, 1, 0),
    Among("\u{947}छ\u{94c}", -2, 1, 0),
    Among("न\u{947}छ\u{94c}", -1, 1, 0),
    Among("एछ\u{94c}", -4, 1, 0),
    Among("\u{93f}छ\u{94c}", -5, 1, 0),
    Among("य\u{94c}", 0, 1, 0),
    Among("छ\u{94d}य\u{94c}", -1, 1, 0),
    Among("थ\u{94d}य\u{94c}", -2, 1, 0),
    Among("थ\u{93f}य\u{94c}", -3, 1, 0),
    Among("छन\u{94d}", 0, 1, 0),
    Among("इछन\u{94d}", -1, 1, 0),
    Among("\u{947}छन\u{94d}", -2, 1, 0),
    Among("न\u{947}छन\u{94d}", -1, 1, 0),
    Among("एछन\u{94d}", -4, 1, 0),
    Among("\u{93f}छन\u{94d}", -5, 1, 0),
    Among("ल\u{93e}न\u{94d}", 0, 1, 0),
    Among("छ\u{93f}न\u{94d}", 0, 1, 0),
    Among("थ\u{93f}न\u{94d}", 0, 1, 0),
    Among("पर\u{94d}", 0, 1, 0),
    Among("इस\u{94d}", 0, 1, 0),
    Among("थ\u{93f}इस\u{94d}", -1, 1, 0),
    Among("छ\u{947}स\u{94d}", 0, 1, 0),
    Among("ह\u{94b}स\u{94d}", 0, 1, 0),
    Among("छस\u{94d}", 0, 1, 0),
    Among("इछस\u{94d}", -1, 1, 0),
    Among("\u{947}छस\u{94d}", -2, 1, 0),
    Among("न\u{947}छस\u{94d}", -1, 1, 0),
    Among("एछस\u{94d}", -4, 1, 0),
    Among("\u{93f}छस\u{94d}", -5, 1, 0),
    Among("\u{93f}स\u{94d}", 0, 1, 0),
    Among("थ\u{93f}स\u{94d}", -1, 1, 0),
    Among("थ\u{93f}ए", 0, 1, 0),
    Among("छ", 0, 1, 0),
    Among("इछ", -1, 1, 0),
    Among("\u{947}छ", -2, 1, 0),
    Among("न\u{947}छ", -1, 1, 0),
    Among("ह\u{941}न\u{947}छ", -1, 1, 0),
    Among("ह\u{941}न\u{94d}छ", -5, 1, 0),
    Among("इन\u{94d}छ", -6, 1, 0),
    Among("\u{93f}न\u{94d}छ", -7, 1, 0),
    Among("एछ", -8, 1, 0),
    Among("\u{93f}छ", -9, 1, 0),
    Among("\u{947}क\u{93e}", 0, 1, 0),
    Among("न\u{947}क\u{93e}", -1, 1, 0),
    Among("एक\u{93e}", 0, 1, 0),
    Among("इएक\u{93e}", -1, 1, 0),
    Among("\u{93f}एक\u{93e}", -2, 1, 0),
    Among("द\u{93e}", 0, 1, 0),
    Among("इद\u{93e}", -1, 1, 0),
    Among("\u{93f}द\u{93e}", -2, 1, 0),
    Among("द\u{947}ख\u{93f}", 0, 1, 0),
    Among("म\u{93e}थ\u{93f}", 0, 1, 0),
];

fn r_remove_category_1(z: &mut Word) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_0);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => 'once2: {
            let v_1 = z.l - z.c;
            'lab0: {
                if !z.ends("ए") {
                    break 'lab0;
                }
                break 'once2;
            }
            z.c = z.l - v_1;
            'lab1: {
                if !z.ends("\u{947}") {
                    break 'lab1;
                }
                break 'once2;
            }
            z.c = z.l - v_1;
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_remove_category_2(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c - 2 <= z.lb || z.at(z.c - 1) >> 5 != 4 || ((262 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among_back(A_1);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            'once2: {
                let v_1 = z.l - z.c;
                'lab0: {
                    if !z.ends("य\u{94c}") {
                        break 'lab0;
                    }
                    break 'once2;
                }
                z.c = z.l - v_1;
                'lab1: {
                    if !z.ends("छ\u{94c}") {
                        break 'lab1;
                    }
                    break 'once2;
                }
                z.c = z.l - v_1;
                'lab2: {
                    if !z.ends("न\u{94c}") {
                        break 'lab2;
                    }
                    break 'once2;
                }
                z.c = z.l - v_1;
                if !z.ends("थ\u{947}") {
                    return Ok(false);
                }
            }
            z.delete()?;
        }
        2 => {
            if !z.ends("त\u{94d}र") {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_remove_category_3(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.among_back(A_2) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    z.lb = z.c;
    z.c = z.l;
    {
        let v_1 = z.l - z.c;
        r_remove_category_1(z)?;
        z.c = z.l - v_1;
    }
    'loop1: loop {
        let v_2 = z.l - z.c;
        {
            let v_3 = z.l - z.c;
            r_remove_category_2(z)?;
            z.c = z.l - v_3;
        }
        'lab0: {
            if !r_remove_category_3(z)? {
                break 'lab0;
            }
            continue 'loop1;
        }
        z.c = z.l - v_2;
        break 'loop1;
    }
    z.c = z.lb;
    Ok(true)
}

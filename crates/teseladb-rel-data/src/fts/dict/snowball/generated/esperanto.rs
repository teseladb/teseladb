//! The stemmer `esperanto`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("", 0, 14, 0),
    Among("-", -1, 13, 0),
    Among("cx", -2, 1, 0),
    Among("gx", -3, 2, 0),
    Among("hx", -4, 3, 0),
    Among("jx", -5, 4, 0),
    Among("q", -6, 12, 0),
    Among("sx", -7, 5, 0),
    Among("ux", -8, 6, 0),
    Among("w", -9, 12, 0),
    Among("x", -10, 12, 0),
    Among("y", -11, 12, 0),
    Among("á", -12, 7, 0),
    Among("é", -13, 8, 0),
    Among("í", -14, 9, 0),
    Among("ó", -15, 10, 0),
    Among("ú", -16, 11, 0),
];
static A_1: &[Among] = &[
    Among("as", 0, -1, 0),
    Among("i", 0, -1, 0),
    Among("is", -1, -1, 0),
    Among("os", 0, -1, 0),
    Among("u", 0, -1, 0),
    Among("us", -1, -1, 0),
];
static A_2: &[Among] = &[
    Among("ci", 0, -1, 0),
    Among("gi", 0, -1, 0),
    Among("hi", 0, -1, 0),
    Among("li", 0, -1, 0),
    Among("ili", -1, -1, 0),
    Among("ŝli", -2, -1, 0),
    Among("mi", 0, -1, 0),
    Among("ni", 0, -1, 0),
    Among("oni", -1, -1, 0),
    Among("ri", 0, -1, 0),
    Among("si", 0, -1, 0),
    Among("vi", 0, -1, 0),
    Among("ivi", -1, -1, 0),
    Among("ĝi", 0, -1, 0),
    Among("ŝi", 0, -1, 0),
    Among("iŝi", -1, -1, 0),
    Among("malŝi", -2, -1, 0),
];
static A_3: &[Among] = &[
    Among("amb", 0, -1, 0),
    Among("bald", 0, -1, 0),
    Among("malbald", -1, -1, 0),
    Among("morg", 0, -1, 0),
    Among("postmorg", -1, -1, 0),
    Among("adi", 0, -1, 0),
    Among("hodi", 0, -1, 0),
    Among("ank", 0, -1, 0),
    Among("ĉirk", 0, -1, 0),
    Among("tutĉirk", -1, -1, 0),
    Among("presk", 0, -1, 0),
    Among("almen", 0, -1, 0),
    Among("apen", 0, -1, 0),
    Among("hier", 0, -1, 0),
    Among("antaŭhier", -1, -1, 0),
    Among("malgr", 0, -1, 0),
    Among("ankor", 0, -1, 0),
    Among("kontr", 0, -1, 0),
    Among("anstat", 0, -1, 0),
    Among("kvaz", 0, -1, 0),
];
static A_4: &[Among] = &[Among("aliu", 0, -1, 0), Among("unu", 0, -1, 0)];
static A_5: &[Among] = &[
    Among("aha", 0, -1, 0),
    Among("haha", -1, -1, 0),
    Among("haleluja", 0, -1, 0),
    Among("hola", 0, -1, 0),
    Among("hosana", 0, -1, 0),
    Among("maltra", 0, -1, 0),
    Among("hura", 0, -1, 0),
    Among("ĥaĥa", 0, -1, 0),
    Among("ekde", 0, -1, 0),
    Among("elde", 0, -1, 0),
    Among("disde", 0, -1, 0),
    Among("ehe", 0, -1, 0),
    Among("maltre", 0, -1, 0),
    Among("dirlididi", 0, -1, 0),
    Among("malpli", 0, -1, 0),
    Among("malĉi", 0, -1, 0),
    Among("malkaj", 0, -1, 0),
    Among("amen", 0, -1, 0),
    Among("tamen", -1, -1, 0),
    Among("oho", 0, -1, 0),
    Among("maltro", 0, -1, 0),
    Among("minus", 0, -1, 0),
    Among("uhu", 0, -1, 0),
    Among("muu", 0, -1, 0),
];
static A_6: &[Among] = &[Among("tri", 0, -1, 0), Among("du", 0, -1, 0), Among("unu", 0, -1, 0)];
static A_7: &[Among] = &[Among("dek", 0, -1, 0), Among("cent", 0, -1, 0)];
static A_8: &[Among] = &[
    Among("k", 0, -1, 0),
    Among("kelk", -1, -1, 0),
    Among("nen", 0, -1, 0),
    Among("t", 0, -1, 0),
    Among("mult", -1, -1, 0),
    Among("samt", -2, -1, 0),
    Among("ĉ", 0, -1, 0),
];
static A_9: &[Among] = &[
    Among("a", 0, -1, 0),
    Among("e", 0, -1, 0),
    Among("i", 0, -1, 0),
    Among("j", 0, 1, 0),
    Among("aj", -1, -1, 0),
    Among("oj", -2, -1, 0),
    Among("n", 0, 1, 0),
    Among("an", -1, -1, 0),
    Among("en", -2, -1, 0),
    Among("jn", -3, 1, 0),
    Among("ajn", -1, -1, 0),
    Among("ojn", -2, -1, 0),
    Among("on", -6, -1, 0),
    Among("o", 0, -1, 0),
    Among("as", 0, -1, 0),
    Among("is", 0, -1, 0),
    Among("os", 0, -1, 0),
    Among("us", 0, -1, 0),
    Among("u", 0, -1, 0),
];
static G_VOWEL: &[u8] = &[17, 65, 16];
static G_AOU: &[u8] = &[1, 64, 16];
static G_DIGIT: &[u8] = &[255, 3];

fn r_canonical_form(z: &mut Word) -> Stem {
    let mut among_var;
    let mut b_foreign = false;
    'loop1: loop {
        let v_1 = z.c;
        z.bra = z.c;
        among_var = z.among(A_0);
        z.ket = z.c;
        'lab0: {
            match among_var {
                1 => {
                    z.replace("ĉ")?;
                }
                2 => {
                    z.replace("ĝ")?;
                }
                3 => {
                    z.replace("ĥ")?;
                }
                4 => {
                    z.replace("ĵ")?;
                }
                5 => {
                    z.replace("ŝ")?;
                }
                6 => {
                    z.replace("ŭ")?;
                }
                7 => {
                    z.replace("a")?;
                    b_foreign = true;
                }
                8 => {
                    z.replace("e")?;
                    b_foreign = true;
                }
                9 => {
                    z.replace("i")?;
                    b_foreign = true;
                }
                10 => {
                    z.replace("o")?;
                    b_foreign = true;
                }
                11 => {
                    z.replace("u")?;
                    b_foreign = true;
                }
                12 => {
                    b_foreign = true;
                }
                13 => {
                    b_foreign = false;
                }
                14 => {
                    let ret = z.skip(1);
                    if ret < 0 {
                        break 'lab0;
                    }
                    z.c = ret;
                }
                _ => {}
            }
            continue 'loop1;
        }
        z.c = v_1;
        break 'loop1;
    }
    Ok(!b_foreign)
}

fn r_initial_apostrophe(z: &mut Word) -> Stem {
    z.bra = z.c;
    if z.c == z.l || z.at(z.c) != b'\'' {
        return Ok(false);
    }
    z.c += 1;
    z.ket = z.c;
    if !z.starts("st") {
        return Ok(false);
    }
    if z.c >= z.l || z.at(z.c) >> 5 != 3 || ((2130434 >> (z.at(z.c) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    if z.among(A_1) == 0 {
        return Ok(false);
    }
    if z.c < z.l {
        return Ok(false);
    }
    z.replace("e")?;
    Ok(true)
}

fn r_pronoun(z: &mut Word) -> Stem {
    z.ket = z.c;
    {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.c <= z.lb || z.at(z.c - 1) != b'n' {
                z.c = z.l - v_1;
                break 'lab0;
            }
            z.c -= 1;
        }
    }
    z.bra = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) != 105 {
        return Ok(false);
    }
    if z.among_back(A_2) == 0 {
        return Ok(false);
    }
    'once1: {
        let v_2 = z.l - z.c;
        'lab1: {
            if z.c > z.lb {
                break 'lab1;
            }
            break 'once1;
        }
        z.c = z.l - v_2;
        if z.c <= z.lb || z.at(z.c - 1) != b'-' {
            return Ok(false);
        }
        z.c -= 1;
    }
    z.delete()?;
    Ok(true)
}

fn r_final_apostrophe(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || z.at(z.c - 1) != b'\'' {
        return Ok(false);
    }
    z.c -= 1;
    z.bra = z.c;
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.c <= z.lb || z.at(z.c - 1) != b'l' {
                break 'lab0;
            }
            z.c -= 1;
            if z.c > z.lb {
                break 'lab0;
            }
            z.replace("a")?;
            break 'once1;
        }
        z.c = z.l - v_1;
        'lab1: {
            if !z.ends("un") {
                break 'lab1;
            }
            if z.c > z.lb {
                break 'lab1;
            }
            z.replace("u")?;
            break 'once1;
        }
        z.c = z.l - v_1;
        'lab2: {
            if z.c - 2 <= z.lb
                || z.at(z.c - 1) >> 5 != 3
                || ((68438676 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                break 'lab2;
            }
            if z.among_back(A_3) == 0 {
                break 'lab2;
            }
            'once2: {
                let v_2 = z.l - z.c;
                'lab3: {
                    if z.c > z.lb {
                        break 'lab3;
                    }
                    break 'once2;
                }
                z.c = z.l - v_2;
                if z.c <= z.lb || z.at(z.c - 1) != b'-' {
                    break 'lab2;
                }
                z.c -= 1;
            }
            z.replace("aŭ")?;
            break 'once1;
        }
        z.c = z.l - v_1;
        z.replace("o")?;
    }
    Ok(true)
}

fn r_ujn_suffix(z: &mut Word) -> Stem {
    z.ket = z.c;
    {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.c <= z.lb || z.at(z.c - 1) != b'n' {
                z.c = z.l - v_1;
                break 'lab0;
            }
            z.c -= 1;
        }
    }
    {
        let v_2 = z.l - z.c;
        'lab1: {
            if z.c <= z.lb || z.at(z.c - 1) != b'j' {
                z.c = z.l - v_2;
                break 'lab1;
            }
            z.c -= 1;
        }
    }
    z.bra = z.c;
    if z.c - 2 <= z.lb || z.at(z.c - 1) != 117 {
        return Ok(false);
    }
    if z.among_back(A_4) == 0 {
        return Ok(false);
    }
    'once1: {
        let v_3 = z.l - z.c;
        'lab2: {
            if z.c > z.lb {
                break 'lab2;
            }
            break 'once1;
        }
        z.c = z.l - v_3;
        if z.c <= z.lb || z.at(z.c - 1) != b'-' {
            return Ok(false);
        }
        z.c -= 1;
    }
    z.delete()?;
    Ok(true)
}

fn r_uninflected(z: &mut Word) -> Stem {
    if z.c - 2 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((2672162 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
    {
        return Ok(false);
    }
    if z.among_back(A_5) == 0 {
        return Ok(false);
    }
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.c > z.lb {
                break 'lab0;
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        if z.c <= z.lb || z.at(z.c - 1) != b'-' {
            return Ok(false);
        }
        z.c -= 1;
    }
    Ok(true)
}

fn r_merged_numeral(z: &mut Word) -> Stem {
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 105 && z.at(z.c - 1) != 117) {
        return Ok(false);
    }
    if z.among_back(A_6) == 0 {
        return Ok(false);
    }
    if z.c - 2 <= z.lb || (z.at(z.c - 1) != 107 && z.at(z.c - 1) != 116) {
        return Ok(false);
    }
    Ok(z.among_back(A_7) != 0)
}

fn r_correlative(z: &mut Word) -> Stem {
    z.ket = z.c;
    z.bra = z.c;
    {
        let v_1 = z.l - z.c;
        'once1: {
            let v_2 = z.l - z.c;
            {
                let v_3 = z.l - z.c;
                'lab1: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'n' {
                        z.c = z.l - v_3;
                        break 'lab1;
                    }
                    z.c -= 1;
                }
            }
            z.bra = z.c;
            'lab0: {
                if z.c <= z.lb || z.at(z.c - 1) != b'e' {
                    break 'lab0;
                }
                z.c -= 1;
                break 'once1;
            }
            z.c = z.l - v_2;
            {
                let v_4 = z.l - z.c;
                'lab2: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'n' {
                        z.c = z.l - v_4;
                        break 'lab2;
                    }
                    z.c -= 1;
                }
            }
            {
                let v_5 = z.l - z.c;
                'lab3: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'j' {
                        z.c = z.l - v_5;
                        break 'lab3;
                    }
                    z.c -= 1;
                }
            }
            z.bra = z.c;
            if z.inside_back(G_AOU, 97, 117, false) != 0 {
                return Ok(false);
            }
        }
        if z.c <= z.lb || z.at(z.c - 1) != b'i' {
            return Ok(false);
        }
        z.c -= 1;
        {
            let v_6 = z.l - z.c;
            'lab4: {
                if z.among_back(A_8) == 0 {
                    z.c = z.l - v_6;
                    break 'lab4;
                }
            }
        }
        'once2: {
            let v_7 = z.l - z.c;
            'lab5: {
                if z.c > z.lb {
                    break 'lab5;
                }
                break 'once2;
            }
            z.c = z.l - v_7;
            if z.c <= z.lb || z.at(z.c - 1) != b'-' {
                return Ok(false);
            }
            z.c -= 1;
        }
        z.c = z.l - v_1;
    }
    z.delete()?;
    Ok(true)
}

fn r_long_word(z: &mut Word) -> Stem {
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            {
                for _ in 0..2 {
                    {
                        let ret = z.outside_back(G_VOWEL, 97, 117, true);
                        if ret < 0 {
                            break 'lab0;
                        }
                        z.c -= ret;
                    }
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        'lab1: {
            'loop2: loop {
                'lab2: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'-' {
                        break 'lab2;
                    }
                    z.c -= 1;
                    break 'loop2;
                }
                {
                    let ret = z.skip_back(1);
                    if ret < 0 {
                        break 'lab1;
                    }
                    z.c = ret;
                }
            }
            {
                let ret = z.skip_back(1);
                if ret < 0 {
                    break 'lab1;
                }
                z.c = ret;
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        {
            let ret = z.outside_back(G_DIGIT, 48, 57, true);
            if ret < 0 {
                return Ok(false);
            }
            z.c -= ret;
        }
    }
    Ok(true)
}

fn r_standard_suffix(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((2672162 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among_back(A_9);
    if among_var == 0 {
        return Ok(false);
    }
    if among_var == 1 {
        {
            let v_1 = z.l - z.c;
            'once2: {
                let v_2 = z.l - z.c;
                'lab0: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'-' {
                        break 'lab0;
                    }
                    z.c -= 1;
                    break 'once2;
                }
                z.c = z.l - v_2;
                if z.inside_back(G_DIGIT, 48, 57, false) != 0 {
                    return Ok(false);
                }
            }
            z.c = z.l - v_1;
        }
    }
    {
        let v_3 = z.l - z.c;
        'lab1: {
            if z.c <= z.lb || z.at(z.c - 1) != b'-' {
                z.c = z.l - v_3;
                break 'lab1;
            }
            z.c -= 1;
        }
    }
    z.bra = z.c;
    z.delete()?;
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    {
        let v_1 = z.c;
        if !r_canonical_form(z)? {
            return Ok(false);
        }
        z.c = v_1;
    }
    {
        let v_2 = z.c;
        r_initial_apostrophe(z)?;
        z.c = v_2;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        let v_3 = z.l - z.c;
        'lab0: {
            if !r_pronoun(z)? {
                break 'lab0;
            }
            return Ok(false);
        }
        z.c = z.l - v_3;
    }
    {
        let v_4 = z.l - z.c;
        r_final_apostrophe(z)?;
        z.c = z.l - v_4;
    }
    {
        let v_5 = z.l - z.c;
        'lab1: {
            if !r_correlative(z)? {
                break 'lab1;
            }
            return Ok(false);
        }
        z.c = z.l - v_5;
    }
    {
        let v_6 = z.l - z.c;
        'lab2: {
            if !r_uninflected(z)? {
                break 'lab2;
            }
            return Ok(false);
        }
        z.c = z.l - v_6;
    }
    {
        let v_7 = z.l - z.c;
        'lab3: {
            if !r_merged_numeral(z)? {
                break 'lab3;
            }
            return Ok(false);
        }
        z.c = z.l - v_7;
    }
    {
        let v_8 = z.l - z.c;
        'lab4: {
            if !r_ujn_suffix(z)? {
                break 'lab4;
            }
            return Ok(false);
        }
        z.c = z.l - v_8;
    }
    {
        let v_9 = z.l - z.c;
        if !r_long_word(z)? {
            return Ok(false);
        }
        z.c = z.l - v_9;
    }
    if !r_standard_suffix(z)? {
        return Ok(false);
    }
    z.c = z.lb;
    Ok(true)
}

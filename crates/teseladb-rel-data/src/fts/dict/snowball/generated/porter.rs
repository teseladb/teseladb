//! The stemmer `porter`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] =
    &[Among("s", 0, 3, 0), Among("ies", -1, 2, 0), Among("sses", -2, 1, 0), Among("ss", -3, -1, 0)];
static A_1: &[Among] = &[
    Among("", 0, 3, 0),
    Among("bb", -1, 2, 0),
    Among("dd", -2, 2, 0),
    Among("ff", -3, 2, 0),
    Among("gg", -4, 2, 0),
    Among("bl", -5, 1, 0),
    Among("mm", -6, 2, 0),
    Among("nn", -7, 2, 0),
    Among("pp", -8, 2, 0),
    Among("rr", -9, 2, 0),
    Among("at", -10, 1, 0),
    Among("tt", -11, 2, 0),
    Among("iz", -12, 1, 0),
];
static A_2: &[Among] = &[Among("ed", 0, 2, 0), Among("eed", -1, 1, 0), Among("ing", 0, 2, 0)];
static A_3: &[Among] = &[
    Among("anci", 0, 3, 0),
    Among("enci", 0, 2, 0),
    Among("abli", 0, 4, 0),
    Among("eli", 0, 6, 0),
    Among("alli", 0, 9, 0),
    Among("ousli", 0, 11, 0),
    Among("entli", 0, 5, 0),
    Among("aliti", 0, 9, 0),
    Among("biliti", 0, 13, 0),
    Among("iviti", 0, 12, 0),
    Among("tional", 0, 1, 0),
    Among("ational", -1, 8, 0),
    Among("alism", 0, 9, 0),
    Among("ation", 0, 8, 0),
    Among("ization", -1, 7, 0),
    Among("izer", 0, 7, 0),
    Among("ator", 0, 8, 0),
    Among("iveness", 0, 12, 0),
    Among("fulness", 0, 10, 0),
    Among("ousness", 0, 11, 0),
];
static A_4: &[Among] = &[
    Among("icate", 0, 2, 0),
    Among("ative", 0, 3, 0),
    Among("alize", 0, 1, 0),
    Among("iciti", 0, 2, 0),
    Among("ical", 0, 2, 0),
    Among("ful", 0, 3, 0),
    Among("ness", 0, 3, 0),
];
static A_5: &[Among] = &[
    Among("ic", 0, 1, 0),
    Among("ance", 0, 1, 0),
    Among("ence", 0, 1, 0),
    Among("able", 0, 1, 0),
    Among("ible", 0, 1, 0),
    Among("ate", 0, 1, 0),
    Among("ive", 0, 1, 0),
    Among("ize", 0, 1, 0),
    Among("iti", 0, 1, 0),
    Among("al", 0, 1, 0),
    Among("ism", 0, 1, 0),
    Among("ion", 0, 2, 0),
    Among("er", 0, 1, 0),
    Among("ous", 0, 1, 0),
    Among("ant", 0, 1, 0),
    Among("ent", 0, 1, 0),
    Among("ment", -1, 1, 0),
    Among("ement", -1, 1, 0),
    Among("ou", 0, 1, 0),
];
static G_V: &[u8] = &[17, 65, 16, 1];
static G_V_WXY: &[u8] = &[1, 17, 65, 208, 1];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_p1: i32,
}

fn r_shortv(z: &mut Word) -> Stem {
    if z.outside_back(G_V_WXY, 89, 121, false) != 0 {
        return Ok(false);
    }
    if z.inside_back(G_V, 97, 121, false) != 0 {
        return Ok(false);
    }
    Ok(z.outside_back(G_V, 97, 121, false) == 0)
}

fn r_r1(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p1 <= z.c)
}

fn r_r2(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p2 <= z.c)
}

fn r_step_1a(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || z.at(z.c - 1) != 115 {
        return Ok(false);
    }
    let among_var = z.among_back(A_0);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.replace("ss")?;
        }
        2 => {
            z.replace("i")?;
        }
        3 => {
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_1b(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 100 && z.at(z.c - 1) != 103) {
        return Ok(false);
    }
    let mut among_var = z.among_back(A_2);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("ee")?;
        }
        2 => {
            {
                let v_1 = z.l - z.c;
                {
                    let ret = z.outside_back(G_V, 97, 121, true);
                    if ret < 0 {
                        return Ok(false);
                    }
                    z.c -= ret;
                }
                z.c = z.l - v_1;
            }
            z.delete()?;
            {
                let v_2 = z.l - z.c;
                if z.c - 1 <= z.lb
                    || z.at(z.c - 1) >> 5 != 3
                    || ((68514004 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                {
                    among_var = 3;
                } else {
                    among_var = z.among_back(A_1);
                }
                z.c = z.l - v_2;
            }
            match among_var {
                1 => {
                    let saved_c = z.c;
                    z.insert(z.c, z.c, "e")?;
                    z.c = saved_c;
                }
                2 => {
                    z.ket = z.c;
                    {
                        let ret = z.skip_back(1);
                        if ret < 0 {
                            return Ok(false);
                        }
                        z.c = ret;
                    }
                    z.bra = z.c;
                    z.delete()?;
                }
                3 => {
                    if z.c != l.i_p1 {
                        return Ok(false);
                    }
                    {
                        let v_3 = z.l - z.c;
                        if !r_shortv(z)? {
                            return Ok(false);
                        }
                        z.c = z.l - v_3;
                    }
                    {
                        let saved_c = z.c;
                        z.insert(z.c, z.c, "e")?;
                        z.c = saved_c;
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_1c(z: &mut Word) -> Stem {
    z.ket = z.c;
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.c <= z.lb || z.at(z.c - 1) != b'y' {
                break 'lab0;
            }
            z.c -= 1;
            break 'once1;
        }
        z.c = z.l - v_1;
        if z.c <= z.lb || z.at(z.c - 1) != b'Y' {
            return Ok(false);
        }
        z.c -= 1;
    }
    z.bra = z.c;
    {
        let ret = z.outside_back(G_V, 97, 121, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c -= ret;
    }
    z.replace("i")?;
    Ok(true)
}

fn r_step_2(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 2 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((815616 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among_back(A_3);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r1(z, l)? {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.replace("tion")?;
        }
        2 => {
            z.replace("ence")?;
        }
        3 => {
            z.replace("ance")?;
        }
        4 => {
            z.replace("able")?;
        }
        5 => {
            z.replace("ent")?;
        }
        6 => {
            z.replace("e")?;
        }
        7 => {
            z.replace("ize")?;
        }
        8 => {
            z.replace("ate")?;
        }
        9 => {
            z.replace("al")?;
        }
        10 => {
            z.replace("ful")?;
        }
        11 => {
            z.replace("ous")?;
        }
        12 => {
            z.replace("ive")?;
        }
        13 => {
            z.replace("ble")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_3(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 2 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((528928 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among_back(A_4);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r1(z, l)? {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.replace("al")?;
        }
        2 => {
            z.replace("ic")?;
        }
        3 => {
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_4(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((3961384 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
    {
        return Ok(false);
    }
    let among_var = z.among_back(A_5);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r2(z, l)? {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => {
            'once2: {
                let v_1 = z.l - z.c;
                'lab0: {
                    if z.c <= z.lb || z.at(z.c - 1) != b's' {
                        break 'lab0;
                    }
                    z.c -= 1;
                    break 'once2;
                }
                z.c = z.l - v_1;
                if z.c <= z.lb || z.at(z.c - 1) != b't' {
                    return Ok(false);
                }
                z.c -= 1;
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_5a(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || z.at(z.c - 1) != b'e' {
        return Ok(false);
    }
    z.c -= 1;
    z.bra = z.c;
    'once1: {
        'lab0: {
            if !r_r2(z, l)? {
                break 'lab0;
            }
            break 'once1;
        }
        if !r_r1(z, l)? {
            return Ok(false);
        }
        {
            let v_1 = z.l - z.c;
            'lab1: {
                if !r_shortv(z)? {
                    break 'lab1;
                }
                return Ok(false);
            }
            z.c = z.l - v_1;
        }
    }
    z.delete()?;
    Ok(true)
}

fn r_step_5b(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || z.at(z.c - 1) != b'l' {
        return Ok(false);
    }
    z.c -= 1;
    z.bra = z.c;
    if !r_r2(z, l)? {
        return Ok(false);
    }
    if z.c <= z.lb || z.at(z.c - 1) != b'l' {
        return Ok(false);
    }
    z.c -= 1;
    z.delete()?;
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    let mut b_y_found;
    b_y_found = false;
    {
        let v_1 = z.c;
        z.bra = z.c;
        'lab0: {
            if z.c == z.l || z.at(z.c) != b'y' {
                break 'lab0;
            }
            z.c += 1;
            z.ket = z.c;
            z.replace("Y")?;
            b_y_found = true;
        }
        z.c = v_1;
    }
    {
        let v_2 = z.c;
        'loop1: loop {
            let v_3 = z.c;
            'lab2: {
                'loop2: loop {
                    let v_4 = z.c;
                    'lab3: {
                        if z.inside(G_V, 97, 121, false) != 0 {
                            break 'lab3;
                        }
                        z.bra = z.c;
                        if z.c == z.l || z.at(z.c) != b'y' {
                            break 'lab3;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        z.c = v_4;
                        break 'loop2;
                    }
                    z.c = v_4;
                    {
                        let ret = z.skip(1);
                        if ret < 0 {
                            break 'lab2;
                        }
                        z.c = ret;
                    }
                }
                z.replace("Y")?;
                b_y_found = true;
                continue 'loop1;
            }
            z.c = v_3;
            break 'loop1;
        }
        z.c = v_2;
    }
    l.i_p1 = z.l;
    l.i_p2 = z.l;
    {
        let v_5 = z.c;
        'lab4: {
            {
                let ret = z.outside(G_V, 97, 121, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 121, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            l.i_p1 = z.c;
            {
                let ret = z.outside(G_V, 97, 121, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 121, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            l.i_p2 = z.c;
        }
        z.c = v_5;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        let v_6 = z.l - z.c;
        r_step_1a(z)?;
        z.c = z.l - v_6;
    }
    {
        let v_7 = z.l - z.c;
        r_step_1b(z, l)?;
        z.c = z.l - v_7;
    }
    {
        let v_8 = z.l - z.c;
        r_step_1c(z)?;
        z.c = z.l - v_8;
    }
    {
        let v_9 = z.l - z.c;
        r_step_2(z, l)?;
        z.c = z.l - v_9;
    }
    {
        let v_10 = z.l - z.c;
        r_step_3(z, l)?;
        z.c = z.l - v_10;
    }
    {
        let v_11 = z.l - z.c;
        r_step_4(z, l)?;
        z.c = z.l - v_11;
    }
    {
        let v_12 = z.l - z.c;
        r_step_5a(z, l)?;
        z.c = z.l - v_12;
    }
    {
        let v_13 = z.l - z.c;
        r_step_5b(z, l)?;
        z.c = z.l - v_13;
    }
    z.c = z.lb;
    {
        let v_14 = z.c;
        'lab5: {
            if !b_y_found {
                break 'lab5;
            }
            'loop3: loop {
                let v_15 = z.c;
                'lab6: {
                    'loop4: loop {
                        let v_16 = z.c;
                        z.bra = z.c;
                        'lab7: {
                            if z.c == z.l || z.at(z.c) != b'Y' {
                                break 'lab7;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            z.c = v_16;
                            break 'loop4;
                        }
                        z.c = v_16;
                        {
                            let ret = z.skip(1);
                            if ret < 0 {
                                break 'lab6;
                            }
                            z.c = ret;
                        }
                    }
                    z.replace("y")?;
                    continue 'loop3;
                }
                z.c = v_15;
                break 'loop3;
            }
        }
        z.c = v_14;
    }
    Ok(true)
}

//! The stemmer `english`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("arsen", 0, -1, 0),
    Among("commun", 0, -1, 0),
    Among("emerg", 0, -1, 0),
    Among("gener", 0, -1, 0),
    Among("inter", 0, -1, 0),
    Among("later", 0, -1, 0),
    Among("organ", 0, -1, 0),
    Among("past", 0, -1, 0),
    Among("univers", 0, -1, 0),
];
static A_1: &[Among] = &[Among("'", 0, 1, 0), Among("'s'", -1, 1, 0), Among("'s", 0, 1, 0)];
static A_2: &[Among] = &[
    Among("ied", 0, 2, 0),
    Among("s", 0, 3, 0),
    Among("ies", -1, 2, 0),
    Among("sses", -2, 1, 0),
    Among("ss", -3, -1, 0),
    Among("us", -4, -1, 0),
];
static A_3: &[Among] = &[Among("succ", 0, 1, 0), Among("proc", 0, 1, 0), Among("exc", 0, 1, 0)];
static A_4: &[Among] = &[
    Among("even", 0, 2, 0),
    Among("cann", 0, 2, 0),
    Among("inn", 0, 2, 0),
    Among("earr", 0, 2, 0),
    Among("herr", 0, 2, 0),
    Among("out", 0, 2, 0),
    Among("y", 0, 1, 0),
];
static A_5: &[Among] = &[
    Among("", 0, -1, 0),
    Among("ed", -1, 2, 0),
    Among("eed", -1, 1, 0),
    Among("ing", -3, 3, 0),
    Among("edly", -4, 2, 0),
    Among("eedly", -1, 1, 0),
    Among("ingly", -6, 2, 0),
];
static A_6: &[Among] = &[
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
static A_7: &[Among] = &[
    Among("anci", 0, 3, 0),
    Among("enci", 0, 2, 0),
    Among("ogi", 0, 14, 0),
    Among("li", 0, 16, 0),
    Among("bli", -1, 12, 0),
    Among("abli", -1, 4, 0),
    Among("alli", -3, 8, 0),
    Among("fulli", -4, 9, 0),
    Among("lessli", -5, 15, 0),
    Among("ousli", -6, 10, 0),
    Among("entli", -7, 5, 0),
    Among("aliti", 0, 8, 0),
    Among("biliti", 0, 12, 0),
    Among("iviti", 0, 11, 0),
    Among("tional", 0, 1, 0),
    Among("ational", -1, 7, 0),
    Among("alism", 0, 8, 0),
    Among("ation", 0, 7, 0),
    Among("ization", -1, 6, 0),
    Among("izer", 0, 6, 0),
    Among("ator", 0, 7, 0),
    Among("iveness", 0, 11, 0),
    Among("fulness", 0, 9, 0),
    Among("ousness", 0, 10, 0),
    Among("ogist", 0, 13, 0),
];
static A_8: &[Among] = &[
    Among("icate", 0, 4, 0),
    Among("ative", 0, 6, 0),
    Among("alize", 0, 3, 0),
    Among("iciti", 0, 4, 0),
    Among("ical", 0, 4, 0),
    Among("tional", 0, 1, 0),
    Among("ational", -1, 2, 0),
    Among("ful", 0, 5, 0),
    Among("ness", 0, 5, 0),
];
static A_9: &[Among] = &[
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
];
static A_10: &[Among] = &[Among("e", 0, 1, 0), Among("l", 0, 2, 0)];
static A_11: &[Among] = &[
    Among("andes", 0, -1, 0),
    Among("atlas", 0, -1, 0),
    Among("bias", 0, -1, 0),
    Among("cosmos", 0, -1, 0),
    Among("early", 0, 6, 0),
    Among("gently", 0, 4, 0),
    Among("howe", 0, -1, 0),
    Among("idly", 0, 3, 0),
    Among("news", 0, -1, 0),
    Among("only", 0, 7, 0),
    Among("singly", 0, 8, 0),
    Among("skies", 0, 2, 0),
    Among("skis", 0, 1, 0),
    Among("sky", 0, -1, 0),
    Among("ugly", 0, 5, 0),
];
static G_AEO: &[u8] = &[17, 64];
static G_V: &[u8] = &[17, 65, 16, 1];
static G_V_WXY: &[u8] = &[1, 17, 65, 208, 1];
static G_VALID_LI: &[u8] = &[55, 141, 2];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_p1: i32,
    b_y_found: bool,
}

fn r_prelude(z: &mut Word, l: &mut Local) -> Stem {
    l.b_y_found = false;
    {
        let v_1 = z.c;
        z.bra = z.c;
        'lab0: {
            if z.c == z.l || z.at(z.c) != b'\'' {
                break 'lab0;
            }
            z.c += 1;
            z.ket = z.c;
            z.delete()?;
        }
        z.c = v_1;
    }
    {
        let v_2 = z.c;
        z.bra = z.c;
        'lab1: {
            if z.c == z.l || z.at(z.c) != b'y' {
                break 'lab1;
            }
            z.c += 1;
            z.ket = z.c;
            z.replace("Y")?;
            l.b_y_found = true;
        }
        z.c = v_2;
    }
    {
        let v_3 = z.c;
        'loop1: loop {
            let v_4 = z.c;
            'lab3: {
                'loop2: loop {
                    let v_5 = z.c;
                    'lab4: {
                        if z.inside(G_V, 97, 121, false) != 0 {
                            break 'lab4;
                        }
                        z.bra = z.c;
                        if z.c == z.l || z.at(z.c) != b'y' {
                            break 'lab4;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        z.c = v_5;
                        break 'loop2;
                    }
                    z.c = v_5;
                    {
                        let ret = z.skip(1);
                        if ret < 0 {
                            break 'lab3;
                        }
                        z.c = ret;
                    }
                }
                z.replace("Y")?;
                l.b_y_found = true;
                continue 'loop1;
            }
            z.c = v_4;
            break 'loop1;
        }
        z.c = v_3;
    }
    Ok(true)
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    l.i_p1 = z.l;
    l.i_p2 = z.l;
    {
        let v_1 = z.c;
        'lab0: {
            'once1: {
                let v_2 = z.c;
                'lab1: {
                    if z.c + 3 >= z.l
                        || z.at(z.c + 3) >> 5 != 3
                        || ((5513250 >> (z.at(z.c + 3) & 0x1f)) & 1) == 0
                    {
                        break 'lab1;
                    }
                    if z.among(A_0) == 0 {
                        break 'lab1;
                    }
                    break 'once1;
                }
                z.c = v_2;
                {
                    let ret = z.outside(G_V, 97, 121, true);
                    if ret < 0 {
                        break 'lab0;
                    }
                    z.c += ret;
                }
                {
                    let ret = z.inside(G_V, 97, 121, true);
                    if ret < 0 {
                        break 'lab0;
                    }
                    z.c += ret;
                }
            }
            l.i_p1 = z.c;
            {
                let ret = z.outside(G_V, 97, 121, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 121, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            l.i_p2 = z.c;
        }
        z.c = v_1;
    }
    Ok(true)
}

fn r_shortv(z: &mut Word) -> Stem {
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.outside_back(G_V_WXY, 89, 121, false) != 0 {
                break 'lab0;
            }
            if z.inside_back(G_V, 97, 121, false) != 0 {
                break 'lab0;
            }
            if z.outside_back(G_V, 97, 121, false) != 0 {
                break 'lab0;
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        'lab1: {
            if z.outside_back(G_V, 97, 121, false) != 0 {
                break 'lab1;
            }
            if z.inside_back(G_V, 97, 121, false) != 0 {
                break 'lab1;
            }
            if z.c > z.lb {
                break 'lab1;
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        if !z.ends("past") {
            return Ok(false);
        }
    }
    Ok(true)
}

fn r_r1(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p1 <= z.c)
}

fn r_r2(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p2 <= z.c)
}

fn r_step_1a(z: &mut Word) -> Stem {
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if z.c <= z.lb || (z.at(z.c - 1) != 39 && z.at(z.c - 1) != 115) {
                z.c = z.l - v_1;
                break 'lab0;
            }
            if z.among_back(A_1) == 0 {
                z.c = z.l - v_1;
                break 'lab0;
            }
            z.bra = z.c;
            z.delete()?;
        }
    }
    z.ket = z.c;
    if z.c <= z.lb || (z.at(z.c - 1) != 100 && z.at(z.c - 1) != 115) {
        return Ok(false);
    }
    let among_var = z.among_back(A_2);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.replace("ss")?;
        }
        2 => 'once2: {
            let v_2 = z.l - z.c;
            'lab1: {
                {
                    let ret = z.skip_back(2);
                    if ret < 0 {
                        break 'lab1;
                    }
                    z.c = ret;
                }
                z.replace("i")?;
                break 'once2;
            }
            z.c = z.l - v_2;
            z.replace("ie")?;
        }
        3 => {
            {
                let ret = z.skip_back(1);
                if ret < 0 {
                    return Ok(false);
                }
                z.c = ret;
            }
            {
                let ret = z.outside_back(G_V, 97, 121, true);
                if ret < 0 {
                    return Ok(false);
                }
                z.c -= ret;
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_1b(z: &mut Word, l: &mut Local) -> Stem {
    let mut among_var;
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((33554576 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
    {
        among_var = -1;
    } else {
        among_var = z.among_back(A_5);
    }
    z.bra = z.c;
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            match among_var {
                1 => {
                    let v_2 = z.l - z.c;
                    'lab1: {
                        if !r_r1(z, l)? {
                            break 'lab1;
                        }
                        'once3: {
                            let v_3 = z.l - z.c;
                            'lab2: {
                                if z.c - 2 <= z.lb || z.at(z.c - 1) != 99 {
                                    break 'lab2;
                                }
                                if z.among_back(A_3) == 0 {
                                    break 'lab2;
                                }
                                if z.c > z.lb {
                                    break 'lab2;
                                }
                                break 'once3;
                            }
                            z.c = z.l - v_3;
                            z.replace("ee")?;
                        }
                    }
                    z.c = z.l - v_2;
                }
                2 => {
                    break 'lab0;
                }
                3 => {
                    if z.c <= z.lb
                        || z.at(z.c - 1) >> 5 != 3
                        || ((34881536 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                    {
                        break 'lab0;
                    }
                    among_var = z.among_back(A_4);
                    if among_var == 0 {
                        break 'lab0;
                    }
                    match among_var {
                        1 => {
                            {
                                let v_4 = z.l - z.c;
                                if z.outside_back(G_V, 97, 121, false) != 0 {
                                    break 'lab0;
                                }
                                if z.c > z.lb {
                                    break 'lab0;
                                }
                                z.c = z.l - v_4;
                            }
                            z.bra = z.c;
                            z.replace("ie")?;
                        }
                        2 if z.c > z.lb => {
                            break 'lab0;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        {
            let v_5 = z.l - z.c;
            {
                let ret = z.outside_back(G_V, 97, 121, true);
                if ret < 0 {
                    return Ok(false);
                }
                z.c -= ret;
            }
            z.c = z.l - v_5;
        }
        z.delete()?;
        z.ket = z.c;
        z.bra = z.c;
        {
            let v_6 = z.l - z.c;
            if z.c - 1 <= z.lb
                || z.at(z.c - 1) >> 5 != 3
                || ((68514004 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                among_var = 3;
            } else {
                among_var = z.among_back(A_6);
            }
            match among_var {
                1 => {
                    z.replace("e")?;
                    return Ok(false);
                }
                2 => {
                    let v_7 = z.l - z.c;
                    'lab3: {
                        if z.inside_back(G_AEO, 97, 111, false) != 0 {
                            break 'lab3;
                        }
                        if z.c > z.lb {
                            break 'lab3;
                        }
                        return Ok(false);
                    }
                    z.c = z.l - v_7;
                }
                3 => {
                    if z.c != l.i_p1 {
                        return Ok(false);
                    }
                    {
                        let v_8 = z.l - z.c;
                        if !r_shortv(z)? {
                            return Ok(false);
                        }
                        z.c = z.l - v_8;
                    }
                    z.replace("e")?;
                    return Ok(false);
                }
                _ => {}
            }
            z.c = z.l - v_6;
        }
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
    if z.outside_back(G_V, 97, 121, false) != 0 {
        return Ok(false);
    }
    'lab1: {
        if z.c > z.lb {
            break 'lab1;
        }
        return Ok(false);
    }
    z.replace("i")?;
    Ok(true)
}

fn r_step_2(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((1864192 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
    {
        return Ok(false);
    }
    let among_var = z.among_back(A_7);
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
            z.replace("ize")?;
        }
        7 => {
            z.replace("ate")?;
        }
        8 => {
            z.replace("al")?;
        }
        9 => {
            z.replace("ful")?;
        }
        10 => {
            z.replace("ous")?;
        }
        11 => {
            z.replace("ive")?;
        }
        12 => {
            z.replace("ble")?;
        }
        13 => {
            z.replace("og")?;
        }
        14 => {
            if z.c <= z.lb || z.at(z.c - 1) != b'l' {
                return Ok(false);
            }
            z.c -= 1;
            z.replace("og")?;
        }
        15 => {
            z.replace("less")?;
        }
        16 => {
            if z.inside_back(G_VALID_LI, 99, 116, false) != 0 {
                return Ok(false);
            }
            z.delete()?;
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
    let among_var = z.among_back(A_8);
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
            z.replace("ate")?;
        }
        3 => {
            z.replace("al")?;
        }
        4 => {
            z.replace("ic")?;
        }
        5 => {
            z.delete()?;
        }
        6 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_4(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((1864232 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
    {
        return Ok(false);
    }
    let among_var = z.among_back(A_9);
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

fn r_step_5(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || (z.at(z.c - 1) != 101 && z.at(z.c - 1) != 108) {
        return Ok(false);
    }
    let among_var = z.among_back(A_10);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            'once2: {
                'lab0: {
                    if !r_r2(z, l)? {
                        break 'lab0;
                    }
                    break 'once2;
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
        }
        2 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            if z.c <= z.lb || z.at(z.c - 1) != b'l' {
                return Ok(false);
            }
            z.c -= 1;
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_exception1(z: &mut Word) -> Stem {
    z.bra = z.c;
    if z.c + 2 >= z.l || z.at(z.c + 2) >> 5 != 3 || ((42750482 >> (z.at(z.c + 2) & 0x1f)) & 1) == 0
    {
        return Ok(false);
    }
    let among_var = z.among(A_11);
    if among_var == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    if z.c < z.l {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.replace("ski")?;
        }
        2 => {
            z.replace("sky")?;
        }
        3 => {
            z.replace("idl")?;
        }
        4 => {
            z.replace("gentl")?;
        }
        5 => {
            z.replace("ugli")?;
        }
        6 => {
            z.replace("earli")?;
        }
        7 => {
            z.replace("onli")?;
        }
        8 => {
            z.replace("singl")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_postlude(z: &mut Word, l: &mut Local) -> Stem {
    if !l.b_y_found {
        return Ok(false);
    }
    'loop1: loop {
        let v_1 = z.c;
        'lab0: {
            'loop2: loop {
                let v_2 = z.c;
                z.bra = z.c;
                'lab1: {
                    if z.c == z.l || z.at(z.c) != b'Y' {
                        break 'lab1;
                    }
                    z.c += 1;
                    z.ket = z.c;
                    z.c = v_2;
                    break 'loop2;
                }
                z.c = v_2;
                {
                    let ret = z.skip(1);
                    if ret < 0 {
                        break 'lab0;
                    }
                    z.c = ret;
                }
            }
            z.replace("y")?;
            continue 'loop1;
        }
        z.c = v_1;
        break 'loop1;
    }
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    'once1: {
        let v_1 = z.c;
        'lab0: {
            if !r_exception1(z)? {
                break 'lab0;
            }
            break 'once1;
        }
        z.c = v_1;
        'lab1: {
            {
                let v_2 = z.c;
                'lab2: {
                    {
                        let ret = z.skip(3);
                        if ret < 0 {
                            break 'lab2;
                        }
                        z.c = ret;
                    }
                    break 'lab1;
                }
                z.c = v_2;
            }
            break 'once1;
        }
        z.c = v_1;
        r_prelude(z, l)?;
        r_mark_regions(z, l)?;
        z.lb = z.c;
        z.c = z.l;
        {
            let v_3 = z.l - z.c;
            r_step_1a(z)?;
            z.c = z.l - v_3;
        }
        {
            let v_4 = z.l - z.c;
            r_step_1b(z, l)?;
            z.c = z.l - v_4;
        }
        {
            let v_5 = z.l - z.c;
            r_step_1c(z)?;
            z.c = z.l - v_5;
        }
        {
            let v_6 = z.l - z.c;
            r_step_2(z, l)?;
            z.c = z.l - v_6;
        }
        {
            let v_7 = z.l - z.c;
            r_step_3(z, l)?;
            z.c = z.l - v_7;
        }
        {
            let v_8 = z.l - z.c;
            r_step_4(z, l)?;
            z.c = z.l - v_8;
        }
        {
            let v_9 = z.l - z.c;
            r_step_5(z, l)?;
            z.c = z.l - v_9;
        }
        z.c = z.lb;
        {
            let v_10 = z.c;
            r_postlude(z, l)?;
            z.c = v_10;
        }
    }
    Ok(true)
}

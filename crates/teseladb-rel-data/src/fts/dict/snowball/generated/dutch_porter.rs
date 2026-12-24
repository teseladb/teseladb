//! The stemmer `dutch_porter`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("", 0, 6, 0),
    Among("á", -1, 1, 0),
    Among("ä", -2, 1, 0),
    Among("é", -3, 2, 0),
    Among("ë", -4, 2, 0),
    Among("í", -5, 3, 0),
    Among("ï", -6, 3, 0),
    Among("ó", -7, 4, 0),
    Among("ö", -8, 4, 0),
    Among("ú", -9, 5, 0),
    Among("ü", -10, 5, 0),
];
static A_1: &[Among] = &[Among("", 0, 3, 0), Among("I", -1, 2, 0), Among("Y", -2, 1, 0)];
static A_2: &[Among] = &[Among("dd", 0, -1, 0), Among("kk", 0, -1, 0), Among("tt", 0, -1, 0)];
static A_3: &[Among] = &[
    Among("ene", 0, 2, 0),
    Among("se", 0, 3, 0),
    Among("en", 0, 2, 0),
    Among("heden", -1, 1, 0),
    Among("s", 0, 3, 0),
];
static A_4: &[Among] = &[
    Among("end", 0, 1, 0),
    Among("ig", 0, 2, 0),
    Among("ing", 0, 1, 0),
    Among("lijk", 0, 3, 0),
    Among("baar", 0, 4, 0),
    Among("bar", 0, 5, 0),
];
static A_5: &[Among] =
    &[Among("aa", 0, -1, 0), Among("ee", 0, -1, 0), Among("oo", 0, -1, 0), Among("uu", 0, -1, 0)];
static G_V: &[u8] = &[17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128];
static G_V_I: &[u8] = &[1, 0, 0, 17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128];
static G_V_J: &[u8] = &[17, 67, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_p1: i32,
    b_e_found: bool,
}

fn r_prelude(z: &mut Word) -> Stem {
    let mut among_var;
    {
        let v_1 = z.c;
        'loop1: loop {
            let v_2 = z.c;
            z.bra = z.c;
            if z.c + 1 >= z.l
                || z.at(z.c + 1) >> 5 != 5
                || ((340306450 >> (z.at(z.c + 1) & 0x1f)) & 1) == 0
            {
                among_var = 6;
            } else {
                among_var = z.among(A_0);
            }
            z.ket = z.c;
            'lab0: {
                match among_var {
                    1 => {
                        z.replace("a")?;
                    }
                    2 => {
                        z.replace("e")?;
                    }
                    3 => {
                        z.replace("i")?;
                    }
                    4 => {
                        z.replace("o")?;
                    }
                    5 => {
                        z.replace("u")?;
                    }
                    6 => {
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
            z.c = v_2;
            break 'loop1;
        }
        z.c = v_1;
    }
    {
        let v_3 = z.c;
        z.bra = z.c;
        'lab1: {
            if z.c == z.l || z.at(z.c) != b'y' {
                z.c = v_3;
                break 'lab1;
            }
            z.c += 1;
            z.ket = z.c;
            z.replace("Y")?;
        }
    }
    'loop3: loop {
        let v_4 = z.c;
        'lab2: {
            {
                let ret = z.outside(G_V, 97, 232, true);
                if ret < 0 {
                    break 'lab2;
                }
                z.c += ret;
            }
            {
                let v_5 = z.c;
                z.bra = z.c;
                'lab3: {
                    'once4: {
                        let v_6 = z.c;
                        'lab4: {
                            if z.c == z.l || z.at(z.c) != b'i' {
                                break 'lab4;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            {
                                let v_7 = z.c;
                                'lab5: {
                                    if z.inside(G_V, 97, 232, false) != 0 {
                                        break 'lab5;
                                    }
                                    z.replace("I")?;
                                }
                                z.c = v_7;
                            }
                            break 'once4;
                        }
                        z.c = v_6;
                        if z.c == z.l || z.at(z.c) != b'y' {
                            z.c = v_5;
                            break 'lab3;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        z.replace("Y")?;
                    }
                }
            }
            continue 'loop3;
        }
        z.c = v_4;
        break 'loop3;
    }
    Ok(true)
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    let i_x;
    l.i_p1 = z.l;
    l.i_p2 = z.l;
    {
        let v_1 = z.c;
        {
            let ret = z.skip(3);
            if ret < 0 {
                return Ok(false);
            }
            z.c = ret;
        }
        i_x = z.c;
        z.c = v_1;
    }
    {
        let ret = z.outside(G_V, 97, 232, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    {
        let ret = z.inside(G_V, 97, 232, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    l.i_p1 = z.c;
    'lab0: {
        if l.i_p1 >= i_x {
            break 'lab0;
        }
        l.i_p1 = i_x;
    }
    {
        let ret = z.outside(G_V, 97, 232, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    {
        let ret = z.inside(G_V, 97, 232, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    l.i_p2 = z.c;
    Ok(true)
}

fn r_postlude(z: &mut Word) -> Stem {
    let mut among_var;
    'loop1: loop {
        let v_1 = z.c;
        z.bra = z.c;
        if z.c >= z.l || (z.at(z.c) != 73 && z.at(z.c) != 89) {
            among_var = 3;
        } else {
            among_var = z.among(A_1);
        }
        z.ket = z.c;
        'lab0: {
            match among_var {
                1 => {
                    z.replace("y")?;
                }
                2 => {
                    z.replace("i")?;
                }
                3 => {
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
    Ok(true)
}

fn r_r1(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p1 <= z.c)
}

fn r_r2(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p2 <= z.c)
}

fn r_undouble(z: &mut Word) -> Stem {
    {
        let v_1 = z.l - z.c;
        if z.c - 1 <= z.lb
            || z.at(z.c - 1) >> 5 != 3
            || ((1050640 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            return Ok(false);
        }
        if z.among_back(A_2) == 0 {
            return Ok(false);
        }
        z.c = z.l - v_1;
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
    Ok(true)
}

fn r_e_ending(z: &mut Word, l: &mut Local) -> Stem {
    l.b_e_found = false;
    z.ket = z.c;
    if z.c <= z.lb || z.at(z.c - 1) != b'e' {
        return Ok(false);
    }
    z.c -= 1;
    z.bra = z.c;
    if !r_r1(z, l)? {
        return Ok(false);
    }
    {
        let v_1 = z.l - z.c;
        if z.outside_back(G_V, 97, 232, false) != 0 {
            return Ok(false);
        }
        z.c = z.l - v_1;
    }
    z.delete()?;
    l.b_e_found = true;
    r_undouble(z)
}

fn r_en_ending(z: &mut Word, l: &mut Local) -> Stem {
    if !r_r1(z, l)? {
        return Ok(false);
    }
    {
        let v_1 = z.l - z.c;
        if z.outside_back(G_V, 97, 232, false) != 0 {
            return Ok(false);
        }
        z.c = z.l - v_1;
        {
            let v_2 = z.l - z.c;
            'lab0: {
                if !z.ends("gem") {
                    break 'lab0;
                }
                return Ok(false);
            }
            z.c = z.l - v_2;
        }
    }
    z.delete()?;
    r_undouble(z)
}

fn r_standard_suffix(z: &mut Word, l: &mut Local) -> Stem {
    let mut among_var;
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if z.c <= z.lb
                || z.at(z.c - 1) >> 5 != 3
                || ((540704 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                break 'lab0;
            }
            among_var = z.among_back(A_3);
            if among_var == 0 {
                break 'lab0;
            }
            z.bra = z.c;
            match among_var {
                1 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    z.replace("heid")?;
                }
                2 if !r_en_ending(z, l)? => {
                    break 'lab0;
                }
                3 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    if z.outside_back(G_V_J, 97, 232, false) != 0 {
                        break 'lab0;
                    }
                    z.delete()?;
                }
                _ => {}
            }
        }
        z.c = z.l - v_1;
    }
    {
        let v_2 = z.l - z.c;
        r_e_ending(z, l)?;
        z.c = z.l - v_2;
    }
    {
        let v_3 = z.l - z.c;
        z.ket = z.c;
        'lab1: {
            if !z.ends("heid") {
                break 'lab1;
            }
            z.bra = z.c;
            if !r_r2(z, l)? {
                break 'lab1;
            }
            {
                let v_4 = z.l - z.c;
                'lab2: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'c' {
                        break 'lab2;
                    }
                    z.c -= 1;
                    break 'lab1;
                }
                z.c = z.l - v_4;
            }
            z.delete()?;
            z.ket = z.c;
            if !z.ends("en") {
                break 'lab1;
            }
            z.bra = z.c;
            if !r_en_ending(z, l)? {
                break 'lab1;
            }
        }
        z.c = z.l - v_3;
    }
    {
        let v_5 = z.l - z.c;
        z.ket = z.c;
        'lab3: {
            if z.c - 1 <= z.lb
                || z.at(z.c - 1) >> 5 != 3
                || ((264336 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                break 'lab3;
            }
            among_var = z.among_back(A_4);
            if among_var == 0 {
                break 'lab3;
            }
            z.bra = z.c;
            match among_var {
                1 => {
                    if !r_r2(z, l)? {
                        break 'lab3;
                    }
                    z.delete()?;
                    'once3: {
                        let v_6 = z.l - z.c;
                        z.ket = z.c;
                        'lab4: {
                            if !z.ends("ig") {
                                break 'lab4;
                            }
                            z.bra = z.c;
                            if !r_r2(z, l)? {
                                break 'lab4;
                            }
                            {
                                let v_7 = z.l - z.c;
                                'lab5: {
                                    if z.c <= z.lb || z.at(z.c - 1) != b'e' {
                                        break 'lab5;
                                    }
                                    z.c -= 1;
                                    break 'lab4;
                                }
                                z.c = z.l - v_7;
                            }
                            z.delete()?;
                            break 'once3;
                        }
                        z.c = z.l - v_6;
                        if !r_undouble(z)? {
                            break 'lab3;
                        }
                    }
                }
                2 => {
                    if !r_r2(z, l)? {
                        break 'lab3;
                    }
                    {
                        let v_8 = z.l - z.c;
                        'lab6: {
                            if z.c <= z.lb || z.at(z.c - 1) != b'e' {
                                break 'lab6;
                            }
                            z.c -= 1;
                            break 'lab3;
                        }
                        z.c = z.l - v_8;
                    }
                    z.delete()?;
                }
                3 => {
                    if !r_r2(z, l)? {
                        break 'lab3;
                    }
                    z.delete()?;
                    if !r_e_ending(z, l)? {
                        break 'lab3;
                    }
                }
                4 => {
                    if !r_r2(z, l)? {
                        break 'lab3;
                    }
                    z.delete()?;
                }
                5 => {
                    if !r_r2(z, l)? {
                        break 'lab3;
                    }
                    if !l.b_e_found {
                        break 'lab3;
                    }
                    z.delete()?;
                }
                _ => {}
            }
        }
        z.c = z.l - v_5;
    }
    {
        let v_9 = z.l - z.c;
        'lab7: {
            if z.outside_back(G_V_I, 73, 232, false) != 0 {
                break 'lab7;
            }
            {
                let v_10 = z.l - z.c;
                if z.c - 1 <= z.lb
                    || z.at(z.c - 1) >> 5 != 3
                    || ((2129954 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                {
                    break 'lab7;
                }
                if z.among_back(A_5) == 0 {
                    break 'lab7;
                }
                if z.outside_back(G_V, 97, 232, false) != 0 {
                    break 'lab7;
                }
                z.c = z.l - v_10;
            }
            z.ket = z.c;
            {
                let ret = z.skip_back(1);
                if ret < 0 {
                    break 'lab7;
                }
                z.c = ret;
            }
            z.bra = z.c;
            z.delete()?;
        }
        z.c = z.l - v_9;
    }
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    {
        let v_1 = z.c;
        r_prelude(z)?;
        z.c = v_1;
    }
    {
        let v_2 = z.c;
        r_mark_regions(z, l)?;
        z.c = v_2;
    }
    z.lb = z.c;
    z.c = z.l;
    r_standard_suffix(z, l)?;
    z.c = z.lb;
    {
        let v_3 = z.c;
        r_postlude(z)?;
        z.c = v_3;
    }
    Ok(true)
}

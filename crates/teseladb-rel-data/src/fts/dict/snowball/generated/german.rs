//! The stemmer `german`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("", 0, 5, 0),
    Among("ae", -1, 2, 0),
    Among("oe", -2, 3, 0),
    Among("qu", -3, -1, 0),
    Among("ue", -4, 4, 0),
    Among("ß", -5, 1, 0),
];
static A_1: &[Among] = &[
    Among("", 0, 5, 0),
    Among("U", -1, 2, 0),
    Among("Y", -2, 1, 0),
    Among("ä", -3, 3, 0),
    Among("ö", -4, 4, 0),
    Among("ü", -5, 2, 0),
];
static A_2: &[Among] = &[
    Among("e", 0, 3, 0),
    Among("em", 0, 1, 0),
    Among("en", 0, 3, 0),
    Among("erinnen", -1, 2, 0),
    Among("erin", 0, 2, 0),
    Among("ln", 0, 5, 0),
    Among("ern", 0, 2, 0),
    Among("er", 0, 2, 0),
    Among("s", 0, 4, 0),
    Among("es", -1, 3, 0),
    Among("lns", -2, 5, 0),
];
static A_3: &[Among] = &[
    Among("tick", 0, -1, 0),
    Among("plan", 0, -1, 0),
    Among("geordn", 0, -1, 0),
    Among("intern", 0, -1, 0),
    Among("tr", 0, -1, 0),
];
static A_4: &[Among] = &[
    Among("en", 0, 1, 0),
    Among("er", 0, 1, 0),
    Among("et", 0, 3, 0),
    Among("st", 0, 2, 0),
    Among("est", -1, 1, 0),
];
static A_5: &[Among] = &[Among("ig", 0, 1, 0), Among("lich", 0, 1, 0)];
static A_6: &[Among] = &[
    Among("end", 0, 1, 0),
    Among("ig", 0, 2, 0),
    Among("ung", 0, 1, 0),
    Among("lich", 0, 3, 0),
    Among("isch", 0, 2, 0),
    Among("ik", 0, 2, 0),
    Among("heit", 0, 3, 0),
    Among("keit", 0, 4, 0),
];
static G_V: &[u8] = &[17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 32, 8];
static G_ET_ENDING: &[u8] = &[1, 128, 198, 227, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128];
static G_S_ENDING: &[u8] = &[117, 30, 5];
static G_ST_ENDING: &[u8] = &[117, 30, 4];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_p1: i32,
}

fn r_prelude(z: &mut Word) -> Stem {
    let mut among_var;
    {
        let v_1 = z.c;
        'loop1: loop {
            let v_2 = z.c;
            'lab0: {
                'loop2: loop {
                    let v_3 = z.c;
                    'lab1: {
                        if z.inside(G_V, 97, 252, false) != 0 {
                            break 'lab1;
                        }
                        z.bra = z.c;
                        'once3: {
                            let v_4 = z.c;
                            'lab2: {
                                if z.c == z.l || z.at(z.c) != b'u' {
                                    break 'lab2;
                                }
                                z.c += 1;
                                z.ket = z.c;
                                if z.inside(G_V, 97, 252, false) != 0 {
                                    break 'lab2;
                                }
                                z.replace("U")?;
                                break 'once3;
                            }
                            z.c = v_4;
                            if z.c == z.l || z.at(z.c) != b'y' {
                                break 'lab1;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            if z.inside(G_V, 97, 252, false) != 0 {
                                break 'lab1;
                            }
                            z.replace("Y")?;
                        }
                        z.c = v_3;
                        break 'loop2;
                    }
                    z.c = v_3;
                    {
                        let ret = z.skip(1);
                        if ret < 0 {
                            break 'lab0;
                        }
                        z.c = ret;
                    }
                }
                continue 'loop1;
            }
            z.c = v_2;
            break 'loop1;
        }
        z.c = v_1;
    }
    'loop4: loop {
        let v_5 = z.c;
        z.bra = z.c;
        among_var = z.among(A_0);
        z.ket = z.c;
        'lab3: {
            match among_var {
                1 => {
                    z.replace("ss")?;
                }
                2 => {
                    z.replace("ä")?;
                }
                3 => {
                    z.replace("ö")?;
                }
                4 => {
                    z.replace("ü")?;
                }
                5 => {
                    let ret = z.skip(1);
                    if ret < 0 {
                        break 'lab3;
                    }
                    z.c = ret;
                }
                _ => {}
            }
            continue 'loop4;
        }
        z.c = v_5;
        break 'loop4;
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
        let ret = z.outside(G_V, 97, 252, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    {
        let ret = z.inside(G_V, 97, 252, true);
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
        let ret = z.outside(G_V, 97, 252, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    {
        let ret = z.inside(G_V, 97, 252, true);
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
        among_var = z.among(A_1);
        z.ket = z.c;
        'lab0: {
            match among_var {
                1 => {
                    z.replace("y")?;
                }
                2 => {
                    z.replace("u")?;
                }
                3 => {
                    z.replace("a")?;
                }
                4 => {
                    z.replace("o")?;
                }
                5 => {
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

fn r_standard_suffix(z: &mut Word, l: &mut Local) -> Stem {
    let mut among_var;
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if z.c <= z.lb
                || z.at(z.c - 1) >> 5 != 3
                || ((811040 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                break 'lab0;
            }
            among_var = z.among_back(A_2);
            if among_var == 0 {
                break 'lab0;
            }
            z.bra = z.c;
            if !r_r1(z, l)? {
                break 'lab0;
            }
            match among_var {
                1 => {
                    {
                        let v_2 = z.l - z.c;
                        'lab1: {
                            if !z.ends("syst") {
                                break 'lab1;
                            }
                            break 'lab0;
                        }
                        z.c = z.l - v_2;
                    }
                    z.delete()?;
                }
                2 => {
                    z.delete()?;
                }
                3 => {
                    z.delete()?;
                    {
                        let v_3 = z.l - z.c;
                        z.ket = z.c;
                        'lab2: {
                            if z.c <= z.lb || z.at(z.c - 1) != b's' {
                                z.c = z.l - v_3;
                                break 'lab2;
                            }
                            z.c -= 1;
                            z.bra = z.c;
                            if !z.ends("nis") {
                                z.c = z.l - v_3;
                                break 'lab2;
                            }
                            z.delete()?;
                        }
                    }
                }
                4 => {
                    if z.inside_back(G_S_ENDING, 98, 116, false) != 0 {
                        break 'lab0;
                    }
                    z.delete()?;
                }
                5 => {
                    z.replace("l")?;
                }
                _ => {}
            }
        }
        z.c = z.l - v_1;
    }
    {
        let v_4 = z.l - z.c;
        z.ket = z.c;
        'lab3: {
            if z.c - 1 <= z.lb
                || z.at(z.c - 1) >> 5 != 3
                || ((1327104 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                break 'lab3;
            }
            among_var = z.among_back(A_4);
            if among_var == 0 {
                break 'lab3;
            }
            z.bra = z.c;
            if !r_r1(z, l)? {
                break 'lab3;
            }
            match among_var {
                1 => {
                    z.delete()?;
                }
                2 => {
                    if z.inside_back(G_ST_ENDING, 98, 116, false) != 0 {
                        break 'lab3;
                    }
                    {
                        let ret = z.skip_back(3);
                        if ret < 0 {
                            break 'lab3;
                        }
                        z.c = ret;
                    }
                    z.delete()?;
                }
                3 => {
                    {
                        let v_5 = z.l - z.c;
                        if z.inside_back(G_ET_ENDING, 85, 228, false) != 0 {
                            break 'lab3;
                        }
                        z.c = z.l - v_5;
                    }
                    {
                        let v_6 = z.l - z.c;
                        'lab4: {
                            if z.c - 1 <= z.lb
                                || z.at(z.c - 1) >> 5 != 3
                                || ((280576 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                            {
                                break 'lab4;
                            }
                            if z.among_back(A_3) == 0 {
                                break 'lab4;
                            }
                            break 'lab3;
                        }
                        z.c = z.l - v_6;
                    }
                    z.delete()?;
                }
                _ => {}
            }
        }
        z.c = z.l - v_4;
    }
    {
        let v_7 = z.l - z.c;
        z.ket = z.c;
        'lab5: {
            if z.c - 1 <= z.lb
                || z.at(z.c - 1) >> 5 != 3
                || ((1051024 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                break 'lab5;
            }
            among_var = z.among_back(A_6);
            if among_var == 0 {
                break 'lab5;
            }
            z.bra = z.c;
            if !r_r2(z, l)? {
                break 'lab5;
            }
            match among_var {
                1 => {
                    z.delete()?;
                    {
                        let v_8 = z.l - z.c;
                        z.ket = z.c;
                        'lab6: {
                            if !z.ends("ig") {
                                z.c = z.l - v_8;
                                break 'lab6;
                            }
                            z.bra = z.c;
                            {
                                let v_9 = z.l - z.c;
                                'lab7: {
                                    if z.c <= z.lb || z.at(z.c - 1) != b'e' {
                                        break 'lab7;
                                    }
                                    z.c -= 1;
                                    z.c = z.l - v_8;
                                    break 'lab6;
                                }
                                z.c = z.l - v_9;
                            }
                            if !r_r2(z, l)? {
                                z.c = z.l - v_8;
                                break 'lab6;
                            }
                            z.delete()?;
                        }
                    }
                }
                2 => {
                    {
                        let v_10 = z.l - z.c;
                        'lab8: {
                            if z.c <= z.lb || z.at(z.c - 1) != b'e' {
                                break 'lab8;
                            }
                            z.c -= 1;
                            break 'lab5;
                        }
                        z.c = z.l - v_10;
                    }
                    z.delete()?;
                }
                3 => {
                    z.delete()?;
                    {
                        let v_11 = z.l - z.c;
                        z.ket = z.c;
                        'lab9: {
                            'once4: {
                                let v_12 = z.l - z.c;
                                'lab10: {
                                    if !z.ends("er") {
                                        break 'lab10;
                                    }
                                    break 'once4;
                                }
                                z.c = z.l - v_12;
                                if !z.ends("en") {
                                    z.c = z.l - v_11;
                                    break 'lab9;
                                }
                            }
                            z.bra = z.c;
                            if !r_r1(z, l)? {
                                z.c = z.l - v_11;
                                break 'lab9;
                            }
                            z.delete()?;
                        }
                    }
                }
                4 => {
                    z.delete()?;
                    {
                        let v_13 = z.l - z.c;
                        z.ket = z.c;
                        'lab11: {
                            if z.c - 1 <= z.lb || (z.at(z.c - 1) != 103 && z.at(z.c - 1) != 104) {
                                z.c = z.l - v_13;
                                break 'lab11;
                            }
                            if z.among_back(A_5) == 0 {
                                z.c = z.l - v_13;
                                break 'lab11;
                            }
                            z.bra = z.c;
                            if !r_r2(z, l)? {
                                z.c = z.l - v_13;
                                break 'lab11;
                            }
                            z.delete()?;
                        }
                    }
                }
                _ => {}
            }
        }
        z.c = z.l - v_7;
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

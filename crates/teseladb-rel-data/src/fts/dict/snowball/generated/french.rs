//! The stemmer `french`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] =
    &[Among("col", 0, -1, 0), Among("ni", 0, 1, 0), Among("par", 0, -1, 0), Among("tap", 0, -1, 0)];
static A_1: &[Among] = &[
    Among("", 0, 7, 0),
    Among("H", -1, 6, 0),
    Among("He", -1, 4, 0),
    Among("Hi", -2, 5, 0),
    Among("I", -4, 1, 0),
    Among("U", -5, 2, 0),
    Among("Y", -6, 3, 0),
];
static A_2: &[Among] = &[
    Among("iqU", 0, 3, 0),
    Among("abl", 0, 3, 0),
    Among("Ièr", 0, 4, 0),
    Among("ièr", 0, 4, 0),
    Among("eus", 0, 2, 0),
    Among("iv", 0, 1, 0),
];
static A_3: &[Among] = &[Among("ic", 0, 2, 0), Among("abil", 0, 1, 0), Among("iv", 0, 3, 0)];
static A_4: &[Among] = &[
    Among("iqUe", 0, 1, 0),
    Among("atrice", 0, 2, 0),
    Among("ance", 0, 1, 0),
    Among("ence", 0, 5, 0),
    Among("logie", 0, 3, 0),
    Among("able", 0, 1, 0),
    Among("isme", 0, 1, 0),
    Among("euse", 0, 12, 0),
    Among("iste", 0, 1, 0),
    Among("ive", 0, 8, 0),
    Among("if", 0, 8, 0),
    Among("usion", 0, 4, 0),
    Among("ation", 0, 2, 0),
    Among("ution", 0, 4, 0),
    Among("ateur", 0, 2, 0),
    Among("iqUes", 0, 1, 0),
    Among("atrices", 0, 2, 0),
    Among("ances", 0, 1, 0),
    Among("ences", 0, 5, 0),
    Among("logies", 0, 3, 0),
    Among("ables", 0, 1, 0),
    Among("ismes", 0, 1, 0),
    Among("euses", 0, 12, 0),
    Among("istes", 0, 1, 0),
    Among("ives", 0, 8, 0),
    Among("ifs", 0, 8, 0),
    Among("usions", 0, 4, 0),
    Among("ations", 0, 2, 0),
    Among("utions", 0, 4, 0),
    Among("ateurs", 0, 2, 0),
    Among("ments", 0, 16, 0),
    Among("ements", -1, 6, 0),
    Among("issements", -1, 13, 0),
    Among("ités", 0, 7, 0),
    Among("ment", 0, 16, 0),
    Among("ement", -1, 6, 0),
    Among("issement", -1, 13, 0),
    Among("amment", -3, 14, 0),
    Among("emment", -4, 15, 0),
    Among("aux", 0, 10, 0),
    Among("eaux", -1, 9, 0),
    Among("eux", 0, 1, 0),
    Among("oux", 0, 11, 0),
    Among("ité", 0, 7, 0),
];
static A_5: &[Among] = &[
    Among("ira", 0, 1, 0),
    Among("ie", 0, 1, 0),
    Among("isse", 0, 1, 0),
    Among("issante", 0, 1, 0),
    Among("i", 0, 1, 0),
    Among("irai", -1, 1, 0),
    Among("ir", 0, 1, 0),
    Among("iras", 0, 1, 0),
    Among("ies", 0, 1, 0),
    Among("îmes", 0, 1, 0),
    Among("isses", 0, 1, 0),
    Among("issantes", 0, 1, 0),
    Among("îtes", 0, 1, 0),
    Among("is", 0, 1, 0),
    Among("irais", -1, 1, 0),
    Among("issais", -2, 1, 0),
    Among("irions", 0, 1, 0),
    Among("issions", 0, 1, 0),
    Among("irons", 0, 1, 0),
    Among("issons", 0, 1, 0),
    Among("issants", 0, 1, 0),
    Among("it", 0, 1, 0),
    Among("irait", -1, 1, 0),
    Among("issait", -2, 1, 0),
    Among("issant", 0, 1, 0),
    Among("iraIent", 0, 1, 0),
    Among("issaIent", 0, 1, 0),
    Among("irent", 0, 1, 0),
    Among("issent", 0, 1, 0),
    Among("iront", 0, 1, 0),
    Among("ît", 0, 1, 0),
    Among("iriez", 0, 1, 0),
    Among("issiez", 0, 1, 0),
    Among("irez", 0, 1, 0),
    Among("issez", 0, 1, 0),
];
static A_6: &[Among] = &[Among("al", 0, 1, 0), Among("épl", 0, -1, 0), Among("auv", 0, -1, 0)];
static A_7: &[Among] = &[
    Among("a", 0, 3, 0),
    Among("era", -1, 2, 0),
    Among("aise", 0, 4, 0),
    Among("asse", 0, 3, 0),
    Among("ante", 0, 3, 0),
    Among("ée", 0, 2, 0),
    Among("ai", 0, 3, 0),
    Among("erai", -1, 2, 0),
    Among("er", 0, 2, 0),
    Among("as", 0, 3, 0),
    Among("eras", -1, 2, 0),
    Among("âmes", 0, 3, 0),
    Among("aises", 0, 4, 0),
    Among("asses", 0, 3, 0),
    Among("antes", 0, 3, 0),
    Among("âtes", 0, 3, 0),
    Among("ées", 0, 2, 0),
    Among("ais", 0, 4, 0),
    Among("eais", -1, 2, 0),
    Among("erais", -2, 2, 0),
    Among("ions", 0, 1, 0),
    Among("erions", -1, 2, 0),
    Among("assions", -2, 3, 0),
    Among("erons", 0, 2, 0),
    Among("ants", 0, 3, 0),
    Among("és", 0, 2, 0),
    Among("ait", 0, 3, 0),
    Among("erait", -1, 2, 0),
    Among("ant", 0, 3, 0),
    Among("aIent", 0, 3, 0),
    Among("eraIent", -1, 2, 0),
    Among("èrent", 0, 2, 0),
    Among("assent", 0, 3, 0),
    Among("eront", 0, 2, 0),
    Among("ât", 0, 3, 0),
    Among("ez", 0, 2, 0),
    Among("iez", -1, 2, 0),
    Among("eriez", -1, 2, 0),
    Among("assiez", -2, 3, 0),
    Among("erez", -4, 2, 0),
    Among("é", 0, 2, 0),
];
static A_8: &[Among] = &[
    Among("e", 0, 3, 0),
    Among("Ière", -1, 2, 0),
    Among("ière", -2, 2, 0),
    Among("ion", 0, 1, 0),
    Among("Ier", 0, 2, 0),
    Among("ier", 0, 2, 0),
];
static A_9: &[Among] = &[
    Among("ell", 0, -1, 0),
    Among("eill", 0, -1, 0),
    Among("enn", 0, -1, 0),
    Among("onn", 0, -1, 0),
    Among("ett", 0, -1, 0),
];
static G_V: &[u8] = &[17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 130, 103, 8, 5];
static G_OUX_ENDING: &[u8] = &[65, 85];
static G_ELISION_CHAR: &[u8] = &[131, 14, 3];
static G_KEEP_WITH_S: &[u8] = &[1, 65, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_p1: i32,
    i_pv: i32,
}

fn r_elisions(z: &mut Word) -> Stem {
    z.bra = z.c;
    'once1: {
        let v_1 = z.c;
        'lab0: {
            if z.inside(G_ELISION_CHAR, 99, 116, false) != 0 {
                break 'lab0;
            }
            break 'once1;
        }
        z.c = v_1;
        if !z.starts("qu") {
            return Ok(false);
        }
    }
    if z.c == z.l || z.at(z.c) != b'\'' {
        return Ok(false);
    }
    z.c += 1;
    z.ket = z.c;
    'lab1: {
        if z.c < z.l {
            break 'lab1;
        }
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

fn r_prelude(z: &mut Word) -> Stem {
    'loop1: loop {
        let v_1 = z.c;
        'lab0: {
            'loop2: loop {
                let v_2 = z.c;
                'lab1: {
                    'once3: {
                        let v_3 = z.c;
                        'lab2: {
                            if z.inside(G_V, 97, 251, false) != 0 {
                                break 'lab2;
                            }
                            z.bra = z.c;
                            'once4: {
                                let v_4 = z.c;
                                'lab3: {
                                    if z.c == z.l || z.at(z.c) != b'u' {
                                        break 'lab3;
                                    }
                                    z.c += 1;
                                    z.ket = z.c;
                                    if z.inside(G_V, 97, 251, false) != 0 {
                                        break 'lab3;
                                    }
                                    z.replace("U")?;
                                    break 'once4;
                                }
                                z.c = v_4;
                                'lab4: {
                                    if z.c == z.l || z.at(z.c) != b'i' {
                                        break 'lab4;
                                    }
                                    z.c += 1;
                                    z.ket = z.c;
                                    if z.inside(G_V, 97, 251, false) != 0 {
                                        break 'lab4;
                                    }
                                    z.replace("I")?;
                                    break 'once4;
                                }
                                z.c = v_4;
                                if z.c == z.l || z.at(z.c) != b'y' {
                                    break 'lab2;
                                }
                                z.c += 1;
                                z.ket = z.c;
                                z.replace("Y")?;
                            }
                            break 'once3;
                        }
                        z.c = v_3;
                        z.bra = z.c;
                        'lab5: {
                            if !z.starts("ë") {
                                break 'lab5;
                            }
                            z.ket = z.c;
                            z.replace("He")?;
                            break 'once3;
                        }
                        z.c = v_3;
                        z.bra = z.c;
                        'lab6: {
                            if !z.starts("ï") {
                                break 'lab6;
                            }
                            z.ket = z.c;
                            z.replace("Hi")?;
                            break 'once3;
                        }
                        z.c = v_3;
                        z.bra = z.c;
                        'lab7: {
                            if z.c == z.l || z.at(z.c) != b'y' {
                                break 'lab7;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            if z.inside(G_V, 97, 251, false) != 0 {
                                break 'lab7;
                            }
                            z.replace("Y")?;
                            break 'once3;
                        }
                        z.c = v_3;
                        if z.c == z.l || z.at(z.c) != b'q' {
                            break 'lab1;
                        }
                        z.c += 1;
                        z.bra = z.c;
                        if z.c == z.l || z.at(z.c) != b'u' {
                            break 'lab1;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        z.replace("U")?;
                    }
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
            continue 'loop1;
        }
        z.c = v_1;
        break 'loop1;
    }
    Ok(true)
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    l.i_pv = z.l;
    l.i_p1 = z.l;
    l.i_p2 = z.l;
    {
        let v_1 = z.c;
        'lab0: {
            'once1: {
                let v_2 = z.c;
                'lab1: {
                    if z.inside(G_V, 97, 251, false) != 0 {
                        break 'lab1;
                    }
                    if z.inside(G_V, 97, 251, false) != 0 {
                        break 'lab1;
                    }
                    {
                        let ret = z.skip(1);
                        if ret < 0 {
                            break 'lab1;
                        }
                        z.c = ret;
                    }
                    break 'once1;
                }
                z.c = v_2;
                'lab2: {
                    if z.c + 1 >= z.l
                        || z.at(z.c + 1) >> 5 != 3
                        || ((33282 >> (z.at(z.c + 1) & 0x1f)) & 1) == 0
                    {
                        break 'lab2;
                    }
                    among_var = z.among(A_0);
                    if among_var == 0 {
                        break 'lab2;
                    }
                    if among_var == 1 && z.inside(G_V, 97, 251, false) != 0 {
                        break 'lab2;
                    }
                    break 'once1;
                }
                z.c = v_2;
                {
                    let ret = z.skip(1);
                    if ret < 0 {
                        break 'lab0;
                    }
                    z.c = ret;
                }
                {
                    let ret = z.outside(G_V, 97, 251, true);
                    if ret < 0 {
                        break 'lab0;
                    }
                    z.c += ret;
                }
            }
            l.i_pv = z.c;
        }
        z.c = v_1;
    }
    {
        let v_3 = z.c;
        'lab3: {
            {
                let ret = z.outside(G_V, 97, 251, true);
                if ret < 0 {
                    break 'lab3;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 251, true);
                if ret < 0 {
                    break 'lab3;
                }
                z.c += ret;
            }
            l.i_p1 = z.c;
            {
                let ret = z.outside(G_V, 97, 251, true);
                if ret < 0 {
                    break 'lab3;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 251, true);
                if ret < 0 {
                    break 'lab3;
                }
                z.c += ret;
            }
            l.i_p2 = z.c;
        }
        z.c = v_3;
    }
    Ok(true)
}

fn r_postlude(z: &mut Word) -> Stem {
    let mut among_var;
    'loop1: loop {
        let v_1 = z.c;
        z.bra = z.c;
        if z.c >= z.l || z.at(z.c) >> 5 != 2 || ((35652352 >> (z.at(z.c) & 0x1f)) & 1) == 0 {
            among_var = 7;
        } else {
            among_var = z.among(A_1);
        }
        z.ket = z.c;
        'lab0: {
            match among_var {
                1 => {
                    z.replace("i")?;
                }
                2 => {
                    z.replace("u")?;
                }
                3 => {
                    z.replace("y")?;
                }
                4 => {
                    z.replace("ë")?;
                }
                5 => {
                    z.replace("ï")?;
                }
                6 => {
                    z.delete()?;
                }
                7 => {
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

fn r_rv(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_pv <= z.c)
}

fn r_r1(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p1 <= z.c)
}

fn r_r2(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p2 <= z.c)
}

fn r_standard_suffix(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    let mut among_var = z.among_back(A_4);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_1 = z.l - z.c;
                z.ket = z.c;
                'lab0: {
                    if !z.ends("ic") {
                        z.c = z.l - v_1;
                        break 'lab0;
                    }
                    z.bra = z.c;
                    'once2: {
                        let v_2 = z.l - z.c;
                        'lab1: {
                            if !r_r2(z, l)? {
                                break 'lab1;
                            }
                            z.delete()?;
                            break 'once2;
                        }
                        z.c = z.l - v_2;
                        z.replace("iqU")?;
                    }
                }
            }
        }
        3 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.replace("log")?;
        }
        4 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.replace("u")?;
        }
        5 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.replace("ent")?;
        }
        6 => {
            if !r_rv(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_3 = z.l - z.c;
                z.ket = z.c;
                among_var = z.among_back(A_2);
                'lab2: {
                    if among_var == 0 {
                        z.c = z.l - v_3;
                        break 'lab2;
                    }
                    z.bra = z.c;
                    match among_var {
                        1 => {
                            if !r_r2(z, l)? {
                                z.c = z.l - v_3;
                                break 'lab2;
                            }
                            z.delete()?;
                            z.ket = z.c;
                            if !z.ends("at") {
                                z.c = z.l - v_3;
                                break 'lab2;
                            }
                            z.bra = z.c;
                            if !r_r2(z, l)? {
                                z.c = z.l - v_3;
                                break 'lab2;
                            }
                            z.delete()?;
                        }
                        2 => 'once4: {
                            let v_4 = z.l - z.c;
                            'lab3: {
                                if !r_r2(z, l)? {
                                    break 'lab3;
                                }
                                z.delete()?;
                                break 'once4;
                            }
                            z.c = z.l - v_4;
                            if !r_r1(z, l)? {
                                z.c = z.l - v_3;
                                break 'lab2;
                            }
                            z.replace("eux")?;
                        }
                        3 => {
                            if !r_r2(z, l)? {
                                z.c = z.l - v_3;
                                break 'lab2;
                            }
                            z.delete()?;
                        }
                        4 => {
                            if !r_rv(z, l)? {
                                z.c = z.l - v_3;
                                break 'lab2;
                            }
                            z.replace("i")?;
                        }
                        _ => {}
                    }
                }
            }
        }
        7 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_5 = z.l - z.c;
                z.ket = z.c;
                'lab4: {
                    if z.c - 1 <= z.lb
                        || z.at(z.c - 1) >> 5 != 3
                        || ((4198408 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                    {
                        z.c = z.l - v_5;
                        break 'lab4;
                    }
                    among_var = z.among_back(A_3);
                    if among_var == 0 {
                        z.c = z.l - v_5;
                        break 'lab4;
                    }
                    z.bra = z.c;
                    match among_var {
                        1 => 'once6: {
                            let v_6 = z.l - z.c;
                            'lab5: {
                                if !r_r2(z, l)? {
                                    break 'lab5;
                                }
                                z.delete()?;
                                break 'once6;
                            }
                            z.c = z.l - v_6;
                            z.replace("abl")?;
                        }
                        2 => 'once7: {
                            let v_7 = z.l - z.c;
                            'lab6: {
                                if !r_r2(z, l)? {
                                    break 'lab6;
                                }
                                z.delete()?;
                                break 'once7;
                            }
                            z.c = z.l - v_7;
                            z.replace("iqU")?;
                        }
                        3 => {
                            if !r_r2(z, l)? {
                                z.c = z.l - v_5;
                                break 'lab4;
                            }
                            z.delete()?;
                        }
                        _ => {}
                    }
                }
            }
        }
        8 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_8 = z.l - z.c;
                z.ket = z.c;
                'lab7: {
                    if !z.ends("at") {
                        z.c = z.l - v_8;
                        break 'lab7;
                    }
                    z.bra = z.c;
                    if !r_r2(z, l)? {
                        z.c = z.l - v_8;
                        break 'lab7;
                    }
                    z.delete()?;
                    z.ket = z.c;
                    if !z.ends("ic") {
                        z.c = z.l - v_8;
                        break 'lab7;
                    }
                    z.bra = z.c;
                    'once8: {
                        let v_9 = z.l - z.c;
                        'lab8: {
                            if !r_r2(z, l)? {
                                break 'lab8;
                            }
                            z.delete()?;
                            break 'once8;
                        }
                        z.c = z.l - v_9;
                        z.replace("iqU")?;
                    }
                }
            }
        }
        9 => {
            z.replace("eau")?;
        }
        10 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("al")?;
        }
        11 => {
            if z.inside_back(G_OUX_ENDING, 98, 112, false) != 0 {
                return Ok(false);
            }
            z.replace("ou")?;
        }
        12 => 'once9: {
            let v_10 = z.l - z.c;
            'lab9: {
                if !r_r2(z, l)? {
                    break 'lab9;
                }
                z.delete()?;
                break 'once9;
            }
            z.c = z.l - v_10;
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("eux")?;
        }
        13 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            if z.outside_back(G_V, 97, 251, false) != 0 {
                return Ok(false);
            }
            z.delete()?;
        }
        14 => {
            if !r_rv(z, l)? {
                return Ok(false);
            }
            z.replace("ant")?;
            return Ok(false);
        }
        15 => {
            if !r_rv(z, l)? {
                return Ok(false);
            }
            z.replace("ent")?;
            return Ok(false);
        }
        16 => {
            {
                let v_11 = z.l - z.c;
                if z.inside_back(G_V, 97, 251, false) != 0 {
                    return Ok(false);
                }
                if !r_rv(z, l)? {
                    return Ok(false);
                }
                z.c = z.l - v_11;
            }
            z.delete()?;
            return Ok(false);
        }
        _ => {}
    }
    Ok(true)
}

fn r_i_verb_suffix(z: &mut Word, l: &mut Local) -> Stem {
    {
        if z.c < l.i_pv {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_pv;
        z.ket = z.c;
        if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((68944418 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            z.lb = v_1;
            return Ok(false);
        }
        if z.among_back(A_5) == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        {
            let v_2 = z.l - z.c;
            'lab0: {
                if z.c <= z.lb || z.at(z.c - 1) != b'H' {
                    break 'lab0;
                }
                z.c -= 1;
                z.lb = v_1;
                return Ok(false);
            }
            z.c = z.l - v_2;
        }
        if z.outside_back(G_V, 97, 251, false) != 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.delete()?;
        z.lb = v_1;
    }
    Ok(true)
}

fn r_verb_suffix(z: &mut Word, l: &mut Local) -> Stem {
    let mut among_var;
    {
        if z.c < l.i_pv {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_pv;
        z.ket = z.c;
        among_var = z.among_back(A_7);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    match among_var {
        1 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            z.delete()?;
        }
        3 => {
            {
                let v_2 = z.l - z.c;
                'lab0: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'e' {
                        z.c = z.l - v_2;
                        break 'lab0;
                    }
                    z.c -= 1;
                    if !r_rv(z, l)? {
                        z.c = z.l - v_2;
                        break 'lab0;
                    }
                    z.bra = z.c;
                }
            }
            z.delete()?;
        }
        4 => {
            {
                let v_3 = z.l - z.c;
                'lab1: {
                    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 108 && z.at(z.c - 1) != 118) {
                        break 'lab1;
                    }
                    among_var = z.among_back(A_6);
                    if among_var == 0 {
                        break 'lab1;
                    }
                    if among_var == 1 {
                        {
                            let ret = z.skip_back(1);
                            if ret < 0 {
                                break 'lab1;
                            }
                            z.c = ret;
                        }
                        if z.c > z.lb {
                            break 'lab1;
                        }
                    }
                    return Ok(false);
                }
                z.c = z.l - v_3;
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_residual_suffix(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if z.c <= z.lb || z.at(z.c - 1) != b's' {
                z.c = z.l - v_1;
                break 'lab0;
            }
            z.c -= 1;
            z.bra = z.c;
            {
                let v_2 = z.l - z.c;
                'once1: {
                    let v_3 = z.l - z.c;
                    'lab1: {
                        if !z.ends("Hi") {
                            break 'lab1;
                        }
                        break 'once1;
                    }
                    z.c = z.l - v_3;
                    if z.outside_back(G_KEEP_WITH_S, 97, 232, false) != 0 {
                        z.c = z.l - v_1;
                        break 'lab0;
                    }
                }
                z.c = z.l - v_2;
            }
            z.delete()?;
        }
    }
    {
        if z.c < l.i_pv {
            return Ok(false);
        }
        let v_4 = z.lb;
        z.lb = l.i_pv;
        z.ket = z.c;
        if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((278560 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
            z.lb = v_4;
            return Ok(false);
        }
        among_var = z.among_back(A_8);
        if among_var == 0 {
            z.lb = v_4;
            return Ok(false);
        }
        z.bra = z.c;
        match among_var {
            1 => {
                if !r_r2(z, l)? {
                    z.lb = v_4;
                    return Ok(false);
                }
                'once3: {
                    let v_5 = z.l - z.c;
                    'lab2: {
                        if z.c <= z.lb || z.at(z.c - 1) != b's' {
                            break 'lab2;
                        }
                        z.c -= 1;
                        break 'once3;
                    }
                    z.c = z.l - v_5;
                    if z.c <= z.lb || z.at(z.c - 1) != b't' {
                        z.lb = v_4;
                        return Ok(false);
                    }
                    z.c -= 1;
                }
                z.delete()?;
            }
            2 => {
                z.replace("i")?;
            }
            3 => {
                z.delete()?;
            }
            _ => {}
        }
        z.lb = v_4;
    }
    Ok(true)
}

fn r_un_double(z: &mut Word) -> Stem {
    {
        let v_1 = z.l - z.c;
        if z.c - 2 <= z.lb
            || z.at(z.c - 1) >> 5 != 3
            || ((1069056 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            return Ok(false);
        }
        if z.among_back(A_9) == 0 {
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

fn r_un_accent(z: &mut Word) -> Stem {
    {
        let mut v_1 = 1;
        'loop1: loop {
            'lab0: {
                if z.outside_back(G_V, 97, 251, false) != 0 {
                    break 'lab0;
                }
                v_1 -= 1;
                continue 'loop1;
            }
            break 'loop1;
        }
        if v_1 > 0 {
            return Ok(false);
        }
    }
    z.ket = z.c;
    'once2: {
        let v_2 = z.l - z.c;
        'lab1: {
            if !z.ends("é") {
                break 'lab1;
            }
            break 'once2;
        }
        z.c = z.l - v_2;
        if !z.ends("è") {
            return Ok(false);
        }
    }
    z.bra = z.c;
    z.replace("e")?;
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    {
        let v_1 = z.c;
        r_elisions(z)?;
        z.c = v_1;
    }
    {
        let v_2 = z.c;
        r_prelude(z)?;
        z.c = v_2;
    }
    r_mark_regions(z, l)?;
    z.lb = z.c;
    z.c = z.l;
    {
        let v_3 = z.l - z.c;
        'lab0: {
            'once1: {
                let v_4 = z.l - z.c;
                'lab1: {
                    {
                        let v_5 = z.l - z.c;
                        'once2: {
                            let v_6 = z.l - z.c;
                            'lab2: {
                                if !r_standard_suffix(z, l)? {
                                    break 'lab2;
                                }
                                break 'once2;
                            }
                            z.c = z.l - v_6;
                            'lab3: {
                                if !r_i_verb_suffix(z, l)? {
                                    break 'lab3;
                                }
                                break 'once2;
                            }
                            z.c = z.l - v_6;
                            if !r_verb_suffix(z, l)? {
                                break 'lab1;
                            }
                        }
                        z.c = z.l - v_5;
                        {
                            let v_7 = z.l - z.c;
                            z.ket = z.c;
                            'lab4: {
                                'once3: {
                                    let v_8 = z.l - z.c;
                                    'lab5: {
                                        if z.c <= z.lb || z.at(z.c - 1) != b'Y' {
                                            break 'lab5;
                                        }
                                        z.c -= 1;
                                        z.bra = z.c;
                                        z.replace("i")?;
                                        break 'once3;
                                    }
                                    z.c = z.l - v_8;
                                    if !z.ends("ç") {
                                        z.c = z.l - v_7;
                                        break 'lab4;
                                    }
                                    z.bra = z.c;
                                    z.replace("c")?;
                                }
                            }
                        }
                    }
                    break 'once1;
                }
                z.c = z.l - v_4;
                if !r_residual_suffix(z, l)? {
                    break 'lab0;
                }
            }
        }
        z.c = z.l - v_3;
    }
    {
        let v_9 = z.l - z.c;
        r_un_double(z)?;
        z.c = z.l - v_9;
    }
    {
        let v_10 = z.l - z.c;
        r_un_accent(z)?;
        z.c = z.l - v_10;
    }
    z.c = z.lb;
    {
        let v_11 = z.c;
        r_postlude(z)?;
        z.c = v_11;
    }
    Ok(true)
}

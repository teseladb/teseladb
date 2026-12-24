//! The stemmer `dutch`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("a", 0, 1, 0),
    Among("e", 0, 2, 0),
    Among("o", 0, 1, 0),
    Among("u", 0, 1, 0),
    Among("à", 0, 1, 0),
    Among("á", 0, 1, 0),
    Among("â", 0, 1, 0),
    Among("ä", 0, 1, 0),
    Among("è", 0, 2, 0),
    Among("é", 0, 2, 0),
    Among("ê", 0, 2, 0),
    Among("eë", 0, 3, 0),
    Among("ië", 0, 4, 0),
    Among("ò", 0, 1, 0),
    Among("ó", 0, 1, 0),
    Among("ô", 0, 1, 0),
    Among("ö", 0, 1, 0),
    Among("ù", 0, 1, 0),
    Among("ú", 0, 1, 0),
    Among("û", 0, 1, 0),
    Among("ü", 0, 1, 0),
];
static A_1: &[Among] = &[
    Among("nde", 0, 8, 0),
    Among("en", 0, 7, 0),
    Among("s", 0, 2, 0),
    Among("'s", -1, 1, 0),
    Among("es", -2, 4, 0),
    Among("ies", -1, 3, 0),
    Among("aus", -4, 6, 0),
    Among("és", -5, 5, 0),
];
static A_2: &[Among] = &[
    Among("de", 0, 5, 0),
    Among("ge", 0, 2, 0),
    Among("ische", 0, 4, 0),
    Among("je", 0, 1, 0),
    Among("lijke", 0, 3, 0),
    Among("le", 0, 9, 0),
    Among("ene", 0, 10, 0),
    Among("re", 0, 8, 0),
    Among("se", 0, 7, 0),
    Among("te", 0, 6, 0),
    Among("ieve", 0, 11, 0),
];
static A_3: &[Among] = &[
    Among("heid", 0, 3, 0),
    Among("fie", 0, 7, 0),
    Among("gie", 0, 8, 0),
    Among("atie", 0, 1, 0),
    Among("isme", 0, 5, 0),
    Among("ing", 0, 5, 0),
    Among("arij", 0, 6, 0),
    Among("erij", 0, 5, 0),
    Among("sel", 0, 3, 0),
    Among("rder", 0, 4, 0),
    Among("ster", 0, 3, 0),
    Among("iteit", 0, 2, 0),
    Among("dst", 0, 10, 0),
    Among("tst", 0, 9, 0),
];
static A_4: &[Among] = &[
    Among("end", 0, 9, 0),
    Among("atief", 0, 2, 0),
    Among("erig", 0, 9, 0),
    Among("achtig", 0, 3, 0),
    Among("ioneel", 0, 1, 0),
    Among("baar", 0, 3, 0),
    Among("laar", 0, 5, 0),
    Among("naar", 0, 4, 0),
    Among("raar", 0, 6, 0),
    Among("eriger", 0, 9, 0),
    Among("achtiger", 0, 3, 0),
    Among("lijker", 0, 8, 0),
    Among("tant", 0, 7, 0),
    Among("erigst", 0, 9, 0),
    Among("achtigst", 0, 3, 0),
    Among("lijkst", 0, 8, 0),
];
static A_5: &[Among] = &[Among("ig", 0, 1, 0), Among("iger", 0, 1, 0), Among("igst", 0, 1, 0)];
static A_6: &[Among] = &[Among("ft", 0, 2, 0), Among("kt", 0, 1, 0), Among("pt", 0, 3, 0)];
static A_7: &[Among] = &[
    Among("bb", 0, 1, 0),
    Among("cc", 0, 2, 0),
    Among("dd", 0, 3, 0),
    Among("ff", 0, 4, 0),
    Among("gg", 0, 5, 0),
    Among("hh", 0, 6, 0),
    Among("jj", 0, 7, 0),
    Among("kk", 0, 8, 0),
    Among("ll", 0, 9, 0),
    Among("mm", 0, 10, 0),
    Among("nn", 0, 11, 0),
    Among("pp", 0, 12, 0),
    Among("qq", 0, 13, 0),
    Among("rr", 0, 14, 0),
    Among("ss", 0, 15, 0),
    Among("tt", 0, 16, 0),
    Among("v", 0, 4, 0),
    Among("vv", -1, 17, 0),
    Among("ww", 0, 18, 0),
    Among("xx", 0, 19, 0),
    Among("z", 0, 15, 0),
    Among("zz", -1, 20, 0),
];
static A_8: &[Among] = &[Among("d", 0, 1, 0), Among("t", 0, 2, 0)];
static A_9: &[Among] = &[
    Among("", 0, -1, 0),
    Among("eft", -1, 1, 0),
    Among("vaa", -2, 1, 0),
    Among("val", -3, 1, 0),
    Among("vali", -1, -1, 0),
    Among("vare", -5, 1, 0),
];
static A_10: &[Among] = &[Among("ë", 0, 1, 0), Among("ï", 0, 2, 0)];
static A_11: &[Among] = &[Among("ë", 0, 1, 0), Among("ï", 0, 2, 0)];
static G_E: &[u8] = &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 120];
static G_AIOU: &[u8] = &[1, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 11, 120, 46, 15];
static G_AEIOU: &[u8] = &[17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 139, 127, 46, 15];
static G_V: &[u8] = &[17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 139, 127, 46, 15];
static G_V_WX: &[u8] = &[17, 65, 208, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 139, 127, 46, 15];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_p1: i32,
    b_ge_removed: bool,
    s_ch: Vec<u8>,
}

fn r_r1(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p1 <= z.c)
}

fn r_r2(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p2 <= z.c)
}

fn r_v(z: &mut Word) -> Stem {
    {
        let v_1 = z.l - z.c;
        'once1: {
            let v_2 = z.l - z.c;
            'lab0: {
                if z.inside_back(G_V, 97, 252, false) != 0 {
                    break 'lab0;
                }
                break 'once1;
            }
            z.c = z.l - v_2;
            if !z.ends("ij") {
                return Ok(false);
            }
        }
        z.c = z.l - v_1;
    }
    Ok(true)
}

fn r_vx(z: &mut Word) -> Stem {
    {
        let v_1 = z.l - z.c;
        {
            let ret = z.skip_back(1);
            if ret < 0 {
                return Ok(false);
            }
            z.c = ret;
        }
        'once1: {
            let v_2 = z.l - z.c;
            'lab0: {
                if z.inside_back(G_V, 97, 252, false) != 0 {
                    break 'lab0;
                }
                break 'once1;
            }
            z.c = z.l - v_2;
            if !z.ends("ij") {
                return Ok(false);
            }
        }
        z.c = z.l - v_1;
    }
    Ok(true)
}

fn r_c(z: &mut Word) -> Stem {
    {
        let v_1 = z.l - z.c;
        {
            let v_2 = z.l - z.c;
            'lab0: {
                if !z.ends("ij") {
                    break 'lab0;
                }
                return Ok(false);
            }
            z.c = z.l - v_2;
        }
        if z.outside_back(G_V, 97, 252, false) != 0 {
            return Ok(false);
        }
        z.c = z.l - v_1;
    }
    Ok(true)
}

fn r_lengthen_v(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.outside_back(G_V_WX, 97, 252, false) != 0 {
                break 'lab0;
            }
            z.ket = z.c;
            among_var = z.among_back(A_0);
            if among_var == 0 {
                break 'lab0;
            }
            z.bra = z.c;
            match among_var {
                1 => {
                    {
                        let v_2 = z.l - z.c;
                        'once2: {
                            let v_3 = z.l - z.c;
                            'lab1: {
                                if z.outside_back(G_AEIOU, 97, 252, false) != 0 {
                                    break 'lab1;
                                }
                                break 'once2;
                            }
                            z.c = z.l - v_3;
                            if z.c > z.lb {
                                break 'lab0;
                            }
                        }
                        z.c = z.l - v_2;
                    }
                    z.copy_slice(&mut l.s_ch)?;
                    {
                        let saved_c = z.c;
                        z.insert(z.c, z.c, &l.s_ch)?;
                        z.c = saved_c;
                    }
                }
                2 => {
                    {
                        let v_4 = z.l - z.c;
                        'once3: {
                            let v_5 = z.l - z.c;
                            'lab2: {
                                if z.outside_back(G_AEIOU, 97, 252, false) != 0 {
                                    break 'lab2;
                                }
                                break 'once3;
                            }
                            z.c = z.l - v_5;
                            if z.c > z.lb {
                                break 'lab0;
                            }
                        }
                        {
                            let v_6 = z.l - z.c;
                            'lab3: {
                                'once4: {
                                    let v_7 = z.l - z.c;
                                    'lab4: {
                                        if z.inside_back(G_AIOU, 97, 252, false) != 0 {
                                            break 'lab4;
                                        }
                                        break 'once4;
                                    }
                                    z.c = z.l - v_7;
                                    if z.inside_back(G_E, 101, 235, false) != 0 {
                                        break 'lab3;
                                    }
                                    if z.c > z.lb {
                                        break 'lab3;
                                    }
                                }
                                break 'lab0;
                            }
                            z.c = z.l - v_6;
                        }
                        {
                            let v_8 = z.l - z.c;
                            'lab5: {
                                {
                                    let ret = z.skip_back(1);
                                    if ret < 0 {
                                        break 'lab5;
                                    }
                                    z.c = ret;
                                }
                                if z.inside_back(G_AIOU, 97, 252, false) != 0 {
                                    break 'lab5;
                                }
                                if z.outside_back(G_AEIOU, 97, 252, false) != 0 {
                                    break 'lab5;
                                }
                                break 'lab0;
                            }
                            z.c = z.l - v_8;
                        }
                        z.c = z.l - v_4;
                    }
                    z.copy_slice(&mut l.s_ch)?;
                    {
                        let saved_c = z.c;
                        z.insert(z.c, z.c, &l.s_ch)?;
                        z.c = saved_c;
                    }
                }
                3 => {
                    z.replace("eëe")?;
                }
                4 => {
                    z.replace("iee")?;
                }
                _ => {}
            }
        }
        z.c = z.l - v_1;
    }
    Ok(true)
}

fn r_step_1(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((540704 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among_back(A_1);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            {
                let v_1 = z.l - z.c;
                'lab0: {
                    if z.c <= z.lb || z.at(z.c - 1) != b't' {
                        break 'lab0;
                    }
                    z.c -= 1;
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    return Ok(false);
                }
                z.c = z.l - v_1;
            }
            if !r_c(z)? {
                return Ok(false);
            }
            z.delete()?;
        }
        3 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("ie")?;
        }
        4 => 'once2: {
            let v_2 = z.l - z.c;
            'lab1: {
                {
                    let v_3 = z.l - z.c;
                    if !z.ends("ar") {
                        break 'lab1;
                    }
                    if !r_r1(z, l)? {
                        break 'lab1;
                    }
                    if !r_c(z)? {
                        break 'lab1;
                    }
                    z.c = z.l - v_3;
                }
                z.delete()?;
                r_lengthen_v(z, l)?;
                break 'once2;
            }
            z.c = z.l - v_2;
            'lab2: {
                {
                    let v_4 = z.l - z.c;
                    if !z.ends("er") {
                        break 'lab2;
                    }
                    if !r_r1(z, l)? {
                        break 'lab2;
                    }
                    if !r_c(z)? {
                        break 'lab2;
                    }
                    z.c = z.l - v_4;
                }
                z.delete()?;
                break 'once2;
            }
            z.c = z.l - v_2;
            if !r_r1(z, l)? {
                return Ok(false);
            }
            if !r_c(z)? {
                return Ok(false);
            }
            z.replace("e")?;
        }
        5 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("é")?;
        }
        6 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            if !r_v(z)? {
                return Ok(false);
            }
            z.replace("au")?;
        }
        7 => 'once3: {
            let v_5 = z.l - z.c;
            'lab3: {
                if !z.ends("hed") {
                    break 'lab3;
                }
                if !r_r1(z, l)? {
                    break 'lab3;
                }
                z.bra = z.c;
                z.replace("heid")?;
                break 'once3;
            }
            z.c = z.l - v_5;
            'lab4: {
                if !z.ends("nd") {
                    break 'lab4;
                }
                z.delete()?;
                break 'once3;
            }
            z.c = z.l - v_5;
            'lab5: {
                if z.c <= z.lb || z.at(z.c - 1) != b'd' {
                    break 'lab5;
                }
                z.c -= 1;
                if !r_r1(z, l)? {
                    break 'lab5;
                }
                if !r_c(z)? {
                    break 'lab5;
                }
                z.bra = z.c;
                z.delete()?;
                break 'once3;
            }
            z.c = z.l - v_5;
            'lab6: {
                'once4: {
                    let v_6 = z.l - z.c;
                    'lab7: {
                        if z.c <= z.lb || z.at(z.c - 1) != b'i' {
                            break 'lab7;
                        }
                        z.c -= 1;
                        break 'once4;
                    }
                    z.c = z.l - v_6;
                    if z.c <= z.lb || z.at(z.c - 1) != b'j' {
                        break 'lab6;
                    }
                    z.c -= 1;
                }
                if !r_v(z)? {
                    break 'lab6;
                }
                z.delete()?;
                break 'once3;
            }
            z.c = z.l - v_5;
            if !r_r1(z, l)? {
                return Ok(false);
            }
            if !r_c(z)? {
                return Ok(false);
            }
            z.delete()?;
            if !r_lengthen_v(z, l)? {
                return Ok(false);
            }
        }
        8 => {
            z.replace("nd")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_2(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) != 101 {
        return Ok(false);
    }
    let among_var = z.among_back(A_2);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => 'once2: {
            let v_1 = z.l - z.c;
            'lab0: {
                if !z.ends("'t") {
                    break 'lab0;
                }
                z.bra = z.c;
                z.delete()?;
                break 'once2;
            }
            z.c = z.l - v_1;
            'lab1: {
                if !z.ends("et") {
                    break 'lab1;
                }
                z.bra = z.c;
                if !r_r1(z, l)? {
                    break 'lab1;
                }
                if !r_c(z)? {
                    break 'lab1;
                }
                z.delete()?;
                break 'once2;
            }
            z.c = z.l - v_1;
            'lab2: {
                if !z.ends("rnt") {
                    break 'lab2;
                }
                z.bra = z.c;
                z.replace("rn")?;
                break 'once2;
            }
            z.c = z.l - v_1;
            'lab3: {
                if z.c <= z.lb || z.at(z.c - 1) != b't' {
                    break 'lab3;
                }
                z.c -= 1;
                z.bra = z.c;
                if !r_r1(z, l)? {
                    break 'lab3;
                }
                if !r_vx(z)? {
                    break 'lab3;
                }
                z.delete()?;
                break 'once2;
            }
            z.c = z.l - v_1;
            'lab4: {
                if !z.ends("ink") {
                    break 'lab4;
                }
                z.bra = z.c;
                z.replace("ing")?;
                break 'once2;
            }
            z.c = z.l - v_1;
            'lab5: {
                if !z.ends("mp") {
                    break 'lab5;
                }
                z.bra = z.c;
                z.replace("m")?;
                break 'once2;
            }
            z.c = z.l - v_1;
            'lab6: {
                if z.c <= z.lb || z.at(z.c - 1) != b'\'' {
                    break 'lab6;
                }
                z.c -= 1;
                z.bra = z.c;
                if !r_r1(z, l)? {
                    break 'lab6;
                }
                z.delete()?;
                break 'once2;
            }
            z.c = z.l - v_1;
            z.bra = z.c;
            if !r_r1(z, l)? {
                return Ok(false);
            }
            if !r_c(z)? {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("g")?;
        }
        3 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("lijk")?;
        }
        4 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("isch")?;
        }
        5 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            if !r_c(z)? {
                return Ok(false);
            }
            z.delete()?;
        }
        6 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("t")?;
        }
        7 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("s")?;
        }
        8 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("r")?;
        }
        9 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            z.insert(z.c, z.c, "l")?;
            if !r_lengthen_v(z, l)? {
                return Ok(false);
            }
        }
        10 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            if !r_c(z)? {
                return Ok(false);
            }
            z.delete()?;
            z.insert(z.c, z.c, "en")?;
            if !r_lengthen_v(z, l)? {
                return Ok(false);
            }
        }
        11 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            if !r_c(z)? {
                return Ok(false);
            }
            z.replace("ief")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_3(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 2 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((1316016 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
    {
        return Ok(false);
    }
    let among_var = z.among_back(A_3);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.replace("eer")?;
        }
        2 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            if !r_lengthen_v(z, l)? {
                return Ok(false);
            }
        }
        3 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        4 => {
            z.replace("r")?;
        }
        5 => 'once2: {
            let v_1 = z.l - z.c;
            'lab0: {
                if !z.ends("ild") {
                    break 'lab0;
                }
                z.replace("er")?;
                break 'once2;
            }
            z.c = z.l - v_1;
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            if !r_lengthen_v(z, l)? {
                return Ok(false);
            }
        }
        6 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            if !r_c(z)? {
                return Ok(false);
            }
            z.replace("aar")?;
        }
        7 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            z.insert(z.c, z.c, "f")?;
            if !r_lengthen_v(z, l)? {
                return Ok(false);
            }
        }
        8 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            z.insert(z.c, z.c, "g")?;
            if !r_lengthen_v(z, l)? {
                return Ok(false);
            }
        }
        9 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            if !r_c(z)? {
                return Ok(false);
            }
            z.replace("t")?;
        }
        10 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            if !r_c(z)? {
                return Ok(false);
            }
            z.replace("d")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_4(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    'once1: {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if z.c - 2 <= z.lb
                || z.at(z.c - 1) >> 5 != 3
                || ((1315024 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                break 'lab0;
            }
            among_var = z.among_back(A_4);
            if among_var == 0 {
                break 'lab0;
            }
            z.bra = z.c;
            match among_var {
                1 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    z.replace("ie")?;
                }
                2 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    z.replace("eer")?;
                }
                3 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    z.delete()?;
                }
                4 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    if !r_v(z)? {
                        break 'lab0;
                    }
                    z.replace("n")?;
                }
                5 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    if !r_v(z)? {
                        break 'lab0;
                    }
                    z.replace("l")?;
                }
                6 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    if !r_v(z)? {
                        break 'lab0;
                    }
                    z.replace("r")?;
                }
                7 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    z.replace("teer")?;
                }
                8 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    z.replace("lijk")?;
                }
                9 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    if !r_c(z)? {
                        break 'lab0;
                    }
                    z.delete()?;
                    r_lengthen_v(z, l)?;
                }
                _ => {}
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        if z.c - 1 <= z.lb
            || z.at(z.c - 1) >> 5 != 3
            || ((1310848 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            return Ok(false);
        }
        if z.among_back(A_5) == 0 {
            return Ok(false);
        }
        z.bra = z.c;
        if !r_r1(z, l)? {
            return Ok(false);
        }
        {
            let v_2 = z.l - z.c;
            'lab1: {
                if !z.ends("inn") {
                    break 'lab1;
                }
                if z.c > z.lb {
                    break 'lab1;
                }
                return Ok(false);
            }
            z.c = z.l - v_2;
        }
        if !r_c(z)? {
            return Ok(false);
        }
        z.delete()?;
        if !r_lengthen_v(z, l)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn r_step_7(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) != 116 {
        return Ok(false);
    }
    let among_var = z.among_back(A_6);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.replace("k")?;
        }
        2 => {
            z.replace("f")?;
        }
        3 => {
            z.replace("p")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_6(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((98532828 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among_back(A_7);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.replace("b")?;
        }
        2 => {
            z.replace("c")?;
        }
        3 => {
            z.replace("d")?;
        }
        4 => {
            z.replace("f")?;
        }
        5 => {
            z.replace("g")?;
        }
        6 => {
            z.replace("h")?;
        }
        7 => {
            z.replace("j")?;
        }
        8 => {
            z.replace("k")?;
        }
        9 => {
            z.replace("l")?;
        }
        10 => {
            z.replace("m")?;
        }
        11 => {
            {
                let v_1 = z.l - z.c;
                'lab0: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'i' {
                        break 'lab0;
                    }
                    z.c -= 1;
                    if z.c > z.lb {
                        break 'lab0;
                    }
                    return Ok(false);
                }
                z.c = z.l - v_1;
            }
            z.replace("n")?;
        }
        12 => {
            z.replace("p")?;
        }
        13 => {
            z.replace("q")?;
        }
        14 => {
            z.replace("r")?;
        }
        15 => {
            z.replace("s")?;
        }
        16 => {
            z.replace("t")?;
        }
        17 => {
            z.replace("v")?;
        }
        18 => {
            z.replace("w")?;
        }
        19 => {
            z.replace("x")?;
        }
        20 => {
            z.replace("z")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_step_1c(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || (z.at(z.c - 1) != 100 && z.at(z.c - 1) != 116) {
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
    if !r_c(z)? {
        return Ok(false);
    }
    match among_var {
        1 => {
            {
                let v_1 = z.l - z.c;
                'lab0: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'n' {
                        break 'lab0;
                    }
                    z.c -= 1;
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    return Ok(false);
                }
                z.c = z.l - v_1;
            }
            'once2: {
                let v_2 = z.l - z.c;
                'lab1: {
                    if !z.ends("in") {
                        break 'lab1;
                    }
                    if z.c > z.lb {
                        break 'lab1;
                    }
                    z.replace("n")?;
                    break 'once2;
                }
                z.c = z.l - v_2;
                z.delete()?;
            }
        }
        2 => {
            {
                let v_3 = z.l - z.c;
                'lab2: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'h' {
                        break 'lab2;
                    }
                    z.c -= 1;
                    if !r_r1(z, l)? {
                        break 'lab2;
                    }
                    return Ok(false);
                }
                z.c = z.l - v_3;
            }
            {
                let v_4 = z.l - z.c;
                'lab3: {
                    if !z.ends("en") {
                        break 'lab3;
                    }
                    if z.c > z.lb {
                        break 'lab3;
                    }
                    return Ok(false);
                }
                z.c = z.l - v_4;
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_lose_prefix(z: &mut Word, l: &mut Local) -> Stem {
    let mut among_var;
    z.bra = z.c;
    if !z.starts("ge") {
        return Ok(false);
    }
    z.ket = z.c;
    {
        let v_1 = z.c;
        {
            let ret = z.skip(3);
            if ret < 0 {
                return Ok(false);
            }
            z.c = ret;
        }
        z.c = v_1;
    }
    {
        let v_2 = z.c;
        'loop1: loop {
            let v_3 = z.c;
            'lab0: {
                'once2: {
                    let v_4 = z.c;
                    'lab1: {
                        if !z.starts("ij") {
                            break 'lab1;
                        }
                        break 'once2;
                    }
                    z.c = v_4;
                    if z.inside(G_V, 97, 252, false) != 0 {
                        break 'lab0;
                    }
                }
                break 'loop1;
            }
            z.c = v_3;
            {
                let ret = z.skip(1);
                if ret < 0 {
                    return Ok(false);
                }
                z.c = ret;
            }
        }
        'loop3: loop {
            let v_5 = z.c;
            'lab2: {
                'once4: {
                    let v_6 = z.c;
                    'lab3: {
                        if !z.starts("ij") {
                            break 'lab3;
                        }
                        break 'once4;
                    }
                    z.c = v_6;
                    if z.inside(G_V, 97, 252, false) != 0 {
                        break 'lab2;
                    }
                }
                continue 'loop3;
            }
            z.c = v_5;
            break 'loop3;
        }
        'lab4: {
            if z.c < z.l {
                break 'lab4;
            }
            return Ok(false);
        }
        z.c = v_2;
    }
    if z.c + 2 >= z.l || z.at(z.c + 2) >> 5 != 3 || ((1314818 >> (z.at(z.c + 2) & 0x1f)) & 1) == 0 {
        among_var = -1;
    } else {
        among_var = z.among(A_9);
    }
    if among_var == 1 {
        return Ok(false);
    }
    l.b_ge_removed = true;
    z.delete()?;
    {
        let v_7 = z.c;
        z.bra = z.c;
        'lab5: {
            if z.c + 1 >= z.l || (z.at(z.c + 1) != 171 && z.at(z.c + 1) != 175) {
                break 'lab5;
            }
            among_var = z.among(A_10);
            if among_var == 0 {
                break 'lab5;
            }
            z.ket = z.c;
            match among_var {
                1 => {
                    z.replace("e")?;
                }
                2 => {
                    z.replace("i")?;
                }
                _ => {}
            }
        }
        z.c = v_7;
    }
    Ok(true)
}

fn r_lose_infix(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        let ret = z.skip(1);
        if ret < 0 {
            return Ok(false);
        }
        z.c = ret;
    }
    'loop1: loop {
        z.bra = z.c;
        'lab0: {
            if !z.starts("ge") {
                break 'lab0;
            }
            z.ket = z.c;
            break 'loop1;
        }
        {
            let ret = z.skip(1);
            if ret < 0 {
                return Ok(false);
            }
            z.c = ret;
        }
    }
    {
        let v_1 = z.c;
        {
            let ret = z.skip(3);
            if ret < 0 {
                return Ok(false);
            }
            z.c = ret;
        }
        z.c = v_1;
    }
    {
        let v_2 = z.c;
        'loop2: loop {
            let v_3 = z.c;
            'lab1: {
                'once3: {
                    let v_4 = z.c;
                    'lab2: {
                        if !z.starts("ij") {
                            break 'lab2;
                        }
                        break 'once3;
                    }
                    z.c = v_4;
                    if z.inside(G_V, 97, 252, false) != 0 {
                        break 'lab1;
                    }
                }
                break 'loop2;
            }
            z.c = v_3;
            {
                let ret = z.skip(1);
                if ret < 0 {
                    return Ok(false);
                }
                z.c = ret;
            }
        }
        'loop4: loop {
            let v_5 = z.c;
            'lab3: {
                'once5: {
                    let v_6 = z.c;
                    'lab4: {
                        if !z.starts("ij") {
                            break 'lab4;
                        }
                        break 'once5;
                    }
                    z.c = v_6;
                    if z.inside(G_V, 97, 252, false) != 0 {
                        break 'lab3;
                    }
                }
                continue 'loop4;
            }
            z.c = v_5;
            break 'loop4;
        }
        'lab5: {
            if z.c < z.l {
                break 'lab5;
            }
            return Ok(false);
        }
        z.c = v_2;
    }
    l.b_ge_removed = true;
    z.delete()?;
    {
        let v_7 = z.c;
        z.bra = z.c;
        'lab6: {
            if z.c + 1 >= z.l || (z.at(z.c + 1) != 171 && z.at(z.c + 1) != 175) {
                break 'lab6;
            }
            among_var = z.among(A_11);
            if among_var == 0 {
                break 'lab6;
            }
            z.ket = z.c;
            match among_var {
                1 => {
                    z.replace("e")?;
                }
                2 => {
                    z.replace("i")?;
                }
                _ => {}
            }
        }
        z.c = v_7;
    }
    Ok(true)
}

fn r_measure(z: &mut Word, l: &mut Local) -> Stem {
    l.i_p1 = z.l;
    l.i_p2 = z.l;
    {
        let v_1 = z.c;
        'loop1: loop {
            'lab1: {
                if z.outside(G_V, 97, 252, false) != 0 {
                    break 'lab1;
                }
                continue 'loop1;
            }
            break 'loop1;
        }
        'lab0: {
            {
                let mut v_2 = 1;
                'loop2: loop {
                    let v_3 = z.c;
                    'lab2: {
                        'once3: {
                            let v_4 = z.c;
                            'lab3: {
                                if !z.starts("ij") {
                                    break 'lab3;
                                }
                                break 'once3;
                            }
                            z.c = v_4;
                            if z.inside(G_V, 97, 252, false) != 0 {
                                break 'lab2;
                            }
                        }
                        v_2 -= 1;
                        continue 'loop2;
                    }
                    z.c = v_3;
                    break 'loop2;
                }
                if v_2 > 0 {
                    break 'lab0;
                }
            }
            if z.outside(G_V, 97, 252, false) != 0 {
                break 'lab0;
            }
            l.i_p1 = z.c;
            'loop4: loop {
                'lab4: {
                    if z.outside(G_V, 97, 252, false) != 0 {
                        break 'lab4;
                    }
                    continue 'loop4;
                }
                break 'loop4;
            }
            {
                let mut v_5 = 1;
                'loop5: loop {
                    let v_6 = z.c;
                    'lab5: {
                        'once6: {
                            let v_7 = z.c;
                            'lab6: {
                                if !z.starts("ij") {
                                    break 'lab6;
                                }
                                break 'once6;
                            }
                            z.c = v_7;
                            if z.inside(G_V, 97, 252, false) != 0 {
                                break 'lab5;
                            }
                        }
                        v_5 -= 1;
                        continue 'loop5;
                    }
                    z.c = v_6;
                    break 'loop5;
                }
                if v_5 > 0 {
                    break 'lab0;
                }
            }
            if z.outside(G_V, 97, 252, false) != 0 {
                break 'lab0;
            }
            l.i_p2 = z.c;
        }
        z.c = v_1;
    }
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    let mut b_stemmed = false;
    if !r_measure(z, l)? {
        return Ok(false);
    }
    z.lb = z.c;
    z.c = z.l;
    {
        let v_1 = z.l - z.c;
        'lab0: {
            if !r_step_1(z, l)? {
                break 'lab0;
            }
            b_stemmed = true;
        }
        z.c = z.l - v_1;
    }
    {
        let v_2 = z.l - z.c;
        'lab1: {
            if !r_step_2(z, l)? {
                break 'lab1;
            }
            b_stemmed = true;
        }
        z.c = z.l - v_2;
    }
    {
        let v_3 = z.l - z.c;
        'lab2: {
            if !r_step_3(z, l)? {
                break 'lab2;
            }
            b_stemmed = true;
        }
        z.c = z.l - v_3;
    }
    {
        let v_4 = z.l - z.c;
        'lab3: {
            if !r_step_4(z, l)? {
                break 'lab3;
            }
            b_stemmed = true;
        }
        z.c = z.l - v_4;
    }
    z.c = z.lb;
    l.b_ge_removed = false;
    {
        let v_5 = z.c;
        'lab4: {
            {
                let v_6 = z.c;
                if !r_lose_prefix(z, l)? {
                    break 'lab4;
                }
                z.c = v_6;
                r_measure(z, l)?;
            }
        }
        z.c = v_5;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        let v_7 = z.l - z.c;
        'lab5: {
            if !l.b_ge_removed {
                break 'lab5;
            }
            b_stemmed = true;
            if !r_step_1c(z, l)? {
                break 'lab5;
            }
        }
        z.c = z.l - v_7;
    }
    z.c = z.lb;
    l.b_ge_removed = false;
    {
        let v_8 = z.c;
        'lab6: {
            {
                let v_9 = z.c;
                if !r_lose_infix(z, l)? {
                    break 'lab6;
                }
                z.c = v_9;
                r_measure(z, l)?;
            }
        }
        z.c = v_8;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        let v_10 = z.l - z.c;
        'lab7: {
            if !l.b_ge_removed {
                break 'lab7;
            }
            b_stemmed = true;
            if !r_step_1c(z, l)? {
                break 'lab7;
            }
        }
        z.c = z.l - v_10;
    }
    z.c = z.lb;
    z.c = z.l;
    {
        let v_11 = z.l - z.c;
        'lab8: {
            if !r_step_7(z)? {
                break 'lab8;
            }
            b_stemmed = true;
        }
        z.c = z.l - v_11;
    }
    {
        let v_12 = z.l - z.c;
        'lab9: {
            if !b_stemmed {
                break 'lab9;
            }
            if !r_step_6(z)? {
                break 'lab9;
            }
        }
        z.c = z.l - v_12;
    }
    z.c = z.lb;
    Ok(true)
}

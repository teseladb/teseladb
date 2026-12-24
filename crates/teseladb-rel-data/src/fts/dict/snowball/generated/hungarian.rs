//! The stemmer `hungarian`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[Among("á", 0, 1, 0), Among("é", 0, 2, 0)];
static A_1: &[Among] = &[
    Among("bb", 0, -1, 0),
    Among("cc", 0, -1, 0),
    Among("dd", 0, -1, 0),
    Among("ff", 0, -1, 0),
    Among("gg", 0, -1, 0),
    Among("jj", 0, -1, 0),
    Among("kk", 0, -1, 0),
    Among("ll", 0, -1, 0),
    Among("mm", 0, -1, 0),
    Among("nn", 0, -1, 0),
    Among("pp", 0, -1, 0),
    Among("rr", 0, -1, 0),
    Among("ccs", 0, -1, 0),
    Among("ss", 0, -1, 0),
    Among("zzs", 0, -1, 0),
    Among("tt", 0, -1, 0),
    Among("vv", 0, -1, 0),
    Among("ggy", 0, -1, 0),
    Among("lly", 0, -1, 0),
    Among("nny", 0, -1, 0),
    Among("tty", 0, -1, 0),
    Among("ssz", 0, -1, 0),
    Among("zz", 0, -1, 0),
];
static A_2: &[Among] = &[Among("al", 0, 1, 0), Among("el", 0, 1, 0)];
static A_3: &[Among] = &[
    Among("ba", 0, -1, 0),
    Among("ra", 0, -1, 0),
    Among("be", 0, -1, 0),
    Among("re", 0, -1, 0),
    Among("ig", 0, -1, 0),
    Among("nak", 0, -1, 0),
    Among("nek", 0, -1, 0),
    Among("val", 0, -1, 0),
    Among("vel", 0, -1, 0),
    Among("ul", 0, -1, 0),
    Among("ből", 0, -1, 0),
    Among("ről", 0, -1, 0),
    Among("től", 0, -1, 0),
    Among("nál", 0, -1, 0),
    Among("nél", 0, -1, 0),
    Among("ból", 0, -1, 0),
    Among("ról", 0, -1, 0),
    Among("tól", 0, -1, 0),
    Among("ül", 0, -1, 0),
    Among("n", 0, -1, 0),
    Among("an", -1, -1, 0),
    Among("ban", -1, -1, 0),
    Among("en", -3, -1, 0),
    Among("ben", -1, -1, 0),
    Among("képpen", -2, -1, 0),
    Among("on", -6, -1, 0),
    Among("ön", -7, -1, 0),
    Among("képp", 0, -1, 0),
    Among("kor", 0, -1, 0),
    Among("t", 0, -1, 0),
    Among("at", -1, -1, 0),
    Among("et", -2, -1, 0),
    Among("ként", -3, -1, 0),
    Among("anként", -1, -1, 0),
    Among("enként", -2, -1, 0),
    Among("onként", -3, -1, 0),
    Among("ot", -7, -1, 0),
    Among("ért", -8, -1, 0),
    Among("öt", -9, -1, 0),
    Among("hez", 0, -1, 0),
    Among("hoz", 0, -1, 0),
    Among("höz", 0, -1, 0),
    Among("vá", 0, -1, 0),
    Among("vé", 0, -1, 0),
];
static A_4: &[Among] = &[Among("án", 0, 2, 0), Among("én", 0, 1, 0), Among("ánként", 0, 2, 0)];
static A_5: &[Among] = &[
    Among("stul", 0, 1, 0),
    Among("astul", -1, 1, 0),
    Among("ástul", -2, 2, 0),
    Among("stül", 0, 1, 0),
    Among("estül", -1, 1, 0),
    Among("éstül", -2, 3, 0),
];
static A_6: &[Among] = &[Among("á", 0, 1, 0), Among("é", 0, 1, 0)];
static A_7: &[Among] = &[
    Among("k", 0, 3, 0),
    Among("ak", -1, 3, 0),
    Among("ek", -2, 3, 0),
    Among("ok", -3, 3, 0),
    Among("ák", -4, 1, 0),
    Among("ék", -5, 2, 0),
    Among("ök", -6, 3, 0),
];
static A_8: &[Among] = &[
    Among("éi", 0, 1, 0),
    Among("áéi", -1, 3, 0),
    Among("ééi", -2, 2, 0),
    Among("é", 0, 1, 0),
    Among("ké", -1, 1, 0),
    Among("aké", -1, 1, 0),
    Among("eké", -2, 1, 0),
    Among("oké", -3, 1, 0),
    Among("áké", -4, 3, 0),
    Among("éké", -5, 2, 0),
    Among("öké", -6, 1, 0),
    Among("éé", -8, 2, 0),
];
static A_9: &[Among] = &[
    Among("a", 0, 1, 0),
    Among("ja", -1, 1, 0),
    Among("d", 0, 1, 0),
    Among("ad", -1, 1, 0),
    Among("ed", -2, 1, 0),
    Among("od", -3, 1, 0),
    Among("ád", -4, 2, 0),
    Among("éd", -5, 3, 0),
    Among("öd", -6, 1, 0),
    Among("e", 0, 1, 0),
    Among("je", -1, 1, 0),
    Among("nk", 0, 1, 0),
    Among("unk", -1, 1, 0),
    Among("ánk", -2, 2, 0),
    Among("énk", -3, 3, 0),
    Among("ünk", -4, 1, 0),
    Among("uk", 0, 1, 0),
    Among("juk", -1, 1, 0),
    Among("ájuk", -1, 2, 0),
    Among("ük", 0, 1, 0),
    Among("jük", -1, 1, 0),
    Among("éjük", -1, 3, 0),
    Among("m", 0, 1, 0),
    Among("am", -1, 1, 0),
    Among("em", -2, 1, 0),
    Among("om", -3, 1, 0),
    Among("ám", -4, 2, 0),
    Among("ém", -5, 3, 0),
    Among("o", 0, 1, 0),
    Among("á", 0, 2, 0),
    Among("é", 0, 3, 0),
];
static A_10: &[Among] = &[
    Among("id", 0, 1, 0),
    Among("aid", -1, 1, 0),
    Among("jaid", -1, 1, 0),
    Among("eid", -3, 1, 0),
    Among("jeid", -1, 1, 0),
    Among("áid", -5, 2, 0),
    Among("éid", -6, 3, 0),
    Among("i", 0, 1, 0),
    Among("ai", -1, 1, 0),
    Among("jai", -1, 1, 0),
    Among("ei", -3, 1, 0),
    Among("jei", -1, 1, 0),
    Among("ái", -5, 2, 0),
    Among("éi", -6, 3, 0),
    Among("itek", 0, 1, 0),
    Among("eitek", -1, 1, 0),
    Among("jeitek", -1, 1, 0),
    Among("éitek", -3, 3, 0),
    Among("ik", 0, 1, 0),
    Among("aik", -1, 1, 0),
    Among("jaik", -1, 1, 0),
    Among("eik", -3, 1, 0),
    Among("jeik", -1, 1, 0),
    Among("áik", -5, 2, 0),
    Among("éik", -6, 3, 0),
    Among("ink", 0, 1, 0),
    Among("aink", -1, 1, 0),
    Among("jaink", -1, 1, 0),
    Among("eink", -3, 1, 0),
    Among("jeink", -1, 1, 0),
    Among("áink", -5, 2, 0),
    Among("éink", -6, 3, 0),
    Among("aitok", 0, 1, 0),
    Among("jaitok", -1, 1, 0),
    Among("áitok", 0, 2, 0),
    Among("im", 0, 1, 0),
    Among("aim", -1, 1, 0),
    Among("jaim", -1, 1, 0),
    Among("eim", -3, 1, 0),
    Among("jeim", -1, 1, 0),
    Among("áim", -5, 2, 0),
    Among("éim", -6, 3, 0),
];
static G_V: &[u8] = &[
    17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 17, 36, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 0, 0, 0, 1,
];

#[derive(Default)]
struct Local {
    i_p1: i32,
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    l.i_p1 = z.l;
    'once1: {
        let v_1 = z.c;
        'lab0: {
            if z.inside(G_V, 97, 369, false) != 0 {
                break 'lab0;
            }
            {
                let v_2 = z.c;
                'lab1: {
                    {
                        let ret = z.inside(G_V, 97, 369, true);
                        if ret < 0 {
                            break 'lab1;
                        }
                        z.c += ret;
                    }
                    l.i_p1 = z.c;
                }
                z.c = v_2;
            }
            break 'once1;
        }
        z.c = v_1;
        {
            let ret = z.outside(G_V, 97, 369, true);
            if ret < 0 {
                return Ok(false);
            }
            z.c += ret;
        }
        l.i_p1 = z.c;
    }
    Ok(true)
}

fn r_r1(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p1 <= z.c)
}

fn r_v_ending(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 161 && z.at(z.c - 1) != 169) {
        return Ok(false);
    }
    let among_var = z.among_back(A_0);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r1(z, l)? {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.replace("a")?;
        }
        2 => {
            z.replace("e")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_double(z: &mut Word) -> Stem {
    {
        let v_1 = z.l - z.c;
        if z.c - 1 <= z.lb
            || z.at(z.c - 1) >> 5 != 3
            || ((106790108 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            return Ok(false);
        }
        if z.among_back(A_1) == 0 {
            return Ok(false);
        }
        z.c = z.l - v_1;
    }
    Ok(true)
}

fn r_undouble(z: &mut Word) -> Stem {
    {
        let ret = z.skip_back(1);
        if ret < 0 {
            return Ok(false);
        }
        z.c = ret;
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

fn r_instrum(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) != 108 {
        return Ok(false);
    }
    if z.among_back(A_2) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r1(z, l)? {
        return Ok(false);
    }
    if !r_double(z)? {
        return Ok(false);
    }
    z.delete()?;
    r_undouble(z)
}

fn r_case(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_3) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r1(z, l)? {
        return Ok(false);
    }
    z.delete()?;
    r_v_ending(z, l)
}

fn r_case_special(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 2 <= z.lb || (z.at(z.c - 1) != 110 && z.at(z.c - 1) != 116) {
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
            z.replace("e")?;
        }
        2 => {
            z.replace("a")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_case_other(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 3 <= z.lb || z.at(z.c - 1) != 108 {
        return Ok(false);
    }
    let among_var = z.among_back(A_5);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r1(z, l)? {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => {
            z.replace("a")?;
        }
        3 => {
            z.replace("e")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_factive(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 161 && z.at(z.c - 1) != 169) {
        return Ok(false);
    }
    if z.among_back(A_6) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r1(z, l)? {
        return Ok(false);
    }
    if !r_double(z)? {
        return Ok(false);
    }
    z.delete()?;
    r_undouble(z)
}

fn r_plural(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || z.at(z.c - 1) != 107 {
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
            z.replace("a")?;
        }
        2 => {
            z.replace("e")?;
        }
        3 => {
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_owned(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 105 && z.at(z.c - 1) != 169) {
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
            z.delete()?;
        }
        2 => {
            z.replace("e")?;
        }
        3 => {
            z.replace("a")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_sing_owner(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_9);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r1(z, l)? {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => {
            z.replace("a")?;
        }
        3 => {
            z.replace("e")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_plur_owner(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((10768 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among_back(A_10);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r1(z, l)? {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => {
            z.replace("a")?;
        }
        3 => {
            z.replace("e")?;
        }
        _ => {}
    }
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    {
        let v_1 = z.c;
        r_mark_regions(z, l)?;
        z.c = v_1;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        let v_2 = z.l - z.c;
        r_instrum(z, l)?;
        z.c = z.l - v_2;
    }
    {
        let v_3 = z.l - z.c;
        r_case(z, l)?;
        z.c = z.l - v_3;
    }
    {
        let v_4 = z.l - z.c;
        r_case_special(z, l)?;
        z.c = z.l - v_4;
    }
    {
        let v_5 = z.l - z.c;
        r_case_other(z, l)?;
        z.c = z.l - v_5;
    }
    {
        let v_6 = z.l - z.c;
        r_factive(z, l)?;
        z.c = z.l - v_6;
    }
    {
        let v_7 = z.l - z.c;
        r_owned(z, l)?;
        z.c = z.l - v_7;
    }
    {
        let v_8 = z.l - z.c;
        r_sing_owner(z, l)?;
        z.c = z.l - v_8;
    }
    {
        let v_9 = z.l - z.c;
        r_plur_owner(z, l)?;
        z.c = z.l - v_9;
    }
    {
        let v_10 = z.l - z.c;
        r_plural(z, l)?;
        z.c = z.l - v_10;
    }
    z.c = z.lb;
    Ok(true)
}

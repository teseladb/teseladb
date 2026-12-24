//! The stemmer `norwegian`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("", 0, 1, 0),
    Among("ind", -1, -1, 0),
    Among("kk", -2, -1, 0),
    Among("nk", -3, -1, 0),
    Among("amm", -4, -1, 0),
    Among("omm", -5, -1, 0),
    Among("kap", -6, -1, 0),
    Among("skap", -1, 1, 0),
    Among("pp", -8, -1, 0),
    Among("lt", -9, -1, 0),
    Among("ast", -10, -1, 0),
    Among("øst", -11, -1, 0),
    Among("v", -12, -1, 0),
    Among("hav", -1, 1, 0),
    Among("giv", -2, 1, 0),
];
static A_1: &[Among] = &[
    Among("a", 0, 1, 0),
    Among("e", 0, 1, 0),
    Among("ede", -1, 1, 0),
    Among("ande", -2, 1, 0),
    Among("ende", -3, 1, 0),
    Among("ane", -4, 1, 0),
    Among("ene", -5, 1, 0),
    Among("hetene", -1, 1, 0),
    Among("erte", -7, 4, 0),
    Among("en", 0, 1, 0),
    Among("heten", -1, 1, 0),
    Among("ar", 0, 1, 0),
    Among("er", 0, 1, 0),
    Among("heter", -1, 1, 0),
    Among("s", 0, 3, 0),
    Among("as", -1, 1, 0),
    Among("es", -2, 1, 0),
    Among("edes", -1, 1, 0),
    Among("endes", -2, 1, 0),
    Among("enes", -3, 1, 0),
    Among("hetenes", -1, 1, 0),
    Among("ens", -7, 1, 0),
    Among("hetens", -1, 1, 0),
    Among("ers", -9, 2, 0),
    Among("ets", -10, 1, 0),
    Among("et", 0, 1, 0),
    Among("het", -1, 1, 0),
    Among("ert", 0, 4, 0),
    Among("ast", 0, 1, 0),
];
static A_2: &[Among] = &[Among("dt", 0, -1, 0), Among("vt", 0, -1, 0)];
static A_3: &[Among] = &[
    Among("leg", 0, 1, 0),
    Among("eleg", -1, 1, 0),
    Among("ig", 0, 1, 0),
    Among("eig", -1, 1, 0),
    Among("lig", -2, 1, 0),
    Among("elig", -1, 1, 0),
    Among("els", 0, 1, 0),
    Among("lov", 0, 1, 0),
    Among("elov", -1, 1, 0),
    Among("slov", -2, 1, 0),
    Among("hetslov", -1, 1, 0),
];
static G_V: &[u8] = &[17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 48, 2, 142];
static G_S_ENDING: &[u8] = &[119, 125, 148, 1];

#[derive(Default)]
struct Local {
    i_p1: i32,
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    let i_x;
    l.i_p1 = z.l;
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
        let ret = z.outside(G_V, 97, 248, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    {
        let ret = z.inside(G_V, 97, 248, true);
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
    Ok(true)
}

fn r_main_suffix(z: &mut Word, l: &mut Local) -> Stem {
    let mut among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((1851426 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            z.lb = v_1;
            return Ok(false);
        }
        among_var = z.among_back(A_1);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => {
            if z.c <= z.lb
                || z.at(z.c - 1) >> 5 != 3
                || ((5318672 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                among_var = 1;
            } else {
                among_var = z.among_back(A_0);
            }
            if among_var == 1 {
                z.delete()?;
            }
        }
        3 => {
            'once3: {
                let v_2 = z.l - z.c;
                'lab0: {
                    if z.inside_back(G_S_ENDING, 98, 122, false) != 0 {
                        break 'lab0;
                    }
                    break 'once3;
                }
                z.c = z.l - v_2;
                'lab1: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'r' {
                        break 'lab1;
                    }
                    z.c -= 1;
                    {
                        let v_3 = z.l - z.c;
                        'lab2: {
                            if z.c <= z.lb || z.at(z.c - 1) != b'e' {
                                break 'lab2;
                            }
                            z.c -= 1;
                            break 'lab1;
                        }
                        z.c = z.l - v_3;
                    }
                    break 'once3;
                }
                z.c = z.l - v_2;
                if z.c <= z.lb || z.at(z.c - 1) != b'k' {
                    return Ok(false);
                }
                z.c -= 1;
                if z.outside_back(G_V, 97, 248, false) != 0 {
                    return Ok(false);
                }
            }
            z.delete()?;
        }
        4 => {
            z.replace("er")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_consonant_pair(z: &mut Word, l: &mut Local) -> Stem {
    {
        let v_1 = z.l - z.c;
        {
            if z.c < l.i_p1 {
                return Ok(false);
            }
            let v_2 = z.lb;
            z.lb = l.i_p1;
            z.ket = z.c;
            if z.c - 1 <= z.lb || z.at(z.c - 1) != 116 {
                z.lb = v_2;
                return Ok(false);
            }
            if z.among_back(A_2) == 0 {
                z.lb = v_2;
                return Ok(false);
            }
            z.bra = z.c;
            z.lb = v_2;
        }
        z.c = z.l - v_1;
    }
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

fn r_other_suffix(z: &mut Word, l: &mut Local) -> Stem {
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c - 1 <= z.lb
            || z.at(z.c - 1) >> 5 != 3
            || ((4718720 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            z.lb = v_1;
            return Ok(false);
        }
        if z.among_back(A_3) == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    z.delete()?;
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
        r_main_suffix(z, l)?;
        z.c = z.l - v_2;
    }
    {
        let v_3 = z.l - z.c;
        r_consonant_pair(z, l)?;
        z.c = z.l - v_3;
    }
    {
        let v_4 = z.l - z.c;
        r_other_suffix(z, l)?;
        z.c = z.l - v_4;
    }
    z.c = z.lb;
    Ok(true)
}

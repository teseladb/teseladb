//! The stemmer `swedish`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("fab", 0, -1, 0),
    Among("h", 0, -1, 0),
    Among("pak", 0, -1, 0),
    Among("rak", 0, -1, 0),
    Among("stak", 0, -1, 0),
    Among("kom", 0, -1, 0),
    Among("iet", 0, -1, 0),
    Among("cit", 0, -1, 0),
    Among("dit", 0, -1, 0),
    Among("alit", 0, -1, 0),
    Among("ilit", 0, -1, 0),
    Among("mit", 0, -1, 0),
    Among("nit", 0, -1, 0),
    Among("pit", 0, -1, 0),
    Among("rit", 0, -1, 0),
    Among("sit", 0, -1, 0),
    Among("tit", 0, -1, 0),
    Among("uit", 0, -1, 0),
    Among("ivit", 0, -1, 0),
    Among("kvit", 0, -1, 0),
    Among("xit", 0, -1, 0),
];
static A_1: &[Among] = &[
    Among("a", 0, 1, 0),
    Among("arna", -1, 1, 0),
    Among("erna", -2, 1, 0),
    Among("heterna", -1, 1, 0),
    Among("orna", -4, 1, 0),
    Among("ad", 0, 1, 0),
    Among("e", 0, 1, 0),
    Among("ade", -1, 1, 0),
    Among("ande", -2, 1, 0),
    Among("arne", -3, 1, 0),
    Among("are", -4, 1, 0),
    Among("aste", -5, 1, 0),
    Among("en", 0, 1, 0),
    Among("anden", -1, 1, 0),
    Among("aren", -2, 1, 0),
    Among("heten", -3, 1, 0),
    Among("ern", 0, 1, 0),
    Among("ar", 0, 1, 0),
    Among("er", 0, 1, 0),
    Among("heter", -1, 1, 0),
    Among("or", 0, 1, 0),
    Among("s", 0, 2, 0),
    Among("as", -1, 1, 0),
    Among("arnas", -1, 1, 0),
    Among("ernas", -2, 1, 0),
    Among("ornas", -3, 1, 0),
    Among("es", -5, 1, 0),
    Among("ades", -1, 1, 0),
    Among("andes", -2, 1, 0),
    Among("ens", -8, 1, 0),
    Among("arens", -1, 1, 0),
    Among("hetens", -2, 1, 0),
    Among("erns", -11, 1, 0),
    Among("at", 0, 1, 0),
    Among("et", 0, 3, 0),
    Among("andet", -1, 1, 0),
    Among("het", -2, 1, 0),
    Among("ast", 0, 1, 0),
];
static A_2: &[Among] = &[
    Among("dd", 0, -1, 0),
    Among("gd", 0, -1, 0),
    Among("nn", 0, -1, 0),
    Among("dt", 0, -1, 0),
    Among("gt", 0, -1, 0),
    Among("kt", 0, -1, 0),
    Among("tt", 0, -1, 0),
];
static A_3: &[Among] = &[
    Among("ig", 0, 1, 0),
    Among("lig", -1, 1, 0),
    Among("els", 0, 1, 0),
    Among("fullt", 0, 3, 0),
    Among("öst", 0, 2, 0),
];
static G_V: &[u8] = &[17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 24, 0, 32];
static G_S_ENDING: &[u8] = &[119, 127, 149];
static G_OST_ENDING: &[u8] = &[173, 58];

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
        let ret = z.outside(G_V, 97, 246, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    {
        let ret = z.inside(G_V, 97, 246, true);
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

fn r_et_condition(z: &mut Word) -> Stem {
    {
        let v_1 = z.l - z.c;
        if z.outside_back(G_V, 97, 246, false) != 0 {
            return Ok(false);
        }
        if z.inside_back(G_V, 97, 246, false) != 0 {
            return Ok(false);
        }
        'lab0: {
            if z.c > z.lb {
                break 'lab0;
            }
            return Ok(false);
        }
        z.c = z.l - v_1;
        {
            let v_2 = z.l - z.c;
            'lab1: {
                if z.c <= z.lb
                    || z.at(z.c - 1) >> 5 != 3
                    || ((1059076 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                {
                    break 'lab1;
                }
                if z.among_back(A_0) == 0 {
                    break 'lab1;
                }
                return Ok(false);
            }
            z.c = z.l - v_2;
        }
    }
    Ok(true)
}

fn r_main_suffix(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((1851442 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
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
            'once2: {
                let v_2 = z.l - z.c;
                'lab0: {
                    if !z.ends("et") {
                        break 'lab0;
                    }
                    if !r_et_condition(z)? {
                        break 'lab0;
                    }
                    z.bra = z.c;
                    break 'once2;
                }
                z.c = z.l - v_2;
                if z.inside_back(G_S_ENDING, 98, 121, false) != 0 {
                    return Ok(false);
                }
            }
            z.delete()?;
        }
        3 => {
            if !r_et_condition(z)? {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_consonant_pair(z: &mut Word, l: &mut Local) -> Stem {
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        {
            let v_2 = z.l - z.c;
            if z.c - 1 <= z.lb
                || z.at(z.c - 1) >> 5 != 3
                || ((1064976 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                z.lb = v_1;
                return Ok(false);
            }
            if z.among_back(A_2) == 0 {
                z.lb = v_1;
                return Ok(false);
            }
            z.c = z.l - v_2;
            z.ket = z.c;
            {
                let ret = z.skip_back(1);
                if ret < 0 {
                    z.lb = v_1;
                    return Ok(false);
                }
                z.c = ret;
            }
            z.bra = z.c;
            z.delete()?;
        }
        z.lb = v_1;
    }
    Ok(true)
}

fn r_other_suffix(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c - 1 <= z.lb
            || z.at(z.c - 1) >> 5 != 3
            || ((1572992 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            z.lb = v_1;
            return Ok(false);
        }
        among_var = z.among_back(A_3);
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
            if z.inside_back(G_OST_ENDING, 105, 118, false) != 0 {
                return Ok(false);
            }
            z.replace("ös")?;
        }
        3 => {
            z.replace("full")?;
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

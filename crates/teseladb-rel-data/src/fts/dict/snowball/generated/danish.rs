//! The stemmer `danish`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("hed", 0, 1, 0),
    Among("ethed", -1, 1, 0),
    Among("ered", 0, 1, 0),
    Among("e", 0, 1, 0),
    Among("erede", -1, 1, 0),
    Among("ende", -2, 1, 0),
    Among("erende", -1, 1, 0),
    Among("ene", -4, 1, 0),
    Among("erne", -5, 1, 0),
    Among("ere", -6, 1, 0),
    Among("en", 0, 1, 0),
    Among("heden", -1, 1, 0),
    Among("eren", -2, 1, 0),
    Among("er", 0, 1, 0),
    Among("heder", -1, 1, 0),
    Among("erer", -2, 1, 0),
    Among("s", 0, 2, 0),
    Among("heds", -1, 1, 0),
    Among("es", -2, 1, 0),
    Among("endes", -1, 1, 0),
    Among("erendes", -1, 1, 0),
    Among("enes", -3, 1, 0),
    Among("ernes", -4, 1, 0),
    Among("eres", -5, 1, 0),
    Among("ens", -8, 1, 0),
    Among("hedens", -1, 1, 0),
    Among("erens", -2, 1, 0),
    Among("ers", -11, 1, 0),
    Among("ets", -12, 1, 0),
    Among("erets", -1, 1, 0),
    Among("et", 0, 1, 0),
    Among("eret", -1, 1, 0),
];
static A_1: &[Among] =
    &[Among("gd", 0, -1, 0), Among("dt", 0, -1, 0), Among("gt", 0, -1, 0), Among("kt", 0, -1, 0)];
static A_2: &[Among] = &[
    Among("ig", 0, 1, 0),
    Among("lig", -1, 1, 0),
    Among("elig", -1, 1, 0),
    Among("els", 0, 1, 0),
    Among("løst", 0, 2, 0),
];
static G_C: &[u8] = &[119, 223, 119, 1];
static G_V: &[u8] = &[17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 48, 0, 128];
static G_S_ENDING: &[u8] = &[239, 254, 42, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16];

#[derive(Default)]
struct Local {
    i_p1: i32,
    s_ch: Vec<u8>,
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
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((1851440 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            z.lb = v_1;
            return Ok(false);
        }
        among_var = z.among_back(A_0);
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
            if z.inside_back(G_S_ENDING, 97, 229, false) != 0 {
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
        let v_1 = z.l - z.c;
        {
            if z.c < l.i_p1 {
                return Ok(false);
            }
            let v_2 = z.lb;
            z.lb = l.i_p1;
            z.ket = z.c;
            if z.c - 1 <= z.lb || (z.at(z.c - 1) != 100 && z.at(z.c - 1) != 116) {
                z.lb = v_2;
                return Ok(false);
            }
            if z.among_back(A_1) == 0 {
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
    let among_var;
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if !z.ends("st") {
                break 'lab0;
            }
            z.bra = z.c;
            if !z.ends("ig") {
                break 'lab0;
            }
            z.delete()?;
        }
        z.c = z.l - v_1;
    }
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_2 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c - 1 <= z.lb
            || z.at(z.c - 1) >> 5 != 3
            || ((1572992 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            z.lb = v_2;
            return Ok(false);
        }
        among_var = z.among_back(A_2);
        if among_var == 0 {
            z.lb = v_2;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_2;
    }
    match among_var {
        1 => {
            z.delete()?;
            {
                let v_3 = z.l - z.c;
                r_consonant_pair(z, l)?;
                z.c = z.l - v_3;
            }
        }
        2 => {
            z.replace("løs")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_undouble(z: &mut Word, l: &mut Local) -> Stem {
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.inside_back(G_C, 98, 122, false) != 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.copy_slice(&mut l.s_ch)?;
        z.lb = v_1;
    }
    if !z.ends(&l.s_ch) {
        return Ok(false);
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
    {
        let v_5 = z.l - z.c;
        r_undouble(z, l)?;
        z.c = z.l - v_5;
    }
    z.c = z.lb;
    Ok(true)
}

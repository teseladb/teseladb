//! The stemmer `irish`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("b'", 0, 1, 0),
    Among("bh", 0, 4, 0),
    Among("bhf", -1, 2, 0),
    Among("bp", 0, 8, 0),
    Among("ch", 0, 5, 0),
    Among("d'", 0, 1, 0),
    Among("d'fh", -1, 2, 0),
    Among("dh", 0, 6, 0),
    Among("dt", 0, 9, 0),
    Among("fh", 0, 2, 0),
    Among("gc", 0, 5, 0),
    Among("gh", 0, 7, 0),
    Among("h-", 0, 1, 0),
    Among("m'", 0, 1, 0),
    Among("mb", 0, 4, 0),
    Among("mh", 0, 10, 0),
    Among("n-", 0, 1, 0),
    Among("nd", 0, 6, 0),
    Among("ng", 0, 7, 0),
    Among("ph", 0, 8, 0),
    Among("sh", 0, 3, 0),
    Among("t-", 0, 1, 0),
    Among("th", 0, 9, 0),
    Among("ts", 0, 3, 0),
];
static A_1: &[Among] = &[
    Among("íochta", 0, 1, 0),
    Among("aíochta", -1, 1, 0),
    Among("ire", 0, 2, 0),
    Among("aire", -1, 2, 0),
    Among("abh", 0, 1, 0),
    Among("eabh", -1, 1, 0),
    Among("ibh", 0, 1, 0),
    Among("aibh", -1, 1, 0),
    Among("amh", 0, 1, 0),
    Among("eamh", -1, 1, 0),
    Among("imh", 0, 1, 0),
    Among("aimh", -1, 1, 0),
    Among("íocht", 0, 1, 0),
    Among("aíocht", -1, 1, 0),
    Among("irí", 0, 2, 0),
    Among("airí", -1, 2, 0),
];
static A_2: &[Among] = &[
    Among("óideacha", 0, 6, 0),
    Among("patacha", 0, 5, 0),
    Among("achta", 0, 1, 0),
    Among("arcachta", -1, 2, 0),
    Among("eachta", -2, 1, 0),
    Among("grafaíochta", 0, 4, 0),
    Among("paite", 0, 5, 0),
    Among("ach", 0, 1, 0),
    Among("each", -1, 1, 0),
    Among("óideach", -1, 6, 0),
    Among("gineach", -2, 3, 0),
    Among("patach", -4, 5, 0),
    Among("grafaíoch", 0, 4, 0),
    Among("pataigh", 0, 5, 0),
    Among("óidigh", 0, 6, 0),
    Among("achtúil", 0, 1, 0),
    Among("eachtúil", -1, 1, 0),
    Among("gineas", 0, 3, 0),
    Among("ginis", 0, 3, 0),
    Among("acht", 0, 1, 0),
    Among("arcacht", -1, 2, 0),
    Among("eacht", -2, 1, 0),
    Among("grafaíocht", 0, 4, 0),
    Among("arcachtaí", 0, 2, 0),
    Among("grafaíochtaí", 0, 4, 0),
];
static A_3: &[Among] = &[
    Among("imid", 0, 1, 0),
    Among("aimid", -1, 1, 0),
    Among("ímid", 0, 1, 0),
    Among("aímid", -1, 1, 0),
    Among("adh", 0, 2, 0),
    Among("eadh", -1, 2, 0),
    Among("faidh", 0, 1, 0),
    Among("fidh", 0, 1, 0),
    Among("áil", 0, 2, 0),
    Among("ain", 0, 2, 0),
    Among("tear", 0, 2, 0),
    Among("tar", 0, 2, 0),
];
static G_V: &[u8] = &[17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 17, 4, 2];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_p1: i32,
    i_pv: i32,
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    l.i_pv = z.l;
    l.i_p1 = z.l;
    l.i_p2 = z.l;
    {
        let v_1 = z.c;
        'lab0: {
            {
                let ret = z.outside(G_V, 97, 250, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            l.i_pv = z.c;
            {
                let ret = z.inside(G_V, 97, 250, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            l.i_p1 = z.c;
            {
                let ret = z.outside(G_V, 97, 250, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 250, true);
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

fn r_initial_morph(z: &mut Word) -> Stem {
    z.bra = z.c;
    let among_var = z.among(A_0);
    if among_var == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => {
            z.replace("f")?;
        }
        3 => {
            z.replace("s")?;
        }
        4 => {
            z.replace("b")?;
        }
        5 => {
            z.replace("c")?;
        }
        6 => {
            z.replace("d")?;
        }
        7 => {
            z.replace("g")?;
        }
        8 => {
            z.replace("p")?;
        }
        9 => {
            z.replace("t")?;
        }
        10 => {
            z.replace("m")?;
        }
        _ => {}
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

fn r_noun_sfx(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_1);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_deriv(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_2);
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
            z.replace("arc")?;
        }
        3 => {
            z.replace("gin")?;
        }
        4 => {
            z.replace("graf")?;
        }
        5 => {
            z.replace("paite")?;
        }
        6 => {
            z.replace("óid")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_verb_sfx(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 2 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((282896 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among_back(A_3);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            if !r_rv(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.delete()?;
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
        r_initial_morph(z)?;
        z.c = v_1;
    }
    r_mark_regions(z, l)?;
    z.lb = z.c;
    z.c = z.l;
    {
        let v_2 = z.l - z.c;
        r_noun_sfx(z, l)?;
        z.c = z.l - v_2;
    }
    {
        let v_3 = z.l - z.c;
        r_deriv(z, l)?;
        z.c = z.l - v_3;
    }
    {
        let v_4 = z.l - z.c;
        r_verb_sfx(z, l)?;
        z.c = z.l - v_4;
    }
    z.c = z.lb;
    Ok(true)
}

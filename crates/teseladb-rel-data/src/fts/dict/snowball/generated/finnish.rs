//! The stemmer `finnish`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("pa", 0, 1, 0),
    Among("sti", 0, 2, 0),
    Among("kaan", 0, 1, 0),
    Among("han", 0, 1, 0),
    Among("kin", 0, 1, 0),
    Among("hän", 0, 1, 0),
    Among("kään", 0, 1, 0),
    Among("ko", 0, 1, 0),
    Among("pä", 0, 1, 0),
    Among("kö", 0, 1, 0),
];
static A_1: &[Among] = &[
    Among("lla", 0, -1, 0),
    Among("na", 0, -1, 0),
    Among("ssa", 0, -1, 0),
    Among("ta", 0, -1, 0),
    Among("lta", -1, -1, 0),
    Among("sta", -2, -1, 0),
];
static A_2: &[Among] = &[
    Among("llä", 0, -1, 0),
    Among("nä", 0, -1, 0),
    Among("ssä", 0, -1, 0),
    Among("tä", 0, -1, 0),
    Among("ltä", -1, -1, 0),
    Among("stä", -2, -1, 0),
];
static A_3: &[Among] = &[Among("lle", 0, -1, 0), Among("ine", 0, -1, 0)];
static A_4: &[Among] = &[
    Among("nsa", 0, 3, 0),
    Among("mme", 0, 3, 0),
    Among("nne", 0, 3, 0),
    Among("ni", 0, 2, 0),
    Among("si", 0, 1, 0),
    Among("an", 0, 4, 0),
    Among("en", 0, 6, 0),
    Among("än", 0, 5, 0),
    Among("nsä", 0, 3, 0),
];
static A_5: &[Among] = &[
    Among("aa", 0, -1, 0),
    Among("ee", 0, -1, 0),
    Among("ii", 0, -1, 0),
    Among("oo", 0, -1, 0),
    Among("uu", 0, -1, 0),
    Among("ää", 0, -1, 0),
    Among("öö", 0, -1, 0),
];
static A_6: &[Among] = &[
    Among("a", 0, 8, 0),
    Among("lla", -1, -1, 0),
    Among("na", -2, -1, 0),
    Among("ssa", -3, -1, 0),
    Among("ta", -4, -1, 0),
    Among("lta", -1, -1, 0),
    Among("sta", -2, -1, 0),
    Among("tta", -3, 2, 0),
    Among("lle", 0, -1, 0),
    Among("ine", 0, -1, 0),
    Among("ksi", 0, -1, 0),
    Among("n", 0, 7, 0),
    Among("han", -1, 1, 0),
    Among("den", -2, -1, 1),
    Among("seen", -3, -1, 2),
    Among("hen", -4, 2, 0),
    Among("tten", -5, -1, 1),
    Among("hin", -6, 3, 0),
    Among("siin", -7, -1, 1),
    Among("hon", -8, 4, 0),
    Among("hän", -9, 5, 0),
    Among("hön", -10, 6, 0),
    Among("ä", 0, 8, 0),
    Among("llä", -1, -1, 0),
    Among("nä", -2, -1, 0),
    Among("ssä", -3, -1, 0),
    Among("tä", -4, -1, 0),
    Among("ltä", -1, -1, 0),
    Among("stä", -2, -1, 0),
    Among("ttä", -3, 2, 0),
];
static A_7: &[Among] = &[
    Among("eja", 0, -1, 0),
    Among("mma", 0, 1, 0),
    Among("imma", -1, -1, 0),
    Among("mpa", 0, 1, 0),
    Among("impa", -1, -1, 0),
    Among("mmi", 0, 1, 0),
    Among("immi", -1, -1, 0),
    Among("mpi", 0, 1, 0),
    Among("impi", -1, -1, 0),
    Among("ejä", 0, -1, 0),
    Among("mmä", 0, 1, 0),
    Among("immä", -1, -1, 0),
    Among("mpä", 0, 1, 0),
    Among("impä", -1, -1, 0),
];
static A_9: &[Among] = &[Among("mma", 0, 1, 0), Among("imma", -1, -1, 0)];
static G_AEI: &[u8] = &[17, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8];
static G_C: &[u8] = &[119, 223, 119, 1];
static G_V1: &[u8] = &[17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 32];
static G_V2: &[u8] = &[17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 32];
static G_PARTICLE_END: &[u8] = &[17, 97, 24, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 32];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_p1: i32,
    b_ending_removed: bool,
    s_x: Vec<u8>,
}

fn af_6(z: &mut Word, n: i32) -> Stem {
    match n {
        1 => r_vi(z),
        2 => r_long(z),
        _ => Ok(true),
    }
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    l.i_p1 = z.l;
    l.i_p2 = z.l;
    {
        let ret = z.outside(G_V1, 97, 246, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    {
        let ret = z.inside(G_V1, 97, 246, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    l.i_p1 = z.c;
    {
        let ret = z.outside(G_V1, 97, 246, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    {
        let ret = z.inside(G_V1, 97, 246, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    l.i_p2 = z.c;
    Ok(true)
}

fn r_r2(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p2 <= z.c)
}

fn r_particle_etc(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        among_var = z.among_back(A_0);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    match among_var {
        1 if z.inside_back(G_PARTICLE_END, 97, 246, false) != 0 => {
            return Ok(false);
        }
        2 if !r_r2(z, l)? => {
            return Ok(false);
        }
        _ => {}
    }
    z.delete()?;
    Ok(true)
}

fn r_possessive(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        among_var = z.among_back(A_4);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    match among_var {
        1 => {
            {
                let v_2 = z.l - z.c;
                'lab0: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'k' {
                        break 'lab0;
                    }
                    z.c -= 1;
                    return Ok(false);
                }
                z.c = z.l - v_2;
            }
            z.delete()?;
        }
        2 => {
            z.delete()?;
            z.ket = z.c;
            if !z.ends("kse") {
                return Ok(false);
            }
            z.bra = z.c;
            z.replace("ksi")?;
        }
        3 => {
            z.delete()?;
        }
        4 => {
            if z.c - 1 <= z.lb || z.at(z.c - 1) != 97 {
                return Ok(false);
            }
            if z.among_back(A_1) == 0 {
                return Ok(false);
            }
            z.delete()?;
        }
        5 => {
            if z.c - 2 <= z.lb || z.at(z.c - 1) != 164 {
                return Ok(false);
            }
            if z.among_back(A_2) == 0 {
                return Ok(false);
            }
            z.delete()?;
        }
        6 => {
            if z.c - 2 <= z.lb || z.at(z.c - 1) != 101 {
                return Ok(false);
            }
            if z.among_back(A_3) == 0 {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_long(z: &mut Word) -> Stem {
    Ok(z.among_back(A_5) != 0)
}

fn r_vi(z: &mut Word) -> Stem {
    if z.c <= z.lb || z.at(z.c - 1) != b'i' {
        return Ok(false);
    }
    z.c -= 1;
    Ok(z.inside_back(G_V2, 97, 246, false) == 0)
}

fn r_case_ending(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        among_var = z.among_back_if(A_6, &mut |z, n| af_6(z, n));
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    match among_var {
        1 => {
            if z.c <= z.lb || z.at(z.c - 1) != b'a' {
                return Ok(false);
            }
            z.c -= 1;
        }
        2 => {
            if z.c <= z.lb || z.at(z.c - 1) != b'e' {
                return Ok(false);
            }
            z.c -= 1;
        }
        3 => {
            if z.c <= z.lb || z.at(z.c - 1) != b'i' {
                return Ok(false);
            }
            z.c -= 1;
        }
        4 => {
            if z.c <= z.lb || z.at(z.c - 1) != b'o' {
                return Ok(false);
            }
            z.c -= 1;
        }
        5 if !z.ends("ä") => {
            return Ok(false);
        }
        6 if !z.ends("ö") => {
            return Ok(false);
        }
        7 => {
            let v_2 = z.l - z.c;
            'lab0: {
                {
                    let v_3 = z.l - z.c;
                    'once2: {
                        let v_4 = z.l - z.c;
                        'lab1: {
                            if !r_long(z)? {
                                break 'lab1;
                            }
                            break 'once2;
                        }
                        z.c = z.l - v_4;
                        if !z.ends("ie") {
                            z.c = z.l - v_2;
                            break 'lab0;
                        }
                    }
                    z.c = z.l - v_3;
                    {
                        let ret = z.skip_back(1);
                        if ret < 0 {
                            z.c = z.l - v_2;
                            break 'lab0;
                        }
                        z.c = ret;
                    }
                }
                z.bra = z.c;
            }
        }
        8 => {
            if z.inside_back(G_V1, 97, 246, false) != 0 {
                return Ok(false);
            }
            if z.inside_back(G_C, 98, 122, false) != 0 {
                return Ok(false);
            }
        }
        _ => {}
    }
    z.delete()?;
    l.b_ending_removed = true;
    Ok(true)
}

fn r_other_endings(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p2 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p2;
        z.ket = z.c;
        among_var = z.among_back(A_7);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    if among_var == 1 {
        {
            let v_2 = z.l - z.c;
            'lab0: {
                if !z.ends("po") {
                    break 'lab0;
                }
                return Ok(false);
            }
            z.c = z.l - v_2;
        }
    }
    z.delete()?;
    Ok(true)
}

fn r_i_plural(z: &mut Word, l: &mut Local) -> Stem {
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c <= z.lb || (z.at(z.c - 1) != 105 && z.at(z.c - 1) != 106) {
            z.lb = v_1;
            return Ok(false);
        }
        z.c -= 1;
        z.bra = z.c;
        z.lb = v_1;
    }
    z.delete()?;
    Ok(true)
}

fn r_t_plural(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c <= z.lb || z.at(z.c - 1) != b't' {
            z.lb = v_1;
            return Ok(false);
        }
        z.c -= 1;
        z.bra = z.c;
        {
            let v_2 = z.l - z.c;
            if z.inside_back(G_V1, 97, 246, false) != 0 {
                z.lb = v_1;
                return Ok(false);
            }
            z.c = z.l - v_2;
        }
        z.delete()?;
        z.lb = v_1;
    }
    {
        if z.c < l.i_p2 {
            return Ok(false);
        }
        let v_3 = z.lb;
        z.lb = l.i_p2;
        z.ket = z.c;
        if z.c - 2 <= z.lb || z.at(z.c - 1) != 97 {
            z.lb = v_3;
            return Ok(false);
        }
        among_var = z.among_back(A_9);
        if among_var == 0 {
            z.lb = v_3;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_3;
    }
    if among_var == 1 {
        {
            let v_4 = z.l - z.c;
            'lab0: {
                if !z.ends("po") {
                    break 'lab0;
                }
                return Ok(false);
            }
            z.c = z.l - v_4;
        }
    }
    z.delete()?;
    Ok(true)
}

fn r_tidy(z: &mut Word, l: &mut Local) -> Stem {
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        {
            let v_2 = z.l - z.c;
            'lab0: {
                {
                    let v_3 = z.l - z.c;
                    if !r_long(z)? {
                        break 'lab0;
                    }
                    z.c = z.l - v_3;
                    z.ket = z.c;
                    {
                        let ret = z.skip_back(1);
                        if ret < 0 {
                            break 'lab0;
                        }
                        z.c = ret;
                    }
                    z.bra = z.c;
                    z.delete()?;
                }
            }
            z.c = z.l - v_2;
        }
        {
            let v_4 = z.l - z.c;
            z.ket = z.c;
            'lab1: {
                if z.inside_back(G_AEI, 97, 228, false) != 0 {
                    break 'lab1;
                }
                z.bra = z.c;
                if z.inside_back(G_C, 98, 122, false) != 0 {
                    break 'lab1;
                }
                z.delete()?;
            }
            z.c = z.l - v_4;
        }
        {
            let v_5 = z.l - z.c;
            z.ket = z.c;
            'lab2: {
                if z.c <= z.lb || z.at(z.c - 1) != b'j' {
                    break 'lab2;
                }
                z.c -= 1;
                z.bra = z.c;
                'once1: {
                    let v_6 = z.l - z.c;
                    'lab3: {
                        if z.c <= z.lb || z.at(z.c - 1) != b'o' {
                            break 'lab3;
                        }
                        z.c -= 1;
                        break 'once1;
                    }
                    z.c = z.l - v_6;
                    if z.c <= z.lb || z.at(z.c - 1) != b'u' {
                        break 'lab2;
                    }
                    z.c -= 1;
                }
                z.delete()?;
            }
            z.c = z.l - v_5;
        }
        {
            let v_7 = z.l - z.c;
            z.ket = z.c;
            'lab4: {
                if z.c <= z.lb || z.at(z.c - 1) != b'o' {
                    break 'lab4;
                }
                z.c -= 1;
                z.bra = z.c;
                if z.c <= z.lb || z.at(z.c - 1) != b'j' {
                    break 'lab4;
                }
                z.c -= 1;
                z.delete()?;
            }
            z.c = z.l - v_7;
        }
        z.lb = v_1;
    }
    if z.inside_back(G_V1, 97, 246, true) < 0 {
        return Ok(false);
    }
    z.ket = z.c;
    if z.inside_back(G_C, 98, 122, false) != 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.copy_slice(&mut l.s_x)?;
    if !z.ends(&l.s_x) {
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
    l.b_ending_removed = false;
    z.lb = z.c;
    z.c = z.l;
    {
        let v_2 = z.l - z.c;
        r_particle_etc(z, l)?;
        z.c = z.l - v_2;
    }
    {
        let v_3 = z.l - z.c;
        r_possessive(z, l)?;
        z.c = z.l - v_3;
    }
    {
        let v_4 = z.l - z.c;
        r_case_ending(z, l)?;
        z.c = z.l - v_4;
    }
    {
        let v_5 = z.l - z.c;
        r_other_endings(z, l)?;
        z.c = z.l - v_5;
    }
    'once1: {
        'lab0: {
            if !l.b_ending_removed {
                break 'lab0;
            }
            {
                let v_6 = z.l - z.c;
                r_i_plural(z, l)?;
                z.c = z.l - v_6;
            }
            break 'once1;
        }
        {
            let v_7 = z.l - z.c;
            r_t_plural(z, l)?;
            z.c = z.l - v_7;
        }
    }
    {
        let v_8 = z.l - z.c;
        r_tidy(z, l)?;
        z.c = z.l - v_8;
    }
    z.c = z.lb;
    Ok(true)
}

//! The stemmer `indonesian`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[Among("kah", 0, 1, 0), Among("lah", 0, 1, 0), Among("pun", 0, 1, 0)];
static A_1: &[Among] = &[Among("nya", 0, 1, 0), Among("ku", 0, 1, 0), Among("mu", 0, 1, 0)];
static A_2: &[Among] = &[Among("i", 0, 2, 0), Among("an", 0, 1, 0)];
static A_3: &[Among] = &[
    Among("di", 0, 1, 0),
    Among("ke", 0, 3, 0),
    Among("me", 0, 1, 0),
    Among("mem", -1, 5, 0),
    Among("men", -2, 2, 0),
    Among("meng", -1, 1, 0),
    Among("pem", 0, 6, 0),
    Among("pen", 0, 4, 0),
    Among("peng", -1, 3, 0),
    Among("ter", 0, 1, 0),
];
static A_4: &[Among] = &[Among("be", 0, 2, 0), Among("pe", 0, 1, 0)];
static G_VOWEL: &[u8] = &[17, 65, 16];

#[derive(Default)]
struct Local {
    i_prefix: i32,
    i_measure: i32,
}

fn r_remove_particle(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 2 <= z.lb || (z.at(z.c - 1) != 104 && z.at(z.c - 1) != 110) {
        return Ok(false);
    }
    if z.among_back(A_0) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.i_measure -= 1;
    Ok(true)
}

fn r_remove_possessive_pronoun(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 97 && z.at(z.c - 1) != 117) {
        return Ok(false);
    }
    if z.among_back(A_1) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    l.i_measure -= 1;
    Ok(true)
}

fn r_remove_suffix(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || (z.at(z.c - 1) != 105 && z.at(z.c - 1) != 110) {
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
                if l.i_prefix == 3 {
                    break 'lab0;
                }
                if l.i_prefix == 2 {
                    break 'lab0;
                }
                if z.c <= z.lb || z.at(z.c - 1) != b'k' {
                    break 'lab0;
                }
                z.c -= 1;
                z.bra = z.c;
                break 'once2;
            }
            z.c = z.l - v_1;
            if l.i_prefix == 1 {
                return Ok(false);
            }
        }
        2 => {
            if l.i_prefix > 2 {
                return Ok(false);
            }
            {
                let v_2 = z.l - z.c;
                'lab1: {
                    if z.c <= z.lb || z.at(z.c - 1) != b's' {
                        break 'lab1;
                    }
                    z.c -= 1;
                    return Ok(false);
                }
                z.c = z.l - v_2;
            }
        }
        _ => {}
    }
    z.delete()?;
    l.i_measure -= 1;
    Ok(true)
}

fn r_remove_first_order_prefix(z: &mut Word, l: &mut Local) -> Stem {
    z.bra = z.c;
    if z.c + 1 >= z.l || (z.at(z.c + 1) != 105 && z.at(z.c + 1) != 101) {
        return Ok(false);
    }
    let among_var = z.among(A_3);
    if among_var == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    match among_var {
        1 => {
            z.delete()?;
            l.i_prefix = 1;
            l.i_measure -= 1;
        }
        2 => 'once2: {
            let v_1 = z.c;
            'lab0: {
                if z.c == z.l || z.at(z.c) != b'y' {
                    break 'lab0;
                }
                z.c += 1;
                {
                    let v_2 = z.c;
                    if z.inside(G_VOWEL, 97, 117, false) != 0 {
                        break 'lab0;
                    }
                    z.c = v_2;
                }
                z.ket = z.c;
                z.replace("s")?;
                l.i_prefix = 1;
                l.i_measure -= 1;
                break 'once2;
            }
            z.c = v_1;
            z.delete()?;
            l.i_prefix = 1;
            l.i_measure -= 1;
        }
        3 => {
            z.delete()?;
            l.i_prefix = 3;
            l.i_measure -= 1;
        }
        4 => 'once3: {
            let v_3 = z.c;
            'lab1: {
                if z.c == z.l || z.at(z.c) != b'y' {
                    break 'lab1;
                }
                z.c += 1;
                {
                    let v_4 = z.c;
                    if z.inside(G_VOWEL, 97, 117, false) != 0 {
                        break 'lab1;
                    }
                    z.c = v_4;
                }
                z.ket = z.c;
                z.replace("s")?;
                l.i_prefix = 3;
                l.i_measure -= 1;
                break 'once3;
            }
            z.c = v_3;
            z.delete()?;
            l.i_prefix = 3;
            l.i_measure -= 1;
        }
        5 => {
            l.i_prefix = 1;
            l.i_measure -= 1;
            'once4: {
                let v_5 = z.c;
                'lab2: {
                    {
                        let v_6 = z.c;
                        if z.inside(G_VOWEL, 97, 117, false) != 0 {
                            break 'lab2;
                        }
                        z.c = v_6;
                        z.replace("p")?;
                    }
                    break 'once4;
                }
                z.c = v_5;
                z.delete()?;
            }
        }
        6 => {
            l.i_prefix = 3;
            l.i_measure -= 1;
            'once5: {
                let v_7 = z.c;
                'lab3: {
                    {
                        let v_8 = z.c;
                        if z.inside(G_VOWEL, 97, 117, false) != 0 {
                            break 'lab3;
                        }
                        z.c = v_8;
                        z.replace("p")?;
                    }
                    break 'once5;
                }
                z.c = v_7;
                z.delete()?;
            }
        }
        _ => {}
    }
    Ok(true)
}

fn r_remove_second_order_prefix(z: &mut Word, l: &mut Local) -> Stem {
    z.bra = z.c;
    if z.c + 1 >= z.l || z.at(z.c + 1) != 101 {
        return Ok(false);
    }
    let among_var = z.among(A_4);
    if among_var == 0 {
        return Ok(false);
    }
    match among_var {
        1 => 'once2: {
            let v_1 = z.c;
            'lab0: {
                if z.c == z.l || z.at(z.c) != b'r' {
                    break 'lab0;
                }
                z.c += 1;
                z.ket = z.c;
                l.i_prefix = 2;
                break 'once2;
            }
            z.c = v_1;
            'lab1: {
                if z.c == z.l || z.at(z.c) != b'l' {
                    break 'lab1;
                }
                z.c += 1;
                z.ket = z.c;
                if !z.starts("ajar") {
                    break 'lab1;
                }
                break 'once2;
            }
            z.c = v_1;
            z.ket = z.c;
            l.i_prefix = 2;
        }
        2 => {
            'once3: {
                let v_2 = z.c;
                'lab2: {
                    if z.c == z.l || z.at(z.c) != b'r' {
                        break 'lab2;
                    }
                    z.c += 1;
                    z.ket = z.c;
                    break 'once3;
                }
                z.c = v_2;
                'lab3: {
                    if z.c == z.l || z.at(z.c) != b'l' {
                        break 'lab3;
                    }
                    z.c += 1;
                    z.ket = z.c;
                    if !z.starts("ajar") {
                        break 'lab3;
                    }
                    break 'once3;
                }
                z.c = v_2;
                z.ket = z.c;
                if z.outside(G_VOWEL, 97, 117, false) != 0 {
                    return Ok(false);
                }
                if !z.starts("er") {
                    return Ok(false);
                }
            }
            l.i_prefix = 4;
        }
        _ => {}
    }
    l.i_measure -= 1;
    z.delete()?;
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    l.i_measure = 0;
    {
        let v_1 = z.c;
        'loop1: loop {
            let v_2 = z.c;
            'lab1: {
                {
                    let ret = z.outside(G_VOWEL, 97, 117, true);
                    if ret < 0 {
                        break 'lab1;
                    }
                    z.c += ret;
                }
                l.i_measure += 1;
                continue 'loop1;
            }
            z.c = v_2;
            break 'loop1;
        }
        z.c = v_1;
    }
    if l.i_measure <= 2 {
        return Ok(false);
    }
    l.i_prefix = 0;
    z.lb = z.c;
    z.c = z.l;
    {
        let v_3 = z.l - z.c;
        r_remove_particle(z, l)?;
        z.c = z.l - v_3;
    }
    if l.i_measure <= 2 {
        return Ok(false);
    }
    {
        let v_4 = z.l - z.c;
        r_remove_possessive_pronoun(z, l)?;
        z.c = z.l - v_4;
    }
    z.c = z.lb;
    if l.i_measure <= 2 {
        return Ok(false);
    }
    'once2: {
        let v_5 = z.c;
        'lab2: {
            {
                let v_6 = z.c;
                if !r_remove_first_order_prefix(z, l)? {
                    break 'lab2;
                }
                {
                    let v_7 = z.c;
                    'lab3: {
                        {
                            let v_8 = z.c;
                            if l.i_measure <= 2 {
                                break 'lab3;
                            }
                            z.lb = z.c;
                            z.c = z.l;
                            if !r_remove_suffix(z, l)? {
                                break 'lab3;
                            }
                            z.c = z.lb;
                            z.c = v_8;
                        }
                        if l.i_measure <= 2 {
                            break 'lab3;
                        }
                        if !r_remove_second_order_prefix(z, l)? {
                            break 'lab3;
                        }
                    }
                    z.c = v_7;
                }
                z.c = v_6;
            }
            break 'once2;
        }
        z.c = v_5;
        {
            let v_9 = z.c;
            r_remove_second_order_prefix(z, l)?;
            z.c = v_9;
        }
        {
            let v_10 = z.c;
            'lab4: {
                if l.i_measure <= 2 {
                    break 'lab4;
                }
                z.lb = z.c;
                z.c = z.l;
                if !r_remove_suffix(z, l)? {
                    break 'lab4;
                }
                z.c = z.lb;
            }
            z.c = v_10;
        }
    }
    Ok(true)
}

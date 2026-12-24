//! The stemmer `russian`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("вшись", 0, 1, 0),
    Among("ывшись", -1, 2, 0),
    Among("ившись", -2, 2, 0),
    Among("в", 0, 1, 0),
    Among("ыв", -1, 2, 0),
    Among("ив", -2, 2, 0),
    Among("вши", 0, 1, 0),
    Among("ывши", -1, 2, 0),
    Among("ивши", -2, 2, 0),
];
static A_1: &[Among] = &[
    Among("ему", 0, 1, 0),
    Among("ому", 0, 1, 0),
    Among("ых", 0, 1, 0),
    Among("их", 0, 1, 0),
    Among("ую", 0, 1, 0),
    Among("юю", 0, 1, 0),
    Among("ею", 0, 1, 0),
    Among("ою", 0, 1, 0),
    Among("яя", 0, 1, 0),
    Among("ая", 0, 1, 0),
    Among("ые", 0, 1, 0),
    Among("ее", 0, 1, 0),
    Among("ие", 0, 1, 0),
    Among("ое", 0, 1, 0),
    Among("ыми", 0, 1, 0),
    Among("ими", 0, 1, 0),
    Among("ый", 0, 1, 0),
    Among("ей", 0, 1, 0),
    Among("ий", 0, 1, 0),
    Among("ой", 0, 1, 0),
    Among("ым", 0, 1, 0),
    Among("ем", 0, 1, 0),
    Among("им", 0, 1, 0),
    Among("ом", 0, 1, 0),
    Among("его", 0, 1, 0),
    Among("ого", 0, 1, 0),
];
static A_2: &[Among] = &[
    Among("вш", 0, 1, 0),
    Among("ывш", -1, 2, 0),
    Among("ивш", -2, 2, 0),
    Among("щ", 0, 1, 0),
    Among("ющ", -1, 1, 0),
    Among("ующ", -1, 2, 0),
    Among("ем", 0, 1, 0),
    Among("нн", 0, 1, 0),
];
static A_3: &[Among] = &[Among("сь", 0, 1, 0), Among("ся", 0, 1, 0)];
static A_4: &[Among] = &[
    Among("ыт", 0, 2, 0),
    Among("ют", 0, 1, 0),
    Among("уют", -1, 2, 0),
    Among("ят", 0, 2, 0),
    Among("ет", 0, 1, 0),
    Among("ует", -1, 2, 0),
    Among("ит", 0, 2, 0),
    Among("ны", 0, 1, 0),
    Among("ены", -1, 2, 0),
    Among("ть", 0, 1, 0),
    Among("ыть", -1, 2, 0),
    Among("ить", -2, 2, 0),
    Among("ешь", 0, 1, 0),
    Among("ишь", 0, 2, 0),
    Among("ю", 0, 2, 0),
    Among("ую", -1, 2, 0),
    Among("ла", 0, 1, 0),
    Among("ыла", -1, 2, 0),
    Among("ила", -2, 2, 0),
    Among("на", 0, 1, 0),
    Among("ена", -1, 2, 0),
    Among("ете", 0, 1, 0),
    Among("ите", 0, 2, 0),
    Among("йте", 0, 1, 0),
    Among("уйте", -1, 2, 0),
    Among("ейте", -2, 2, 0),
    Among("ли", 0, 1, 0),
    Among("ыли", -1, 2, 0),
    Among("или", -2, 2, 0),
    Among("й", 0, 1, 0),
    Among("уй", -1, 2, 0),
    Among("ей", -2, 2, 0),
    Among("л", 0, 1, 0),
    Among("ыл", -1, 2, 0),
    Among("ил", -2, 2, 0),
    Among("ым", 0, 2, 0),
    Among("ем", 0, 1, 0),
    Among("им", 0, 2, 0),
    Among("н", 0, 1, 0),
    Among("ен", -1, 2, 0),
    Among("ло", 0, 1, 0),
    Among("ыло", -1, 2, 0),
    Among("ило", -2, 2, 0),
    Among("но", 0, 1, 0),
    Among("ено", -1, 2, 0),
    Among("нно", -2, 1, 0),
];
static A_5: &[Among] = &[
    Among("у", 0, 1, 0),
    Among("ях", 0, 1, 0),
    Among("иях", -1, 1, 0),
    Among("ах", 0, 1, 0),
    Among("ы", 0, 1, 0),
    Among("ь", 0, 1, 0),
    Among("ю", 0, 1, 0),
    Among("ью", -1, 1, 0),
    Among("ию", -2, 1, 0),
    Among("я", 0, 1, 0),
    Among("ья", -1, 1, 0),
    Among("ия", -2, 1, 0),
    Among("а", 0, 1, 0),
    Among("ев", 0, 1, 0),
    Among("ов", 0, 1, 0),
    Among("е", 0, 1, 0),
    Among("ье", -1, 1, 0),
    Among("ие", -2, 1, 0),
    Among("и", 0, 1, 0),
    Among("еи", -1, 1, 0),
    Among("ии", -2, 1, 0),
    Among("ями", -3, 1, 0),
    Among("иями", -1, 1, 0),
    Among("ами", -5, 1, 0),
    Among("й", 0, 1, 0),
    Among("ей", -1, 1, 0),
    Among("ией", -1, 1, 0),
    Among("ий", -3, 1, 0),
    Among("ой", -4, 1, 0),
    Among("ям", 0, 1, 0),
    Among("иям", -1, 1, 0),
    Among("ам", 0, 1, 0),
    Among("ем", 0, 1, 0),
    Among("ием", -1, 1, 0),
    Among("ом", 0, 1, 0),
    Among("о", 0, 1, 0),
];
static A_6: &[Among] = &[Among("ост", 0, 1, 0), Among("ость", 0, 1, 0)];
static A_7: &[Among] =
    &[Among("ейш", 0, 1, 0), Among("ь", 0, 3, 0), Among("ейше", 0, 1, 0), Among("н", 0, 2, 0)];
static G_V: &[u8] = &[33, 65, 8, 232];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_pv: i32,
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    l.i_pv = z.l;
    l.i_p2 = z.l;
    {
        let v_1 = z.c;
        'lab0: {
            {
                let ret = z.outside(G_V, 1072, 1103, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            l.i_pv = z.c;
            {
                let ret = z.inside(G_V, 1072, 1103, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                let ret = z.outside(G_V, 1072, 1103, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 1072, 1103, true);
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

fn r_r2(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p2 <= z.c)
}

fn r_perfective_gerund(z: &mut Word) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_0);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            'once2: {
                let v_1 = z.l - z.c;
                'lab0: {
                    if !z.ends("а") {
                        break 'lab0;
                    }
                    break 'once2;
                }
                z.c = z.l - v_1;
                if !z.ends("я") {
                    return Ok(false);
                }
            }
            z.delete()?;
        }
        2 => {
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_adjective(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.among_back(A_1) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    Ok(true)
}

fn r_adjectival(z: &mut Word) -> Stem {
    let among_var;
    if !r_adjective(z)? {
        return Ok(false);
    }
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        among_var = z.among_back(A_2);
        'lab0: {
            if among_var == 0 {
                z.c = z.l - v_1;
                break 'lab0;
            }
            z.bra = z.c;
            match among_var {
                1 => {
                    'once2: {
                        let v_2 = z.l - z.c;
                        'lab1: {
                            if !z.ends("а") {
                                break 'lab1;
                            }
                            break 'once2;
                        }
                        z.c = z.l - v_2;
                        if !z.ends("я") {
                            z.c = z.l - v_1;
                            break 'lab0;
                        }
                    }
                    z.delete()?;
                }
                2 => {
                    z.delete()?;
                }
                _ => {}
            }
        }
    }
    Ok(true)
}

fn r_reflexive(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c - 3 <= z.lb || (z.at(z.c - 1) != 140 && z.at(z.c - 1) != 143) {
        return Ok(false);
    }
    if z.among_back(A_3) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    Ok(true)
}

fn r_verb(z: &mut Word) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_4);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            'once2: {
                let v_1 = z.l - z.c;
                'lab0: {
                    if !z.ends("а") {
                        break 'lab0;
                    }
                    break 'once2;
                }
                z.c = z.l - v_1;
                if !z.ends("я") {
                    return Ok(false);
                }
            }
            z.delete()?;
        }
        2 => {
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_noun(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.among_back(A_5) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    Ok(true)
}

fn r_derivational(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 5 <= z.lb || (z.at(z.c - 1) != 130 && z.at(z.c - 1) != 140) {
        return Ok(false);
    }
    if z.among_back(A_6) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r2(z, l)? {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

fn r_tidy_up(z: &mut Word) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_7);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.delete()?;
            z.ket = z.c;
            if !z.ends("н") {
                return Ok(false);
            }
            z.bra = z.c;
            if !z.ends("н") {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            if !z.ends("н") {
                return Ok(false);
            }
            z.delete()?;
        }
        3 => {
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
        'loop1: loop {
            let v_2 = z.c;
            'lab1: {
                'loop2: loop {
                    let v_3 = z.c;
                    z.bra = z.c;
                    'lab2: {
                        if !z.starts("ё") {
                            break 'lab2;
                        }
                        z.ket = z.c;
                        z.c = v_3;
                        break 'loop2;
                    }
                    z.c = v_3;
                    {
                        let ret = z.skip(1);
                        if ret < 0 {
                            break 'lab1;
                        }
                        z.c = ret;
                    }
                }
                z.replace("е")?;
                continue 'loop1;
            }
            z.c = v_2;
            break 'loop1;
        }
        z.c = v_1;
    }
    r_mark_regions(z, l)?;
    z.lb = z.c;
    z.c = z.l;
    {
        if z.c < l.i_pv {
            return Ok(false);
        }
        let v_4 = z.lb;
        z.lb = l.i_pv;
        {
            let v_5 = z.l - z.c;
            'lab3: {
                'once3: {
                    let v_6 = z.l - z.c;
                    'lab4: {
                        if !r_perfective_gerund(z)? {
                            break 'lab4;
                        }
                        break 'once3;
                    }
                    z.c = z.l - v_6;
                    {
                        let v_7 = z.l - z.c;
                        'lab5: {
                            if !r_reflexive(z)? {
                                z.c = z.l - v_7;
                                break 'lab5;
                            }
                        }
                    }
                    'once4: {
                        let v_8 = z.l - z.c;
                        'lab6: {
                            if !r_adjectival(z)? {
                                break 'lab6;
                            }
                            break 'once4;
                        }
                        z.c = z.l - v_8;
                        'lab7: {
                            if !r_verb(z)? {
                                break 'lab7;
                            }
                            break 'once4;
                        }
                        z.c = z.l - v_8;
                        if !r_noun(z)? {
                            break 'lab3;
                        }
                    }
                }
            }
            z.c = z.l - v_5;
        }
        {
            let v_9 = z.l - z.c;
            z.ket = z.c;
            'lab8: {
                if !z.ends("и") {
                    z.c = z.l - v_9;
                    break 'lab8;
                }
                z.bra = z.c;
                z.delete()?;
            }
        }
        {
            let v_10 = z.l - z.c;
            r_derivational(z, l)?;
            z.c = z.l - v_10;
        }
        {
            let v_11 = z.l - z.c;
            r_tidy_up(z)?;
            z.c = z.l - v_11;
        }
        z.lb = v_4;
    }
    z.c = z.lb;
    Ok(true)
}

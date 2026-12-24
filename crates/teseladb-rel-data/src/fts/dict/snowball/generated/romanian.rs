//! The stemmer `romanian`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[Among("ş", 0, 1, 0), Among("ţ", 0, 2, 0)];
static A_1: &[Among] = &[Among("", 0, 3, 0), Among("I", -1, 1, 0), Among("U", -2, 2, 0)];
static A_2: &[Among] = &[
    Among("ea", 0, 3, 0),
    Among("ația", 0, 7, 0),
    Among("aua", 0, 2, 0),
    Among("iua", 0, 4, 0),
    Among("ație", 0, 7, 0),
    Among("ele", 0, 3, 0),
    Among("ile", 0, 5, 0),
    Among("iile", -1, 4, 0),
    Among("iei", 0, 4, 0),
    Among("atei", 0, 6, 0),
    Among("ii", 0, 4, 0),
    Among("ului", 0, 1, 0),
    Among("ul", 0, 1, 0),
    Among("elor", 0, 3, 0),
    Among("ilor", 0, 4, 0),
    Among("iilor", -1, 4, 0),
];
static A_3: &[Among] = &[
    Among("icala", 0, 4, 0),
    Among("iciva", 0, 4, 0),
    Among("ativa", 0, 5, 0),
    Among("itiva", 0, 6, 0),
    Among("icale", 0, 4, 0),
    Among("ațiune", 0, 5, 0),
    Among("ițiune", 0, 6, 0),
    Among("atoare", 0, 5, 0),
    Among("itoare", 0, 6, 0),
    Among("ătoare", 0, 5, 0),
    Among("icitate", 0, 4, 0),
    Among("abilitate", 0, 1, 0),
    Among("ibilitate", 0, 2, 0),
    Among("ivitate", 0, 3, 0),
    Among("icive", 0, 4, 0),
    Among("ative", 0, 5, 0),
    Among("itive", 0, 6, 0),
    Among("icali", 0, 4, 0),
    Among("atori", 0, 5, 0),
    Among("icatori", -1, 4, 0),
    Among("itori", 0, 6, 0),
    Among("ători", 0, 5, 0),
    Among("icitati", 0, 4, 0),
    Among("abilitati", 0, 1, 0),
    Among("ivitati", 0, 3, 0),
    Among("icivi", 0, 4, 0),
    Among("ativi", 0, 5, 0),
    Among("itivi", 0, 6, 0),
    Among("icităi", 0, 4, 0),
    Among("abilităi", 0, 1, 0),
    Among("ivităi", 0, 3, 0),
    Among("icități", 0, 4, 0),
    Among("abilități", 0, 1, 0),
    Among("ivități", 0, 3, 0),
    Among("ical", 0, 4, 0),
    Among("ator", 0, 5, 0),
    Among("icator", -1, 4, 0),
    Among("itor", 0, 6, 0),
    Among("ător", 0, 5, 0),
    Among("iciv", 0, 4, 0),
    Among("ativ", 0, 5, 0),
    Among("itiv", 0, 6, 0),
    Among("icală", 0, 4, 0),
    Among("icivă", 0, 4, 0),
    Among("ativă", 0, 5, 0),
    Among("itivă", 0, 6, 0),
];
static A_4: &[Among] = &[
    Among("ica", 0, 1, 0),
    Among("abila", 0, 1, 0),
    Among("ibila", 0, 1, 0),
    Among("oasa", 0, 1, 0),
    Among("ata", 0, 1, 0),
    Among("ita", 0, 1, 0),
    Among("anta", 0, 1, 0),
    Among("ista", 0, 3, 0),
    Among("uta", 0, 1, 0),
    Among("iva", 0, 1, 0),
    Among("ic", 0, 1, 0),
    Among("ice", 0, 1, 0),
    Among("abile", 0, 1, 0),
    Among("ibile", 0, 1, 0),
    Among("isme", 0, 3, 0),
    Among("iune", 0, 2, 0),
    Among("oase", 0, 1, 0),
    Among("ate", 0, 1, 0),
    Among("itate", -1, 1, 0),
    Among("ite", 0, 1, 0),
    Among("ante", 0, 1, 0),
    Among("iste", 0, 3, 0),
    Among("ute", 0, 1, 0),
    Among("ive", 0, 1, 0),
    Among("ici", 0, 1, 0),
    Among("abili", 0, 1, 0),
    Among("ibili", 0, 1, 0),
    Among("iuni", 0, 2, 0),
    Among("atori", 0, 1, 0),
    Among("osi", 0, 1, 0),
    Among("ati", 0, 1, 0),
    Among("itati", -1, 1, 0),
    Among("iti", 0, 1, 0),
    Among("anti", 0, 1, 0),
    Among("isti", 0, 3, 0),
    Among("uti", 0, 1, 0),
    Among("iști", 0, 3, 0),
    Among("ivi", 0, 1, 0),
    Among("ităi", 0, 1, 0),
    Among("oși", 0, 1, 0),
    Among("ități", 0, 1, 0),
    Among("abil", 0, 1, 0),
    Among("ibil", 0, 1, 0),
    Among("ism", 0, 3, 0),
    Among("ator", 0, 1, 0),
    Among("os", 0, 1, 0),
    Among("at", 0, 1, 0),
    Among("it", 0, 1, 0),
    Among("ant", 0, 1, 0),
    Among("ist", 0, 3, 0),
    Among("ut", 0, 1, 0),
    Among("iv", 0, 1, 0),
    Among("ică", 0, 1, 0),
    Among("abilă", 0, 1, 0),
    Among("ibilă", 0, 1, 0),
    Among("oasă", 0, 1, 0),
    Among("ată", 0, 1, 0),
    Among("ită", 0, 1, 0),
    Among("antă", 0, 1, 0),
    Among("istă", 0, 3, 0),
    Among("ută", 0, 1, 0),
    Among("ivă", 0, 1, 0),
];
static A_5: &[Among] = &[
    Among("ea", 0, 1, 0),
    Among("ia", 0, 1, 0),
    Among("esc", 0, 1, 0),
    Among("ăsc", 0, 1, 0),
    Among("ind", 0, 1, 0),
    Among("ând", 0, 1, 0),
    Among("are", 0, 1, 0),
    Among("ere", 0, 1, 0),
    Among("ire", 0, 1, 0),
    Among("âre", 0, 1, 0),
    Among("se", 0, 2, 0),
    Among("ase", -1, 1, 0),
    Among("sese", -2, 2, 0),
    Among("ise", -3, 1, 0),
    Among("use", -4, 1, 0),
    Among("âse", -5, 1, 0),
    Among("ește", 0, 1, 0),
    Among("ăște", 0, 1, 0),
    Among("eze", 0, 1, 0),
    Among("ai", 0, 1, 0),
    Among("eai", -1, 1, 0),
    Among("iai", -2, 1, 0),
    Among("sei", 0, 2, 0),
    Among("ești", 0, 1, 0),
    Among("ăști", 0, 1, 0),
    Among("ui", 0, 1, 0),
    Among("ezi", 0, 1, 0),
    Among("ași", 0, 1, 0),
    Among("seși", 0, 2, 0),
    Among("aseși", -1, 1, 0),
    Among("seseși", -2, 2, 0),
    Among("iseși", -3, 1, 0),
    Among("useși", -4, 1, 0),
    Among("âseși", -5, 1, 0),
    Among("iși", 0, 1, 0),
    Among("uși", 0, 1, 0),
    Among("âși", 0, 1, 0),
    Among("ați", 0, 2, 0),
    Among("eați", -1, 1, 0),
    Among("iați", -2, 1, 0),
    Among("eți", 0, 2, 0),
    Among("iți", 0, 2, 0),
    Among("arăți", 0, 1, 0),
    Among("serăți", 0, 2, 0),
    Among("aserăți", -1, 1, 0),
    Among("seserăți", -2, 2, 0),
    Among("iserăți", -3, 1, 0),
    Among("userăți", -4, 1, 0),
    Among("âserăți", -5, 1, 0),
    Among("irăți", 0, 1, 0),
    Among("urăți", 0, 1, 0),
    Among("ârăți", 0, 1, 0),
    Among("âți", 0, 2, 0),
    Among("âi", 0, 1, 0),
    Among("am", 0, 1, 0),
    Among("eam", -1, 1, 0),
    Among("iam", -2, 1, 0),
    Among("em", 0, 2, 0),
    Among("asem", -1, 1, 0),
    Among("sesem", -2, 2, 0),
    Among("isem", -3, 1, 0),
    Among("usem", -4, 1, 0),
    Among("âsem", -5, 1, 0),
    Among("im", 0, 2, 0),
    Among("ăm", 0, 2, 0),
    Among("arăm", -1, 1, 0),
    Among("serăm", -2, 2, 0),
    Among("aserăm", -1, 1, 0),
    Among("seserăm", -2, 2, 0),
    Among("iserăm", -3, 1, 0),
    Among("userăm", -4, 1, 0),
    Among("âserăm", -5, 1, 0),
    Among("irăm", -8, 1, 0),
    Among("urăm", -9, 1, 0),
    Among("ârăm", -10, 1, 0),
    Among("âm", 0, 2, 0),
    Among("au", 0, 1, 0),
    Among("eau", -1, 1, 0),
    Among("iau", -2, 1, 0),
    Among("indu", 0, 1, 0),
    Among("ându", 0, 1, 0),
    Among("ez", 0, 1, 0),
    Among("ească", 0, 1, 0),
    Among("ară", 0, 1, 0),
    Among("seră", 0, 2, 0),
    Among("aseră", -1, 1, 0),
    Among("seseră", -2, 2, 0),
    Among("iseră", -3, 1, 0),
    Among("useră", -4, 1, 0),
    Among("âseră", -5, 1, 0),
    Among("iră", 0, 1, 0),
    Among("ură", 0, 1, 0),
    Among("âră", 0, 1, 0),
    Among("ează", 0, 1, 0),
];
static A_6: &[Among] = &[
    Among("a", 0, 1, 0),
    Among("e", 0, 1, 0),
    Among("ie", -1, 1, 0),
    Among("i", 0, 1, 0),
    Among("ă", 0, 1, 0),
];
static G_V: &[u8] = &[17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 32, 0, 0, 4];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_p1: i32,
    i_pv: i32,
    b_standard_suffix_removed: bool,
}

fn r_norm(z: &mut Word) -> Stem {
    let mut among_var;
    {
        let v_1 = z.c;
        'loop1: loop {
            let v_2 = z.c;
            'lab1: {
                'loop2: loop {
                    let v_3 = z.c;
                    z.bra = z.c;
                    'lab2: {
                        if z.c + 1 >= z.l || (z.at(z.c + 1) != 159 && z.at(z.c + 1) != 163) {
                            break 'lab2;
                        }
                        among_var = z.among(A_0);
                        if among_var == 0 {
                            break 'lab2;
                        }
                        z.ket = z.c;
                        match among_var {
                            1 => {
                                z.replace("ș")?;
                            }
                            2 => {
                                z.replace("ț")?;
                            }
                            _ => {}
                        }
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
                continue 'loop1;
            }
            z.c = v_2;
            break 'loop1;
        }
        z.c = v_1;
    }
    Ok(true)
}

fn r_prelude(z: &mut Word) -> Stem {
    'loop1: loop {
        let v_1 = z.c;
        'lab0: {
            'loop2: loop {
                let v_2 = z.c;
                'lab1: {
                    if z.inside(G_V, 97, 259, false) != 0 {
                        break 'lab1;
                    }
                    z.bra = z.c;
                    'once3: {
                        let v_3 = z.c;
                        'lab2: {
                            if z.c == z.l || z.at(z.c) != b'u' {
                                break 'lab2;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            if z.inside(G_V, 97, 259, false) != 0 {
                                break 'lab2;
                            }
                            z.replace("U")?;
                            break 'once3;
                        }
                        z.c = v_3;
                        if z.c == z.l || z.at(z.c) != b'i' {
                            break 'lab1;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        if z.inside(G_V, 97, 259, false) != 0 {
                            break 'lab1;
                        }
                        z.replace("I")?;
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
    l.i_pv = z.l;
    l.i_p1 = z.l;
    l.i_p2 = z.l;
    {
        let v_1 = z.c;
        'lab0: {
            'once1: {
                let v_2 = z.c;
                'lab1: {
                    if z.inside(G_V, 97, 259, false) != 0 {
                        break 'lab1;
                    }
                    'once2: {
                        let v_3 = z.c;
                        'lab2: {
                            if z.outside(G_V, 97, 259, false) != 0 {
                                break 'lab2;
                            }
                            {
                                let ret = z.outside(G_V, 97, 259, true);
                                if ret < 0 {
                                    break 'lab2;
                                }
                                z.c += ret;
                            }
                            break 'once2;
                        }
                        z.c = v_3;
                        if z.inside(G_V, 97, 259, false) != 0 {
                            break 'lab1;
                        }
                        {
                            let ret = z.inside(G_V, 97, 259, true);
                            if ret < 0 {
                                break 'lab1;
                            }
                            z.c += ret;
                        }
                    }
                    break 'once1;
                }
                z.c = v_2;
                if z.outside(G_V, 97, 259, false) != 0 {
                    break 'lab0;
                }
                'once3: {
                    let v_4 = z.c;
                    'lab3: {
                        if z.outside(G_V, 97, 259, false) != 0 {
                            break 'lab3;
                        }
                        {
                            let ret = z.outside(G_V, 97, 259, true);
                            if ret < 0 {
                                break 'lab3;
                            }
                            z.c += ret;
                        }
                        break 'once3;
                    }
                    z.c = v_4;
                    if z.inside(G_V, 97, 259, false) != 0 {
                        break 'lab0;
                    }
                    {
                        let ret = z.skip(1);
                        if ret < 0 {
                            break 'lab0;
                        }
                        z.c = ret;
                    }
                }
            }
            l.i_pv = z.c;
        }
        z.c = v_1;
    }
    {
        let v_5 = z.c;
        'lab4: {
            {
                let ret = z.outside(G_V, 97, 259, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 259, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            l.i_p1 = z.c;
            {
                let ret = z.outside(G_V, 97, 259, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 259, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            l.i_p2 = z.c;
        }
        z.c = v_5;
    }
    Ok(true)
}

fn r_postlude(z: &mut Word) -> Stem {
    let mut among_var;
    'loop1: loop {
        let v_1 = z.c;
        z.bra = z.c;
        if z.c >= z.l || (z.at(z.c) != 73 && z.at(z.c) != 85) {
            among_var = 3;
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

fn r_step_0(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((266786 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among_back(A_2);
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
        4 => {
            z.replace("i")?;
        }
        5 => {
            {
                let v_1 = z.l - z.c;
                'lab0: {
                    if !z.ends("ab") {
                        break 'lab0;
                    }
                    return Ok(false);
                }
                z.c = z.l - v_1;
            }
            z.replace("i")?;
        }
        6 => {
            z.replace("at")?;
        }
        7 => {
            z.replace("ați")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_combo_suffix(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        among_var = z.among_back(A_3);
        if among_var == 0 {
            return Ok(false);
        }
        z.bra = z.c;
        if !r_r1(z, l)? {
            return Ok(false);
        }
        match among_var {
            1 => {
                z.replace("abil")?;
            }
            2 => {
                z.replace("ibil")?;
            }
            3 => {
                z.replace("iv")?;
            }
            4 => {
                z.replace("ic")?;
            }
            5 => {
                z.replace("at")?;
            }
            6 => {
                z.replace("it")?;
            }
            _ => {}
        }
        l.b_standard_suffix_removed = true;
        z.c = z.l - v_1;
    }
    Ok(true)
}

fn r_standard_suffix(z: &mut Word, l: &mut Local) -> Stem {
    l.b_standard_suffix_removed = false;
    'loop1: loop {
        let v_1 = z.l - z.c;
        'lab0: {
            if !r_combo_suffix(z, l)? {
                break 'lab0;
            }
            continue 'loop1;
        }
        z.c = z.l - v_1;
        break 'loop1;
    }
    z.ket = z.c;
    let among_var = z.among_back(A_4);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r2(z, l)? {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => {
            if !z.ends("ț") {
                return Ok(false);
            }
            z.bra = z.c;
            z.replace("t")?;
        }
        3 => {
            z.replace("ist")?;
        }
        _ => {}
    }
    l.b_standard_suffix_removed = true;
    Ok(true)
}

fn r_verb_suffix(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_pv {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_pv;
        z.ket = z.c;
        among_var = z.among_back(A_5);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        match among_var {
            1 => {
                'once2: {
                    let v_2 = z.l - z.c;
                    'lab0: {
                        if z.outside_back(G_V, 97, 259, false) != 0 {
                            break 'lab0;
                        }
                        break 'once2;
                    }
                    z.c = z.l - v_2;
                    if z.c <= z.lb || z.at(z.c - 1) != b'u' {
                        z.lb = v_1;
                        return Ok(false);
                    }
                    z.c -= 1;
                }
                z.delete()?;
            }
            2 => {
                z.delete()?;
            }
            _ => {}
        }
        z.lb = v_1;
    }
    Ok(true)
}

fn r_vowel_suffix(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_6) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_rv(z, l)? {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    r_norm(z)?;
    {
        let v_1 = z.c;
        r_prelude(z)?;
        z.c = v_1;
    }
    r_mark_regions(z, l)?;
    z.lb = z.c;
    z.c = z.l;
    {
        let v_2 = z.l - z.c;
        r_step_0(z, l)?;
        z.c = z.l - v_2;
    }
    {
        let v_3 = z.l - z.c;
        r_standard_suffix(z, l)?;
        z.c = z.l - v_3;
    }
    {
        let v_4 = z.l - z.c;
        'lab0: {
            'once1: {
                let v_5 = z.l - z.c;
                'lab1: {
                    if !l.b_standard_suffix_removed {
                        break 'lab1;
                    }
                    break 'once1;
                }
                z.c = z.l - v_5;
                if !r_verb_suffix(z, l)? {
                    break 'lab0;
                }
            }
        }
        z.c = z.l - v_4;
    }
    {
        let v_6 = z.l - z.c;
        r_vowel_suffix(z, l)?;
        z.c = z.l - v_6;
    }
    z.c = z.lb;
    {
        let v_7 = z.c;
        r_postlude(z)?;
        z.c = v_7;
    }
    Ok(true)
}

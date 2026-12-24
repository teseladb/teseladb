//! The stemmer `italian`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("", 0, 7, 0),
    Among("qu", -1, 6, 0),
    Among("á", -2, 1, 0),
    Among("é", -3, 2, 0),
    Among("í", -4, 3, 0),
    Among("ó", -5, 4, 0),
    Among("ú", -6, 5, 0),
];
static A_1: &[Among] = &[Among("", 0, 3, 0), Among("I", -1, 1, 0), Among("U", -2, 2, 0)];
static A_2: &[Among] = &[
    Among("la", 0, -1, 0),
    Among("cela", -1, -1, 0),
    Among("gliela", -2, -1, 0),
    Among("mela", -3, -1, 0),
    Among("tela", -4, -1, 0),
    Among("vela", -5, -1, 0),
    Among("le", 0, -1, 0),
    Among("cele", -1, -1, 0),
    Among("gliele", -2, -1, 0),
    Among("mele", -3, -1, 0),
    Among("tele", -4, -1, 0),
    Among("vele", -5, -1, 0),
    Among("ne", 0, -1, 0),
    Among("cene", -1, -1, 0),
    Among("gliene", -2, -1, 0),
    Among("mene", -3, -1, 0),
    Among("sene", -4, -1, 0),
    Among("tene", -5, -1, 0),
    Among("vene", -6, -1, 0),
    Among("ci", 0, -1, 0),
    Among("li", 0, -1, 0),
    Among("celi", -1, -1, 0),
    Among("glieli", -2, -1, 0),
    Among("meli", -3, -1, 0),
    Among("teli", -4, -1, 0),
    Among("veli", -5, -1, 0),
    Among("gli", -6, -1, 0),
    Among("mi", 0, -1, 0),
    Among("si", 0, -1, 0),
    Among("ti", 0, -1, 0),
    Among("vi", 0, -1, 0),
    Among("lo", 0, -1, 0),
    Among("celo", -1, -1, 0),
    Among("glielo", -2, -1, 0),
    Among("melo", -3, -1, 0),
    Among("telo", -4, -1, 0),
    Among("velo", -5, -1, 0),
];
static A_3: &[Among] = &[
    Among("ando", 0, 1, 0),
    Among("endo", 0, 1, 0),
    Among("ar", 0, 2, 0),
    Among("er", 0, 2, 0),
    Among("ir", 0, 2, 0),
];
static A_4: &[Among] =
    &[Among("ic", 0, -1, 0), Among("abil", 0, -1, 0), Among("os", 0, -1, 0), Among("iv", 0, 1, 0)];
static A_5: &[Among] = &[Among("ic", 0, 1, 0), Among("abil", 0, 1, 0), Among("iv", 0, 1, 0)];
static A_6: &[Among] = &[
    Among("ica", 0, 1, 0),
    Among("logia", 0, 3, 0),
    Among("osa", 0, 1, 0),
    Among("ista", 0, 1, 0),
    Among("iva", 0, 9, 0),
    Among("anza", 0, 1, 0),
    Among("enza", 0, 5, 0),
    Among("ice", 0, 1, 0),
    Among("atrice", -1, 1, 0),
    Among("iche", 0, 1, 0),
    Among("logie", 0, 3, 0),
    Among("abile", 0, 1, 0),
    Among("ibile", 0, 1, 0),
    Among("usione", 0, 4, 0),
    Among("azione", 0, 2, 0),
    Among("uzione", 0, 4, 0),
    Among("atore", 0, 2, 0),
    Among("ose", 0, 1, 0),
    Among("ante", 0, 1, 0),
    Among("mente", 0, 1, 0),
    Among("amente", -1, 7, 0),
    Among("iste", 0, 1, 0),
    Among("ive", 0, 9, 0),
    Among("anze", 0, 1, 0),
    Among("enze", 0, 5, 0),
    Among("ici", 0, 1, 0),
    Among("atrici", -1, 1, 0),
    Among("ichi", 0, 1, 0),
    Among("abili", 0, 1, 0),
    Among("ibili", 0, 1, 0),
    Among("ismi", 0, 1, 0),
    Among("usioni", 0, 4, 0),
    Among("azioni", 0, 2, 0),
    Among("uzioni", 0, 4, 0),
    Among("atori", 0, 2, 0),
    Among("osi", 0, 1, 0),
    Among("anti", 0, 1, 0),
    Among("amenti", 0, 6, 0),
    Among("imenti", 0, 6, 0),
    Among("isti", 0, 1, 0),
    Among("ivi", 0, 9, 0),
    Among("ico", 0, 1, 0),
    Among("ismo", 0, 1, 0),
    Among("oso", 0, 1, 0),
    Among("amento", 0, 6, 0),
    Among("imento", 0, 6, 0),
    Among("ivo", 0, 9, 0),
    Among("ità", 0, 8, 0),
    Among("istà", 0, 1, 0),
    Among("istè", 0, 1, 0),
    Among("istì", 0, 1, 0),
];
static A_7: &[Among] = &[
    Among("isca", 0, 1, 0),
    Among("enda", 0, 1, 0),
    Among("ata", 0, 1, 0),
    Among("ita", 0, 1, 0),
    Among("uta", 0, 1, 0),
    Among("ava", 0, 1, 0),
    Among("eva", 0, 1, 0),
    Among("iva", 0, 1, 0),
    Among("erebbe", 0, 1, 0),
    Among("irebbe", 0, 1, 0),
    Among("isce", 0, 1, 0),
    Among("ende", 0, 1, 0),
    Among("are", 0, 1, 0),
    Among("ere", 0, 1, 0),
    Among("ire", 0, 1, 0),
    Among("asse", 0, 1, 0),
    Among("ate", 0, 1, 0),
    Among("avate", -1, 1, 0),
    Among("evate", -2, 1, 0),
    Among("ivate", -3, 1, 0),
    Among("ete", 0, 1, 0),
    Among("erete", -1, 1, 0),
    Among("irete", -2, 1, 0),
    Among("ite", 0, 1, 0),
    Among("ereste", 0, 1, 0),
    Among("ireste", 0, 1, 0),
    Among("ute", 0, 1, 0),
    Among("erai", 0, 1, 0),
    Among("irai", 0, 1, 0),
    Among("isci", 0, 1, 0),
    Among("endi", 0, 1, 0),
    Among("erei", 0, 1, 0),
    Among("irei", 0, 1, 0),
    Among("assi", 0, 1, 0),
    Among("ati", 0, 1, 0),
    Among("iti", 0, 1, 0),
    Among("eresti", 0, 1, 0),
    Among("iresti", 0, 1, 0),
    Among("uti", 0, 1, 0),
    Among("avi", 0, 1, 0),
    Among("evi", 0, 1, 0),
    Among("ivi", 0, 1, 0),
    Among("isco", 0, 1, 0),
    Among("ando", 0, 1, 0),
    Among("endo", 0, 1, 0),
    Among("Yamo", 0, 1, 0),
    Among("iamo", 0, 1, 0),
    Among("avamo", 0, 1, 0),
    Among("evamo", 0, 1, 0),
    Among("ivamo", 0, 1, 0),
    Among("eremo", 0, 1, 0),
    Among("iremo", 0, 1, 0),
    Among("assimo", 0, 1, 0),
    Among("ammo", 0, 1, 0),
    Among("emmo", 0, 1, 0),
    Among("eremmo", -1, 1, 0),
    Among("iremmo", -2, 1, 0),
    Among("immo", 0, 1, 0),
    Among("ano", 0, 1, 0),
    Among("iscano", -1, 1, 0),
    Among("avano", -2, 1, 0),
    Among("evano", -3, 1, 0),
    Among("ivano", -4, 1, 0),
    Among("eranno", 0, 1, 0),
    Among("iranno", 0, 1, 0),
    Among("ono", 0, 1, 0),
    Among("iscono", -1, 1, 0),
    Among("arono", -2, 1, 0),
    Among("erono", -3, 1, 0),
    Among("irono", -4, 1, 0),
    Among("erebbero", 0, 1, 0),
    Among("irebbero", 0, 1, 0),
    Among("assero", 0, 1, 0),
    Among("essero", 0, 1, 0),
    Among("issero", 0, 1, 0),
    Among("ato", 0, 1, 0),
    Among("ito", 0, 1, 0),
    Among("uto", 0, 1, 0),
    Among("avo", 0, 1, 0),
    Among("evo", 0, 1, 0),
    Among("ivo", 0, 1, 0),
    Among("ar", 0, 1, 0),
    Among("ir", 0, 1, 0),
    Among("erà", 0, 1, 0),
    Among("irà", 0, 1, 0),
    Among("erò", 0, 1, 0),
    Among("irò", 0, 1, 0),
];
static G_V: &[u8] = &[17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 128, 8, 2, 1];
static G_AEIO: &[u8] = &[17, 65, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 128, 8, 2];
static G_CG: &[u8] = &[17];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_p1: i32,
    i_pv: i32,
}

fn r_prelude(z: &mut Word) -> Stem {
    let mut among_var;
    {
        let v_1 = z.c;
        'loop1: loop {
            let v_2 = z.c;
            z.bra = z.c;
            among_var = z.among(A_0);
            z.ket = z.c;
            'lab0: {
                match among_var {
                    1 => {
                        z.replace("à")?;
                    }
                    2 => {
                        z.replace("è")?;
                    }
                    3 => {
                        z.replace("ì")?;
                    }
                    4 => {
                        z.replace("ò")?;
                    }
                    5 => {
                        z.replace("ù")?;
                    }
                    6 => {
                        z.replace("qU")?;
                    }
                    7 => {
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
            z.c = v_2;
            break 'loop1;
        }
        z.c = v_1;
    }
    'loop3: loop {
        let v_3 = z.c;
        'lab1: {
            'loop4: loop {
                let v_4 = z.c;
                'lab2: {
                    if z.inside(G_V, 97, 249, false) != 0 {
                        break 'lab2;
                    }
                    z.bra = z.c;
                    'once5: {
                        let v_5 = z.c;
                        'lab3: {
                            if z.c == z.l || z.at(z.c) != b'u' {
                                break 'lab3;
                            }
                            z.c += 1;
                            z.ket = z.c;
                            if z.inside(G_V, 97, 249, false) != 0 {
                                break 'lab3;
                            }
                            z.replace("U")?;
                            break 'once5;
                        }
                        z.c = v_5;
                        if z.c == z.l || z.at(z.c) != b'i' {
                            break 'lab2;
                        }
                        z.c += 1;
                        z.ket = z.c;
                        if z.inside(G_V, 97, 249, false) != 0 {
                            break 'lab2;
                        }
                        z.replace("I")?;
                    }
                    z.c = v_4;
                    break 'loop4;
                }
                z.c = v_4;
                {
                    let ret = z.skip(1);
                    if ret < 0 {
                        break 'lab1;
                    }
                    z.c = ret;
                }
            }
            continue 'loop3;
        }
        z.c = v_3;
        break 'loop3;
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
                    if z.inside(G_V, 97, 249, false) != 0 {
                        break 'lab1;
                    }
                    'once2: {
                        let v_3 = z.c;
                        'lab2: {
                            if z.outside(G_V, 97, 249, false) != 0 {
                                break 'lab2;
                            }
                            {
                                let ret = z.outside(G_V, 97, 249, true);
                                if ret < 0 {
                                    break 'lab2;
                                }
                                z.c += ret;
                            }
                            break 'once2;
                        }
                        z.c = v_3;
                        if z.inside(G_V, 97, 249, false) != 0 {
                            break 'lab1;
                        }
                        {
                            let ret = z.inside(G_V, 97, 249, true);
                            if ret < 0 {
                                break 'lab1;
                            }
                            z.c += ret;
                        }
                    }
                    break 'once1;
                }
                z.c = v_2;
                'lab3: {
                    if !z.starts("divan") {
                        break 'lab3;
                    }
                    break 'once1;
                }
                z.c = v_2;
                if z.outside(G_V, 97, 249, false) != 0 {
                    break 'lab0;
                }
                'once3: {
                    let v_4 = z.c;
                    'lab4: {
                        if z.outside(G_V, 97, 249, false) != 0 {
                            break 'lab4;
                        }
                        {
                            let ret = z.outside(G_V, 97, 249, true);
                            if ret < 0 {
                                break 'lab4;
                            }
                            z.c += ret;
                        }
                        break 'once3;
                    }
                    z.c = v_4;
                    if z.inside(G_V, 97, 249, false) != 0 {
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
        'lab5: {
            {
                let ret = z.outside(G_V, 97, 249, true);
                if ret < 0 {
                    break 'lab5;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 249, true);
                if ret < 0 {
                    break 'lab5;
                }
                z.c += ret;
            }
            l.i_p1 = z.c;
            {
                let ret = z.outside(G_V, 97, 249, true);
                if ret < 0 {
                    break 'lab5;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 249, true);
                if ret < 0 {
                    break 'lab5;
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

fn r_attached_pronoun(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((33314 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    if z.among_back(A_2) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 111 && z.at(z.c - 1) != 114) {
        return Ok(false);
    }
    let among_var = z.among_back(A_3);
    if among_var == 0 {
        return Ok(false);
    }
    if !r_rv(z, l)? {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => {
            z.replace("e")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_standard_suffix(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    let mut among_var = z.among_back(A_6);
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
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_1 = z.l - z.c;
                z.ket = z.c;
                'lab0: {
                    if !z.ends("ic") {
                        z.c = z.l - v_1;
                        break 'lab0;
                    }
                    z.bra = z.c;
                    if !r_r2(z, l)? {
                        z.c = z.l - v_1;
                        break 'lab0;
                    }
                    z.delete()?;
                }
            }
        }
        3 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.replace("log")?;
        }
        4 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.replace("u")?;
        }
        5 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.replace("ente")?;
        }
        6 => {
            if !r_rv(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        7 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_2 = z.l - z.c;
                z.ket = z.c;
                'lab1: {
                    if z.c - 1 <= z.lb
                        || z.at(z.c - 1) >> 5 != 3
                        || ((4722696 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                    {
                        z.c = z.l - v_2;
                        break 'lab1;
                    }
                    among_var = z.among_back(A_4);
                    if among_var == 0 {
                        z.c = z.l - v_2;
                        break 'lab1;
                    }
                    z.bra = z.c;
                    if !r_r2(z, l)? {
                        z.c = z.l - v_2;
                        break 'lab1;
                    }
                    z.delete()?;
                    if among_var == 1 {
                        z.ket = z.c;
                        if !z.ends("at") {
                            z.c = z.l - v_2;
                            break 'lab1;
                        }
                        z.bra = z.c;
                        if !r_r2(z, l)? {
                            z.c = z.l - v_2;
                            break 'lab1;
                        }
                        z.delete()?;
                    }
                }
            }
        }
        8 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_3 = z.l - z.c;
                z.ket = z.c;
                'lab2: {
                    if z.c - 1 <= z.lb
                        || z.at(z.c - 1) >> 5 != 3
                        || ((4198408 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                    {
                        z.c = z.l - v_3;
                        break 'lab2;
                    }
                    if z.among_back(A_5) == 0 {
                        z.c = z.l - v_3;
                        break 'lab2;
                    }
                    z.bra = z.c;
                    if !r_r2(z, l)? {
                        z.c = z.l - v_3;
                        break 'lab2;
                    }
                    z.delete()?;
                }
            }
        }
        9 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_4 = z.l - z.c;
                z.ket = z.c;
                'lab3: {
                    if !z.ends("at") {
                        z.c = z.l - v_4;
                        break 'lab3;
                    }
                    z.bra = z.c;
                    if !r_r2(z, l)? {
                        z.c = z.l - v_4;
                        break 'lab3;
                    }
                    z.delete()?;
                    z.ket = z.c;
                    if !z.ends("ic") {
                        z.c = z.l - v_4;
                        break 'lab3;
                    }
                    z.bra = z.c;
                    if !r_r2(z, l)? {
                        z.c = z.l - v_4;
                        break 'lab3;
                    }
                    z.delete()?;
                }
            }
        }
        _ => {}
    }
    Ok(true)
}

fn r_verb_suffix(z: &mut Word, l: &mut Local) -> Stem {
    {
        if z.c < l.i_pv {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_pv;
        z.ket = z.c;
        if z.among_back(A_7) == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.delete()?;
        z.lb = v_1;
    }
    Ok(true)
}

fn r_vowel_suffix(z: &mut Word, l: &mut Local) -> Stem {
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if z.inside_back(G_AEIO, 97, 242, false) != 0 {
                z.c = z.l - v_1;
                break 'lab0;
            }
            z.bra = z.c;
            if !r_rv(z, l)? {
                z.c = z.l - v_1;
                break 'lab0;
            }
            z.delete()?;
            z.ket = z.c;
            if z.c <= z.lb || z.at(z.c - 1) != b'i' {
                z.c = z.l - v_1;
                break 'lab0;
            }
            z.c -= 1;
            z.bra = z.c;
            if !r_rv(z, l)? {
                z.c = z.l - v_1;
                break 'lab0;
            }
            z.delete()?;
        }
    }
    {
        let v_2 = z.l - z.c;
        z.ket = z.c;
        'lab1: {
            if z.c <= z.lb || z.at(z.c - 1) != b'h' {
                z.c = z.l - v_2;
                break 'lab1;
            }
            z.c -= 1;
            z.bra = z.c;
            if z.inside_back(G_CG, 99, 103, false) != 0 {
                z.c = z.l - v_2;
                break 'lab1;
            }
            if !r_rv(z, l)? {
                z.c = z.l - v_2;
                break 'lab1;
            }
            z.delete()?;
        }
    }
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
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
        r_attached_pronoun(z, l)?;
        z.c = z.l - v_2;
    }
    {
        let v_3 = z.l - z.c;
        'lab0: {
            'once1: {
                let v_4 = z.l - z.c;
                'lab1: {
                    if !r_standard_suffix(z, l)? {
                        break 'lab1;
                    }
                    break 'once1;
                }
                z.c = z.l - v_4;
                if !r_verb_suffix(z, l)? {
                    break 'lab0;
                }
            }
        }
        z.c = z.l - v_3;
    }
    {
        let v_5 = z.l - z.c;
        r_vowel_suffix(z, l)?;
        z.c = z.l - v_5;
    }
    z.c = z.lb;
    {
        let v_6 = z.c;
        r_postlude(z)?;
        z.c = v_6;
    }
    Ok(true)
}

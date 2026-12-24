//! The stemmer `spanish`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("", 0, 6, 0),
    Among("á", -1, 1, 0),
    Among("é", -2, 2, 0),
    Among("í", -3, 3, 0),
    Among("ó", -4, 4, 0),
    Among("ú", -5, 5, 0),
];
static A_1: &[Among] = &[
    Among("la", 0, -1, 0),
    Among("sela", -1, -1, 0),
    Among("le", 0, -1, 0),
    Among("me", 0, -1, 0),
    Among("se", 0, -1, 0),
    Among("lo", 0, -1, 0),
    Among("selo", -1, -1, 0),
    Among("las", 0, -1, 0),
    Among("selas", -1, -1, 0),
    Among("les", 0, -1, 0),
    Among("los", 0, -1, 0),
    Among("selos", -1, -1, 0),
    Among("nos", 0, -1, 0),
];
static A_2: &[Among] = &[
    Among("ando", 0, 6, 0),
    Among("iendo", 0, 6, 0),
    Among("yendo", 0, 7, 0),
    Among("ándo", 0, 2, 0),
    Among("iéndo", 0, 1, 0),
    Among("ar", 0, 6, 0),
    Among("er", 0, 6, 0),
    Among("ir", 0, 6, 0),
    Among("ár", 0, 3, 0),
    Among("ér", 0, 4, 0),
    Among("ír", 0, 5, 0),
];
static A_3: &[Among] =
    &[Among("ic", 0, -1, 0), Among("ad", 0, -1, 0), Among("os", 0, -1, 0), Among("iv", 0, 1, 0)];
static A_4: &[Among] = &[Among("able", 0, 1, 0), Among("ible", 0, 1, 0), Among("ante", 0, 1, 0)];
static A_5: &[Among] = &[Among("ic", 0, 1, 0), Among("abil", 0, 1, 0), Among("iv", 0, 1, 0)];
static A_6: &[Among] = &[
    Among("ica", 0, 1, 0),
    Among("ancia", 0, 2, 0),
    Among("encia", 0, 5, 0),
    Among("adora", 0, 2, 0),
    Among("osa", 0, 1, 0),
    Among("ista", 0, 1, 0),
    Among("iva", 0, 9, 0),
    Among("anza", 0, 1, 0),
    Among("logía", 0, 3, 0),
    Among("idad", 0, 8, 0),
    Among("able", 0, 1, 0),
    Among("ible", 0, 1, 0),
    Among("ante", 0, 2, 0),
    Among("mente", 0, 7, 0),
    Among("amente", -1, 6, 0),
    Among("acion", 0, 2, 0),
    Among("ucion", 0, 4, 0),
    Among("ación", 0, 2, 0),
    Among("ución", 0, 4, 0),
    Among("ico", 0, 1, 0),
    Among("ismo", 0, 1, 0),
    Among("oso", 0, 1, 0),
    Among("amiento", 0, 1, 0),
    Among("imiento", 0, 1, 0),
    Among("ivo", 0, 9, 0),
    Among("ador", 0, 2, 0),
    Among("icas", 0, 1, 0),
    Among("ancias", 0, 2, 0),
    Among("encias", 0, 5, 0),
    Among("adoras", 0, 2, 0),
    Among("osas", 0, 1, 0),
    Among("istas", 0, 1, 0),
    Among("ivas", 0, 9, 0),
    Among("anzas", 0, 1, 0),
    Among("logías", 0, 3, 0),
    Among("idades", 0, 8, 0),
    Among("ables", 0, 1, 0),
    Among("ibles", 0, 1, 0),
    Among("aciones", 0, 2, 0),
    Among("uciones", 0, 4, 0),
    Among("adores", 0, 2, 0),
    Among("antes", 0, 2, 0),
    Among("icos", 0, 1, 0),
    Among("ismos", 0, 1, 0),
    Among("osos", 0, 1, 0),
    Among("amientos", 0, 1, 0),
    Among("imientos", 0, 1, 0),
    Among("ivos", 0, 9, 0),
];
static A_7: &[Among] = &[
    Among("ya", 0, 1, 0),
    Among("ye", 0, 1, 0),
    Among("yan", 0, 1, 0),
    Among("yen", 0, 1, 0),
    Among("yeron", 0, 1, 0),
    Among("yendo", 0, 1, 0),
    Among("yo", 0, 1, 0),
    Among("yas", 0, 1, 0),
    Among("yes", 0, 1, 0),
    Among("yais", 0, 1, 0),
    Among("yamos", 0, 1, 0),
    Among("yó", 0, 1, 0),
];
static A_8: &[Among] = &[
    Among("aba", 0, 2, 0),
    Among("ada", 0, 2, 0),
    Among("ida", 0, 2, 0),
    Among("ara", 0, 2, 0),
    Among("iera", 0, 2, 0),
    Among("ía", 0, 2, 0),
    Among("aría", -1, 2, 0),
    Among("ería", -2, 2, 0),
    Among("iría", -3, 2, 0),
    Among("ad", 0, 2, 0),
    Among("ed", 0, 2, 0),
    Among("id", 0, 2, 0),
    Among("ase", 0, 2, 0),
    Among("iese", 0, 2, 0),
    Among("aste", 0, 2, 0),
    Among("iste", 0, 2, 0),
    Among("an", 0, 2, 0),
    Among("aban", -1, 2, 0),
    Among("aran", -2, 2, 0),
    Among("ieran", -3, 2, 0),
    Among("ían", -4, 2, 0),
    Among("arían", -1, 2, 0),
    Among("erían", -2, 2, 0),
    Among("irían", -3, 2, 0),
    Among("en", 0, 1, 0),
    Among("asen", -1, 2, 0),
    Among("iesen", -2, 2, 0),
    Among("aron", 0, 2, 0),
    Among("ieron", 0, 2, 0),
    Among("arán", 0, 2, 0),
    Among("erán", 0, 2, 0),
    Among("irán", 0, 2, 0),
    Among("ado", 0, 2, 0),
    Among("ido", 0, 2, 0),
    Among("ando", 0, 2, 0),
    Among("iendo", 0, 2, 0),
    Among("ar", 0, 2, 0),
    Among("er", 0, 2, 0),
    Among("ir", 0, 2, 0),
    Among("as", 0, 2, 0),
    Among("abas", -1, 2, 0),
    Among("adas", -2, 2, 0),
    Among("idas", -3, 2, 0),
    Among("aras", -4, 2, 0),
    Among("ieras", -5, 2, 0),
    Among("ías", -6, 2, 0),
    Among("arías", -1, 2, 0),
    Among("erías", -2, 2, 0),
    Among("irías", -3, 2, 0),
    Among("es", 0, 1, 0),
    Among("ases", -1, 2, 0),
    Among("ieses", -2, 2, 0),
    Among("abais", 0, 2, 0),
    Among("arais", 0, 2, 0),
    Among("ierais", 0, 2, 0),
    Among("íais", 0, 2, 0),
    Among("aríais", -1, 2, 0),
    Among("eríais", -2, 2, 0),
    Among("iríais", -3, 2, 0),
    Among("aseis", 0, 2, 0),
    Among("ieseis", 0, 2, 0),
    Among("asteis", 0, 2, 0),
    Among("isteis", 0, 2, 0),
    Among("áis", 0, 2, 0),
    Among("éis", 0, 1, 0),
    Among("aréis", -1, 2, 0),
    Among("eréis", -2, 2, 0),
    Among("iréis", -3, 2, 0),
    Among("ados", 0, 2, 0),
    Among("idos", 0, 2, 0),
    Among("amos", 0, 2, 0),
    Among("ábamos", -1, 2, 0),
    Among("áramos", -2, 2, 0),
    Among("iéramos", -3, 2, 0),
    Among("íamos", -4, 2, 0),
    Among("aríamos", -1, 2, 0),
    Among("eríamos", -2, 2, 0),
    Among("iríamos", -3, 2, 0),
    Among("emos", 0, 1, 0),
    Among("aremos", -1, 2, 0),
    Among("eremos", -2, 2, 0),
    Among("iremos", -3, 2, 0),
    Among("ásemos", -4, 2, 0),
    Among("iésemos", -5, 2, 0),
    Among("imos", 0, 2, 0),
    Among("arás", 0, 2, 0),
    Among("erás", 0, 2, 0),
    Among("irás", 0, 2, 0),
    Among("ís", 0, 2, 0),
    Among("ará", 0, 2, 0),
    Among("erá", 0, 2, 0),
    Among("irá", 0, 2, 0),
    Among("aré", 0, 2, 0),
    Among("eré", 0, 2, 0),
    Among("iré", 0, 2, 0),
    Among("ió", 0, 2, 0),
];
static A_9: &[Among] = &[
    Among("a", 0, 1, 0),
    Among("e", 0, 2, 0),
    Among("o", 0, 1, 0),
    Among("os", 0, 1, 0),
    Among("á", 0, 1, 0),
    Among("é", 0, 2, 0),
    Among("í", 0, 1, 0),
    Among("ó", 0, 1, 0),
];
static G_V: &[u8] = &[17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 17, 4, 10];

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
            'once1: {
                let v_2 = z.c;
                'lab1: {
                    if z.inside(G_V, 97, 252, false) != 0 {
                        break 'lab1;
                    }
                    'once2: {
                        let v_3 = z.c;
                        'lab2: {
                            if z.outside(G_V, 97, 252, false) != 0 {
                                break 'lab2;
                            }
                            {
                                let ret = z.outside(G_V, 97, 252, true);
                                if ret < 0 {
                                    break 'lab2;
                                }
                                z.c += ret;
                            }
                            break 'once2;
                        }
                        z.c = v_3;
                        if z.inside(G_V, 97, 252, false) != 0 {
                            break 'lab1;
                        }
                        {
                            let ret = z.inside(G_V, 97, 252, true);
                            if ret < 0 {
                                break 'lab1;
                            }
                            z.c += ret;
                        }
                    }
                    break 'once1;
                }
                z.c = v_2;
                if z.outside(G_V, 97, 252, false) != 0 {
                    break 'lab0;
                }
                'once3: {
                    let v_4 = z.c;
                    'lab3: {
                        if z.outside(G_V, 97, 252, false) != 0 {
                            break 'lab3;
                        }
                        {
                            let ret = z.outside(G_V, 97, 252, true);
                            if ret < 0 {
                                break 'lab3;
                            }
                            z.c += ret;
                        }
                        break 'once3;
                    }
                    z.c = v_4;
                    if z.inside(G_V, 97, 252, false) != 0 {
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
                let ret = z.outside(G_V, 97, 252, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 252, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            l.i_p1 = z.c;
            {
                let ret = z.outside(G_V, 97, 252, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 252, true);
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
        if z.c + 1 >= z.l
            || z.at(z.c + 1) >> 5 != 5
            || ((67641858 >> (z.at(z.c + 1) & 0x1f)) & 1) == 0
        {
            among_var = 6;
        } else {
            among_var = z.among(A_0);
        }
        z.ket = z.c;
        'lab0: {
            match among_var {
                1 => {
                    z.replace("a")?;
                }
                2 => {
                    z.replace("e")?;
                }
                3 => {
                    z.replace("i")?;
                }
                4 => {
                    z.replace("o")?;
                }
                5 => {
                    z.replace("u")?;
                }
                6 => {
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
    if z.c - 1 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((557090 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    if z.among_back(A_1) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 111 && z.at(z.c - 1) != 114) {
        return Ok(false);
    }
    let among_var = z.among_back(A_2);
    if among_var == 0 {
        return Ok(false);
    }
    if !r_rv(z, l)? {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.bra = z.c;
            z.replace("iendo")?;
        }
        2 => {
            z.bra = z.c;
            z.replace("ando")?;
        }
        3 => {
            z.bra = z.c;
            z.replace("ar")?;
        }
        4 => {
            z.bra = z.c;
            z.replace("er")?;
        }
        5 => {
            z.bra = z.c;
            z.replace("ir")?;
        }
        6 => {
            z.delete()?;
        }
        7 => {
            if z.c <= z.lb || z.at(z.c - 1) != b'u' {
                return Ok(false);
            }
            z.c -= 1;
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_standard_suffix(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 2 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((835634 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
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
                        || ((4718616 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                    {
                        z.c = z.l - v_2;
                        break 'lab1;
                    }
                    among_var = z.among_back(A_3);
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
        7 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_3 = z.l - z.c;
                z.ket = z.c;
                'lab2: {
                    if z.c - 3 <= z.lb || z.at(z.c - 1) != 101 {
                        z.c = z.l - v_3;
                        break 'lab2;
                    }
                    if z.among_back(A_4) == 0 {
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
        8 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_4 = z.l - z.c;
                z.ket = z.c;
                'lab3: {
                    if z.c - 1 <= z.lb
                        || z.at(z.c - 1) >> 5 != 3
                        || ((4198408 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                    {
                        z.c = z.l - v_4;
                        break 'lab3;
                    }
                    if z.among_back(A_5) == 0 {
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
        9 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_5 = z.l - z.c;
                z.ket = z.c;
                'lab4: {
                    if !z.ends("at") {
                        z.c = z.l - v_5;
                        break 'lab4;
                    }
                    z.bra = z.c;
                    if !r_r2(z, l)? {
                        z.c = z.l - v_5;
                        break 'lab4;
                    }
                    z.delete()?;
                }
            }
        }
        _ => {}
    }
    Ok(true)
}

fn r_y_verb_suffix(z: &mut Word, l: &mut Local) -> Stem {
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
        z.lb = v_1;
    }
    if z.c <= z.lb || z.at(z.c - 1) != b'u' {
        return Ok(false);
    }
    z.c -= 1;
    z.delete()?;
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
        among_var = z.among_back(A_8);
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
                    if z.c <= z.lb || z.at(z.c - 1) != b'u' {
                        z.c = z.l - v_2;
                        break 'lab0;
                    }
                    z.c -= 1;
                    {
                        let v_3 = z.l - z.c;
                        if z.c <= z.lb || z.at(z.c - 1) != b'g' {
                            z.c = z.l - v_2;
                            break 'lab0;
                        }
                        z.c -= 1;
                        z.c = z.l - v_3;
                    }
                }
            }
            z.bra = z.c;
            z.delete()?;
        }
        2 => {
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_residual_suffix(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_9);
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
            if !r_rv(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_1 = z.l - z.c;
                z.ket = z.c;
                'lab0: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'u' {
                        z.c = z.l - v_1;
                        break 'lab0;
                    }
                    z.c -= 1;
                    z.bra = z.c;
                    {
                        let v_2 = z.l - z.c;
                        if z.c <= z.lb || z.at(z.c - 1) != b'g' {
                            z.c = z.l - v_1;
                            break 'lab0;
                        }
                        z.c -= 1;
                        z.c = z.l - v_2;
                    }
                    if !r_rv(z, l)? {
                        z.c = z.l - v_1;
                        break 'lab0;
                    }
                    z.delete()?;
                }
            }
        }
        _ => {}
    }
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    r_mark_regions(z, l)?;
    z.lb = z.c;
    z.c = z.l;
    {
        let v_1 = z.l - z.c;
        r_attached_pronoun(z, l)?;
        z.c = z.l - v_1;
    }
    {
        let v_2 = z.l - z.c;
        'lab0: {
            'once1: {
                let v_3 = z.l - z.c;
                'lab1: {
                    if !r_standard_suffix(z, l)? {
                        break 'lab1;
                    }
                    break 'once1;
                }
                z.c = z.l - v_3;
                'lab2: {
                    if !r_y_verb_suffix(z, l)? {
                        break 'lab2;
                    }
                    break 'once1;
                }
                z.c = z.l - v_3;
                if !r_verb_suffix(z, l)? {
                    break 'lab0;
                }
            }
        }
        z.c = z.l - v_2;
    }
    {
        let v_4 = z.l - z.c;
        r_residual_suffix(z, l)?;
        z.c = z.l - v_4;
    }
    z.c = z.lb;
    {
        let v_5 = z.c;
        r_postlude(z)?;
        z.c = v_5;
    }
    Ok(true)
}

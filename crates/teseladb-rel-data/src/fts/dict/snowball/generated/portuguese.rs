//! The stemmer `portuguese`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[Among("", 0, 3, 0), Among("ã", -1, 1, 0), Among("õ", -2, 2, 0)];
static A_1: &[Among] = &[Among("", 0, 3, 0), Among("a~", -1, 1, 0), Among("o~", -2, 2, 0)];
static A_2: &[Among] =
    &[Among("ic", 0, -1, 0), Among("ad", 0, -1, 0), Among("os", 0, -1, 0), Among("iv", 0, 1, 0)];
static A_3: &[Among] = &[Among("ante", 0, 1, 0), Among("avel", 0, 1, 0), Among("ível", 0, 1, 0)];
static A_4: &[Among] = &[Among("ic", 0, 1, 0), Among("abil", 0, 1, 0), Among("iv", 0, 1, 0)];
static A_5: &[Among] = &[
    Among("ica", 0, 1, 0),
    Among("ância", 0, 1, 0),
    Among("ência", 0, 4, 0),
    Among("logia", 0, 2, 0),
    Among("ira", 0, 9, 0),
    Among("adora", 0, 1, 0),
    Among("osa", 0, 1, 0),
    Among("ista", 0, 1, 0),
    Among("iva", 0, 8, 0),
    Among("eza", 0, 1, 0),
    Among("idade", 0, 7, 0),
    Among("ante", 0, 1, 0),
    Among("mente", 0, 6, 0),
    Among("amente", -1, 5, 0),
    Among("ável", 0, 1, 0),
    Among("ível", 0, 1, 0),
    Among("ico", 0, 1, 0),
    Among("ismo", 0, 1, 0),
    Among("oso", 0, 1, 0),
    Among("amento", 0, 1, 0),
    Among("imento", 0, 1, 0),
    Among("ivo", 0, 8, 0),
    Among("aça~o", 0, 1, 0),
    Among("uça~o", 0, 3, 0),
    Among("ador", 0, 1, 0),
    Among("icas", 0, 1, 0),
    Among("ências", 0, 4, 0),
    Among("logias", 0, 2, 0),
    Among("iras", 0, 9, 0),
    Among("adoras", 0, 1, 0),
    Among("osas", 0, 1, 0),
    Among("istas", 0, 1, 0),
    Among("ivas", 0, 8, 0),
    Among("ezas", 0, 1, 0),
    Among("idades", 0, 7, 0),
    Among("adores", 0, 1, 0),
    Among("antes", 0, 1, 0),
    Among("aço~es", 0, 1, 0),
    Among("uço~es", 0, 3, 0),
    Among("icos", 0, 1, 0),
    Among("ismos", 0, 1, 0),
    Among("osos", 0, 1, 0),
    Among("amentos", 0, 1, 0),
    Among("imentos", 0, 1, 0),
    Among("ivos", 0, 8, 0),
];
static A_6: &[Among] = &[
    Among("ada", 0, 1, 0),
    Among("ida", 0, 1, 0),
    Among("ia", 0, 1, 0),
    Among("aria", -1, 1, 0),
    Among("eria", -2, 1, 0),
    Among("iria", -3, 1, 0),
    Among("ara", 0, 1, 0),
    Among("era", 0, 1, 0),
    Among("ira", 0, 1, 0),
    Among("ava", 0, 1, 0),
    Among("asse", 0, 1, 0),
    Among("esse", 0, 1, 0),
    Among("isse", 0, 1, 0),
    Among("aste", 0, 1, 0),
    Among("este", 0, 1, 0),
    Among("iste", 0, 1, 0),
    Among("ei", 0, 1, 0),
    Among("arei", -1, 1, 0),
    Among("erei", -2, 1, 0),
    Among("irei", -3, 1, 0),
    Among("am", 0, 1, 0),
    Among("iam", -1, 1, 0),
    Among("ariam", -1, 1, 0),
    Among("eriam", -2, 1, 0),
    Among("iriam", -3, 1, 0),
    Among("aram", -5, 1, 0),
    Among("eram", -6, 1, 0),
    Among("iram", -7, 1, 0),
    Among("avam", -8, 1, 0),
    Among("em", 0, 1, 0),
    Among("arem", -1, 1, 0),
    Among("erem", -2, 1, 0),
    Among("irem", -3, 1, 0),
    Among("assem", -4, 1, 0),
    Among("essem", -5, 1, 0),
    Among("issem", -6, 1, 0),
    Among("ado", 0, 1, 0),
    Among("ido", 0, 1, 0),
    Among("ando", 0, 1, 0),
    Among("endo", 0, 1, 0),
    Among("indo", 0, 1, 0),
    Among("ara~o", 0, 1, 0),
    Among("era~o", 0, 1, 0),
    Among("ira~o", 0, 1, 0),
    Among("ar", 0, 1, 0),
    Among("er", 0, 1, 0),
    Among("ir", 0, 1, 0),
    Among("as", 0, 1, 0),
    Among("adas", -1, 1, 0),
    Among("idas", -2, 1, 0),
    Among("ias", -3, 1, 0),
    Among("arias", -1, 1, 0),
    Among("erias", -2, 1, 0),
    Among("irias", -3, 1, 0),
    Among("aras", -7, 1, 0),
    Among("eras", -8, 1, 0),
    Among("iras", -9, 1, 0),
    Among("avas", -10, 1, 0),
    Among("es", 0, 1, 0),
    Among("ardes", -1, 1, 0),
    Among("erdes", -2, 1, 0),
    Among("irdes", -3, 1, 0),
    Among("ares", -4, 1, 0),
    Among("eres", -5, 1, 0),
    Among("ires", -6, 1, 0),
    Among("asses", -7, 1, 0),
    Among("esses", -8, 1, 0),
    Among("isses", -9, 1, 0),
    Among("astes", -10, 1, 0),
    Among("estes", -11, 1, 0),
    Among("istes", -12, 1, 0),
    Among("is", 0, 1, 0),
    Among("ais", -1, 1, 0),
    Among("eis", -2, 1, 0),
    Among("areis", -1, 1, 0),
    Among("ereis", -2, 1, 0),
    Among("ireis", -3, 1, 0),
    Among("áreis", -4, 1, 0),
    Among("éreis", -5, 1, 0),
    Among("íreis", -6, 1, 0),
    Among("ásseis", -7, 1, 0),
    Among("ésseis", -8, 1, 0),
    Among("ísseis", -9, 1, 0),
    Among("áveis", -10, 1, 0),
    Among("íeis", -11, 1, 0),
    Among("aríeis", -1, 1, 0),
    Among("eríeis", -2, 1, 0),
    Among("iríeis", -3, 1, 0),
    Among("ados", 0, 1, 0),
    Among("idos", 0, 1, 0),
    Among("amos", 0, 1, 0),
    Among("áramos", -1, 1, 0),
    Among("éramos", -2, 1, 0),
    Among("íramos", -3, 1, 0),
    Among("ávamos", -4, 1, 0),
    Among("íamos", -5, 1, 0),
    Among("aríamos", -1, 1, 0),
    Among("eríamos", -2, 1, 0),
    Among("iríamos", -3, 1, 0),
    Among("emos", 0, 1, 0),
    Among("aremos", -1, 1, 0),
    Among("eremos", -2, 1, 0),
    Among("iremos", -3, 1, 0),
    Among("ássemos", -4, 1, 0),
    Among("êssemos", -5, 1, 0),
    Among("íssemos", -6, 1, 0),
    Among("imos", 0, 1, 0),
    Among("armos", 0, 1, 0),
    Among("ermos", 0, 1, 0),
    Among("irmos", 0, 1, 0),
    Among("ámos", 0, 1, 0),
    Among("arás", 0, 1, 0),
    Among("erás", 0, 1, 0),
    Among("irás", 0, 1, 0),
    Among("eu", 0, 1, 0),
    Among("iu", 0, 1, 0),
    Among("ou", 0, 1, 0),
    Among("ará", 0, 1, 0),
    Among("erá", 0, 1, 0),
    Among("irá", 0, 1, 0),
];
static A_7: &[Among] = &[
    Among("a", 0, 1, 0),
    Among("i", 0, 1, 0),
    Among("o", 0, 1, 0),
    Among("os", 0, 1, 0),
    Among("á", 0, 1, 0),
    Among("í", 0, 1, 0),
    Among("ó", 0, 1, 0),
];
static A_8: &[Among] =
    &[Among("e", 0, 1, 0), Among("ç", 0, 2, 0), Among("é", 0, 1, 0), Among("ê", 0, 1, 0)];
static G_V: &[u8] = &[17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 19, 12, 2];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_p1: i32,
    i_pv: i32,
}

fn r_prelude(z: &mut Word) -> Stem {
    let mut among_var;
    'loop1: loop {
        let v_1 = z.c;
        z.bra = z.c;
        if z.c + 1 >= z.l || (z.at(z.c + 1) != 163 && z.at(z.c + 1) != 181) {
            among_var = 3;
        } else {
            among_var = z.among(A_0);
        }
        z.ket = z.c;
        'lab0: {
            match among_var {
                1 => {
                    z.replace("a~")?;
                }
                2 => {
                    z.replace("o~")?;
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
                    if z.inside(G_V, 97, 250, false) != 0 {
                        break 'lab1;
                    }
                    'once2: {
                        let v_3 = z.c;
                        'lab2: {
                            if z.outside(G_V, 97, 250, false) != 0 {
                                break 'lab2;
                            }
                            {
                                let ret = z.outside(G_V, 97, 250, true);
                                if ret < 0 {
                                    break 'lab2;
                                }
                                z.c += ret;
                            }
                            break 'once2;
                        }
                        z.c = v_3;
                        if z.inside(G_V, 97, 250, false) != 0 {
                            break 'lab1;
                        }
                        {
                            let ret = z.inside(G_V, 97, 250, true);
                            if ret < 0 {
                                break 'lab1;
                            }
                            z.c += ret;
                        }
                    }
                    break 'once1;
                }
                z.c = v_2;
                if z.outside(G_V, 97, 250, false) != 0 {
                    break 'lab0;
                }
                'once3: {
                    let v_4 = z.c;
                    'lab3: {
                        if z.outside(G_V, 97, 250, false) != 0 {
                            break 'lab3;
                        }
                        {
                            let ret = z.outside(G_V, 97, 250, true);
                            if ret < 0 {
                                break 'lab3;
                            }
                            z.c += ret;
                        }
                        break 'once3;
                    }
                    z.c = v_4;
                    if z.inside(G_V, 97, 250, false) != 0 {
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
                let ret = z.outside(G_V, 97, 250, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 250, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            l.i_p1 = z.c;
            {
                let ret = z.outside(G_V, 97, 250, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 250, true);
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
        if z.c + 1 >= z.l || z.at(z.c + 1) != 126 {
            among_var = 3;
        } else {
            among_var = z.among(A_1);
        }
        z.ket = z.c;
        'lab0: {
            match among_var {
                1 => {
                    z.replace("ã")?;
                }
                2 => {
                    z.replace("õ")?;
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

fn r_standard_suffix(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 2 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((823330 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let mut among_var = z.among_back(A_5);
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
            z.replace("log")?;
        }
        3 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.replace("u")?;
        }
        4 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.replace("ente")?;
        }
        5 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_1 = z.l - z.c;
                z.ket = z.c;
                'lab0: {
                    if z.c - 1 <= z.lb
                        || z.at(z.c - 1) >> 5 != 3
                        || ((4718616 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                    {
                        z.c = z.l - v_1;
                        break 'lab0;
                    }
                    among_var = z.among_back(A_2);
                    if among_var == 0 {
                        z.c = z.l - v_1;
                        break 'lab0;
                    }
                    z.bra = z.c;
                    if !r_r2(z, l)? {
                        z.c = z.l - v_1;
                        break 'lab0;
                    }
                    z.delete()?;
                    if among_var == 1 {
                        z.ket = z.c;
                        if !z.ends("at") {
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
        }
        6 => {
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
            {
                let v_2 = z.l - z.c;
                z.ket = z.c;
                'lab1: {
                    if z.c - 3 <= z.lb || (z.at(z.c - 1) != 101 && z.at(z.c - 1) != 108) {
                        z.c = z.l - v_2;
                        break 'lab1;
                    }
                    if z.among_back(A_3) == 0 {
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
        7 => {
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
                }
            }
        }
        9 => {
            if !r_rv(z, l)? {
                return Ok(false);
            }
            if z.c <= z.lb || z.at(z.c - 1) != b'e' {
                return Ok(false);
            }
            z.c -= 1;
            z.replace("ir")?;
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
        if z.among_back(A_6) == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.delete()?;
        z.lb = v_1;
    }
    Ok(true)
}

fn r_residual_suffix(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_7) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_rv(z, l)? {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

fn r_residual_form(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_8);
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
            z.ket = z.c;
            'once2: {
                let v_1 = z.l - z.c;
                'lab0: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'u' {
                        break 'lab0;
                    }
                    z.c -= 1;
                    z.bra = z.c;
                    {
                        let v_2 = z.l - z.c;
                        if z.c <= z.lb || z.at(z.c - 1) != b'g' {
                            break 'lab0;
                        }
                        z.c -= 1;
                        z.c = z.l - v_2;
                    }
                    break 'once2;
                }
                z.c = z.l - v_1;
                if z.c <= z.lb || z.at(z.c - 1) != b'i' {
                    return Ok(false);
                }
                z.c -= 1;
                z.bra = z.c;
                {
                    let v_3 = z.l - z.c;
                    if z.c <= z.lb || z.at(z.c - 1) != b'c' {
                        return Ok(false);
                    }
                    z.c -= 1;
                    z.c = z.l - v_3;
                }
            }
            if !r_rv(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            z.replace("c")?;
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
        r_prelude(z)?;
        z.c = v_1;
    }
    r_mark_regions(z, l)?;
    z.lb = z.c;
    z.c = z.l;
    {
        let v_2 = z.l - z.c;
        'lab0: {
            'once1: {
                let v_3 = z.l - z.c;
                'lab1: {
                    {
                        let v_4 = z.l - z.c;
                        'once2: {
                            let v_5 = z.l - z.c;
                            'lab2: {
                                if !r_standard_suffix(z, l)? {
                                    break 'lab2;
                                }
                                break 'once2;
                            }
                            z.c = z.l - v_5;
                            if !r_verb_suffix(z, l)? {
                                break 'lab1;
                            }
                        }
                        z.c = z.l - v_4;
                        {
                            let v_6 = z.l - z.c;
                            z.ket = z.c;
                            'lab3: {
                                if z.c <= z.lb || z.at(z.c - 1) != b'i' {
                                    break 'lab3;
                                }
                                z.c -= 1;
                                z.bra = z.c;
                                {
                                    let v_7 = z.l - z.c;
                                    if z.c <= z.lb || z.at(z.c - 1) != b'c' {
                                        break 'lab3;
                                    }
                                    z.c -= 1;
                                    z.c = z.l - v_7;
                                }
                                if !r_rv(z, l)? {
                                    break 'lab3;
                                }
                                z.delete()?;
                            }
                            z.c = z.l - v_6;
                        }
                    }
                    break 'once1;
                }
                z.c = z.l - v_3;
                if !r_residual_suffix(z, l)? {
                    break 'lab0;
                }
            }
        }
        z.c = z.l - v_2;
    }
    {
        let v_8 = z.l - z.c;
        r_residual_form(z, l)?;
        z.c = z.l - v_8;
    }
    z.c = z.lb;
    {
        let v_9 = z.c;
        r_postlude(z)?;
        z.c = v_9;
    }
    Ok(true)
}

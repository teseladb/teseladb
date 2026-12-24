//! The stemmer `lithuanian`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("a", 0, -1, 0),
    Among("ia", -1, -1, 0),
    Among("osna", -2, -1, 0),
    Among("iosna", -1, -1, 0),
    Among("uosna", -2, -1, 0),
    Among("iuosna", -1, -1, 0),
    Among("ysna", -6, -1, 0),
    Among("ėsna", -7, -1, 0),
    Among("e", 0, -1, 0),
    Among("ie", -1, -1, 0),
    Among("enie", -1, -1, 0),
    Among("oje", -3, -1, 0),
    Among("ioje", -1, -1, 0),
    Among("uje", -5, -1, 0),
    Among("iuje", -1, -1, 0),
    Among("yje", -7, -1, 0),
    Among("enyje", -1, -1, 0),
    Among("ėje", -9, -1, 0),
    Among("ame", -10, -1, 0),
    Among("iame", -1, -1, 0),
    Among("sime", -12, -1, 0),
    Among("ome", -13, -1, 0),
    Among("ėme", -14, -1, 0),
    Among("tumėme", -1, -1, 0),
    Among("ose", -16, -1, 0),
    Among("iose", -1, -1, 0),
    Among("uose", -2, -1, 0),
    Among("iuose", -1, -1, 0),
    Among("yse", -20, -1, 0),
    Among("enyse", -1, -1, 0),
    Among("ėse", -22, -1, 0),
    Among("ate", -23, -1, 0),
    Among("iate", -1, -1, 0),
    Among("ite", -25, -1, 0),
    Among("kite", -1, -1, 0),
    Among("site", -2, -1, 0),
    Among("ote", -28, -1, 0),
    Among("tute", -29, -1, 0),
    Among("ėte", -30, -1, 0),
    Among("tumėte", -1, -1, 0),
    Among("i", 0, -1, 0),
    Among("ai", -1, -1, 0),
    Among("iai", -1, -1, 0),
    Among("ei", -3, -1, 0),
    Among("tumei", -1, -1, 0),
    Among("ki", -5, -1, 0),
    Among("imi", -6, -1, 0),
    Among("umi", -7, -1, 0),
    Among("iumi", -1, -1, 0),
    Among("si", -9, -1, 0),
    Among("asi", -1, -1, 0),
    Among("iasi", -1, -1, 0),
    Among("esi", -3, -1, 0),
    Among("iesi", -1, -1, 0),
    Among("siesi", -1, -1, 0),
    Among("isi", -6, -1, 0),
    Among("aisi", -1, -1, 0),
    Among("eisi", -2, -1, 0),
    Among("tumeisi", -1, -1, 0),
    Among("uisi", -4, -1, 0),
    Among("osi", -11, -1, 0),
    Among("ėjosi", -1, -1, 0),
    Among("uosi", -2, -1, 0),
    Among("iuosi", -1, -1, 0),
    Among("siuosi", -1, -1, 0),
    Among("usi", -16, -1, 0),
    Among("ausi", -1, -1, 0),
    Among("čiausi", -1, -1, 0),
    Among("ąsi", -19, -1, 0),
    Among("ėsi", -20, -1, 0),
    Among("ųsi", -21, -1, 0),
    Among("tųsi", -1, -1, 0),
    Among("ti", -32, -1, 0),
    Among("enti", -1, -1, 0),
    Among("inti", -2, -1, 0),
    Among("oti", -3, -1, 0),
    Among("ioti", -1, -1, 0),
    Among("uoti", -2, -1, 0),
    Among("iuoti", -1, -1, 0),
    Among("auti", -7, -1, 0),
    Among("iauti", -1, -1, 0),
    Among("yti", -9, -1, 0),
    Among("ėti", -10, -1, 0),
    Among("telėti", -1, -1, 0),
    Among("inėti", -2, -1, 0),
    Among("terėti", -3, -1, 0),
    Among("ui", -46, -1, 0),
    Among("iui", -1, -1, 0),
    Among("eniui", -1, -1, 0),
    Among("oj", 0, -1, 0),
    Among("ėj", 0, -1, 0),
    Among("k", 0, -1, 0),
    Among("am", 0, -1, 0),
    Among("iam", -1, -1, 0),
    Among("iem", 0, -1, 0),
    Among("im", 0, -1, 0),
    Among("sim", -1, -1, 0),
    Among("om", 0, -1, 0),
    Among("tum", 0, -1, 0),
    Among("ėm", 0, -1, 0),
    Among("tumėm", -1, -1, 0),
    Among("an", 0, -1, 0),
    Among("on", 0, -1, 0),
    Among("ion", -1, -1, 0),
    Among("un", 0, -1, 0),
    Among("iun", -1, -1, 0),
    Among("ėn", 0, -1, 0),
    Among("o", 0, -1, 0),
    Among("io", -1, -1, 0),
    Among("enio", -1, -1, 0),
    Among("ėjo", -3, -1, 0),
    Among("uo", -4, -1, 0),
    Among("s", 0, -1, 0),
    Among("as", -1, -1, 0),
    Among("ias", -1, -1, 0),
    Among("es", -3, -1, 0),
    Among("ies", -1, -1, 0),
    Among("is", -5, -1, 0),
    Among("ais", -1, -1, 0),
    Among("iais", -1, -1, 0),
    Among("tumeis", -3, -1, 0),
    Among("imis", -4, -1, 0),
    Among("enimis", -1, -1, 0),
    Among("omis", -6, -1, 0),
    Among("iomis", -1, -1, 0),
    Among("umis", -8, -1, 0),
    Among("ėmis", -9, -1, 0),
    Among("enis", -10, -1, 0),
    Among("asis", -11, -1, 0),
    Among("ysis", -12, -1, 0),
    Among("ams", -18, -1, 0),
    Among("iams", -1, -1, 0),
    Among("iems", -20, -1, 0),
    Among("ims", -21, -1, 0),
    Among("enims", -1, -1, 0),
    Among("oms", -23, -1, 0),
    Among("ioms", -1, -1, 0),
    Among("ums", -25, -1, 0),
    Among("ėms", -26, -1, 0),
    Among("ens", -27, -1, 0),
    Among("os", -28, -1, 0),
    Among("ios", -1, -1, 0),
    Among("uos", -2, -1, 0),
    Among("iuos", -1, -1, 0),
    Among("us", -32, -1, 0),
    Among("aus", -1, -1, 0),
    Among("iaus", -1, -1, 0),
    Among("ius", -3, -1, 0),
    Among("ys", -36, -1, 0),
    Among("enys", -1, -1, 0),
    Among("ąs", -38, -1, 0),
    Among("iąs", -1, -1, 0),
    Among("ės", -40, -1, 0),
    Among("amės", -1, -1, 0),
    Among("iamės", -1, -1, 0),
    Among("imės", -3, -1, 0),
    Among("kimės", -1, -1, 0),
    Among("simės", -2, -1, 0),
    Among("omės", -6, -1, 0),
    Among("ėmės", -7, -1, 0),
    Among("tumėmės", -1, -1, 0),
    Among("atės", -9, -1, 0),
    Among("iatės", -1, -1, 0),
    Among("sitės", -11, -1, 0),
    Among("otės", -12, -1, 0),
    Among("ėtės", -13, -1, 0),
    Among("tumėtės", -1, -1, 0),
    Among("ūs", -55, -1, 0),
    Among("įs", -56, -1, 0),
    Among("tųs", -57, -1, 0),
    Among("at", 0, -1, 0),
    Among("iat", -1, -1, 0),
    Among("it", 0, -1, 0),
    Among("sit", -1, -1, 0),
    Among("ot", 0, -1, 0),
    Among("ėt", 0, -1, 0),
    Among("tumėt", -1, -1, 0),
    Among("u", 0, -1, 0),
    Among("au", -1, -1, 0),
    Among("iau", -1, -1, 0),
    Among("čiau", -1, -1, 0),
    Among("iu", -4, -1, 0),
    Among("eniu", -1, -1, 0),
    Among("siu", -2, -1, 0),
    Among("y", 0, -1, 0),
    Among("ą", 0, -1, 0),
    Among("ią", -1, -1, 0),
    Among("ė", 0, -1, 0),
    Among("ę", 0, -1, 0),
    Among("į", 0, -1, 0),
    Among("enį", -1, -1, 0),
    Among("ų", 0, -1, 0),
    Among("ių", -1, -1, 0),
];
static A_1: &[Among] = &[
    Among("ing", 0, -1, 0),
    Among("aj", 0, -1, 0),
    Among("iaj", -1, -1, 0),
    Among("iej", 0, -1, 0),
    Among("oj", 0, -1, 0),
    Among("ioj", -1, -1, 0),
    Among("uoj", -2, -1, 0),
    Among("iuoj", -1, -1, 0),
    Among("auj", 0, -1, 0),
    Among("ąj", 0, -1, 0),
    Among("iąj", -1, -1, 0),
    Among("ėj", 0, -1, 0),
    Among("ųj", 0, -1, 0),
    Among("iųj", -1, -1, 0),
    Among("ok", 0, -1, 0),
    Among("iok", -1, -1, 0),
    Among("iuk", 0, -1, 0),
    Among("uliuk", -1, -1, 0),
    Among("učiuk", -2, -1, 0),
    Among("išk", 0, -1, 0),
    Among("iul", 0, -1, 0),
    Among("yl", 0, -1, 0),
    Among("ėl", 0, -1, 0),
    Among("am", 0, -1, 0),
    Among("dam", -1, -1, 0),
    Among("jam", -2, -1, 0),
    Among("zgan", 0, -1, 0),
    Among("ain", 0, -1, 0),
    Among("esn", 0, -1, 0),
    Among("op", 0, -1, 0),
    Among("iop", -1, -1, 0),
    Among("ias", 0, -1, 0),
    Among("ies", 0, -1, 0),
    Among("ais", 0, -1, 0),
    Among("iais", -1, -1, 0),
    Among("os", 0, -1, 0),
    Among("ios", -1, -1, 0),
    Among("uos", -2, -1, 0),
    Among("iuos", -1, -1, 0),
    Among("aus", 0, -1, 0),
    Among("iaus", -1, -1, 0),
    Among("ąs", 0, -1, 0),
    Among("iąs", -1, -1, 0),
    Among("ęs", 0, -1, 0),
    Among("utėait", 0, -1, 0),
    Among("ant", 0, -1, 0),
    Among("iant", -1, -1, 0),
    Among("siant", -1, -1, 0),
    Among("int", 0, -1, 0),
    Among("ot", 0, -1, 0),
    Among("uot", -1, -1, 0),
    Among("iuot", -1, -1, 0),
    Among("yt", 0, -1, 0),
    Among("ėt", 0, -1, 0),
    Among("ykšt", 0, -1, 0),
    Among("iau", 0, -1, 0),
    Among("dav", 0, -1, 0),
    Among("sv", 0, -1, 0),
    Among("šv", 0, -1, 0),
    Among("ykšč", 0, -1, 0),
    Among("ę", 0, -1, 0),
    Among("ėję", -1, -1, 0),
];
static A_2: &[Among] = &[
    Among("ojime", 0, 7, 0),
    Among("ėjime", 0, 3, 0),
    Among("avime", 0, 6, 0),
    Among("okate", 0, 8, 0),
    Among("aite", 0, 1, 0),
    Among("uote", 0, 2, 0),
    Among("asius", 0, 5, 0),
    Among("okatės", 0, 8, 0),
    Among("aitės", 0, 1, 0),
    Among("uotės", 0, 2, 0),
    Among("esiu", 0, 4, 0),
];
static A_3: &[Among] = &[Among("č", 0, 1, 0), Among("dž", 0, 2, 0)];
static G_V: &[u8] = &[
    17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16, 0, 64, 1, 0, 64, 0, 0, 0, 0,
    0, 0, 0, 4, 4,
];

#[derive(Default)]
struct Local {
    i_p1: i32,
}

fn r_step1(z: &mut Word, l: &mut Local) -> Stem {
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.among_back(A_0) == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    z.delete()?;
    Ok(true)
}

fn r_step2(z: &mut Word, l: &mut Local) -> Stem {
    'loop1: loop {
        let v_1 = z.l - z.c;
        'lab0: {
            {
                if z.c < l.i_p1 {
                    break 'lab0;
                }
                let v_2 = z.lb;
                z.lb = l.i_p1;
                z.ket = z.c;
                if z.among_back(A_1) == 0 {
                    z.lb = v_2;
                    break 'lab0;
                }
                z.bra = z.c;
                z.lb = v_2;
            }
            z.delete()?;
            continue 'loop1;
        }
        z.c = z.l - v_1;
        break 'loop1;
    }
    Ok(true)
}

fn r_fix_conflicts(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c - 3 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((2621472 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
    {
        return Ok(false);
    }
    let among_var = z.among_back(A_2);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.replace("aitė")?;
        }
        2 => {
            z.replace("uotė")?;
        }
        3 => {
            z.replace("ėjimas")?;
        }
        4 => {
            z.replace("esys")?;
        }
        5 => {
            z.replace("asys")?;
        }
        6 => {
            z.replace("avimas")?;
        }
        7 => {
            z.replace("ojimas")?;
        }
        8 => {
            z.replace("okatė")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_fix_chdz(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 141 && z.at(z.c - 1) != 190) {
        return Ok(false);
    }
    let among_var = z.among_back(A_3);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.replace("t")?;
        }
        2 => {
            z.replace("d")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_fix_gd(z: &mut Word) -> Stem {
    z.ket = z.c;
    if !z.ends("gd") {
        return Ok(false);
    }
    z.bra = z.c;
    z.replace("g")?;
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    l.i_p1 = z.l;
    {
        let v_1 = z.c;
        {
            let v_2 = z.c;
            'lab1: {
                if z.c == z.l || z.at(z.c) != b'a' {
                    z.c = v_2;
                    break 'lab1;
                }
                z.c += 1;
                if z.chars() <= 6 {
                    z.c = v_2;
                    break 'lab1;
                }
            }
        }
        'lab0: {
            {
                let ret = z.outside(G_V, 97, 371, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 371, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            l.i_p1 = z.c;
        }
        z.c = v_1;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        let v_3 = z.l - z.c;
        r_fix_conflicts(z)?;
        z.c = z.l - v_3;
    }
    {
        let v_4 = z.l - z.c;
        r_step1(z, l)?;
        z.c = z.l - v_4;
    }
    {
        let v_5 = z.l - z.c;
        r_fix_chdz(z)?;
        z.c = z.l - v_5;
    }
    {
        let v_6 = z.l - z.c;
        r_step2(z, l)?;
        z.c = z.l - v_6;
    }
    {
        let v_7 = z.l - z.c;
        r_fix_chdz(z)?;
        z.c = z.l - v_7;
    }
    {
        let v_8 = z.l - z.c;
        r_fix_gd(z)?;
        z.c = z.l - v_8;
    }
    z.c = z.lb;
    Ok(true)
}

//! The stemmer `polish`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("byście", 0, 1, 0),
    Among("bym", 0, 1, 0),
    Among("by", 0, 1, 0),
    Among("byśmy", 0, 1, 0),
    Among("byś", 0, 1, 0),
];
static A_1: &[Among] = &[
    Among("ąc", 0, 1, 0),
    Among("ając", -1, 1, 0),
    Among("sząc", -2, 2, 0),
    Among("sz", 0, 1, 0),
    Among("iejsz", -1, 1, 0),
];
static A_2: &[Among] = &[
    Among("a", 0, 1, 1),
    Among("ąca", -1, 1, 0),
    Among("ająca", -1, 1, 0),
    Among("sząca", -2, 2, 0),
    Among("ia", -4, 1, 1),
    Among("sza", -5, 1, 0),
    Among("iejsza", -1, 1, 0),
    Among("ała", -7, 1, 0),
    Among("iała", -1, 1, 0),
    Among("iła", -9, 1, 0),
    Among("ąc", 0, 1, 0),
    Among("ając", -1, 1, 0),
    Among("e", 0, 1, 1),
    Among("ące", -1, 1, 0),
    Among("ające", -1, 1, 0),
    Among("szące", -2, 2, 0),
    Among("ie", -4, 1, 1),
    Among("cie", -1, 1, 0),
    Among("acie", -1, 1, 0),
    Among("ecie", -2, 1, 0),
    Among("icie", -3, 1, 0),
    Among("ajcie", -4, 1, 0),
    Among("liście", -5, 4, 0),
    Among("aliście", -1, 1, 0),
    Among("ieliście", -2, 1, 0),
    Among("iliście", -3, 1, 0),
    Among("łyście", -9, 4, 0),
    Among("ałyście", -1, 1, 0),
    Among("iałyście", -1, 1, 0),
    Among("iłyście", -3, 1, 0),
    Among("sze", -18, 1, 0),
    Among("iejsze", -1, 1, 0),
    Among("ach", 0, 1, 1),
    Among("iach", -1, 1, 1),
    Among("ich", 0, 5, 0),
    Among("ych", 0, 5, 0),
    Among("i", 0, 1, 1),
    Among("ali", -1, 1, 0),
    Among("ieli", -2, 1, 0),
    Among("ili", -3, 1, 0),
    Among("ami", -4, 1, 1),
    Among("iami", -1, 1, 1),
    Among("imi", -6, 5, 0),
    Among("ymi", -7, 5, 0),
    Among("owi", -8, 1, 1),
    Among("iowi", -1, 1, 1),
    Among("aj", 0, 1, 0),
    Among("ej", 0, 5, 0),
    Among("iej", -1, 5, 0),
    Among("am", 0, 1, 0),
    Among("ałam", -1, 1, 0),
    Among("iałam", -1, 1, 0),
    Among("iłam", -3, 1, 0),
    Among("em", 0, 1, 1),
    Among("iem", -1, 1, 1),
    Among("ałem", -2, 1, 0),
    Among("iałem", -1, 1, 0),
    Among("iłem", -4, 1, 0),
    Among("im", 0, 5, 0),
    Among("om", 0, 1, 1),
    Among("iom", -1, 1, 1),
    Among("ym", 0, 5, 0),
    Among("o", 0, 1, 1),
    Among("ego", -1, 5, 0),
    Among("iego", -1, 5, 0),
    Among("ało", -3, 1, 0),
    Among("iało", -1, 1, 0),
    Among("iło", -5, 1, 0),
    Among("u", 0, 1, 1),
    Among("iu", -1, 1, 1),
    Among("emu", -2, 5, 0),
    Among("iemu", -1, 5, 0),
    Among("ów", 0, 1, 1),
    Among("y", 0, 5, 0),
    Among("amy", -1, 1, 0),
    Among("emy", -2, 1, 0),
    Among("imy", -3, 1, 0),
    Among("liśmy", -4, 4, 0),
    Among("aliśmy", -1, 1, 0),
    Among("ieliśmy", -2, 1, 0),
    Among("iliśmy", -3, 1, 0),
    Among("łyśmy", -8, 4, 0),
    Among("ałyśmy", -1, 1, 0),
    Among("iałyśmy", -1, 1, 0),
    Among("iłyśmy", -3, 1, 0),
    Among("ały", -12, 1, 0),
    Among("iały", -1, 1, 0),
    Among("iły", -14, 1, 0),
    Among("asz", 0, 1, 0),
    Among("esz", 0, 1, 0),
    Among("isz", 0, 1, 0),
    Among("ał", 0, 1, 0),
    Among("iał", -1, 1, 0),
    Among("ił", 0, 1, 0),
    Among("ą", 0, 1, 1),
    Among("ącą", -1, 1, 0),
    Among("ającą", -1, 1, 0),
    Among("szącą", -2, 2, 0),
    Among("ią", -4, 1, 1),
    Among("ają", -5, 1, 0),
    Among("szą", -6, 3, 0),
    Among("iejszą", -1, 1, 0),
    Among("ać", 0, 1, 0),
    Among("ieć", 0, 1, 0),
    Among("ić", 0, 1, 0),
    Among("ąć", 0, 1, 0),
    Among("aść", 0, 1, 0),
    Among("eść", 0, 1, 0),
    Among("ę", 0, 1, 0),
    Among("szę", -1, 2, 0),
    Among("łaś", 0, 4, 0),
    Among("ałaś", -1, 1, 0),
    Among("iałaś", -1, 1, 0),
    Among("iłaś", -3, 1, 0),
    Among("łeś", 0, 4, 0),
    Among("ałeś", -1, 1, 0),
    Among("iałeś", -1, 1, 0),
    Among("iłeś", -3, 1, 0),
];
static A_3: &[Among] =
    &[Among("ń", 0, 2, 0), Among("ć", 0, 1, 0), Among("ś", 0, 3, 0), Among("ź", 0, 4, 0)];
static G_V: &[u8] = &[17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 16, 0, 0, 1];

#[derive(Default)]
struct Local {
    i_p1: i32,
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    l.i_p1 = z.l;
    {
        let ret = z.outside(G_V, 97, 281, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    {
        let ret = z.inside(G_V, 97, 281, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    l.i_p1 = z.c;
    Ok(true)
}

fn r_r1(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p1 <= z.c)
}

fn r_remove_endings(z: &mut Word, l: &mut Local) -> Stem {
    {
        let v_1 = z.l - z.c;
        'lab0: {
            {
                if z.c < l.i_p1 {
                    break 'lab0;
                }
                let v_2 = z.lb;
                z.lb = l.i_p1;
                z.ket = z.c;
                if z.among_back(A_0) == 0 {
                    z.lb = v_2;
                    break 'lab0;
                }
                z.bra = z.c;
                z.lb = v_2;
            }
            z.delete()?;
        }
        z.c = z.l - v_1;
    }
    z.ket = z.c;
    let mut among_var = z.among_back_if(A_2, &mut |z, _| r_r1(z, l));
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => {
            z.replace("s")?;
        }
        3 => 'once2: {
            let v_3 = z.l - z.c;
            'lab1: {
                {
                    let v_4 = z.l - z.c;
                    if !r_r1(z, l)? {
                        break 'lab1;
                    }
                    z.c = z.l - v_4;
                    z.delete()?;
                }
                break 'once2;
            }
            z.c = z.l - v_3;
            z.replace("s")?;
        }
        4 => {
            z.replace("ł")?;
        }
        5 => {
            z.delete()?;
            {
                let v_5 = z.l - z.c;
                z.ket = z.c;
                'lab2: {
                    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 99 && z.at(z.c - 1) != 122) {
                        z.c = z.l - v_5;
                        break 'lab2;
                    }
                    among_var = z.among_back(A_1);
                    if among_var == 0 {
                        z.c = z.l - v_5;
                        break 'lab2;
                    }
                    z.bra = z.c;
                    match among_var {
                        1 => {
                            z.delete()?;
                        }
                        2 => {
                            z.replace("s")?;
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
    Ok(true)
}

fn r_normalize_consonant(z: &mut Word) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_3);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    'lab0: {
        if z.c > z.lb {
            break 'lab0;
        }
        return Ok(false);
    }
    match among_var {
        1 => {
            z.replace("c")?;
        }
        2 => {
            z.replace("n")?;
        }
        3 => {
            z.replace("s")?;
        }
        4 => {
            z.replace("z")?;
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
        r_mark_regions(z, l)?;
        z.c = v_1;
    }
    'once1: {
        let v_2 = z.c;
        'lab0: {
            {
                let ret = z.skip(2);
                if ret < 0 {
                    break 'lab0;
                }
                z.c = ret;
            }
            z.lb = z.c;
            z.c = z.l;
            if !r_remove_endings(z, l)? {
                break 'lab0;
            }
            z.c = z.lb;
            break 'once1;
        }
        z.c = v_2;
        z.lb = z.c;
        z.c = z.l;
        if !r_normalize_consonant(z)? {
            return Ok(false);
        }
        z.c = z.lb;
    }
    Ok(true)
}

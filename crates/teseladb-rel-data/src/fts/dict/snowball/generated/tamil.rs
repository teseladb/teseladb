//! The stemmer `tamil`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("வ\u{bc1}", 0, 3, 0),
    Among("வ\u{bc2}", 0, 4, 0),
    Among("வ\u{bca}", 0, 2, 0),
    Among("வ\u{bcb}", 0, 1, 0),
];
static A_1: &[Among] = &[
    Among("க", 0, -1, 0),
    Among("ங", 0, -1, 0),
    Among("ச", 0, -1, 0),
    Among("ஞ", 0, -1, 0),
    Among("த", 0, -1, 0),
    Among("ந", 0, -1, 0),
    Among("ப", 0, -1, 0),
    Among("ம", 0, -1, 0),
    Among("ய", 0, -1, 0),
    Among("வ", 0, -1, 0),
];
static A_2: &[Among] =
    &[Among("\u{bc0}", 0, -1, 0), Among("\u{bc8}", 0, -1, 0), Among("\u{bbf}", 0, -1, 0)];
static A_3: &[Among] = &[
    Among("\u{bc0}", 0, -1, 0),
    Among("\u{bc1}", 0, -1, 0),
    Among("\u{bc2}", 0, -1, 0),
    Among("\u{bc6}", 0, -1, 0),
    Among("\u{bc7}", 0, -1, 0),
    Among("\u{bc8}", 0, -1, 0),
    Among("\u{bbe}", 0, -1, 0),
    Among("\u{bbf}", 0, -1, 0),
];
static A_4: &[Among] =
    &[Among("", 0, 2, 0), Among("\u{bc8}", -1, 1, 0), Among("\u{bcd}", -2, 1, 0)];
static A_5: &[Among] = &[
    Among("ன\u{bc1}", 0, 8, 0),
    Among("\u{bc1}க\u{bcd}", 0, 7, 0),
    Among("\u{bc1}க\u{bcd}க\u{bcd}", 0, 7, 0),
    Among("ட\u{bcd}க\u{bcd}", 0, 3, 0),
    Among("ற\u{bcd}க\u{bcd}", 0, 4, 0),
    Among("ங\u{bcd}", 0, 9, 0),
    Among("ட\u{bcd}ட\u{bcd}", 0, 5, 0),
    Among("த\u{bcd}த\u{bcd}", 0, 6, 0),
    Among("ந\u{bcd}த\u{bcd}", 0, 1, 0),
    Among("ந\u{bcd}", 0, 1, 0),
    Among("ட\u{bcd}ப\u{bcd}", 0, 3, 0),
    Among("ய\u{bcd}", 0, 2, 0),
    Among("ன\u{bcd}ற\u{bcd}", 0, 4, 0),
    Among("வ\u{bcd}", 0, 1, 0),
    Among("ந\u{bcd}த", 0, 1, 0),
    Among("ய", 0, 1, 0),
    Among("வ", 0, 1, 0),
];
static A_6: &[Among] = &[
    Among("க", 0, -1, 0),
    Among("ச", 0, -1, 0),
    Among("ட", 0, -1, 0),
    Among("த", 0, -1, 0),
    Among("ப", 0, -1, 0),
    Among("ற", 0, -1, 0),
];
static A_7: &[Among] = &[
    Among("க", 0, -1, 0),
    Among("ச", 0, -1, 0),
    Among("ட", 0, -1, 0),
    Among("த", 0, -1, 0),
    Among("ப", 0, -1, 0),
    Among("ற", 0, -1, 0),
];
static A_8: &[Among] = &[
    Among("ஞ", 0, -1, 0),
    Among("ண", 0, -1, 0),
    Among("ந", 0, -1, 0),
    Among("ன", 0, -1, 0),
    Among("ம", 0, -1, 0),
    Among("ய", 0, -1, 0),
    Among("ர", 0, -1, 0),
    Among("ல", 0, -1, 0),
    Among("ள", 0, -1, 0),
    Among("ழ", 0, -1, 0),
    Among("வ", 0, -1, 0),
];
static A_9: &[Among] = &[
    Among("\u{bc0}", 0, -1, 0),
    Among("\u{bc1}", 0, -1, 0),
    Among("\u{bc2}", 0, -1, 0),
    Among("\u{bc6}", 0, -1, 0),
    Among("\u{bc7}", 0, -1, 0),
    Among("\u{bc8}", 0, -1, 0),
    Among("\u{bcd}", 0, -1, 0),
    Among("\u{bbe}", 0, -1, 0),
    Among("\u{bbf}", 0, -1, 0),
];
static A_10: &[Among] = &[Among("அ", 0, -1, 0), Among("இ", 0, -1, 0), Among("உ", 0, -1, 0)];
static A_11: &[Among] = &[
    Among("க", 0, -1, 0),
    Among("ங", 0, -1, 0),
    Among("ச", 0, -1, 0),
    Among("ஞ", 0, -1, 0),
    Among("த", 0, -1, 0),
    Among("ந", 0, -1, 0),
    Among("ப", 0, -1, 0),
    Among("ம", 0, -1, 0),
    Among("ய", 0, -1, 0),
    Among("வ", 0, -1, 0),
];
static A_12: &[Among] = &[
    Among("க", 0, -1, 0),
    Among("ச", 0, -1, 0),
    Among("ட", 0, -1, 0),
    Among("த", 0, -1, 0),
    Among("ப", 0, -1, 0),
    Among("ற", 0, -1, 0),
];
static A_13: &[Among] = &[
    Among("கள\u{bcd}", 0, 4, 0),
    Among("\u{bc1}ங\u{bcd}கள\u{bcd}", -1, 1, 0),
    Among("ட\u{bcd}கள\u{bcd}", -2, 3, 0),
    Among("ற\u{bcd}கள\u{bcd}", -3, 2, 0),
];
static A_14: &[Among] =
    &[Among("\u{bc7}", 0, -1, 0), Among("\u{bcb}", 0, -1, 0), Among("\u{bbe}", 0, -1, 0)];
static A_15: &[Among] = &[Among("ப\u{bbf}", 0, -1, 0), Among("வ\u{bbf}", 0, -1, 0)];
static A_16: &[Among] = &[
    Among("\u{bc0}", 0, -1, 0),
    Among("\u{bc1}", 0, -1, 0),
    Among("\u{bc2}", 0, -1, 0),
    Among("\u{bc6}", 0, -1, 0),
    Among("\u{bc7}", 0, -1, 0),
    Among("\u{bc8}", 0, -1, 0),
    Among("\u{bbe}", 0, -1, 0),
    Among("\u{bbf}", 0, -1, 0),
];
static A_17: &[Among] = &[
    Among("பட\u{bcd}ட\u{bc1}", 0, 3, 0),
    Among("வ\u{bbf}ட\u{bcd}ட\u{bc1}", 0, 3, 0),
    Among("பட\u{bc1}", 0, 3, 0),
    Among("வ\u{bbf}ட\u{bc1}", 0, 3, 0),
    Among("பட\u{bcd}டத\u{bc1}", 0, 3, 0),
    Among("\u{bc6}ன\u{bcd}ற\u{bc1}", 0, 1, 0),
    Among("\u{bc1}ட\u{bc8}", 0, 1, 0),
    Among("\u{bbf}ல\u{bcd}ல\u{bc8}", 0, 1, 0),
    Among("\u{bc1}டன\u{bcd}", 0, 1, 0),
    Among("\u{bc6}ன\u{bc1}ம\u{bcd}", 0, 1, 0),
    Among("\u{bbf}டம\u{bcd}", 0, 1, 0),
    Among("\u{bc6}ல\u{bcd}ல\u{bbe}ம\u{bcd}", 0, 3, 0),
    Among("பட\u{bcd}ட", 0, 3, 0),
    Among("பட\u{bcd}டண", 0, 3, 0),
    Among("\u{bc6}ன", 0, 1, 0),
    Among("த\u{bbe}ன", 0, 3, 0),
    Among("பட\u{bbf}த\u{bbe}ன", -1, 3, 0),
    Among("\u{bc1}ட\u{bc8}ய", 0, 1, 0),
    Among("\u{bbe}க\u{bbf}ய", 0, 1, 0),
    Among("க\u{bc1}ர\u{bbf}ய", 0, 3, 0),
    Among("ல\u{bcd}ல", 0, 2, 0),
    Among("\u{bc1}ள\u{bcd}ள", 0, 1, 0),
    Among("\u{bbe}க\u{bbf}", 0, 1, 0),
    Among("பட\u{bbf}", 0, 3, 0),
    Among("\u{bbf}ன\u{bcd}ற\u{bbf}", 0, 1, 0),
    Among("பற\u{bcd}ற\u{bbf}", 0, 3, 0),
];
static A_18: &[Among] = &[
    Among("\u{bc0}", 0, -1, 0),
    Among("\u{bc1}", 0, -1, 0),
    Among("\u{bc2}", 0, -1, 0),
    Among("\u{bc6}", 0, -1, 0),
    Among("\u{bc7}", 0, -1, 0),
    Among("\u{bc8}", 0, -1, 0),
    Among("\u{bbe}", 0, -1, 0),
    Among("\u{bbf}", 0, -1, 0),
];
static A_19: &[Among] = &[
    Among("\u{bc0}", 0, -1, 0),
    Among("\u{bc1}", 0, -1, 0),
    Among("\u{bc2}", 0, -1, 0),
    Among("\u{bc6}", 0, -1, 0),
    Among("\u{bc7}", 0, -1, 0),
    Among("\u{bc8}", 0, -1, 0),
    Among("\u{bbe}", 0, -1, 0),
    Among("\u{bbf}", 0, -1, 0),
];
static A_20: &[Among] = &[
    Among("\u{bc0}", 0, 7, 0),
    Among("\u{bca}ட\u{bc1}", 0, 2, 0),
    Among("\u{bcb}ட\u{bc1}", 0, 2, 0),
    Among("த\u{bc1}", 0, 6, 0),
    Among("\u{bbf}ர\u{bc1}ந\u{bcd}த\u{bc1}", -1, 2, 0),
    Among("\u{bbf}ன\u{bcd}ற\u{bc1}", 0, 2, 0),
    Among("\u{bc1}ட\u{bc8}", 0, 2, 0),
    Among("ன\u{bc8}", 0, 1, 0),
    Among("கண\u{bcd}", 0, 1, 0),
    Among("ம\u{bc1}ன\u{bcd}", 0, 1, 0),
    Among("\u{bbf}ன\u{bcd}", 0, 3, 0),
    Among("\u{bbf}டம\u{bcd}", 0, 4, 0),
    Among("ம\u{bc7}ற\u{bcd}", 0, 1, 0),
    Among("\u{bbf}ற\u{bcd}", 0, 2, 0),
    Among("ல\u{bcd}", 0, 5, 0),
    Among("ம\u{bc7}ல\u{bcd}", -1, 1, 0),
    Among("\u{bbe}மல\u{bcd}", -2, 2, 0),
    Among("\u{bbe}ல\u{bcd}", -3, 2, 0),
    Among("\u{bbf}ல\u{bcd}", -4, 2, 0),
    Among("\u{bc1}ள\u{bcd}", 0, 2, 0),
    Among("க\u{bc0}ழ\u{bcd}", 0, 1, 0),
    Among("வ\u{bbf}ட", 0, 2, 0),
];
static A_21: &[Among] = &[
    Among("க", 0, -1, 0),
    Among("ச", 0, -1, 0),
    Among("ட", 0, -1, 0),
    Among("த", 0, -1, 0),
    Among("ப", 0, -1, 0),
    Among("ற", 0, -1, 0),
];
static A_22: &[Among] = &[
    Among("க", 0, -1, 0),
    Among("ச", 0, -1, 0),
    Among("ட", 0, -1, 0),
    Among("த", 0, -1, 0),
    Among("ப", 0, -1, 0),
    Among("ற", 0, -1, 0),
];
static A_23: &[Among] = &[
    Among("அ", 0, -1, 0),
    Among("ஆ", 0, -1, 0),
    Among("இ", 0, -1, 0),
    Among("ஈ", 0, -1, 0),
    Among("உ", 0, -1, 0),
    Among("ஊ", 0, -1, 0),
    Among("எ", 0, -1, 0),
    Among("ஏ", 0, -1, 0),
    Among("ஐ", 0, -1, 0),
    Among("ஒ", 0, -1, 0),
    Among("ஓ", 0, -1, 0),
    Among("ஔ", 0, -1, 0),
];
static A_24: &[Among] = &[
    Among("\u{bc0}", 0, -1, 0),
    Among("\u{bc1}", 0, -1, 0),
    Among("\u{bc2}", 0, -1, 0),
    Among("\u{bc6}", 0, -1, 0),
    Among("\u{bc7}", 0, -1, 0),
    Among("\u{bc8}", 0, -1, 0),
    Among("\u{bbe}", 0, -1, 0),
    Among("\u{bbf}", 0, -1, 0),
];
static A_25: &[Among] = &[
    Among("க\u{bc1}", 0, 6, 0),
    Among("பட\u{bc1}", 0, 1, 0),
    Among("த\u{bc1}", 0, 3, 0),
    Among("\u{bbf}ற\u{bcd}ற\u{bc1}", 0, 1, 0),
    Among("ன\u{bc8}", 0, 1, 0),
    Among("வ\u{bc8}", 0, 1, 0),
    Among("ன\u{bc6}ன\u{bcd}", 0, 1, 0),
    Among("\u{bc7}ன\u{bcd}", 0, 5, 0),
    Among("னன\u{bcd}", 0, 1, 0),
    Among("பன\u{bcd}", 0, 1, 0),
    Among("வன\u{bcd}", 0, 2, 0),
    Among("\u{bbe}ன\u{bcd}", 0, 4, 0),
    Among("ன\u{bbe}ன\u{bcd}", -1, 1, 0),
    Among("ம\u{bbf}ன\u{bcd}", 0, 1, 0),
    Among("க\u{bc1}ம\u{bcd}", 0, 1, 0),
    Among("ட\u{bc1}ம\u{bcd}", 0, 5, 0),
    Among("த\u{bc1}ம\u{bcd}", 0, 1, 0),
    Among("ற\u{bc1}ம\u{bcd}", 0, 1, 0),
    Among("\u{bc6}ம\u{bcd}", 0, 5, 0),
    Among("\u{bc7}ம\u{bcd}", 0, 5, 0),
    Among("\u{bcb}ம\u{bcd}", 0, 5, 0),
    Among("னம\u{bcd}", 0, 1, 0),
    Among("பம\u{bcd}", 0, 1, 0),
    Among("\u{bbe}ம\u{bcd}", 0, 5, 0),
    Among("\u{bbe}ய\u{bcd}", 0, 5, 0),
    Among("\u{bc0}ர\u{bcd}", 0, 5, 0),
    Among("னர\u{bcd}", 0, 1, 0),
    Among("பர\u{bcd}", 0, 1, 0),
    Among("\u{bc0}யர\u{bcd}", 0, 5, 0),
    Among("வர\u{bcd}", 0, 1, 0),
    Among("\u{bbe}ர\u{bcd}", 0, 5, 0),
    Among("ன\u{bbe}ர\u{bcd}", -1, 1, 0),
    Among("ம\u{bbe}ர\u{bcd}", -2, 1, 0),
    Among("க\u{bca}ண\u{bcd}ட\u{bbf}ர\u{bcd}", 0, 1, 0),
    Among("ன\u{bbf}ர\u{bcd}", 0, 5, 0),
    Among("னள\u{bcd}", 0, 1, 0),
    Among("பள\u{bcd}", 0, 1, 0),
    Among("வள\u{bcd}", 0, 1, 0),
    Among("\u{bbe}ள\u{bcd}", 0, 5, 0),
    Among("ன\u{bbe}ள\u{bcd}", -1, 1, 0),
    Among("க", 0, 1, 0),
    Among("த", 0, 1, 0),
    Among("ன", 0, 1, 0),
    Among("ப", 0, 1, 0),
    Among("ய", 0, 1, 0),
    Among("\u{bbe}", 0, 5, 0),
];
static A_26: &[Among] = &[
    Among("க\u{bbf}ன\u{bcd}ற\u{bcd}", 0, -1, 0),
    Among("\u{bbe}ந\u{bbf}ன\u{bcd}ற\u{bcd}", 0, -1, 0),
    Among("க\u{bbf}ற\u{bcd}", 0, -1, 0),
    Among("க\u{bbf}ன\u{bcd}ற", 0, -1, 0),
    Among("\u{bbe}ந\u{bbf}ன\u{bcd}ற", 0, -1, 0),
    Among("க\u{bbf}ற", 0, -1, 0),
];

#[derive(Default)]
struct Local {
    b_found_vetrumai_urupu: bool,
}

fn r_has_min_length(z: &mut Word) -> Stem {
    Ok(z.chars() > 4)
}

fn r_fix_va_start(z: &mut Word) -> Stem {
    z.bra = z.c;
    if z.c + 5 >= z.l || z.at(z.c + 5) >> 5 != 4 || ((3078 >> (z.at(z.c + 5) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among(A_0);
    if among_var == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    match among_var {
        1 => {
            z.replace("ஓ")?;
        }
        2 => {
            z.replace("ஒ")?;
        }
        3 => {
            z.replace("உ")?;
        }
        4 => {
            z.replace("ஊ")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_fix_endings(z: &mut Word, l: &mut Local) -> Stem {
    {
        let v_1 = z.c;
        'loop1: loop {
            let v_2 = z.c;
            'lab1: {
                if !r_fix_ending(z, l)? {
                    break 'lab1;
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

fn r_remove_question_prefixes(z: &mut Word) -> Stem {
    z.bra = z.c;
    if !z.starts("எ") {
        return Ok(false);
    }
    if z.among(A_1) == 0 {
        return Ok(false);
    }
    if !z.starts("\u{bcd}") {
        return Ok(false);
    }
    z.ket = z.c;
    z.delete()?;
    {
        let v_1 = z.c;
        r_fix_va_start(z)?;
        z.c = v_1;
    }
    Ok(true)
}

fn r_fix_ending(z: &mut Word, l: &mut Local) -> Stem {
    let mut among_var;
    if z.chars() <= 3 {
        return Ok(false);
    }
    z.lb = z.c;
    z.c = z.l;
    'once1: {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        among_var = z.among_back(A_5);
        'lab0: {
            if among_var == 0 {
                break 'lab0;
            }
            z.bra = z.c;
            match among_var {
                1 => {
                    z.delete()?;
                }
                2 => {
                    {
                        let v_2 = z.l - z.c;
                        if z.among_back(A_2) == 0 {
                            break 'lab0;
                        }
                        z.c = z.l - v_2;
                    }
                    z.delete()?;
                }
                3 => {
                    z.replace("ள\u{bcd}")?;
                }
                4 => {
                    z.replace("ல\u{bcd}")?;
                }
                5 => {
                    z.replace("ட\u{bc1}")?;
                }
                6 => {
                    if !l.b_found_vetrumai_urupu {
                        break 'lab0;
                    }
                    {
                        let v_3 = z.l - z.c;
                        'lab1: {
                            if !z.ends("\u{bc8}") {
                                break 'lab1;
                            }
                            break 'lab0;
                        }
                        z.c = z.l - v_3;
                    }
                    z.replace("ம\u{bcd}")?;
                }
                7 => {
                    z.replace("\u{bcd}")?;
                }
                8 => {
                    {
                        let v_4 = z.l - z.c;
                        'lab2: {
                            if z.among_back(A_3) == 0 {
                                break 'lab2;
                            }
                            break 'lab0;
                        }
                        z.c = z.l - v_4;
                    }
                    z.delete()?;
                }
                9 => {
                    if z.c - 2 <= z.lb || (z.at(z.c - 1) != 136 && z.at(z.c - 1) != 141) {
                        among_var = 2;
                    } else {
                        among_var = z.among_back(A_4);
                    }
                    match among_var {
                        1 => {
                            z.delete()?;
                        }
                        2 => {
                            z.replace("ம\u{bcd}")?;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        if !z.ends("\u{bcd}") {
            return Ok(false);
        }
        'once4: {
            let v_5 = z.l - z.c;
            'lab3: {
                if z.among_back(A_6) == 0 {
                    break 'lab3;
                }
                {
                    let v_6 = z.l - z.c;
                    'lab4: {
                        if !z.ends("\u{bcd}") {
                            z.c = z.l - v_6;
                            break 'lab4;
                        }
                        if z.among_back(A_7) == 0 {
                            z.c = z.l - v_6;
                            break 'lab4;
                        }
                    }
                }
                z.bra = z.c;
                z.delete()?;
                break 'once4;
            }
            z.c = z.l - v_5;
            'lab5: {
                if z.among_back(A_8) == 0 {
                    break 'lab5;
                }
                z.bra = z.c;
                if !z.ends("\u{bcd}") {
                    break 'lab5;
                }
                z.delete()?;
                break 'once4;
            }
            z.c = z.l - v_5;
            {
                let v_7 = z.l - z.c;
                if z.among_back(A_9) == 0 {
                    return Ok(false);
                }
                z.c = z.l - v_7;
            }
            z.bra = z.c;
            z.delete()?;
        }
    }
    z.c = z.lb;
    Ok(true)
}

fn r_remove_pronoun_prefixes(z: &mut Word) -> Stem {
    z.bra = z.c;
    if z.c + 2 >= z.l || z.at(z.c + 2) >> 5 != 4 || ((672 >> (z.at(z.c + 2) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    if z.among(A_10) == 0 {
        return Ok(false);
    }
    if z.among(A_11) == 0 {
        return Ok(false);
    }
    if !z.starts("\u{bcd}") {
        return Ok(false);
    }
    z.ket = z.c;
    z.delete()?;
    {
        let v_1 = z.c;
        r_fix_va_start(z)?;
        z.c = v_1;
    }
    Ok(true)
}

fn r_remove_plural_suffix(z: &mut Word) -> Stem {
    z.lb = z.c;
    z.c = z.l;
    z.ket = z.c;
    if z.c - 8 <= z.lb || z.at(z.c - 1) != 141 {
        return Ok(false);
    }
    let among_var = z.among_back(A_13);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => 'once2: {
            let v_1 = z.l - z.c;
            'lab0: {
                if z.among_back(A_12) == 0 {
                    break 'lab0;
                }
                z.replace("\u{bc1}ங\u{bcd}")?;
                break 'once2;
            }
            z.c = z.l - v_1;
            z.replace("\u{bcd}")?;
        }
        2 => {
            z.replace("ல\u{bcd}")?;
        }
        3 => {
            z.replace("ள\u{bcd}")?;
        }
        4 => {
            z.delete()?;
        }
        _ => {}
    }
    z.c = z.lb;
    Ok(true)
}

fn r_remove_question_suffixes(z: &mut Word, l: &mut Local) -> Stem {
    if !r_has_min_length(z)? {
        return Ok(false);
    }
    z.lb = z.c;
    z.c = z.l;
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if z.among_back(A_14) == 0 {
                break 'lab0;
            }
            z.bra = z.c;
            z.replace("\u{bcd}")?;
        }
        z.c = z.l - v_1;
    }
    z.c = z.lb;
    r_fix_endings(z, l)?;
    Ok(true)
}

fn r_remove_command_suffixes(z: &mut Word) -> Stem {
    if !r_has_min_length(z)? {
        return Ok(false);
    }
    z.lb = z.c;
    z.c = z.l;
    z.ket = z.c;
    if z.c - 5 <= z.lb || z.at(z.c - 1) != 191 {
        return Ok(false);
    }
    if z.among_back(A_15) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    z.c = z.lb;
    Ok(true)
}

fn r_remove_um(z: &mut Word, l: &mut Local) -> Stem {
    if !r_has_min_length(z)? {
        return Ok(false);
    }
    z.lb = z.c;
    z.c = z.l;
    z.ket = z.c;
    if !z.ends("\u{bc1}ம\u{bcd}") {
        return Ok(false);
    }
    z.bra = z.c;
    z.replace("\u{bcd}")?;
    z.c = z.lb;
    {
        let v_1 = z.c;
        r_fix_ending(z, l)?;
        z.c = v_1;
    }
    Ok(true)
}

fn r_remove_common_word_endings(z: &mut Word, l: &mut Local) -> Stem {
    if !r_has_min_length(z)? {
        return Ok(false);
    }
    z.lb = z.c;
    z.c = z.l;
    z.ket = z.c;
    let among_var = z.among_back(A_17);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.replace("\u{bcd}")?;
        }
        2 => {
            {
                let v_1 = z.l - z.c;
                'lab0: {
                    if z.among_back(A_16) == 0 {
                        break 'lab0;
                    }
                    return Ok(false);
                }
                z.c = z.l - v_1;
            }
            z.replace("\u{bcd}")?;
        }
        3 => {
            z.delete()?;
        }
        _ => {}
    }
    z.c = z.lb;
    r_fix_endings(z, l)?;
    Ok(true)
}

fn r_remove_vetrumai_urupukal(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    l.b_found_vetrumai_urupu = false;
    if !r_has_min_length(z)? {
        return Ok(false);
    }
    z.lb = z.c;
    z.c = z.l;
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            {
                let v_2 = z.l - z.c;
                z.ket = z.c;
                if z.c - 2 <= z.lb
                    || z.at(z.c - 1) >> 5 != 4
                    || ((-2147475197 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                {
                    break 'lab0;
                }
                among_var = z.among_back(A_20);
                if among_var == 0 {
                    break 'lab0;
                }
                z.bra = z.c;
                match among_var {
                    1 => {
                        z.delete()?;
                    }
                    2 => {
                        z.replace("\u{bcd}")?;
                    }
                    3 => {
                        {
                            let v_3 = z.l - z.c;
                            'lab1: {
                                if !z.ends("ம") {
                                    break 'lab1;
                                }
                                break 'lab0;
                            }
                            z.c = z.l - v_3;
                        }
                        z.replace("\u{bcd}")?;
                    }
                    4 => {
                        if z.chars() < 7 {
                            break 'lab0;
                        }
                        z.replace("\u{bcd}")?;
                    }
                    5 => {
                        {
                            let v_4 = z.l - z.c;
                            'lab2: {
                                if z.among_back(A_18) == 0 {
                                    break 'lab2;
                                }
                                break 'lab0;
                            }
                            z.c = z.l - v_4;
                        }
                        z.replace("\u{bcd}")?;
                    }
                    6 => {
                        {
                            let v_5 = z.l - z.c;
                            'lab3: {
                                if z.among_back(A_19) == 0 {
                                    break 'lab3;
                                }
                                break 'lab0;
                            }
                            z.c = z.l - v_5;
                        }
                        z.delete()?;
                    }
                    7 => {
                        z.replace("\u{bbf}")?;
                    }
                    _ => {}
                }
                z.c = z.l - v_2;
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        {
            let v_6 = z.l - z.c;
            z.ket = z.c;
            if !z.ends("\u{bc8}") {
                return Ok(false);
            }
            'once3: {
                let v_7 = z.l - z.c;
                'lab4: {
                    {
                        let v_8 = z.l - z.c;
                        'lab5: {
                            if z.among_back(A_21) == 0 {
                                break 'lab5;
                            }
                            break 'lab4;
                        }
                        z.c = z.l - v_8;
                    }
                    break 'once3;
                }
                z.c = z.l - v_7;
                {
                    let v_9 = z.l - z.c;
                    if z.among_back(A_22) == 0 {
                        return Ok(false);
                    }
                    if !z.ends("\u{bcd}") {
                        return Ok(false);
                    }
                    z.c = z.l - v_9;
                }
            }
            z.bra = z.c;
            z.replace("\u{bcd}")?;
            z.c = z.l - v_6;
        }
    }
    l.b_found_vetrumai_urupu = true;
    {
        let v_10 = z.l - z.c;
        z.ket = z.c;
        'lab6: {
            if !z.ends("\u{bbf}ன\u{bcd}") {
                break 'lab6;
            }
            z.bra = z.c;
            z.replace("\u{bcd}")?;
        }
        z.c = z.l - v_10;
    }
    z.c = z.lb;
    r_fix_endings(z, l)?;
    Ok(true)
}

fn r_remove_tense_suffixes(z: &mut Word, l: &mut Local) -> Stem {
    'loop1: loop {
        let v_1 = z.c;
        'lab0: {
            if !r_remove_tense_suffix(z, l)? {
                break 'lab0;
            }
            continue 'loop1;
        }
        z.c = v_1;
        break 'loop1;
    }
    Ok(true)
}

fn r_remove_tense_suffix(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    let mut b_found_a_match = false;
    if !r_has_min_length(z)? {
        return Ok(false);
    }
    z.lb = z.c;
    z.c = z.l;
    {
        let v_1 = z.l - z.c;
        'lab0: {
            {
                let v_2 = z.l - z.c;
                z.ket = z.c;
                among_var = z.among_back(A_25);
                if among_var == 0 {
                    break 'lab0;
                }
                z.bra = z.c;
                match among_var {
                    1 => {
                        z.delete()?;
                    }
                    2 => {
                        {
                            let v_3 = z.l - z.c;
                            'lab1: {
                                if z.c - 2 <= z.lb
                                    || z.at(z.c - 1) >> 5 != 4
                                    || ((1951712 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
                                {
                                    break 'lab1;
                                }
                                if z.among_back(A_23) == 0 {
                                    break 'lab1;
                                }
                                break 'lab0;
                            }
                            z.c = z.l - v_3;
                        }
                        z.delete()?;
                    }
                    3 => {
                        {
                            let v_4 = z.l - z.c;
                            'lab2: {
                                if z.among_back(A_24) == 0 {
                                    break 'lab2;
                                }
                                break 'lab0;
                            }
                            z.c = z.l - v_4;
                        }
                        z.delete()?;
                    }
                    4 => {
                        {
                            let v_5 = z.l - z.c;
                            'lab3: {
                                if !z.ends("ச") {
                                    break 'lab3;
                                }
                                break 'lab0;
                            }
                            z.c = z.l - v_5;
                        }
                        z.replace("\u{bcd}")?;
                    }
                    5 => {
                        z.replace("\u{bcd}")?;
                    }
                    6 => {
                        {
                            let v_6 = z.l - z.c;
                            if !z.ends("\u{bcd}") {
                                break 'lab0;
                            }
                            z.c = z.l - v_6;
                        }
                        z.delete()?;
                    }
                    _ => {}
                }
                b_found_a_match = true;
                z.c = z.l - v_2;
            }
        }
        z.c = z.l - v_1;
    }
    {
        let v_7 = z.l - z.c;
        z.ket = z.c;
        'lab4: {
            if z.c - 8 <= z.lb || (z.at(z.c - 1) != 141 && z.at(z.c - 1) != 177) {
                break 'lab4;
            }
            if z.among_back(A_26) == 0 {
                break 'lab4;
            }
            z.bra = z.c;
            z.delete()?;
            b_found_a_match = true;
        }
        z.c = z.l - v_7;
    }
    z.c = z.lb;
    r_fix_endings(z, l)?;
    Ok(b_found_a_match)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    l.b_found_vetrumai_urupu = false;
    {
        let v_1 = z.c;
        r_fix_ending(z, l)?;
        z.c = v_1;
    }
    if !r_has_min_length(z)? {
        return Ok(false);
    }
    {
        let v_2 = z.c;
        r_remove_question_prefixes(z)?;
        z.c = v_2;
    }
    {
        let v_3 = z.c;
        r_remove_pronoun_prefixes(z)?;
        z.c = v_3;
    }
    {
        let v_4 = z.c;
        r_remove_question_suffixes(z, l)?;
        z.c = v_4;
    }
    {
        let v_5 = z.c;
        r_remove_um(z, l)?;
        z.c = v_5;
    }
    {
        let v_6 = z.c;
        r_remove_common_word_endings(z, l)?;
        z.c = v_6;
    }
    {
        let v_7 = z.c;
        r_remove_vetrumai_urupukal(z, l)?;
        z.c = v_7;
    }
    {
        let v_8 = z.c;
        r_remove_plural_suffix(z)?;
        z.c = v_8;
    }
    {
        let v_9 = z.c;
        r_remove_command_suffixes(z)?;
        z.c = v_9;
    }
    {
        let v_10 = z.c;
        r_remove_tense_suffixes(z, l)?;
        z.c = v_10;
    }
    Ok(true)
}

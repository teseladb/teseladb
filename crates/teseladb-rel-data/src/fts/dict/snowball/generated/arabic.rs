//! The stemmer `arabic`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("\u{640}", 0, 1, 0),
    Among("\u{64b}", 0, 1, 0),
    Among("\u{64c}", 0, 1, 0),
    Among("\u{64d}", 0, 1, 0),
    Among("\u{64e}", 0, 1, 0),
    Among("\u{64f}", 0, 1, 0),
    Among("\u{650}", 0, 1, 0),
    Among("\u{651}", 0, 1, 0),
    Among("\u{652}", 0, 1, 0),
    Among("\u{660}", 0, 2, 0),
    Among("\u{661}", 0, 3, 0),
    Among("\u{662}", 0, 4, 0),
    Among("\u{663}", 0, 5, 0),
    Among("\u{664}", 0, 6, 0),
    Among("\u{665}", 0, 7, 0),
    Among("\u{666}", 0, 8, 0),
    Among("\u{667}", 0, 9, 0),
    Among("\u{668}", 0, 10, 0),
    Among("\u{669}", 0, 11, 0),
    Among("\u{fe80}", 0, 12, 0),
    Among("\u{fe81}", 0, 16, 0),
    Among("\u{fe82}", 0, 16, 0),
    Among("\u{fe83}", 0, 13, 0),
    Among("\u{fe84}", 0, 13, 0),
    Among("\u{fe85}", 0, 17, 0),
    Among("\u{fe86}", 0, 17, 0),
    Among("\u{fe87}", 0, 14, 0),
    Among("\u{fe88}", 0, 14, 0),
    Among("\u{fe89}", 0, 15, 0),
    Among("\u{fe8a}", 0, 15, 0),
    Among("\u{fe8b}", 0, 15, 0),
    Among("\u{fe8c}", 0, 15, 0),
    Among("\u{fe8d}", 0, 18, 0),
    Among("\u{fe8e}", 0, 18, 0),
    Among("\u{fe8f}", 0, 19, 0),
    Among("\u{fe90}", 0, 19, 0),
    Among("\u{fe91}", 0, 19, 0),
    Among("\u{fe92}", 0, 19, 0),
    Among("\u{fe93}", 0, 20, 0),
    Among("\u{fe94}", 0, 20, 0),
    Among("\u{fe95}", 0, 21, 0),
    Among("\u{fe96}", 0, 21, 0),
    Among("\u{fe97}", 0, 21, 0),
    Among("\u{fe98}", 0, 21, 0),
    Among("\u{fe99}", 0, 22, 0),
    Among("\u{fe9a}", 0, 22, 0),
    Among("\u{fe9b}", 0, 22, 0),
    Among("\u{fe9c}", 0, 22, 0),
    Among("\u{fe9d}", 0, 23, 0),
    Among("\u{fe9e}", 0, 23, 0),
    Among("\u{fe9f}", 0, 23, 0),
    Among("\u{fea0}", 0, 23, 0),
    Among("\u{fea1}", 0, 24, 0),
    Among("\u{fea2}", 0, 24, 0),
    Among("\u{fea3}", 0, 24, 0),
    Among("\u{fea4}", 0, 24, 0),
    Among("\u{fea5}", 0, 25, 0),
    Among("\u{fea6}", 0, 25, 0),
    Among("\u{fea7}", 0, 25, 0),
    Among("\u{fea8}", 0, 25, 0),
    Among("\u{fea9}", 0, 26, 0),
    Among("\u{feaa}", 0, 26, 0),
    Among("\u{feab}", 0, 27, 0),
    Among("\u{feac}", 0, 27, 0),
    Among("\u{fead}", 0, 28, 0),
    Among("\u{feae}", 0, 28, 0),
    Among("\u{feaf}", 0, 29, 0),
    Among("\u{feb0}", 0, 29, 0),
    Among("\u{feb1}", 0, 30, 0),
    Among("\u{feb2}", 0, 30, 0),
    Among("\u{feb3}", 0, 30, 0),
    Among("\u{feb4}", 0, 30, 0),
    Among("\u{feb5}", 0, 31, 0),
    Among("\u{feb6}", 0, 31, 0),
    Among("\u{feb7}", 0, 31, 0),
    Among("\u{feb8}", 0, 31, 0),
    Among("\u{feb9}", 0, 32, 0),
    Among("\u{feba}", 0, 32, 0),
    Among("\u{febb}", 0, 32, 0),
    Among("\u{febc}", 0, 32, 0),
    Among("\u{febd}", 0, 33, 0),
    Among("\u{febe}", 0, 33, 0),
    Among("\u{febf}", 0, 33, 0),
    Among("\u{fec0}", 0, 33, 0),
    Among("\u{fec1}", 0, 34, 0),
    Among("\u{fec2}", 0, 34, 0),
    Among("\u{fec3}", 0, 34, 0),
    Among("\u{fec4}", 0, 34, 0),
    Among("\u{fec5}", 0, 35, 0),
    Among("\u{fec6}", 0, 35, 0),
    Among("\u{fec7}", 0, 35, 0),
    Among("\u{fec8}", 0, 35, 0),
    Among("\u{fec9}", 0, 36, 0),
    Among("\u{feca}", 0, 36, 0),
    Among("\u{fecb}", 0, 36, 0),
    Among("\u{fecc}", 0, 36, 0),
    Among("\u{fecd}", 0, 37, 0),
    Among("\u{fece}", 0, 37, 0),
    Among("\u{fecf}", 0, 37, 0),
    Among("\u{fed0}", 0, 37, 0),
    Among("\u{fed1}", 0, 38, 0),
    Among("\u{fed2}", 0, 38, 0),
    Among("\u{fed3}", 0, 38, 0),
    Among("\u{fed4}", 0, 38, 0),
    Among("\u{fed5}", 0, 39, 0),
    Among("\u{fed6}", 0, 39, 0),
    Among("\u{fed7}", 0, 39, 0),
    Among("\u{fed8}", 0, 39, 0),
    Among("\u{fed9}", 0, 40, 0),
    Among("\u{feda}", 0, 40, 0),
    Among("\u{fedb}", 0, 40, 0),
    Among("\u{fedc}", 0, 40, 0),
    Among("\u{fedd}", 0, 41, 0),
    Among("\u{fede}", 0, 41, 0),
    Among("\u{fedf}", 0, 41, 0),
    Among("\u{fee0}", 0, 41, 0),
    Among("\u{fee1}", 0, 42, 0),
    Among("\u{fee2}", 0, 42, 0),
    Among("\u{fee3}", 0, 42, 0),
    Among("\u{fee4}", 0, 42, 0),
    Among("\u{fee5}", 0, 43, 0),
    Among("\u{fee6}", 0, 43, 0),
    Among("\u{fee7}", 0, 43, 0),
    Among("\u{fee8}", 0, 43, 0),
    Among("\u{fee9}", 0, 44, 0),
    Among("\u{feea}", 0, 44, 0),
    Among("\u{feeb}", 0, 44, 0),
    Among("\u{feec}", 0, 44, 0),
    Among("\u{feed}", 0, 45, 0),
    Among("\u{feee}", 0, 45, 0),
    Among("\u{feef}", 0, 46, 0),
    Among("\u{fef0}", 0, 46, 0),
    Among("\u{fef1}", 0, 47, 0),
    Among("\u{fef2}", 0, 47, 0),
    Among("\u{fef3}", 0, 47, 0),
    Among("\u{fef4}", 0, 47, 0),
    Among("\u{fef5}", 0, 51, 0),
    Among("\u{fef6}", 0, 51, 0),
    Among("\u{fef7}", 0, 49, 0),
    Among("\u{fef8}", 0, 49, 0),
    Among("\u{fef9}", 0, 50, 0),
    Among("\u{fefa}", 0, 50, 0),
    Among("\u{fefb}", 0, 48, 0),
    Among("\u{fefc}", 0, 48, 0),
];
static A_1: &[Among] = &[
    Among("\u{622}", 0, 1, 0),
    Among("\u{623}", 0, 1, 0),
    Among("\u{624}", 0, 1, 0),
    Among("\u{625}", 0, 1, 0),
    Among("\u{626}", 0, 1, 0),
];
static A_2: &[Among] = &[
    Among("\u{622}", 0, 1, 0),
    Among("\u{623}", 0, 1, 0),
    Among("\u{624}", 0, 2, 0),
    Among("\u{625}", 0, 1, 0),
    Among("\u{626}", 0, 3, 0),
];
static A_3: &[Among] = &[
    Among("\u{627}\u{644}", 0, 2, 0),
    Among("\u{628}\u{627}\u{644}", 0, 1, 0),
    Among("\u{643}\u{627}\u{644}", 0, 1, 0),
    Among("\u{644}\u{644}", 0, 2, 0),
];
static A_4: &[Among] = &[
    Among("\u{623}\u{622}", 0, 2, 0),
    Among("\u{623}\u{623}", 0, 1, 0),
    Among("\u{623}\u{624}", 0, 1, 0),
    Among("\u{623}\u{625}", 0, 4, 0),
    Among("\u{623}\u{627}", 0, 3, 0),
];
static A_5: &[Among] = &[Among("\u{641}", 0, 1, 0), Among("\u{648}", 0, 1, 0)];
static A_6: &[Among] = &[
    Among("\u{627}\u{644}", 0, 2, 0),
    Among("\u{628}\u{627}\u{644}", 0, 1, 0),
    Among("\u{643}\u{627}\u{644}", 0, 1, 0),
    Among("\u{644}\u{644}", 0, 2, 0),
];
static A_7: &[Among] = &[
    Among("\u{628}", 0, 1, 0),
    Among("\u{628}\u{627}", -1, -1, 0),
    Among("\u{628}\u{628}", -2, 2, 0),
    Among("\u{643}\u{643}", 0, 3, 0),
];
static A_8: &[Among] = &[
    Among("\u{633}\u{623}", 0, 4, 0),
    Among("\u{633}\u{62a}", 0, 2, 0),
    Among("\u{633}\u{646}", 0, 3, 0),
    Among("\u{633}\u{64a}", 0, 1, 0),
];
static A_9: &[Among] = &[
    Among("\u{62a}\u{633}\u{62a}", 0, 1, 0),
    Among("\u{646}\u{633}\u{62a}", 0, 1, 0),
    Among("\u{64a}\u{633}\u{62a}", 0, 1, 0),
];
static A_10: &[Among] = &[
    Among("\u{643}", 0, 1, 0),
    Among("\u{643}\u{645}", 0, 2, 0),
    Among("\u{647}\u{645}", 0, 2, 0),
    Among("\u{647}\u{646}", 0, 2, 0),
    Among("\u{647}", 0, 1, 0),
    Among("\u{64a}", 0, 1, 0),
    Among("\u{643}\u{645}\u{627}", 0, 3, 0),
    Among("\u{647}\u{645}\u{627}", 0, 3, 0),
    Among("\u{646}\u{627}", 0, 2, 0),
    Among("\u{647}\u{627}", 0, 2, 0),
];
static A_11: &[Among] =
    &[Among("\u{648}", 0, 1, 0), Among("\u{64a}", 0, 1, 0), Among("\u{627}", 0, 1, 0)];
static A_12: &[Among] = &[
    Among("\u{643}", 0, 1, 0),
    Among("\u{643}\u{645}", 0, 2, 0),
    Among("\u{647}\u{645}", 0, 2, 0),
    Among("\u{643}\u{646}", 0, 2, 0),
    Among("\u{647}\u{646}", 0, 2, 0),
    Among("\u{647}", 0, 1, 0),
    Among("\u{643}\u{645}\u{648}", 0, 3, 0),
    Among("\u{646}\u{64a}", 0, 2, 0),
    Among("\u{643}\u{645}\u{627}", 0, 3, 0),
    Among("\u{647}\u{645}\u{627}", 0, 3, 0),
    Among("\u{646}\u{627}", 0, 2, 0),
    Among("\u{647}\u{627}", 0, 2, 0),
];
static A_13: &[Among] = &[
    Among("\u{646}", 0, 1, 0),
    Among("\u{648}\u{646}", -1, 3, 0),
    Among("\u{64a}\u{646}", -2, 3, 0),
    Among("\u{627}\u{646}", -3, 3, 0),
    Among("\u{62a}\u{646}", -4, 2, 0),
    Among("\u{64a}", 0, 1, 0),
    Among("\u{627}", 0, 1, 0),
    Among("\u{62a}\u{645}\u{627}", -1, 4, 0),
    Among("\u{646}\u{627}", -2, 2, 0),
    Among("\u{62a}\u{627}", -3, 2, 0),
    Among("\u{62a}", 0, 1, 0),
];
static A_14: &[Among] = &[Among("\u{62a}\u{645}", 0, 1, 0), Among("\u{648}\u{627}", 0, 1, 0)];
static A_15: &[Among] = &[Among("\u{648}", 0, 1, 0), Among("\u{62a}\u{645}\u{648}", -1, 2, 0)];

#[derive(Default)]
struct Local {
    b_is_defined: bool,
    b_is_verb: bool,
    b_is_noun: bool,
}

fn r_normalize_pre(z: &mut Word) -> Stem {
    let mut among_var;
    {
        let v_1 = z.c;
        'loop1: loop {
            let v_2 = z.c;
            'lab1: {
                'once2: {
                    let v_3 = z.c;
                    z.bra = z.c;
                    among_var = z.among(A_0);
                    'lab2: {
                        if among_var == 0 {
                            break 'lab2;
                        }
                        z.ket = z.c;
                        match among_var {
                            1 => {
                                z.delete()?;
                            }
                            2 => {
                                z.replace("0")?;
                            }
                            3 => {
                                z.replace("1")?;
                            }
                            4 => {
                                z.replace("2")?;
                            }
                            5 => {
                                z.replace("3")?;
                            }
                            6 => {
                                z.replace("4")?;
                            }
                            7 => {
                                z.replace("5")?;
                            }
                            8 => {
                                z.replace("6")?;
                            }
                            9 => {
                                z.replace("7")?;
                            }
                            10 => {
                                z.replace("8")?;
                            }
                            11 => {
                                z.replace("9")?;
                            }
                            12 => {
                                z.replace("\u{621}")?;
                            }
                            13 => {
                                z.replace("\u{623}")?;
                            }
                            14 => {
                                z.replace("\u{625}")?;
                            }
                            15 => {
                                z.replace("\u{626}")?;
                            }
                            16 => {
                                z.replace("\u{622}")?;
                            }
                            17 => {
                                z.replace("\u{624}")?;
                            }
                            18 => {
                                z.replace("\u{627}")?;
                            }
                            19 => {
                                z.replace("\u{628}")?;
                            }
                            20 => {
                                z.replace("\u{629}")?;
                            }
                            21 => {
                                z.replace("\u{62a}")?;
                            }
                            22 => {
                                z.replace("\u{62b}")?;
                            }
                            23 => {
                                z.replace("\u{62c}")?;
                            }
                            24 => {
                                z.replace("\u{62d}")?;
                            }
                            25 => {
                                z.replace("\u{62e}")?;
                            }
                            26 => {
                                z.replace("\u{62f}")?;
                            }
                            27 => {
                                z.replace("\u{630}")?;
                            }
                            28 => {
                                z.replace("\u{631}")?;
                            }
                            29 => {
                                z.replace("\u{632}")?;
                            }
                            30 => {
                                z.replace("\u{633}")?;
                            }
                            31 => {
                                z.replace("\u{634}")?;
                            }
                            32 => {
                                z.replace("\u{635}")?;
                            }
                            33 => {
                                z.replace("\u{636}")?;
                            }
                            34 => {
                                z.replace("\u{637}")?;
                            }
                            35 => {
                                z.replace("\u{638}")?;
                            }
                            36 => {
                                z.replace("\u{639}")?;
                            }
                            37 => {
                                z.replace("\u{63a}")?;
                            }
                            38 => {
                                z.replace("\u{641}")?;
                            }
                            39 => {
                                z.replace("\u{642}")?;
                            }
                            40 => {
                                z.replace("\u{643}")?;
                            }
                            41 => {
                                z.replace("\u{644}")?;
                            }
                            42 => {
                                z.replace("\u{645}")?;
                            }
                            43 => {
                                z.replace("\u{646}")?;
                            }
                            44 => {
                                z.replace("\u{647}")?;
                            }
                            45 => {
                                z.replace("\u{648}")?;
                            }
                            46 => {
                                z.replace("\u{649}")?;
                            }
                            47 => {
                                z.replace("\u{64a}")?;
                            }
                            48 => {
                                z.replace("\u{644}\u{627}")?;
                            }
                            49 => {
                                z.replace("\u{644}\u{623}")?;
                            }
                            50 => {
                                z.replace("\u{644}\u{625}")?;
                            }
                            51 => {
                                z.replace("\u{644}\u{622}")?;
                            }
                            _ => {}
                        }
                        break 'once2;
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

fn r_normalize_post(z: &mut Word) -> Stem {
    let mut among_var;
    {
        let v_1 = z.c;
        z.lb = z.c;
        z.c = z.l;
        z.ket = z.c;
        'lab0: {
            if z.c - 1 <= z.lb
                || z.at(z.c - 1) >> 5 != 5
                || ((124 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                break 'lab0;
            }
            if z.among_back(A_1) == 0 {
                break 'lab0;
            }
            z.bra = z.c;
            z.replace("\u{621}")?;
            z.c = z.lb;
        }
        z.c = v_1;
    }
    {
        let v_2 = z.c;
        'loop1: loop {
            let v_3 = z.c;
            'lab2: {
                'once2: {
                    let v_4 = z.c;
                    z.bra = z.c;
                    'lab3: {
                        if z.c + 1 >= z.l
                            || z.at(z.c + 1) >> 5 != 5
                            || ((124 >> (z.at(z.c + 1) & 0x1f)) & 1) == 0
                        {
                            break 'lab3;
                        }
                        among_var = z.among(A_2);
                        if among_var == 0 {
                            break 'lab3;
                        }
                        z.ket = z.c;
                        match among_var {
                            1 => {
                                z.replace("\u{627}")?;
                            }
                            2 => {
                                z.replace("\u{648}")?;
                            }
                            3 => {
                                z.replace("\u{64a}")?;
                            }
                            _ => {}
                        }
                        break 'once2;
                    }
                    z.c = v_4;
                    {
                        let ret = z.skip(1);
                        if ret < 0 {
                            break 'lab2;
                        }
                        z.c = ret;
                    }
                }
                continue 'loop1;
            }
            z.c = v_3;
            break 'loop1;
        }
        z.c = v_2;
    }
    Ok(true)
}

fn r_checks1(z: &mut Word, l: &mut Local) -> Stem {
    z.bra = z.c;
    if z.c + 3 >= z.l || (z.at(z.c + 3) != 132 && z.at(z.c + 3) != 167) {
        return Ok(false);
    }
    let among_var = z.among(A_3);
    if among_var == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    match among_var {
        1 => {
            if z.chars() <= 4 {
                return Ok(false);
            }
            l.b_is_noun = true;
            l.b_is_verb = false;
            l.b_is_defined = true;
        }
        2 => {
            if z.chars() <= 3 {
                return Ok(false);
            }
            l.b_is_noun = true;
            l.b_is_verb = false;
            l.b_is_defined = true;
        }
        _ => {}
    }
    Ok(true)
}

fn r_prefix_step1(z: &mut Word) -> Stem {
    z.bra = z.c;
    if z.c + 3 >= z.l || z.at(z.c + 3) >> 5 != 5 || ((188 >> (z.at(z.c + 3) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among(A_4);
    if among_var == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    match among_var {
        1 => {
            if z.chars() <= 3 {
                return Ok(false);
            }
            z.replace("\u{623}")?;
        }
        2 => {
            if z.chars() <= 3 {
                return Ok(false);
            }
            z.replace("\u{622}")?;
        }
        3 => {
            if z.chars() <= 3 {
                return Ok(false);
            }
            z.replace("\u{627}")?;
        }
        4 => {
            if z.chars() <= 3 {
                return Ok(false);
            }
            z.replace("\u{625}")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_prefix_step2(z: &mut Word) -> Stem {
    z.bra = z.c;
    if z.c + 1 >= z.l || (z.at(z.c + 1) != 129 && z.at(z.c + 1) != 136) {
        return Ok(false);
    }
    if z.among(A_5) == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    if z.chars() <= 3 {
        return Ok(false);
    }
    {
        let v_1 = z.c;
        'lab0: {
            if !z.starts("\u{627}") {
                break 'lab0;
            }
            return Ok(false);
        }
        z.c = v_1;
    }
    z.delete()?;
    Ok(true)
}

fn r_prefix_step3a_noun(z: &mut Word) -> Stem {
    z.bra = z.c;
    if z.c + 3 >= z.l || (z.at(z.c + 3) != 132 && z.at(z.c + 3) != 167) {
        return Ok(false);
    }
    let among_var = z.among(A_6);
    if among_var == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    match among_var {
        1 => {
            if z.chars() <= 5 {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            if z.chars() <= 4 {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_prefix_step3b_noun(z: &mut Word) -> Stem {
    z.bra = z.c;
    if z.c + 1 >= z.l || (z.at(z.c + 1) != 168 && z.at(z.c + 1) != 131) {
        return Ok(false);
    }
    let among_var = z.among(A_7);
    if among_var == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    match among_var {
        1 => {
            if z.chars() <= 3 {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            if z.chars() <= 3 {
                return Ok(false);
            }
            z.replace("\u{628}")?;
        }
        3 => {
            if z.chars() <= 3 {
                return Ok(false);
            }
            z.replace("\u{643}")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_prefix_step3_verb(z: &mut Word) -> Stem {
    z.bra = z.c;
    let among_var = z.among(A_8);
    if among_var == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    match among_var {
        1 => {
            if z.chars() <= 4 {
                return Ok(false);
            }
            z.replace("\u{64a}")?;
        }
        2 => {
            if z.chars() <= 4 {
                return Ok(false);
            }
            z.replace("\u{62a}")?;
        }
        3 => {
            if z.chars() <= 4 {
                return Ok(false);
            }
            z.replace("\u{646}")?;
        }
        4 => {
            if z.chars() <= 4 {
                return Ok(false);
            }
            z.replace("\u{623}")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_prefix_step4_verb(z: &mut Word, l: &mut Local) -> Stem {
    z.bra = z.c;
    if z.c + 5 >= z.l || z.at(z.c + 5) != 170 {
        return Ok(false);
    }
    if z.among(A_9) == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    if z.chars() <= 4 {
        return Ok(false);
    }
    l.b_is_verb = true;
    l.b_is_noun = false;
    z.replace("\u{627}\u{633}\u{62a}")?;
    Ok(true)
}

fn r_suffix_noun_step1a(z: &mut Word) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_10);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            if z.chars() < 4 {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            if z.chars() < 5 {
                return Ok(false);
            }
            z.delete()?;
        }
        3 => {
            if z.chars() < 6 {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_suffix_noun_step1b(z: &mut Word) -> Stem {
    z.ket = z.c;
    if !z.ends("\u{646}") {
        return Ok(false);
    }
    z.bra = z.c;
    if z.chars() <= 5 {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

fn r_suffix_noun_step2a(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.among_back(A_11) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if z.chars() <= 4 {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

fn r_suffix_noun_step2b(z: &mut Word) -> Stem {
    z.ket = z.c;
    if !z.ends("\u{627}\u{62a}") {
        return Ok(false);
    }
    z.bra = z.c;
    if z.chars() < 5 {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

fn r_suffix_noun_step2c1(z: &mut Word) -> Stem {
    z.ket = z.c;
    if !z.ends("\u{62a}") {
        return Ok(false);
    }
    z.bra = z.c;
    if z.chars() < 4 {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

fn r_suffix_noun_step2c2(z: &mut Word) -> Stem {
    z.ket = z.c;
    if !z.ends("\u{629}") {
        return Ok(false);
    }
    z.bra = z.c;
    if z.chars() < 4 {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

fn r_suffix_noun_step3(z: &mut Word) -> Stem {
    z.ket = z.c;
    if !z.ends("\u{64a}") {
        return Ok(false);
    }
    z.bra = z.c;
    if z.chars() < 3 {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

fn r_suffix_verb_step1(z: &mut Word) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_12);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            if z.chars() < 4 {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            if z.chars() < 5 {
                return Ok(false);
            }
            z.delete()?;
        }
        3 => {
            if z.chars() < 6 {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_suffix_verb_step2a(z: &mut Word) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_13);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            if z.chars() < 4 {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            if z.chars() < 5 {
                return Ok(false);
            }
            z.delete()?;
        }
        3 => {
            if z.chars() <= 5 {
                return Ok(false);
            }
            z.delete()?;
        }
        4 => {
            if z.chars() < 6 {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_suffix_verb_step2b(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c - 3 <= z.lb || (z.at(z.c - 1) != 133 && z.at(z.c - 1) != 167) {
        return Ok(false);
    }
    if z.among_back(A_14) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if z.chars() < 5 {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

fn r_suffix_verb_step2c(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) != 136 {
        return Ok(false);
    }
    let among_var = z.among_back(A_15);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            if z.chars() < 4 {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            if z.chars() < 6 {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_suffix_all_alef_maqsura(z: &mut Word) -> Stem {
    z.ket = z.c;
    if !z.ends("\u{649}") {
        return Ok(false);
    }
    z.bra = z.c;
    z.replace("\u{64a}")?;
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    l.b_is_noun = true;
    l.b_is_verb = true;
    l.b_is_defined = false;
    {
        let v_1 = z.c;
        r_checks1(z, l)?;
        z.c = v_1;
    }
    r_normalize_pre(z)?;
    z.lb = z.c;
    z.c = z.l;
    {
        let v_2 = z.l - z.c;
        'lab0: {
            'once1: {
                let v_3 = z.l - z.c;
                'lab1: {
                    if !l.b_is_verb {
                        break 'lab1;
                    }
                    'once2: {
                        let v_4 = z.l - z.c;
                        'lab2: {
                            {
                                let mut v_5 = 1;
                                'loop3: loop {
                                    let v_6 = z.l - z.c;
                                    'lab3: {
                                        if !r_suffix_verb_step1(z)? {
                                            break 'lab3;
                                        }
                                        v_5 -= 1;
                                        continue 'loop3;
                                    }
                                    z.c = z.l - v_6;
                                    break 'loop3;
                                }
                                if v_5 > 0 {
                                    break 'lab2;
                                }
                            }
                            'once4: {
                                let v_7 = z.l - z.c;
                                'lab4: {
                                    if !r_suffix_verb_step2a(z)? {
                                        break 'lab4;
                                    }
                                    break 'once4;
                                }
                                z.c = z.l - v_7;
                                'lab5: {
                                    if !r_suffix_verb_step2c(z)? {
                                        break 'lab5;
                                    }
                                    break 'once4;
                                }
                                z.c = z.l - v_7;
                                {
                                    let ret = z.skip_back(1);
                                    if ret < 0 {
                                        break 'lab2;
                                    }
                                    z.c = ret;
                                }
                            }
                            break 'once2;
                        }
                        z.c = z.l - v_4;
                        'lab6: {
                            if !r_suffix_verb_step2b(z)? {
                                break 'lab6;
                            }
                            break 'once2;
                        }
                        z.c = z.l - v_4;
                        if !r_suffix_verb_step2a(z)? {
                            break 'lab1;
                        }
                    }
                    break 'once1;
                }
                z.c = z.l - v_3;
                'lab7: {
                    if !l.b_is_noun {
                        break 'lab7;
                    }
                    {
                        let v_8 = z.l - z.c;
                        'lab8: {
                            'once5: {
                                let v_9 = z.l - z.c;
                                'lab9: {
                                    if !r_suffix_noun_step2c2(z)? {
                                        break 'lab9;
                                    }
                                    break 'once5;
                                }
                                z.c = z.l - v_9;
                                'lab10: {
                                    if l.b_is_defined {
                                        break 'lab10;
                                    }
                                    if !r_suffix_noun_step1a(z)? {
                                        break 'lab10;
                                    }
                                    'once6: {
                                        let v_10 = z.l - z.c;
                                        'lab11: {
                                            if !r_suffix_noun_step2a(z)? {
                                                break 'lab11;
                                            }
                                            break 'once6;
                                        }
                                        z.c = z.l - v_10;
                                        'lab12: {
                                            if !r_suffix_noun_step2b(z)? {
                                                break 'lab12;
                                            }
                                            break 'once6;
                                        }
                                        z.c = z.l - v_10;
                                        'lab13: {
                                            if !r_suffix_noun_step2c1(z)? {
                                                break 'lab13;
                                            }
                                            break 'once6;
                                        }
                                        z.c = z.l - v_10;
                                        {
                                            let ret = z.skip_back(1);
                                            if ret < 0 {
                                                break 'lab10;
                                            }
                                            z.c = ret;
                                        }
                                    }
                                    break 'once5;
                                }
                                z.c = z.l - v_9;
                                'lab14: {
                                    if !r_suffix_noun_step1b(z)? {
                                        break 'lab14;
                                    }
                                    'once7: {
                                        let v_11 = z.l - z.c;
                                        'lab15: {
                                            if !r_suffix_noun_step2a(z)? {
                                                break 'lab15;
                                            }
                                            break 'once7;
                                        }
                                        z.c = z.l - v_11;
                                        'lab16: {
                                            if !r_suffix_noun_step2b(z)? {
                                                break 'lab16;
                                            }
                                            break 'once7;
                                        }
                                        z.c = z.l - v_11;
                                        if !r_suffix_noun_step2c1(z)? {
                                            break 'lab14;
                                        }
                                    }
                                    break 'once5;
                                }
                                z.c = z.l - v_9;
                                'lab17: {
                                    if l.b_is_defined {
                                        break 'lab17;
                                    }
                                    if !r_suffix_noun_step2a(z)? {
                                        break 'lab17;
                                    }
                                    break 'once5;
                                }
                                z.c = z.l - v_9;
                                if !r_suffix_noun_step2b(z)? {
                                    z.c = z.l - v_8;
                                    break 'lab8;
                                }
                            }
                        }
                    }
                    if !r_suffix_noun_step3(z)? {
                        break 'lab7;
                    }
                    break 'once1;
                }
                z.c = z.l - v_3;
                if !r_suffix_all_alef_maqsura(z)? {
                    break 'lab0;
                }
            }
        }
        z.c = z.l - v_2;
    }
    z.c = z.lb;
    {
        let v_12 = z.c;
        {
            let v_13 = z.c;
            'lab19: {
                if !r_prefix_step1(z)? {
                    z.c = v_13;
                    break 'lab19;
                }
            }
        }
        {
            let v_14 = z.c;
            'lab20: {
                if !r_prefix_step2(z)? {
                    z.c = v_14;
                    break 'lab20;
                }
            }
        }
        'lab18: {
            'once8: {
                let v_15 = z.c;
                'lab21: {
                    if !r_prefix_step3a_noun(z)? {
                        break 'lab21;
                    }
                    break 'once8;
                }
                z.c = v_15;
                'lab22: {
                    if !l.b_is_noun {
                        break 'lab22;
                    }
                    if !r_prefix_step3b_noun(z)? {
                        break 'lab22;
                    }
                    break 'once8;
                }
                z.c = v_15;
                if !l.b_is_verb {
                    break 'lab18;
                }
                {
                    let v_16 = z.c;
                    'lab23: {
                        if !r_prefix_step3_verb(z)? {
                            z.c = v_16;
                            break 'lab23;
                        }
                    }
                }
                if !r_prefix_step4_verb(z, l)? {
                    break 'lab18;
                }
            }
        }
        z.c = v_12;
    }
    r_normalize_post(z)?;
    Ok(true)
}

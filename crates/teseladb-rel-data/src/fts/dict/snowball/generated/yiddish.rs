//! The stemmer `yiddish`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("\u{5d5}\u{5d5}", 0, 1, 0),
    Among("\u{5d5}\u{5d9}", 0, 2, 0),
    Among("\u{5d9}\u{5d9}", 0, 3, 0),
    Among("\u{5da}", 0, 4, 0),
    Among("\u{5dd}", 0, 5, 0),
    Among("\u{5df}", 0, 6, 0),
    Among("\u{5e3}", 0, 7, 0),
    Among("\u{5e5}", 0, 8, 0),
];
static A_1: &[Among] = &[
    Among("\u{5d0}\u{5d3}\u{5d5}\u{5e8}\u{5db}", 0, 1, 0),
    Among("\u{5d0}\u{5d4}\u{5d9}\u{5e0}", 0, 1, 0),
    Among("\u{5d0}\u{5d4}\u{5e2}\u{5e8}", 0, 1, 0),
    Among("\u{5d0}\u{5d4}\u{5f2}\u{5de}", 0, 1, 0),
    Among("\u{5d0}\u{5d5}\u{5de}", 0, 1, 0),
    Among("\u{5d0}\u{5d5}\u{5e0}\u{5d8}\u{5e2}\u{5e8}", 0, 1, 0),
    Among("\u{5d0}\u{5d9}\u{5d1}\u{5e2}\u{5e8}", 0, 1, 0),
    Among("\u{5d0}\u{5e0}", 0, 1, 0),
    Among("\u{5d0}\u{5e0}\u{5d8}", -1, 1, 0),
    Among("\u{5d0}\u{5e0}\u{5d8}\u{5e7}\u{5e2}\u{5d2}\u{5e0}", -1, 1, 0),
    Among("\u{5d0}\u{5e0}\u{5d9}\u{5d3}\u{5e2}\u{5e8}", -3, 1, 0),
    Among("\u{5d0}\u{5e4}", 0, 1, 0),
    Among("\u{5d0}\u{5e4}\u{5d9}\u{5e8}", -1, 1, 0),
    Among("\u{5d0}\u{5e7}\u{5e2}\u{5d2}\u{5e0}", 0, 1, 0),
    Among("\u{5d0}\u{5e8}\u{5d0}\u{5e4}", 0, 1, 0),
    Among("\u{5d0}\u{5e8}\u{5d5}\u{5de}", 0, 1, 0),
    Among("\u{5d0}\u{5e8}\u{5d5}\u{5e0}\u{5d8}\u{5e2}\u{5e8}", 0, 1, 0),
    Among("\u{5d0}\u{5e8}\u{5d9}\u{5d1}\u{5e2}\u{5e8}", 0, 1, 0),
    Among("\u{5d0}\u{5e8}\u{5f1}\u{5e1}", 0, 1, 0),
    Among("\u{5d0}\u{5e8}\u{5f1}\u{5e4}", 0, 1, 0),
    Among("\u{5d0}\u{5e8}\u{5f2}\u{5e0}", 0, 1, 0),
    Among("\u{5d0}\u{5f0}\u{5e2}\u{5e7}", 0, 1, 0),
    Among("\u{5d0}\u{5f1}\u{5e1}", 0, 1, 0),
    Among("\u{5d0}\u{5f1}\u{5e4}", 0, 1, 0),
    Among("\u{5d0}\u{5f2}\u{5e0}", 0, 1, 0),
    Among("\u{5d1}\u{5d0}", 0, 1, 0),
    Among("\u{5d1}\u{5f2}", 0, 1, 0),
    Among("\u{5d3}\u{5d5}\u{5e8}\u{5db}", 0, 1, 0),
    Among("\u{5d3}\u{5e2}\u{5e8}", 0, 1, 0),
    Among("\u{5de}\u{5d9}\u{5d8}", 0, 1, 0),
    Among("\u{5e0}\u{5d0}\u{5db}", 0, 1, 0),
    Among("\u{5e4}\u{5d0}\u{5e8}", 0, 1, 0),
    Among("\u{5e4}\u{5d0}\u{5e8}\u{5d1}\u{5f2}", -1, 1, 0),
    Among("\u{5e4}\u{5d0}\u{5e8}\u{5f1}\u{5e1}", -2, 1, 0),
    Among("\u{5e4}\u{5d5}\u{5e0}\u{5d0}\u{5e0}\u{5d3}\u{5e2}\u{5e8}", 0, 1, 0),
    Among("\u{5e6}\u{5d5}", 0, 1, 0),
    Among("\u{5e6}\u{5d5}\u{5d6}\u{5d0}\u{5de}\u{5e2}\u{5e0}", -1, 1, 0),
    Among("\u{5e6}\u{5d5}\u{5e0}\u{5f1}\u{5e4}", -2, 1, 0),
    Among("\u{5e6}\u{5d5}\u{5e8}\u{5d9}\u{5e7}", -3, 1, 0),
    Among("\u{5e6}\u{5e2}", 0, 1, 0),
];
static A_2: &[Among] = &[
    Among("\u{5d3}\u{5d6}\u{5e9}", 0, -1, 0),
    Among("\u{5e9}\u{5d8}\u{5e8}", 0, -1, 0),
    Among("\u{5e9}\u{5d8}\u{5e9}", 0, -1, 0),
    Among("\u{5e9}\u{5e4}\u{5e8}", 0, -1, 0),
];
static A_3: &[Among] = &[
    Among("\u{5e7}\u{5dc}\u{5d9}\u{5d1}", 0, 9, 0),
    Among("\u{5e8}\u{5d9}\u{5d1}", 0, 10, 0),
    Among("\u{5d8}\u{5e8}\u{5d9}\u{5d1}", -1, 7, 0),
    Among("\u{5e9}\u{5e8}\u{5d9}\u{5d1}", -2, 15, 0),
    Among("\u{5d4}\u{5f1}\u{5d1}", 0, 23, 0),
    Among("\u{5e9}\u{5f0}\u{5d9}\u{5d2}", 0, 12, 0),
    Among("\u{5d2}\u{5d0}\u{5e0}\u{5d2}", 0, 1, 0),
    Among("\u{5d6}\u{5d5}\u{5e0}\u{5d2}", 0, 18, 0),
    Among("\u{5e9}\u{5dc}\u{5d5}\u{5e0}\u{5d2}", 0, 21, 0),
    Among("\u{5e6}\u{5f0}\u{5d5}\u{5e0}\u{5d2}", 0, 20, 0),
    Among("\u{5d1}\u{5f1}\u{5d2}", 0, 22, 0),
    Among("\u{5d1}\u{5d5}\u{5e0}\u{5d3}", 0, 16, 0),
    Among("\u{5f0}\u{5d9}\u{5d6}", 0, 6, 0),
    Among("\u{5d1}\u{5d9}\u{5d8}", 0, 4, 0),
    Among("\u{5dc}\u{5d9}\u{5d8}", 0, 8, 0),
    Among("\u{5de}\u{5d9}\u{5d8}", 0, 3, 0),
    Among("\u{5e9}\u{5e0}\u{5d9}\u{5d8}", 0, 14, 0),
    Among("\u{5e0}\u{5d5}\u{5de}", 0, 2, 0),
    Among("\u{5e9}\u{5d8}\u{5d0}\u{5e0}", 0, 25, 0),
    Among("\u{5d1}\u{5d9}\u{5e1}", 0, 5, 0),
    Among("\u{5e9}\u{5de}\u{5d9}\u{5e1}", 0, 13, 0),
    Among("\u{5e8}\u{5d9}\u{5e1}", 0, 11, 0),
    Among("\u{5d8}\u{5e8}\u{5d5}\u{5e0}\u{5e7}", 0, 19, 0),
    Among("\u{5e4}\u{5d0}\u{5e8}\u{5dc}\u{5f1}\u{5e8}", 0, 24, 0),
    Among("\u{5e9}\u{5f0}\u{5f1}\u{5e8}", 0, 26, 0),
    Among("\u{5f0}\u{5d5}\u{5d8}\u{5e9}", 0, 17, 0),
];
static A_4: &[Among] = &[
    Among("\u{5d5}\u{5e0}\u{5d2}", 0, 1, 0),
    Among("\u{5e1}\u{5d8}\u{5d5}", 0, 1, 0),
    Among("\u{5d8}", 0, 1, 0),
    Among("\u{5d1}\u{5e8}\u{5d0}\u{5db}\u{5d8}", -1, 31, 0),
    Among("\u{5e1}\u{5d8}", -2, 1, 0),
    Among("\u{5d9}\u{5e1}\u{5d8}", -1, 33, 0),
    Among("\u{5e2}\u{5d8}", -4, 1, 0),
    Among("\u{5e9}\u{5d0}\u{5e4}\u{5d8}", -5, 1, 0),
    Among("\u{5d4}\u{5f2}\u{5d8}", -6, 1, 0),
    Among("\u{5e7}\u{5f2}\u{5d8}", -7, 1, 0),
    Among("\u{5d9}\u{5e7}\u{5f2}\u{5d8}", -1, 1, 0),
    Among("\u{5dc}\u{5e2}\u{5db}", 0, 1, 0),
    Among("\u{5e2}\u{5dc}\u{5e2}\u{5db}", -1, 1, 0),
    Among("\u{5d9}\u{5d6}\u{5de}", 0, 1, 0),
    Among("\u{5d9}\u{5de}", 0, 1, 0),
    Among("\u{5e2}\u{5de}", 0, 1, 0),
    Among("\u{5e2}\u{5e0}\u{5e2}\u{5de}", -1, 3, 0),
    Among("\u{5d8}\u{5e2}\u{5e0}\u{5e2}\u{5de}", -1, 4, 0),
    Among("\u{5e0}", 0, 1, 0),
    Among("\u{5e7}\u{5dc}\u{5d9}\u{5d1}\u{5e0}", -1, 14, 0),
    Among("\u{5e8}\u{5d9}\u{5d1}\u{5e0}", -2, 15, 0),
    Among("\u{5d8}\u{5e8}\u{5d9}\u{5d1}\u{5e0}", -1, 12, 0),
    Among("\u{5e9}\u{5e8}\u{5d9}\u{5d1}\u{5e0}", -2, 7, 0),
    Among("\u{5d4}\u{5f1}\u{5d1}\u{5e0}", -5, 27, 0),
    Among("\u{5e9}\u{5f0}\u{5d9}\u{5d2}\u{5e0}", -6, 17, 0),
    Among("\u{5d6}\u{5d5}\u{5e0}\u{5d2}\u{5e0}", -7, 22, 0),
    Among("\u{5e9}\u{5dc}\u{5d5}\u{5e0}\u{5d2}\u{5e0}", -8, 25, 0),
    Among("\u{5e6}\u{5f0}\u{5d5}\u{5e0}\u{5d2}\u{5e0}", -9, 24, 0),
    Among("\u{5d1}\u{5f1}\u{5d2}\u{5e0}", -10, 26, 0),
    Among("\u{5d1}\u{5d5}\u{5e0}\u{5d3}\u{5e0}", -11, 20, 0),
    Among("\u{5f0}\u{5d9}\u{5d6}\u{5e0}", -12, 11, 0),
    Among("\u{5d8}\u{5e0}", -13, 4, 0),
    Among("GE\u{5d1}\u{5d9}\u{5d8}\u{5e0}", -1, 9, 0),
    Among("GE\u{5dc}\u{5d9}\u{5d8}\u{5e0}", -2, 13, 0),
    Among("GE\u{5de}\u{5d9}\u{5d8}\u{5e0}", -3, 8, 0),
    Among("\u{5e9}\u{5e0}\u{5d9}\u{5d8}\u{5e0}", -4, 19, 0),
    Among("\u{5e1}\u{5d8}\u{5e0}", -5, 1, 0),
    Among("\u{5d9}\u{5e1}\u{5d8}\u{5e0}", -1, 1, 0),
    Among("\u{5e2}\u{5d8}\u{5e0}", -7, 1, 0),
    Among("GE\u{5d1}\u{5d9}\u{5e1}\u{5e0}", -21, 10, 0),
    Among("\u{5e9}\u{5de}\u{5d9}\u{5e1}\u{5e0}", -22, 18, 0),
    Among("GE\u{5e8}\u{5d9}\u{5e1}\u{5e0}", -23, 16, 0),
    Among("\u{5e2}\u{5e0}", -24, 1, 0),
    Among("\u{5d2}\u{5d0}\u{5e0}\u{5d2}\u{5e2}\u{5e0}", -1, 5, 0),
    Among("\u{5e2}\u{5dc}\u{5e2}\u{5e0}", -2, 1, 0),
    Among("\u{5e0}\u{5d5}\u{5de}\u{5e2}\u{5e0}", -3, 6, 0),
    Among("\u{5d9}\u{5d6}\u{5de}\u{5e2}\u{5e0}", -4, 1, 0),
    Among("\u{5e9}\u{5d8}\u{5d0}\u{5e0}\u{5e2}\u{5e0}", -5, 29, 0),
    Among("\u{5d8}\u{5e8}\u{5d5}\u{5e0}\u{5e7}\u{5e0}", -30, 23, 0),
    Among("\u{5e4}\u{5d0}\u{5e8}\u{5dc}\u{5f1}\u{5e8}\u{5e0}", -31, 28, 0),
    Among("\u{5e9}\u{5f0}\u{5f1}\u{5e8}\u{5e0}", -32, 30, 0),
    Among("\u{5f0}\u{5d5}\u{5d8}\u{5e9}\u{5e0}", -33, 21, 0),
    Among("\u{5d2}\u{5f2}\u{5e0}", -34, 5, 0),
    Among("\u{5e1}", 0, 1, 0),
    Among("\u{5d8}\u{5e1}", -1, 4, 0),
    Among("\u{5e2}\u{5d8}\u{5e1}", -1, 1, 0),
    Among("\u{5e0}\u{5e1}", -3, 1, 0),
    Among("\u{5d8}\u{5e0}\u{5e1}", -1, 4, 0),
    Among("\u{5e2}\u{5e0}\u{5e1}", -2, 3, 0),
    Among("\u{5e2}\u{5e1}", -6, 1, 0),
    Among("\u{5d9}\u{5e2}\u{5e1}", -1, 2, 0),
    Among("\u{5e2}\u{5dc}\u{5e2}\u{5e1}", -2, 1, 0),
    Among("\u{5e2}\u{5e8}\u{5e1}", -9, 1, 0),
    Among("\u{5e2}\u{5e0}\u{5e2}\u{5e8}\u{5e1}", -1, 1, 0),
    Among("\u{5e2}", 0, 1, 0),
    Among("\u{5d8}\u{5e2}", -1, 4, 0),
    Among("\u{5e1}\u{5d8}\u{5e2}", -1, 1, 0),
    Among("\u{5e2}\u{5d8}\u{5e2}", -2, 1, 0),
    Among("\u{5d9}\u{5e2}", -4, -1, 0),
    Among("\u{5e2}\u{5dc}\u{5e2}", -5, 1, 0),
    Among("\u{5e2}\u{5e0}\u{5e2}", -6, 3, 0),
    Among("\u{5d8}\u{5e2}\u{5e0}\u{5e2}", -1, 4, 0),
    Among("\u{5e2}\u{5e8}", 0, 1, 0),
    Among("\u{5d8}\u{5e2}\u{5e8}", -1, 4, 0),
    Among("\u{5e1}\u{5d8}\u{5e2}\u{5e8}", -1, 1, 0),
    Among("\u{5e2}\u{5d8}\u{5e2}\u{5e8}", -2, 1, 0),
    Among("\u{5e2}\u{5e0}\u{5e2}\u{5e8}", -4, 3, 0),
    Among("\u{5d8}\u{5e2}\u{5e0}\u{5e2}\u{5e8}", -1, 4, 0),
    Among("\u{5d5}\u{5ea}", 0, 32, 0),
];
static A_5: &[Among] = &[
    Among("\u{5d5}\u{5e0}\u{5d2}", 0, 1, 0),
    Among("\u{5e9}\u{5d0}\u{5e4}\u{5d8}", 0, 1, 0),
    Among("\u{5d4}\u{5f2}\u{5d8}", 0, 1, 0),
    Among("\u{5e7}\u{5f2}\u{5d8}", 0, 1, 0),
    Among("\u{5d9}\u{5e7}\u{5f2}\u{5d8}", -1, 1, 0),
    Among("\u{5dc}", 0, 2, 0),
];
static A_6: &[Among] = &[
    Among("\u{5d9}\u{5d2}", 0, 1, 0),
    Among("\u{5d9}\u{5e7}", 0, 1, 0),
    Among("\u{5d3}\u{5d9}\u{5e7}", -1, 1, 0),
    Among("\u{5e0}\u{5d3}\u{5d9}\u{5e7}", -1, 1, 0),
    Among("\u{5e2}\u{5e0}\u{5d3}\u{5d9}\u{5e7}", -1, 1, 0),
    Among("\u{5d1}\u{5dc}\u{5d9}\u{5e7}", -4, -1, 0),
    Among("\u{5d2}\u{5dc}\u{5d9}\u{5e7}", -5, -1, 0),
    Among("\u{5e0}\u{5d9}\u{5e7}", -6, 1, 0),
    Among("\u{5d9}\u{5e9}", 0, 1, 0),
];
static G_NIKED: &[u8] = &[255, 155, 6];
static G_VOWEL: &[u8] = &[33, 2, 4, 0, 6];
static G_CONSONANT: &[u8] = &[239, 254, 253, 131];

#[derive(Default)]
struct Local {
    i_p1: i32,
}

fn r_prelude(z: &mut Word) -> Stem {
    let mut among_var;
    {
        let v_1 = z.c;
        'loop1: loop {
            let v_2 = z.c;
            'lab1: {
                'loop2: loop {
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
                                {
                                    let v_4 = z.c;
                                    'lab3: {
                                        if !z.starts("\u{5bc}") {
                                            break 'lab3;
                                        }
                                        break 'lab2;
                                    }
                                    z.c = v_4;
                                }
                                z.replace("\u{5f0}")?;
                            }
                            2 => {
                                {
                                    let v_5 = z.c;
                                    'lab4: {
                                        if !z.starts("\u{5b4}") {
                                            break 'lab4;
                                        }
                                        break 'lab2;
                                    }
                                    z.c = v_5;
                                }
                                z.replace("\u{5f1}")?;
                            }
                            3 => {
                                {
                                    let v_6 = z.c;
                                    'lab5: {
                                        if !z.starts("\u{5b4}") {
                                            break 'lab5;
                                        }
                                        break 'lab2;
                                    }
                                    z.c = v_6;
                                }
                                z.replace("\u{5f2}")?;
                            }
                            4 => {
                                z.replace("\u{5db}")?;
                            }
                            5 => {
                                z.replace("\u{5de}")?;
                            }
                            6 => {
                                z.replace("\u{5e0}")?;
                            }
                            7 => {
                                z.replace("\u{5e4}")?;
                            }
                            8 => {
                                z.replace("\u{5e6}")?;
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
    {
        let v_7 = z.c;
        'loop4: loop {
            let v_8 = z.c;
            'lab7: {
                'loop5: loop {
                    let v_9 = z.c;
                    z.bra = z.c;
                    'lab8: {
                        if z.inside(G_NIKED, 1456, 1474, false) != 0 {
                            break 'lab8;
                        }
                        z.ket = z.c;
                        z.delete()?;
                        z.c = v_9;
                        break 'loop5;
                    }
                    z.c = v_9;
                    {
                        let ret = z.skip(1);
                        if ret < 0 {
                            break 'lab7;
                        }
                        z.c = ret;
                    }
                }
                continue 'loop4;
            }
            z.c = v_8;
            break 'loop4;
        }
        z.c = v_7;
    }
    Ok(true)
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    let i_x;
    l.i_p1 = z.l;
    {
        let v_1 = z.c;
        z.bra = z.c;
        'lab0: {
            if !z.starts("\u{5d2}\u{5e2}") {
                z.c = v_1;
                break 'lab0;
            }
            z.ket = z.c;
            {
                let v_2 = z.c;
                'lab1: {
                    'once1: {
                        let v_3 = z.c;
                        'lab2: {
                            if !z.starts("\u{5dc}\u{5d8}") {
                                break 'lab2;
                            }
                            break 'once1;
                        }
                        z.c = v_3;
                        'lab3: {
                            if !z.starts("\u{5d1}\u{5e0}") {
                                break 'lab3;
                            }
                            break 'once1;
                        }
                        z.c = v_3;
                        if z.c < z.l {
                            break 'lab1;
                        }
                    }
                    z.c = v_1;
                    break 'lab0;
                }
                z.c = v_2;
            }
            z.replace("GE")?;
        }
    }
    {
        let v_4 = z.c;
        'lab4: {
            if z.among(A_1) == 0 {
                z.c = v_4;
                break 'lab4;
            }
            'once2: {
                let v_5 = z.c;
                'lab5: {
                    {
                        let v_6 = z.c;
                        'once3: {
                            let v_7 = z.c;
                            'lab6: {
                                if !z.starts("\u{5e6}\u{5d5}\u{5d2}\u{5e0}") {
                                    break 'lab6;
                                }
                                break 'once3;
                            }
                            z.c = v_7;
                            'lab7: {
                                if !z.starts("\u{5e6}\u{5d5}\u{5e7}\u{5d8}") {
                                    break 'lab7;
                                }
                                break 'once3;
                            }
                            z.c = v_7;
                            if !z.starts("\u{5e6}\u{5d5}\u{5e7}\u{5e0}") {
                                break 'lab5;
                            }
                        }
                        if z.c < z.l {
                            break 'lab5;
                        }
                        z.c = v_6;
                    }
                    break 'once2;
                }
                z.c = v_5;
                'lab8: {
                    {
                        let v_8 = z.c;
                        if !z.starts("\u{5d2}\u{5e2}\u{5d1}\u{5e0}") {
                            break 'lab8;
                        }
                        z.c = v_8;
                    }
                    break 'once2;
                }
                z.c = v_5;
                z.bra = z.c;
                'lab9: {
                    if !z.starts("\u{5d2}\u{5e2}") {
                        break 'lab9;
                    }
                    z.ket = z.c;
                    z.replace("GE")?;
                    break 'once2;
                }
                z.c = v_5;
                z.bra = z.c;
                if !z.starts("\u{5e6}\u{5d5}") {
                    z.c = v_4;
                    break 'lab4;
                }
                z.ket = z.c;
                z.replace("TSU")?;
            }
        }
    }
    {
        let v_9 = z.c;
        {
            let ret = z.skip(3);
            if ret < 0 {
                return Ok(false);
            }
            z.c = ret;
        }
        i_x = z.c;
        z.c = v_9;
    }
    {
        let v_10 = z.c;
        'lab10: {
            if z.c + 5 >= z.l || (z.at(z.c + 5) != 169 && z.at(z.c + 5) != 168) {
                z.c = v_10;
                break 'lab10;
            }
            if z.among(A_2) == 0 {
                z.c = v_10;
                break 'lab10;
            }
        }
    }
    {
        let v_11 = z.c;
        'lab11: {
            if z.inside(G_CONSONANT, 1489, 1520, false) != 0 {
                break 'lab11;
            }
            if z.inside(G_CONSONANT, 1489, 1520, false) != 0 {
                break 'lab11;
            }
            if z.inside(G_CONSONANT, 1489, 1520, false) != 0 {
                break 'lab11;
            }
            l.i_p1 = z.c;
            return Ok(false);
        }
        z.c = v_11;
    }
    {
        let ret = z.outside(G_VOWEL, 1488, 1522, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    if z.inside(G_VOWEL, 1488, 1522, true) < 0 {
        return Ok(false);
    }
    l.i_p1 = z.c;
    'lab12: {
        if l.i_p1 >= i_x {
            break 'lab12;
        }
        l.i_p1 = i_x;
    }
    Ok(true)
}

fn r_r1(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p1 <= z.c)
}

fn r_r1plus3(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p1 <= (z.c + 6))
}

fn r_standard_suffix(z: &mut Word, l: &mut Local) -> Stem {
    let mut among_var;
    {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        among_var = z.among_back(A_4);
        'lab0: {
            if among_var == 0 {
                break 'lab0;
            }
            z.bra = z.c;
            match among_var {
                1 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    z.delete()?;
                }
                2 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    z.replace("\u{5d9}\u{5e2}")?;
                }
                3 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    z.delete()?;
                    z.ket = z.c;
                    among_var = z.among_back(A_3);
                    if among_var == 0 {
                        break 'lab0;
                    }
                    z.bra = z.c;
                    match among_var {
                        1 => {
                            z.replace("\u{5d2}\u{5f2}")?;
                        }
                        2 => {
                            z.replace("\u{5e0}\u{5e2}\u{5de}")?;
                        }
                        3 => {
                            z.replace("\u{5de}\u{5f2}\u{5d3}")?;
                        }
                        4 => {
                            z.replace("\u{5d1}\u{5f2}\u{5d8}")?;
                        }
                        5 => {
                            z.replace("\u{5d1}\u{5f2}\u{5e1}")?;
                        }
                        6 => {
                            z.replace("\u{5f0}\u{5f2}\u{5d6}")?;
                        }
                        7 => {
                            z.replace("\u{5d8}\u{5e8}\u{5f2}\u{5d1}")?;
                        }
                        8 => {
                            z.replace("\u{5dc}\u{5f2}\u{5d8}")?;
                        }
                        9 => {
                            z.replace("\u{5e7}\u{5dc}\u{5f2}\u{5d1}")?;
                        }
                        10 => {
                            z.replace("\u{5e8}\u{5f2}\u{5d1}")?;
                        }
                        11 => {
                            z.replace("\u{5e8}\u{5f2}\u{5e1}")?;
                        }
                        12 => {
                            z.replace("\u{5e9}\u{5f0}\u{5f2}\u{5d2}")?;
                        }
                        13 => {
                            z.replace("\u{5e9}\u{5de}\u{5f2}\u{5e1}")?;
                        }
                        14 => {
                            z.replace("\u{5e9}\u{5e0}\u{5f2}\u{5d3}")?;
                        }
                        15 => {
                            z.replace("\u{5e9}\u{5e8}\u{5f2}\u{5d1}")?;
                        }
                        16 => {
                            z.replace("\u{5d1}\u{5d9}\u{5e0}\u{5d3}")?;
                        }
                        17 => {
                            z.replace("\u{5f0}\u{5d9}\u{5d8}\u{5e9}")?;
                        }
                        18 => {
                            z.replace("\u{5d6}\u{5d9}\u{5e0}\u{5d2}")?;
                        }
                        19 => {
                            z.replace("\u{5d8}\u{5e8}\u{5d9}\u{5e0}\u{5e7}")?;
                        }
                        20 => {
                            z.replace("\u{5e6}\u{5f0}\u{5d9}\u{5e0}\u{5d2}")?;
                        }
                        21 => {
                            z.replace("\u{5e9}\u{5dc}\u{5d9}\u{5e0}\u{5d2}")?;
                        }
                        22 => {
                            z.replace("\u{5d1}\u{5f2}\u{5d2}")?;
                        }
                        23 => {
                            z.replace("\u{5d4}\u{5f2}\u{5d1}")?;
                        }
                        24 => {
                            z.replace("\u{5e4}\u{5d0}\u{5e8}\u{5dc}\u{5d9}\u{5e8}")?;
                        }
                        25 => {
                            z.replace("\u{5e9}\u{5d8}\u{5f2}")?;
                        }
                        26 => {
                            z.replace("\u{5e9}\u{5f0}\u{5e2}\u{5e8}")?;
                        }
                        _ => {}
                    }
                }
                4 => {
                    'once3: {
                        let v_2 = z.l - z.c;
                        'lab1: {
                            if !r_r1(z, l)? {
                                break 'lab1;
                            }
                            z.delete()?;
                            break 'once3;
                        }
                        z.c = z.l - v_2;
                        z.replace("\u{5d8}")?;
                    }
                    z.ket = z.c;
                    if !z.ends("\u{5d1}\u{5e8}\u{5d0}\u{5db}") {
                        break 'lab0;
                    }
                    {
                        let v_3 = z.l - z.c;
                        'lab2: {
                            if !z.ends("\u{5d2}\u{5e2}") {
                                z.c = z.l - v_3;
                                break 'lab2;
                            }
                        }
                    }
                    z.bra = z.c;
                    z.replace("\u{5d1}\u{5e8}\u{5e2}\u{5e0}\u{5d2}")?;
                }
                5 => {
                    z.replace("\u{5d2}\u{5f2}")?;
                }
                6 => {
                    z.replace("\u{5e0}\u{5e2}\u{5de}")?;
                }
                7 => {
                    z.replace("\u{5e9}\u{5e8}\u{5f2}\u{5d1}")?;
                }
                8 => {
                    z.replace("\u{5de}\u{5f2}\u{5d3}")?;
                }
                9 => {
                    z.replace("\u{5d1}\u{5f2}\u{5d8}")?;
                }
                10 => {
                    z.replace("\u{5d1}\u{5f2}\u{5e1}")?;
                }
                11 => {
                    z.replace("\u{5f0}\u{5f2}\u{5d6}")?;
                }
                12 => {
                    z.replace("\u{5d8}\u{5e8}\u{5f2}\u{5d1}")?;
                }
                13 => {
                    z.replace("\u{5dc}\u{5f2}\u{5d8}")?;
                }
                14 => {
                    z.replace("\u{5e7}\u{5dc}\u{5f2}\u{5d1}")?;
                }
                15 => {
                    z.replace("\u{5e8}\u{5f2}\u{5d1}")?;
                }
                16 => {
                    z.replace("\u{5e8}\u{5f2}\u{5e1}")?;
                }
                17 => {
                    z.replace("\u{5e9}\u{5f0}\u{5f2}\u{5d2}")?;
                }
                18 => {
                    z.replace("\u{5e9}\u{5de}\u{5f2}\u{5e1}")?;
                }
                19 => {
                    z.replace("\u{5e9}\u{5e0}\u{5f2}\u{5d3}")?;
                }
                20 => {
                    z.replace("\u{5d1}\u{5d9}\u{5e0}\u{5d3}")?;
                }
                21 => {
                    z.replace("\u{5f0}\u{5d9}\u{5d8}\u{5e9}")?;
                }
                22 => {
                    z.replace("\u{5d6}\u{5d9}\u{5e0}\u{5d2}")?;
                }
                23 => {
                    z.replace("\u{5d8}\u{5e8}\u{5d9}\u{5e0}\u{5e7}")?;
                }
                24 => {
                    z.replace("\u{5e6}\u{5f0}\u{5d9}\u{5e0}\u{5d2}")?;
                }
                25 => {
                    z.replace("\u{5e9}\u{5dc}\u{5d9}\u{5e0}\u{5d2}")?;
                }
                26 => {
                    z.replace("\u{5d1}\u{5f2}\u{5d2}")?;
                }
                27 => {
                    z.replace("\u{5d4}\u{5f2}\u{5d1}")?;
                }
                28 => {
                    z.replace("\u{5e4}\u{5d0}\u{5e8}\u{5dc}\u{5d9}\u{5e8}")?;
                }
                29 => {
                    z.replace("\u{5e9}\u{5d8}\u{5f2}")?;
                }
                30 => {
                    z.replace("\u{5e9}\u{5f0}\u{5e2}\u{5e8}")?;
                }
                31 => {
                    z.replace("\u{5d1}\u{5e8}\u{5e2}\u{5e0}\u{5d2}")?;
                }
                32 => {
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    z.replace("\u{5d4}")?;
                }
                33 => 'once4: {
                    let v_4 = z.l - z.c;
                    'lab3: {
                        'once5: {
                            let v_5 = z.l - z.c;
                            'lab4: {
                                if !z.ends("\u{5d2}") {
                                    break 'lab4;
                                }
                                break 'once5;
                            }
                            z.c = z.l - v_5;
                            if !z.ends("\u{5e9}") {
                                break 'lab3;
                            }
                        }
                        {
                            let v_6 = z.l - z.c;
                            'lab5: {
                                if !r_r1plus3(z, l)? {
                                    z.c = z.l - v_6;
                                    break 'lab5;
                                }
                                z.replace("\u{5d9}\u{5e1}")?;
                            }
                        }
                        break 'once4;
                    }
                    z.c = z.l - v_4;
                    if !r_r1(z, l)? {
                        break 'lab0;
                    }
                    z.delete()?;
                }
                _ => {}
            }
        }
        z.c = z.l - v_1;
    }
    {
        let v_7 = z.l - z.c;
        z.ket = z.c;
        'lab6: {
            if z.c - 1 <= z.lb
                || z.at(z.c - 1) >> 5 != 4
                || ((285474816 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
            {
                break 'lab6;
            }
            among_var = z.among_back(A_5);
            if among_var == 0 {
                break 'lab6;
            }
            z.bra = z.c;
            match among_var {
                1 => {
                    if !r_r1(z, l)? {
                        break 'lab6;
                    }
                    z.delete()?;
                }
                2 => {
                    if !r_r1(z, l)? {
                        break 'lab6;
                    }
                    if z.inside_back(G_CONSONANT, 1489, 1520, false) != 0 {
                        break 'lab6;
                    }
                    z.delete()?;
                }
                _ => {}
            }
        }
        z.c = z.l - v_7;
    }
    {
        let v_8 = z.l - z.c;
        z.ket = z.c;
        among_var = z.among_back(A_6);
        'lab7: {
            if among_var == 0 {
                break 'lab7;
            }
            z.bra = z.c;
            if among_var == 1 {
                if !r_r1(z, l)? {
                    break 'lab7;
                }
                z.delete()?;
            }
        }
        z.c = z.l - v_8;
    }
    {
        let v_9 = z.l - z.c;
        'loop8: loop {
            let v_10 = z.l - z.c;
            'lab9: {
                'loop9: loop {
                    let v_11 = z.l - z.c;
                    z.ket = z.c;
                    'lab10: {
                        'once10: {
                            let v_12 = z.l - z.c;
                            'lab11: {
                                if !z.ends("GE") {
                                    break 'lab11;
                                }
                                break 'once10;
                            }
                            z.c = z.l - v_12;
                            if !z.ends("TSU") {
                                break 'lab10;
                            }
                        }
                        z.bra = z.c;
                        z.delete()?;
                        z.c = z.l - v_11;
                        break 'loop9;
                    }
                    z.c = z.l - v_11;
                    {
                        let ret = z.skip_back(1);
                        if ret < 0 {
                            break 'lab9;
                        }
                        z.c = ret;
                    }
                }
                continue 'loop8;
            }
            z.c = z.l - v_10;
            break 'loop8;
        }
        z.c = z.l - v_9;
    }
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    r_prelude(z)?;
    {
        let v_1 = z.c;
        r_mark_regions(z, l)?;
        z.c = v_1;
    }
    z.lb = z.c;
    z.c = z.l;
    r_standard_suffix(z, l)?;
    z.c = z.lb;
    Ok(true)
}

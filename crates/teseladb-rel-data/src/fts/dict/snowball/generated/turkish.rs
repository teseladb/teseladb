//! The stemmer `turkish`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("m", 0, -1, 0),
    Among("n", 0, -1, 0),
    Among("miz", 0, -1, 0),
    Among("niz", 0, -1, 0),
    Among("muz", 0, -1, 0),
    Among("nuz", 0, -1, 0),
    Among("mız", 0, -1, 0),
    Among("nız", 0, -1, 0),
    Among("müz", 0, -1, 0),
    Among("nüz", 0, -1, 0),
];
static A_1: &[Among] = &[Among("leri", 0, -1, 0), Among("ları", 0, -1, 0)];
static A_2: &[Among] =
    &[Among("ni", 0, -1, 0), Among("nu", 0, -1, 0), Among("nı", 0, -1, 0), Among("nü", 0, -1, 0)];
static A_3: &[Among] =
    &[Among("in", 0, -1, 0), Among("un", 0, -1, 0), Among("ın", 0, -1, 0), Among("ün", 0, -1, 0)];
static A_5: &[Among] = &[Among("na", 0, -1, 0), Among("ne", 0, -1, 0)];
static A_6: &[Among] =
    &[Among("da", 0, -1, 0), Among("ta", 0, -1, 0), Among("de", 0, -1, 0), Among("te", 0, -1, 0)];
static A_7: &[Among] = &[Among("nda", 0, -1, 0), Among("nde", 0, -1, 0)];
static A_8: &[Among] = &[
    Among("dan", 0, -1, 0),
    Among("tan", 0, -1, 0),
    Among("den", 0, -1, 0),
    Among("ten", 0, -1, 0),
];
static A_9: &[Among] = &[Among("ndan", 0, -1, 0), Among("nden", 0, -1, 0)];
static A_10: &[Among] = &[Among("la", 0, -1, 0), Among("le", 0, -1, 0)];
static A_11: &[Among] = &[Among("ca", 0, -1, 0), Among("ce", 0, -1, 0)];
static A_12: &[Among] =
    &[Among("im", 0, -1, 0), Among("um", 0, -1, 0), Among("ım", 0, -1, 0), Among("üm", 0, -1, 0)];
static A_13: &[Among] = &[
    Among("sin", 0, -1, 0),
    Among("sun", 0, -1, 0),
    Among("sın", 0, -1, 0),
    Among("sün", 0, -1, 0),
];
static A_14: &[Among] =
    &[Among("iz", 0, -1, 0), Among("uz", 0, -1, 0), Among("ız", 0, -1, 0), Among("üz", 0, -1, 0)];
static A_15: &[Among] = &[
    Among("siniz", 0, -1, 0),
    Among("sunuz", 0, -1, 0),
    Among("sınız", 0, -1, 0),
    Among("sünüz", 0, -1, 0),
];
static A_16: &[Among] = &[Among("lar", 0, -1, 0), Among("ler", 0, -1, 0)];
static A_17: &[Among] = &[
    Among("niz", 0, -1, 0),
    Among("nuz", 0, -1, 0),
    Among("nız", 0, -1, 0),
    Among("nüz", 0, -1, 0),
];
static A_18: &[Among] = &[
    Among("dir", 0, -1, 0),
    Among("tir", 0, -1, 0),
    Among("dur", 0, -1, 0),
    Among("tur", 0, -1, 0),
    Among("dır", 0, -1, 0),
    Among("tır", 0, -1, 0),
    Among("dür", 0, -1, 0),
    Among("tür", 0, -1, 0),
];
static A_19: &[Among] = &[Among("casına", 0, -1, 0), Among("cesine", 0, -1, 0)];
static A_20: &[Among] = &[
    Among("di", 0, -1, 0),
    Among("ti", 0, -1, 0),
    Among("dik", 0, -1, 0),
    Among("tik", 0, -1, 0),
    Among("duk", 0, -1, 0),
    Among("tuk", 0, -1, 0),
    Among("dık", 0, -1, 0),
    Among("tık", 0, -1, 0),
    Among("dük", 0, -1, 0),
    Among("tük", 0, -1, 0),
    Among("dim", 0, -1, 0),
    Among("tim", 0, -1, 0),
    Among("dum", 0, -1, 0),
    Among("tum", 0, -1, 0),
    Among("dım", 0, -1, 0),
    Among("tım", 0, -1, 0),
    Among("düm", 0, -1, 0),
    Among("tüm", 0, -1, 0),
    Among("din", 0, -1, 0),
    Among("tin", 0, -1, 0),
    Among("dun", 0, -1, 0),
    Among("tun", 0, -1, 0),
    Among("dın", 0, -1, 0),
    Among("tın", 0, -1, 0),
    Among("dün", 0, -1, 0),
    Among("tün", 0, -1, 0),
    Among("du", 0, -1, 0),
    Among("tu", 0, -1, 0),
    Among("dı", 0, -1, 0),
    Among("tı", 0, -1, 0),
    Among("dü", 0, -1, 0),
    Among("tü", 0, -1, 0),
];
static A_21: &[Among] = &[
    Among("sa", 0, -1, 0),
    Among("se", 0, -1, 0),
    Among("sak", 0, -1, 0),
    Among("sek", 0, -1, 0),
    Among("sam", 0, -1, 0),
    Among("sem", 0, -1, 0),
    Among("san", 0, -1, 0),
    Among("sen", 0, -1, 0),
];
static A_22: &[Among] = &[
    Among("miş", 0, -1, 0),
    Among("muş", 0, -1, 0),
    Among("mış", 0, -1, 0),
    Among("müş", 0, -1, 0),
];
static A_23: &[Among] =
    &[Among("b", 0, 1, 0), Among("c", 0, 2, 0), Among("d", 0, 3, 0), Among("ğ", 0, 4, 0)];
static G_VOWEL: &[u8] =
    &[17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 8, 0, 0, 0, 0, 0, 0, 1];
static G_U: &[u8] =
    &[1, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 1];
static G_VOWEL1: &[u8] =
    &[1, 64, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
static G_VOWEL2: &[u8] = &[17, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 130];
static G_VOWEL3: &[u8] =
    &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
static G_VOWEL4: &[u8] = &[17];
static G_VOWEL5: &[u8] = &[65];
static G_VOWEL6: &[u8] = &[65];

#[derive(Default)]
struct Local {
    b_continue_stemming_noun_suffixes: bool,
}

fn r_check_vowel_harmony(z: &mut Word) -> Stem {
    {
        let v_1 = z.l - z.c;
        if z.outside_back(G_VOWEL, 97, 305, true) < 0 {
            return Ok(false);
        }
        'once1: {
            let v_2 = z.l - z.c;
            'lab0: {
                if z.c <= z.lb || z.at(z.c - 1) != b'a' {
                    break 'lab0;
                }
                z.c -= 1;
                if z.outside_back(G_VOWEL1, 97, 305, true) < 0 {
                    break 'lab0;
                }
                break 'once1;
            }
            z.c = z.l - v_2;
            'lab1: {
                if z.c <= z.lb || z.at(z.c - 1) != b'e' {
                    break 'lab1;
                }
                z.c -= 1;
                if z.outside_back(G_VOWEL2, 101, 252, true) < 0 {
                    break 'lab1;
                }
                break 'once1;
            }
            z.c = z.l - v_2;
            'lab2: {
                if !z.ends("ı") {
                    break 'lab2;
                }
                if z.outside_back(G_VOWEL3, 97, 305, true) < 0 {
                    break 'lab2;
                }
                break 'once1;
            }
            z.c = z.l - v_2;
            'lab3: {
                if z.c <= z.lb || z.at(z.c - 1) != b'i' {
                    break 'lab3;
                }
                z.c -= 1;
                if z.outside_back(G_VOWEL4, 101, 105, true) < 0 {
                    break 'lab3;
                }
                break 'once1;
            }
            z.c = z.l - v_2;
            'lab4: {
                if z.c <= z.lb || z.at(z.c - 1) != b'o' {
                    break 'lab4;
                }
                z.c -= 1;
                if z.outside_back(G_VOWEL5, 111, 117, true) < 0 {
                    break 'lab4;
                }
                break 'once1;
            }
            z.c = z.l - v_2;
            'lab5: {
                if !z.ends("ö") {
                    break 'lab5;
                }
                if z.outside_back(G_VOWEL6, 246, 252, true) < 0 {
                    break 'lab5;
                }
                break 'once1;
            }
            z.c = z.l - v_2;
            'lab6: {
                if z.c <= z.lb || z.at(z.c - 1) != b'u' {
                    break 'lab6;
                }
                z.c -= 1;
                if z.outside_back(G_VOWEL5, 111, 117, true) < 0 {
                    break 'lab6;
                }
                break 'once1;
            }
            z.c = z.l - v_2;
            if !z.ends("ü") {
                return Ok(false);
            }
            if z.outside_back(G_VOWEL6, 246, 252, true) < 0 {
                return Ok(false);
            }
        }
        z.c = z.l - v_1;
    }
    Ok(true)
}

fn r_mark_suffix_with_optional_n_consonant(z: &mut Word) -> Stem {
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.c <= z.lb || z.at(z.c - 1) != b'n' {
                break 'lab0;
            }
            z.c -= 1;
            {
                let v_2 = z.l - z.c;
                if z.inside_back(G_VOWEL, 97, 305, false) != 0 {
                    break 'lab0;
                }
                z.c = z.l - v_2;
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        {
            let v_3 = z.l - z.c;
            'lab1: {
                if z.c <= z.lb || z.at(z.c - 1) != b'n' {
                    break 'lab1;
                }
                z.c -= 1;
                return Ok(false);
            }
            z.c = z.l - v_3;
        }
        {
            let v_4 = z.l - z.c;
            {
                let ret = z.skip_back(1);
                if ret < 0 {
                    return Ok(false);
                }
                z.c = ret;
            }
            if z.inside_back(G_VOWEL, 97, 305, false) != 0 {
                return Ok(false);
            }
            z.c = z.l - v_4;
        }
    }
    Ok(true)
}

fn r_mark_suffix_with_optional_s_consonant(z: &mut Word) -> Stem {
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.c <= z.lb || z.at(z.c - 1) != b's' {
                break 'lab0;
            }
            z.c -= 1;
            {
                let v_2 = z.l - z.c;
                if z.inside_back(G_VOWEL, 97, 305, false) != 0 {
                    break 'lab0;
                }
                z.c = z.l - v_2;
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        {
            let v_3 = z.l - z.c;
            'lab1: {
                if z.c <= z.lb || z.at(z.c - 1) != b's' {
                    break 'lab1;
                }
                z.c -= 1;
                return Ok(false);
            }
            z.c = z.l - v_3;
        }
        {
            let v_4 = z.l - z.c;
            {
                let ret = z.skip_back(1);
                if ret < 0 {
                    return Ok(false);
                }
                z.c = ret;
            }
            if z.inside_back(G_VOWEL, 97, 305, false) != 0 {
                return Ok(false);
            }
            z.c = z.l - v_4;
        }
    }
    Ok(true)
}

fn r_mark_suffix_with_optional_y_consonant(z: &mut Word) -> Stem {
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.c <= z.lb || z.at(z.c - 1) != b'y' {
                break 'lab0;
            }
            z.c -= 1;
            {
                let v_2 = z.l - z.c;
                if z.inside_back(G_VOWEL, 97, 305, false) != 0 {
                    break 'lab0;
                }
                z.c = z.l - v_2;
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        {
            let v_3 = z.l - z.c;
            'lab1: {
                if z.c <= z.lb || z.at(z.c - 1) != b'y' {
                    break 'lab1;
                }
                z.c -= 1;
                return Ok(false);
            }
            z.c = z.l - v_3;
        }
        {
            let v_4 = z.l - z.c;
            {
                let ret = z.skip_back(1);
                if ret < 0 {
                    return Ok(false);
                }
                z.c = ret;
            }
            if z.inside_back(G_VOWEL, 97, 305, false) != 0 {
                return Ok(false);
            }
            z.c = z.l - v_4;
        }
    }
    Ok(true)
}

fn r_mark_suffix_with_optional_u_vowel(z: &mut Word) -> Stem {
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.inside_back(G_U, 105, 305, false) != 0 {
                break 'lab0;
            }
            {
                let v_2 = z.l - z.c;
                if z.outside_back(G_VOWEL, 97, 305, false) != 0 {
                    break 'lab0;
                }
                z.c = z.l - v_2;
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        {
            let v_3 = z.l - z.c;
            'lab1: {
                if z.inside_back(G_U, 105, 305, false) != 0 {
                    break 'lab1;
                }
                return Ok(false);
            }
            z.c = z.l - v_3;
        }
        {
            let v_4 = z.l - z.c;
            {
                let ret = z.skip_back(1);
                if ret < 0 {
                    return Ok(false);
                }
                z.c = ret;
            }
            if z.outside_back(G_VOWEL, 97, 305, false) != 0 {
                return Ok(false);
            }
            z.c = z.l - v_4;
        }
    }
    Ok(true)
}

fn r_mark_possessives(z: &mut Word) -> Stem {
    if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((67133440 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    if z.among_back(A_0) == 0 {
        return Ok(false);
    }
    r_mark_suffix_with_optional_u_vowel(z)
}

fn r_mark_su(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.inside_back(G_U, 105, 305, false) != 0 {
        return Ok(false);
    }
    r_mark_suffix_with_optional_s_consonant(z)
}

fn r_mark_lari(z: &mut Word) -> Stem {
    if z.c - 3 <= z.lb || (z.at(z.c - 1) != 105 && z.at(z.c - 1) != 177) {
        return Ok(false);
    }
    Ok(z.among_back(A_1) != 0)
}

fn r_mark_yu(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.inside_back(G_U, 105, 305, false) != 0 {
        return Ok(false);
    }
    r_mark_suffix_with_optional_y_consonant(z)
}

fn r_mark_nu(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    Ok(z.among_back(A_2) != 0)
}

fn r_mark_nun(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 1 <= z.lb || z.at(z.c - 1) != 110 {
        return Ok(false);
    }
    if z.among_back(A_3) == 0 {
        return Ok(false);
    }
    r_mark_suffix_with_optional_n_consonant(z)
}

fn r_mark_ya(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c <= z.lb || (z.at(z.c - 1) != 97 && z.at(z.c - 1) != 101) {
        return Ok(false);
    }
    z.c -= 1;
    r_mark_suffix_with_optional_y_consonant(z)
}

fn r_mark_na(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 97 && z.at(z.c - 1) != 101) {
        return Ok(false);
    }
    Ok(z.among_back(A_5) != 0)
}

fn r_mark_da(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 97 && z.at(z.c - 1) != 101) {
        return Ok(false);
    }
    Ok(z.among_back(A_6) != 0)
}

fn r_mark_nda(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 2 <= z.lb || (z.at(z.c - 1) != 97 && z.at(z.c - 1) != 101) {
        return Ok(false);
    }
    Ok(z.among_back(A_7) != 0)
}

fn r_mark_dan(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 2 <= z.lb || z.at(z.c - 1) != 110 {
        return Ok(false);
    }
    Ok(z.among_back(A_8) != 0)
}

fn r_mark_ndan(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 3 <= z.lb || z.at(z.c - 1) != 110 {
        return Ok(false);
    }
    Ok(z.among_back(A_9) != 0)
}

fn r_mark_yla(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 97 && z.at(z.c - 1) != 101) {
        return Ok(false);
    }
    if z.among_back(A_10) == 0 {
        return Ok(false);
    }
    r_mark_suffix_with_optional_y_consonant(z)
}

fn r_mark_ki(z: &mut Word) -> Stem {
    Ok(z.ends("ki"))
}

fn r_mark_nca(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 1 <= z.lb || (z.at(z.c - 1) != 97 && z.at(z.c - 1) != 101) {
        return Ok(false);
    }
    if z.among_back(A_11) == 0 {
        return Ok(false);
    }
    r_mark_suffix_with_optional_n_consonant(z)
}

fn r_mark_yum(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 1 <= z.lb || z.at(z.c - 1) != 109 {
        return Ok(false);
    }
    if z.among_back(A_12) == 0 {
        return Ok(false);
    }
    r_mark_suffix_with_optional_y_consonant(z)
}

fn r_mark_sun(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 2 <= z.lb || z.at(z.c - 1) != 110 {
        return Ok(false);
    }
    Ok(z.among_back(A_13) != 0)
}

fn r_mark_yuz(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 1 <= z.lb || z.at(z.c - 1) != 122 {
        return Ok(false);
    }
    if z.among_back(A_14) == 0 {
        return Ok(false);
    }
    r_mark_suffix_with_optional_y_consonant(z)
}

fn r_mark_sunuz(z: &mut Word) -> Stem {
    if z.c - 4 <= z.lb || z.at(z.c - 1) != 122 {
        return Ok(false);
    }
    Ok(z.among_back(A_15) != 0)
}

fn r_mark_lar(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 2 <= z.lb || z.at(z.c - 1) != 114 {
        return Ok(false);
    }
    Ok(z.among_back(A_16) != 0)
}

fn r_mark_nuz(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 2 <= z.lb || z.at(z.c - 1) != 122 {
        return Ok(false);
    }
    Ok(z.among_back(A_17) != 0)
}

fn r_mark_dur(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 2 <= z.lb || z.at(z.c - 1) != 114 {
        return Ok(false);
    }
    Ok(z.among_back(A_18) != 0)
}

fn r_mark_casina(z: &mut Word) -> Stem {
    if z.c - 5 <= z.lb || (z.at(z.c - 1) != 97 && z.at(z.c - 1) != 101) {
        return Ok(false);
    }
    Ok(z.among_back(A_19) != 0)
}

fn r_mark_ydu(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.among_back(A_20) == 0 {
        return Ok(false);
    }
    r_mark_suffix_with_optional_y_consonant(z)
}

fn r_mark_ysa(z: &mut Word) -> Stem {
    if z.c - 1 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((26658 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    if z.among_back(A_21) == 0 {
        return Ok(false);
    }
    r_mark_suffix_with_optional_y_consonant(z)
}

fn r_mark_ymus_(z: &mut Word) -> Stem {
    if !r_check_vowel_harmony(z)? {
        return Ok(false);
    }
    if z.c - 3 <= z.lb || z.at(z.c - 1) != 159 {
        return Ok(false);
    }
    if z.among_back(A_22) == 0 {
        return Ok(false);
    }
    r_mark_suffix_with_optional_y_consonant(z)
}

fn r_mark_yken(z: &mut Word) -> Stem {
    if !z.ends("ken") {
        return Ok(false);
    }
    r_mark_suffix_with_optional_y_consonant(z)
}

fn r_stem_nominal_verb_suffixes(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    l.b_continue_stemming_noun_suffixes = true;
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            'once2: {
                let v_2 = z.l - z.c;
                'lab1: {
                    if !r_mark_ymus_(z)? {
                        break 'lab1;
                    }
                    break 'once2;
                }
                z.c = z.l - v_2;
                'lab2: {
                    if !r_mark_ydu(z)? {
                        break 'lab2;
                    }
                    break 'once2;
                }
                z.c = z.l - v_2;
                'lab3: {
                    if !r_mark_ysa(z)? {
                        break 'lab3;
                    }
                    break 'once2;
                }
                z.c = z.l - v_2;
                if !r_mark_yken(z)? {
                    break 'lab0;
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        'lab4: {
            if !r_mark_casina(z)? {
                break 'lab4;
            }
            'once3: {
                let v_3 = z.l - z.c;
                'lab5: {
                    if !r_mark_sunuz(z)? {
                        break 'lab5;
                    }
                    break 'once3;
                }
                z.c = z.l - v_3;
                'lab6: {
                    if !r_mark_lar(z)? {
                        break 'lab6;
                    }
                    break 'once3;
                }
                z.c = z.l - v_3;
                'lab7: {
                    if !r_mark_yum(z)? {
                        break 'lab7;
                    }
                    break 'once3;
                }
                z.c = z.l - v_3;
                'lab8: {
                    if !r_mark_sun(z)? {
                        break 'lab8;
                    }
                    break 'once3;
                }
                z.c = z.l - v_3;
                'lab9: {
                    if !r_mark_yuz(z)? {
                        break 'lab9;
                    }
                    break 'once3;
                }
                z.c = z.l - v_3;
            }
            if !r_mark_ymus_(z)? {
                break 'lab4;
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        'lab10: {
            if !r_mark_lar(z)? {
                break 'lab10;
            }
            z.bra = z.c;
            z.delete()?;
            {
                let v_4 = z.l - z.c;
                z.ket = z.c;
                'lab11: {
                    'once4: {
                        let v_5 = z.l - z.c;
                        'lab12: {
                            if !r_mark_dur(z)? {
                                break 'lab12;
                            }
                            break 'once4;
                        }
                        z.c = z.l - v_5;
                        'lab13: {
                            if !r_mark_ydu(z)? {
                                break 'lab13;
                            }
                            break 'once4;
                        }
                        z.c = z.l - v_5;
                        'lab14: {
                            if !r_mark_ysa(z)? {
                                break 'lab14;
                            }
                            break 'once4;
                        }
                        z.c = z.l - v_5;
                        if !r_mark_ymus_(z)? {
                            z.c = z.l - v_4;
                            break 'lab11;
                        }
                    }
                }
            }
            l.b_continue_stemming_noun_suffixes = false;
            break 'once1;
        }
        z.c = z.l - v_1;
        'lab15: {
            if !r_mark_nuz(z)? {
                break 'lab15;
            }
            'once5: {
                let v_6 = z.l - z.c;
                'lab16: {
                    if !r_mark_ydu(z)? {
                        break 'lab16;
                    }
                    break 'once5;
                }
                z.c = z.l - v_6;
                if !r_mark_ysa(z)? {
                    break 'lab15;
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        'lab17: {
            'once6: {
                let v_7 = z.l - z.c;
                'lab18: {
                    if !r_mark_sunuz(z)? {
                        break 'lab18;
                    }
                    break 'once6;
                }
                z.c = z.l - v_7;
                'lab19: {
                    if !r_mark_yuz(z)? {
                        break 'lab19;
                    }
                    break 'once6;
                }
                z.c = z.l - v_7;
                'lab20: {
                    if !r_mark_sun(z)? {
                        break 'lab20;
                    }
                    break 'once6;
                }
                z.c = z.l - v_7;
                if !r_mark_yum(z)? {
                    break 'lab17;
                }
            }
            z.bra = z.c;
            z.delete()?;
            {
                let v_8 = z.l - z.c;
                z.ket = z.c;
                'lab21: {
                    if !r_mark_ymus_(z)? {
                        z.c = z.l - v_8;
                        break 'lab21;
                    }
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        if !r_mark_dur(z)? {
            return Ok(false);
        }
        z.bra = z.c;
        z.delete()?;
        {
            let v_9 = z.l - z.c;
            z.ket = z.c;
            'once7: {
                let v_10 = z.l - z.c;
                'lab23: {
                    if !r_mark_sunuz(z)? {
                        break 'lab23;
                    }
                    break 'once7;
                }
                z.c = z.l - v_10;
                'lab24: {
                    if !r_mark_lar(z)? {
                        break 'lab24;
                    }
                    break 'once7;
                }
                z.c = z.l - v_10;
                'lab25: {
                    if !r_mark_yum(z)? {
                        break 'lab25;
                    }
                    break 'once7;
                }
                z.c = z.l - v_10;
                'lab26: {
                    if !r_mark_sun(z)? {
                        break 'lab26;
                    }
                    break 'once7;
                }
                z.c = z.l - v_10;
                'lab27: {
                    if !r_mark_yuz(z)? {
                        break 'lab27;
                    }
                    break 'once7;
                }
                z.c = z.l - v_10;
            }
            'lab22: {
                if !r_mark_ymus_(z)? {
                    z.c = z.l - v_9;
                    break 'lab22;
                }
            }
        }
    }
    z.bra = z.c;
    z.delete()?;
    Ok(true)
}

fn r_stem_suffix_chain_before_ki(z: &mut Word) -> Stem {
    z.ket = z.c;
    if !r_mark_ki(z)? {
        return Ok(false);
    }
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            if !r_mark_da(z)? {
                break 'lab0;
            }
            z.bra = z.c;
            z.delete()?;
            {
                let v_2 = z.l - z.c;
                z.ket = z.c;
                'lab1: {
                    'once2: {
                        let v_3 = z.l - z.c;
                        'lab2: {
                            if !r_mark_lar(z)? {
                                break 'lab2;
                            }
                            z.bra = z.c;
                            z.delete()?;
                            {
                                let v_4 = z.l - z.c;
                                'lab3: {
                                    if !r_stem_suffix_chain_before_ki(z)? {
                                        z.c = z.l - v_4;
                                        break 'lab3;
                                    }
                                }
                            }
                            break 'once2;
                        }
                        z.c = z.l - v_3;
                        if !r_mark_possessives(z)? {
                            z.c = z.l - v_2;
                            break 'lab1;
                        }
                        z.bra = z.c;
                        z.delete()?;
                        {
                            let v_5 = z.l - z.c;
                            z.ket = z.c;
                            'lab4: {
                                if !r_mark_lar(z)? {
                                    z.c = z.l - v_5;
                                    break 'lab4;
                                }
                                z.bra = z.c;
                                z.delete()?;
                                if !r_stem_suffix_chain_before_ki(z)? {
                                    z.c = z.l - v_5;
                                    break 'lab4;
                                }
                            }
                        }
                    }
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        'lab5: {
            if !r_mark_nun(z)? {
                break 'lab5;
            }
            z.bra = z.c;
            z.delete()?;
            {
                let v_6 = z.l - z.c;
                z.ket = z.c;
                'lab6: {
                    'once3: {
                        let v_7 = z.l - z.c;
                        'lab7: {
                            if !r_mark_lari(z)? {
                                break 'lab7;
                            }
                            z.bra = z.c;
                            z.delete()?;
                            break 'once3;
                        }
                        z.c = z.l - v_7;
                        z.ket = z.c;
                        'lab8: {
                            'once4: {
                                let v_8 = z.l - z.c;
                                'lab9: {
                                    if !r_mark_possessives(z)? {
                                        break 'lab9;
                                    }
                                    break 'once4;
                                }
                                z.c = z.l - v_8;
                                if !r_mark_su(z)? {
                                    break 'lab8;
                                }
                            }
                            z.bra = z.c;
                            z.delete()?;
                            {
                                let v_9 = z.l - z.c;
                                z.ket = z.c;
                                'lab10: {
                                    if !r_mark_lar(z)? {
                                        z.c = z.l - v_9;
                                        break 'lab10;
                                    }
                                    z.bra = z.c;
                                    z.delete()?;
                                    if !r_stem_suffix_chain_before_ki(z)? {
                                        z.c = z.l - v_9;
                                        break 'lab10;
                                    }
                                }
                            }
                            break 'once3;
                        }
                        z.c = z.l - v_7;
                        if !r_stem_suffix_chain_before_ki(z)? {
                            z.c = z.l - v_6;
                            break 'lab6;
                        }
                    }
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        if !r_mark_nda(z)? {
            return Ok(false);
        }
        'once5: {
            let v_10 = z.l - z.c;
            'lab11: {
                if !r_mark_lari(z)? {
                    break 'lab11;
                }
                z.bra = z.c;
                z.delete()?;
                break 'once5;
            }
            z.c = z.l - v_10;
            'lab12: {
                if !r_mark_su(z)? {
                    break 'lab12;
                }
                z.bra = z.c;
                z.delete()?;
                {
                    let v_11 = z.l - z.c;
                    z.ket = z.c;
                    'lab13: {
                        if !r_mark_lar(z)? {
                            z.c = z.l - v_11;
                            break 'lab13;
                        }
                        z.bra = z.c;
                        z.delete()?;
                        if !r_stem_suffix_chain_before_ki(z)? {
                            z.c = z.l - v_11;
                            break 'lab13;
                        }
                    }
                }
                break 'once5;
            }
            z.c = z.l - v_10;
            if !r_stem_suffix_chain_before_ki(z)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn r_stem_noun_suffixes(z: &mut Word) -> Stem {
    'once1: {
        let v_1 = z.l - z.c;
        z.ket = z.c;
        'lab0: {
            if !r_mark_lar(z)? {
                break 'lab0;
            }
            z.bra = z.c;
            z.delete()?;
            {
                let v_2 = z.l - z.c;
                'lab1: {
                    if !r_stem_suffix_chain_before_ki(z)? {
                        z.c = z.l - v_2;
                        break 'lab1;
                    }
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        'lab2: {
            if !r_mark_nca(z)? {
                break 'lab2;
            }
            z.bra = z.c;
            z.delete()?;
            {
                let v_3 = z.l - z.c;
                'lab3: {
                    'once2: {
                        let v_4 = z.l - z.c;
                        z.ket = z.c;
                        'lab4: {
                            if !r_mark_lari(z)? {
                                break 'lab4;
                            }
                            z.bra = z.c;
                            z.delete()?;
                            break 'once2;
                        }
                        z.c = z.l - v_4;
                        z.ket = z.c;
                        'lab5: {
                            'once3: {
                                let v_5 = z.l - z.c;
                                'lab6: {
                                    if !r_mark_possessives(z)? {
                                        break 'lab6;
                                    }
                                    break 'once3;
                                }
                                z.c = z.l - v_5;
                                if !r_mark_su(z)? {
                                    break 'lab5;
                                }
                            }
                            z.bra = z.c;
                            z.delete()?;
                            {
                                let v_6 = z.l - z.c;
                                z.ket = z.c;
                                'lab7: {
                                    if !r_mark_lar(z)? {
                                        z.c = z.l - v_6;
                                        break 'lab7;
                                    }
                                    z.bra = z.c;
                                    z.delete()?;
                                    if !r_stem_suffix_chain_before_ki(z)? {
                                        z.c = z.l - v_6;
                                        break 'lab7;
                                    }
                                }
                            }
                            break 'once2;
                        }
                        z.c = z.l - v_4;
                        z.ket = z.c;
                        if !r_mark_lar(z)? {
                            z.c = z.l - v_3;
                            break 'lab3;
                        }
                        z.bra = z.c;
                        z.delete()?;
                        if !r_stem_suffix_chain_before_ki(z)? {
                            z.c = z.l - v_3;
                            break 'lab3;
                        }
                    }
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        'lab8: {
            'once4: {
                let v_7 = z.l - z.c;
                'lab9: {
                    if !r_mark_nda(z)? {
                        break 'lab9;
                    }
                    break 'once4;
                }
                z.c = z.l - v_7;
                if !r_mark_na(z)? {
                    break 'lab8;
                }
            }
            'once5: {
                let v_8 = z.l - z.c;
                'lab10: {
                    if !r_mark_lari(z)? {
                        break 'lab10;
                    }
                    z.bra = z.c;
                    z.delete()?;
                    break 'once5;
                }
                z.c = z.l - v_8;
                'lab11: {
                    if !r_mark_su(z)? {
                        break 'lab11;
                    }
                    z.bra = z.c;
                    z.delete()?;
                    {
                        let v_9 = z.l - z.c;
                        z.ket = z.c;
                        'lab12: {
                            if !r_mark_lar(z)? {
                                z.c = z.l - v_9;
                                break 'lab12;
                            }
                            z.bra = z.c;
                            z.delete()?;
                            if !r_stem_suffix_chain_before_ki(z)? {
                                z.c = z.l - v_9;
                                break 'lab12;
                            }
                        }
                    }
                    break 'once5;
                }
                z.c = z.l - v_8;
                if !r_stem_suffix_chain_before_ki(z)? {
                    break 'lab8;
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        'lab13: {
            'once6: {
                let v_10 = z.l - z.c;
                'lab14: {
                    if !r_mark_ndan(z)? {
                        break 'lab14;
                    }
                    break 'once6;
                }
                z.c = z.l - v_10;
                if !r_mark_nu(z)? {
                    break 'lab13;
                }
            }
            'once7: {
                let v_11 = z.l - z.c;
                'lab15: {
                    if !r_mark_su(z)? {
                        break 'lab15;
                    }
                    z.bra = z.c;
                    z.delete()?;
                    {
                        let v_12 = z.l - z.c;
                        z.ket = z.c;
                        'lab16: {
                            if !r_mark_lar(z)? {
                                z.c = z.l - v_12;
                                break 'lab16;
                            }
                            z.bra = z.c;
                            z.delete()?;
                            if !r_stem_suffix_chain_before_ki(z)? {
                                z.c = z.l - v_12;
                                break 'lab16;
                            }
                        }
                    }
                    break 'once7;
                }
                z.c = z.l - v_11;
                if !r_mark_lari(z)? {
                    break 'lab13;
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        'lab17: {
            if !r_mark_dan(z)? {
                break 'lab17;
            }
            z.bra = z.c;
            z.delete()?;
            {
                let v_13 = z.l - z.c;
                z.ket = z.c;
                'lab18: {
                    'once8: {
                        let v_14 = z.l - z.c;
                        'lab19: {
                            if !r_mark_possessives(z)? {
                                break 'lab19;
                            }
                            z.bra = z.c;
                            z.delete()?;
                            {
                                let v_15 = z.l - z.c;
                                z.ket = z.c;
                                'lab20: {
                                    if !r_mark_lar(z)? {
                                        z.c = z.l - v_15;
                                        break 'lab20;
                                    }
                                    z.bra = z.c;
                                    z.delete()?;
                                    if !r_stem_suffix_chain_before_ki(z)? {
                                        z.c = z.l - v_15;
                                        break 'lab20;
                                    }
                                }
                            }
                            break 'once8;
                        }
                        z.c = z.l - v_14;
                        'lab21: {
                            if !r_mark_lar(z)? {
                                break 'lab21;
                            }
                            z.bra = z.c;
                            z.delete()?;
                            {
                                let v_16 = z.l - z.c;
                                'lab22: {
                                    if !r_stem_suffix_chain_before_ki(z)? {
                                        z.c = z.l - v_16;
                                        break 'lab22;
                                    }
                                }
                            }
                            break 'once8;
                        }
                        z.c = z.l - v_14;
                        if !r_stem_suffix_chain_before_ki(z)? {
                            z.c = z.l - v_13;
                            break 'lab18;
                        }
                    }
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        'lab23: {
            'once9: {
                let v_17 = z.l - z.c;
                'lab24: {
                    if !r_mark_nun(z)? {
                        break 'lab24;
                    }
                    break 'once9;
                }
                z.c = z.l - v_17;
                if !r_mark_yla(z)? {
                    break 'lab23;
                }
            }
            z.bra = z.c;
            z.delete()?;
            {
                let v_18 = z.l - z.c;
                'lab25: {
                    'once10: {
                        let v_19 = z.l - z.c;
                        z.ket = z.c;
                        'lab26: {
                            if !r_mark_lar(z)? {
                                break 'lab26;
                            }
                            z.bra = z.c;
                            z.delete()?;
                            if !r_stem_suffix_chain_before_ki(z)? {
                                break 'lab26;
                            }
                            break 'once10;
                        }
                        z.c = z.l - v_19;
                        z.ket = z.c;
                        'lab27: {
                            'once11: {
                                let v_20 = z.l - z.c;
                                'lab28: {
                                    if !r_mark_possessives(z)? {
                                        break 'lab28;
                                    }
                                    break 'once11;
                                }
                                z.c = z.l - v_20;
                                if !r_mark_su(z)? {
                                    break 'lab27;
                                }
                            }
                            z.bra = z.c;
                            z.delete()?;
                            {
                                let v_21 = z.l - z.c;
                                z.ket = z.c;
                                'lab29: {
                                    if !r_mark_lar(z)? {
                                        z.c = z.l - v_21;
                                        break 'lab29;
                                    }
                                    z.bra = z.c;
                                    z.delete()?;
                                    if !r_stem_suffix_chain_before_ki(z)? {
                                        z.c = z.l - v_21;
                                        break 'lab29;
                                    }
                                }
                            }
                            break 'once10;
                        }
                        z.c = z.l - v_19;
                        if !r_stem_suffix_chain_before_ki(z)? {
                            z.c = z.l - v_18;
                            break 'lab25;
                        }
                    }
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        'lab30: {
            if !r_mark_lari(z)? {
                break 'lab30;
            }
            z.bra = z.c;
            z.delete()?;
            break 'once1;
        }
        z.c = z.l - v_1;
        'lab31: {
            if !r_stem_suffix_chain_before_ki(z)? {
                break 'lab31;
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        'lab32: {
            'once12: {
                let v_22 = z.l - z.c;
                'lab33: {
                    if !r_mark_da(z)? {
                        break 'lab33;
                    }
                    break 'once12;
                }
                z.c = z.l - v_22;
                'lab34: {
                    if !r_mark_yu(z)? {
                        break 'lab34;
                    }
                    break 'once12;
                }
                z.c = z.l - v_22;
                if !r_mark_ya(z)? {
                    break 'lab32;
                }
            }
            z.bra = z.c;
            z.delete()?;
            {
                let v_23 = z.l - z.c;
                z.ket = z.c;
                'lab35: {
                    'once13: {
                        let v_24 = z.l - z.c;
                        'lab36: {
                            if !r_mark_possessives(z)? {
                                break 'lab36;
                            }
                            z.bra = z.c;
                            z.delete()?;
                            {
                                let v_25 = z.l - z.c;
                                z.ket = z.c;
                                'lab37: {
                                    if !r_mark_lar(z)? {
                                        z.c = z.l - v_25;
                                        break 'lab37;
                                    }
                                }
                            }
                            break 'once13;
                        }
                        z.c = z.l - v_24;
                        if !r_mark_lar(z)? {
                            z.c = z.l - v_23;
                            break 'lab35;
                        }
                    }
                    z.bra = z.c;
                    z.delete()?;
                    z.ket = z.c;
                    if !r_stem_suffix_chain_before_ki(z)? {
                        z.c = z.l - v_23;
                        break 'lab35;
                    }
                }
            }
            break 'once1;
        }
        z.c = z.l - v_1;
        z.ket = z.c;
        'once14: {
            let v_26 = z.l - z.c;
            'lab38: {
                if !r_mark_possessives(z)? {
                    break 'lab38;
                }
                break 'once14;
            }
            z.c = z.l - v_26;
            if !r_mark_su(z)? {
                return Ok(false);
            }
        }
        z.bra = z.c;
        z.delete()?;
        {
            let v_27 = z.l - z.c;
            z.ket = z.c;
            'lab39: {
                if !r_mark_lar(z)? {
                    z.c = z.l - v_27;
                    break 'lab39;
                }
                z.bra = z.c;
                z.delete()?;
                if !r_stem_suffix_chain_before_ki(z)? {
                    z.c = z.l - v_27;
                    break 'lab39;
                }
            }
        }
    }
    Ok(true)
}

fn r_post_process_last_consonants(z: &mut Word) -> Stem {
    z.ket = z.c;
    let among_var = z.among_back(A_23);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.replace("p")?;
        }
        2 => {
            z.replace("ç")?;
        }
        3 => {
            z.replace("t")?;
        }
        4 => {
            z.replace("k")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_append_u_to_stems_ending_with_d_or_g(z: &mut Word) -> Stem {
    z.ket = z.c;
    z.bra = z.c;
    'once1: {
        let v_1 = z.l - z.c;
        'lab0: {
            if z.c <= z.lb || z.at(z.c - 1) != b'd' {
                break 'lab0;
            }
            z.c -= 1;
            break 'once1;
        }
        z.c = z.l - v_1;
        if z.c <= z.lb || z.at(z.c - 1) != b'g' {
            return Ok(false);
        }
        z.c -= 1;
    }
    if z.outside_back(G_VOWEL, 97, 305, true) < 0 {
        return Ok(false);
    }
    'once2: {
        let v_2 = z.l - z.c;
        'lab1: {
            'once3: {
                let v_3 = z.l - z.c;
                'lab2: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'a' {
                        break 'lab2;
                    }
                    z.c -= 1;
                    break 'once3;
                }
                z.c = z.l - v_3;
                if !z.ends("ı") {
                    break 'lab1;
                }
            }
            z.replace("ı")?;
            break 'once2;
        }
        z.c = z.l - v_2;
        'lab3: {
            'once4: {
                let v_4 = z.l - z.c;
                'lab4: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'e' {
                        break 'lab4;
                    }
                    z.c -= 1;
                    break 'once4;
                }
                z.c = z.l - v_4;
                if z.c <= z.lb || z.at(z.c - 1) != b'i' {
                    break 'lab3;
                }
                z.c -= 1;
            }
            z.replace("i")?;
            break 'once2;
        }
        z.c = z.l - v_2;
        'lab5: {
            'once5: {
                let v_5 = z.l - z.c;
                'lab6: {
                    if z.c <= z.lb || z.at(z.c - 1) != b'o' {
                        break 'lab6;
                    }
                    z.c -= 1;
                    break 'once5;
                }
                z.c = z.l - v_5;
                if z.c <= z.lb || z.at(z.c - 1) != b'u' {
                    break 'lab5;
                }
                z.c -= 1;
            }
            z.replace("u")?;
            break 'once2;
        }
        z.c = z.l - v_2;
        'once6: {
            let v_6 = z.l - z.c;
            'lab7: {
                if !z.ends("ö") {
                    break 'lab7;
                }
                break 'once6;
            }
            z.c = z.l - v_6;
            if !z.ends("ü") {
                return Ok(false);
            }
        }
        z.replace("ü")?;
    }
    Ok(true)
}

fn r_is_reserved_word(z: &mut Word) -> Stem {
    if !z.ends("ad") {
        return Ok(false);
    }
    {
        let v_1 = z.l - z.c;
        'lab0: {
            if !z.ends("soy") {
                z.c = z.l - v_1;
                break 'lab0;
            }
        }
    }
    if z.c > z.lb {
        return Ok(false);
    }
    Ok(true)
}

fn r_remove_proper_noun_suffix(z: &mut Word) -> Stem {
    {
        let v_1 = z.c;
        z.bra = z.c;
        'lab0: {
            'loop1: loop {
                let v_2 = z.c;
                'lab1: {
                    {
                        let v_3 = z.c;
                        'lab2: {
                            if z.c == z.l || z.at(z.c) != b'\'' {
                                break 'lab2;
                            }
                            z.c += 1;
                            break 'lab1;
                        }
                        z.c = v_3;
                    }
                    z.c = v_2;
                    break 'loop1;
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
            z.ket = z.c;
            z.delete()?;
        }
        z.c = v_1;
    }
    {
        let v_4 = z.c;
        'lab3: {
            {
                let ret = z.skip(2);
                if ret < 0 {
                    break 'lab3;
                }
                z.c = ret;
            }
            'loop2: loop {
                let v_5 = z.c;
                'lab4: {
                    if z.c == z.l || z.at(z.c) != b'\'' {
                        break 'lab4;
                    }
                    z.c += 1;
                    z.c = v_5;
                    break 'loop2;
                }
                z.c = v_5;
                {
                    let ret = z.skip(1);
                    if ret < 0 {
                        break 'lab3;
                    }
                    z.c = ret;
                }
            }
            z.bra = z.c;
            z.c = z.l;
            z.ket = z.c;
            z.delete()?;
        }
        z.c = v_4;
    }
    Ok(true)
}

fn r_more_than_one_syllable_word(z: &mut Word) -> Stem {
    {
        let v_1 = z.c;
        {
            for _ in 0..2 {
                {
                    let ret = z.outside(G_VOWEL, 97, 305, true);
                    if ret < 0 {
                        return Ok(false);
                    }
                    z.c += ret;
                }
            }
        }
        z.c = v_1;
    }
    Ok(true)
}

fn r_postlude(z: &mut Word) -> Stem {
    z.lb = z.c;
    z.c = z.l;
    {
        let v_1 = z.l - z.c;
        'lab0: {
            if !r_is_reserved_word(z)? {
                break 'lab0;
            }
            return Ok(false);
        }
        z.c = z.l - v_1;
    }
    {
        let v_2 = z.l - z.c;
        r_append_u_to_stems_ending_with_d_or_g(z)?;
        z.c = z.l - v_2;
    }
    {
        let v_3 = z.l - z.c;
        r_post_process_last_consonants(z)?;
        z.c = z.l - v_3;
    }
    z.c = z.lb;
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    r_remove_proper_noun_suffix(z)?;
    if !r_more_than_one_syllable_word(z)? {
        return Ok(false);
    }
    z.lb = z.c;
    z.c = z.l;
    {
        let v_1 = z.l - z.c;
        r_stem_nominal_verb_suffixes(z, l)?;
        z.c = z.l - v_1;
    }
    if !l.b_continue_stemming_noun_suffixes {
        return Ok(false);
    }
    {
        let v_2 = z.l - z.c;
        r_stem_noun_suffixes(z)?;
        z.c = z.l - v_2;
    }
    z.c = z.lb;
    r_postlude(z)
}

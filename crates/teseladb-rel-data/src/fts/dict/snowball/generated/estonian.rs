//! The stemmer `estonian`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[Among("gi", 0, 1, 0), Among("ki", 0, 2, 0)];
static A_1: &[Among] = &[
    Among("da", 0, 3, 0),
    Among("mata", 0, 1, 0),
    Among("b", 0, 3, 0),
    Among("ksid", 0, 1, 0),
    Among("nuksid", -1, 1, 0),
    Among("me", 0, 3, 0),
    Among("sime", -1, 1, 0),
    Among("ksime", -1, 1, 0),
    Among("nuksime", -1, 1, 0),
    Among("akse", 0, 2, 0),
    Among("dakse", -1, 1, 0),
    Among("takse", -2, 1, 0),
    Among("site", 0, 1, 0),
    Among("ksite", -1, 1, 0),
    Among("nuksite", -1, 1, 0),
    Among("n", 0, 3, 0),
    Among("sin", -1, 1, 0),
    Among("ksin", -1, 1, 0),
    Among("nuksin", -1, 1, 0),
    Among("daks", 0, 1, 0),
    Among("taks", 0, 1, 0),
];
static A_2: &[Among] = &[
    Among("aa", 0, -1, 0),
    Among("ee", 0, -1, 0),
    Among("ii", 0, -1, 0),
    Among("oo", 0, -1, 0),
    Among("uu", 0, -1, 0),
    Among("ää", 0, -1, 0),
    Among("õõ", 0, -1, 0),
    Among("öö", 0, -1, 0),
    Among("üü", 0, -1, 0),
];
static A_3: &[Among] = &[
    Among("lane", 0, 1, 0),
    Among("line", 0, 3, 0),
    Among("mine", 0, 2, 0),
    Among("lasse", 0, 1, 0),
    Among("lisse", 0, 3, 0),
    Among("misse", 0, 2, 0),
    Among("lasi", 0, 1, 0),
    Among("lisi", 0, 3, 0),
    Among("misi", 0, 2, 0),
    Among("last", 0, 1, 0),
    Among("list", 0, 3, 0),
    Among("mist", 0, 2, 0),
];
static A_4: &[Among] = &[
    Among("ga", 0, 1, 0),
    Among("ta", 0, 1, 0),
    Among("le", 0, 1, 0),
    Among("sse", 0, 1, 0),
    Among("l", 0, 1, 0),
    Among("s", 0, 1, 0),
    Among("ks", -1, 1, 0),
    Among("t", 0, 2, 0),
    Among("lt", -1, 1, 0),
    Among("st", -2, 1, 0),
];
static A_5: &[Among] = &[
    Among("", 0, 2, 0),
    Among("las", -1, 1, 0),
    Among("lis", -2, 1, 0),
    Among("mis", -3, 1, 0),
    Among("t", -4, -1, 0),
];
static A_6: &[Among] = &[
    Among("d", 0, 4, 0),
    Among("sid", -1, 2, 0),
    Among("de", 0, 4, 0),
    Among("ikkude", -1, 1, 0),
    Among("ike", 0, 1, 0),
    Among("ikke", 0, 1, 0),
    Among("te", 0, 3, 0),
];
static A_7: &[Among] =
    &[Among("va", 0, -1, 0), Among("du", 0, -1, 0), Among("nu", 0, -1, 0), Among("tu", 0, -1, 0)];
static A_8: &[Among] = &[Among("kk", 0, 1, 0), Among("pp", 0, 2, 0), Among("tt", 0, 3, 0)];
static A_9: &[Among] = &[Among("ma", 0, 2, 0), Among("mai", 0, 1, 0), Among("m", 0, 1, 0)];
static A_10: &[Among] = &[
    Among("joob", 0, 1, 0),
    Among("jood", 0, 1, 0),
    Among("joodakse", -1, 1, 0),
    Among("jooma", 0, 1, 0),
    Among("joomata", -1, 1, 0),
    Among("joome", 0, 1, 0),
    Among("joon", 0, 1, 0),
    Among("joote", 0, 1, 0),
    Among("joovad", 0, 1, 0),
    Among("juua", 0, 1, 0),
    Among("juuakse", -1, 1, 0),
    Among("jäi", 0, 12, 0),
    Among("jäid", -1, 12, 0),
    Among("jäime", -2, 12, 0),
    Among("jäin", -3, 12, 0),
    Among("jäite", -4, 12, 0),
    Among("jääb", 0, 12, 0),
    Among("jääd", 0, 12, 0),
    Among("jääda", -1, 12, 0),
    Among("jäädakse", -1, 12, 0),
    Among("jäädi", -3, 12, 0),
    Among("jääks", 0, 12, 0),
    Among("jääksid", -1, 12, 0),
    Among("jääksime", -2, 12, 0),
    Among("jääksin", -3, 12, 0),
    Among("jääksite", -4, 12, 0),
    Among("jääma", 0, 12, 0),
    Among("jäämata", -1, 12, 0),
    Among("jääme", 0, 12, 0),
    Among("jään", 0, 12, 0),
    Among("jääte", 0, 12, 0),
    Among("jäävad", 0, 12, 0),
    Among("jõi", 0, 1, 0),
    Among("jõid", -1, 1, 0),
    Among("jõime", -2, 1, 0),
    Among("jõin", -3, 1, 0),
    Among("jõite", -4, 1, 0),
    Among("keeb", 0, 4, 0),
    Among("keed", 0, 4, 0),
    Among("keedakse", -1, 4, 0),
    Among("keeks", 0, 4, 0),
    Among("keeksid", -1, 4, 0),
    Among("keeksime", -2, 4, 0),
    Among("keeksin", -3, 4, 0),
    Among("keeksite", -4, 4, 0),
    Among("keema", 0, 4, 0),
    Among("keemata", -1, 4, 0),
    Among("keeme", 0, 4, 0),
    Among("keen", 0, 4, 0),
    Among("kees", 0, 4, 0),
    Among("keeta", 0, 4, 0),
    Among("keete", 0, 4, 0),
    Among("keevad", 0, 4, 0),
    Among("käia", 0, 8, 0),
    Among("käiakse", -1, 8, 0),
    Among("käib", 0, 8, 0),
    Among("käid", 0, 8, 0),
    Among("käidi", -1, 8, 0),
    Among("käiks", 0, 8, 0),
    Among("käiksid", -1, 8, 0),
    Among("käiksime", -2, 8, 0),
    Among("käiksin", -3, 8, 0),
    Among("käiksite", -4, 8, 0),
    Among("käima", 0, 8, 0),
    Among("käimata", -1, 8, 0),
    Among("käime", 0, 8, 0),
    Among("käin", 0, 8, 0),
    Among("käis", 0, 8, 0),
    Among("käite", 0, 8, 0),
    Among("käivad", 0, 8, 0),
    Among("laob", 0, 16, 0),
    Among("laod", 0, 16, 0),
    Among("laoks", 0, 16, 0),
    Among("laoksid", -1, 16, 0),
    Among("laoksime", -2, 16, 0),
    Among("laoksin", -3, 16, 0),
    Among("laoksite", -4, 16, 0),
    Among("laome", 0, 16, 0),
    Among("laon", 0, 16, 0),
    Among("laote", 0, 16, 0),
    Among("laovad", 0, 16, 0),
    Among("loeb", 0, 14, 0),
    Among("loed", 0, 14, 0),
    Among("loeks", 0, 14, 0),
    Among("loeksid", -1, 14, 0),
    Among("loeksime", -2, 14, 0),
    Among("loeksin", -3, 14, 0),
    Among("loeksite", -4, 14, 0),
    Among("loeme", 0, 14, 0),
    Among("loen", 0, 14, 0),
    Among("loete", 0, 14, 0),
    Among("loevad", 0, 14, 0),
    Among("loob", 0, 7, 0),
    Among("lood", 0, 7, 0),
    Among("loodi", -1, 7, 0),
    Among("looks", 0, 7, 0),
    Among("looksid", -1, 7, 0),
    Among("looksime", -2, 7, 0),
    Among("looksin", -3, 7, 0),
    Among("looksite", -4, 7, 0),
    Among("looma", 0, 7, 0),
    Among("loomata", -1, 7, 0),
    Among("loome", 0, 7, 0),
    Among("loon", 0, 7, 0),
    Among("loote", 0, 7, 0),
    Among("loovad", 0, 7, 0),
    Among("luua", 0, 7, 0),
    Among("luuakse", -1, 7, 0),
    Among("lõi", 0, 6, 0),
    Among("lõid", -1, 6, 0),
    Among("lõime", -2, 6, 0),
    Among("lõin", -3, 6, 0),
    Among("lõite", -4, 6, 0),
    Among("lööb", 0, 5, 0),
    Among("lööd", 0, 5, 0),
    Among("löödakse", -1, 5, 0),
    Among("löödi", -2, 5, 0),
    Among("lööks", 0, 5, 0),
    Among("lööksid", -1, 5, 0),
    Among("lööksime", -2, 5, 0),
    Among("lööksin", -3, 5, 0),
    Among("lööksite", -4, 5, 0),
    Among("lööma", 0, 5, 0),
    Among("löömata", -1, 5, 0),
    Among("lööme", 0, 5, 0),
    Among("löön", 0, 5, 0),
    Among("lööte", 0, 5, 0),
    Among("löövad", 0, 5, 0),
    Among("lüüa", 0, 5, 0),
    Among("lüüakse", -1, 5, 0),
    Among("müüa", 0, 13, 0),
    Among("müüakse", -1, 13, 0),
    Among("müüb", 0, 13, 0),
    Among("müüd", 0, 13, 0),
    Among("müüdi", -1, 13, 0),
    Among("müüks", 0, 13, 0),
    Among("müüksid", -1, 13, 0),
    Among("müüksime", -2, 13, 0),
    Among("müüksin", -3, 13, 0),
    Among("müüksite", -4, 13, 0),
    Among("müüma", 0, 13, 0),
    Among("müümata", -1, 13, 0),
    Among("müüme", 0, 13, 0),
    Among("müün", 0, 13, 0),
    Among("müüs", 0, 13, 0),
    Among("müüte", 0, 13, 0),
    Among("müüvad", 0, 13, 0),
    Among("näeb", 0, 18, 0),
    Among("näed", 0, 18, 0),
    Among("näeks", 0, 18, 0),
    Among("näeksid", -1, 18, 0),
    Among("näeksime", -2, 18, 0),
    Among("näeksin", -3, 18, 0),
    Among("näeksite", -4, 18, 0),
    Among("näeme", 0, 18, 0),
    Among("näen", 0, 18, 0),
    Among("näete", 0, 18, 0),
    Among("näevad", 0, 18, 0),
    Among("nägema", 0, 18, 0),
    Among("nägemata", -1, 18, 0),
    Among("näha", 0, 18, 0),
    Among("nähakse", -1, 18, 0),
    Among("nähti", 0, 18, 0),
    Among("põeb", 0, 15, 0),
    Among("põed", 0, 15, 0),
    Among("põeks", 0, 15, 0),
    Among("põeksid", -1, 15, 0),
    Among("põeksime", -2, 15, 0),
    Among("põeksin", -3, 15, 0),
    Among("põeksite", -4, 15, 0),
    Among("põeme", 0, 15, 0),
    Among("põen", 0, 15, 0),
    Among("põete", 0, 15, 0),
    Among("põevad", 0, 15, 0),
    Among("saab", 0, 2, 0),
    Among("saad", 0, 2, 0),
    Among("saada", -1, 2, 0),
    Among("saadakse", -1, 2, 0),
    Among("saadi", -3, 2, 0),
    Among("saaks", 0, 2, 0),
    Among("saaksid", -1, 2, 0),
    Among("saaksime", -2, 2, 0),
    Among("saaksin", -3, 2, 0),
    Among("saaksite", -4, 2, 0),
    Among("saama", 0, 2, 0),
    Among("saamata", -1, 2, 0),
    Among("saame", 0, 2, 0),
    Among("saan", 0, 2, 0),
    Among("saate", 0, 2, 0),
    Among("saavad", 0, 2, 0),
    Among("sai", 0, 2, 0),
    Among("said", -1, 2, 0),
    Among("saime", -2, 2, 0),
    Among("sain", -3, 2, 0),
    Among("saite", -4, 2, 0),
    Among("sõi", 0, 9, 0),
    Among("sõid", -1, 9, 0),
    Among("sõime", -2, 9, 0),
    Among("sõin", -3, 9, 0),
    Among("sõite", -4, 9, 0),
    Among("sööb", 0, 9, 0),
    Among("sööd", 0, 9, 0),
    Among("söödakse", -1, 9, 0),
    Among("söödi", -2, 9, 0),
    Among("sööks", 0, 9, 0),
    Among("sööksid", -1, 9, 0),
    Among("sööksime", -2, 9, 0),
    Among("sööksin", -3, 9, 0),
    Among("sööksite", -4, 9, 0),
    Among("sööma", 0, 9, 0),
    Among("söömata", -1, 9, 0),
    Among("sööme", 0, 9, 0),
    Among("söön", 0, 9, 0),
    Among("sööte", 0, 9, 0),
    Among("söövad", 0, 9, 0),
    Among("süüa", 0, 9, 0),
    Among("süüakse", -1, 9, 0),
    Among("teeb", 0, 17, 0),
    Among("teed", 0, 17, 0),
    Among("teeks", 0, 17, 0),
    Among("teeksid", -1, 17, 0),
    Among("teeksime", -2, 17, 0),
    Among("teeksin", -3, 17, 0),
    Among("teeksite", -4, 17, 0),
    Among("teeme", 0, 17, 0),
    Among("teen", 0, 17, 0),
    Among("teete", 0, 17, 0),
    Among("teevad", 0, 17, 0),
    Among("tegema", 0, 17, 0),
    Among("tegemata", -1, 17, 0),
    Among("teha", 0, 17, 0),
    Among("tehakse", -1, 17, 0),
    Among("tehti", 0, 17, 0),
    Among("toob", 0, 10, 0),
    Among("tood", 0, 10, 0),
    Among("toodi", -1, 10, 0),
    Among("tooks", 0, 10, 0),
    Among("tooksid", -1, 10, 0),
    Among("tooksime", -2, 10, 0),
    Among("tooksin", -3, 10, 0),
    Among("tooksite", -4, 10, 0),
    Among("tooma", 0, 10, 0),
    Among("toomata", -1, 10, 0),
    Among("toome", 0, 10, 0),
    Among("toon", 0, 10, 0),
    Among("toote", 0, 10, 0),
    Among("toovad", 0, 10, 0),
    Among("tuua", 0, 10, 0),
    Among("tuuakse", -1, 10, 0),
    Among("tõi", 0, 10, 0),
    Among("tõid", -1, 10, 0),
    Among("tõime", -2, 10, 0),
    Among("tõin", -3, 10, 0),
    Among("tõite", -4, 10, 0),
    Among("viia", 0, 3, 0),
    Among("viiakse", -1, 3, 0),
    Among("viib", 0, 3, 0),
    Among("viid", 0, 3, 0),
    Among("viidi", -1, 3, 0),
    Among("viiks", 0, 3, 0),
    Among("viiksid", -1, 3, 0),
    Among("viiksime", -2, 3, 0),
    Among("viiksin", -3, 3, 0),
    Among("viiksite", -4, 3, 0),
    Among("viima", 0, 3, 0),
    Among("viimata", -1, 3, 0),
    Among("viime", 0, 3, 0),
    Among("viin", 0, 3, 0),
    Among("viisime", 0, 3, 0),
    Among("viisin", 0, 3, 0),
    Among("viisite", 0, 3, 0),
    Among("viite", 0, 3, 0),
    Among("viivad", 0, 3, 0),
    Among("võib", 0, 11, 0),
    Among("võid", 0, 11, 0),
    Among("võida", -1, 11, 0),
    Among("võidakse", -1, 11, 0),
    Among("võidi", -3, 11, 0),
    Among("võiks", 0, 11, 0),
    Among("võiksid", -1, 11, 0),
    Among("võiksime", -2, 11, 0),
    Among("võiksin", -3, 11, 0),
    Among("võiksite", -4, 11, 0),
    Among("võima", 0, 11, 0),
    Among("võimata", -1, 11, 0),
    Among("võime", 0, 11, 0),
    Among("võin", 0, 11, 0),
    Among("võis", 0, 11, 0),
    Among("võite", 0, 11, 0),
    Among("võivad", 0, 11, 0),
];
static G_V1: &[u8] = &[17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 48, 8];
static G_RV: &[u8] = &[17, 65, 16];
static G_KI: &[u8] = &[
    117, 66, 6, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    128, 0, 0, 0, 16,
];
static G_GI: &[u8] = &[21, 123, 243, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 48, 8];

#[derive(Default)]
struct Local {
    i_p1: i32,
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    l.i_p1 = z.l;
    {
        let ret = z.outside(G_V1, 97, 252, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    {
        let ret = z.inside(G_V1, 97, 252, true);
        if ret < 0 {
            return Ok(false);
        }
        z.c += ret;
    }
    l.i_p1 = z.c;
    Ok(true)
}

fn r_emphasis(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c - 1 <= z.lb || z.at(z.c - 1) != 105 {
            z.lb = v_1;
            return Ok(false);
        }
        among_var = z.among_back(A_0);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    {
        let v_2 = z.l - z.c;
        {
            let ret = z.skip_back(4);
            if ret < 0 {
                return Ok(false);
            }
            z.c = ret;
        }
        z.c = z.l - v_2;
    }
    match among_var {
        1 => {
            {
                let v_3 = z.l - z.c;
                if z.inside_back(G_GI, 97, 252, false) != 0 {
                    return Ok(false);
                }
                z.c = z.l - v_3;
                {
                    let v_4 = z.l - z.c;
                    'lab0: {
                        if !r_longv(z)? {
                            break 'lab0;
                        }
                        return Ok(false);
                    }
                    z.c = z.l - v_4;
                }
            }
            z.delete()?;
        }
        2 => {
            if z.inside_back(G_KI, 98, 382, false) != 0 {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_verb(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((540726 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        among_var = z.among_back(A_1);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    match among_var {
        1 => {
            z.delete()?;
        }
        2 => {
            z.replace("a")?;
        }
        3 => {
            if z.inside_back(G_V1, 97, 252, false) != 0 {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_longv(z: &mut Word) -> Stem {
    Ok(z.among_back(A_2) != 0)
}

fn r_i_plural(z: &mut Word, l: &mut Local) -> Stem {
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c <= z.lb || z.at(z.c - 1) != b'i' {
            z.lb = v_1;
            return Ok(false);
        }
        z.c -= 1;
        z.bra = z.c;
        z.lb = v_1;
    }
    if z.inside_back(G_RV, 97, 117, false) != 0 {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

fn r_special_noun_endings(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c - 3 <= z.lb
            || z.at(z.c - 1) >> 5 != 3
            || ((1049120 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            z.lb = v_1;
            return Ok(false);
        }
        among_var = z.among_back(A_3);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    match among_var {
        1 => {
            z.replace("lase")?;
        }
        2 => {
            z.replace("mise")?;
        }
        3 => {
            z.replace("lise")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_case_ending(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((1576994 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
        {
            z.lb = v_1;
            return Ok(false);
        }
        among_var = z.among_back(A_4);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    match among_var {
        1 => 'once2: {
            let v_2 = z.l - z.c;
            'lab0: {
                if z.inside_back(G_RV, 97, 117, false) != 0 {
                    break 'lab0;
                }
                break 'once2;
            }
            z.c = z.l - v_2;
            if !r_longv(z)? {
                return Ok(false);
            }
        }
        2 => {
            let v_3 = z.l - z.c;
            {
                let ret = z.skip_back(4);
                if ret < 0 {
                    return Ok(false);
                }
                z.c = ret;
            }
            z.c = z.l - v_3;
        }
        _ => {}
    }
    z.delete()?;
    Ok(true)
}

fn r_plural_three_first_cases(z: &mut Word, l: &mut Local) -> Stem {
    let mut among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c <= z.lb || (z.at(z.c - 1) != 100 && z.at(z.c - 1) != 101) {
            z.lb = v_1;
            return Ok(false);
        }
        among_var = z.among_back(A_6);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    match among_var {
        1 => {
            z.replace("iku")?;
        }
        2 => {
            {
                let v_2 = z.l - z.c;
                'lab0: {
                    if !r_longv(z)? {
                        break 'lab0;
                    }
                    return Ok(false);
                }
                z.c = z.l - v_2;
            }
            z.delete()?;
        }
        3 => 'once2: {
            let v_3 = z.l - z.c;
            'lab1: {
                {
                    let v_4 = z.l - z.c;
                    {
                        let ret = z.skip_back(4);
                        if ret < 0 {
                            break 'lab1;
                        }
                        z.c = ret;
                    }
                    z.c = z.l - v_4;
                }
                if z.c <= z.lb || (z.at(z.c - 1) != 115 && z.at(z.c - 1) != 116) {
                    among_var = 2;
                } else {
                    among_var = z.among_back(A_5);
                }
                match among_var {
                    1 => {
                        z.replace("e")?;
                    }
                    2 => {
                        z.delete()?;
                    }
                    _ => {}
                }
                break 'once2;
            }
            z.c = z.l - v_3;
            z.replace("t")?;
        }
        4 => {
            'once4: {
                let v_5 = z.l - z.c;
                'lab2: {
                    if z.inside_back(G_RV, 97, 117, false) != 0 {
                        break 'lab2;
                    }
                    break 'once4;
                }
                z.c = z.l - v_5;
                if !r_longv(z)? {
                    return Ok(false);
                }
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_nu(z: &mut Word, l: &mut Local) -> Stem {
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c - 1 <= z.lb || (z.at(z.c - 1) != 97 && z.at(z.c - 1) != 117) {
            z.lb = v_1;
            return Ok(false);
        }
        if z.among_back(A_7) == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    z.delete()?;
    Ok(true)
}

fn r_undouble_kpt(z: &mut Word, l: &mut Local) -> Stem {
    if z.inside_back(G_V1, 97, 252, false) != 0 {
        return Ok(false);
    }
    if l.i_p1 > z.c {
        return Ok(false);
    }
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((1116160 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
    {
        return Ok(false);
    }
    let among_var = z.among_back(A_8);
    if among_var == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    match among_var {
        1 => {
            z.replace("k")?;
        }
        2 => {
            z.replace("p")?;
        }
        3 => {
            z.replace("t")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_degrees(z: &mut Word, l: &mut Local) -> Stem {
    let among_var;
    {
        if z.c < l.i_p1 {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_p1;
        z.ket = z.c;
        if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((8706 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        among_var = z.among_back(A_9);
        if among_var == 0 {
            z.lb = v_1;
            return Ok(false);
        }
        z.bra = z.c;
        z.lb = v_1;
    }
    match among_var {
        1 => {
            if z.inside_back(G_RV, 97, 117, false) != 0 {
                return Ok(false);
            }
            z.delete()?;
        }
        2 => {
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_substantive(z: &mut Word, l: &mut Local) -> Stem {
    {
        let v_1 = z.l - z.c;
        r_special_noun_endings(z, l)?;
        z.c = z.l - v_1;
    }
    {
        let v_2 = z.l - z.c;
        r_case_ending(z, l)?;
        z.c = z.l - v_2;
    }
    {
        let v_3 = z.l - z.c;
        r_plural_three_first_cases(z, l)?;
        z.c = z.l - v_3;
    }
    {
        let v_4 = z.l - z.c;
        r_degrees(z, l)?;
        z.c = z.l - v_4;
    }
    {
        let v_5 = z.l - z.c;
        r_i_plural(z, l)?;
        z.c = z.l - v_5;
    }
    {
        let v_6 = z.l - z.c;
        r_nu(z, l)?;
        z.c = z.l - v_6;
    }
    Ok(true)
}

fn r_verb_exceptions(z: &mut Word) -> Stem {
    z.bra = z.c;
    let among_var = z.among(A_10);
    if among_var == 0 {
        return Ok(false);
    }
    z.ket = z.c;
    if z.c < z.l {
        return Ok(false);
    }
    match among_var {
        1 => {
            z.replace("joo")?;
        }
        2 => {
            z.replace("saa")?;
        }
        3 => {
            z.replace("viima")?;
        }
        4 => {
            z.replace("keesi")?;
        }
        5 => {
            z.replace("löö")?;
        }
        6 => {
            z.replace("lõi")?;
        }
        7 => {
            z.replace("loo")?;
        }
        8 => {
            z.replace("käisi")?;
        }
        9 => {
            z.replace("söö")?;
        }
        10 => {
            z.replace("too")?;
        }
        11 => {
            z.replace("võisi")?;
        }
        12 => {
            z.replace("jääma")?;
        }
        13 => {
            z.replace("müüsi")?;
        }
        14 => {
            z.replace("luge")?;
        }
        15 => {
            z.replace("põde")?;
        }
        16 => {
            z.replace("ladu")?;
        }
        17 => {
            z.replace("tegi")?;
        }
        18 => {
            z.replace("nägi")?;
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
        'lab0: {
            if !r_verb_exceptions(z)? {
                break 'lab0;
            }
            return Ok(false);
        }
        z.c = v_1;
    }
    {
        let v_2 = z.c;
        r_mark_regions(z, l)?;
        z.c = v_2;
    }
    z.lb = z.c;
    z.c = z.l;
    {
        let v_3 = z.l - z.c;
        r_emphasis(z, l)?;
        z.c = z.l - v_3;
    }
    {
        let v_4 = z.l - z.c;
        'once1: {
            let v_5 = z.l - z.c;
            'lab2: {
                if !r_verb(z, l)? {
                    break 'lab2;
                }
                break 'once1;
            }
            z.c = z.l - v_5;
            r_substantive(z, l)?;
        }
        z.c = z.l - v_4;
    }
    {
        let v_6 = z.l - z.c;
        r_undouble_kpt(z, l)?;
        z.c = z.l - v_6;
    }
    z.c = z.lb;
    Ok(true)
}

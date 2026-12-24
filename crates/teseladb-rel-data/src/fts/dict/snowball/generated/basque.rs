//! The stemmer `basque`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("idea", 0, 1, 0),
    Among("bidea", -1, 1, 0),
    Among("kidea", -2, 1, 0),
    Among("pidea", -3, 1, 0),
    Among("kundea", 0, 1, 0),
    Among("galea", 0, 1, 0),
    Among("tailea", 0, 1, 0),
    Among("tzailea", 0, 1, 0),
    Among("gunea", 0, 1, 0),
    Among("kunea", 0, 1, 0),
    Among("tzaga", 0, 1, 0),
    Among("gaia", 0, 1, 0),
    Among("aldia", 0, 1, 0),
    Among("taldia", -1, 1, 0),
    Among("karia", 0, 1, 0),
    Among("garria", 0, 2, 0),
    Among("karria", 0, 1, 0),
    Among("ka", 0, 1, 0),
    Among("tzaka", -1, 1, 0),
    Among("la", 0, 1, 0),
    Among("mena", 0, 1, 0),
    Among("pena", 0, 1, 0),
    Among("kina", 0, 1, 0),
    Among("ezina", 0, 1, 0),
    Among("tezina", -1, 1, 0),
    Among("kuna", 0, 1, 0),
    Among("tuna", 0, 1, 0),
    Among("kizuna", 0, 1, 0),
    Among("era", 0, 1, 0),
    Among("bera", -1, 1, 0),
    Among("arabera", -1, -1, 0),
    Among("kera", -3, 1, 0),
    Among("pera", -4, 1, 0),
    Among("orra", 0, 1, 0),
    Among("korra", -1, 1, 0),
    Among("dura", 0, 1, 0),
    Among("gura", 0, 1, 0),
    Among("kura", 0, 1, 0),
    Among("tura", 0, 1, 0),
    Among("eta", 0, 1, 0),
    Among("keta", -1, 1, 0),
    Among("gailua", 0, 1, 0),
    Among("eza", 0, 1, 0),
    Among("erreza", -1, 1, 0),
    Among("tza", 0, 2, 0),
    Among("gaitza", -1, 1, 0),
    Among("kaitza", -2, 1, 0),
    Among("kuntza", -3, 1, 0),
    Among("ide", 0, 1, 0),
    Among("bide", -1, 1, 0),
    Among("kide", -2, 1, 0),
    Among("pide", -3, 1, 0),
    Among("kunde", 0, 1, 0),
    Among("tzake", 0, 1, 0),
    Among("tzeke", 0, 1, 0),
    Among("le", 0, 1, 0),
    Among("gale", -1, 1, 0),
    Among("taile", -2, 1, 0),
    Among("tzaile", -3, 1, 0),
    Among("gune", 0, 1, 0),
    Among("kune", 0, 1, 0),
    Among("tze", 0, 1, 0),
    Among("atze", -1, 1, 0),
    Among("gai", 0, 1, 0),
    Among("aldi", 0, 1, 0),
    Among("taldi", -1, 1, 0),
    Among("ki", 0, 1, 0),
    Among("ari", 0, 1, 0),
    Among("kari", -1, 1, 0),
    Among("lari", -2, 1, 0),
    Among("tari", -3, 1, 0),
    Among("etari", -1, 1, 0),
    Among("garri", 0, 2, 0),
    Among("karri", 0, 1, 0),
    Among("arazi", 0, 1, 0),
    Among("tarazi", -1, 1, 0),
    Among("an", 0, 1, 0),
    Among("ean", -1, 1, 0),
    Among("rean", -1, 1, 0),
    Among("kan", -3, 1, 0),
    Among("etan", -4, 1, 0),
    Among("atseden", 0, -1, 0),
    Among("men", 0, 1, 0),
    Among("pen", 0, 1, 0),
    Among("kin", 0, 1, 0),
    Among("rekin", -1, 1, 0),
    Among("ezin", 0, 1, 0),
    Among("tezin", -1, 1, 0),
    Among("tun", 0, 1, 0),
    Among("kizun", 0, 1, 0),
    Among("go", 0, 1, 0),
    Among("ago", -1, 1, 0),
    Among("tio", 0, 1, 0),
    Among("dako", 0, 1, 0),
    Among("or", 0, 1, 0),
    Among("kor", -1, 1, 0),
    Among("tzat", 0, 1, 0),
    Among("du", 0, 1, 0),
    Among("gailu", 0, 1, 0),
    Among("tu", 0, 1, 0),
    Among("atu", -1, 1, 0),
    Among("aldatu", -1, 1, 0),
    Among("tatu", -2, 1, 0),
    Among("baditu", -4, -1, 0),
    Among("ez", 0, 1, 0),
    Among("errez", -1, 1, 0),
    Among("tzez", -2, 1, 0),
    Among("gaitz", 0, 1, 0),
    Among("kaitz", 0, 1, 0),
];
static A_1: &[Among] = &[
    Among("ada", 0, 1, 0),
    Among("kada", -1, 1, 0),
    Among("anda", 0, 1, 0),
    Among("denda", 0, 1, 0),
    Among("gabea", 0, 1, 0),
    Among("kabea", 0, 1, 0),
    Among("aldea", 0, 1, 0),
    Among("kaldea", -1, 1, 0),
    Among("taldea", -2, 1, 0),
    Among("ordea", 0, 1, 0),
    Among("zalea", 0, 1, 0),
    Among("tzalea", -1, 1, 0),
    Among("gilea", 0, 1, 0),
    Among("emea", 0, 1, 0),
    Among("kumea", 0, 1, 0),
    Among("nea", 0, 1, 0),
    Among("enea", -1, 1, 0),
    Among("zionea", -2, 1, 0),
    Among("unea", -3, 1, 0),
    Among("gunea", -1, 1, 0),
    Among("pea", 0, 1, 0),
    Among("aurrea", 0, 1, 0),
    Among("tea", 0, 1, 0),
    Among("kotea", -1, 1, 0),
    Among("artea", -2, 1, 0),
    Among("ostea", -3, 1, 0),
    Among("etxea", 0, 1, 0),
    Among("ga", 0, 1, 0),
    Among("anga", -1, 1, 0),
    Among("gaia", 0, 1, 0),
    Among("aldia", 0, 1, 0),
    Among("taldia", -1, 1, 0),
    Among("handia", 0, 1, 0),
    Among("mendia", 0, 1, 0),
    Among("geia", 0, 1, 0),
    Among("egia", 0, 1, 0),
    Among("degia", -1, 1, 0),
    Among("tegia", -2, 1, 0),
    Among("nahia", 0, 1, 0),
    Among("ohia", 0, 1, 0),
    Among("kia", 0, 1, 0),
    Among("tokia", -1, 1, 0),
    Among("oia", 0, 1, 0),
    Among("koia", -1, 1, 0),
    Among("aria", 0, 1, 0),
    Among("karia", -1, 1, 0),
    Among("laria", -2, 1, 0),
    Among("taria", -3, 1, 0),
    Among("eria", 0, 1, 0),
    Among("keria", -1, 1, 0),
    Among("teria", -2, 1, 0),
    Among("garria", 0, 2, 0),
    Among("larria", 0, 1, 0),
    Among("kirria", 0, 1, 0),
    Among("duria", 0, 1, 0),
    Among("asia", 0, 1, 0),
    Among("tia", 0, 1, 0),
    Among("ezia", 0, 1, 0),
    Among("bizia", 0, 1, 0),
    Among("ontzia", 0, 1, 0),
    Among("ka", 0, 1, 0),
    Among("joka", -1, 3, 0),
    Among("aurka", -2, -1, 0),
    Among("ska", -3, 1, 0),
    Among("xka", -4, 1, 0),
    Among("zka", -5, 1, 0),
    Among("gibela", 0, 1, 0),
    Among("gela", 0, 1, 0),
    Among("kaila", 0, 1, 0),
    Among("skila", 0, 1, 0),
    Among("tila", 0, 1, 0),
    Among("ola", 0, 1, 0),
    Among("na", 0, 1, 0),
    Among("kana", -1, 1, 0),
    Among("ena", -2, 1, 0),
    Among("garrena", -1, 1, 0),
    Among("gerrena", -2, 1, 0),
    Among("urrena", -3, 1, 0),
    Among("zaina", -6, 1, 0),
    Among("tzaina", -1, 1, 0),
    Among("kina", -8, 1, 0),
    Among("mina", -9, 1, 0),
    Among("garna", -10, 1, 0),
    Among("una", -11, 1, 0),
    Among("duna", -1, 1, 0),
    Among("asuna", -2, 1, 0),
    Among("tasuna", -1, 1, 0),
    Among("ondoa", 0, 1, 0),
    Among("kondoa", -1, 1, 0),
    Among("ngoa", 0, 1, 0),
    Among("zioa", 0, 1, 0),
    Among("koa", 0, 1, 0),
    Among("takoa", -1, 1, 0),
    Among("zkoa", -2, 1, 0),
    Among("noa", 0, 1, 0),
    Among("zinoa", -1, 1, 0),
    Among("aroa", 0, 1, 0),
    Among("taroa", -1, 1, 0),
    Among("zaroa", -2, 1, 0),
    Among("eroa", 0, 1, 0),
    Among("oroa", 0, 1, 0),
    Among("osoa", 0, 1, 0),
    Among("toa", 0, 1, 0),
    Among("ttoa", -1, 1, 0),
    Among("ztoa", -2, 1, 0),
    Among("txoa", 0, 1, 0),
    Among("tzoa", 0, 1, 0),
    Among("ñoa", 0, 1, 0),
    Among("ra", 0, 1, 0),
    Among("ara", -1, 1, 0),
    Among("dara", -1, 1, 0),
    Among("liara", -2, 1, 0),
    Among("tiara", -3, 1, 0),
    Among("tara", -4, 1, 0),
    Among("etara", -1, 1, 0),
    Among("tzara", -6, 1, 0),
    Among("bera", -8, 1, 0),
    Among("kera", -9, 1, 0),
    Among("pera", -10, 1, 0),
    Among("ora", -11, 2, 0),
    Among("tzarra", -12, 1, 0),
    Among("korra", -13, 1, 0),
    Among("tra", -14, 1, 0),
    Among("sa", 0, 1, 0),
    Among("osa", -1, 1, 0),
    Among("ta", 0, 1, 0),
    Among("eta", -1, 1, 0),
    Among("keta", -1, 1, 0),
    Among("sta", -3, 1, 0),
    Among("dua", 0, 1, 0),
    Among("mendua", -1, 1, 0),
    Among("ordua", -2, 1, 0),
    Among("lekua", 0, 1, 0),
    Among("burua", 0, 1, 0),
    Among("durua", 0, 1, 0),
    Among("tsua", 0, 1, 0),
    Among("tua", 0, 1, 0),
    Among("mentua", -1, 1, 0),
    Among("estua", -2, 1, 0),
    Among("txua", 0, 1, 0),
    Among("zua", 0, 1, 0),
    Among("tzua", -1, 1, 0),
    Among("za", 0, 1, 0),
    Among("eza", -1, 1, 0),
    Among("eroza", -2, 1, 0),
    Among("tza", -3, 2, 0),
    Among("koitza", -1, 1, 0),
    Among("antza", -2, 1, 0),
    Among("gintza", -3, 1, 0),
    Among("kintza", -4, 1, 0),
    Among("kuntza", -5, 1, 0),
    Among("gabe", 0, 1, 0),
    Among("kabe", 0, 1, 0),
    Among("kide", 0, 1, 0),
    Among("alde", 0, 1, 0),
    Among("kalde", -1, 1, 0),
    Among("talde", -2, 1, 0),
    Among("orde", 0, 1, 0),
    Among("ge", 0, 1, 0),
    Among("zale", 0, 1, 0),
    Among("tzale", -1, 1, 0),
    Among("gile", 0, 1, 0),
    Among("eme", 0, 1, 0),
    Among("kume", 0, 1, 0),
    Among("ne", 0, 1, 0),
    Among("zione", -1, 1, 0),
    Among("une", -2, 1, 0),
    Among("gune", -1, 1, 0),
    Among("pe", 0, 1, 0),
    Among("aurre", 0, 1, 0),
    Among("te", 0, 1, 0),
    Among("kote", -1, 1, 0),
    Among("arte", -2, 1, 0),
    Among("oste", -3, 1, 0),
    Among("etxe", 0, 1, 0),
    Among("gai", 0, 1, 0),
    Among("di", 0, 1, 0),
    Among("aldi", -1, 1, 0),
    Among("taldi", -1, 1, 0),
    Among("geldi", -3, -1, 0),
    Among("handi", -4, 1, 0),
    Among("mendi", -5, 1, 0),
    Among("gei", 0, 1, 0),
    Among("egi", 0, 1, 0),
    Among("degi", -1, 1, 0),
    Among("tegi", -2, 1, 0),
    Among("nahi", 0, 1, 0),
    Among("ohi", 0, 1, 0),
    Among("ki", 0, 1, 0),
    Among("toki", -1, 1, 0),
    Among("oi", 0, 1, 0),
    Among("goi", -1, 1, 0),
    Among("koi", -2, 1, 0),
    Among("ari", 0, 1, 0),
    Among("kari", -1, 1, 0),
    Among("lari", -2, 1, 0),
    Among("tari", -3, 1, 0),
    Among("garri", 0, 2, 0),
    Among("larri", 0, 1, 0),
    Among("kirri", 0, 1, 0),
    Among("duri", 0, 1, 0),
    Among("asi", 0, 1, 0),
    Among("ti", 0, 1, 0),
    Among("ontzi", 0, 1, 0),
    Among("ñi", 0, 1, 0),
    Among("ak", 0, 1, 0),
    Among("ek", 0, 1, 0),
    Among("tarik", 0, 1, 0),
    Among("gibel", 0, 1, 0),
    Among("ail", 0, 1, 0),
    Among("kail", -1, 1, 0),
    Among("kan", 0, 1, 0),
    Among("tan", 0, 1, 0),
    Among("etan", -1, 1, 0),
    Among("en", 0, 4, 0),
    Among("ren", -1, 2, 0),
    Among("garren", -1, 1, 0),
    Among("gerren", -2, 1, 0),
    Among("urren", -3, 1, 0),
    Among("ten", -5, 4, 0),
    Among("tzen", -6, 4, 0),
    Among("zain", 0, 1, 0),
    Among("tzain", -1, 1, 0),
    Among("kin", 0, 1, 0),
    Among("min", 0, 1, 0),
    Among("dun", 0, 1, 0),
    Among("asun", 0, 1, 0),
    Among("tasun", -1, 1, 0),
    Among("aizun", 0, 1, 0),
    Among("ondo", 0, 1, 0),
    Among("kondo", -1, 1, 0),
    Among("go", 0, 1, 0),
    Among("ngo", -1, 1, 0),
    Among("zio", 0, 1, 0),
    Among("ko", 0, 1, 0),
    Among("trako", -1, 5, 0),
    Among("tako", -2, 1, 0),
    Among("etako", -1, 1, 0),
    Among("eko", -4, 1, 0),
    Among("tariko", -5, 1, 0),
    Among("sko", -6, 1, 0),
    Among("tuko", -7, 1, 0),
    Among("minutuko", -1, 6, 0),
    Among("zko", -9, 1, 0),
    Among("no", 0, 1, 0),
    Among("zino", -1, 1, 0),
    Among("ro", 0, 1, 0),
    Among("aro", -1, 1, 0),
    Among("igaro", -1, -1, 0),
    Among("taro", -2, 1, 0),
    Among("zaro", -3, 1, 0),
    Among("ero", -5, 1, 0),
    Among("giro", -6, 1, 0),
    Among("oro", -7, 1, 0),
    Among("oso", 0, 1, 0),
    Among("to", 0, 1, 0),
    Among("tto", -1, 1, 0),
    Among("zto", -2, 1, 0),
    Among("txo", 0, 1, 0),
    Among("tzo", 0, 1, 0),
    Among("gintzo", -1, 1, 0),
    Among("ño", 0, 1, 0),
    Among("zp", 0, 1, 0),
    Among("ar", 0, 1, 0),
    Among("dar", -1, 1, 0),
    Among("behar", -2, 1, 0),
    Among("zehar", -3, -1, 0),
    Among("liar", -4, 1, 0),
    Among("tiar", -5, 1, 0),
    Among("tar", -6, 1, 0),
    Among("tzar", -7, 1, 0),
    Among("or", 0, 2, 0),
    Among("kor", -1, 1, 0),
    Among("os", 0, 1, 0),
    Among("ket", 0, 1, 0),
    Among("du", 0, 1, 0),
    Among("mendu", -1, 1, 0),
    Among("ordu", -2, 1, 0),
    Among("leku", 0, 1, 0),
    Among("buru", 0, 2, 0),
    Among("duru", 0, 1, 0),
    Among("tsu", 0, 1, 0),
    Among("tu", 0, 1, 0),
    Among("tatu", -1, 4, 0),
    Among("mentu", -2, 1, 0),
    Among("estu", -3, 1, 0),
    Among("txu", 0, 1, 0),
    Among("zu", 0, 1, 0),
    Among("tzu", -1, 1, 0),
    Among("gintzu", -1, 1, 0),
    Among("z", 0, 1, 0),
    Among("ez", -1, 1, 0),
    Among("eroz", -2, 1, 0),
    Among("tz", -3, 1, 0),
    Among("koitz", -1, 1, 0),
];
static A_2: &[Among] = &[
    Among("zlea", 0, 2, 0),
    Among("keria", 0, 1, 0),
    Among("la", 0, 1, 0),
    Among("era", 0, 1, 0),
    Among("dade", 0, 1, 0),
    Among("tade", 0, 1, 0),
    Among("date", 0, 1, 0),
    Among("tate", 0, 1, 0),
    Among("gi", 0, 1, 0),
    Among("ki", 0, 1, 0),
    Among("ik", 0, 1, 0),
    Among("lanik", -1, 1, 0),
    Among("rik", -2, 1, 0),
    Among("larik", -1, 1, 0),
    Among("ztik", -4, 1, 0),
    Among("go", 0, 1, 0),
    Among("ro", 0, 1, 0),
    Among("ero", -1, 1, 0),
    Among("to", 0, 1, 0),
];
static G_V: &[u8] = &[17, 65, 16];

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
                    if z.inside(G_V, 97, 117, false) != 0 {
                        break 'lab1;
                    }
                    'once2: {
                        let v_3 = z.c;
                        'lab2: {
                            if z.outside(G_V, 97, 117, false) != 0 {
                                break 'lab2;
                            }
                            {
                                let ret = z.outside(G_V, 97, 117, true);
                                if ret < 0 {
                                    break 'lab2;
                                }
                                z.c += ret;
                            }
                            break 'once2;
                        }
                        z.c = v_3;
                        if z.inside(G_V, 97, 117, false) != 0 {
                            break 'lab1;
                        }
                        {
                            let ret = z.inside(G_V, 97, 117, true);
                            if ret < 0 {
                                break 'lab1;
                            }
                            z.c += ret;
                        }
                    }
                    break 'once1;
                }
                z.c = v_2;
                if z.outside(G_V, 97, 117, false) != 0 {
                    break 'lab0;
                }
                'once3: {
                    let v_4 = z.c;
                    'lab3: {
                        if z.outside(G_V, 97, 117, false) != 0 {
                            break 'lab3;
                        }
                        {
                            let ret = z.outside(G_V, 97, 117, true);
                            if ret < 0 {
                                break 'lab3;
                            }
                            z.c += ret;
                        }
                        break 'once3;
                    }
                    z.c = v_4;
                    if z.inside(G_V, 97, 117, false) != 0 {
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
                let ret = z.outside(G_V, 97, 117, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 117, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            l.i_p1 = z.c;
            {
                let ret = z.outside(G_V, 97, 117, true);
                if ret < 0 {
                    break 'lab4;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 97, 117, true);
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

fn r_rv(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_pv <= z.c)
}

fn r_r2(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p2 <= z.c)
}

fn r_r1(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p1 <= z.c)
}

fn r_aditzak(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((70566434 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0
    {
        return Ok(false);
    }
    let among_var = z.among_back(A_0);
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
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_izenak(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((71162402 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among_back(A_1);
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
            if !r_r2(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        3 => {
            z.replace("jok")?;
        }
        4 => {
            if !r_r1(z, l)? {
                return Ok(false);
            }
            z.delete()?;
        }
        5 => {
            z.replace("tra")?;
        }
        6 => {
            z.replace("minutu")?;
        }
        _ => {}
    }
    Ok(true)
}

fn r_adjetiboak(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.c - 1 <= z.lb || z.at(z.c - 1) >> 5 != 3 || ((35362 >> (z.at(z.c - 1) & 0x1f)) & 1) == 0 {
        return Ok(false);
    }
    let among_var = z.among_back(A_2);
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
            z.replace("z")?;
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
    'loop1: loop {
        let v_1 = z.l - z.c;
        'lab0: {
            if !r_aditzak(z, l)? {
                break 'lab0;
            }
            continue 'loop1;
        }
        z.c = z.l - v_1;
        break 'loop1;
    }
    'loop2: loop {
        let v_2 = z.l - z.c;
        'lab1: {
            if !r_izenak(z, l)? {
                break 'lab1;
            }
            continue 'loop2;
        }
        z.c = z.l - v_2;
        break 'loop2;
    }
    {
        let v_3 = z.l - z.c;
        r_adjetiboak(z, l)?;
        z.c = z.l - v_3;
    }
    z.c = z.lb;
    Ok(true)
}

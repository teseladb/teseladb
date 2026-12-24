//! The stemmer `armenian`. Written by `scripts/gen-rel-snowball.py` from backend/snowball/libstemmer of the reference (see
//! NOTICE).

use super::super::word::{Among, Stem, Word};

static A_0: &[Among] = &[
    Among("բար", 0, 1, 0),
    Among("րորդ", 0, 1, 0),
    Among("երորդ", -1, 1, 0),
    Among("ալի", 0, 1, 0),
    Among("ակի", 0, 1, 0),
    Among("որակ", 0, 1, 0),
    Among("եղ", 0, 1, 0),
    Among("վուն", 0, 1, 0),
    Among("արան", 0, 1, 0),
    Among("ական", 0, 1, 0),
    Among("են", 0, 1, 0),
    Among("երեն", -1, 1, 0),
    Among("եկեն", -2, 1, 0),
    Among("որէն", 0, 1, 0),
    Among("ին", 0, 1, 0),
    Among("գին", -1, 1, 0),
    Among("ովին", -2, 1, 0),
    Among("լայն", 0, 1, 0),
    Among("պես", 0, 1, 0),
    Among("իվ", 0, 1, 0),
    Among("ատ", 0, 1, 0),
    Among("ավետ", 0, 1, 0),
    Among("կոտ", 0, 1, 0),
];
static A_1: &[Among] = &[
    Among("ար", 0, 1, 0),
    Among("ացար", -1, 1, 0),
    Among("եցար", -2, 1, 0),
    Among("ացրիր", 0, 1, 0),
    Among("ացիր", 0, 1, 0),
    Among("եցիր", 0, 1, 0),
    Among("վեցիր", -1, 1, 0),
    Among("ալուց", 0, 1, 0),
    Among("ելուց", 0, 1, 0),
    Among("աց", 0, 1, 0),
    Among("եց", 0, 1, 0),
    Among("ացրեց", -1, 1, 0),
    Among("ալու", 0, 1, 0),
    Among("ելու", 0, 1, 0),
    Among("աք", 0, 1, 0),
    Among("ցաք", -1, 1, 0),
    Among("ացաք", -1, 1, 0),
    Among("ացրիք", 0, 1, 0),
    Among("ացիք", 0, 1, 0),
    Among("եցիք", 0, 1, 0),
    Among("վեցիք", -1, 1, 0),
    Among("անք", 0, 1, 0),
    Among("ցանք", -1, 1, 0),
    Among("ացանք", -1, 1, 0),
    Among("ացրինք", 0, 1, 0),
    Among("ացինք", 0, 1, 0),
    Among("եցինք", 0, 1, 0),
    Among("վեցինք", -1, 1, 0),
    Among("ա", 0, 1, 0),
    Among("ացա", -1, 1, 0),
    Among("եցա", -2, 1, 0),
    Among("վե", 0, 1, 0),
    Among("ացրի", 0, 1, 0),
    Among("ացի", 0, 1, 0),
    Among("եցի", 0, 1, 0),
    Among("վեցի", -1, 1, 0),
    Among("ալ", 0, 1, 0),
    Among("ըալ", -1, 1, 0),
    Among("ացնալ", -2, 1, 0),
    Among("անալ", -3, 1, 0),
    Among("ենալ", -4, 1, 0),
    Among("ել", 0, 1, 0),
    Among("ըել", -1, 1, 0),
    Among("նել", -2, 1, 0),
    Among("ցնել", -1, 1, 0),
    Among("եցնել", -1, 1, 0),
    Among("չել", -5, 1, 0),
    Among("վել", -6, 1, 0),
    Among("ացվել", -1, 1, 0),
    Among("եցվել", -2, 1, 0),
    Among("տել", -9, 1, 0),
    Among("ատել", -1, 1, 0),
    Among("ոտել", -2, 1, 0),
    Among("կոտել", -1, 1, 0),
    Among("ված", 0, 1, 0),
    Among("ում", 0, 1, 0),
    Among("վում", -1, 1, 0),
    Among("ան", 0, 1, 0),
    Among("ցան", -1, 1, 0),
    Among("ացան", -1, 1, 0),
    Among("ացրին", 0, 1, 0),
    Among("ացին", 0, 1, 0),
    Among("եցին", 0, 1, 0),
    Among("վեցին", -1, 1, 0),
    Among("ալիս", 0, 1, 0),
    Among("ելիս", 0, 1, 0),
    Among("ավ", 0, 1, 0),
    Among("ացավ", -1, 1, 0),
    Among("եցավ", -2, 1, 0),
    Among("ալով", 0, 1, 0),
    Among("ելով", 0, 1, 0),
];
static A_2: &[Among] = &[
    Among("գար", 0, 1, 0),
    Among("վոր", 0, 1, 0),
    Among("ավոր", -1, 1, 0),
    Among("անօց", 0, 1, 0),
    Among("ոց", 0, 1, 0),
    Among("ու", 0, 1, 0),
    Among("ք", 0, 1, 0),
    Among("արք", -1, 1, 0),
    Among("չեք", -2, 1, 0),
    Among("իք", -3, 1, 0),
    Among("ալիք", -1, 1, 0),
    Among("անիք", -2, 1, 0),
    Among("վածք", -6, 1, 0),
    Among("ույք", -7, 1, 0),
    Among("ունք", -8, 1, 0),
    Among("մունք", -1, 1, 0),
    Among("ենք", -10, 1, 0),
    Among("ոնք", -11, 1, 0),
    Among("իչք", -12, 1, 0),
    Among("որդ", 0, 1, 0),
    Among("ույթ", 0, 1, 0),
    Among("ցի", 0, 1, 0),
    Among("ուհի", 0, 1, 0),
    Among("իլ", 0, 1, 0),
    Among("ուկ", 0, 1, 0),
    Among("ակ", 0, 1, 0),
    Among("յակ", -1, 1, 0),
    Among("անակ", -2, 1, 0),
    Among("իկ", 0, 1, 0),
    Among("յուն", 0, 1, 0),
    Among("ություն", -1, 1, 0),
    Among("ան", 0, 1, 0),
    Among("արան", -1, 1, 0),
    Among("պան", -2, 1, 0),
    Among("ստան", -3, 1, 0),
    Among("եղէն", 0, 1, 0),
    Among("ածո", 0, 1, 0),
    Among("իչ", 0, 1, 0),
    Among("ուս", 0, 1, 0),
    Among("ուստ", 0, 1, 0),
];
static A_3: &[Among] = &[
    Among("եր", 0, 1, 0),
    Among("ներ", -1, 1, 0),
    Among("ց", 0, 1, 0),
    Among("ուց", -1, 1, 0),
    Among("ից", -2, 1, 0),
    Among("երից", -1, 1, 0),
    Among("ներից", -1, 1, 0),
    Among("ցից", -3, 1, 0),
    Among("վանից", -4, 1, 0),
    Among("ոջից", -5, 1, 0),
    Among("վից", -6, 1, 0),
    Among("ոց", -9, 1, 0),
    Among("սա", 0, 1, 0),
    Among("վա", 0, 1, 0),
    Among("ամբ", 0, 1, 0),
    Among("դ", 0, 1, 0),
    Among("երդ", -1, 1, 0),
    Among("ներդ", -1, 1, 0),
    Among("ուդ", -3, 1, 0),
    Among("անդ", -4, 1, 0),
    Among("ությանդ", -1, 1, 0),
    Among("վանդ", -2, 1, 0),
    Among("ոջդ", -7, 1, 0),
    Among("ը", 0, 1, 0),
    Among("երը", -1, 1, 0),
    Among("ները", -1, 1, 0),
    Among("անը", -3, 1, 0),
    Among("ությանը", -1, 1, 0),
    Among("վանը", -2, 1, 0),
    Among("ոջը", -6, 1, 0),
    Among("ի", 0, 1, 0),
    Among("երի", -1, 1, 0),
    Among("ների", -1, 1, 0),
    Among("վի", -3, 1, 0),
    Among("երում", 0, 1, 0),
    Among("ներում", -1, 1, 0),
    Among("անում", 0, 1, 0),
    Among("ն", 0, 1, 0),
    Among("երն", -1, 1, 0),
    Among("ներն", -1, 1, 0),
    Among("ուն", -3, 1, 0),
    Among("ան", -4, 1, 0),
    Among("ության", -1, 1, 0),
    Among("վան", -2, 1, 0),
    Among("ին", -7, 1, 0),
    Among("երին", -1, 1, 0),
    Among("ներին", -1, 1, 0),
    Among("ությանն", -10, 1, 0),
    Among("ոջ", 0, 1, 0),
    Among("ությանս", 0, 1, 0),
    Among("վանս", 0, 1, 0),
    Among("ոջս", 0, 1, 0),
    Among("ով", 0, 1, 0),
    Among("երով", -1, 1, 0),
    Among("ներով", -1, 1, 0),
    Among("անով", -3, 1, 0),
    Among("վով", -4, 1, 0),
];
static G_V: &[u8] = &[209, 4, 128, 0, 18];

#[derive(Default)]
struct Local {
    i_p2: i32,
    i_pv: i32,
}

fn r_mark_regions(z: &mut Word, l: &mut Local) -> Stem {
    l.i_pv = z.l;
    l.i_p2 = z.l;
    {
        let v_1 = z.c;
        'lab0: {
            {
                let ret = z.outside(G_V, 1377, 1413, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            l.i_pv = z.c;
            {
                let ret = z.inside(G_V, 1377, 1413, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                let ret = z.outside(G_V, 1377, 1413, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            {
                let ret = z.inside(G_V, 1377, 1413, true);
                if ret < 0 {
                    break 'lab0;
                }
                z.c += ret;
            }
            l.i_p2 = z.c;
        }
        z.c = v_1;
    }
    Ok(true)
}

fn r_r2(z: &mut Word, l: &mut Local) -> Stem {
    Ok(l.i_p2 <= z.c)
}

fn r_adjective(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.among_back(A_0) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    Ok(true)
}

fn r_verb(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.among_back(A_1) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    Ok(true)
}

fn r_noun(z: &mut Word) -> Stem {
    z.ket = z.c;
    if z.among_back(A_2) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    z.delete()?;
    Ok(true)
}

fn r_ending(z: &mut Word, l: &mut Local) -> Stem {
    z.ket = z.c;
    if z.among_back(A_3) == 0 {
        return Ok(false);
    }
    z.bra = z.c;
    if !r_r2(z, l)? {
        return Ok(false);
    }
    z.delete()?;
    Ok(true)
}

/// Leaves the stem in the word.
pub fn stem(z: &mut Word) -> Stem {
    let l = &mut Local::default();
    r_mark_regions(z, l)?;
    z.lb = z.c;
    z.c = z.l;
    {
        if z.c < l.i_pv {
            return Ok(false);
        }
        let v_1 = z.lb;
        z.lb = l.i_pv;
        {
            let v_2 = z.l - z.c;
            r_ending(z, l)?;
            z.c = z.l - v_2;
        }
        {
            let v_3 = z.l - z.c;
            r_verb(z)?;
            z.c = z.l - v_3;
        }
        {
            let v_4 = z.l - z.c;
            r_adjective(z)?;
            z.c = z.l - v_4;
        }
        {
            let v_5 = z.l - z.c;
            r_noun(z)?;
            z.c = z.l - v_5;
        }
        z.lb = v_1;
    }
    z.c = z.lb;
    Ok(true)
}

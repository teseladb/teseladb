//! The scripts that a reordering names, by their codes and by their names in Unicode.

use crate::reorder::Reordering;
use crate::root::root;

/// The codes of the scripts a reordering can name, once each.
const SCRIPTS: &str = "\
    adlm aghb ahom arab armi armn avst bali bamu bass batk beng berf bhks bopo brah bugi buhd cakm cans cari cham \
    cher chrs copt cpmn cprt cyrl deva diak dogr dsrt dupl egyp elba elym ethi gara geor glag gong gonm goth gran \
    grek gujr gukh guru hang hani hano hans hant hatr hebr hira hluw hmng hmnp hrkt hung ital java jurc kali kana \
    kawi khar khmr khoj kits knda krai kthi lana laoo latn lepc limb lina linb lisu lyci lydi mahj maka mand mani \
    marc medf mend merc mero miao mlym modi mong mroo mtei mult mymr nagm nand narb nbat newa nkoo nshu ogam olck \
    onao orkh orya osge osma ougr palm pauc perm phag phli phlp phnx plrd prti qaac rjng rohg runr samr sarb saur \
    seal shaw shrd sidd sidt sind sinh sogd sogo sora soyo sund sunu sylo syrc tagb takr tale talu taml tang tavt \
    tayo telu tfng tglg thaa thai tibt tirh tnsa todr tols toto tutg ugar vaii vith wara wcho xpeo xsux yezi yiii \
    zanb zzzz";
/// The codes with no group of their own: they change nothing and can be there more than once.
const UNGROUPED: &str = "\
    afak aran blis brai cirt cyrs egyd egyh geok hanb hntl inds jamo jpan kore kpel latf latg loma maya moon nkgb \
    pcun phlv qaai roro sara sgnw syre syrj syrn teng visp wole zinh zmth zsye zsym zxxx zyyy";

/// The names of the scripts, and their codes.
const NAMES: &str = "\
    adlam=adlm anatolianhieroglyphs=hluw arabic=arab armenian=armn avestan=avst balinese=bali bamum=bamu \
    bassavah=bass batak=batk bengali=beng beriaerfe=berf bhaiksuki=bhks bopomofo=bopo brahmi=brah braille=brai \
    buginese=bugi buhid=buhd canadianaboriginal=cans carian=cari caucasianalbanian=aghb chakma=cakm \
    cherokee=cher chorasmian=chrs common=zyyy coptic=copt cuneiform=xsux cypriot=cprt cyprominoan=cpmn \
    cyrillic=cyrl deseret=dsrt devanagari=deva divesakuru=diak dogra=dogr duployan=dupl egyptianhieroglyphs=egyp \
    elbasan=elba elymaic=elym ethiopic=ethi garay=gara georgian=geor glagolitic=glag gothic=goth grantha=gran \
    greek=grek gujarati=gujr gunjalagondi=gong gurmukhi=guru gurungkhema=gukh han=hani hangul=hang \
    hanifirohingya=rohg hanunoo=hano hatran=hatr hebrew=hebr hiragana=hira imperialaramaic=armi inherited=zinh \
    inscriptionalpahlavi=phli inscriptionalparthian=prti javanese=java kaithi=kthi kannada=knda katakana=kana \
    katakanaorhiragana=hrkt kayahli=kali kharoshthi=khar khitansmallscript=kits khmer=khmr khojki=khoj \
    khudawadi=sind kiratrai=krai lao=laoo latin=latn lepcha=lepc limbu=limb lineara=lina linearb=linb \
    lycian=lyci lydian=lydi mahajani=mahj makasar=maka malayalam=mlym mandaic=mand manichaean=mani marchen=marc \
    masaramgondi=gonm medefaidrin=medf meeteimayek=mtei mendekikakui=mend meroiticcursive=merc \
    meroitichieroglyphs=mero miao=plrd mongolian=mong mro=mroo multani=mult myanmar=mymr nabataean=nbat \
    nagmundari=nagm nandinagari=nand newtailue=talu nko=nkoo nushu=nshu nyiakengpuachuehmong=hmnp ogham=ogam \
    olchiki=olck oldhungarian=hung olditalic=ital oldnortharabian=narb oldpermic=perm oldpersian=xpeo \
    oldsogdian=sogo oldsoutharabian=sarb oldturkic=orkh olduyghur=ougr olonal=onao oriya=orya osage=osge \
    osmanya=osma pahawhhmong=hmng palmyrene=palm paucinhau=pauc phagspa=phag phoenician=phnx psalterpahlavi=phlp \
    qaac=copt qaai=zinh rejang=rjng runic=runr samaritan=samr saurashtra=saur sharada=shrd shavian=shaw \
    siddham=sidd sidetic=sidt signwriting=sgnw sinhala=sinh sogdian=sogd sorasompeng=sora soyombo=soyo \
    sundanese=sund sunuwar=sunu sylotinagri=sylo syriac=syrc tagalog=tglg tagbanwa=tagb taile=tale taitham=lana \
    taiviet=tavt taiyo=tayo takri=takr tamil=taml tangsa=tnsa tangut=tang telugu=telu thaana=thaa tibetan=tibt \
    tifinagh=tfng tirhuta=tirh todhri=todr tolongsiki=tols tulutigalari=tutg ugaritic=ugar unknown=zzzz vai=vaii \
    vithkuqi=vith wancho=wcho warangciti=wara yezidi=yezi yi=yiii zanabazarsquare=zanb";
/// What is of no script.
const GROUPS: [&str; 5] = ["space", "punct", "symbol", "currency", "digit"];

fn is_ungrouped(code: &str) -> bool {
    UNGROUPED.split(' ').any(|script| script == code)
}

fn is_known(code: &str) -> bool {
    match code.len() {
        4 => SCRIPTS.split(' ').any(|script| script == code) || is_ungrouped(code),
        _ => GROUPS.contains(&code),
    }
}

/// The code of what the rules of a collation name in a `[reorder]`.
pub(crate) fn code_of(name: &str) -> Option<String> {
    let name = name.to_ascii_lowercase();
    if name == "others" {
        return Some("zzzz".into());
    }
    if is_known(&name) {
        return Some(name);
    }
    let name = name.replace(['_', '-'], "");
    let mut names = NAMES.split(' ').filter_map(|pair| pair.split_once('='));
    names.find(|(long, _)| *long == name).map(|(_, code)| code.to_owned())
}

/// The first code of the group, for the codes that go in one.
fn group_of(code: &str) -> &str {
    match code {
        "qaac" => "copt",
        "hans" | "hant" => "hani",
        "hrkt" | "kana" => "hira",
        "mero" => "merc",
        "plrd" => "miao",
        _ => code,
    }
}

/// The order of the scripts that some codes in lower case ask for: those of the scripts and of the groups of what is of no
/// script, and `zzzz` for the others. `None` if some of them is not one, or is there twice; `Some(None)` if nothing moves.
pub fn reordering_of(codes: &[String]) -> Option<Option<Reordering>> {
    // The tables of the order are of a version with fewer scripts, and do not tell of all of them that they are twice.
    let again = |(at, code): (usize, &String)| {
        codes[..at].iter().any(|before| group_of(before) == group_of(code)) && !is_ungrouped(code)
    };
    if !codes.iter().all(|code| is_known(code)) || codes.iter().enumerate().any(again) {
        return None;
    }
    Reordering::new(codes, root().groups()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reordering(value: &str) -> Option<Option<Reordering>> {
        reordering_of(&value.split('-').map(str::to_owned).collect::<Vec<_>>())
    }

    /// The reference opened a locale with each pair of codes: those of one group cannot go together, and those with none
    /// go with any.
    #[test]
    fn a_group_of_scripts_is_named_once() {
        const TOGETHER: [&str; 5] =
            ["copt qaac", "hani hans hant", "hira hrkt kana", "merc mero", "miao plrd"];
        let codes = || SCRIPTS.split(' ').chain(UNGROUPED.split(' ')).chain(GROUPS);
        for a in codes() {
            assert!(reordering(a).is_some(), "{a}");
            for b in codes() {
                let same = a == b && !UNGROUPED.split(' ').any(|code| code == a)
                    || TOGETHER.iter().any(|g| {
                        g.split(' ').any(|code| code == a) && g.split(' ').any(|code| code == b)
                    });
                assert_eq!(reordering(&format!("{a}-{b}")).is_none(), same, "{a}-{b}");
            }
        }
        for bad in
            ["", "true", "nope", "default", "others", "others-digit", "latn-default", "latin"]
        {
            assert!(reordering(bad).is_none(), "{bad}");
        }
        assert!(reordering("zzzz-latn-zzzz").is_none());
    }

    #[test]
    fn a_script_has_a_code_and_a_name() {
        for (name, code) in [
            ("Grek", "grek"),
            ("Greek", "grek"),
            ("Old_Italic", "ital"),
            ("old-italic", "ital"),
            ("others", "zzzz"),
            ("Space", "space"),
        ] {
            assert_eq!(code_of(name).as_deref(), Some(code), "{name}");
        }
        assert!(
            NAMES.split(' ').all(|pair| pair.split_once('=').is_some_and(|(_, c)| is_known(c)))
        );
        assert_eq!(code_of("default"), None);
    }
}

//! Collations with rules that somebody wrote. The answers are those of the ICU of the reference of 019 to the same rules.

use teseladb_collation::{RuleCollation, RuleTexts};

fn below(locale: &str, rules: &str, pairs: &[(&str, &str)]) {
    let c = RuleCollation::new(locale, rules).unwrap_or_else(|e| panic!("{rules}: {e}"));
    for (a, b) in pairs {
        assert!(c.sort_key(a) < c.sort_key(b), "{locale} {rules}: {a} {b}");
    }
}

#[test]
fn the_rules_go_after_those_of_the_locale() {
    below("", "&a < g", &[("a", "g"), ("g", "b"), ("Abernathy", "apple"), ("green", "bird")]);
    below("sv", "&a < g", &[("z", "ö"), ("g", "b")]);
    below("zh", "&a < g", &[("我", "一"), ("g", "b")]);
    below("da", "&a < g", &[("z", "å"), ("A", "a"), ("g", "b")]);
    below("", "", &[("a", "b"), ("a", "A")]);
}

#[test]
fn the_rules_of_a_locale_are_imported() {
    let phonebook = "[import de-u-co-phonebk]";
    below("", phonebook, &[("ad", "ä"), ("ä", "af")]);
    below("", "[import de-u-co-phonebk][import sv]&y < x", &[("y", "x"), ("x", "z")]);
    for rules in ["[import en]", "[import xx]", "[import und]", "[import zh]", "[import de]"] {
        below("", rules, &[("a", "b")]);
    }
}

#[test]
fn the_rules_set_the_options() {
    let c = RuleCollation::new("", "[strength 1]").expect("rules");
    assert_eq!(c.sort_key("a"), c.sort_key("à"));
    assert_eq!(c, RuleCollation::new("", "[strength 1]").expect("rules"));
    assert!(format!("{c:?}").contains("[strength 1]"));
    below("", "[reorder Greek]", &[("α", "a"), ("a", "я")]);
    below("", "[reorder Grek others Latn]", &[("α", "я"), ("я", "a")]);
    let accepted = ["Jpan", "Hans", "Adlam Grek", "Old_Italic Space", "Zzzz", "others", ""];
    for names in accepted {
        below("", &format!("[reorder {names}]"), &[("a", "b")]);
    }
}

#[test]
fn rules_that_are_not_right_have_the_name_of_their_error() {
    let cases = [
        ("!!wrong!!", "U_INVALID_FORMAT_ERROR"),
        ("&a <", "U_INVALID_FORMAT_ERROR"),
        ("[strength 9]", "U_INVALID_FORMAT_ERROR"),
        ("[reorder nothing]", "U_INVALID_FORMAT_ERROR"),
        ("[reorder default]", "U_INVALID_FORMAT_ERROR"),
        ("&[before 2]b < a", "U_INVALID_FORMAT_ERROR"),
        ("&'a < b", "U_INVALID_FORMAT_ERROR"),
        ("& < b", "U_INVALID_FORMAT_ERROR"),
        ("&a|b < c", "U_INVALID_FORMAT_ERROR"),
        ("[import -]", "U_INVALID_FORMAT_ERROR"),
        ("[hiraganaQ on]", "U_INVALID_FORMAT_ERROR"),
        ("[import xx-u-co-nothing]", "U_MISSING_RESOURCE_ERROR"),
        ("&[before 1][first tertiary ignorable] < a", "U_UNSUPPORTED_ERROR"),
        ("&[last tertiary ignorable] < a", "U_UNSUPPORTED_ERROR"),
        ("&[last implicit] < a", "U_UNSUPPORTED_ERROR"),
        ("&[before 2][first tertiary ignorable] << a", "U_UNSUPPORTED_ERROR"),
        ("&a < \u{1100}a", "U_UNSUPPORTED_ERROR"),
        ("&\u{378} < a", "U_UNSUPPORTED_ERROR"),
        ("&\u{378} << a", "U_UNSUPPORTED_ERROR"),
        ("&[last trailing] < a", "U_ILLEGAL_ARGUMENT_ERROR"),
        ("[reorder Grek Latn Grek]", "U_ILLEGAL_ARGUMENT_ERROR"),
        ("[reorder Kana Hira]", "U_ILLEGAL_ARGUMENT_ERROR"),
        ("[reorder digit digit]", "U_ILLEGAL_ARGUMENT_ERROR"),
        ("[reorder Grek others Latn others]", "U_ILLEGAL_ARGUMENT_ERROR"),
        ("&a <<<< b <<<< c <<<< d <<<< e", "U_BUFFER_OVERFLOW_ERROR"),
    ];
    for (rules, name) in cases {
        let error = RuleCollation::new("", rules).expect_err(rules);
        assert_eq!(error.name, name, "{rules}: {error}");
    }
}

#[test]
fn the_texts_come_back_as_they_were_written() {
    let bytes = include_bytes!("../data/rules.bin");
    let texts = RuleTexts::from_bytes(bytes).expect("texts");
    assert!(!texts.homeless.is_empty());
    assert_eq!(RuleTexts::from_bytes(&texts.to_bytes()).expect("texts"), texts);
    for wrong in [&b"TSLRUL02"[..], b"TSLRUL01", &bytes[..bytes.len() / 2]] {
        assert!(RuleTexts::from_bytes(wrong).is_err());
    }
}

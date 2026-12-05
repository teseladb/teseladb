// Origin: 3ff898b789afe42b7cf88dfd8a94b9e9caed3e0422f221c1b386971e0a493347
//! The tests of the original's precompiled charsmap (R6), translated. The original runs them on a charsmap of its
//! own; these run on the part of the multilingual Unigram model's charsmap that the test data carries, with the
//! answers the reference library gives for that charsmap (they differ from the original's in the offsets only, which
//! this code does not expose). The serialization test checks the original's base64 field, which the model file does
//! not have.

use super::load;

#[test]
fn test_load_precompiled_map() {
    let data = load("unigram-capped");
    let map = data.charsmap();
    assert_eq!(map.transform("\u{fb01}".as_bytes()), Some("fi"));
    assert_eq!(map.transform(b" "), None);
    assert_eq!(map.transform("𝔾".as_bytes()), Some("G"));
    assert_eq!(map.transform("𝕠".as_bytes()), Some("o"));
    assert_eq!(map.transform("\u{200d}".as_bytes()), Some(" "));
}

#[test]
fn test_precompiled_failure_mode() {
    let data = load("unigram-capped");
    let mut out = String::new();
    data.charsmap().normalize_str("เขาไม่ได้พูดสักคำ", &mut out);
    assert_eq!(out, "เขาไม\u{e48}ได\u{e49}พ\u{e39}ดส\u{e31}กค\u{e4d}า");
}

#[test]
fn test_precompiled_hindi() {
    let data = load("unigram-capped");
    let mut out = String::new();
    data.charsmap().normalize_str("\u{95c}\u{940} दुख", &mut out);
    assert_eq!(out, "ड\u{93c}ी द\u{941}ख");
}

#[test]
fn test_precompiled_multi_char_replace_bug() {
    let data = load("unigram-capped");
    let map = data.charsmap();
    // آپ: the first grapheme is two characters, and the map replaces it whole.
    let original = [0xd8, 0xa7, 0xd9, 0x93];
    assert_eq!(map.transform(&original), Some("آ"));
    let mut out = String::new();
    map.normalize_str(std::str::from_utf8(&original).unwrap(), &mut out);
    assert_eq!(out, "آ");
}

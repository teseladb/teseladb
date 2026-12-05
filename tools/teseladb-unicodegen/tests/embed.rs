//! The tables of the embedding tokenizers (026 T064): the pinned files give the committed
//! `crates/teseladb-embed/src/tokenizer/tables.rs` byte for byte, each table holds the version of
//! Unicode the reference follows for its piece, and missing data or a stale file are errors that
//! say what to do.

use std::fs;
use std::path::{Path, PathBuf};

use teseladb_unicodegen::embed::{EMBED_LIST, EMBED_OUTPUT, EmbedTables, build_embed};
use teseladb_unicodegen::run;

fn repo() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn tables() -> EmbedTables {
    build_embed(&repo()).unwrap()
}

/// The value of the range of `ranges` that holds `cp`, or 0.
fn value(ranges: &[(u32, u32, u8)], cp: u32) -> u8 {
    ranges.iter().find(|(a, b, _)| (*a..=*b).contains(&cp)).map_or(0, |r| r.2)
}

/// A repository in a temporary directory whose embed list points at `data`.
fn fake_repo(name: &str, data: &Path) -> PathBuf {
    let root = std::env::temp_dir().join(format!("unicodegen-embed-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("scripts")).unwrap();
    fs::write(root.join("scripts").join(EMBED_LIST), format!("# dest {}\n", data.display()))
        .unwrap();
    root
}

fn real_data() -> PathBuf {
    let text = fs::read_to_string(repo().join("scripts").join(EMBED_LIST)).unwrap();
    repo().join(text.lines().find_map(|l| l.strip_prefix("# dest ")).unwrap())
}

#[test]
fn the_pinned_files_give_the_committed_tables() {
    let t = tables();
    assert_eq!(t.to_source(), fs::read_to_string(repo().join(EMBED_OUTPUT)).unwrap());
    assert_eq!(run(&["embed".into(), "--check".into()], &repo()).0, 0);
}

#[test]
fn the_classes_are_those_of_the_reference() {
    let c = tables().classes;
    let (control, space, punct, mark, cjk) = (0x01, 0x02, 0x04, 0x08, 0x10);
    // Cleaning removes NUL, U+FFFD, controls, format characters and private use, but turns tab,
    // line feed and carriage return into spaces.
    for cp in [0x0000, 0x0001, 0x007F, 0x00AD, 0xFFFD, 0xE000, 0xF_0000, 0x10_FFFD] {
        assert_eq!(value(&c, cp) & control, control, "U+{cp:04X}");
    }
    for cp in [0x09, 0x0A, 0x0D] {
        assert_eq!(value(&c, cp), space, "U+{cp:04X}");
    }
    assert_eq!(value(&c, 0x20), space);
    assert_eq!(value(&c, 0x3000), space);
    assert_eq!(value(&c, 0x2028), space);
    // ASCII punctuation, symbols included, and P* of 8.0.0.
    for cp in b"!$+^~".map(u32::from) {
        assert_eq!(value(&c, cp), punct, "U+{cp:04X}");
    }
    assert_eq!(value(&c, 0x00BF), punct);
    assert_eq!(value(&c, 0x00A2), 0, "a symbol outside ASCII is not punctuation");
    // Mn of 8.0.0: U+08D4 is Mn from 9.0.0 on, so the reference keeps it.
    assert_eq!(value(&c, 0x0301), mark);
    assert_eq!(value(&c, 0x08E3), mark);
    assert_eq!(value(&c, 0x08D4), 0);
    // The categories are read from the lines of the file: the ideographs inside a range have
    // none, its first and last code points have theirs (Lo, none of the flags).
    assert_eq!(value(&c, 0x4E00), cjk);
    assert_eq!(value(&c, 0x4E01), cjk);
    assert_eq!(value(&c, 0x2_F800), cjk);
    assert_eq!(value(&c, 0x2_FA20), 0);
    assert_eq!(value(&c, b'a'.into()), 0);
}

#[test]
fn nfd_is_that_of_unicode_9() {
    let t = tables();
    let decomposition =
        |cp: u32| t.decompositions.iter().find(|(c, _)| *c == cp).map(|(_, d)| d.clone());
    assert_eq!(decomposition(0x00E9), Some(vec![0x0065, 0x0301]));
    assert_eq!(decomposition(0x1E69), Some(vec![0x0073, 0x0323, 0x0307]));
    assert_eq!(decomposition(0x0344), Some(vec![0x0308, 0x0301]));
    assert_eq!(decomposition(0x2126), Some(vec![0x03A9]));
    // Compatibility decompositions are not NFD; Hangul syllables go by their algorithm; the
    // decompositions of 16.0.0 are not in 9.0.0.
    assert_eq!(decomposition(0x00BD), None);
    assert_eq!(decomposition(0xAC00), None);
    assert_eq!(decomposition(0x1_611E), None);
    assert!(t.decompositions.iter().all(|(_, d)| (1..=4).contains(&d.len())));
    assert_eq!(value(&t.combining_classes, 0x0301), 230);
    assert_eq!(value(&t.combining_classes, 0x0323), 220);
    assert_eq!(value(&t.combining_classes, 0x0041), 0);
}

#[test]
fn lowercase_is_that_of_unicode_17() {
    let t = tables();
    let lower = |cp: u32| t.lowercase.iter().find(|(c, _)| *c == cp).map(|(_, l)| *l);
    assert_eq!(lower(0x41), Some(0x61));
    assert_eq!(lower(0x03A3), Some(0x03C3));
    assert_eq!(lower(0x1C89), Some(0x1C8A));
    assert_eq!(lower(0xA7CE), Some(0xA7CF), "new in 17.0.0");
    assert_eq!(lower(0x61), None);
    assert_eq!(lower(0x00DF), None);
    assert_eq!(t.lowercase_expanded, vec![(0x0130, vec![0x0069, 0x0307])]);
}

#[test]
fn the_categories_are_those_of_unicode_16() {
    let g = tables().categories;
    // Codes: 1 Lu, 2 Ll, 5 Lo, 6 Mn, 9 Nd, 23 Zs, 0 unassigned.
    assert_eq!(value(&g, 0x41), 1);
    assert_eq!(value(&g, 0x61), 2);
    assert_eq!(value(&g, 0x4E01), 5, "inside a range");
    assert_eq!(value(&g, 0x0301), 6);
    assert_eq!(value(&g, 0x31), 9);
    assert_eq!(value(&g, 0x20), 23);
    assert_eq!(value(&g, 0x1C89), 1, "new in 16.0.0");
    assert_eq!(value(&g, 0x088F), 0, "new in 17.0.0");
    assert_eq!(value(&g, 0x0378), 0);
}

#[test]
fn the_grapheme_properties_are_those_of_unicode_17() {
    let g = tables().graphemes;
    // Low four bits: 1 CR, 2 LF, 3 Control, 4 Extend, 5 ZWJ, 6 Regional_Indicator, 7 Prepend,
    // 8 SpacingMark, 9 L, 10 V, 11 T, 12 LV, 13 LVT; 0x10 Extended_Pictographic; InCB after bit 5:
    // 1 Linker, 2 Consonant, 3 Extend.
    assert_eq!(value(&g, 0x0D), 1);
    assert_eq!(value(&g, 0x0A), 2);
    assert_eq!(value(&g, 0x00), 3);
    assert_eq!(value(&g, 0x0300), 4 | (3 << 5));
    assert_eq!(value(&g, 0x200D), 5 | (3 << 5));
    assert_eq!(value(&g, 0x1_F1E6), 6);
    assert_eq!(value(&g, 0x0600), 7);
    assert_eq!(value(&g, 0x0903), 8);
    assert_eq!(value(&g, 0x1100), 9);
    assert_eq!(value(&g, 0x1161), 10);
    assert_eq!(value(&g, 0x11A8), 11);
    assert_eq!(value(&g, 0xAC00), 12);
    assert_eq!(value(&g, 0xAC01), 13);
    assert_eq!(value(&g, 0x1_F600), 0x10);
    assert_eq!(value(&g, 0x094D), 4 | (1 << 5));
    assert_eq!(value(&g, 0x0915), 2 << 5);
    assert_eq!(value(&g, b'a'.into()), 0);
}

#[test]
fn the_sentence_breaks_are_those_of_unicode_17() {
    let s = tables().sentences;
    // Codes: 1 CR, 2 LF, 3 Extend, 4 Sep, 5 Format, 6 Sp, 7 Lower, 8 Upper, 9 OLetter, 10 Numeric,
    // 11 ATerm, 12 SContinue, 13 STerm, 14 Close; 0 Other.
    for (cp, code) in [
        (0x0D, 1),
        (0x0A, 2),
        (0x0301, 3),
        (0x2029, 4),
        (0x00AD, 5),
        (0x20, 6),
        (0x61, 7),
        (0x41, 8),
        (0x05D0, 9),
        (0x31, 10),
        (0x2E, 11),
        (0x2C, 12),
        (0x21, 13),
        (0x3002, 13),
        (0x22, 14),
        (0x28, 14),
        (0x24, 0),
    ] {
        assert_eq!(value(&s, cp), code, "U+{cp:04X}");
    }
}

#[test]
fn missing_data_and_stale_tables_are_errors() {
    // No data: the message says how to get it.
    let empty = std::env::temp_dir().join(format!("unicodegen-embed-empty-{}", std::process::id()));
    let root = fake_repo("missing", &empty);
    let (code, message) = run(&["embed".into()], &root);
    assert_eq!(code, 1);
    assert!(
        message.contains("run scripts/fetch-pinned.sh scripts/unicode-embed.sha256"),
        "{message}"
    );
    fs::remove_dir_all(&root).unwrap();
    // With the data and without the output's directory, writing fails; with it, the tables are
    // written and check; a different file does not.
    let root = fake_repo("write", &real_data());
    assert_eq!(run(&["embed".into()], &root).0, 1);
    fs::create_dir_all(root.join(EMBED_OUTPUT).parent().unwrap()).unwrap();
    assert_eq!(run(&["embed".into()], &root).0, 0);
    assert_eq!(
        fs::read(root.join(EMBED_OUTPUT)).unwrap(),
        fs::read(repo().join(EMBED_OUTPUT)).unwrap()
    );
    assert_eq!(run(&["embed".into(), "--check".into()], &root).0, 0);
    fs::write(root.join(EMBED_OUTPUT), "old").unwrap();
    let (code, message) = run(&["embed".into(), "--check".into()], &root);
    assert_eq!(code, 1);
    assert!(message.contains("tables.rs is not what the generator writes"), "{message}");
    assert_eq!(run(&["--check".into(), "embed".into()], &root).0, 2);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_data_file_that_does_not_read_is_an_error() {
    let broken =
        std::env::temp_dir().join(format!("unicodegen-embed-data-broken-{}", std::process::id()));
    let _ = fs::remove_dir_all(&broken);
    for f in ["8.0.0/ucd", "9.0.0/ucd", "17.0.0/ucd"] {
        fs::create_dir_all(broken.join(f)).unwrap();
    }
    fs::write(broken.join("9.0.0/ucd/UnicodeData.txt"), "0041;A;Lu;0;L\n").unwrap();
    let root = fake_repo("broken", &broken);
    let err = build_embed(&root).unwrap_err();
    assert!(err.contains("9.0.0 UnicodeData.txt:1: 5 fields, not 15"), "{err}");
    fs::write(broken.join("9.0.0/ucd/UnicodeData.txt"), "ZZZZ;A;Lu;0;L;;;;;N;;;;;\n").unwrap();
    let err = build_embed(&root).unwrap_err();
    assert!(err.contains("'ZZZZ' is not a code point"), "{err}");
    fs::remove_dir_all(&root).unwrap();
    fs::remove_dir_all(&broken).unwrap();
}

#[test]
fn the_binary_checks_the_embed_tables() {
    let bin = env!("CARGO_BIN_EXE_teseladb-unicodegen");
    let ok = std::process::Command::new(bin).args(["embed", "--check"]).output().unwrap();
    assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
    assert!(String::from_utf8_lossy(&ok.stdout).contains("tables.rs is up to date"));
}

//! The Unicode tables of the tokenizers (026 T064) against the conformance tests of the Unicode data pinned by
//! `scripts/unicode-embed.sha256`: the grapheme clusters of Unicode 17.0.0 (`GraphemeBreakTest.txt`) and NFD of
//! Unicode 9.0.0 (`NormalizationTest.txt`), the versions the reference tokenizer library follows for those pieces.

use std::collections::BTreeSet;
use std::path::PathBuf;

use teseladb_embed::chunk::sentences;
use teseladb_embed::tokenizer::grapheme::next_boundary;
use teseladb_embed::tokenizer::tables;
use teseladb_embed::tokenizer::unicode;

/// Under Miri every this-many line of a conformance file is checked, and native runs check every line: the files hold
/// tens of thousands of cases that Miri interprets one instruction at a time.
const LINE_STEP: usize = if cfg!(miri) { 61 } else { 1 };
/// Under Miri every this-many line of the sentence conformance file is checked: it holds 512 cases, each a few
/// characters that Miri reads in milliseconds.
const SENTENCE_LINE_STEP: usize = if cfg!(miri) { 3 } else { 1 };
/// Under Miri every this-many code point is checked, and native runs check all 1,114,112.
const CODE_POINT_STEP: usize = if cfg!(miri) { 4_093 } else { 1 };

/// Bytes of NormalizationTest.txt read under Miri: part 0 and some 400 lines of part 1.
const NFD_MIRI_BYTES: usize = 48 * 1024;
/// Under Miri every this-many code point below the last part-1 code point read is checked.
const NFD_MIRI_CODE_POINT_STEP: usize = 7;

fn pinned_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tools/unicode/embed").join(name)
}

fn missing(path: &std::path::Path, e: &std::io::Error) -> ! {
    panic!("{}: {e}; run scripts/fetch-pinned.sh scripts/unicode-embed.sha256", path.display())
}

/// `name` in the directory `scripts/fetch-pinned.sh scripts/unicode-embed.sha256` downloads into.
fn pinned(name: &str) -> String {
    let path = pinned_path(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| missing(&path, &e))
}

/// The first whole lines of `name` within `bytes` bytes.
fn pinned_head(name: &str, bytes: usize) -> String {
    use std::io::Read;
    let path = pinned_path(name);
    let file = std::fs::File::open(&path).unwrap_or_else(|e| missing(&path, &e));
    let mut head = Vec::with_capacity(bytes);
    file.take(bytes as u64).read_to_end(&mut head).unwrap_or_else(|e| missing(&path, &e));
    let end = head.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    head.truncate(end);
    String::from_utf8(head).expect("the pinned file is UTF-8")
}

fn hex(s: &str) -> char {
    char::from_u32(u32::from_str_radix(s, 16).unwrap()).unwrap()
}

/// The grapheme boundaries of `text`, as byte offsets, from 0 to its length.
fn boundaries(text: &str) -> Vec<usize> {
    let mut out = vec![0];
    let mut at = 0;
    while at < text.len() {
        let next = next_boundary(text, at);
        assert!(next > at && text.is_char_boundary(next), "{text:?} at {at}: {next}");
        out.push(next);
        at = next;
    }
    out
}

#[test]
fn grapheme_clusters_pass_the_conformance_test_of_unicode_17() {
    let data = pinned("17.0.0/ucd/auxiliary/GraphemeBreakTest.txt");
    let mut cases = 0;
    for (n, line) in data.lines().enumerate() {
        let rule = line.split('#').next().unwrap().trim();
        if rule.is_empty() {
            continue;
        }
        cases += 1;
        if !n.is_multiple_of(LINE_STEP) {
            continue;
        }
        let mut text = String::new();
        let mut expected = Vec::new();
        for token in rule.split_whitespace() {
            match token {
                "÷" => expected.push(text.len()),
                "×" => {}
                cp => text.push(hex(cp)),
            }
        }
        assert_eq!(boundaries(&text), expected, "GraphemeBreakTest.txt:{}: {line}", n + 1);
    }
    assert_eq!(cases, 766);
}

#[test]
fn a_grapheme_cluster_never_holds_more_than_its_rules_join() {
    assert_eq!(boundaries(""), vec![0]);
    assert_eq!(boundaries("e\u{301}x"), vec![0, 3, 4]);
    assert_eq!(boundaries("\r\n\n"), vec![0, 2, 3]);
    // Four regional indicators are two flags.
    assert_eq!(boundaries("\u{1F1EA}\u{1F1F8}\u{1F1EB}\u{1F1F7}"), vec![0, 8, 16]);
    // An emoji ZWJ sequence is one cluster; a ZWJ before a letter is not joined to it.
    assert_eq!(boundaries("\u{1F469}\u{200D}\u{1F4BB}a"), vec![0, 11, 12]);
    assert_eq!(boundaries("a\u{200D}\u{1F4BB}"), vec![0, 4, 8]);
    // Devanagari KA + VIRAMA + SSA is one conjunct (GB9c).
    assert_eq!(boundaries("\u{915}\u{94D}\u{937}"), vec![0, 9]);
    // A boundary in the middle of a text starts a cluster.
    let text = "ab\u{301}c";
    assert_eq!(next_boundary(text, 1), 4);
    assert_eq!(next_boundary(text, text.len()), text.len());
}

/// The sentence boundaries of `text`, as byte offsets, from 0 to its length.
fn sentence_boundaries(text: &str) -> Vec<usize> {
    let mut out = vec![0];
    let mut at = 0;
    while at < text.len() {
        let next = sentences::next_break(text, at);
        assert!(next > at && text.is_char_boundary(next), "{text:?} at {at}: {next}");
        out.push(next);
        at = next;
    }
    out
}

#[test]
fn sentences_pass_the_conformance_test_of_unicode_17() {
    let data = pinned("17.0.0/ucd/auxiliary/SentenceBreakTest.txt");
    let mut cases = 0;
    for (n, line) in data.lines().enumerate() {
        let rule = line.split('#').next().unwrap().trim();
        if rule.is_empty() {
            continue;
        }
        cases += 1;
        if !n.is_multiple_of(SENTENCE_LINE_STEP) {
            continue;
        }
        let mut text = String::new();
        let mut expected = Vec::new();
        for token in rule.split_whitespace() {
            match token {
                "÷" => expected.push(text.len()),
                "×" => {}
                cp => text.push(hex(cp)),
            }
        }
        assert_eq!(sentence_boundaries(&text), expected, "SentenceBreakTest.txt:{}: {line}", n + 1);
    }
    assert_eq!(cases, 512);
}

#[test]
fn sentences_end_at_their_terminators() {
    assert_eq!(sentence_boundaries(""), vec![0]);
    let text = "Hola. ¿Qué tal? Bien.\n\nOtra";
    // A paragraph separator ends a sentence, and each one after it is a sentence of its own.
    assert_eq!(sentence_boundaries(text), vec![0, 6, 18, 24, 25, text.len()]);
    // An abbreviation followed by a lowercase word does not end a sentence (SB8), nor a decimal point (SB6).
    assert_eq!(sentence_boundaries("Mide 3.5 m. o más. Fin"), vec![0, 20, 23]);
    // Ideographic full stop.
    assert_eq!(sentence_boundaries("東京。大阪。"), vec![0, 9, 18]);
    assert_eq!(unicode::sentence_break('.'), tables::SB_ATERM);
    // SB8 looks ahead at most LOOKAHEAD_BYTES for the lowercase letter.
    let near = format!("Fin. {} x", "1".repeat(100));
    assert_eq!(sentence_boundaries(&near), vec![0, near.len()]);
    let far = format!("Fin. {} x", "1".repeat(sentences::LOOKAHEAD_BYTES));
    assert_eq!(sentence_boundaries(&far), vec![0, 5, far.len()]);
}

/// NFD by the tables: full canonical decompositions, then the canonical ordering of the combining marks.
fn nfd(text: &str) -> String {
    let mut out: Vec<char> = Vec::new();
    for c in text.chars() {
        match unicode::canonical_decomposition(c) {
            Some(d) => out.extend_from_slice(d.as_slice()),
            None => out.push(c),
        }
    }
    let mut start = 0;
    while start < out.len() {
        if unicode::combining_class(out[start]) == 0 {
            start += 1;
            continue;
        }
        let end = (start..out.len())
            .find(|&i| unicode::combining_class(out[i]) == 0)
            .unwrap_or(out.len());
        out[start..end].sort_by_key(|&c| unicode::combining_class(c));
        start = end;
    }
    out.into_iter().collect()
}

#[test]
fn nfd_passes_the_conformance_test_of_unicode_9() {
    let name = "9.0.0/ucd/NormalizationTest.txt";
    // Under Miri, which reads a byte in microseconds, the head of the 2.5 MB file: part 0 and the first part-1 lines,
    // whose code points run in order; natively the whole file.
    let data = if cfg!(miri) { pinned_head(name, NFD_MIRI_BYTES) } else { pinned(name) };
    let mut part1 = BTreeSet::new();
    let mut part = "";
    let mut cases = 0;
    for (n, line) in data.lines().enumerate() {
        if let Some(p) = line.strip_prefix("@Part") {
            part = p.split_whitespace().next().unwrap();
            continue;
        }
        let rule = line.split('#').next().unwrap().trim();
        if rule.is_empty() {
            continue;
        }
        // The columns of the lines checked; of the others, only the code point part 1 names.
        if n.is_multiple_of(LINE_STEP) {
            let columns: Vec<String> = rule
                .split(';')
                .take(5)
                .map(|col| col.split_whitespace().map(hex).collect())
                .collect();
            let [c1, c2, c3, c4, c5] = &columns[..] else {
                panic!("NormalizationTest.txt:{}", n + 1)
            };
            for (source, want) in [(c1, c3), (c2, c3), (c3, c3), (c4, c5), (c5, c5)] {
                assert_eq!(nfd(source), *want, "NormalizationTest.txt:{}: {line}", n + 1);
            }
        }
        if part == "1" {
            let first = rule.split(';').next().and_then(|c| c.split_whitespace().next());
            part1.insert(hex(first.unwrap_or_else(|| panic!("NormalizationTest.txt:{}", n + 1))));
        }
        cases += 1;
    }
    // Every code point outside part 1 is its own NFD: all of them natively, and under Miri those below the last
    // part-1 code point of the head read, one in NFD_MIRI_CODE_POINT_STEP.
    let mut others = 0;
    let (last, step) = if cfg!(miri) {
        let last = part1.last().copied().expect("the head reaches part 1");
        (u32::from(last), NFD_MIRI_CODE_POINT_STEP)
    } else {
        assert_eq!(cases, 18_722);
        (0x10_FFFF, CODE_POINT_STEP)
    };
    let code_points = (0..=last).step_by(step).filter_map(char::from_u32);
    for c in code_points.filter(|c| !part1.contains(c)) {
        let s = c.to_string();
        assert_eq!(nfd(&s), s, "U+{:04X}", c as u32);
        others += 1;
    }
    if cfg!(miri) {
        assert!(others * 2 > last as usize / step, "{others} code points below U+{last:04X}");
    } else {
        assert!(others > 1_000_000 / CODE_POINT_STEP);
    }
}

#[test]
fn the_lookups_read_the_tables() {
    assert_eq!(unicode::class('\0'), tables::CLASS_BERT_CONTROL);
    assert_eq!(unicode::class('\t'), tables::CLASS_WHITE_SPACE);
    assert_eq!(unicode::class('\u{301}'), tables::CLASS_NONSPACING_MARK);
    assert_eq!(unicode::class('!'), tables::CLASS_BERT_PUNCTUATION);
    assert_eq!(unicode::class('\u{4E2D}'), tables::CLASS_BERT_CJK);
    assert_eq!(unicode::class('a'), 0);
    assert_eq!(unicode::class('\u{10FFFF}'), 0);
    assert_eq!(unicode::combining_class('\u{301}'), 230);
    assert_eq!(unicode::combining_class('a'), 0);
    let hangul = unicode::canonical_decomposition('\u{AC01}').unwrap();
    assert_eq!(hangul.as_slice(), ['\u{1100}', '\u{1161}', '\u{11A8}']);
    let hangul = unicode::canonical_decomposition('\u{AC00}').unwrap();
    assert_eq!(hangul.as_slice(), ['\u{1100}', '\u{1161}']);
    assert_eq!(unicode::canonical_decomposition('\u{D7A3}').unwrap().as_slice().len(), 3);
    assert!(unicode::canonical_decomposition('\u{D7A4}').is_none());
    assert!(unicode::canonical_decomposition('a').is_none());
    assert_eq!(unicode::lowercase('A').as_slice(), ['a']);
    assert_eq!(unicode::lowercase('a').as_slice(), ['a']);
    assert_eq!(unicode::lowercase('\u{130}').as_slice(), ['i', '\u{307}']);
    assert_eq!(unicode::lowercase('\u{A7CE}').as_slice(), ['\u{A7CF}']);
    assert_eq!(unicode::general_category('A'), tables::GC_LU);
    assert_eq!(unicode::general_category('\u{4E01}'), tables::GC_LO);
    assert_eq!(unicode::general_category('\u{378}'), tables::GC_CN);
    assert_eq!(unicode::grapheme_record('\r'), tables::GCB_CR);
    let virama = unicode::grapheme_record('\u{94D}');
    assert_eq!(virama, tables::GCB_EXTEND | (tables::INCB_LINKER << tables::INCB_SHIFT));
}

#[test]
fn lowercase_and_white_space_match_the_standard_library_of_unicode_17() {
    // The pinned toolchain's standard library follows Unicode 17.0.0, the version of the one the reference is built
    // with: every lowercase mapping and White_Space agree. A toolchain on another version fails here first.
    assert_eq!(char::UNICODE_VERSION, (17, 0, 0));
    for c in (0..=0x10_FFFF).step_by(CODE_POINT_STEP).filter_map(char::from_u32) {
        let std: Vec<char> = c.to_lowercase().collect();
        assert_eq!(unicode::lowercase(c).as_slice(), std.as_slice(), "U+{:04X}", c as u32);
        let white = unicode::class(c) & tables::CLASS_WHITE_SPACE != 0;
        assert_eq!(white, c.is_whitespace(), "U+{:04X}", c as u32);
    }
}

//! Tests of the four chunkers of `contracts/chunking.md` (026 T122, FR-022, FR-023, FR-034): the parameters at their
//! limits and defaults, passages that cover the text in order with byte offsets on character boundaries, a text shorter
//! than a passage, a sentence longer than `maxTokens`, Markdown and HTML blocks (nested, unclosed and past 64 levels),
//! each `format`, and the array strategy with empty arrays and elements that are not strings.

use super::structure::{Block, blocks};
use super::*;

/// One token per four characters of each run without white space: a counter whose sums are easy to check by hand.
struct Words;

impl TokenCounter for Words {
    fn count(&mut self, text: &str) -> usize {
        text.split_whitespace().map(|w| w.chars().count().div_ceil(4)).sum()
    }
}

fn spec(strategy: Strategy) -> ChunkingSpec {
    ChunkingSpec { strategy, max_tokens: None, overlap_tokens: None, format: None }
}

fn config(strategy: Strategy, max: usize, overlap: usize) -> ChunkConfig {
    ChunkingSpec {
        max_tokens: Some(max as i64),
        overlap_tokens: Some(overlap as i64),
        ..spec(strategy)
    }
    .resolve(None)
    .unwrap()
}

fn structure(format: Format, max: usize) -> ChunkConfig {
    ChunkingSpec {
        max_tokens: Some(max as i64),
        overlap_tokens: Some(0),
        format: Some(format),
        ..spec(Strategy::Structure)
    }
    .resolve(None)
    .unwrap()
}

/// The passages of `text`, after checking what every chunking of a text keeps: ordinals from 0 in order, offsets on
/// character boundaries, no empty passage, starts and ends that only move forward, and passages that cover the text
/// from its first byte to its last with no gap.
fn chunk(text: &str, config: &ChunkConfig) -> Vec<Passage> {
    let out = chunk_text(text, config, &mut Words);
    assert_eq!(out.dropped, 0);
    let passages = out.passages;
    if text.is_empty() {
        assert!(passages.is_empty());
        return passages;
    }
    assert!(!passages.is_empty(), "no passage for {} bytes", text.len());
    assert_eq!(passages[0].start, 0);
    assert_eq!(passages.last().unwrap().end, text.len());
    for (i, p) in passages.iter().enumerate() {
        assert_eq!(p.ordinal as usize, i);
        assert!(p.start < p.end, "{p:?}");
        assert!(text.is_char_boundary(p.start) && text.is_char_boundary(p.end), "{p:?}");
        if i > 0 {
            let prev = &passages[i - 1];
            assert!(prev.start < p.start && prev.end < p.end, "{prev:?} then {p:?}");
            assert!(p.start <= prev.end, "gap between {prev:?} and {p:?}");
        }
    }
    passages
}

fn tokens(text: &str, p: &Passage) -> usize {
    Words.count(&text[p.start..p.end])
}

/// `n` words of one token each, `w0 w1 …`, cut to four characters.
fn words(n: usize) -> String {
    (0..n).map(|i| format!("w{}", i % 100)).collect::<Vec<_>>().join(" ")
}

#[test]
fn the_values_of_strategy_and_format_are_their_names() {
    for (name, strategy) in [
        (STRATEGY_FIXED, Strategy::Fixed),
        (STRATEGY_SENTENCE, Strategy::Sentence),
        (STRATEGY_STRUCTURE, Strategy::Structure),
        (STRATEGY_ARRAY, Strategy::Array),
    ] {
        assert_eq!(Strategy::parse(name), Some(strategy));
        assert_eq!(strategy.as_str(), name);
    }
    assert_eq!(Strategy::parse("paragraph"), None);
    assert_eq!(Strategy::parse("Fixed"), None);
    for (name, format) in [(FORMAT_MARKDOWN, Format::Markdown), (FORMAT_HTML, Format::Html)] {
        assert_eq!(Format::parse(name), Some(format));
        assert_eq!(format.as_str(), name);
    }
    assert_eq!(Format::parse("text"), None);
}

#[test]
fn the_defaults_follow_the_contract() {
    let fixed = spec(Strategy::Fixed).resolve(None).unwrap();
    assert_eq!((fixed.max_tokens, fixed.overlap_tokens), (256, 32));
    assert_eq!(fixed.format, Format::Markdown);
    let array = spec(Strategy::Array).resolve(Some(512)).unwrap();
    assert_eq!((array.max_tokens, array.overlap_tokens), (256, 0));
    // A model of fewer than 256 tokens gives its own length as the default.
    let short = spec(Strategy::Sentence).resolve(Some(128)).unwrap();
    assert_eq!((short.max_tokens, short.overlap_tokens), (128, 32));
    let html =
        ChunkingSpec { format: Some(Format::Html), ..spec(Strategy::Structure) }.resolve(None);
    assert_eq!(html.unwrap().format, Format::Html);
}

#[test]
fn max_tokens_and_overlap_tokens_are_checked_at_their_limits() {
    let with = |max: Option<i64>, overlap: Option<i64>, model: Option<usize>| {
        ChunkingSpec { max_tokens: max, overlap_tokens: overlap, ..spec(Strategy::Fixed) }
            .resolve(model)
    };
    assert_eq!(with(Some(15), Some(0), None), Err(ChunkError::MaxTokens { value: 15, max: 8192 }));
    assert_eq!(with(Some(16), Some(0), None).unwrap().max_tokens, 16);
    assert_eq!(with(Some(512), Some(0), Some(512)).unwrap().max_tokens, 512);
    assert_eq!(
        with(Some(513), Some(0), Some(512)),
        Err(ChunkError::MaxTokens { value: 513, max: 512 })
    );
    assert_eq!(
        with(Some(8193), Some(0), None),
        Err(ChunkError::MaxTokens { value: 8193, max: 8192 })
    );
    assert_eq!(with(Some(-1), None, None), Err(ChunkError::MaxTokens { value: -1, max: 8192 }));
    assert_eq!(with(Some(100), Some(0), None).unwrap().overlap_tokens, 0);
    assert_eq!(with(Some(100), Some(50), None).unwrap().overlap_tokens, 50);
    assert_eq!(
        with(Some(100), Some(51), None),
        Err(ChunkError::OverlapTokens { value: 51, max: 50 })
    );
    assert_eq!(
        with(Some(100), Some(-1), None),
        Err(ChunkError::OverlapTokens { value: -1, max: 50 })
    );
    // The default overlap of 32 does not fit a maximum of 16: it is cut to half of it.
    assert_eq!(with(Some(16), None, None).unwrap().overlap_tokens, 8);
}

#[test]
fn overlap_with_array_and_format_without_structure_are_errors() {
    let array = ChunkingSpec { overlap_tokens: Some(1), ..spec(Strategy::Array) };
    assert_eq!(array.resolve(None), Err(ChunkError::OverlapWithArray));
    let array = ChunkingSpec { overlap_tokens: Some(0), ..spec(Strategy::Array) };
    assert!(array.resolve(None).is_ok());
    for strategy in [Strategy::Fixed, Strategy::Sentence, Strategy::Array] {
        let bad = ChunkingSpec { format: Some(Format::Markdown), ..spec(strategy) };
        assert_eq!(bad.resolve(None), Err(ChunkError::FormatWithoutStructure));
    }
    for e in [
        ChunkError::MaxTokens { value: 1, max: 16 },
        ChunkError::OverlapTokens { value: 9, max: 8 },
        ChunkError::OverlapWithArray,
        ChunkError::FormatWithoutStructure,
    ] {
        assert!(!e.to_string().is_empty());
    }
}

#[test]
fn fixed_cuts_windows_of_max_tokens_without_overlap() {
    let text = words(100);
    let passages = chunk(&text, &config(Strategy::Fixed, 16, 0));
    assert_eq!(passages.len(), 7);
    for (i, p) in passages.iter().enumerate() {
        let expected = if i < 6 { 16 } else { 4 };
        assert_eq!(tokens(&text, p), expected, "{p:?}");
        if i > 0 {
            assert_eq!(p.start, passages[i - 1].end, "no overlap: the passages tile the text");
        }
    }
}

#[test]
fn fixed_windows_advance_max_minus_overlap_tokens() {
    let text = words(100);
    let passages = chunk(&text, &config(Strategy::Fixed, 16, 4));
    // Windows start at tokens 0, 12, 24, … 84; the one at 84 reaches the end.
    assert_eq!(passages.len(), 8);
    for pair in passages.windows(2) {
        let shared = &text[pair[1].start..pair[0].end];
        assert_eq!(Words.count(shared), 4, "{pair:?}");
        assert_eq!(tokens(&text, &pair[0]), 16);
    }
    // The overlap at its largest, half of the window.
    let half = chunk(&text, &config(Strategy::Fixed, 16, 8));
    assert_eq!(half.len(), 12);
}

#[test]
fn a_text_shorter_than_a_passage_is_one_passage() {
    for strategy in [Strategy::Fixed, Strategy::Sentence, Strategy::Structure] {
        let c = config(strategy, 64, 0);
        let one = chunk("Una frase corta. Otra.", &c);
        assert_eq!(one, vec![Passage { ordinal: 0, start: 0, end: 22 }]);
        // Leading and trailing white space belong to the passage.
        assert_eq!(chunk("  hola  ", &c), vec![Passage { ordinal: 0, start: 0, end: 8 }]);
        assert!(chunk("", &c).is_empty());
    }
}

#[test]
fn offsets_fall_on_character_boundaries_in_any_script() {
    // Under Miri, which takes milliseconds per character, shorter texts of the same scripts.
    let repeats = if cfg!(miri) { 3 } else { 40 };
    let text = "Ñandú camión 東京都の天気は晴れ 😀👍🏽 e\u{301}e\u{301} ".repeat(repeats);
    for strategy in [Strategy::Fixed, Strategy::Sentence, Strategy::Structure] {
        for (max, overlap) in [(16, 0), (16, 8), (40, 5)] {
            chunk(&text, &config(strategy, max, overlap));
        }
    }
    // A word with no white space, thousands of bytes long (1,600 under Miri), is cut on grapheme clusters.
    let (repeats, fewest) = if cfg!(miri) { (200, 2) } else { (2_000, 10) };
    let long = "ñe\u{301}東".repeat(repeats);
    let passages = chunk(&long, &config(Strategy::Fixed, 64, 0));
    assert!(passages.len() > fewest);
    for p in &passages {
        assert!(tokens(&long, p) <= 64 || p.end - p.start <= 256, "{p:?}");
    }
}

#[test]
fn sentence_groups_whole_sentences_up_to_max_tokens() {
    // Sentences of 5 tokens each: three fit in 16.
    let text: String = (0..10).map(sentence).collect();
    let passages = chunk(&text, &config(Strategy::Sentence, 16, 0));
    assert_eq!(passages.len(), 4);
    for p in &passages {
        assert!(text[p.start..].starts_with("Una"), "{p:?}");
        assert!(tokens(&text, p) <= 16);
    }
    // The overlap is taken in whole sentences: one sentence of 5 tokens fits an overlap of 5.
    let passages = chunk(&text, &config(Strategy::Sentence, 16, 5));
    for pair in passages.windows(2) {
        let shared = &text[pair[1].start..pair[0].end];
        assert_eq!(Words.count(shared), 5, "{pair:?}");
        assert!(shared.starts_with("Una"));
    }
}

/// A sentence of five tokens of [`Words`].
fn sentence(i: usize) -> String {
    format!("Una {} con dos más. ", i % 10)
}

#[test]
fn a_sentence_longer_than_max_tokens_is_cut_as_fixed() {
    let long = format!("Corta. {}. Final aquí.", words(50));
    let passages = chunk(&long, &config(Strategy::Sentence, 16, 0));
    assert!(passages.len() >= 4);
    for p in &passages {
        assert!(tokens(&long, p) <= 16, "{p:?}");
    }
    assert!(long[passages.last().unwrap().start..].contains("Final"));
}

const MARKDOWN: &str = "# Título\n\nPrimer párrafo con texto.\nSigue el párrafo.\n\n- uno\n- dos\n  continúa\n\n```\ncódigo # no es título\n\n- no es lista\n```\n\n## Segundo\n\nOtro párrafo.\n";

#[test]
fn markdown_blocks_are_headings_paragraphs_list_items_and_code() {
    let got: Vec<(&str, bool)> = blocks(MARKDOWN, Format::Markdown)
        .iter()
        .map(|b| (MARKDOWN[b.start..b.end].trim_end(), b.heading))
        .collect();
    assert_eq!(
        got,
        vec![
            ("# Título", true),
            ("Primer párrafo con texto.\nSigue el párrafo.", false),
            ("- uno", false),
            ("- dos\n  continúa", false),
            ("```\ncódigo # no es título\n\n- no es lista\n```", false),
            ("## Segundo", true),
            ("Otro párrafo.", false),
        ]
    );
}

#[test]
fn a_passage_under_a_heading_starts_at_its_block() {
    let c = structure(Format::Markdown, 256);
    let passages = chunk(MARKDOWN, &c);
    // Everything fits one window, but a heading starts a passage.
    assert_eq!(passages.len(), 2);
    assert!(MARKDOWN[passages[1].start..].starts_with("## Segundo"));
    // With a small window every passage starts at a block, or at a sentence of a block that does not fit.
    let starts: Vec<usize> = blocks(MARKDOWN, Format::Markdown).iter().map(|b| b.start).collect();
    for p in chunk(MARKDOWN, &structure(Format::Markdown, 16)) {
        assert!(starts.contains(&p.start), "{p:?}: {:?}", &MARKDOWN[p.start..p.end]);
    }
}

#[test]
fn a_block_longer_than_max_tokens_is_cut_by_sentences() {
    let paragraph: String = (0..8).map(sentence).collect();
    let text = format!("# T\n\n{paragraph}\n\nFin.\n");
    let passages = chunk(&text, &structure(Format::Markdown, 16));
    assert!(passages.len() >= 3);
    for p in &passages {
        assert!(tokens(&text, p) <= 16, "{p:?}");
        let at = &text[p.start..];
        assert!(at.starts_with("# T") || at.starts_with("Una") || at.starts_with("Fin"), "{at:?}");
    }
}

#[test]
fn html_blocks_follow_the_block_elements_nested_and_unclosed() {
    let html =
        "<h1>Título</h1><div><p>Uno.</p><div>Dos<p>Tres<li>Cuatro</div></div><span>en línea</span>";
    let got: Vec<(&str, bool)> =
        blocks(html, Format::Html).iter().map(|b| (&html[b.start..b.end], b.heading)).collect();
    assert_eq!(
        got,
        vec![
            ("<h1>Título</h1>", true),
            ("<div>", false),
            ("<p>Uno.</p>", false),
            ("<div>Dos", false),
            ("<p>Tres", false),
            ("<li>Cuatro</div></div>", false),
            ("<span>en línea</span>", false),
        ]
    );
    // Comments, scripts and styles do not open blocks.
    let html = "<p>a<!-- <p> --></p><script>if (a<p) {}</script><p>b</p>";
    assert_eq!(blocks(html, Format::Html).len(), 3);
}

#[test]
fn blocks_nested_past_64_levels_are_text_of_the_level_64_block() {
    let depth = 70;
    let html = format!("{}{}", "<div>x".repeat(depth), "</div>".repeat(depth));
    let got = blocks(&html, Format::Html);
    assert_eq!(got.len(), MAX_NESTING);
    assert_eq!(got.last().unwrap().end, html.len());
    let quotes: String = (1..=depth).map(|d| format!("{} nivel\n", ">".repeat(d))).collect();
    let got = blocks(&quotes, Format::Markdown);
    assert_eq!(got.len(), MAX_NESTING);
    chunk(&html, &structure(Format::Html, 16));
    // The five kilobytes of nested lists and the chunking of the three of quotes run natively only: Miri takes
    // milliseconds per character.
    if !cfg!(miri) {
        let lists: String = (0..depth).map(|d| format!("{}- nivel\n", "  ".repeat(d))).collect();
        assert_eq!(blocks(&lists, Format::Markdown).len(), MAX_NESTING);
        chunk(&quotes, &structure(Format::Markdown, 16));
    }
}

#[test]
fn a_block_past_the_scan_comes_in_pieces_that_go_on() {
    let paragraph = "palabra ".repeat(structure::BLOCK_SCAN_BYTES / 8 + 100);
    let text = format!("# T\n{paragraph}\n\n## U\n");
    let got = blocks(&text, Format::Markdown);
    assert_eq!(got.len(), 4);
    assert!(got[0].heading && !got[0].continues);
    assert!(!got[1].heading && got[1].continues && !got[2].continues);
    assert!(got[3].heading);
    let passages = chunk(&text, &structure(Format::Markdown, 256));
    assert!(text[passages.last().unwrap().start..].starts_with("## U"));
}

#[test]
fn each_format_reads_its_own_markup() {
    let text = "# Uno\n\n<h2>Dos</h2>\n\n<p>Tres</p>\n";
    let markdown: Vec<Block> = blocks(text, Format::Markdown);
    assert_eq!(markdown.iter().filter(|b| b.heading).count(), 1);
    assert_eq!(markdown.len(), 3);
    let html: Vec<Block> = blocks(text, Format::Html);
    assert_eq!(html.iter().filter(|b| b.heading).count(), 1);
    assert!(text[html[1].start..].starts_with("<h2>"));
    assert!(text[html[0].start..html[0].end].starts_with("# Uno"));
}

#[test]
fn array_gives_one_passage_per_string_with_its_index() {
    let c = spec(Strategy::Array).resolve(None).unwrap();
    let long = words(1_000);
    let items = [Some("uno dos"), None, Some(""), Some("tres"), Some(long.as_str())];
    let out = chunk_array(items);
    assert_eq!(
        out.passages,
        vec![
            Passage { ordinal: 0, start: 0, end: 7 },
            Passage { ordinal: 3, start: 0, end: 4 },
            // Longer than the model: one passage the embedding cuts, as a text without chunking.
            Passage { ordinal: 4, start: 0, end: long.len() },
        ]
    );
    assert!(chunk_array(std::iter::empty()).passages.is_empty());
    assert!(chunk_array([None, None]).passages.is_empty());
    // The cap of passages per document holds for arrays too.
    let many = chunk_array(std::iter::repeat_n(Some("x"), MAX_PASSAGES_PER_DOCUMENT + 3));
    assert_eq!((many.passages.len(), many.dropped), (MAX_PASSAGES_PER_DOCUMENT, 3));
    // A plain string under `array` is one element.
    assert_eq!(chunk("uno dos", &c), vec![Passage { ordinal: 0, start: 0, end: 7 }]);
}

#[test]
fn the_same_text_gives_the_same_passages() {
    let text = format!("{MARKDOWN}{}", words(if cfg!(miri) { 40 } else { 300 }));
    for strategy in [Strategy::Fixed, Strategy::Sentence, Strategy::Structure] {
        let c = config(strategy, 24, 6);
        assert_eq!(chunk(&text, &c), chunk(&text, &c));
    }
    assert_eq!(CHUNKER_VERSION, 1);
}

#[test]
fn the_tokenizer_counts_the_tokens_of_a_model() {
    let data = crate::tokenizer::tests::load("wordpiece-english");
    let added = data.added_tokens();
    let tokenizer = data.tokenizer(&added);
    let mut counter = TokenizerCounter::new(&tokenizer);
    assert_eq!(counter.count("hello world"), 2);
    let sentence = "The quick brown fox jumps over the lazy dog. ";
    let per_sentence = counter.count(sentence);
    assert!(per_sentence >= 10);
    // Under Miri, which takes milliseconds per character, four sentences.
    let sentences = if cfg!(miri) { 4 } else { 20 };
    let text = sentence.repeat(sentences);
    let c = config(Strategy::Sentence, 2 * per_sentence, 0);
    let out = chunk_text(&text, &c, &mut counter);
    // Two sentences per passage, each counted as the model counts it.
    assert_eq!(out.passages.len(), sentences / 2);
    for p in &out.passages {
        assert_eq!(counter.count(&text[p.start..p.end]), 2 * per_sentence);
    }
}

/// The text of each block of `text` read as `format`, with whether it is a heading.
fn block_texts(text: &str, format: Format) -> Vec<(&str, bool)> {
    blocks(text, format).iter().map(|b| (&text[b.start..b.end], b.heading)).collect()
}

#[test]
fn a_code_block_closes_only_at_a_fence_of_its_character_and_length() {
    let text = "~~~~\n```\n~~~\n~~~~\nfin\n";
    assert_eq!(
        block_texts(text, Format::Markdown),
        [("~~~~\n```\n~~~\n~~~~\n", false), ("fin\n", false)]
    );
}

#[test]
fn a_heading_or_an_item_on_the_last_line_without_text_after_its_marker_starts_a_block() {
    assert_eq!(block_texts("uno\n#", Format::Markdown), [("uno\n", false), ("#", true)]);
    assert_eq!(block_texts("uno\n\n-", Format::Markdown), [("uno\n\n", false), ("-", false)]);
    // Seven marks or a mark with a letter after it are text of the paragraph.
    assert_eq!(block_texts("uno\n#######\n#a", Format::Markdown).len(), 1);
}

#[test]
fn a_rule_or_a_self_closed_element_opens_no_element_of_the_stack() {
    assert_eq!(
        block_texts("<p>a</p><hr><p>b</p>", Format::Html),
        [("<p>a</p>", false), ("<hr>", false), ("<p>b</p>", false)]
    );
    // The text after `<div/>` is in its block, and the closing of the `p` after it closes no `div`.
    assert_eq!(
        block_texts("<div/>x<p>y</p>z", Format::Html),
        [("<div/>x", false), ("<p>y</p>", false), ("z", false)]
    );
    // A rule past the last level does not count as an element left open there: the 70 closings match the 70
    // openings and the paragraph after them starts its own block.
    let depth = 70;
    let html = format!("{}<hr>{}<p>after</p>", "<div>x".repeat(depth), "</div>".repeat(depth));
    let got = block_texts(&html, Format::Html);
    assert_eq!(got.len(), MAX_NESTING + 1);
    assert_eq!(got.last().unwrap().0, "<p>after</p>");
}

#[test]
fn a_declaration_after_a_closed_element_goes_on_with_its_block() {
    assert_eq!(block_texts("<p>a</p><!DOCTYPE x>b", Format::Html).len(), 1);
    assert_eq!(block_texts("<p>a</p><span>b", Format::Html).len(), 2);
}

#[test]
fn raw_text_ends_at_the_closing_tag_of_its_own_element() {
    // `</b>` inside the script does not end it; the text after the script's closing tag is read as markup.
    let html = "<p>a<script>x</b>y<p></script>z</p><p>c</p>";
    assert_eq!(
        block_texts(html, Format::Html),
        [("<p>a<script>x</b>y<p></script>z</p>", false), ("<p>c</p>", false)]
    );
    // A script never closed takes the rest of the text.
    let open = "<p>a<script>x<p>y";
    assert_eq!(block_texts(open, Format::Html), [(open, false)]);
}

#[test]
fn an_html_block_past_the_scan_comes_in_pieces_that_go_on() {
    let html =
        format!("<p>{}</p><p>b</p>", "<b>x</b>".repeat(structure::BLOCK_SCAN_BYTES / 8 + 10));
    let got = blocks(&html, Format::Html);
    assert!(got[0].continues && got[0].end - got[0].start >= structure::BLOCK_SCAN_BYTES);
    let last = got.last().unwrap();
    assert!(!last.continues && &html[last.start..] == "<p>b</p>");
    assert!(got[got.len() - 2].end == last.start && !got[got.len() - 2].continues);
}

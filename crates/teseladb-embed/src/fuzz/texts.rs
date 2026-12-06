//! The texts the targets of the tokenizers and the chunkers read: pieces that reach each rule of the normalizers, the
//! pre-tokenizers, the models and the chunkers, put together at random, and mutations of them cut back to UTF-8.

use teseladb_sqltest::fuzz;
use teseladb_sqltest::rand::StdRng;

/// Pieces of text, each reaching a rule: words, white space and control characters, punctuation, accents and
/// combining marks, ideographs, emoji sequences, right-to-left scripts, the Metaspace character, the continuation
/// prefix, added and special tokens, and the marks of Markdown and HTML blocks and of sentence ends.
const PIECES: &[&str] = &[
    "the",
    "quick",
    "Brown",
    "FOX",
    "unbelievable",
    "1984",
    "3.14",
    " ",
    "  ",
    "\t",
    "\n",
    "\n\n",
    "\r\n",
    "\u{a0}",
    "\u{3000}",
    "\u{0}",
    "\u{7}",
    "\u{200b}",
    "\u{feff}",
    ".",
    ". ",
    "? ",
    "! ",
    "...",
    ",",
    ";",
    "\"",
    "'s",
    "-",
    "\u{2014}",
    "(",
    ")",
    "café",
    "naïve",
    "e\u{301}",
    "\u{301}\u{302}\u{303}",
    "Å",
    "ß",
    "İ",
    "ﬁ",
    "Ⅻ",
    "日本語",
    "中文",
    "한국어",
    "ภาษาไทย",
    "العربية",
    "עברית",
    "Ελληνικά",
    "русский",
    "👍",
    "👨\u{200d}👩\u{200d}👧",
    "🇪🇸",
    "1\u{fe0f}\u{20e3}",
    "\u{2581}",
    "\u{2581}\u{2581}",
    "##",
    "##ing",
    "[CLS]",
    "[SEP]",
    "[UNK]",
    "[MASK]",
    "[PAD]",
    "<s>",
    "</s>",
    "<unk>",
    "<pad>",
    "<mask>",
    "# ",
    "## ",
    "###### ",
    "- ",
    "* ",
    "1. ",
    "> ",
    "```",
    "    ",
    "---",
    "<p>",
    "</p>",
    "<h1>",
    "</h1>",
    "<div>",
    "</div>",
    "<li>",
    "<pre>",
    "</pre>",
    "<br>",
    "<!-- ",
    " -->",
    "&amp;",
    "<",
    ">",
];

/// Pieces repeated into one long run: a word past every model's cap, a run of combining marks that is one grapheme
/// cluster, white space, a sentence without an end and the same emoji.
const RUNS: &[&str] = &["a", "\u{301}", " ", "word ", "👍", "日", "\u{2581}", "#", "<"];

/// A text drawn at random, of about `most` bytes at most (a long run may pass it).
pub(super) fn random(rng: &mut StdRng, most: usize) -> String {
    let mut text = String::new();
    while text.len() < most {
        match rng.random_range(0..16u8) {
            0 => {
                let run = *fuzz::pick(rng, RUNS);
                let times = rng.random_range(1..600usize);
                text.push_str(&run.repeat(times));
            }
            1 => text.push(rng.random_range('\u{0}'..='\u{10ffff}')),
            2 => text.push(char::from(rng.random_range(0..128u8))),
            3 if rng.random_bool(0.1) => break,
            _ => text.push_str(fuzz::pick(rng, PIECES)),
        }
    }
    text
}

/// A text drawn at random and then damaged as bytes, read back as UTF-8 with the broken sequences replaced.
pub(super) fn damaged(rng: &mut StdRng, most: usize) -> String {
    let text = random(rng, most);
    let other = random(rng, most / 4);
    let bytes = fuzz::damage(rng, text.as_bytes(), 6, other.as_bytes());
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A text from either generator.
pub(super) fn any(rng: &mut StdRng, most: usize) -> String {
    if rng.random_bool(0.5) { random(rng, most) } else { damaged(rng, most) }
}

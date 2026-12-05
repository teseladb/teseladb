//! Texts generated with a fixed seed for the tests of the level-1 tokenizers and of the static model (026 T063,
//! T070, T075, FR-019, FR-026, SC-002, SC-003).
//!
//! No text of a corpus is here: each text is drawn piece by piece from SplitMix64, with integer arithmetic only, so
//! the same seed gives the same texts on every platform. The pieces mix what the tokenizers treat differently: words
//! in Latin letters with and without accents, words in other scripts (Greek, Cyrillic, Arabic, Hebrew, Devanagari,
//! Thai, Hangul, ideographs, kana, Georgian, Armenian, Ethiopic, Tamil), base letters with combining marks and Hangul
//! jamo, emoji with skin tones, joiners, variation selectors, flags, keycaps and tag sequences, the plain space and odd
//! spaces, punctuation and symbols, digits, the special tokens of the vocabularies written in the text, control and
//! private-use characters, any code point outside the surrogates, and a few common words. One text in a hundred ends
//! in a long run without a separator, and one in two hundred is a long text of many words, past the caps of the
//! models.
//!
//! The compatibility repository runs the same generator (through this file) to feed the reference
//! (`embed/differential/tokenizer/`), so the texts and the reference's answers match one by one.

/// The seed of the texts of T063 and T075.
pub const SEED: u64 = 0x0026_7063_2026_1205;

/// An endless stream of seeded texts.
pub struct Texts {
    state: u64,
}

/// The texts of `seed`.
pub fn texts(seed: u64) -> Texts {
    Texts { state: seed }
}

const LATIN: &[char] = &[
    'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r', 's',
    't', 'u', 'v', 'w', 'x', 'y', 'z', 'á', 'é', 'í', 'ó', 'ú', 'ñ', 'ü', 'ç', 'à', 'è', 'â', 'ê',
    'ô', 'ß', 'æ', 'ø', 'å', 'œ', 'ı', 'ł', 'đ', 'ş', 'ğ', 'ž', 'š', 'č', 'ř', 'ő', 'ű',
];

/// Inclusive ranges of the letters of each other script, and of the marks that follow them.
const SCRIPTS: &[(u32, u32)] = &[
    (0x3B1, 0x3C9),
    (0x391, 0x3A9),
    (0x430, 0x44F),
    (0x410, 0x42F),
    (0x627, 0x64A),
    (0x5D0, 0x5EA),
    (0x915, 0x94C),
    (0xE01, 0xE3A),
    (0xAC00, 0xD7A3),
    (0x4E00, 0x9FFF),
    (0x3041, 0x3096),
    (0x30A1, 0x30FA),
    (0x10D0, 0x10FA),
    (0x531, 0x556),
    (0x1200, 0x135A),
    (0xB85, 0xBCD),
];

const COMBINING: &[(u32, u32)] =
    &[(0x300, 0x36F), (0x1AB0, 0x1ACE), (0x1DC0, 0x1DFF), (0x20D0, 0x20F0)];

const EMOJI: &[(u32, u32)] =
    &[(0x1F300, 0x1F64F), (0x1F680, 0x1F6FF), (0x1F900, 0x1F9FF), (0x2600, 0x26FF)];

const ODD_SPACES: &[&str] = &[
    "\t", "\n", "\r\n", "\r", "\u{a0}", "\u{1680}", "\u{2000}", "\u{2002}", "\u{2003}", "\u{2007}",
    "\u{2009}", "\u{200a}", "\u{2028}", "\u{2029}", "\u{202f}", "\u{205f}", "\u{3000}", "\u{85}",
    "\u{b}", "\u{c}", "\u{200b}", "\u{200c}", "\u{200d}", "\u{feff}", "\u{180e}", "\u{2060}", "  ",
    "   ",
];

const PUNCTUATION: &[&str] = &[
    ".", ",", ";", ":", "!", "?", "'", "\"", "(", ")", "[", "]", "{", "}", "-", "_", "/", "\\",
    "@", "#", "$", "%", "^", "&", "*", "~", "`", "|", "<", ">", "=", "+", "¿", "¡", "«", "»", "“",
    "”", "‘", "’", "…", "–", "—", "·", "•", "§", "¶", "©", "®", "™", "°", "±", "×", "÷", "€", "£",
    "¥", "。", "、", "「", "」", "！", "？", "...", "!!",
];

const MARKERS: &[&str] = &[
    "[UNK]", "[MASK]", "[CLS]", "[SEP]", "[PAD]", "<s>", "</s>", "<unk>", "<pad>", "<mask>",
    "\u{2581}", "##", "[mask]", "[ MASK]", "[UNK",
];

const WORDS: &[&str] = &[
    "the",
    "of",
    "and",
    "to",
    "in",
    "is",
    "for",
    "that",
    "with",
    "on",
    "as",
    "was",
    "data",
    "index",
    "search",
    "vector",
    "model",
    "query",
    "running",
    "unbelievable",
    "tokenization",
    "reconstructed",
    "el",
    "la",
    "de",
    "que",
    "los",
    "las",
    "una",
    "por",
    "con",
    "para",
    "como",
    "más",
    "también",
    "búsqueda",
    "índice",
    "canción",
    "niño",
    "pingüino",
    "corazón",
    "información",
    "Madrid",
    "España",
    "New",
    "York",
    "eBook",
    "COVID-19",
    "e-mail",
    "don't",
    "l'été",
    "über",
    "naïve",
    "café",
    "résumé",
    "Straße",
    "İstanbul",
    "ΣΊΣΥΦΟΣ",
    "東京",
    "日本語",
    "한국어",
    "Москва",
];

const SKIN_TONES: (u32, u32) = (0x1F3FB, 0x1F3FF);
const REGIONAL: (u32, u32) = (0x1F1E6, 0x1F1FF);
const TAGS: (u32, u32) = (0xE0061, 0xE007A);
const ZWJ: char = '\u{200d}';
const VS16: char = '\u{fe0f}';
const KEYCAP: char = '\u{20e3}';
const BLACK_FLAG: char = '\u{1f3f4}';
const CANCEL_TAG: char = '\u{e007f}';

/// Pieces of an ordinary text, at most.
const MAX_PIECES: u64 = 24;
/// One text in this many ends in a long run without a separator.
const LONG_RUN_EVERY: u64 = 100;
/// One text in this many is a long text of many words.
const LONG_TEXT_EVERY: u64 = 200;

impl Texts {
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n`.
    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }

    /// A number in `lo..=hi`.
    fn between(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.below(hi - lo + 1)
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }

    fn in_range(&mut self, (lo, hi): (u32, u32)) -> char {
        let cp = self.between(u64::from(lo), u64::from(hi)) as u32;
        char::from_u32(cp).unwrap_or('\u{fffd}')
    }

    fn latin_word(&mut self, out: &mut String) {
        let len = self.between(1, 12);
        let capital = self.below(4);
        for i in 0..len {
            let c = self.pick(LATIN);
            if capital == 0 || (capital == 1 && i == 0) {
                out.extend(c.to_uppercase());
            } else {
                out.push(c);
            }
        }
    }

    fn script_word(&mut self, out: &mut String) {
        let script = self.pick(SCRIPTS);
        for _ in 0..self.between(1, 8) {
            out.push(self.in_range(script));
        }
    }

    fn combining(&mut self, out: &mut String) {
        if self.below(5) == 0 {
            // A Hangul syllable written as its jamo, with or without the final consonant.
            out.push(self.in_range((0x1100, 0x1112)));
            out.push(self.in_range((0x1161, 0x1175)));
            if self.below(2) == 0 {
                out.push(self.in_range((0x11A8, 0x11C2)));
            }
            return;
        }
        out.push(self.pick(LATIN));
        for _ in 0..self.between(1, 4) {
            let range = self.pick(COMBINING);
            out.push(self.in_range(range));
        }
    }

    fn emoji(&mut self, out: &mut String) {
        match self.below(6) {
            0 => {
                out.push(self.in_range(REGIONAL));
                out.push(self.in_range(REGIONAL));
            }
            1 => {
                out.push(self.pick(&['0', '5', '9', '#', '*']));
                out.push(VS16);
                out.push(KEYCAP);
            }
            2 => {
                out.push(BLACK_FLAG);
                for _ in 0..self.between(2, 5) {
                    out.push(self.in_range(TAGS));
                }
                out.push(CANCEL_TAG);
            }
            3 => {
                for i in 0..self.between(2, 4) {
                    if i > 0 {
                        out.push(ZWJ);
                    }
                    let range = self.pick(EMOJI);
                    out.push(self.in_range(range));
                }
            }
            _ => {
                let range = self.pick(EMOJI);
                out.push(self.in_range(range));
                match self.below(3) {
                    0 => out.push(self.in_range(SKIN_TONES)),
                    1 => out.push(VS16),
                    _ => {}
                }
            }
        }
    }

    fn digits(&mut self, out: &mut String) {
        for i in 0..self.between(1, 10) {
            if i > 0 && self.below(5) == 0 {
                out.push(self.pick(&['.', ',', '-', '/']));
            }
            out.push(char::from(b'0' + self.below(10) as u8));
        }
    }

    fn any_char(&mut self, out: &mut String) {
        let c = match self.below(4) {
            0 => self.in_range((0x0, 0x1F)),
            1 => self.in_range((0x7F, 0x9F)),
            2 => self.pick(&[
                '\u{fffd}', '\u{ad}', '\u{e000}', '\u{f8ff}', '\u{fdd0}', '\u{ffff}', '\u{378}',
            ]),
            // Any code point but the surrogates, which a Rust string cannot hold.
            _ => loop {
                if let Some(c) = char::from_u32(self.below(0x3_0000) as u32) {
                    break c;
                }
            },
        };
        out.push(c);
    }

    fn piece(&mut self, out: &mut String) {
        match self.below(1000) {
            0..250 => self.latin_word(out),
            250..330 => self.script_word(out),
            330..380 => self.combining(out),
            380..440 => self.emoji(out),
            440..560 => {
                if self.below(3) == 0 {
                    out.push_str(self.pick(ODD_SPACES));
                } else {
                    out.push(' ');
                }
            }
            560..640 => out.push_str(self.pick(PUNCTUATION)),
            640..690 => self.digits(out),
            690..710 => out.push_str(self.pick(MARKERS)),
            710..730 => self.any_char(out),
            _ => {
                out.push_str(self.pick(WORDS));
                out.push(' ');
            }
        }
    }

    fn long_run(&mut self, out: &mut String) {
        let len = self.between(150, 3000);
        match self.below(5) {
            0 => {
                let c = self.pick(LATIN);
                out.extend(std::iter::repeat_n(c, len as usize));
            }
            1 => {
                for _ in 0..len {
                    out.push(self.pick(LATIN));
                }
            }
            2 => {
                for _ in 0..len {
                    out.push(self.in_range((0x4E00, 0x9FFF)));
                }
            }
            3 => {
                for _ in 0..len {
                    out.push(self.in_range((0xE01, 0xE2E)));
                }
            }
            _ => {
                for _ in 0..len / 4 {
                    self.emoji(out);
                }
            }
        }
    }
}

impl Iterator for Texts {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        let mut out = String::new();
        let pieces = if self.below(LONG_TEXT_EVERY) == 0 {
            self.between(600, 1500)
        } else {
            self.below(MAX_PIECES + 1)
        };
        for _ in 0..pieces {
            self.piece(&mut out);
        }
        if self.below(LONG_RUN_EVERY) == 0 {
            self.long_run(&mut out);
        }
        Some(out)
    }
}

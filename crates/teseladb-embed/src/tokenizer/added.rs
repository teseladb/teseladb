//! The added tokens (026 T068, FR-019): special tokens such as `[MASK]` that the reference finds in the raw text before
//! it normalizes anything, leftmost first and the longest at a position, and that cut the text into parts tokenized
//! one by one. Every model of the list has a handful, none normalized, none bound to word edges; they are compared
//! byte by byte at each character.
//!
//! The model file holds them in its `added_tokens` tensor ([`encode`]), little-endian: the number of tokens (`u32`),
//! then for each its id (`u32`), its flags (`u8`, the original's switches [`FLAG_SPECIAL`] to [`FLAG_RSTRIP`]) and its
//! text (`u32` length and UTF-8 bytes). [`AddedTokens::from_bytes`] reads the tensor in place: the tokenizer compares
//! the texts where the file has them. It refuses a token the original would match in another way than this code
//! does: a normalized one, or one bound to word edges or that strips the spaces around it.

use std::fmt;

use super::tables::CLASS_WHITE_SPACE;
use super::unicode::class;

/// Flag: the token is special (the original skips it when decoding; it matches the same way).
pub const FLAG_SPECIAL: u8 = 1;
/// Flag: the original matches the token in the normalized text.
pub const FLAG_NORMALIZED: u8 = 1 << 1;
/// Flag: the original matches the token only as a whole word.
pub const FLAG_SINGLE_WORD: u8 = 1 << 2;
/// Flag: the original takes the spaces on the token's left with it.
pub const FLAG_LSTRIP: u8 = 1 << 3;
/// Flag: the original takes the spaces on the token's right with it.
pub const FLAG_RSTRIP: u8 = 1 << 4;
/// The flags this tokenizer follows: a token that takes the white space on its left matches with the whole run of
/// white space before it (Unicode's `White_Space`, as the original reads it), and one bound to word edges matches
/// only without a letter or digit on either side.
pub const SUPPORTED_FLAGS: u8 = FLAG_SPECIAL | FLAG_LSTRIP | FLAG_SINGLE_WORD;
/// Bytes of a token's entry before its text: id, flags and length.
const ENTRY_HEAD: usize = 9;

/// An added token: its text and its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddedToken<'a> {
    /// The text that stands for it in the raw input.
    pub content: &'a str,
    /// Its id.
    pub id: u32,
}

/// An added token as the conversion writes it: its text, its id and the original's flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddedTokenEntry<'a> {
    /// The text that stands for it in the raw input.
    pub content: &'a str,
    /// Its id.
    pub id: u32,
    /// The original's switches, [`FLAG_SPECIAL`] to [`FLAG_RSTRIP`].
    pub flags: u8,
}

/// Why a list of added tokens is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddedTokenError {
    /// The token at `index` has no text.
    Empty {
        /// Its position in the list.
        index: usize,
    },
    /// The bytes end before the tokens they announce.
    Truncated,
    /// Bytes after the last token.
    Trailing,
    /// The text of the token at `index` is not UTF-8.
    NotUtf8 {
        /// Its position in the list.
        index: usize,
    },
    /// The token at `index` has flags this tokenizer does not follow.
    UnsupportedFlags {
        /// Its position in the list.
        index: usize,
        /// Its flags.
        flags: u8,
    },
}

impl fmt::Display for AddedTokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty { index } => write!(f, "added token {index} has no text"),
            Self::Truncated => write!(f, "the added tokens are cut short"),
            Self::Trailing => write!(f, "bytes after the last added token"),
            Self::NotUtf8 { index } => write!(f, "the text of added token {index} is not UTF-8"),
            Self::UnsupportedFlags { index, flags } => write!(
                f,
                "added token {index} has flags {flags:#04x}: a normalized token or one bound to word edges is not run"
            ),
        }
    }
}

impl std::error::Error for AddedTokenError {}

/// The bytes of the `added_tokens` tensor of `tokens`.
#[must_use]
pub fn encode(tokens: &[AddedTokenEntry<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&u32::try_from(tokens.len()).unwrap_or(u32::MAX).to_le_bytes());
    for t in tokens {
        out.extend_from_slice(&t.id.to_le_bytes());
        out.push(t.flags);
        out.extend_from_slice(&u32::try_from(t.content.len()).unwrap_or(u32::MAX).to_le_bytes());
        out.extend_from_slice(t.content.as_bytes());
    }
    out
}

/// Where the list lives: a slice the caller built, or the model file's bytes.
#[derive(Debug, Clone, Copy)]
enum List<'a> {
    Slice(&'a [AddedToken<'a>]),
    Encoded { count: usize, entries: &'a [u8] },
}

/// The texts and ids of an encoded list that [`AddedTokens::from_bytes`] checked, as bytes: the matching compares
/// bytes at every character and does not check the UTF-8 again.
struct Encoded<'a> {
    left: usize,
    rest: &'a [u8],
}

impl<'a> Iterator for Encoded<'a> {
    type Item = (&'a [u8], u32, u8);

    fn next(&mut self) -> Option<(&'a [u8], u32, u8)> {
        if self.left == 0 {
            return None;
        }
        let id = u32_at(self.rest, 0)?;
        let flags = *self.rest.get(4)?;
        let len = usize::try_from(u32_at(self.rest, 5)?).ok()?;
        let end = ENTRY_HEAD.checked_add(len)?;
        let text = self.rest.get(ENTRY_HEAD..end)?;
        self.left -= 1;
        self.rest = &self.rest[end..];
        Some((text, id, flags))
    }
}

/// The length in bytes of the run of white space at the start of `rest`.
fn white_space_run(rest: &str) -> usize {
    rest.char_indices()
        .find(|&(_, c)| class(c) & CLASS_WHITE_SPACE == 0)
        .map_or(rest.len(), |(i, _)| i)
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// The added tokens of a model.
#[derive(Debug, Clone, Copy)]
pub struct AddedTokens<'a> {
    list: List<'a>,
}

impl<'a> AddedTokens<'a> {
    /// The list, checked: no token is empty.
    pub fn new(tokens: &'a [AddedToken<'a>]) -> Result<Self, AddedTokenError> {
        if let Some(index) = tokens.iter().position(|t| t.content.is_empty()) {
            return Err(AddedTokenError::Empty { index });
        }
        Ok(Self { list: List::Slice(tokens) })
    }

    /// The list of the model file's `added_tokens` tensor ([`encode`]), read over its bytes: empty bytes are no token.
    ///
    /// # Errors
    ///
    /// [`AddedTokenError`]: bytes cut short or left over, a text that is empty or not UTF-8, or a flag this tokenizer
    /// does not follow.
    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self, AddedTokenError> {
        if bytes.is_empty() {
            return Ok(Self { list: List::Slice(&[]) });
        }
        let count = u32_at(bytes, 0).ok_or(AddedTokenError::Truncated)?;
        let count = usize::try_from(count).map_err(|_| AddedTokenError::Truncated)?;
        let entries = &bytes[4..];
        let mut rest = entries;
        for index in 0..count {
            let len = u32_at(rest, 5).ok_or(AddedTokenError::Truncated)?;
            let len = usize::try_from(len).map_err(|_| AddedTokenError::Truncated)?;
            let end = ENTRY_HEAD.checked_add(len).ok_or(AddedTokenError::Truncated)?;
            let text = rest.get(ENTRY_HEAD..end).ok_or(AddedTokenError::Truncated)?;
            if text.is_empty() {
                return Err(AddedTokenError::Empty { index });
            }
            std::str::from_utf8(text).map_err(|_| AddedTokenError::NotUtf8 { index })?;
            let flags = rest[4];
            if flags & !SUPPORTED_FLAGS != 0 {
                return Err(AddedTokenError::UnsupportedFlags { index, flags });
            }
            rest = &rest[end..];
        }
        if !rest.is_empty() {
            return Err(AddedTokenError::Trailing);
        }
        Ok(Self { list: List::Encoded { count, entries } })
    }

    /// The length in bytes of the longest token; 0 without tokens.
    pub fn longest(&self) -> usize {
        self.pieces().map(|(text, _, _)| text.len()).max().unwrap_or(0)
    }

    /// Whether there is no token.
    pub fn is_empty(&self) -> bool {
        match self.list {
            List::Slice(s) => s.is_empty(),
            List::Encoded { count, .. } => count == 0,
        }
    }

    /// The tokens, in the order of the list.
    pub fn iter(&self) -> impl Iterator<Item = AddedToken<'a>> + use<'a> {
        // `from_bytes` checked every text, so none is dropped here.
        self.pieces().filter_map(|(text, id, _)| {
            std::str::from_utf8(text).ok().map(|content| AddedToken { content, id })
        })
    }

    /// The texts as bytes, the ids and the flags.
    fn pieces(&self) -> impl Iterator<Item = (&'a [u8], u32, u8)> + use<'a> {
        let (slice, encoded) = match self.list {
            List::Slice(s) => (s, Encoded { left: 0, rest: &[] }),
            List::Encoded { count, entries } => (&[][..], Encoded { left: count, rest: entries }),
        };
        slice.iter().map(|t| (t.content.as_bytes(), t.id, 0)).chain(encoded)
    }

    /// Whether some token takes the white space on its left.
    fn has_lstrip(&self) -> bool {
        self.pieces().any(|(_, _, flags)| flags & FLAG_LSTRIP != 0)
    }

    /// The longest token that starts at byte `pos` of `text`, or that takes the white space on its left and follows
    /// the run of white space that starts there: its length in bytes, the white space included, and its id.
    pub fn match_at(&self, text: &str, pos: usize) -> Option<(usize, u32)> {
        let rest = text.as_bytes().get(pos..)?;
        let mut best: Option<(usize, u32, u8)> = None;
        for (content, id, flags) in self.pieces() {
            if rest.starts_with(content) && best.is_none_or(|b| content.len() > b.0) {
                best = Some((content.len(), id, flags));
            }
        }
        if let Some((len, id, flags)) = best {
            // A token bound to word edges is no match next to a letter or digit, as the original discards it.
            let alone = |c: Option<char>| !c.is_some_and(char::is_alphanumeric);
            let bound = flags & FLAG_SINGLE_WORD != 0;
            let free =
                alone(text[..pos].chars().next_back()) && alone(text[pos + len..].chars().next());
            return (!bound || free).then_some((len, id));
        }
        if !self.has_lstrip() {
            return None;
        }
        let mut best: Option<(usize, u32)> = None;
        let space = text.get(pos..).map_or(0, white_space_run);
        if space == 0 {
            return None;
        }
        let after = &rest[space..];
        for (content, id, flags) in self.pieces() {
            if flags & FLAG_LSTRIP != 0
                && after.starts_with(content)
                && best.is_none_or(|b| space + content.len() > b.0)
            {
                best = Some((space + content.len(), id));
            }
        }
        best
    }

    /// The first byte at or after `from` and before `to` of `text` where a token starts, if any.
    pub fn next_match(&self, text: &str, from: usize, to: usize) -> Option<usize> {
        if self.is_empty() {
            return None;
        }
        let to = to.min(text.len());
        let bytes = text.as_bytes();
        let lstrip = self.has_lstrip();
        (from..to).find(|&at| {
            (lstrip || self.pieces().any(|(content, _, _)| content.first() == Some(&bytes[at])))
                && text.is_char_boundary(at)
                && self.match_at(text, at).is_some()
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    const TOKENS: [AddedToken<'static>; 3] = [
        AddedToken { content: "[CLS]", id: 101 },
        AddedToken { content: "[MASK]", id: 103 },
        AddedToken { content: "[MASK]x", id: 104 },
    ];

    fn entries(flags: u8) -> Vec<AddedTokenEntry<'static>> {
        TOKENS.iter().map(|t| AddedTokenEntry { content: t.content, id: t.id, flags }).collect()
    }

    #[test]
    fn the_file_s_list_matches_as_the_built_one() {
        let bytes = encode(&entries(FLAG_SPECIAL));
        let read = AddedTokens::from_bytes(&bytes).unwrap();
        let built = AddedTokens::new(&TOKENS).unwrap();
        assert_eq!(read.iter().collect::<Vec<_>>(), TOKENS);
        for text in ["[CLS] a [MASK]x b [MASK]", "no token", "", "[MAS", "é[CLS]"] {
            for pos in 0..=text.len() {
                assert_eq!(
                    read.match_at(text, pos),
                    built.match_at(text, pos),
                    "{text:?} at {pos}"
                );
                assert_eq!(
                    read.next_match(text, pos, text.len()),
                    built.next_match(text, pos, text.len()),
                    "{text:?} from {pos}"
                );
            }
        }
        // The texts are the file's bytes.
        let range = bytes.as_ptr_range();
        assert!(read.iter().all(|t| range.contains(&t.content.as_ptr())));
    }

    #[test]
    fn empty_bytes_and_an_empty_list_are_no_token() {
        for bytes in [Vec::new(), encode(&[])] {
            let read = AddedTokens::from_bytes(&bytes).unwrap();
            assert!(read.is_empty());
            assert_eq!(read.match_at("[CLS]", 0), None);
            assert_eq!(read.next_match("[CLS]", 0, 5), None);
        }
    }

    #[test]
    fn refuses_a_damaged_list() {
        let bytes = encode(&entries(0));
        for cut in 1..bytes.len() {
            assert_eq!(
                AddedTokens::from_bytes(&bytes[..cut]).unwrap_err(),
                AddedTokenError::Truncated
            );
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(AddedTokens::from_bytes(&longer).unwrap_err(), AddedTokenError::Trailing);
        let empty = encode(&[AddedTokenEntry { content: "", id: 0, flags: 0 }]);
        assert_eq!(
            AddedTokens::from_bytes(&empty).unwrap_err(),
            AddedTokenError::Empty { index: 0 }
        );
        let mut bad = encode(&entries(0));
        let last = bad.len() - 1;
        bad[last] = 0xFF;
        assert_eq!(
            AddedTokens::from_bytes(&bad).unwrap_err(),
            AddedTokenError::NotUtf8 { index: 2 }
        );
        // A count the bytes cannot hold reserves nothing and is refused.
        let mut many = encode(&entries(0));
        many[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(AddedTokens::from_bytes(&many).unwrap_err(), AddedTokenError::Truncated);
    }

    #[test]
    fn refuses_a_token_the_original_matches_another_way() {
        for flag in [FLAG_NORMALIZED, FLAG_RSTRIP, 1 << 5] {
            let bytes = encode(&entries(FLAG_SPECIAL | flag));
            assert_eq!(
                AddedTokens::from_bytes(&bytes).unwrap_err(),
                AddedTokenError::UnsupportedFlags { index: 0, flags: FLAG_SPECIAL | flag }
            );
        }
        assert!(AddedTokens::from_bytes(&encode(&entries(0))).is_ok());
    }

    #[test]
    fn a_token_that_strips_on_its_left_takes_the_white_space_before_it() {
        let bytes = encode(&[
            AddedTokenEntry { content: "<mask>", id: 7, flags: FLAG_SPECIAL | FLAG_LSTRIP },
            AddedTokenEntry { content: "<s>", id: 0, flags: FLAG_SPECIAL },
        ]);
        let added = AddedTokens::from_bytes(&bytes).unwrap();
        let text = "a \u{a0}\t<mask> <s>";
        assert_eq!(added.match_at(text, 1), Some((2 + "\u{a0}".len() + "<mask>".len(), 7)));
        assert_eq!(added.next_match(text, 0, text.len()), Some(1));
        // A token without the flag keeps the space before it out.
        let at = text.rfind(' ').unwrap();
        assert_eq!(added.match_at(text, at), None);
        assert_eq!(added.match_at(text, at + 1), Some((3, 0)));
    }

    #[test]
    fn a_token_bound_to_word_edges_matches_only_between_non_words() {
        let bytes = encode(&[AddedTokenEntry { content: "<r>", id: 5, flags: FLAG_SINGLE_WORD }]);
        let added = AddedTokens::from_bytes(&bytes).unwrap();
        assert_eq!(added.match_at("a <r> b", 2), Some((3, 5)));
        assert_eq!(added.match_at("<r>", 0), Some((3, 5)));
        assert_eq!(added.match_at("a<r> b", 1), None);
        assert_eq!(added.match_at("a <r>b", 2), None);
        assert_eq!(added.match_at("é<r>", "é".len()), None);
    }
}

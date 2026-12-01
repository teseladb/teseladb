//! The columns of a terminal a text takes.

use super::width_tables::{NONE, TWO};

/// Whether a code point is in one of the ranges, which are in order.
fn within(ranges: &[(u32, u32)], code: u32) -> bool {
    ranges
        .binary_search_by(|(first, last)| {
            if code < *first {
                std::cmp::Ordering::Greater
            } else if code > *last {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// The columns a character takes: two when it is East Asian Wide or Fullwidth, none when it is a mark drawn over
/// another character, a format character or the inside of a Hangul syllable, and one otherwise.
fn char_width(letter: char) -> usize {
    if letter.is_ascii() {
        return 1;
    }
    let code = u32::from(letter);
    if within(&NONE, code) {
        0
    } else if within(&TWO, code) {
        2
    } else {
        1
    }
}

/// The columns a text takes: those of its characters, each on its own.
pub(super) fn text_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::super::width_tables::{NONE, TWO};
    use super::text_width;

    #[test]
    fn the_ranges_are_in_order_and_apart() {
        for ranges in [&NONE[..], &TWO[..]] {
            assert!(ranges.iter().all(|(first, last)| first <= last));
            assert!(ranges.windows(2).all(|pair| pair[0].1 + 1 < pair[1].0));
        }
        let both = |code: u32| super::within(&NONE, code) && super::within(&TWO, code);
        assert!(!NONE.iter().any(|(first, last)| both(*first) || both(*last)));
    }

    #[test]
    fn a_text_is_as_wide_as_its_characters() {
        assert_eq!(text_width(""), 0);
        assert_eq!(text_width("a\tb"), 3);
        assert_eq!(text_width("año €"), 5);
        assert_eq!(text_width("日本語"), 6);
        assert_eq!(text_width("ｆｕｌｌ"), 8);
        assert_eq!(text_width("🚀💯"), 4);
        assert_eq!(text_width("e\u{301}"), 1);
        assert_eq!(text_width("soft\u{ad}hyphen"), 10);
        assert_eq!(text_width("한글"), 4);
        assert_eq!(text_width("\u{1112}\u{1161}\u{11ab}"), 2);
        assert_eq!(text_width("\u{10ffff}"), 1);
    }
}

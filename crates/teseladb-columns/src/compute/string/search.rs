//! The search of a run of bytes inside another, by the two-way method (Crochemore and Perrin, "Two-way
//! string-matching", Journal of the ACM, 1991).
//!
//! The needle is cut in two where its local period is its whole period. The right part is compared from the cut
//! to the right and then the left part from the cut to the left, and a mismatch moves the needle by more than
//! one place: by where the right part failed, or by the period of the needle. The time is linear in the two
//! lengths and nothing is kept but the cut and the period.

/// A needle made ready to be looked for in many haystacks.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Finder<'n> {
    needle: &'n [u8],
    /// Where the needle is cut: the length of its left part.
    cut: usize,
    /// What the needle moves by after its right part matched and its left part did not.
    shift: usize,
    /// Whether the whole needle repeats with the period `shift`: then what matched before the move is remembered.
    periodic: bool,
}

/// The start of the greatest suffix of a needle and its period, by the order of the bytes or by its reverse.
fn greatest_suffix(needle: &[u8], reversed: bool) -> (usize, usize) {
    let (mut start, mut candidate, mut matched, mut period) = (0, 1, 0, 1);
    while candidate + matched < needle.len() {
        let (new, old) = (needle[candidate + matched], needle[start + matched]);
        let smaller = if reversed { new > old } else { new < old };
        if smaller {
            // The candidate is a smaller suffix: what was compared is a period of the greatest so far.
            candidate += matched + 1;
            matched = 0;
            period = candidate - start;
        } else if new == old {
            if matched + 1 == period {
                candidate += period;
                matched = 0;
            } else {
                matched += 1;
            }
        } else {
            start = candidate;
            candidate += 1;
            matched = 0;
            period = 1;
        }
    }
    (start, period)
}

impl<'n> Finder<'n> {
    /// Makes a needle ready.
    pub(crate) fn new(needle: &'n [u8]) -> Self {
        let (forward, backward) = (greatest_suffix(needle, false), greatest_suffix(needle, true));
        let (cut, period) = if forward.0 > backward.0 { forward } else { backward };
        // The needle has that period when its left part is the end of a repetition of it.
        let periodic =
            cut + period <= needle.len() && needle[..cut] == needle[period..period + cut];
        let shift = if periodic { period } else { cut.max(needle.len() - cut) + 1 };
        Self { needle, cut, shift, periodic }
    }

    /// Where the needle first is in a haystack.
    pub(crate) fn find(&self, haystack: &[u8]) -> Option<usize> {
        let needle = self.needle;
        match needle {
            [] => return Some(0),
            [byte] => return haystack.iter().position(|candidate| candidate == byte),
            _ => {}
        }
        let (mut at, mut remembered) = (0, 0);
        while at + needle.len() <= haystack.len() {
            let window = &haystack[at..at + needle.len()];
            let mut right = self.cut.max(remembered);
            while right < needle.len() && needle[right] == window[right] {
                right += 1;
            }
            if right < needle.len() {
                at += right - self.cut + 1;
                remembered = 0;
                continue;
            }
            let mut left = self.cut;
            while left > remembered && needle[left - 1] == window[left - 1] {
                left -= 1;
            }
            if left <= remembered {
                return Some(at);
            }
            at += self.shift;
            // After a move by the period, the start of the needle is known to match.
            remembered = if self.periodic { needle.len() - self.shift } else { 0 };
        }
        None
    }
}

/// Where a needle first is in a haystack.
pub(crate) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    Finder::new(needle).find(haystack)
}

/// Where the first of three bytes is in a haystack.
pub(crate) fn find_any_of_three(
    first: u8,
    second: u8,
    third: u8,
    haystack: &[u8],
) -> Option<usize> {
    haystack.iter().position(|byte| *byte == first || *byte == second || *byte == third)
}

#[cfg(test)]
mod tests {
    use super::{Finder, find, find_any_of_three};
    use crate::test_rand::StdRng;

    fn plain(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        if needle.is_empty() {
            return Some(0);
        }
        haystack.windows(needle.len()).position(|window| window == needle)
    }

    #[test]
    fn a_needle_is_found_where_it_first_is() {
        assert_eq!(find(b"la tesela de teselas", b"tesela"), Some(3));
        assert_eq!(find(b"la tesela de teselas", b"teselas"), Some(13));
        assert_eq!(find(b"la tesela", b"teselas"), None);
        assert_eq!(find(b"abc", b""), Some(0));
        assert_eq!(find(b"", b""), Some(0));
        assert_eq!(find(b"", b"a"), None);
        assert_eq!(find(b"abc", b"c"), Some(2));
        assert_eq!(find(b"ab", b"abc"), None);
        assert_eq!(find(b"\xff\x00\xff\x00\x01", b"\xff\x00\x01"), Some(2));
    }

    #[test]
    fn a_needle_that_repeats_is_found_among_its_own_repetitions() {
        assert_eq!(find(b"aaaaaaaaab", b"aaab"), Some(6));
        assert_eq!(find(b"abababababc", b"ababc"), Some(6));
        assert_eq!(find(b"abcabcabcabd", b"abcabd"), Some(6));
        assert_eq!(find(b"aabaabaabaac", b"aabaac"), Some(6));
        assert_eq!(find(b"aaaaaaaaaa", b"aaaaab"), None);
        let finder = Finder::new(b"abab");
        assert_eq!(
            (finder.find(b"xxababxx"), finder.find(b"abaabab"), finder.find(b"aba")),
            (Some(2), Some(3), None)
        );
    }

    #[test]
    fn every_needle_over_a_small_alphabet_is_found_as_a_plain_search_finds_it() {
        let mut rng = StdRng::seed_from_u64(0x007e_5e1a);
        // Interpreted, one case in fifty.
        let cases = if cfg!(miri) { 400 } else { 20_000 };
        for _ in 0..cases {
            let letters = rng.random_range(1..=3_u8);
            let haystack: Vec<u8> =
                (0..rng.random_range(0..40)).map(|_| b'a' + rng.random_range(0..letters)).collect();
            let needle: Vec<u8> =
                (0..rng.random_range(0..9)).map(|_| b'a' + rng.random_range(0..letters)).collect();
            assert_eq!(
                find(&haystack, &needle),
                plain(&haystack, &needle),
                "{haystack:?} {needle:?}"
            );
        }
    }

    #[test]
    fn the_first_of_three_bytes_is_found() {
        assert_eq!(find_any_of_three(b'%', b'_', b'\\', b"plain"), None);
        assert_eq!(find_any_of_three(b'%', b'_', b'\\', b"a_b%"), Some(1));
        assert_eq!(find_any_of_three(b'%', b'_', b'\\', b"ab\\"), Some(2));
        assert_eq!(find_any_of_three(b'%', b'_', b'\\', b""), None);
    }
}

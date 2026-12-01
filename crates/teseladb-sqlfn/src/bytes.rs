//! Searches for a byte and for a run of bytes in a slice, by the names the code that came called them by.
//!
//! The forward search of a run is the columns' search when it is reachable from here; until then a scan for the
//! first byte followed by a comparison, which is linear for the delimiters and patterns the functions search for.

/// Where `byte` first is in `haystack`.
#[inline]
pub fn memchr(byte: u8, haystack: &[u8]) -> Option<usize> {
    haystack.iter().position(|candidate| *candidate == byte)
}

/// The places of `byte` in `haystack`, first to last.
pub fn memchr_iter(byte: u8, haystack: &[u8]) -> impl Iterator<Item = usize> + '_ {
    haystack
        .iter()
        .enumerate()
        .filter_map(move |(at, candidate)| (*candidate == byte).then_some(at))
}

/// The places of `byte` in `haystack`, last to first.
pub fn memrchr_iter(byte: u8, haystack: &[u8]) -> impl Iterator<Item = usize> + '_ {
    haystack
        .iter()
        .enumerate()
        .rev()
        .filter_map(move |(at, candidate)| (*candidate == byte).then_some(at))
}

/// Searches of a run of bytes.
pub mod memmem {
    /// A needle to look for from the start of haystacks.
    #[derive(Debug, Clone, Copy)]
    pub struct Finder<'n> {
        needle: &'n [u8],
    }

    impl<'n> Finder<'n> {
        /// Makes a needle ready.
        pub fn new(needle: &'n [u8]) -> Self {
            Self { needle }
        }

        /// The needle.
        pub fn needle(&self) -> &[u8] {
            self.needle
        }

        /// Where the needle first is in `haystack`.
        pub fn find(&self, haystack: &[u8]) -> Option<usize> {
            let Some((&first, rest)) = self.needle.split_first() else {
                return Some(0);
            };
            let last_start = haystack.len().checked_sub(self.needle.len())?;
            let mut at = 0;
            while at <= last_start {
                let found = super::memchr(first, &haystack[at..=last_start])? + at;
                if haystack[found + 1..found + self.needle.len()] == *rest {
                    return Some(found);
                }
                at = found + 1;
            }
            None
        }

        /// The places of the needle in `haystack`, without overlaps, first to last.
        pub fn find_iter<'h>(&'h self, haystack: &'h [u8]) -> impl Iterator<Item = usize> + 'h {
            let mut at = 0;
            std::iter::from_fn(move || {
                if at > haystack.len() {
                    return None;
                }
                let found = self.find(&haystack[at..])? + at;
                at = found + self.needle.len().max(1);
                Some(found)
            })
        }
    }

    /// A needle to look for from the end of haystacks.
    #[derive(Debug, Clone, Copy)]
    pub struct FinderRev<'n> {
        needle: &'n [u8],
    }

    impl<'n> FinderRev<'n> {
        /// Makes a needle ready.
        pub fn new(needle: &'n [u8]) -> Self {
            Self { needle }
        }

        /// The needle.
        pub fn needle(&self) -> &[u8] {
            self.needle
        }

        /// Where the needle last is in `haystack`.
        pub fn rfind(&self, haystack: &[u8]) -> Option<usize> {
            let last_start = haystack.len().checked_sub(self.needle.len())?;
            (0..=last_start).rev().find(|&at| haystack[at..at + self.needle.len()] == *self.needle)
        }

        /// The places of the needle in `haystack`, without overlaps, last to first.
        pub fn rfind_iter<'h>(&'h self, haystack: &'h [u8]) -> impl Iterator<Item = usize> + 'h {
            let mut end = Some(haystack.len());
            std::iter::from_fn(move || {
                let found = self.rfind(&haystack[..end?])?;
                end = if self.needle.is_empty() { found.checked_sub(1) } else { Some(found) };
                Some(found)
            })
        }
    }

    /// Where `needle` first is in `haystack`.
    pub fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        Finder::new(needle).find(haystack)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::memmem::{Finder, FinderRev, find};
    use super::{memchr, memchr_iter, memrchr_iter};

    #[test]
    fn a_needle_is_found_where_it_is_and_nowhere_else() {
        let haystack = b"a::b::c";
        assert_eq!(find(haystack, b"::"), Some(1));
        assert_eq!(find(haystack, b":x"), None);
        assert_eq!(find(b"ab", b"abc"), None, "a needle longer than the haystack");
        assert_eq!(find(haystack, b""), Some(0), "the empty needle is at the start");
        let finder = Finder::new(b"::");
        assert_eq!(finder.needle(), b"::");
        assert_eq!(finder.find_iter(haystack).collect::<Vec<_>>(), vec![1, 4]);
        assert_eq!(Finder::new(b"").find_iter(b"ab").collect::<Vec<_>>(), vec![0, 1, 2]);
        assert_eq!(memchr(b'b', haystack), Some(3));
        assert_eq!(memchr_iter(b':', haystack).collect::<Vec<_>>(), vec![1, 2, 4, 5]);
        assert_eq!(memrchr_iter(b':', haystack).collect::<Vec<_>>(), vec![5, 4, 2, 1]);
    }

    #[test]
    fn a_needle_is_found_from_the_end() {
        let haystack = b"a::b::c";
        let finder = FinderRev::new(b"::");
        assert_eq!(finder.needle(), b"::");
        assert_eq!(finder.rfind(haystack), Some(4));
        assert_eq!(finder.rfind(b":"), None, "a needle longer than the haystack");
        assert_eq!(finder.rfind_iter(haystack).collect::<Vec<_>>(), vec![4, 1]);
        assert_eq!(FinderRev::new(b"").rfind_iter(b"ab").collect::<Vec<_>>(), vec![2, 1, 0]);
    }
}

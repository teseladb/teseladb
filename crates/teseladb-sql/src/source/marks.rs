//! The documents of a column block a filter still keeps, a bit each (025 FR-030).
//!
//! The conditions of a filter asked of the cells of a block marked the documents they kept a byte each, and every
//! step went through the bytes of all of them: each condition, the count of those kept, and each column that took
//! the rows kept. With 102 documents of two million kept, a condition on a number and one on a text took 1.2 ns a
//! row, 0.5 of it to find the rows kept for two columns, where comparing the number takes 0.1 (example
//! `scan_floor`, blocks of 8,192 rows kept as plain buffers); asked so, a filter was 18.8 % of the CPU of a scan
//! of ten million rows and its scan's own step another 15.9 % (025 campaign, profiled pass `g9-all`). With a bit
//! each, a comparison writes a word for 64 documents, counting is a few words, and the documents kept are found
//! without a look at the others.

/// The documents of a column block a filter still keeps: a bit each, set while the document is kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    /// The bits of the documents, 64 a word from the lowest; those past the last document are not set.
    words: Vec<u64>,
    len: usize,
}

#[cfg(test)]
thread_local! {
    /// The documents this thread's conditions looked at one by one ([`looked_at`]).
    static LOOKED_AT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, a document a condition looked at on its own.
#[inline]
fn looked_at() {
    #[cfg(test)]
    LOOKED_AT.with(|documents| documents.set(documents.get() + 1));
}

/// The documents this thread's conditions looked at one by one since it was last asked.
#[cfg(test)]
pub(crate) fn documents_looked_at() -> u64 {
    LOOKED_AT.with(|documents| documents.replace(0))
}

impl Marks {
    /// Keeps every one of `len` documents.
    pub fn keep_all(&mut self, len: usize) {
        self.words.clear();
        self.words.resize(len.div_ceil(64), u64::MAX);
        if let (Some(last), tail @ 1..) = (self.words.last_mut(), len % 64) {
            *last = (1 << tail) - 1;
        }
        self.len = len;
    }

    /// The documents it speaks of.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether it speaks of no document.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many documents are kept.
    #[must_use]
    pub fn kept(&self) -> usize {
        self.words.iter().map(|word| word.count_ones() as usize).sum()
    }

    /// Whether document `row` is kept.
    #[must_use]
    pub fn keeps(&self, row: usize) -> bool {
        self.words.get(row / 64).is_some_and(|word| word >> (row % 64) & 1 == 1)
    }

    /// The documents kept, in their order.
    pub fn rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.words.iter().enumerate().flat_map(|(at, word)| {
            let mut bits = *word;
            std::iter::from_fn(move || {
                (bits != 0).then(|| {
                    let row = at * 64 + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    row
                })
            })
        })
    }

    /// The words of the marks, each the bits of 64 documents from the lowest: a condition that answers 64
    /// documents at once clears in a word the bits of those it rules out.
    pub(crate) fn words_mut(&mut self) -> &mut [u64] {
        &mut self.words
    }

    /// Asks `passes` of every document in their order, each with whether it is still kept, and rules out those
    /// it refuses: for a condition that must go through the values of all the documents to find those of the
    /// ones kept.
    pub(crate) fn ask_all(&mut self, mut passes: impl FnMut(usize, bool) -> bool) {
        let len = self.len;
        for (at, word) in self.words.iter_mut().enumerate() {
            let mut bits = 0_u64;
            for bit in 0..(len - at * 64).min(64) {
                let kept = *word >> bit & 1 == 1;
                looked_at();
                bits |= u64::from(passes(at * 64 + bit, kept)) << bit;
            }
            *word &= bits;
        }
    }

    /// Asks `passes` of the documents still kept, in their order, and rules out those it refuses: no other
    /// document is looked at.
    pub(crate) fn ask_kept(&mut self, mut passes: impl FnMut(usize) -> bool) {
        for (at, word) in self.words.iter_mut().enumerate() {
            let mut bits = *word;
            while bits != 0 {
                let bit = bits.trailing_zeros();
                looked_at();
                if !passes(at * 64 + bit as usize) {
                    *word &= !(1 << bit);
                }
                bits &= bits - 1;
            }
        }
    }
}

impl FromIterator<bool> for Marks {
    /// The marks of some documents from whether each is kept.
    fn from_iter<I: IntoIterator<Item = bool>>(kept: I) -> Self {
        let mut marks = Marks::default();
        for (row, kept) in kept.into_iter().enumerate() {
            if row % 64 == 0 {
                marks.words.push(0);
            }
            if let Some(last) = marks.words.last_mut() {
                *last |= u64::from(kept) << (row % 64);
            }
            marks.len = row + 1;
        }
        marks
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// The marks say what a list of whether each document is kept says, whatever their number: none, less than
    /// a word, whole words and words with some documents more.
    #[test]
    fn the_marks_of_some_documents_say_which_are_kept() {
        for len in [0, 1, 63, 64, 65, 128, 200, 8192] {
            let mut marks = Marks::default();
            marks.keep_all(len);
            assert_eq!((marks.len(), marks.kept(), marks.is_empty()), (len, len, len == 0));
            assert_eq!(marks.rows().collect::<Vec<_>>(), (0..len).collect::<Vec<_>>());
            assert!(!marks.keeps(len), "a document past the last is not kept");
            // One document in three ruled out, asked of them all: the others are those kept, in their order.
            let mut asked = Vec::new();
            marks.ask_all(|row, kept| {
                assert!(kept, "every document is kept before the first condition");
                asked.push(row);
                row % 3 != 0
            });
            assert_eq!(asked, (0..len).collect::<Vec<_>>());
            let kept: Vec<usize> = (0..len).filter(|row| row % 3 != 0).collect();
            assert_eq!(marks.rows().collect::<Vec<_>>(), kept);
            assert_eq!(marks.kept(), kept.len());
            assert!((0..len).all(|row| marks.keeps(row) == (row % 3 != 0)));
            assert_eq!(marks, (0..len).map(|row| row % 3 != 0).collect::<Marks>());
            // The even ones ruled out next, asked of those still kept alone.
            let mut asked = Vec::new();
            marks.ask_kept(|row| {
                asked.push(row);
                row % 2 != 0
            });
            assert_eq!(asked, kept);
            let odd: Vec<usize> = kept.iter().copied().filter(|row| row % 2 != 0).collect();
            assert_eq!(marks.rows().collect::<Vec<_>>(), odd);
            // And kept all again, of another number of documents.
            marks.keep_all(len / 2);
            assert_eq!((marks.len(), marks.kept()), (len / 2, len / 2));
        }
    }
}

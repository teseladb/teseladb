//! How alike a pattern is to the part of a text that is most like it.

use teseladb_rel_core::{Session, SqlResult};

use super::Threshold;
use super::trigram::{in_order, ratio};
use crate::support::database_locale;

/// What parts of the text count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Extent {
    /// Any run of trigrams.
    Any,
    /// Those that start and end where a word does.
    Words,
}

impl Extent {
    pub fn threshold(self) -> Threshold {
        match self {
            Extent::Any => Threshold::Word,
            Extent::Words => Threshold::StrictWord,
        }
    }
}

/// The greatest similarity of the pattern and a part of the text. With a limit, one that reaches it is enough.
pub(super) fn of_part(
    s: &mut Session,
    pattern: &str,
    text: &str,
    extent: Extent,
    limit: Option<f64>,
) -> SqlResult<f32> {
    let locale = database_locale(s)?;
    let (pattern, _) = in_order(&locale, pattern);
    let (text, words) = in_order(&locale, text);
    // Every different trigram gets a number; `found` says whether the pattern has it.
    let mut all = [&pattern[..], &text[..]].concat();
    all.sort_unstable();
    all.dedup();
    let number = |trigram| all.binary_search(trigram).unwrap_or_default();
    let mut found = vec![false; all.len()];
    pattern.iter().for_each(|t| found[number(t)] = true);
    let search = Search {
        wanted: found.iter().filter(|f| **f).count(),
        numbers: text.iter().map(number).collect(),
        found,
        extent,
        limit,
        starts: words.iter().map(|w| w.start).collect(),
        ends: words.iter().map(|w| w.end - 1).collect(),
    };
    search.run(s)
}

struct Search {
    /// How many different trigrams the pattern has.
    wanted: usize,
    /// The number of each trigram of the text.
    numbers: Vec<usize>,
    /// Whether the pattern has the trigram of each number.
    found: Vec<bool>,
    extent: Extent,
    limit: Option<f64>,
    /// The places where a word starts, and those of its last trigram, in order.
    starts: Vec<usize>,
    ends: Vec<usize>,
}

/// A part of the text: where it starts, how many different trigrams it has and how many the pattern has too.
#[derive(Clone, Copy)]
struct Part {
    lower: usize,
    different: usize,
    shared: usize,
}

impl Search {
    fn enough(&self, similarity: f32) -> bool {
        self.limit.is_some_and(|limit| f64::from(similarity) >= limit)
    }

    /// Moves the end of the part over the text and, wherever one can end, its start to where the similarity is greatest.
    fn run(&self, s: &Session) -> SqlResult<f32> {
        let strict = self.extent == Extent::Words;
        // The last place of each trigram inside the part.
        let mut last: Vec<Option<usize>> = vec![None; self.found.len()];
        let mut part = strict.then_some(Part { lower: 0, different: 0, shared: 0 });
        let (mut different, mut shared) = (0, 0);
        let mut greatest = 0.0_f32;
        for (i, &number) in self.numbers.iter().enumerate() {
            s.check()?;
            let found = self.found[number];
            if part.is_some() || found {
                if last[number].is_none() {
                    different += 1;
                    shared += usize::from(found);
                }
                last[number] = Some(i);
            }
            let ends = if strict { self.ends.binary_search(&i).is_ok() } else { found };
            if !ends {
                continue;
            }
            let from = part.map_or(i, |p| p.lower);
            if part.is_none() {
                different = 1;
            }
            let start = Part { lower: from, different, shared };
            let (best, similarity) = self.shorten(start, i, &last);
            greatest = greatest.max(similarity);
            if self.enough(greatest) {
                break;
            }
            for (lower, number) in self.numbers[..best.lower].iter().enumerate().skip(from) {
                if last[*number] == Some(lower) {
                    last[*number] = None;
                }
            }
            (different, shared) = (best.different, best.shared);
            part = Some(best);
        }
        Ok(greatest)
    }

    /// The most alike of a part that ends at `upper` and those that start later.
    fn shorten(&self, start: Part, upper: usize, last: &[Option<usize>]) -> (Part, f32) {
        let mut best = (start, ratio(start.shared, self.wanted, start.different));
        let mut part = start;
        for lower in start.lower..=upper {
            part.lower = lower;
            if self.extent == Extent::Any || self.starts.binary_search(&lower).is_ok() {
                let similarity = ratio(part.shared, self.wanted, part.different);
                if similarity > best.1 {
                    best = (part, similarity);
                }
                if self.enough(best.1) {
                    break;
                }
            }
            let number = self.numbers[lower];
            if last[number] == Some(lower) {
                part.different -= 1;
                part.shared -= usize::from(self.found[number]);
            }
        }
        best
    }
}

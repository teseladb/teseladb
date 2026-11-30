//! The ways of walking an iterator that the functions take from no library (025 FR-004), by the names the code
//! that came knew them by: a trait every iterator has, a value of one of two kinds that walks either of two
//! iterators, and the walk of several iterators together.

use std::fmt::{Display, Write};

/// What the functions ask of an iterator beyond what the standard library gives.
pub trait Itertools: Iterator {
    /// The items as text, one after another with a separator between them.
    fn join(&mut self, separator: &str) -> String
    where
        Self::Item: Display,
    {
        let mut text = String::new();
        if let Some(first) = self.next() {
            // Writing to a string cannot fail.
            let _ = write!(text, "{first}");
            for item in self {
                text.push_str(separator);
                let _ = write!(text, "{item}");
            }
        }
        text
    }

    /// The items gathered into `C`, or the first error among them.
    fn try_collect<T, E, C: FromIterator<T>>(self) -> Result<C, E>
    where
        Self: Sized + Iterator<Item = Result<T, E>>,
    {
        self.collect()
    }

    /// The items without those equal to the one before them.
    fn dedup(self) -> Dedup<Self>
    where
        Self: Sized,
        Self::Item: PartialEq,
    {
        Dedup { inner: self, last: None }
    }

    /// Each item with the one after it.
    fn tuple_windows(self) -> TupleWindows<Self>
    where
        Self: Sized,
        Self::Item: Clone,
    {
        TupleWindows { inner: self, last: None }
    }

    /// The first item `predicate` holds for, or else the first item.
    fn find_or_first<P: FnMut(&Self::Item) -> bool>(
        mut self,
        mut predicate: P,
    ) -> Option<Self::Item>
    where
        Self: Sized,
    {
        let first = self.next()?;
        if predicate(&first) {
            return Some(first);
        }
        Some(self.find(predicate).unwrap_or(first))
    }

    /// The items of the iterators this one gives, each in order by `less`, merged in that order; of equal items,
    /// the one of the earlier iterator first.
    fn kmerge_by<F>(self, less: F) -> KMergeBy<<Self::Item as IntoIterator>::IntoIter, F>
    where
        Self: Sized,
        Self::Item: IntoIterator,
        F: FnMut(&<Self::Item as IntoIterator>::Item, &<Self::Item as IntoIterator>::Item) -> bool,
    {
        let mut heap = Vec::new();
        for (order, run) in self.enumerate() {
            let mut run = run.into_iter();
            if let Some(head) = run.next() {
                heap.push(Head { head, order, run });
            }
        }
        let mut merge = KMergeBy { heap, less };
        for at in (0..merge.heap.len() / 2).rev() {
            merge.sift_down(at);
        }
        merge
    }

    /// The places of the items `predicate` holds for.
    fn positions<P: FnMut(Self::Item) -> bool>(
        self,
        mut predicate: P,
    ) -> impl Iterator<Item = usize>
    where
        Self: Sized,
    {
        self.enumerate().filter_map(move |(at, item)| predicate(item).then_some(at))
    }
}

impl<I: Iterator> Itertools for I {}

/// The first item of a run still to merge, with the place of the run among the others and the rest of it.
pub struct Head<I: Iterator> {
    head: I::Item,
    order: usize,
    run: I,
}

/// The items of several runs, each in order, merged in that order (a binary heap of their first items).
pub struct KMergeBy<I: Iterator, F> {
    heap: Vec<Head<I>>,
    less: F,
}

impl<I: Iterator, F: FnMut(&I::Item, &I::Item) -> bool> KMergeBy<I, F> {
    /// Whether the run at `a` goes before the run at `b`.
    fn before(&mut self, a: usize, b: usize) -> bool {
        let (left, right) = (&self.heap[a], &self.heap[b]);
        if (self.less)(&left.head, &right.head) {
            return true;
        }
        !(self.less)(&right.head, &left.head) && left.order < right.order
    }

    fn sift_down(&mut self, mut at: usize) {
        loop {
            let (left, right) = (2 * at + 1, 2 * at + 2);
            let mut first = at;
            if left < self.heap.len() && self.before(left, first) {
                first = left;
            }
            if right < self.heap.len() && self.before(right, first) {
                first = right;
            }
            if first == at {
                return;
            }
            self.heap.swap(at, first);
            at = first;
        }
    }
}

impl<I: Iterator, F: FnMut(&I::Item, &I::Item) -> bool> Iterator for KMergeBy<I, F> {
    type Item = I::Item;

    fn next(&mut self) -> Option<I::Item> {
        if self.heap.is_empty() {
            return None;
        }
        let item = match self.heap[0].run.next() {
            Some(next) => std::mem::replace(&mut self.heap[0].head, next),
            None => self.heap.swap_remove(0).head,
        };
        if !self.heap.is_empty() {
            self.sift_down(0);
        }
        Some(item)
    }
}

/// The items of an iterator without those equal to the one before them.
#[derive(Debug, Clone)]
pub struct Dedup<I: Iterator> {
    inner: I,
    last: Option<I::Item>,
}

impl<I: Iterator> Iterator for Dedup<I>
where
    I::Item: PartialEq + Clone,
{
    type Item = I::Item;

    fn next(&mut self) -> Option<I::Item> {
        loop {
            let item = self.inner.next()?;
            if self.last.as_ref() != Some(&item) {
                self.last = Some(item.clone());
                return Some(item);
            }
        }
    }
}

/// Each item of an iterator with the one after it.
#[derive(Debug, Clone)]
pub struct TupleWindows<I: Iterator> {
    inner: I,
    last: Option<I::Item>,
}

impl<I: Iterator> Iterator for TupleWindows<I>
where
    I::Item: Clone,
{
    type Item = (I::Item, I::Item);

    fn next(&mut self) -> Option<Self::Item> {
        let first = match self.last.take() {
            Some(item) => item,
            None => self.inner.next()?,
        };
        let second = self.inner.next()?;
        self.last = Some(second.clone());
        Some((first, second))
    }
}

/// A value of one of two kinds; when both are iterators of the same items, it walks the one it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Either<L, R> {
    /// The first kind.
    Left(L),
    /// The second kind.
    Right(R),
}

impl<L, R> Either<L, R> {
    /// The value of the first kind, if it is one.
    pub fn left(self) -> Option<L> {
        match self {
            Self::Left(value) => Some(value),
            Self::Right(_) => None,
        }
    }

    /// The value of the second kind, if it is one.
    pub fn right(self) -> Option<R> {
        match self {
            Self::Left(_) => None,
            Self::Right(value) => Some(value),
        }
    }

    /// Whether it is of the first kind.
    pub fn is_left(&self) -> bool {
        matches!(self, Self::Left(_))
    }

    /// Whether it is of the second kind.
    pub fn is_right(&self) -> bool {
        matches!(self, Self::Right(_))
    }
}

impl<L: Iterator, R: Iterator<Item = L::Item>> Iterator for Either<L, R> {
    type Item = L::Item;

    fn next(&mut self) -> Option<L::Item> {
        match self {
            Self::Left(inner) => inner.next(),
            Self::Right(inner) => inner.next(),
        }
    }
}

/// Several iterators walked together, with their items in one tuple for each step: as long as the shortest.
macro_rules! izip {
    ($first:expr, $second:expr $(,)?) => {
        ::std::iter::IntoIterator::into_iter($first).zip($second)
    };
    ($first:expr, $second:expr, $third:expr $(,)?) => {
        ::std::iter::IntoIterator::into_iter($first)
            .zip($second)
            .zip($third)
            .map(|((a, b), c)| (a, b, c))
    };
    ($first:expr, $second:expr, $third:expr, $fourth:expr $(,)?) => {
        ::std::iter::IntoIterator::into_iter($first)
            .zip($second)
            .zip($third)
            .zip($fourth)
            .map(|(((a, b), c), d)| (a, b, c, d))
    };
    ($first:expr, $second:expr, $third:expr, $fourth:expr, $fifth:expr $(,)?) => {
        ::std::iter::IntoIterator::into_iter($first)
            .zip($second)
            .zip($third)
            .zip($fourth)
            .zip($fifth)
            .map(|((((a, b), c), d), e)| (a, b, c, d, e))
    };
    ($first:expr, $second:expr, $third:expr, $fourth:expr, $fifth:expr, $sixth:expr $(,)?) => {
        ::std::iter::IntoIterator::into_iter($first)
            .zip($second)
            .zip($third)
            .zip($fourth)
            .zip($fifth)
            .zip($sixth)
            .map(|(((((a, b), c), d), e), f)| (a, b, c, d, e, f))
    };
}
pub(crate) use izip;

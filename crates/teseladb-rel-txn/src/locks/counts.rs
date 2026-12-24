//! How many times a session took a lock in each of the transactions open one inside another, for those that go with one of
//! them.

/// The times by depth, ascending.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts(Vec<(usize, u64)>);

impl Counts {
    /// Once more, in the transaction of a depth.
    pub fn add(&mut self, depth: usize) {
        let at = self.0.partition_point(|(d, _)| *d < depth);
        match self.0.get_mut(at) {
            Some((d, n)) if *d == depth => *n += 1,
            _ => self.0.insert(at, (depth, 1)),
        }
    }

    /// Whether the transaction of a depth, or one that holds it, has it.
    pub fn has(&self, depth: usize) -> bool {
        self.0.first().is_some_and(|(d, _)| *d <= depth)
    }

    /// Once less, of the innermost.
    pub fn take(&mut self) {
        if let Some((_, n)) = self.0.last_mut() {
            *n -= 1;
            if *n == 0 {
                self.0.pop();
            }
        }
    }

    /// The transaction of a depth joins the one that holds it.
    pub fn join(&mut self, depth: usize) {
        while let Some((_, n)) = self.0.pop_if(|(d, _)| *d >= depth && depth > 1) {
            match self.0.last_mut() {
                Some((d, m)) if *d + 1 >= depth => *m += n,
                _ => self.0.push((depth - 1, n)),
            }
        }
    }

    /// The transaction of a depth and those inside are undone.
    pub fn undo(&mut self, depth: usize) {
        self.0.retain(|(d, _)| *d < depth);
    }

    /// Whether there is none left.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_taken_inside_goes_with_it_or_joins() {
        let mut c = Counts::default();
        [1, 1, 3, 3].into_iter().for_each(|d| c.add(d));
        c.join(3);
        assert_eq!(c.0, [(1, 2), (2, 2)]);
        assert!(c.has(1));
        c.add(3);
        c.join(3);
        assert_eq!(c.0, [(1, 2), (2, 3)]);
        c.undo(2);
        c.take();
        assert_eq!(c.0, [(1, 1)]);
        c.join(1);
        c.take();
        c.take();
        assert!(c.is_empty());
    }
}

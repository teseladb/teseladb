//! The mark a fragment of a statement reads its range at (025 FR-040, FR-045, FR-088).
//!
//! Every fragment of a statement reads at the statement's mark, so the statement sees one state of the data whatever
//! the ranges and nodes it spans. The node's fragment path and the simulator's model of it take the mark from here.
//! The faulty variant `sql_fragment_other_mark` reads the first fragment one tick later, after writes the statement
//! must not see; the simulator's `sql_equivalence` checker catches it.

/// The mark fragment `index` of a statement taken at `statement` reads at; `next` gives the mark one tick later.
pub fn fragment_read_mark<M>(statement: M, index: usize, next: impl FnOnce(M) -> M) -> M {
    #[cfg(teseladb_bug = "sql_fragment_other_mark")]
    if index == 0 {
        return next(statement);
    }
    #[cfg(not(teseladb_bug = "sql_fragment_other_mark"))]
    let _ = (index, next);
    statement
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::fragment_read_mark;

    #[test]
    fn every_fragment_reads_at_the_statement_s_mark() {
        for index in 0..4 {
            assert_eq!(fragment_read_mark(70_u64, index, |mark| mark + 1), 70);
        }
    }
}

//! The open hash table of the columns (025 FR-011) as the functions use it: what an accumulator keeps per
//! distinct value, with the bytes it reserves counted where the accumulator reports its size.

pub use teseladb_columns::hash_table::HashTable;

/// An insertion into a table that adds what the table reserved for it to a count of bytes.
pub trait HashTableAllocExt {
    /// What the table holds.
    type T;

    /// Inserts `x` under the hash `hasher` gives it and adds the bytes the table grew by to `accounting`.
    fn insert_accounted(
        &mut self,
        x: Self::T,
        hasher: impl Fn(&Self::T) -> u64,
        accounting: &mut usize,
    );
}

impl<T: Copy> HashTableAllocExt for HashTable<T> {
    type T = T;

    fn insert_accounted(&mut self, x: T, hasher: impl Fn(&T) -> u64, accounting: &mut usize) {
        let before = self.allocated_bytes();
        self.insert(hasher(&x), x);
        *accounting += self.allocated_bytes().saturating_sub(before);
    }
}

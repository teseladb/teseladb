//! Translated from the assignment of identifiers of access/transam/varsup.c and catalog/catalog.c of the reference (see
//! NOTICE).
//!
//! The identifiers of new objects (031 FR-012): each core takes blocks that no other one gets.

use teseladb_rel_core::{Catalog, Oid, Session, SqlResult};

/// The identifiers a core has left.
#[derive(Clone, Copy, Debug, Default)]
pub struct OidBlock {
    next: u32,
    left: u32,
}

impl OidBlock {
    /// How many are taken at once.
    pub const SIZE: u32 = 8192;

    /// The block that starts at an identifier.
    pub fn new(first: u32) -> OidBlock {
        OidBlock { next: first, left: Self::SIZE }
    }

    /// The next one, leaving out those kept for the system.
    pub fn take(&mut self) -> Option<Oid> {
        while self.left > 0 {
            let oid = Oid(self.next);
            (self.next, self.left) = (self.next.wrapping_add(1), self.left - 1);
            if oid >= Oid::FIRST_NORMAL {
                return Some(oid);
            }
        }
        None
    }
}

/// Whether no row of a catalog has an identifier: the numbers start over after the last one.
pub fn is_free(catalog: &dyn Catalog, s: &mut Session, table: Oid, oid: Oid) -> SqlResult<bool> {
    Ok(catalog.scan(s, table, &[(1, oid.into())])?.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_goes_over_the_end_and_leaves_out_the_identifiers_of_the_system() {
        let mut block = OidBlock::new(u32::MAX - 1);
        assert_eq!(block.take(), Some(Oid(u32::MAX - 1)));
        assert_eq!(block.take(), Some(Oid(u32::MAX)));
        assert_eq!(block.take(), None);
    }
}

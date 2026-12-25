//! The cursors of the HTTP port (036 FR-013): the number of a cursor, which says the node that opened it, and the id
//! `<node>.<number>` that a client sees.

use crate::error::CommandError;
use crate::statement::no_cursor;

/// The bits of the number of a cursor that hold the one of its node.
pub const NODE_BITS: u32 = 10;
/// Its other bits.
const RANDOM_BITS: u32 = 64 - NODE_BITS;

/// The number of a cursor that node `node` opens, with the random number `random`. It is never 0, which is no cursor.
#[must_use]
pub fn cursor_id(node: u64, random: u64) -> i64 {
    let low = (random & ((1 << RANDOM_BITS) - 1)).max(1);
    let node = node & ((1 << NODE_BITS) - 1);
    (node << RANDOM_BITS | low).cast_signed()
}

/// The node that opened a cursor.
#[must_use]
pub fn node_of(id: i64) -> u64 {
    id.cast_unsigned() >> RANDOM_BITS
}

/// The id of a cursor for its client, or `None` when no rows are left.
#[must_use]
pub fn public_id(id: i64) -> Option<String> {
    (id != 0).then(|| format!("{}.{id}", node_of(id)))
}

/// The node and the number of a cursor from the id its client gives.
///
/// # Errors
///
/// It is not one, or its node is not the one its number says.
pub fn parse_id(text: &str) -> Result<(u64, i64), CommandError> {
    let read = || {
        let (node, id) = text.split_once('.')?;
        let (node, id) = (node.parse().ok()?, id.parse().ok()?);
        (id != 0 && node_of(id) == node).then_some((node, id))
    };
    read().ok_or_else(|| no_cursor(text))
}

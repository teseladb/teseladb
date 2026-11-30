//! What a statement's scan reads on the node (025 FR-030): the pieces of a range's published view, its column blocks
//! taken whole as the storage keeps them.

use teseladb_keys::columns::ColumnsView;
use teseladb_range::push::Piece;
use teseladb_range::view::Pieces;
use teseladb_wire::commands::sql::scan::{ColumnBlock, Part, SqlPiece};

/// A column block of the storage, which a statement's scan turns into arrays without its documents.
#[derive(Debug)]
pub struct LsmColumns(pub teseladb_lsm::Columns);

impl ColumnBlock for LsmColumns {
    fn view(&self) -> ColumnsView<'_> {
        self.0.view()
    }
}

/// The part of a scan of the published view `read` gave, for the statement's scan: the documents as they are stored,
/// each column block as it is.
#[must_use]
pub fn part_of(read: Pieces) -> Part {
    let pieces = read
        .pieces
        .into_iter()
        .map(|piece| match piece {
            Piece::Row((key, (_, stored))) => SqlPiece::Row { key, stored },
            Piece::Columns(c) => SqlPiece::Columns {
                last: c.last.clone(),
                docs: c.docs,
                block: Box::new(LsmColumns(c)),
            },
            Piece::Passed(p) => SqlPiece::Passed { last: p.last },
        })
        .collect();
    Part { pieces, examined: read.examined, next: read.next }
}

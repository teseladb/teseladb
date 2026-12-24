//! The rows of a file or of the output of a program, read as `COPY` does, for those that are not `COPY`: `BeginCopyFrom`,
//! `NextCopyFrom` and `EndCopyFrom` of commands/copy.h of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::{Relation, Row, Session, SqlError, SqlResult};

use crate::Node;

/// What is read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileOrigin {
    /// The path of a file, or the line that starts a program.
    pub name: String,
    /// Whether it is a program.
    pub is_program: bool,
}

/// The rows of a file.
pub trait FileRows {
    /// The next row, with every column of the table. Those whose errors the options let go are not given.
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Row>>;
    /// Ends. `tells` asks for the notice of the rows that were let go.
    fn close(self: Box<Self>, s: &mut Session, tells: bool) -> SqlResult<()>;
}

/// Opens a file for the columns of a table, with the options of `COPY`. `limited` says whether too many errors stop it.
pub type OpenFileRows =
    fn(&mut Session, &Rc<Relation>, &FileOrigin, &[Node], bool) -> SqlResult<Box<dyn FileRows>>;

/// The slot of the session with the reading of `COPY`.
#[derive(Clone, Copy)]
pub struct FileCopy {
    /// Fails when the options are not good.
    pub check: fn(&mut Session, &[Node]) -> SqlResult<()>,
    /// Opens a file.
    pub open: OpenFileRows,
}

fn missing() -> SqlError {
    SqlError::internal("the reading of COPY is not linked")
}

impl Default for FileCopy {
    fn default() -> FileCopy {
        FileCopy { check: |_, _| Err(missing()), open: |_, _, _, _, _| Err(missing()) }
    }
}

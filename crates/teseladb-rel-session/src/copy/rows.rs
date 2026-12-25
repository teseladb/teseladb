//! The reading of `COPY` for the tables that are files (see NOTICE for the reference).

use std::rc::Rc;

use teseladb_rel_core::{Relation, Row, Session, SqlResult};
use teseladb_rel_nodes::file_rows::{FileCopy, FileOrigin, FileRows};
use teseladb_rel_nodes::{CopyStmt, Node};

use super::file::Open;
use super::from::{Giver, Reader, tell_errors};
use super::options::{self, Format, OnError};
use crate::node::activity;

/// What goes in the slot of the session.
pub const FILES: FileCopy = FileCopy {
    check: |s, given| options::read(s, given, true, "").map(drop),
    open: |s, table, origin, given, limited| Ok(Box::new(open(s, table, origin, given, limited)?)),
};

struct Opened {
    reader: Reader,
    /// How many errors are let go at most.
    limit: Option<i64>,
}

fn open(
    s: &mut Session,
    table: &Rc<Relation>,
    origin: &FileOrigin,
    given: &[Node],
    limited: bool,
) -> SqlResult<Opened> {
    let options = options::read(s, given, true, "")?;
    let limit = options.reject_limit.filter(|_| limited);
    let is_binary = options.format == Format::Binary;
    let command = CopyStmt {
        is_from: true,
        is_program: origin.is_program,
        filename: Some(origin.name.clone()),
        ..CopyStmt::default()
    };
    let mut reader = Reader::new(s, table, &command, options, Giver::Command(Open::chosen))?;
    if is_binary {
        reader.binary_header(s)?;
    }
    Ok(Opened { reader, limit })
}

impl FileRows for Opened {
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Row>> {
        loop {
            s.check()?;
            match self.reader.next(s).map_err(|e| self.reader.within(e))? {
                None => return Ok(None),
                Some(Some(row)) => return Ok(Some(row)),
                Some(None) => {
                    self.reader.check_limit(self.limit).map_err(|e| self.reader.within(e))?;
                }
            }
        }
    }

    fn close(self: Box<Self>, s: &mut Session, tells: bool) -> SqlResult<()> {
        if tells && self.reader.options.on_error == OnError::Ignore {
            tell_errors(s, &self.reader);
        }
        activity::progress_ends(s);
        self.reader.close(s)
    }
}

//! The handles a node keeps of a statement (025 FR-025, FR-038): a statement a cursor reads is equal only to itself
//! and gives its batches as its stream makes them; what an opened statement is shows in its debug form.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use teseladb_bson::Document;
use teseladb_columns::datatypes::Schema;
use teseladb_wire::commands::sql::{
    Opened, SqlAnswer, SqlLimits, SqlPart, SqlRows, SqlStream, SqlWant,
};
use teseladb_wire::error::CommandError;

/// A statement of `rows` rows, one a batch.
#[derive(Debug)]
struct Counting {
    left: AtomicUsize,
}

impl SqlStream for Counting {
    fn more(&self, want: SqlWant, _limits: SqlLimits) -> Result<SqlPart, CommandError> {
        if want.empty {
            return Ok(SqlPart { documents: Vec::new(), done: false });
        }
        let left = self.left.fetch_sub(1, Ordering::SeqCst);
        let documents = vec![Document::new().with("left", i32::try_from(left).unwrap())];
        Ok(SqlPart { documents, done: left == 1 })
    }
}

#[test]
fn a_statement_s_rows_are_equal_only_to_their_own_clones() {
    let rows = SqlRows(Arc::new(Counting { left: AtomicUsize::new(2) }));
    let same = rows.clone();
    let other = SqlRows(Arc::new(Counting { left: AtomicUsize::new(2) }));
    assert_eq!(rows, same);
    assert_ne!(rows, other);
    assert_eq!(format!("{rows:?}"), "SqlRows(Counting { left: 2 })");
    let empty = SqlWant { arrow: false, empty: true };
    assert_eq!(rows.more(empty, SqlLimits::default()).unwrap(), SqlPart::default());
    let first = rows.more(SqlWant::default(), SqlLimits::default()).unwrap();
    assert_eq!(first, SqlPart { documents: vec![Document::new().with("left", 2)], done: false });
    // A clone reads on from where the other left.
    let last = same.more(SqlWant::default(), SqlLimits::default()).unwrap();
    assert_eq!(last, SqlPart { documents: vec![Document::new().with("left", 1)], done: true });
}

#[test]
fn an_opened_statement_shows_what_it_holds() {
    let answer = SqlAnswer { columns: vec![("a".into(), "Int64".into())], ..SqlAnswer::default() };
    assert_eq!(
        format!("{:?}", Opened::Answer(answer)),
        r#"Answer(SqlAnswer { columns: [("a", "Int64")], rows: [], explained: None })"#
    );
    let batches = Opened::Batches { schema: Rc::new(Schema::empty()), batches: Vec::new() };
    assert_eq!(format!("{batches:?}"), "Batches { batches: 0 }");
    let running = Opened::Running { schema: Rc::new(Schema::empty()), rows: Box::new(()) };
    assert_eq!(format!("{running:?}"), "Running");
}

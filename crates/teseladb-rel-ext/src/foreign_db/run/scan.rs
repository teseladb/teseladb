//! The rows of a table or of a join of another server, read with a cursor.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::remote::{Answer, Request, SharedRemote};
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult};
use teseladb_rel_exec::foreign::{AtHand, ForeignRow, ForeignRows};

use super::super::connection::{Link, Pending, Waiting, cursor_number, report};
use super::shape::{Found, Senders, Shape, borrowed};

/// The first version that only goes back in a cursor that was declared for it.
const NEEDS_SCROLL: i32 = 150_000;

/// What a scan is opened with.
pub struct Opening {
    /// The connection.
    pub link: Rc<Link>,
    /// The statement.
    pub sql: String,
    /// The functions of its parameters.
    pub senders: Senders,
    /// Their values.
    pub parameters: Vec<Option<Datum>>,
    /// How many rows come at a time.
    pub size: i32,
    /// How they are read.
    pub shape: Shape,
}

/// `PgFdwScanState`
struct Cursor {
    with: Opening,
    number: u32,
    /// Whether it is declared there.
    exists: bool,
    /// The rows that came last, and the next one to give.
    rows: Vec<Found>,
    next: usize,
    /// How many times rows were brought, up to two.
    fetches: u8,
    ended: bool,
}

impl Cursor {
    fn has_rows(&self) -> bool {
        self.next < self.rows.len()
    }

    /// `create_cursor`
    fn declare(&mut self, s: &mut Session) -> SqlResult<()> {
        let with = &mut self.with;
        let values = with.senders.texts(s, with.parameters.iter().map(Option::as_ref))?;
        let text = format!("DECLARE c{} CURSOR FOR\n{}", self.number, with.sql);
        // The types are left for the other server to find out: it can have others, and the statement has casts.
        let values = borrowed(&values);
        let what = Request::Params { text: &text, types: &[], values: &values, binary: false };
        with.link.send(s, what)?;
        with.link.done(s, &with.sql)?;
        self.exists = true;
        self.forget();
        Ok(())
    }

    /// There are no rows, and more have to be asked for.
    fn forget(&mut self) {
        self.rows = Vec::new();
        (self.next, self.fetches, self.ended) = (0, 0, false);
    }

    fn fetch(&self) -> String {
        format!("FETCH {} FROM c{}", self.with.size, self.number)
    }

    fn restart(
        &mut self,
        s: &mut Session,
        parameters: &[Option<Datum>],
        changed: bool,
    ) -> SqlResult<()> {
        if changed {
            self.with.parameters = parameters.to_vec();
        }
        if !self.exists {
            return Ok(());
        }
        let number = self.number;
        let sql = if !changed && self.fetches < 2 {
            // The rows are here still.
            self.next = 0;
            return Ok(());
        } else if !changed && self.with.link.version() < NEEDS_SCROLL {
            format!("MOVE BACKWARD ALL IN c{number}")
        } else {
            self.exists = false;
            format!("CLOSE c{number}")
        };
        self.with.link.command(s, &sql)?;
        self.forget();
        Ok(())
    }
}

impl Waiting for Cursor {
    /// `fetch_more_data`, once it was asked for.
    fn receive(&mut self, s: &mut Session) -> SqlResult<()> {
        self.rows = Vec::new();
        self.next = 0;
        let with = &mut self.with;
        let tuples = match with.link.result(s)? {
            Some(Answer::Tuples(tuples)) => tuples,
            // The statement tells more than the `FETCH`.
            other => return Err(report(other, Some(&with.sql))),
        };
        self.rows = with.shape.rows(s, &tuples)?;
        self.fetches = (self.fetches + 1).min(2);
        self.ended = self.rows.len() < usize::try_from(with.size).unwrap_or(0);
        Ok(())
    }
}

/// An open scan.
pub struct Scan {
    cursor: Rc<RefCell<Cursor>>,
    link: Rc<Link>,
    /// Whether an `Append` waits for its rows together with those of others.
    asynchronous: bool,
}

impl Scan {
    /// `BeginForeignScan`: nothing is asked for yet.
    pub fn new(s: &mut Session, with: Opening, asynchronous: bool) -> Scan {
        let link = with.link.clone();
        let cursor = Cursor {
            with,
            number: cursor_number(s),
            exists: false,
            rows: Vec::new(),
            next: 0,
            fetches: 0,
            ended: false,
        };
        Scan { cursor: Rc::new(RefCell::new(cursor)), link, asynchronous }
    }

    /// Whether the connection waits for the rows of this scan.
    fn is_pending(&self) -> bool {
        let own: Rc<RefCell<dyn Waiting>> = self.cursor.clone();
        self.link.pending().is_some_and(|p| Rc::ptr_eq(&p.scan, &own))
    }

    /// `fetch_more_data_begin`
    fn begin(&self, s: &mut Session, append: usize) -> SqlResult<()> {
        let mut cursor = self.cursor.borrow_mut();
        if !cursor.exists {
            cursor.declare(s)?;
        }
        self.link.send(s, Request::Query(&cursor.fetch()))?;
        self.link.expect(Pending { append, scan: self.cursor.clone() });
        Ok(())
    }
}

impl ForeignRows for Scan {
    /// `IterateForeignScan`
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<ForeignRow>> {
        if !self.asynchronous && self.at_hand() == AtHand::Nothing {
            // What another scan asked for comes first.
            self.link.settle(s)?;
            let mut cursor = self.cursor.borrow_mut();
            if !cursor.exists {
                cursor.declare(s)?;
            }
            self.link.send(s, Request::Query(&cursor.fetch()))?;
            cursor.receive(s)?;
        }
        let mut cursor = self.cursor.borrow_mut();
        let Some((row, ctid)) = cursor.rows.get(cursor.next).cloned() else { return Ok(None) };
        cursor.next += 1;
        Ok(Some(ForeignRow { row, ctid, changed: None }))
    }

    fn restart(
        &mut self,
        s: &mut Session,
        parameters: &[Option<Datum>],
        changed: bool,
    ) -> SqlResult<()> {
        self.link.settle(s)?;
        self.cursor.borrow_mut().restart(s, parameters, changed)
    }

    /// `EndForeignScan`: closes the cursor, for them not to pile up.
    fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        self.link.settle(s)?;
        let mut cursor = self.cursor.borrow_mut();
        if std::mem::replace(&mut cursor.exists, false) {
            self.link.command(s, &format!("CLOSE c{}", cursor.number))?;
        }
        Ok(())
    }

    fn at_hand(&self) -> AtHand {
        let cursor = self.cursor.borrow();
        if cursor.has_rows() {
            AtHand::Rows
        } else if cursor.exists && cursor.ended {
            AtHand::End
        } else {
            AtHand::Nothing
        }
    }

    /// `produce_tuple_asynchronously`, when there are no rows.
    fn ask(&mut self, s: &mut Session, append: usize) -> SqlResult<()> {
        if self.at_hand() == AtHand::Nothing && self.link.pending().is_none() {
            self.begin(s, append)?;
        }
        Ok(())
    }

    /// `ForeignAsyncConfigureWait`
    fn wait_for(
        &mut self,
        s: &mut Session,
        append: usize,
        others: bool,
    ) -> SqlResult<Option<SharedRemote>> {
        if self.at_hand() != AtHand::Nothing {
            return Ok(None);
        }
        match self.link.pending() {
            None => self.begin(s, append)?,
            Some(pending) if pending.append != append => {
                // The other `Append` may not need its rows any more: they are only taken when there is nothing else to do.
                if others {
                    return Ok(None);
                }
                self.link.settle(s)?;
                self.begin(s, append)?;
            }
            Some(_) if !self.is_pending() => return Ok(None),
            Some(_) => {}
        }
        Ok(Some(self.link.shared()))
    }

    /// `ForeignAsyncNotify`
    fn arrived(&mut self, s: &mut Session) -> SqlResult<()> {
        if self.at_hand() != AtHand::Nothing {
            return Ok(());
        }
        if !self.is_pending() {
            return Err(SqlError::internal("the rows that came are not of this scan"));
        }
        self.link.settle(s)
    }
}

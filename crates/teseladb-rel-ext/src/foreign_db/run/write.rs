//! The rows of a table of another server, changed one by one with a prepared statement.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::remote::{Answer, Request};
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult};
use teseladb_rel_exec::foreign::{ForeignChange, ForeignOrder, ForeignWrites, RoutedInsert};
use teseladb_rel_nodes::{CmdType, Node};
use teseladb_rel_plan::info::target::entry;
use teseladb_rel_plan::util::var::{Pull, PullFlags, pull_var_clauses};

use super::super::connection::{Link, report, statement_number};
use super::super::deparse::{Change, RowChange, rebuild_insert, returned};
use super::super::plan::modify::{Private, all_columns, has_after_trigger};
use super::direct::count;
use super::shape::{Senders, Shape, borrowed};

/// `PQ_QUERY_PARAM_MAX_LIMIT`: the parameters a statement can have.
const MOST_PARAMETERS: usize = 65_535;

/// `PgFdwModifyState`
pub struct RowWrites {
    link: Rc<Link>,
    table: Rc<Relation>,
    operation: CmdType,
    change: RowChange,
    columns: Vec<i32>,
    /// The places of the values that are sent.
    sent: Vec<usize>,
    senders: Senders,
    /// Where the place of the row is in the rows of the plan.
    row_id: usize,
    shape: Option<Shape>,
    batch: usize,
    /// The name of the prepared statement, and how many rows it is for.
    prepared: Option<(String, usize)>,
    sql: String,
    /// The place there of the last row that came back.
    place: Option<(u32, u16)>,
}

/// The number that the columns of the table have in what a new row is checked with and gives.
fn number_in(of: &RoutedInsert<'_>, known: u32) -> SqlResult<i32> {
    if let Some(known) = i32::try_from(known).ok().filter(|n| *n > 0) {
        return Ok(known);
    }
    let flags = PullFlags { placeholders: Pull::Recurse, ..PullFlags::default() };
    let vars = pull_var_clauses(of.options.iter().chain(of.returning), flags)?;
    let of_table = |node: &Node| match node {
        Node::Var(v) if v.varno > 0 && v.varlevelsup == 0 => Some(v.varno),
        _ => None,
    };
    Ok(vars.iter().find_map(of_table).unwrap_or(1))
}

/// The statement of the rows that a table above sends here: `BeginForeignInsert`.
fn routed(
    s: &mut Session,
    table: &Rc<Relation>,
    of: &RoutedInsert<'_>,
    number: u32,
) -> SqlResult<Private> {
    let varno = number_in(of, number)?;
    let columns = all_columns(table);
    let waits = has_after_trigger(s, table, CmdType::CmdInsert)?;
    let returned = returned(varno, waits, of.options, of.returning)?;
    let change = Change { varno, table, columns: &columns, returned: &returned };
    Ok(Private { change: change.insert(s, of.nothing)?, columns })
}

/// The place of the column that says which row is changed.
fn place_of_row_id(columns: &[Node]) -> SqlResult<usize> {
    let is_it = |node: &Node| {
        entry(node).is_some_and(|e| e.resjunk && e.resname.as_deref() == Some("ctid"))
    };
    let found = columns.iter().position(is_it);
    found.ok_or_else(|| SqlError::internal("could not find junk ctid column"))
}

/// The places of the columns that are sent, and their types. One that is worked out there is `DEFAULT` in the statement.
fn sent(table: &Relation, columns: &[i32]) -> SqlResult<Vec<(usize, Oid)>> {
    let mut sent = Vec::with_capacity(columns.len());
    for number in columns {
        let at = usize::try_from(*number).ok().and_then(|n| n.checked_sub(1));
        let column = at.and_then(|at| Some((at, table.desc.attributes.get(at)?)));
        let missing = || SqlError::internal("a column that the foreign table does not have");
        let (at, column) = column.ok_or_else(missing)?;
        if column.generated == 0 {
            sent.push((at, column.type_oid));
        }
    }
    Ok(sent)
}

impl RowWrites {
    /// `create_foreign_modify`
    pub fn new(
        s: &mut Session,
        link: Rc<Link>,
        what: &ForeignChange<'_>,
        batch: usize,
    ) -> SqlResult<RowWrites> {
        let (table, operation) = (what.table.relation.clone(), what.operation);
        let has_row_id = operation != CmdType::CmdInsert;
        let (Private { change, columns }, row_id) = match &what.order {
            ForeignOrder::Planned { private, columns } => {
                (Private::of(private)?, if has_row_id { place_of_row_id(columns)? } else { 0 })
            }
            ForeignOrder::Routed(of) => (routed(s, &table, of, what.table.number)?, 0),
        };
        let sent = sent(&table, &columns)?;
        let of_row_id = has_row_id.then_some(pg_type::TIDOID);
        let senders = Senders::new(s, of_row_id.into_iter().chain(sent.iter().map(|(_, of)| *of)))?;
        let batch = match (columns.len(), senders.width()) {
            // There is no way to write several rows without columns.
            (0, _) => 1,
            (_, 0) => batch,
            (_, parameters) => batch.min(MOST_PARAMETERS / parameters),
        };
        let shape = if change.retrieved.is_empty() {
            None
        } else {
            Some(Shape::of_table(s, &table, &change.retrieved, None)?)
        };
        Ok(RowWrites {
            link,
            table,
            operation,
            sql: change.sql.clone(),
            change,
            columns,
            sent: sent.into_iter().map(|(at, _)| at).collect(),
            senders,
            row_id,
            shape,
            batch,
            prepared: None,
            place: None,
        })
    }

    /// `deallocate_query`
    fn forget(&mut self, s: &mut Session) -> SqlResult<()> {
        match self.prepared.take() {
            Some((name, _)) => self.link.command(s, &format!("DEALLOCATE {name}")),
            None => Ok(()),
        }
    }

    /// `prepare_foreign_modify`: a statement for some rows at once.
    fn prepare(&mut self, s: &mut Session, rows: usize) -> SqlResult<String> {
        if let Some((name, of)) = &self.prepared
            && *of == rows
        {
            return Ok(name.clone());
        }
        self.forget(s)?;
        self.sql = if self.operation == CmdType::CmdInsert && rows > 1 {
            let (table, width) = (&self.table, self.senders.width());
            rebuild_insert(table, &self.change, &self.columns, width, rows - 1)?
        } else {
            self.change.sql.clone()
        };
        let name = format!("pgsql_fdw_prep_{}", statement_number(s));
        // The types are left for the other server to find out.
        self.link.send(s, Request::Prepare { name: &name, text: &self.sql, types: &[] })?;
        self.link.done(s, &self.sql)?;
        self.prepared = Some((name.clone(), rows));
        Ok(name)
    }

    /// `execute_foreign_modify`: gives how many rows were changed, and the one that came back.
    fn execute(
        &mut self,
        s: &mut Session,
        rows: &[Row],
        row_id: Option<&Datum>,
    ) -> SqlResult<(usize, Option<Row>)> {
        self.place = None;
        self.link.settle(s)?;
        let name = self.prepare(s, rows.len().max(1))?;
        let sent = &self.sent;
        let of_row = |row: &'_ Row, at: &usize| row.0.get(*at).cloned().flatten();
        let values: Vec<Option<Datum>> = row_id
            .map(|id| Some(id.clone()))
            .into_iter()
            .chain(rows.iter().flat_map(|row| sent.iter().map(move |at| of_row(row, at))))
            .collect();
        let values = self.senders.texts(s, values.iter().map(Option::as_ref))?;
        let values = borrowed(&values);
        let what = Request::Prepared { name: &name, values: &values, binary: false };
        match (self.link.run(s, what)?, &mut self.shape) {
            (Some(Answer::Tuples(tuples)), Some(shape)) => {
                let Some(first) = tuples.rows.first() else { return Ok((0, None)) };
                let (row, place) = shape.row(s, first, tuples.columns.len())?;
                self.place = place;
                Ok((tuples.rows.len(), Some(row)))
            }
            (Some(Answer::Command(tag)), None) => {
                Ok((usize::try_from(count(&tag)).unwrap_or(usize::MAX), None))
            }
            (other, _) => Err(report(other, Some(&self.sql))),
        }
    }

    /// The place there of the row that is changed. In the rows of the plan of a change, what the store of this server needs
    /// goes after it.
    fn row_id(&self, plan: &Row) -> SqlResult<Datum> {
        const LENGTH: usize = 6;
        let value = plan.0.get(self.row_id).and_then(Option::as_ref);
        let value = value.ok_or_else(|| SqlError::internal("ctid is NULL"))?.as_bytes()?;
        let place = value.get(..LENGTH);
        place.map(Datum::bytes).ok_or_else(|| SqlError::internal("ctid is not a place"))
    }
}

impl ForeignWrites for RowWrites {
    fn insert(&mut self, s: &mut Session, row: Row, _: &Row) -> SqlResult<Option<Row>> {
        let (count, back) = self.execute(s, std::slice::from_ref(&row), None)?;
        Ok((count > 0).then(|| back.unwrap_or(row)))
    }

    fn insert_all(&mut self, s: &mut Session, rows: Vec<Row>) -> SqlResult<Vec<Row>> {
        let (count, back) = self.execute(s, &rows, None)?;
        // When some come back they go one by one.
        if let Some(back) = back {
            return Ok(vec![back]);
        }
        Ok(rows.into_iter().take(count).collect())
    }

    fn batch(&self) -> usize {
        self.batch
    }

    fn update(&mut self, s: &mut Session, row: Row, plan: &Row) -> SqlResult<Option<Row>> {
        let row_id = self.row_id(plan)?;
        let (count, back) = self.execute(s, std::slice::from_ref(&row), Some(&row_id))?;
        Ok((count > 0).then(|| back.unwrap_or(row)))
    }

    fn delete(&mut self, s: &mut Session, plan: &Row) -> SqlResult<Option<Row>> {
        let row_id = self.row_id(plan)?;
        let (count, back) = self.execute(s, &[], Some(&row_id))?;
        let nulls = || Row(vec![None; self.table.desc.attributes.len()]);
        Ok((count > 0).then(|| back.unwrap_or_else(nulls)))
    }

    fn place(&self) -> Option<(u32, u16)> {
        self.place
    }

    /// `finish_foreign_modify`
    fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        self.link.settle(s)?;
        self.forget(s)
    }
}

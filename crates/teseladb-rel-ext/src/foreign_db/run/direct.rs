//! An `UPDATE` or a `DELETE` made whole in the other server.

use std::rc::Rc;

use teseladb_rel_core::remote::{Answer, Request};
use teseladb_rel_core::{Datum, Relation, Row, Session, SqlError, SqlResult};
use teseladb_rel_exec::foreign::{ForeignCall, ForeignRow, ForeignRows};
use teseladb_rel_nodes::Node;
use teseladb_rel_plan::info::target::entry;

use super::super::connection::{Link, report};
use super::super::plan::modify::{ROW_ID, Whole};
use super::shape::{Found, Senders, Shape, borrowed, place_of};

/// Where the columns of the changed row are in the rows of a join: `init_returning_filter`.
struct Filter {
    columns: Vec<Option<usize>>,
    place: Option<usize>,
}

impl Filter {
    fn new(table: &Relation, number: u32, tlist: &[Node], retrieved: &[i32]) -> Filter {
        let mut filter = Filter { columns: vec![None; table.desc.attributes.len()], place: None };
        for (at, (resno, node)) in (1i32..).zip(tlist).enumerate() {
            let Some(Node::Var(var)) = entry(node).and_then(|e| e.expr.as_ref()) else { continue };
            if i64::from(var.varno) != i64::from(number) || !retrieved.contains(&resno) {
                continue;
            }
            if var.varattno == ROW_ID {
                filter.place = Some(at);
            } else if let Ok(number) = usize::try_from(var.varattno)
                && let Some(column) = number.checked_sub(1)
                && let Some(column) = filter.columns.get_mut(column)
            {
                *column = Some(at);
            }
        }
        filter
    }

    /// `apply_returning_filter`
    fn row(&self, of_join: &Row) -> SqlResult<Found> {
        let value = |at: &Option<usize>| at.and_then(|at| of_join.0.get(at).cloned().flatten());
        let place = value(&self.place).map(|v| place_of(&v)).transpose()?;
        Ok((Row(self.columns.iter().map(value).collect()), place))
    }
}

/// `PgFdwDirectModifyState`
pub struct DirectChange {
    link: Rc<Link>,
    whole: Whole,
    senders: Senders,
    parameters: Vec<Option<Datum>>,
    shape: Option<Shape>,
    filter: Option<Filter>,
    /// How many columns the rows of the scan and of the table have.
    widths: (usize, usize),
    /// Whether it was done.
    done: bool,
    rows: std::vec::IntoIter<Found>,
    /// The rows that are left to give when nothing of them came.
    left: u64,
    changed: u64,
}

/// How many rows a tag says: `PQcmdTuples`.
pub fn count(tag: &str) -> u64 {
    tag.rsplit(' ').next().and_then(|n| n.parse().ok()).unwrap_or(0)
}

impl DirectChange {
    /// `BeginDirectModify`
    pub fn new(s: &mut Session, link: Rc<Link>, call: &ForeignCall<'_>) -> SqlResult<DirectChange> {
        let missing = || SqlError::internal("a change without its table");
        let table = call.changed.ok_or_else(missing)?;
        let plan = call.plan;
        let whole = Whole::of(&plan.fdw_private)?;
        let width = table.desc.attributes.len();
        let is_join = plan.scan.scanrelid == 0;
        let widths = (if is_join { plan.fdw_scan_tlist.len() } else { width }, width);
        let (mut shape, mut filter) = (None, None);
        if whole.retrieved.is_empty() {
            // `RETURNING` uses nothing of the rows, or there is none.
        } else if is_join {
            let (tlist, retrieved) = (&plan.fdw_scan_tlist, &whole.retrieved);
            shape = Some(Shape::of_scan(s, tlist, call.range, retrieved)?);
            filter = Some(Filter::new(table, plan.result_relation, tlist, retrieved));
        } else {
            let scan = Some((call.range, plan.scan.scanrelid as i32));
            shape = Some(Shape::of_table(s, table, &whole.retrieved, scan)?);
        }
        Ok(DirectChange {
            link,
            whole,
            senders: Senders::of_exprs(s, &plan.fdw_exprs)?,
            parameters: call.parameters.to_vec(),
            shape,
            filter,
            widths,
            done: false,
            rows: Vec::new().into_iter(),
            left: 0,
            changed: 0,
        })
    }

    /// `execute_dml_stmt`
    fn run(&mut self, s: &mut Session) -> SqlResult<()> {
        self.link.settle(s)?;
        let values = self.senders.texts(s, self.parameters.iter().map(Option::as_ref))?;
        let values = borrowed(&values);
        let sql = &self.whole.sql;
        let what = Request::Params { text: sql, types: &[], values: &values, binary: false };
        self.done = true;
        match (self.link.run(s, what)?, &mut self.shape) {
            (Some(Answer::Tuples(tuples)), Some(shape)) => {
                self.rows = shape.rows(s, &tuples)?.into_iter();
            }
            (Some(Answer::Command(tag)), None) => self.left = count(&tag),
            (other, _) => return Err(report(other, Some(sql))),
        }
        Ok(())
    }

    /// The next row, and that of the table with its place.
    fn row(&mut self) -> SqlResult<Option<(Row, Found)>> {
        if self.shape.is_none() {
            let Some(left) = self.left.checked_sub(1) else { return Ok(None) };
            self.left = left;
            let nulls = |width: usize| Row(vec![None; width]);
            return Ok(Some((nulls(self.widths.0), (nulls(self.widths.1), None))));
        }
        let Some((row, place)) = self.rows.next() else { return Ok(None) };
        let changed = match &self.filter {
            Some(filter) => filter.row(&row)?,
            None => (row.clone(), place),
        };
        Ok(Some((row, changed)))
    }
}

impl ForeignRows for DirectChange {
    /// `IterateDirectModify` and `get_returning_data`
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<ForeignRow>> {
        if !self.done {
            self.run(s)?;
        }
        if !self.whole.gives {
            self.changed += std::mem::take(&mut self.left);
            return Ok(None);
        }
        let Some((row, (changed, ctid))) = self.row()? else { return Ok(None) };
        self.changed += 1;
        Ok(Some(ForeignRow { row, ctid, changed: Some(changed) }))
    }

    fn restart(&mut self, _: &mut Session, _: &[Option<Datum>], _: bool) -> SqlResult<()> {
        Err(SqlError::internal("a change made there is not made again"))
    }

    fn changed(&self) -> u64 {
        if self.whole.counts { self.changed } else { 0 }
    }
}

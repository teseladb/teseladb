//! The rows of the other server made into rows of this one, and the values that are sent to it.

use teseladb_rel_core::ids::{pg_class, pg_type};
use teseladb_rel_core::remote::Tuples;
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult};
use teseladb_rel_data::support::call::{Io, IoKind};
use teseladb_rel_nodes::{Node, RTEKind, RangeTblEntry};
use teseladb_rel_plan::info::target::entry;
use teseladb_rel_plan::util::expr::{expr_type, expr_typmod};

use super::super::deparse::portably;
use super::super::plan::modify::ROW_ID;

/// The type of a place of a row and its modifier.
type Kind = (Oid, i32);

/// A column that comes.
struct Column {
    /// Its place in the row; `None` for the place of the row there.
    at: Option<usize>,
    io: Io,
    modifier: i32,
    /// What an error of its value says.
    context: String,
}

/// How the rows of a statement are read: `AttInMetadata` and the numbers of the columns that come.
pub struct Shape {
    columns: Vec<Column>,
    width: usize,
}

/// A row as it was read, and its place there.
pub type Found = (Row, Option<(u32, u16)>);

/// The table of a number in the list of the statement.
pub fn range_table(range: &[Node], number: i32) -> Option<&RangeTblEntry> {
    match range.get(usize::try_from(number).ok()?.checked_sub(1)?) {
        Some(Node::RangeTblEntry(rte)) => Some(rte),
        _ => None,
    }
}

fn column_context(column: &str, table: &str) -> String {
    format!("column \"{column}\" of foreign table \"{table}\"")
}

/// What `conversion_error_callback` says of a column of a table in a scan, with the names of the statement.
fn context_in(range: &[Node], varno: i32, number: i32) -> Option<String> {
    let alias = range_table(range, varno)?.eref.as_ref()?;
    let table = alias.aliasname.as_deref()?;
    if number == 0 {
        return Some(format!("whole-row reference to foreign table \"{table}\""));
    }
    if number == i32::from(ROW_ID) {
        return Some(column_context("ctid", table));
    }
    match alias.colnames.get(usize::try_from(number).ok()?.checked_sub(1)?) {
        Some(Node::String(name)) => Some(column_context(name, table)),
        _ => None,
    }
}

fn unnamed(number: i32) -> String {
    format!("processing expression at position {number} in select list")
}

impl Shape {
    fn new(
        s: &mut Session,
        width: usize,
        retrieved: &[i32],
        kind: impl Fn(usize) -> Option<Kind>,
        context: impl Fn(i32) -> Option<String>,
    ) -> SqlResult<Shape> {
        let mut columns = Vec::with_capacity(retrieved.len());
        for number in retrieved {
            let context = context(*number).unwrap_or_else(|| unnamed(*number));
            let (at, (of, modifier)) = if *number == i32::from(ROW_ID) {
                (None, (pg_type::TIDOID, -1))
            } else {
                let at = usize::try_from(*number).ok().and_then(|n| n.checked_sub(1));
                let wrong = || SqlError::internal("a column that the foreign table does not have");
                let at = at.ok_or_else(wrong)?;
                (Some(at), kind(at).ok_or_else(wrong)?)
            };
            columns.push(Column { at, io: Io::new(s, of, IoKind::Input)?, modifier, context });
        }
        Ok(Shape { columns, width })
    }

    /// The rows of a table; in a scan, with the names of the statement and its number there.
    pub fn of_table(
        s: &mut Session,
        table: &Relation,
        retrieved: &[i32],
        scan: Option<(&[Node], i32)>,
    ) -> SqlResult<Shape> {
        let columns = &table.desc.attributes;
        let context = |number: i32| match scan {
            Some((range, varno)) => context_in(range, varno, number),
            None if number == i32::from(ROW_ID) => Some(column_context("ctid", &table.name)),
            None => {
                let at = usize::try_from(number).ok()?.checked_sub(1)?;
                Some(column_context(&columns.get(at)?.name, &table.name))
            }
        };
        let kind = |at: usize| columns.get(at).map(|c| (c.type_oid, c.type_mod));
        Shape::new(s, columns.len(), retrieved, kind, context)
    }

    /// The rows of a join or of a step above. A row whole of a table is of the type of that table
    /// (`get_tupdesc_for_join_scan_tuples`).
    pub fn of_scan(
        s: &mut Session,
        tlist: &[Node],
        range: &[Node],
        retrieved: &[i32],
    ) -> SqlResult<Shape> {
        let mut kinds = Vec::with_capacity(tlist.len());
        let mut vars = Vec::with_capacity(tlist.len());
        for node in tlist {
            let expr = entry(node).and_then(|e| e.expr.as_ref());
            let expr = expr.ok_or_else(|| SqlError::internal("a target without its expression"))?;
            let var = match expr {
                Node::Var(v) => Some((v.varno, i32::from(v.varattno))),
                _ => None,
            };
            let (mut of, modifier) = (expr_type(s, expr)?, expr_typmod(s, expr)?);
            if of == pg_type::RECORDOID
                && modifier < 0
                && let Some((varno, 0)) = var
                && let Some(rte) = range_table(range, varno)
                && rte.rtekind == RTEKind::RteRelation
            {
                let row = s.relation(rte.relid)?.row.oid(pg_class::RELTYPE)?;
                of = if row.is_valid() { row } else { of };
            }
            kinds.push((of, modifier));
            vars.push(var);
        }
        let context = |number: i32| {
            let at = usize::try_from(number).ok()?.checked_sub(1)?;
            let (varno, column) = (*vars.get(at)?)?;
            context_in(range, varno, column)
        };
        Shape::new(s, tlist.len(), retrieved, |at| kinds.get(at).copied(), context)
    }

    /// `make_tuple_from_result_row`
    pub fn row(
        &mut self,
        s: &mut Session,
        values: &[Option<Vec<u8>>],
        fields: usize,
    ) -> SqlResult<Found> {
        // A statement that needs no column asks for a null.
        if !self.columns.is_empty() && self.columns.len() != fields {
            let message = "remote query result does not match the foreign table";
            return Err(SqlError::internal(message));
        }
        let (mut row, mut place) = (Row(vec![None; self.width]), None);
        for (column, text) in self.columns.iter_mut().zip(values) {
            let value = match (column.at, text) {
                (None, None) => None,
                // The function of the type is called for a null too: a domain can refuse it.
                _ => column.io.read(s, text.as_deref(), column.modifier).map_err(|e| {
                    let mut e = SqlError::from(e);
                    e.fields.context.push(column.context.clone());
                    e
                })?,
            };
            match column.at {
                Some(at) => row.0[at] = value,
                None => place = value.map(|v| place_of(&v)).transpose()?,
            }
        }
        Ok((row, place))
    }

    /// All the rows of an answer.
    pub fn rows(&mut self, s: &mut Session, tuples: &Tuples) -> SqlResult<Vec<Found>> {
        let fields = tuples.columns.len();
        tuples.rows.iter().map(|row| self.row(s, row, fields)).collect()
    }
}

/// The two parts of a value of the type `tid`.
pub fn place_of(value: &Datum) -> SqlResult<(u32, u16)> {
    let (parts, _) = value.as_bytes()?.as_chunks::<2>();
    let parts: Vec<u16> = parts.iter().map(|part| u16::from_le_bytes(*part)).collect();
    match parts[..] {
        [high, low, place] => Ok((u32::from(high) << 16 | u32::from(low), place)),
        _ => Err(SqlError::internal("a place of a row that is not one")),
    }
}

/// The functions that write the values sent there.
pub struct Senders(Vec<Io>);

impl Senders {
    /// Those of some types.
    pub fn new(s: &mut Session, types: impl IntoIterator<Item = Oid>) -> SqlResult<Senders> {
        let one = |of| Io::new(s, of, IoKind::Output);
        types.into_iter().map(one).collect::<SqlResult<_>>().map(Senders)
    }

    /// Those of the parameters of a scan: `prepare_query_params`.
    pub fn of_exprs(s: &mut Session, exprs: &[Node]) -> SqlResult<Senders> {
        let types = exprs.iter().map(|e| expr_type(s, e)).collect::<SqlResult<Vec<_>>>()?;
        Senders::new(s, types)
    }

    /// How many values they write for each row.
    pub fn width(&self) -> usize {
        self.0.len()
    }

    /// The texts of as many values as there are functions, or of several times as many, written for another server.
    pub fn texts<'a>(
        &mut self,
        s: &mut Session,
        values: impl IntoIterator<Item = Option<&'a Datum>>,
    ) -> SqlResult<Vec<Option<Vec<u8>>>> {
        let functions = &mut self.0;
        let count = functions.len();
        portably(
            s,
            |s| s,
            |s| {
                let one = |(i, value): (usize, Option<&Datum>)| {
                    let Some(value) = value else { return Ok(None) };
                    functions[i % count].write(s, value).map(|text| Some(text.to_vec()))
                };
                values.into_iter().enumerate().map(one).collect()
            },
        )
    }
}

/// The same texts as a request takes them.
pub fn borrowed(texts: &[Option<Vec<u8>>]) -> Vec<Option<&[u8]>> {
    texts.iter().map(Option::as_deref).collect()
}

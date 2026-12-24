//! `tablefunc`: functions whose results are tables made from the rows of a statement. Translated from
//! contrib/tablefunc/tablefunc.c of the reference (see NOTICE).

mod connectby;
mod crosstab;

use std::rc::Rc;

use teseladb_rel_core::services::SpiResult;
use teseladb_rel_core::{
    Attribute, Extension, FnCall, PgFn, Row, Session, SqlError, SqlResult, TupleDesc, states,
};
use teseladb_rel_data::support::Io;
use teseladb_rel_data::support::call::IoKind;
use teseladb_rel_types::random::prng;

use crate::support::type_name;

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "tablefunc",
    control: include_str!("../../sql/tablefunc/tablefunc.control"),
    scripts: &[("1.0", include_str!("../../sql/tablefunc/tablefunc--1.0.sql"))],
    library: "tablefunc",
    functions: FUNCTIONS,
    settings: &[],
};

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("normal_rand", normal_rand),
    ("crosstab", crosstab::crosstab),
    ("crosstab_hash", crosstab::crosstab_hash),
    ("connectby_text", |s, c| connectby::connectby(s, c, false)),
    ("connectby_text_serial", |s, c| connectby::connectby(s, c, true)),
];

/// A value as its type writes it.
type Text = Option<Rc<[u8]>>;

/// What a call to `normal_rand` keeps.
struct Normal {
    left: i32,
    mean: f64,
    deviation: f64,
    /// The second value of the last pair.
    carry: Option<f64>,
}

fn normal_rand(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<teseladb_rel_core::Datum>> {
    if !c.state.extra.as_ref().is_some_and(|e| e.is::<Normal>()) {
        let left = c.arg_i32(0)?;
        if left < 0 {
            let message = "number of rows cannot be negative";
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
        }
        let (mean, deviation) = (c.arg_f64(1)?, c.arg_f64(2)?);
        c.state.extra = Some(Box::new(Normal { left, mean, deviation, carry: None }));
        c.state.set.done = false;
    }
    let state = c.state.extra.as_mut().and_then(|e| e.downcast_mut::<Normal>());
    let Some(state) = state.filter(|n| n.left > 0) else {
        c.state.extra = None;
        c.state.set.done = true;
        return Ok(None);
    };
    state.left -= 1;
    let value = state.carry.take().unwrap_or_else(|| {
        let (first, second) = normal_pair(s);
        state.carry = Some(state.mean + state.deviation * second);
        state.mean + state.deviation * first
    });
    Ok(Some(value.into()))
}

/// Two numbers of the normal distribution, by the polar method of Box, Muller and Marsaglia.
fn normal_pair(s: &mut Session) -> (f64, f64) {
    let prng = prng(s);
    loop {
        let (a, b) = (2.0 * prng.unit() - 1.0, 2.0 * prng.unit() - 1.0);
        let square = a * a + b * b;
        if square == 0.0 {
            return (0.0, 0.0);
        }
        if square < 1.0 {
            let scale = ((-2.0 * square.ln()) / square).sqrt();
            return (a * scale, b * scale);
        }
    }
}

/// Runs a statement that only reads. `None` when it is not a query or gives no rows.
fn query(s: &mut Session, text: &str) -> SqlResult<Option<SpiResult>> {
    let spi = s.spi();
    let plan = spi.prepare(s, text, &[])?;
    let result = spi.execute(s, &plan, &[], true, 0)?;
    Ok((result.tag == "SELECT" && !result.rows.is_empty()).then_some(result))
}

/// The rows of a query, to be read as texts.
struct Source {
    columns: Vec<Io>,
    rows: Vec<Row>,
}

impl Source {
    fn new(s: &mut Session, result: SpiResult) -> SqlResult<Source> {
        let columns = result.desc.attributes.iter();
        let columns = columns.map(|a| Io::new(s, a.type_oid, IoKind::Output));
        Ok(Source { columns: columns.collect::<SqlResult<_>>()?, rows: result.rows })
    }

    /// The text of a column, counted from 0.
    fn text(&mut self, s: &mut Session, row: usize, column: usize) -> SqlResult<Text> {
        let value = self.rows[row].0.get(column).and_then(Option::as_ref);
        value.map(|value| self.columns[column].write(s, value)).transpose()
    }

    /// The runs of rows with the same text in the first column, which is given.
    fn runs(&mut self, s: &mut Session) -> SqlResult<Vec<(Text, std::ops::Range<usize>)>> {
        let mut runs: Vec<(Text, std::ops::Range<usize>)> = Vec::new();
        for row in 0..self.rows.len() {
            let name = self.text(s, row, 0)?;
            match runs.last_mut() {
                Some((last, run)) if *last == name => run.end = row + 1,
                _ => runs.push((name, row..row + 1)),
            }
        }
        Ok(runs)
    }
}

/// The rows of a result, made from texts that the types of its columns read.
struct Target {
    desc: Rc<TupleDesc>,
    /// None for a column that was dropped.
    columns: Vec<Option<Io>>,
    rows: Vec<Row>,
}

impl Target {
    fn new(s: &mut Session, desc: Rc<TupleDesc>) -> SqlResult<Target> {
        let columns = desc.attributes.iter();
        let columns = columns
            .map(|a| (!a.dropped).then(|| Io::new(s, a.type_oid, IoKind::Input)).transpose());
        let columns = columns.collect::<SqlResult<_>>()?;
        Ok(Target { desc, columns, rows: Vec::new() })
    }

    fn push(&mut self, s: &mut Session, texts: &[Text]) -> SqlResult<()> {
        let columns = self.columns.iter_mut().zip(&self.desc.attributes).zip(texts);
        let values = columns.map(|((io, attribute), text)| match io {
            Some(io) => Ok(io.read(s, text.as_deref(), attribute.type_mod)?),
            None => Ok(None),
        });
        let row = Row(values.collect::<SqlResult<_>>()?);
        self.rows.push(row);
        Ok(())
    }

    /// Gives the rows as the result of the call.
    fn finish(self, c: &mut FnCall<'_>) {
        c.state.set.desc = Some(self.desc);
        c.state.set.rows = Some(self.rows);
    }
}

/// The columns the statement expects.
fn expected(c: &FnCall<'_>) -> SqlResult<Rc<TupleDesc>> {
    c.state.set.desc.clone().ok_or_else(|| {
        SqlError::unsupported("materialize mode required, but it is not allowed in this context")
    })
}

fn wrong_return(function: &str, detail: String) -> SqlError {
    let message = format!("invalid {function} return type");
    SqlError::new(states::DATATYPE_MISMATCH, message).detail(detail)
}

fn wrong_query(what: &str, detail: &str) -> SqlError {
    let message = format!("invalid {what} query");
    SqlError::new(states::INVALID_PARAMETER_VALUE, message).detail(detail)
}

/// The names of the types of two columns, that of the query first, when the second one cannot take the first.
fn unlike(
    s: &mut Session,
    source: &Attribute,
    result: &Attribute,
) -> SqlResult<Option<(String, String)>> {
    let same = source.type_oid == result.type_oid
        && (result.type_mod < 0 || result.type_mod == source.type_mod);
    if same {
        return Ok(None);
    }
    let source = type_name(s, source.type_oid, source.type_mod)?;
    Ok(Some((source, type_name(s, result.type_oid, result.type_mod)?)))
}

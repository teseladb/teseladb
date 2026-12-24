//! Some rows of the tables of another server, for `ANALYZE`.

use std::rc::Rc;

use teseladb_rel_catalog::foreign::{Options, mapping, server, table};
use teseladb_rel_core::foreign_sample::{ForeignSample, KeptStatistics, Sampled};
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::remote::Tuples;
use teseladb_rel_core::{Relation, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_types::sampling::Reservoir;

use super::super::ForeignDb;
use super::super::connection::{Link, connection, cursor_number};
use super::super::deparse::{info_of, rows_of, size_of};
use super::super::options::{self, Sampling};
use super::super::plan::base::FETCH_SIZE;
use super::shape::Shape;
use super::statistics;

/// The first version with `TABLESAMPLE`.
const HAS_SAMPLES: i32 = 90_500;

/// Of the options of a server and of a table, the last word on one.
pub(super) fn chosen<'a>(server: &'a Options, table: &'a Options, name: &str) -> Option<&'a str> {
    let of = |options: &'a Options| options.iter().find(|(n, _)| n == name);
    of(table).or_else(|| of(server)).map(|(_, value)| value.as_str())
}

/// A text of an answer; `None` for a null.
pub(super) fn text(tuples: &Tuples, row: usize, column: usize) -> Option<&str> {
    std::str::from_utf8(tuples.rows.get(row)?.get(column)?.as_deref()?).ok()
}

/// What the catalog there says of a table: its pages, its rows, its kind and whether something inherits from it.
pub(super) struct Told {
    pub pages: u32,
    pub rows: f64,
    pub kind: u8,
    pub has_children: bool,
}

/// `GetAnalyzeInfoForForeignTable` and `fetch_relstats`
pub(super) fn told(s: &mut Session, link: &Link, relation: &Relation) -> SqlResult<Told> {
    let sql = info_of(s, relation)?;
    let tuples = link.rows(s, &sql)?;
    if tuples.rows.len() != 1 || tuples.columns.len() != 4 {
        let message = "unexpected result from deparseAnalyzeInfoSql query";
        return Err(SqlError::internal(message));
    }
    Ok(Told {
        pages: text(&tuples, 0, 0).and_then(|t| t.parse().ok()).unwrap_or(0),
        rows: text(&tuples, 0, 1).and_then(|t| t.parse().ok()).unwrap_or(0.0),
        kind: text(&tuples, 0, 2).and_then(|t| t.bytes().next()).unwrap_or(0),
        has_children: text(&tuples, 0, 3) == Some("t"),
    })
}

/// How the rows are taken, the part of them that is asked for, and how many the table is said to have.
fn way(
    s: &mut Session,
    link: &Link,
    relation: &Relation,
    asked: Option<&str>,
    most: usize,
) -> SqlResult<(Sampling, f64, f64)> {
    let way = asked.and_then(Sampling::of).unwrap_or(Sampling::Auto);
    let has_samples = link.version() >= HAS_SAMPLES;
    if !has_samples && matches!(way, Sampling::System | Sampling::Bernoulli) {
        return Err(SqlError::unsupported("remote server does not support TABLESAMPLE feature"));
    }
    if way == Sampling::Off {
        return Ok((Sampling::Off, 0.0, 0.0));
    }
    let told = told(s, link, relation)?;
    // One that was never looked at does not say how many it has.
    if told.rows <= 0.0 || most as f64 >= told.rows {
        return Ok((Sampling::Off, 0.0, 0.0));
    }
    let can_sample = has_samples
        && matches!(
            told.kind,
            pg_class::RELKIND_RELATION
                | pg_class::RELKIND_MATVIEW
                | pg_class::RELKIND_PARTITIONED_TABLE
        );
    let way = match way {
        Sampling::Auto if can_sample => Sampling::Bernoulli,
        Sampling::Auto => Sampling::Random,
        other => other,
    };
    Ok((way, most as f64 / told.rows, told.rows))
}

pub(super) fn tell(s: &mut Session, text: String) {
    s.notice(SqlError::message(Severity::Info, states::SUCCESSFUL_COMPLETION, text));
}

/// The connection of the owner of a table, whoever asks, with the options of its server and its own.
fn of_owner(s: &mut Session, relation: &Relation) -> SqlResult<(Rc<Link>, Options, Options)> {
    let of = table(s, relation.oid)?;
    let from = server(s, of.server)?;
    let owner = relation.row.oid(pg_class::RELOWNER)?;
    let user = mapping(s, owner, of.server)?;
    Ok((connection(s, &user, false)?, from.options, of.options))
}

impl ForeignSample for ForeignDb {
    /// `AnalyzeForeignTable`
    fn pages(&self, s: &mut Session, relation: &Rc<Relation>) -> SqlResult<Option<u32>> {
        let (link, ..) = of_owner(s, relation)?;
        let sql = size_of(s, relation)?;
        let tuples = link.rows(s, &sql)?;
        if tuples.rows.len() != 1 || tuples.columns.len() != 1 {
            let message = "unexpected result from deparseAnalyzeSizeSql query";
            return Err(SqlError::internal(message));
        }
        Ok(Some(text(&tuples, 0, 0).and_then(|t| t.parse().ok()).unwrap_or(0)))
    }

    /// `AcquireSampleRowsFunc`
    fn sample(
        &self,
        s: &mut Session,
        relation: &Rc<Relation>,
        most: usize,
        tells: bool,
    ) -> SqlResult<Sampled> {
        let (link, server, table) = of_owner(s, relation)?;
        let asked = chosen(&server, &table, "analyze_sampling");
        let (way, part, told) = way(s, &link, relation, asked, most)?;
        let number = cursor_number(s);
        let (sql, retrieved) = rows_of(s, relation, way, part)?;
        let sql = format!("DECLARE c{number} CURSOR FOR {sql}");
        link.command(s, &sql)?;
        let size = match chosen(&server, &table, "fetch_size") {
            Some(size) => options::count(s, size)?.unwrap_or(FETCH_SIZE),
            None => FETCH_SIZE,
        };
        let fetch = format!("FETCH {size} FROM c{number}");
        let mut shape = Shape::of_table(s, relation, &retrieved, None)?;
        let mut reservoir = Reservoir::new(s.env().random(), most);
        let mut rows = Vec::new();
        loop {
            s.check()?;
            // The statement tells more than the `FETCH`.
            let tuples = link.rows_of(s, &fetch, &sql)?;
            for row in &tuples.rows {
                let Some(place) = reservoir.place() else { continue };
                let (row, _) = shape.row(s, row, tuples.columns.len())?;
                match rows.get_mut(place) {
                    Some(old) => *old = row,
                    None => rows.push(row),
                }
            }
            if tuples.rows.len() < usize::try_from(size).unwrap_or(0) {
                break;
            }
        }
        link.command(s, &format!("CLOSE c{number}"))?;
        let total = if way == Sampling::Off { reservoir.seen() } else { told };
        if tells {
            let (name, kept) = (&relation.name, rows.len());
            tell(s, format!("\"{name}\": table contains {total:.0} rows, {kept} rows in sample"));
        }
        Ok(Sampled { rows, total })
    }

    fn statistics(
        &self,
        s: &mut Session,
        relation: &Rc<Relation>,
        columns: &[String],
        tells: bool,
    ) -> SqlResult<Option<KeptStatistics>> {
        statistics::of(s, relation, columns, tells)
    }
}

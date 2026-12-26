//! Translated from commands/analyze.c of the reference (see NOTICE): what is known of the values of a table (FR-011).

mod arrays;
pub mod auto;
pub mod column;
mod elements;
pub mod extended;
pub mod import;
mod lexemes;
mod order;
mod ranges;
pub mod sample;
mod standard;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use teseladb_rel_catalog::lsyscache::{get_attnum, get_namespace_name};
use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_statistic};

use teseladb_rel_core::{
    CacheId, Datum, HashSet, Oid, Relation, Row, Session, Severity, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::typing::describe;

use crate::heap::changes;
use crate::index::class::written;
use crate::maintenance::{Work, report};
use crate::size::pages;
use crate::store::RelStore;
use crate::table::{Index, space_of};
use column::{Column, Method, Stats, Values, apart};
use extended::Entry;
use sample::{
    Sample, Wanted, foreign_pages, import_foreign, take, take_foreign, take_inherited, types,
};
use teseladb_rel_ddl::restricted::as_owner;

/// What `ANALYZE` is asked for.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The columns, or all of them.
    pub columns: Option<Vec<String>>,
    /// `VERBOSE`.
    pub verbose: bool,
    /// Whether it is part of `VACUUM`, which has already complained of what it cannot do.
    pub vacuum: bool,
    /// Whether nobody asked for it, and there is nobody to complain to.
    pub auto: bool,
}

fn warning(text: String) -> SqlError {
    SqlError::message(Severity::Warning, states::WARNING, text)
}

/// `analyze_rel`: works out the statistics of a table, which the caller has locked and can change.
pub fn relation(s: &mut Session, table: Oid, options: &Options) -> SqlResult<()> {
    let rel = s.relation(table)?;
    // Its own statistics are not kept.
    if rel.oid == pg_statistic::STATISTIC_RELATION_ID {
        return Ok(());
    }
    let numbers = options.columns.as_ref().map(|names| numbers(s, &rel, names)).transpose()?;
    match rel.kind {
        pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW => {
            let store = RelStore::of(s)?;
            store.counted(s, |s| analyze(s, &rel, numbers.as_deref(), options, false))?;
        }
        pg_class::RELKIND_PARTITIONED_TABLE => {}
        pg_class::RELKIND_FOREIGN_TABLE => {
            let imported = import_foreign(s, &rel, options)?;
            if !imported && foreign_pages(s, &rel)?.is_none() {
                let text =
                    format!("skipping \"{}\" --- cannot analyze this foreign table", rel.name);
                s.notice(warning(text));
                return Ok(());
            }
            if !imported {
                analyze(s, &rel, numbers.as_deref(), options, false)?;
            }
        }
        _ => {
            if !options.vacuum {
                s.notice(warning(format!(
                    "skipping \"{}\" --- cannot analyze non-tables or special system tables",
                    rel.name
                )));
            }
            return Ok(());
        }
    }
    if rel.row.need(pg_class::RELHASSUBCLASS)?.as_bool()? {
        let store = RelStore::of(s)?;
        store.counted(s, |s| analyze(s, &rel, numbers.as_deref(), options, true))?;
    }
    Ok(())
}

/// `validate_va_cols_list`.
fn numbers(s: &mut Session, rel: &Relation, names: &[String]) -> SqlResult<Vec<i16>> {
    let mut seen: HashSet<i16> = HashSet::default();
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let number = get_attnum(s, rel.oid, name)?;
        if number <= 0 {
            let text = format!("column \"{name}\" of relation \"{}\" does not exist", rel.name);
            return Err(SqlError::new(states::UNDEFINED_COLUMN, text));
        }
        if !seen.insert(number) {
            let text =
                format!("column \"{name}\" of relation \"{}\" appears more than once", rel.name);
            return Err(SqlError::new(states::DUPLICATE_COLUMN, text));
        }
        out.push(number);
    }
    Ok(out)
}

/// `examine_attribute` with `attribute_is_analyzable`: a column of a table, or an expression of an index with its type.
fn examine(
    s: &mut Session,
    rel: &Relation,
    number: i16,
    expression: Option<(Oid, Oid)>,
) -> SqlResult<Option<Column>> {
    let a = rel
        .desc
        .attribute(number)
        .ok_or_else(|| SqlError::internal(format!("{} has no column {number}", rel.name)))?;
    if a.dropped || a.generated == pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL {
        return Ok(None);
    }
    let row = s.need(CacheId::Attnum, &[rel.oid.into(), number.into()])?;
    let target = row.get(pg_attribute::ATTSTATTARGET).map_or(Ok(-1), Datum::as_i16)?;
    if target == 0 {
        return Ok(None);
    }
    let of = expression.unwrap_or((a.type_oid, a.collation));
    Column::new(s, number, of, target.into())
}

/// An index with its expressions to work out the statistics of.
struct Expressions {
    index: Rc<Index>,
    columns: Vec<Column>,
    /// Which part of the rows it has.
    fraction: f64,
}

fn expressions(
    s: &mut Session,
    index: &Rc<Index>,
    only_some_columns: bool,
) -> SqlResult<Expressions> {
    let mut columns = Vec::new();
    if !only_some_columns {
        let mut left = index.expressions.iter();
        for (i, column) in index.info.columns.iter().enumerate() {
            if *column != 0 {
                continue;
            }
            let expression = left
                .next()
                .ok_or_else(|| SqlError::internal("too few entries in indexprs list"))?;
            // The column of the index can have the type its class keeps.
            let typed = describe(s, expression)?;
            let own = index.info.collations.get(i).copied().filter(|c| c.is_valid());
            let of = (typed.oid, own.unwrap_or(typed.collation));
            if let Some(mut column) = examine(s, &index.rel, i as i16 + 1, Some(of))? {
                column.packed = false;
                columns.push(column);
            }
        }
    }
    Ok(Expressions { index: index.clone(), columns, fraction: 1.0 })
}

/// `do_analyze_rel`: the statistics of a table, or those of it and of the ones that inherit from it.
fn analyze(
    s: &mut Session,
    rel: &Rc<Relation>,
    numbers: Option<&[i16]>,
    options: &Options,
    inherited: bool,
) -> SqlResult<()> {
    if options.verbose {
        let schema = get_namespace_name(s, rel.namespace)?.unwrap_or_default();
        let tree = if inherited { " inheritance tree" } else { "" };
        let text = format!("analyzing \"{schema}.{}\"{tree}", rel.name);
        s.notice(SqlError::message(Severity::Info, states::SUCCESSFUL_COMPLETION, text));
    }
    let owner = rel.row.oid(pg_class::RELOWNER)?;
    as_owner(s, owner, |s| analyze_as_owner(s, rel, numbers, options, inherited))
}

fn analyze_as_owner(
    s: &mut Session,
    rel: &Rc<Relation>,
    numbers: Option<&[i16]>,
    options: &Options,
    inherited: bool,
) -> SqlResult<()> {
    let all: Vec<i16>;
    let numbers_or_all = match numbers {
        Some(numbers) => numbers,
        None => {
            all = (1i16..).take(rel.desc.attributes.len()).collect();
            &all
        }
    };
    let mut columns = Vec::new();
    for number in numbers_or_all {
        columns.extend(examine(s, rel, *number, None)?);
    }
    let mut indexes = Vec::new();
    let is_stored =
        !matches!(rel.kind, pg_class::RELKIND_PARTITIONED_TABLE | pg_class::RELKIND_FOREIGN_TABLE);
    if !inherited && is_stored {
        let table = RelStore::of(s)?.reader(s, rel, None)?.table;
        for index in &table.indexes {
            indexes.push(expressions(s, index, numbers.is_some())?);
        }
    }
    // The least is what the algorithm that chooses the rows needs.
    let targets = columns.iter().chain(indexes.iter().flat_map(|i| &i.columns));
    let least = targets.map(Column::least_rows).max().unwrap_or(0).max(100);
    let entries = extended::entries(s, rel, &columns)?;
    let least = entries.iter().map(Entry::least_rows).fold(least, i32::max);
    let mut wanted = Wanted::new(rel.desc.attributes.len());
    for on in &indexes {
        if !on.columns.is_empty() {
            on.index.expressions.iter().for_each(|e| wanted.used_by(e));
        }
        on.index.predicate.iter().for_each(|e| wanted.used_by(e));
    }
    for column in &columns {
        let i = column.number as usize - 1;
        wanted.read[i] = true;
        wanted.whole[i] |= matches!(column.method, Method::Range | Method::Lexemes);
    }
    entries.iter().for_each(|entry| entry.wants(&mut wanted));
    let changed = if inherited || !is_stored {
        None
    } else {
        let space = space_of(s, rel)?;
        let source = RelStore::of(s)?.source;
        Some((space, changes(&source.kv(s)?, space)?))
    };
    let sample = if inherited {
        take_inherited(s, rel, least as usize, &wanted, options.verbose)?
    } else if rel.kind == pg_class::RELKIND_FOREIGN_TABLE {
        let (rows, total) = take_foreign(s, rel, least as usize, options.verbose)?;
        Some(Sample { rows, apart: apart(), total, types: types(rel) })
    } else {
        let apart = apart();
        let (rows, total) = take(s, rel, least as usize, &wanted, &apart)?;
        Some(Sample { rows, apart, total, types: types(rel) })
    };
    let sample = if let Some(sample) = sample {
        sample
    } else {
        if options.verbose {
            let schema = get_namespace_name(s, rel.namespace)?.unwrap_or_default();
            let text = format!(
                "skipping analyze of \"{schema}.{}\" inheritance tree --- this inheritance tree contains no child tables",
                rel.name
            );
            s.notice(SqlError::message(Severity::Info, states::SUCCESSFUL_COMPLETION, text));
        }
        // A table with partitions that lost them all has no rows.
        Sample { rows: Vec::new(), apart: apart(), total: 0.0, types: types(rel) }
    };
    if !sample.rows.is_empty() {
        // All of them are worked out before any is written: what is known of the types and their operators is worked out
        // again after a change of a catalog.
        let mut found = Vec::new();
        for column in &columns {
            let values: Vec<_> =
                sample.rows.iter().map(|row| row.get(column.number).cloned()).collect();
            let values = Values { values: &values, apart: &sample.apart, total: sample.total };
            if let Some(mut stats) = column.compute(s, &values)? {
                if let Some(distinct) = given_distinct(s, rel, column.number, inherited)? {
                    stats.distinct = distinct as f32;
                }
                found.push((rel.oid, column.number, stats));
            }
        }
        for index in &mut indexes {
            found.extend(of_expressions(s, index, &sample)?);
        }
        for (relation, number, stats) in &found {
            write(s, *relation, *number, inherited, stats)?;
        }
        extended::build(s, rel, &entries, &sample, (inherited, options))?;
    }
    if let Some((space, changed)) = changed.filter(|_| numbers.is_none()) {
        let source = RelStore::of(s)?.source;
        auto::note(&source.kv(s)?, source.at(s)?, space, changed)?;
    }
    s.txn().command_counter_increment(s)?;
    if !inherited {
        let mut sizes = vec![(rel.oid, sample.total, Some(!rel.indexes.is_empty()))];
        for index in &indexes {
            sizes.push((index.index.oid, (index.fraction * sample.total).ceil(), None));
        }
        // One whose entries are the rows of the table is not among them, and has them all.
        let is_apart = |oid: &&Oid| !indexes.iter().any(|on| on.index.oid == **oid);
        if is_stored {
            sizes.extend(rel.indexes.iter().filter(is_apart).map(|i| (*i, sample.total, None)));
        }
        update_relations(s, &sizes)?;
    } else if rel.kind == pg_class::RELKIND_PARTITIONED_TABLE {
        update_relations(s, &[(rel.oid, sample.total, Some(!rel.indexes.is_empty()))])?;
    } else {
        return Ok(());
    }
    // Who is told reads how many rows there are.
    s.txn().command_counter_increment(s)?;
    report(s, rel.oid, Work::Analyze { auto: options.auto });
    Ok(())
}

/// The number of different values its owner gave to a column.
fn given_distinct(
    s: &mut Session,
    rel: &Relation,
    number: i16,
    inherited: bool,
) -> SqlResult<Option<f64>> {
    let row = s.need(CacheId::Attnum, &[rel.oid.into(), number.into()])?;
    let name = if inherited { "n_distinct_inherited" } else { "n_distinct" };
    let given = written(row.get(pg_attribute::ATTOPTIONS))?;
    let given = given.iter().find(|(option, _)| option == name);
    Ok(given.and_then(|(_, value)| value.parse().ok()).filter(|value| *value != 0.0))
}

/// `compute_index_stats`: those of the expressions of an index in the rows it has.
fn of_expressions(
    s: &mut Session,
    on: &mut Expressions,
    sample: &Sample,
) -> SqlResult<Vec<(Oid, i16, Stats)>> {
    let index = on.index.clone();
    if on.columns.is_empty() && index.predicate.is_empty() {
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    let mut count = 0usize;
    for row in &sample.rows {
        s.check()?;
        if !index.takes(s, row)? {
            continue;
        }
        count += 1;
        if !on.columns.is_empty() {
            rows.push(Row(index.values(s, row, index.info.columns.len())?));
        }
    }
    on.fraction = count as f64 / sample.rows.len() as f64;
    let total = (on.fraction * sample.total).ceil();
    let mut found = Vec::with_capacity(on.columns.len());
    for column in &on.columns {
        let values: Vec<_> = rows.iter().map(|row| row.get(column.number).cloned()).collect();
        let values = Values { values: &values, apart: &sample.apart, total };
        if let Some(stats) = column.compute(s, &values)? {
            found.push((index.oid, column.number, stats));
        }
    }
    Ok(found)
}

/// `update_attstats`: leaves the statistics of a column in `pg_statistic`.
fn write(
    s: &mut Session,
    relation: Oid,
    number: i16,
    inherited: bool,
    stats: &Stats,
) -> SqlResult<()> {
    let row = stats.row(relation, number, inherited)?;
    let key = [relation.into(), number.into(), inherited.into()];
    let there = s.lookup(CacheId::Statrelattinh, &key)?.is_some();
    let catalog = s.catalog();
    if there {
        catalog.update(s, pg_statistic::STATISTIC_RELATION_ID, row)
    } else {
        catalog.insert(s, pg_statistic::STATISTIC_RELATION_ID, row)
    }
}

/// A relation, how many rows it has and, for a table, whether it has indexes.
pub type Size = (Oid, f64, Option<bool>);

/// `vac_update_relstats`: how large some relations are now, in their rows of `pg_class`. Every row they have can be seen by
/// all: there are no versions of them. All are measured before any of them is written, because what is kept of the
/// catalogs is read again after that.
pub fn update_relations(s: &mut Session, sizes: &[Size]) -> SqlResult<()> {
    let mut measured = Vec::with_capacity(sizes.len());
    for (relation, rows, has_index) in sizes {
        let rel = s.relation(*relation)?;
        let is_table = matches!(rel.kind, pg_class::RELKIND_RELATION | pg_class::RELKIND_MATVIEW);
        let count = if is_table || rel.kind == pg_class::RELKIND_INDEX {
            let source = RelStore::of(s)?.source;
            i32::try_from(pages(&source, s, &rel)?).unwrap_or(i32::MAX)
        } else if rel.kind == pg_class::RELKIND_FOREIGN_TABLE {
            let count = foreign_pages(s, &rel)?.unwrap_or(0);
            i32::try_from(count).unwrap_or(i32::MAX)
        } else {
            // As the reference says that there is nothing in it.
            -1
        };
        measured.push((*relation, *rows as f32, count, is_table, *has_index == Some(false)));
    }
    let catalog = s.catalog();
    for (relation, rows, count, is_table, no_index) in measured {
        let change = |row: &Row| {
            let mut new = row
                .with(pg_class::RELTUPLES, Some(rows.into()))
                .with(pg_class::RELPAGES, Some(count.into()));
            if is_table {
                new = new
                    .with(pg_class::RELALLVISIBLE, Some(count.into()))
                    .with(pg_class::RELALLFROZEN, Some(count.into()));
            }
            if no_index {
                new = new.with(pg_class::RELHASINDEX, Some(false.into()));
            }
            Ok((new != *row).then_some(new))
        };
        let filter = [(pg_class::OID, relation.into())];
        catalog.update_in_place(s, pg_class::RELATION_RELATION_ID, &filter, &change)?;
    }
    Ok(())
}

//! Translated from statistics/extended_stats.c of the reference (see NOTICE): the statistics of `CREATE STATISTICS`, of
//! several columns together and of expressions.

pub mod data;
pub mod dependencies;
pub mod mcv;
pub mod ndistinct;
#[cfg(test)]
mod tests;
pub mod text;

use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::CHAROID;
use teseladb_rel_core::ids::{
    pg_attrdef, pg_attribute, pg_class, pg_statistic, pg_statistic_ext as ext,
    pg_statistic_ext_data as made,
};
use teseladb_rel_core::record::form;
use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::{
    CacheId, Datum, HashMap, Oid, Relation, Row, Session, Severity, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{CollateExpr, Flow, Node, VisitorMut};

use super::Options;
use super::column::{Column, Values};
use super::sample::{Sample, Wanted};
use crate::table::{nodes, prepared};
use data::{Data, Dimension};

/// How a row is inside an array.
const ROW: ElementLayout = ElementLayout { length: -1, align: 8, storage: Storage::Bytes };

/// Some statistics to make.
#[derive(Clone, Debug)]
pub struct Entry {
    oid: Oid,
    schema: String,
    name: String,
    columns: Vec<i16>,
    kinds: Vec<u8>,
    expressions: Vec<Node>,
    /// How much detail they have; `None` when a column of theirs is not looked at.
    target: Option<i32>,
}

/// Puts the expression of a column that is worked out when it is read in the place of the column.
struct Expand(HashMap<i16, Node>);

impl VisitorMut for Expand {
    fn node(&mut self, node: &mut Node) -> Flow {
        if let Node::Var(var) = node {
            if let Some(expression) = self.0.get(&var.varattno) {
                *node = expression.clone();
            }
            return Flow::Continue(());
        }
        node.visit_children_mut(self)
    }
}

/// `expand_generated_columns_in_expr`.
fn expand(s: &mut Session, rel: &Relation, expressions: &mut [Node]) -> SqlResult<()> {
    let mut generated = HashMap::default();
    for (number, a) in (1i16..).zip(&rel.desc.attributes) {
        if a.dropped || a.generated != pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL {
            continue;
        }
        let keys = [(pg_attrdef::ADRELID, rel.oid.into()), (pg_attrdef::ADNUM, number.into())];
        let catalog = s.catalog();
        let rows = catalog.scan(s, pg_attrdef::ATTR_DEFAULT_RELATION_ID, &keys)?;
        let found = rows.first().map(|row| nodes(row, pg_attrdef::ADBIN)).transpose()?;
        let mut expression = found.and_then(|nodes| nodes.into_iter().next()).ok_or_else(|| {
            let text = format!(
                "no generation expression found for column number {} of table \"{}\"",
                number, rel.name
            );
            SqlError::internal(text)
        })?;
        if a.collation.is_valid() && describe(s, &expression)?.collation != a.collation {
            expression = Node::CollateExpr(Box::new(CollateExpr {
                arg: Some(expression),
                coll_oid: a.collation,
                location: -1,
            }));
        }
        generated.insert(number, expression);
    }
    if !generated.is_empty() {
        let mut expand = Expand(generated);
        for expression in expressions {
            // It never stops before the end.
            let _ = expand.node(expression);
        }
    }
    Ok(())
}

/// `fetch_statentries_for_relation`: the statistics of a table, with what they need of the columns looked at.
pub fn entries(s: &mut Session, rel: &Relation, columns: &[Column]) -> SqlResult<Vec<Entry>> {
    if columns.is_empty() {
        return Ok(Vec::new());
    }
    let catalog = s.catalog();
    let keys = [(ext::STXRELID, rel.oid.into())];
    let rows = catalog.scan(s, ext::STATISTIC_EXT_RELATION_ID, &keys)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let int2 = ElementLayout::builtin(teseladb_rel_core::ids::pg_type::INT2OID);
        let char = ElementLayout::builtin(CHAROID);
        let layouts = int2.zip(char).ok_or_else(|| SqlError::internal("a type has no layout"))?;
        let mut numbers = Vec::new();
        for number in Array::from_datum(row.need(ext::STXKEYS)?, layouts.0)?.values {
            numbers.push(number.map_or(Ok(0), |n| n.as_i16())?);
        }
        numbers.sort_unstable();
        let kinds = Array::from_datum(row.need(ext::STXKIND)?, layouts.1)?;
        let bad = || SqlError::internal("stxkind is not a 1-D char array");
        if kinds.lengths.len() != 1 || kinds.element != CHAROID {
            return Err(bad());
        }
        let kinds: SqlResult<Vec<u8>> =
            kinds.values.iter().map(|kind| kind.as_ref().ok_or_else(bad)?.as_char()).collect();
        let mut expressions = nodes(&row, ext::STXEXPRS)?;
        expand(s, rel, &mut expressions)?;
        let schema = row.oid(ext::STXNAMESPACE)?;
        let mut entry = Entry {
            oid: row.oid(ext::OID)?,
            schema: get_namespace_name(s, schema)?.unwrap_or_default(),
            name: row.need(ext::STXNAME)?.as_str()?.to_owned(),
            columns: numbers,
            kinds: kinds?,
            expressions,
            target: None,
        };
        let given = row.get(ext::STXSTATTARGET).map(Datum::as_i16).transpose()?;
        entry.target = target(s, &entry, columns, given)?;
        out.push(entry);
    }
    Ok(out)
}

/// `statext_compute_stattarget`: the target of the statistics, or the largest of their columns.
fn target(
    s: &mut Session,
    entry: &Entry,
    columns: &[Column],
    given: Option<i16>,
) -> SqlResult<Option<i32>> {
    let mut largest = -1;
    for number in &entry.columns {
        let Some(column) = columns.iter().find(|c| c.number == *number) else { return Ok(None) };
        largest = largest.max(column.target);
    }
    for expression in &entry.expressions {
        if examine(s, expression, -1)?.is_none() {
            return Ok(None);
        }
    }
    if let Some(given) = given.filter(|given| *given >= 0) {
        return Ok(Some(given.into()));
    }
    if largest < 0 {
        largest = s.guc.int("default_statistics_target", 100) as i32;
    }
    Ok(Some(largest))
}

/// `examine_expression`.
fn examine(s: &mut Session, expression: &Node, target: i32) -> SqlResult<Option<Column>> {
    let typed = describe(s, expression)?;
    let column = Column::new(s, 0, (typed.oid, typed.collation), target)?;
    Ok(column.map(|column| Column { packed: false, ..column }))
}

impl Entry {
    /// How many rows it needs (`ComputeExtStatisticsRows`).
    pub fn least_rows(&self) -> i32 {
        300 * self.target.unwrap_or(0)
    }

    /// Which columns it needs whole.
    pub fn wants(&self, wanted: &mut Wanted) {
        if self.target.is_none_or(|target| target == 0) {
            return;
        }
        self.columns.iter().for_each(|number| wanted.whole_column(*number));
        self.expressions.iter().for_each(|e| wanted.used_by(e));
    }
}

/// `BuildRelationExtStatistics`: makes the statistics with the rows chosen.
pub fn build(
    s: &mut Session,
    rel: &Relation,
    entries: &[Entry],
    sample: &Sample,
    (inherited, options): (bool, &Options),
) -> SqlResult<()> {
    for entry in entries {
        s.check()?;
        match entry.target {
            Some(0) => {}
            Some(target) => make(s, entry, sample, (inherited, target))?,
            None if options.auto => {}
            None => {
                let schema = get_namespace_name(s, rel.namespace)?.unwrap_or_default();
                let text = format!(
                    "statistics object \"{}.{}\" could not be computed for relation \"{schema}.{}\"",
                    entry.schema, entry.name, rel.name
                );
                let code = states::INVALID_OBJECT_DEFINITION;
                let warning = SqlError::message(Severity::Warning, code, text);
                s.notice(warning.schema(schema).table(&*rel.name));
            }
        }
    }
    Ok(())
}

fn make(
    s: &mut Session,
    entry: &Entry,
    sample: &Sample,
    (inherited, target): (bool, i32),
) -> SqlResult<()> {
    let evaluate = s.slot::<Pipeline>().evaluate;
    let mut computed = Vec::with_capacity(entry.expressions.len());
    for expression in prepared(s, entry.expressions.clone())? {
        let mut values = Vec::with_capacity(sample.rows.len());
        for row in &sample.rows {
            s.check()?;
            values.push(evaluate(s, &expression, row)?);
        }
        computed.push(values);
    }
    let mut row = Row(vec![None; made::NATTS_PG_STATISTIC_EXT_DATA as usize])
        .with(made::STXOID, Some(entry.oid.into()))
        .with(made::STXDINHERIT, Some(inherited.into()));
    if entry.kinds.contains(&ext::STATS_EXT_EXPRESSIONS) {
        if entry.expressions.is_empty() {
            let text = "requested expression stats, but there are no expressions";
            return Err(SqlError::internal(text));
        }
        let of = of_expressions(s, entry, &computed, (sample, target))?;
        row = row.with(made::STXDEXPR, Some(of));
    }
    // The statistics of one expression are only those of its own, and its type may have no order.
    if entry.kinds.iter().any(|kind| *kind != ext::STATS_EXT_EXPRESSIONS) {
        let data = data(s, entry, sample, computed)?;
        for kind in &entry.kinds {
            let (column, value) = match *kind {
                ext::STATS_EXT_NDISTINCT => {
                    let made = ndistinct::build(&data, sample.total);
                    (made::STXDNDISTINCT, Some(made.to_datum()))
                }
                ext::STATS_EXT_DEPENDENCIES => {
                    let made = dependencies::build(&data);
                    (made::STXDDEPENDENCIES, made.map(|made| made.to_datum()))
                }
                ext::STATS_EXT_MCV => {
                    let made = mcv::build(&data, sample.total, target as usize);
                    let collations: Vec<Oid> =
                        data.dimensions.iter().map(|d| d.collation).collect();
                    let made = made.map(|made| mcv::to_datum(&made, s, &collations)).transpose()?;
                    (made::STXDMCV, made)
                }
                _ => continue,
            };
            row = row.with(column, value);
        }
    }
    store(s, row)
}

/// `make_build_data`.
fn data(
    s: &mut Session,
    entry: &Entry,
    sample: &Sample,
    computed: Vec<Vec<Option<Datum>>>,
) -> SqlResult<Data> {
    let mut dimensions = Vec::with_capacity(entry.columns.len() + computed.len());
    let catalog_of = |number: &i16| sample.rows.iter().map(|r| r.get(*number).cloned()).collect();
    for number in &entry.columns {
        let of = sample.types.get(*number as usize - 1).copied().unwrap_or_default();
        dimensions.push(Dimension::new(s, *number, of, catalog_of(number))?);
    }
    for (i, (expression, values)) in entry.expressions.iter().zip(computed).enumerate() {
        let typed = describe(s, expression)?;
        let of = (typed.oid, typed.collation);
        dimensions.push(Dimension::new(s, -1 - i as i16, of, values)?);
    }
    Ok(Data { dimensions, rows: sample.rows.len() })
}

/// `compute_expr_stats` and `serialize_expr_stats`: a row of `pg_statistic` for each expression, in an array.
fn of_expressions(
    s: &mut Session,
    entry: &Entry,
    computed: &[Vec<Option<Datum>>],
    (sample, target): (&Sample, i32),
) -> SqlResult<Datum> {
    let mut rows = Vec::with_capacity(computed.len());
    for (expression, values) in entry.expressions.iter().zip(computed) {
        let stats = match examine(s, expression, target)? {
            Some(column) => {
                let total = values.len() as f64;
                column.compute(s, &Values { values, apart: &sample.apart, total })?
            }
            None => None,
        };
        rows.push(stats.map(|stats| stats.row(Oid::INVALID, 0, false)).transpose()?);
    }
    rows_of_statistics(s, rows)
}

/// An array of rows of `pg_statistic`.
pub fn rows_of_statistics(s: &mut Session, rows: Vec<Option<Row>>) -> SqlResult<Datum> {
    let statistics = s.relation(pg_statistic::STATISTIC_RELATION_ID)?;
    let mut formed = Vec::with_capacity(rows.len());
    for row in rows {
        formed.push(row.map(|row| form(s, &statistics.desc, row)).transpose()?);
    }
    let type_oid = statistics.row.oid(pg_class::RELTYPE)?;
    if !type_oid.is_valid() {
        let text = "relation \"pg_statistic\" does not have a composite type";
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    Array::vector(type_oid, formed).to_datum(ROW)
}

/// `statext_store`.
pub fn store(s: &mut Session, row: Row) -> SqlResult<()> {
    let key = [row.need(made::STXOID)?.clone(), row.need(made::STXDINHERIT)?.clone()];
    let there = s.lookup(CacheId::Statextdatastxoid, &key)?.is_some();
    let catalog = s.catalog();
    if there {
        catalog.update(s, made::STATISTIC_EXT_DATA_RELATION_ID, row)
    } else {
        catalog.insert(s, made::STATISTIC_EXT_DATA_RELATION_ID, row)
    }
}

//! Translated from the estimate of GIN in utils/adt/selfuncs.c of the reference (see NOTICE): what a scan costs by the
//! elements its conditions look for.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::index_support::{GinQuery, GinSearchMode, PLACEHOLDER, call};
use teseladb_rel_core::{CacheId, Datum, Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{Node, OpExpr, ScalarArrayOpExpr};

use super::clausesel::{Within, index_selectivity};
use super::cost::{IndexCost, cpu_index_tuple_cost, index_pages_fetched, page_costs};
use super::index_cost::{PAGE_CPU, Scanned, operands_cost};
use crate::info::rel::IndexOptInfo;
use crate::info::{Planner, RootId};
use crate::util::const_fold::estimate_expression_value;
use crate::util::cost::{cpu_operator_cost, estimate_array_length};
use crate::util::opfamily::strategy_in;
use crate::util::typcache::opfamily_proc;

/// `GIN_EXTRACTQUERY_PROC`.
const EXTRACT_QUERY: i16 = 3;

/// `GinQualCounts`: the elements the conditions look for.
#[derive(Clone, Default)]
struct Counts {
    /// The columns every row of which is read, and those that look for some element.
    full: Vec<bool>,
    normal: Vec<bool>,
    partial: f64,
    exact: f64,
    search: f64,
    /// How many times the index is looked at, for the lists of values.
    scans: f64,
}

impl Counts {
    fn new(columns: usize) -> Counts {
        let none = vec![false; columns];
        Counts { full: none.clone(), normal: none, scans: 1.0, ..Counts::default() }
    }

    fn one_more(&mut self) {
        self.exact += 1.0;
        self.search += 1.0;
    }

    /// `gincost_pattern`: asks the class for the elements of a value. It gives whether some row can have them.
    fn pattern(
        &mut self,
        p: &mut Planner<'_>,
        index: &IndexOptInfo,
        column: usize,
        (op, query): (Oid, &Datum),
    ) -> SqlResult<bool> {
        let (family, of) = (index.opfamily[column], index.opcintype[column]);
        let strategy = strategy_in(p.s, op, family)?;
        let extract = opfamily_proc(p.s, family, of, of, EXTRACT_QUERY)?;
        if !extract.is_valid() {
            let row = p.s.need(CacheId::Reloid, &[index.indexoid.into()])?;
            return Err(SqlError::internal(format!(
                "missing support function {EXTRACT_QUERY} for attribute {} of index \"{}\"",
                column + 1,
                row.str(pg_class::RELNAME)?
            )));
        }
        let given = index.indexcollations[column];
        let collation = if given.is_valid() { given } else { DEFAULT_COLLATION_OID };
        let mut args = vec![Some(PLACEHOLDER); 7];
        (args[0], args[2]) = (Some(query.clone()), Some(strategy.into()));
        let (_, found) = call(p.s, extract, collation, &args, &None, GinQuery::default())?;
        if found.keys.is_empty() && found.search_mode == GinSearchMode::Default {
            return Ok(false);
        }
        for at in 0..found.keys.len() {
            // It is not known how many elements a part of one is.
            const OF_A_PART: f64 = 100.0;
            if found.partial.get(at).copied().unwrap_or(false) {
                self.partial += OF_A_PART;
            } else {
                self.exact += 1.0;
            }
            self.search += 1.0;
        }
        match found.search_mode {
            GinSearchMode::Default => self.normal[column] = true,
            GinSearchMode::IncludeEmpty => {
                self.normal[column] = true;
                self.one_more();
            }
            GinSearchMode::All => self.full[column] = true,
        }
        Ok(true)
    }

    /// `gincost_opexpr`.
    fn operator(
        &mut self,
        p: &mut Planner<'_>,
        index: &IndexOptInfo,
        column: usize,
        op: &OpExpr,
    ) -> SqlResult<bool> {
        let Node::Const(value) = operand(p, op.args.get(1))? else {
            self.one_more();
            return Ok(true);
        };
        let Some(value) = &value.constvalue else { return Ok(false) };
        self.pattern(p, index, column, (op.opno, value))
    }

    /// `gincost_scalararrayopexpr`: what a value of the list looks for, by the mean of those that some row can have.
    fn list(
        &mut self,
        p: &mut Planner<'_>,
        root: RootId,
        (index, entries): (&IndexOptInfo, f64),
        column: usize,
        op: &ScalarArrayOpExpr,
    ) -> SqlResult<bool> {
        let list = operand(p, op.args.get(1))?;
        let Node::Const(value) = &list else {
            self.one_more();
            self.scans *= estimate_array_length(p.s, Some(&mut p.st.view(root)), &list)?;
            return Ok(true);
        };
        let Some(datum) = &value.constvalue else { return Ok(false) };
        let element = p.s.type_info(value.consttype)?.element;
        let layout = p.s.type_info(element)?.layout;
        let (mut all, mut possible) = (Counts::default(), 0.0);
        for value in Array::from_datum(datum, layout)?.values.iter().flatten() {
            let mut one = Counts::new(index.nkeycolumns);
            if !one.pattern(p, index, column, (op.opno, value))? {
                continue;
            }
            possible += 1.0;
            if one.full[column] && !one.normal[column] {
                (one.partial, one.exact, one.search) = (0.0, entries, entries);
            }
            all.partial += one.partial;
            all.exact += one.exact;
            all.search += one.search;
        }
        if possible == 0.0 {
            return Ok(false);
        }
        self.partial += all.partial / possible;
        self.exact += all.exact / possible;
        self.search += all.search / possible;
        self.scans *= possible;
        Ok(true)
    }
}

/// The value an operator looks for, as far as it can be guessed.
fn operand(p: &mut Planner<'_>, node: Option<&Node>) -> SqlResult<Node> {
    let node = estimate_expression_value(
        p.s,
        p.st.glob.bound_params.as_ref(),
        node.cloned().unwrap_or_default(),
    )?;
    Ok(match node {
        Node::RelabelType(e) => e.arg.unwrap_or_default(),
        node => node,
    })
}

/// The elements of all the conditions; `None` when no row can meet one of them.
fn count_all(
    p: &mut Planner<'_>,
    root: RootId,
    of: &Scanned<'_>,
    entries: f64,
) -> SqlResult<Option<Counts>> {
    let mut counts = Counts::new(of.index.nkeycolumns);
    let mut possible = true;
    for clause in of.clauses {
        for qual in &clause.indexquals {
            let column = clause.indexcol;
            possible = match p.st[*qual].clause.clone() {
                Node::OpExpr(op) => counts.operator(p, of.index, column, &op)?,
                Node::ScalarArrayOpExpr(op) => {
                    counts.list(p, root, (of.index, entries), column, &op)?
                }
                other => {
                    let message = format!("unsupported GIN indexqual type: {}", other.tag());
                    return Err(SqlError::internal(message));
                }
            };
            if !possible {
                break;
            }
        }
    }
    // As in the reference, a condition that nothing meets only counts when it is the last one.
    Ok(possible.then_some(counts))
}

/// `gincostestimate`. An index has no pages of entries and of rows apart, so they are guessed from its size, as the reference
/// does with one that has no numbers of its own.
pub(super) fn gin_cost(
    p: &mut Planner<'_>,
    root: RootId,
    of: &Scanned<'_>,
) -> SqlResult<IndexCost> {
    /// The rows a page of the reference has if they are as large as they can be.
    const ROWS_PER_PAGE: f64 = 2730.0;
    let index = of.index;
    let pages = index.pages.max(10.0);
    let entry_pages = (pages * 0.90).floor();
    let data_pages = pages - entry_pages;
    let entries = (entry_pages * 100.0).floor().max(1.0);
    let quals = of.quals();
    let within = Within { var_relid: p.st[of.rel].relid, ..Within::SCAN };
    let selectivity = index_selectivity(p, root, &index.indpred, &quals, within)?;
    let Some(mut counts) = count_all(p, root, of, entries)? else {
        return Ok(IndexCost {
            startup: 0.0,
            total: 0.0,
            selectivity: 0.0,
            correlation: 0.0,
            pages: 0.0,
        });
    };
    let whole = counts.full.iter().zip(&counts.normal).any(|(full, normal)| *full && !normal);
    if whole || quals.is_empty() {
        (counts.partial, counts.exact, counts.search) = (0.0, entries, entries);
    }
    let (page_cost, _) = page_costs(p, index.reltablespace)?;
    let operator = cpu_operator_cost(p.s);
    let page_cpu = PAGE_CPU * operator;
    let times = of.loop_count * counts.scans;
    let again = times > 1.0;
    let fetched = |p: &mut Planner<'_>, read: f64, pages: f64| {
        if !again {
            return read;
        }
        index_pages_fetched(p, root, read * times, pages, pages) / of.loop_count
    };
    // First the elements are looked for, and the rows of those that are only a part.
    let share = (counts.partial / entries).min(1.0);
    let entries_read = (counts.search * entry_pages.powf(0.15).round_ties_even()).ceil()
        + (entry_pages * share).ceil();
    let data_read = (data_pages * share).ceil();
    let (mut startup, mut total) = (0.0, 0.0);
    if entries > 1.0 {
        let descent = (entries.ln() / 2f64.ln()).ceil() * operator;
        startup += descent * counts.search;
        total += counts.scans * descent * counts.search;
    }
    startup += entries_read * page_cpu;
    total += entries_read * counts.scans * page_cpu;
    startup += page_cpu * data_read;
    total += data_read * (counts.scans - 1.0) * page_cpu;
    let before = fetched(p, entries_read, entry_pages) + fetched(p, data_read, data_pages);
    startup += before * page_cost;
    // Then the rows of the others.
    let by_part = (selectivity * (index.tuples / ROWS_PER_PAGE)).ceil();
    let data_read = (data_pages * counts.exact / entries).ceil().max(by_part);
    startup += page_cpu * counts.search;
    total += data_read * counts.scans * page_cpu;
    let data_read = fetched(p, data_read, data_pages);
    total += startup + data_read * page_cost;
    let operands = operands_cost(p, root, &quals)?;
    startup += operands;
    total += operands;
    total += counts.search * counts.scans * (operator * quals.len() as f64);
    total += index.tuples * selectivity * cpu_index_tuple_cost(p.s);
    Ok(IndexCost { startup, total, selectivity, correlation: 0.0, pages: data_read })
}

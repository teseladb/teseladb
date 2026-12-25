//! Translated from the estimate of a B-tree in utils/adt/selfuncs.c of the reference (see NOTICE): what a scan of an index
//! costs, by its conditions, and what is common to every method.

use teseladb_rel_core::ids::pg_statistic;
use teseladb_rel_core::{CacheId, Datum, Oid, Row, SqlError, SqlResult};
use teseladb_rel_nodes::{Node, NullTestType};

use super::clausesel::{Within, index_selectivity};
use super::cost::{IndexCost, cpu_index_tuple_cost, index_pages_fetched, page_costs};
use crate::info::path::IndexClause;
use crate::info::rel::IndexOptInfo;
use crate::info::{Planner, RelId, RinfoId, RootId};
use crate::selfuncs::scalar::DEFAULT_RANGE_INEQ_SEL;
use crate::selfuncs::variable::{VariableStats, num_distinct};
use crate::stats::slot::{SLOT_NUMBERS, stats_slot};
use crate::util::cost::{cost_qual_eval, cpu_operator_cost, estimate_array_length};
use crate::util::opfamily::{EQUAL, LESS, strategy_in};
use crate::util::typcache::opfamily_member;

/// `DEFAULT_PAGE_CPU_MULTIPLIER`: the operators a page of an index costs.
pub(super) const PAGE_CPU: f64 = 50.0;

/// `index_other_operands_eval_cost`: what the values the keys are compared with cost, once.
pub(super) fn operands_cost(
    p: &mut Planner<'_>,
    root: RootId,
    quals: &[RinfoId],
) -> SqlResult<f64> {
    let mut total = 0.0;
    for qual in quals {
        let operand = match &p.st[*qual].clause {
            Node::OpExpr(e) => e.args.get(1).cloned(),
            Node::ScalarArrayOpExpr(e) => e.args.get(1).cloned(),
            Node::RowCompareExpr(e) => Some(Node::List(e.rargs.clone())),
            Node::NullTest(_) => None,
            other => {
                let message = format!("unsupported indexqual type: {}", other.tag());
                return Err(SqlError::internal(message));
            }
        };
        let cost = cost_qual_eval(p.s, Some(&mut p.st.view(root)), &operand)?;
        total += cost.startup + cost.per_tuple;
    }
    Ok(total)
}

/// The same for the operators of an order.
fn order_operands_cost(p: &mut Planner<'_>, root: RootId, orderbys: &[Node]) -> SqlResult<f64> {
    let mut total = 0.0;
    for node in orderbys {
        let Node::OpExpr(e) = node else { continue };
        let cost = cost_qual_eval(p.s, Some(&mut p.st.view(root)), &e.args.get(1).cloned())?;
        total += cost.startup + cost.per_tuple;
    }
    Ok(total)
}

/// What is known of a column of the index: `examine_indexcol_variable`. That a column has no repeated values is not
/// looked at, and an expression has no relation unless a column before it was looked at too (`rel`), as in the reference.
fn column_stats(
    p: &mut Planner<'_>,
    root: RootId,
    index: &IndexOptInfo,
    column: usize,
    (table, rel): (RelId, &mut Option<RelId>),
) -> SqlResult<VariableStats> {
    let key = match index.indexkeys[column] {
        0 => [index.indexoid.into(), Datum::Int2(column as i16 + 1), false.into()],
        attno => {
            let entry = p.st[root].rte(p.st[table].relid)?;
            *rel = Some(table);
            [entry.relid.into(), attno.into(), entry.inh.into()]
        }
    };
    Ok(VariableStats {
        var: Node::Null,
        rel: *rel,
        stats: p.s.lookup(CacheId::Statrelattinh, &key)?,
        vartype: Oid::INVALID,
        atttype: Oid::INVALID,
        atttypmod: -1,
        isunique: false,
        acl_ok: false,
    })
}

/// `btcost_correlation`: how alike the order of the index and that of the table are.
fn correlation(p: &mut Planner<'_>, index: &IndexOptInfo, stats: Option<&Row>) -> SqlResult<f64> {
    let Some(row) = stats else { return Ok(0.0) };
    let of = index.opcintype[0];
    let less = opfamily_member(p.s, index.opfamily[0], of, of, LESS)?;
    if !less.is_valid() {
        return Ok(0.0);
    }
    let kind = pg_statistic::STATISTIC_KIND_CORRELATION;
    let slot = stats_slot(p.s, row, kind, Some(less), SLOT_NUMBERS)?;
    let found = slot.and_then(|s| s.numbers.first().copied()).map_or(0.0, f64::from);
    let found = if index.reverse_sort[0] { -found } else { found };
    Ok(if index.nkeycolumns > 1 { found * 0.75 } else { found })
}

/// What the conditions say of where the scan starts and ends.
struct Bounds {
    /// The column the last of them is of.
    column: usize,
    quals: Vec<RinfoId>,
    /// Whether that column has one value.
    equal: bool,
    found_array: bool,
    /// Whether there is a comparison of rows, which bounds the columns after it too.
    found_rows: bool,
    found_is_null: bool,
    /// How many times the tree is gone down.
    scans: f64,
}

/// A scan of an index to be costed.
#[derive(Clone, Copy)]
pub struct Scanned<'a> {
    /// The table.
    pub rel: RelId,
    /// The index.
    pub index: &'a IndexOptInfo,
    /// The conditions it answers.
    pub clauses: &'a [IndexClause],
    /// The operators of the order the index gives.
    pub orderbys: &'a [Node],
    /// How many times it is done.
    pub loop_count: f64,
}

impl Scanned<'_> {
    /// `get_quals_from_indexclauses`.
    pub(super) fn quals(&self) -> Vec<RinfoId> {
        self.clauses.iter().flat_map(|c| c.indexquals.iter().copied()).collect()
    }
}

/// `btcostestimate`.
pub(super) fn btree_cost(
    p: &mut Planner<'_>,
    root: RootId,
    of: &Scanned<'_>,
) -> SqlResult<IndexCost> {
    let Scanned { rel, index, clauses, .. } = *of;
    let bounds = find_bounds(p, root, rel, index, clauses)?;
    let within = Within { var_relid: p.st[rel].relid, ..Within::SCAN };
    let (mut tuples, mut scans) = (1.0, bounds.scans);
    let one_row = index.unique
        && bounds.column + 1 == index.nkeycolumns
        && bounds.equal
        && !bounds.found_array
        && !bounds.found_is_null;
    if !one_row {
        let selectivity = index_selectivity(p, root, &index.indpred, &bounds.quals, within)?;
        // More than that and it is as good to go through the leaves.
        scans = scans.min((index.pages * 0.333_333_3).ceil()).max(1.0);
        tuples = (selectivity * p.st[rel].tuples / scans).round_ties_even();
    }
    // The root of the tree is not counted.
    let mut cost = generic_cost(p, root, of, Known { tuples, scans, non_leaf: 1.0 })?.cost;
    let operator = cpu_operator_cost(p.s);
    let mut descent = (f64::from(index.tree_height) + 1.0) * PAGE_CPU * operator;
    if index.tuples > 1.0 {
        descent += (index.tuples.ln() / 2f64.ln()).ceil() * operator;
    }
    cost.startup += descent;
    cost.total += scans * descent;
    let first = column_stats(p, root, index, 0, (rel, &mut None))?;
    cost.correlation = correlation(p, index, first.stats.as_deref())?;
    Ok(cost)
}

/// What a method already knows of a scan. What is 0 is worked out.
#[derive(Clone, Copy, Default)]
pub(super) struct Known {
    /// The entries read each time.
    pub tuples: f64,
    /// How many times the index is looked at, for the lists of values.
    pub scans: f64,
    /// The pages that have no entries.
    pub non_leaf: f64,
}

/// `GenericCosts`: the cost, and how many times the index is looked at.
pub(super) struct Generic {
    pub cost: IndexCost,
    pub scans: f64,
}

/// `genericcostestimate`.
pub(super) fn generic_cost(
    p: &mut Planner<'_>,
    root: RootId,
    of: &Scanned<'_>,
    known: Known,
) -> SqlResult<Generic> {
    let Known { mut tuples, mut scans, non_leaf } = known;
    let (index, quals) = (of.index, of.quals());
    if scans < 1.0 {
        scans = 1.0;
        for qual in &quals {
            let Node::ScalarArrayOpExpr(e) = p.st[*qual].clause.clone() else { continue };
            let list = e.args.get(1).cloned().unwrap_or_default();
            scans *= estimate_array_length(p.s, Some(&mut p.st.view(root)), &list)?.max(1.0);
        }
    }
    let within = Within { var_relid: p.st[of.rel].relid, ..Within::SCAN };
    let selectivity = index_selectivity(p, root, &index.indpred, &quals, within)?;
    if tuples <= 0.0 {
        tuples = (selectivity * p.st[of.rel].tuples / scans).round_ties_even();
    }
    let tuples = tuples.min(index.tuples).max(1.0);
    let pages = if index.pages > non_leaf && index.tuples > 1.0 {
        (tuples * (index.pages - non_leaf) / index.tuples).ceil()
    } else {
        1.0
    };
    let (page_cost, _) = page_costs(p, index.reltablespace)?;
    let every = scans * of.loop_count;
    let io = if every > 1.0 {
        let fetched = index_pages_fetched(p, root, pages * every, index.pages, index.pages);
        fetched * page_cost / of.loop_count
    } else {
        pages * page_cost
    };
    let startup = operands_cost(p, root, &quals)? + order_operands_cost(p, root, of.orderbys)?;
    let operators = (quals.len() + of.orderbys.len()) as f64;
    let per_tuple = cpu_index_tuple_cost(p.s) + cpu_operator_cost(p.s) * operators;
    let total = io + startup + tuples * scans * per_tuple;
    let cost = IndexCost { startup, total, selectivity, correlation: 0.0, pages };
    Ok(Generic { cost, scans })
}

/// The first part of `btcostestimate`: the conditions that bound the scan, those of the first columns while each has `=`.
fn find_bounds(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    index: &IndexOptInfo,
    clauses: &[IndexClause],
) -> SqlResult<Bounds> {
    let mut b = Bounds {
        column: 0,
        quals: Vec::new(),
        equal: false,
        found_array: false,
        found_rows: false,
        found_is_null: false,
        scans: 1.0,
    };
    // Those of a column that is not `=`: the columns after it are looked for in each of its values.
    let mut skipped: Vec<RinfoId> = Vec::new();
    let mut seen = None;
    for clause in clauses {
        if b.column < clause.indexcol {
            if b.found_rows {
                break;
            }
            let before = b.scans;
            if b.equal {
                b.column += 1;
                skipped.clear();
            }
            b.equal = false;
            while b.column < clause.indexcol {
                b.found_array = true;
                let known = column_stats(p, root, index, b.column, (rel, &mut seen))?;
                let Some(values) = values_to_skip(p, root, rel, index, &known, &skipped)? else {
                    b.scans = before;
                    break;
                };
                b.scans *= values;
                if index.pages < b.scans {
                    b.scans = before;
                    break;
                }
                b.column += 1;
                skipped.clear();
            }
            if b.column != clause.indexcol {
                break;
            }
        }
        for qual in &clause.indexquals {
            note_bound(p, root, index, *qual, &mut b)?;
            if !b.equal && !b.found_rows && b.column + 1 < index.nkeycolumns {
                skipped.push(*qual);
            }
        }
    }
    Ok(b)
}

/// How many values of a column a scan that skips it looks in; `None` when it is not worth it.
fn values_to_skip(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    index: &IndexOptInfo,
    column: &VariableStats,
    quals: &[RinfoId],
) -> SqlResult<Option<f64>> {
    let (distinct, is_default) = num_distinct(p, column)?;
    if is_default {
        return Ok(None);
    }
    if quals.is_empty() {
        // The nulls too.
        return Ok(Some(distinct + 1.0));
    }
    let within = Within { var_relid: p.st[rel].relid, ..Within::SCAN };
    let part = index_selectivity(p, root, &index.indpred, quals, within)?;
    if part < DEFAULT_RANGE_INEQ_SEL {
        return Ok(None);
    }
    Ok(Some((distinct * part).round_ties_even().max(1.0)))
}

fn note_bound(
    p: &mut Planner<'_>,
    root: RootId,
    index: &IndexOptInfo,
    qual: RinfoId,
    b: &mut Bounds,
) -> SqlResult<()> {
    let op = match &p.st[qual].clause {
        Node::OpExpr(e) => e.opno,
        Node::RowCompareExpr(e) => {
            b.found_rows = true;
            match e.opnos.first() {
                Some(Node::OidItem(op)) => *op,
                _ => Oid::INVALID,
            }
        }
        Node::ScalarArrayOpExpr(e) => {
            let (op, list) = (e.opno, e.args.get(1).cloned().unwrap_or_default());
            let length = estimate_array_length(p.s, Some(&mut p.st.view(root)), &list)?;
            b.found_array = true;
            b.scans *= length.max(1.0);
            op
        }
        Node::NullTest(test) => {
            if test.nulltesttype == NullTestType::IsNull {
                b.found_is_null = true;
                b.equal = true;
            }
            Oid::INVALID
        }
        other => {
            let message = format!("unsupported indexqual type: {}", other.tag());
            return Err(SqlError::internal(message));
        }
    };
    if op.is_valid() && strategy_in(p.s, op, index.opfamily[b.column])? == EQUAL {
        b.equal = true;
    }
    b.quals.push(qual);
    Ok(())
}

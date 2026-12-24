//! Translated from tsearch/ts_selfuncs.c of the reference (see NOTICE): what part of the rows a search of words keeps, from
//! the commonest words of the column.

use teseladb_rel_core::ids::{pg_statistic, pg_type};
use teseladb_rel_core::{Datum, FnCall, Session, SqlResult};
use teseladb_rel_data::fts::query::{Item, Op, Query};
use teseladb_rel_nodes::Node;

use super::variable::{Restriction, VariableStats, get_restriction_variable};
use super::{clamp_probability, estimate};
use crate::info::Planner;
use crate::stats::slot::{SLOT_NUMBERS, SLOT_VALUES, stats_slot};

/// What a search keeps when nothing is known.
const DEFAULT_TS_MATCH_SEL: f64 = 0.005;
/// With fewer common words, they say nothing of a prefix.
const ENOUGH_WORDS: usize = 100;

/// The function `tsmatchsel`.
pub fn tsmatchsel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| {
        let found = get_restriction_variable(p, e.root, &e.args, e.var_relid)?;
        let Some(Restriction { vardata, other: Node::Const(query), .. }) = found else {
            return Ok(DEFAULT_TS_MATCH_SEL);
        };
        let Some(value) = &query.constvalue else { return Ok(0.0) };
        if query.consttype != pg_type::TSQUERYOID || vardata.vartype != pg_type::TSVECTOROID {
            return Ok(DEFAULT_TS_MATCH_SEL);
        }
        query_selectivity(p, &vardata, &Query::new(value)?)
    })
}

/// The function `tsmatchjoinsel`.
pub fn tsmatchjoinsel(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::Float8(DEFAULT_TS_MATCH_SEL)))
}

/// The commonest words of a column: shorter ones first, and those of a length in the order of their bytes.
struct Words<'a> {
    words: Vec<(&'a [u8], f64)>,
    least: f64,
}

/// `tsquerysel`.
fn query_selectivity(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    query: &Query<'_>,
) -> SqlResult<f64> {
    if query.is_empty() {
        return Ok(0.0);
    }
    let Some(row) = vardata.stats.clone() else { return item(p.s, query, 0, None) };
    let kind = pg_statistic::STATISTIC_KIND_MCELEM;
    let slot = stats_slot(p.s, &row, kind, None, SLOT_VALUES | SLOT_NUMBERS)?.unwrap_or_default();
    // After the parts of the words come the least and the greatest of them.
    let words = match &slot.numbers[..] {
        [numbers @ .., least, _] if numbers.len() == slot.values.len() => {
            let words = slot.values.iter().zip(numbers);
            let words = words.map(|(word, n)| Ok((word.as_bytes()?, f64::from(*n))));
            Some(Words { words: words.collect::<SqlResult<_>>()?, least: f64::from(*least) })
        }
        _ => None,
    };
    Ok(clamp_probability(item(p.s, query, 0, words.as_ref())? * (1.0 - vardata.null_fraction()?)))
}

/// `tsquery_opr_selec`.
fn item(s: &Session, query: &Query<'_>, n: usize, words: Option<&Words<'_>>) -> SqlResult<f64> {
    s.check_stack()?;
    let selec = match query.item(n) {
        Item::Operand(operand) if operand.prefix => prefix(operand.word, words),
        Item::Operand(operand) => {
            let key = (operand.word.len(), operand.word);
            match words {
                None => DEFAULT_TS_MATCH_SEL,
                Some(known) => match known.words.binary_search_by(|(w, _)| (w.len(), *w).cmp(&key))
                {
                    Ok(at) => known.words[at].1,
                    // One that is not common is less so than the least common.
                    Err(_) => DEFAULT_TS_MATCH_SEL.min(known.least / 2.0),
                },
            }
        }
        Item::Operator { op: Op::Not, .. } => 1.0 - item(s, query, n + 1, words)?,
        Item::Operator { op, left, .. } => {
            let (a, b) = (item(s, query, n + 1, words)?, item(s, query, left, words)?);
            if op == Op::Or { a + b - a * b } else { a * b }
        }
    };
    Ok(clamp_probability(selec))
}

/// The part of the rows with a word that starts with another: that of the common ones, and as many of the rest.
fn prefix(start: &[u8], words: Option<&Words<'_>>) -> f64 {
    let Some(known) = words.filter(|w| w.words.len() >= ENOUGH_WORDS) else {
        return DEFAULT_TS_MATCH_SEL * 4.0;
    };
    let (mut matched, mut all, mut count) = (0.0, 0.0, 0);
    for (word, part) in &known.words {
        if word.starts_with(start) {
            matched += part - matched * part;
            count += 1;
        }
        all += part - all * part;
    }
    let rest = 1.0 - clamp_probability(all);
    let selec = clamp_probability(matched) + rest * (f64::from(count) / known.words.len() as f64);
    selec.max(DEFAULT_TS_MATCH_SEL.min(known.least / 2.0))
}

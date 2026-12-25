//! Translated from `estimate_multivariate_ndistinct` and `estimate_multivariate_bucketsize` of utils/adt/selfuncs.c of the
//! reference (see NOTICE): how many different values several columns of a table have together.

use teseladb_rel_core::ids::pg_class::{
    RELKIND_FOREIGN_TABLE, RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
};
use teseladb_rel_core::ids::pg_statistic_ext::STATS_EXT_NDISTINCT;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::Node;

use crate::info::rel::StatisticExtInfo;
use crate::info::{Planner, RelId, RinfoId, RootId};
use crate::plan::deconstruct::two_args;
use crate::stats::extended::distinct_values;
use crate::util::manip::remove_nulling_relids;

/// What a variable is in some statistics.
enum Place {
    /// A column or an expression of theirs, by its number there.
    Of(i16),
    /// Something they are not of.
    Other,
    /// A system column or the whole row, which no statistics are of.
    System,
}

fn place_in(info: &StatisticExtInfo, var: &Node) -> Place {
    if let Node::Var(v) = var {
        return match v.varattno {
            ..=0 => Place::System,
            attno if info.keys.contains(attno as usize) => Place::Of(attno),
            _ => Place::Other,
        };
    }
    let place = info.exprs.iter().position(|of| of == var);
    place.map_or(Place::Other, |place| Place::Of(-(place as i16) - 1))
}

/// `estimate_multivariate_ndistinct`: takes out of `vars` the ones the best statistics are of, and says how many different
/// values those have together. `None` when no statistics are of two of them.
pub fn together<T>(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    vars: &mut Vec<T>,
    node_of: impl Fn(&T) -> &Node,
) -> SqlResult<Option<f64>> {
    let all = p.st[rel].statlist.clone();
    if all.is_empty() {
        return Ok(None);
    }
    let inherit = p.st[root].rte(p.st[rel].relid)?.inh;
    let (mut most, mut best) = ((0, 0), None);
    for info in all.iter().filter(|i| i.kind == STATS_EXT_NDISTINCT && i.inherit == inherit) {
        // First the expressions, then the columns.
        let mut shared = (0, 0);
        for var in vars.iter() {
            match place_in(info, node_of(var)) {
                Place::Of(..0) => shared.0 += 1,
                Place::Of(_) => shared.1 += 1,
                Place::Other | Place::System => {}
            }
        }
        if shared.0 + shared.1 >= 2 && shared > most {
            (most, best) = (shared, Some(info));
        }
    }
    let Some(info) = best else { return Ok(None) };
    let mut matched = Vec::new();
    let mut left = Vec::new();
    for var in vars.drain(..) {
        match place_in(info, node_of(&var)) {
            Place::Of(number) if !matched.contains(&number) => matched.push(number),
            Place::Of(_) => {}
            Place::Other | Place::System => left.push(var),
        }
    }
    *vars = left;
    let items = distinct_values(p.s, info.stat_oid, inherit)?.0;
    let same = |columns: &[i16]| {
        columns.len() == matched.len() && columns.iter().all(|column| matched.contains(column))
    };
    let item = items.iter().find(|item| same(&item.columns));
    let item = item.ok_or_else(|| SqlError::internal("corrupt MVNDistinct entry"))?;
    Ok(Some(item.distinct))
}

/// `estimate_multivariate_bucketsize`: the part of the inner rows of a bucket as the conditions the statistics speak of
/// say, and the other conditions.
pub fn bucket_size(
    p: &mut Planner<'_>,
    root: RootId,
    clauses: &[RinfoId],
) -> SqlResult<(f64, Vec<RinfoId>)> {
    if clauses.len() <= 1 {
        return Ok((1.0, clauses.to_vec()));
    }
    let mut left = clauses.to_vec();
    let mut others = Vec::new();
    let mut distinct = 1.0f64;
    while !left.is_empty() {
        let mut group: Option<(i32, RelId)> = None;
        let mut vars: Vec<(Node, RinfoId)> = Vec::new();
        let mut later = Vec::new();
        for clause in left {
            let r = &p.st[clause];
            let relids = if r.outer_is_left { &r.right_relids } else { &r.left_relids };
            let known = relids.single().and_then(|relid| {
                let rel = p.st[root].base_rel_opt(relid as i32)?;
                (!p.st[rel].statlist.is_empty()).then_some((relid as i32, rel))
            });
            let Some(of) = known else {
                others.push(clause);
                continue;
            };
            match group {
                Some(group) if group.0 != of.0 => {
                    later.push(clause);
                    continue;
                }
                Some(_) => {}
                None => {
                    let kind = p.st[root].rte(of.0)?.relkind;
                    if !matches!(
                        kind,
                        RELKIND_RELATION
                            | RELKIND_MATVIEW
                            | RELKIND_FOREIGN_TABLE
                            | RELKIND_PARTITIONED_TABLE
                    ) {
                        others.push(clause);
                        continue;
                    }
                    group = Some(of);
                }
            }
            let sides = two_args(&r.clause);
            let expr = sides.map(|(_, left, right)| if r.outer_is_left { right } else { left });
            let mut expr = expr.cloned().unwrap_or_default();
            remove_nulling_relids(&mut expr, &p.st[root].outer_join_rels, &Default::default())?;
            if vars.iter().any(|(var, _)| *var == expr) {
                later.push(clause);
            } else {
                vars.push((expr, clause));
            }
        }
        left = later;
        if let Some((_, rel)) = group.filter(|_| vars.len() >= 2) {
            while let Some(values) = together(p, root, rel, &mut vars, |(var, _)| var)? {
                distinct = distinct.max(values);
            }
        }
        others.extend(vars.into_iter().map(|(_, clause)| clause));
    }
    Ok((1.0 / distinct, others))
}

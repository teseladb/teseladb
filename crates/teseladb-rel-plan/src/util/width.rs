//! Translated from `get_typavgwidth` and `get_attavgwidth` of utils/cache/lsyscache.c, `type_maximum_size` of
//! utils/adt/format_type.c and the widths of optimizer/path/costsize.c and optimizer/util/plancat.c of the reference (see
//! NOTICE): how many bytes a value has, about.

use std::rc::Rc;

use teseladb_rel_core::ids::{CacheId, pg_statistic, pg_type};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::{Oid, Session, SqlResult, TupleDesc};
use teseladb_rel_nodes::Node;

use super::cost::cost_qual_eval;
use super::expr::{expr_type, expr_typmod};
use crate::info::target::PathTarget;
use crate::info::{Planner, RelId, RootId};

/// The most bytes of a character: the server encoding is UTF-8.
const MAX_ENCODING_LENGTH: i32 = 4;
/// The bytes of the header of a value of variable length.
const VARHDRSZ: i32 = 4;
/// The bytes of the header of a row, aligned.
pub const ROW_HEADER: i32 = 24;
const MAX_ALLOC_SIZE: i64 = 0x3fff_ffff;

/// `clamp_width_est`.
pub fn clamp_width_est(width: i64) -> i32 {
    width.min(MAX_ALLOC_SIZE) as i32
}

/// The most bytes a type with a modifier has, if there is a limit.
fn type_maximum_size(type_oid: Oid, typmod: i32) -> Option<i32> {
    if typmod < 0 {
        return None;
    }
    match type_oid {
        pg_type::BPCHAROID | pg_type::VARCHAROID => {
            Some((typmod - VARHDRSZ).saturating_mul(MAX_ENCODING_LENGTH).saturating_add(VARHDRSZ))
        }
        pg_type::NUMERICOID if typmod >= VARHDRSZ => {
            // Digits go four in each group of two bytes, after a header of eight.
            let precision = ((typmod - VARHDRSZ) >> 16) & 0xffff;
            Some(8 + (precision + 6) / 4 * 2)
        }
        pg_type::VARBITOID | pg_type::BITOID => Some(typmod.saturating_add(7) / 8 + 2 * VARHDRSZ),
        _ => None,
    }
}

/// `get_typavgwidth`: the bytes of a value of a type of which nothing is known.
pub fn type_average_width(s: &mut Session, type_oid: Oid, typmod: i32) -> SqlResult<i32> {
    let length = s.type_info(type_oid)?.layout.length;
    if length > 0 {
        return Ok(length.into());
    }
    Ok(match type_maximum_size(type_oid, typmod) {
        Some(max) if max > 0 && (type_oid == pg_type::BPCHAROID || max <= 32) => max,
        Some(max) if max > 0 => 32 + (max.min(1000) - 32) / 2,
        _ => 32,
    })
}

/// `get_attavgwidth`: the bytes of a column as `ANALYZE` saw it.
pub fn column_average_width(s: &mut Session, relation: Oid, attno: i16) -> SqlResult<Option<i32>> {
    let row = s.lookup(CacheId::Statrelattinh, &[relation.into(), attno.into(), false.into()])?;
    let Some(row) = row else { return Ok(None) };
    Ok(Some(row.need(pg_statistic::STAWIDTH)?.as_i32()?).filter(|w| *w > 0))
}

/// `get_rel_data_width`: the bytes of the columns of a row. `widths` has those known, by column from `min_attr`, and is left
/// with the ones worked out.
pub fn relation_data_width(
    s: &mut Session,
    relation: Oid,
    desc: &TupleDesc,
    mut widths: Option<(&mut [i32], i16)>,
) -> SqlResult<i32> {
    let mut total = 0i64;
    for (i, column) in desc.attributes.iter().enumerate().filter(|(_, c)| !c.dropped) {
        let attno = i as i16 + 1;
        let place = widths.as_mut().and_then(|(w, min)| w.get_mut((attno - *min) as usize));
        if let Some(known) = place.as_deref().filter(|w| **w > 0) {
            total += i64::from(*known);
            continue;
        }
        let width = match column_average_width(s, relation, attno)? {
            Some(width) => width,
            None => type_average_width(s, column.type_oid, column.type_mod)?,
        };
        if let Some(place) = place {
            *place = width;
        }
        total += i64::from(width);
    }
    Ok(clamp_width_est(total))
}

/// `set_rel_width`: the bytes and the cost of what a relation gives.
pub fn set_rel_width(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let r = &p.st[rel];
    let (relid, min_attr) = (r.relid, r.min_attr);
    let table = p.st[root].rte(relid)?.relid;
    let mut target = (*r.reltarget).clone();
    let mut widths = r.attr_widths.clone();
    target.cost = Default::default();
    let mut total = 0i64;
    let mut whole_row = false;
    for node in &target.exprs {
        match node {
            Node::Var(v) if v.varno == relid => {
                if v.varattno == 0 {
                    whole_row = true;
                    continue;
                }
                let place = (v.varattno - min_attr) as usize;
                if widths[place] <= 0 {
                    let known = match table.is_valid() && v.varattno > 0 {
                        true => column_average_width(p.s, table, v.varattno)?,
                        false => None,
                    };
                    widths[place] = match known {
                        Some(width) => width,
                        None => type_average_width(p.s, v.vartype, v.vartypmod)?,
                    };
                }
                total += i64::from(widths[place]);
            }
            Node::PlaceHolderVar(phv) => {
                let info = super::placeholder::find(p.st, root, phv)?;
                total += i64::from(info.ph_width);
                let expr = phv.phexpr.as_ref().unwrap_or(&Node::Null);
                let cost = cost_qual_eval(p.s, Some(&mut p.st.view(root)), [expr])?;
                target.cost.startup += cost.startup;
                target.cost.per_tuple += cost.per_tuple;
            }
            node => {
                total += i64::from(expression_width(p.s, node)?);
                let cost = cost_qual_eval(p.s, Some(&mut p.st.view(root)), [node])?;
                target.cost.startup += cost.startup;
                target.cost.per_tuple += cost.per_tuple;
            }
        }
    }
    if whole_row {
        let width = i64::from(ROW_HEADER)
            + if table.is_valid() {
                let desc = p.s.relation(table)?.desc.clone();
                i64::from(relation_data_width(p.s, table, &desc, Some((&mut widths, min_attr)))?)
            } else {
                let first = usize::try_from(1 - min_attr).unwrap_or(0);
                widths[first..].iter().map(|w| i64::from(*w)).sum()
            };
        widths[(-min_attr) as usize] = clamp_width_est(width);
        total += width;
    }
    target.width = clamp_width_est(total);
    p.st[rel].attr_widths = widths;
    p.st[rel].reltarget = Rc::new(target);
    Ok(())
}

fn expression_width(s: &mut Session, node: &Node) -> SqlResult<i32> {
    let (type_oid, typmod) = (expr_type(s, node)?, expr_typmod(s, node)?);
    type_average_width(s, type_oid, typmod)
}

/// `set_pathtarget_cost_width`.
pub fn set_target_cost_width(
    p: &mut Planner<'_>,
    root: RootId,
    mut target: PathTarget,
) -> SqlResult<Rc<PathTarget>> {
    target.cost = Default::default();
    let mut total = 0i64;
    for node in &target.exprs {
        total += i64::from(node_width(p, root, node)?);
        if !matches!(node, Node::Var(_)) {
            let cost = cost_qual_eval(p.s, Some(&mut p.st.view(root)), [node])?;
            target.cost.startup += cost.startup;
            target.cost.per_tuple += cost.per_tuple;
        }
    }
    target.width = clamp_width_est(total);
    Ok(Rc::new(target))
}

/// `get_expr_width`: the bytes of an expression, by what its relation knows of its columns.
pub fn node_width(p: &mut Planner<'_>, root: RootId, node: &Node) -> SqlResult<i32> {
    if let Node::Var(v) = node
        && v.varlevelsup == 0
        && let Some(rel) = p.st[root].base_rel_opt(v.varno)
    {
        let rel = &p.st[rel];
        let known = rel.attr(v.varattno).and_then(|a| rel.attr_widths.get(a)).copied();
        if let Some(width) = known.filter(|w| *w > 0) {
            return Ok(width);
        }
    }
    expression_width(p.s, node)
}

/// The rows, the pages and the part of them seen by all, as `estimate_rel_size` gives them. The store says how large the
/// relation is now, and the last `ANALYZE` how many rows a page has.
pub fn estimate_rel_size(
    s: &mut Session,
    rel: &Rc<Relation>,
    widths: Option<(&mut [i32], i16)>,
) -> SqlResult<(f64, f64, f64)> {
    use teseladb_rel_core::ids::pg_class;
    /// The bytes of a page, those of its header and those of the place of a row in it.
    const PAGE: f64 = 8192.0;
    const PAGE_HEADER: i32 = 24;
    const ITEM: i32 = 4;
    let row = rel.row.clone();
    let relpages = f64::from(row.need(pg_class::RELPAGES)?.as_i32()?);
    let reltuples = f64::from(row.need(pg_class::RELTUPLES)?.as_f32()?);
    if !crate::info::rel::has_storage(rel.kind) {
        return Ok((relpages, reltuples, 0.0));
    }
    let visible = f64::from(row.need(pg_class::RELALLVISIBLE)?.as_i32()?);
    let store = s.store();
    let mut pages = (store.about(s, rel)?.bytes as f64 / PAGE).ceil();
    // A table that was never analysed is probably about to grow.
    if pages < 10.0 && reltuples < 0.0 && !row.bool(pg_class::RELHASSUBCLASS)? {
        pages = 10.0;
    }
    if pages == 0.0 {
        return Ok((0.0, 0.0, 0.0));
    }
    let density = if reltuples >= 0.0 && relpages > 0.0 {
        reltuples / relpages
    } else {
        let width = relation_data_width(s, rel.oid, &rel.desc, widths)? + ROW_HEADER + ITEM;
        let full = super::plancat::option_number(rel, "fillfactor")?.unwrap_or(100);
        crate::selfuncs::clamp_row_est(f64::from((PAGE as i32 - PAGE_HEADER) * full / 100 / width))
    };
    Ok((pages, (density * pages).round_ties_even(), (visible / pages).min(1.0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_testkit::Kit;

    #[test]
    fn the_width_of_a_type_is_the_one_the_reference_plans_with() {
        let s = &mut Kit::new(&[]).session;
        // `EXPLAIN SELECT NULL::type` of the reference server.
        let cases = [
            (pg_type::INT8OID, -1, 8),
            (pg_type::TEXTOID, -1, 32),
            (pg_type::VARCHAROID, 14, 38),
            (pg_type::VARCHAROID, 7, 16),
            (pg_type::VARCHAROID, 1004, 516),
            (pg_type::BPCHAROID, 14, 44),
            (pg_type::NUMERICOID, 655_366, 16),
        ];
        for (type_oid, typmod, width) in cases {
            assert_eq!(type_average_width(s, type_oid, typmod), Ok(width), "{type_oid} {typmod}");
        }
    }
}

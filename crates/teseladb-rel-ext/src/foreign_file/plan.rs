//! What the planner asks of a table that is a file.

use std::rc::Rc;

use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, CmdType, ForeignScan, Node, Scan};
use teseladb_rel_plan::foreign::{
    ForeignCosts, ForeignPath, ForeignPlanCall, ForeignPlanner, foreign_path,
};
use teseladb_rel_plan::info::path::PathKind;
use teseladb_rel_plan::info::rel::FIRST_LOW_INVALID_ATTRIBUTE;
use teseladb_rel_plan::info::{Planner, RelId, RootId};
use teseladb_rel_plan::path::clausesel::{Within, clauselist_selectivity};
use teseladb_rel_plan::path::cost::{cpu_tuple_cost, seq_page_cost};
use teseladb_rel_plan::path::make::offer;
use teseladb_rel_plan::selfuncs::clamp_row_est;
use teseladb_rel_plan::util::restrict::extract_actual_clauses;
use teseladb_rel_plan::util::var::pull_varattnos;

use super::options::{self, element};
use super::{Files, PAGE, pages, size};

/// The pages a file has when its size is not known.
const UNKNOWN_PAGES: u64 = 10;
/// The header of a row, as the reference aligns it.
const ROW_HEADER: i32 = 24;
/// What reading a line costs, in times what a row of a table does.
const LINE_COST: f64 = 10.0;

/// What is kept of a file from its size to its cost.
struct Known {
    pages: u32,
    rows: f64,
}

fn aligned(width: i32) -> i32 {
    (width + 7) & !7
}

impl ForeignPlanner for Files {
    /// `estimate_size`
    fn size(&self, p: &mut Planner<'_>, root: RootId, rel: RelId, table: Oid) -> SqlResult<()> {
        let relation = p.s.relation(table)?;
        let (origin, _) = options::of(p.s, &relation)?;
        let known = if origin.is_program { None } else { size(p.s, &origin.name)?.ok() };
        let bytes = known.unwrap_or(UNKNOWN_PAGES * PAGE);
        let count = pages(bytes);
        let r = &p.st[rel];
        let rows = if r.tuples >= 0.0 && r.pages > 0.0 {
            r.tuples / r.pages * f64::from(count)
        } else {
            bytes as f64 / f64::from(aligned(r.reltarget.width) + ROW_HEADER)
        };
        let rows = clamp_row_est(rows);
        let conditions = r.baserestrictinfo.clone();
        let part = clauselist_selectivity(p, root, &conditions, Within::SCAN)?;
        let r = &mut p.st[rel];
        r.rows = clamp_row_est(rows * part);
        if let Some(wrapper) = &mut r.wrapper {
            wrapper.private = Some(Rc::new(Known { pages: count, rows }));
        }
        Ok(())
    }

    /// `fileGetForeignPaths` and `estimate_costs`
    fn paths(&self, p: &mut Planner<'_>, root: RootId, rel: RelId, table: Oid) -> SqlResult<()> {
        let private = match selected(p, rel, table)? {
            Some(columns) => vec![element("convert_selectively", Node::List(columns))],
            None => Vec::new(),
        };
        let r = &p.st[rel];
        let known = r.wrapper.as_ref().and_then(|w| w.private.clone());
        let known = known.and_then(|k| k.downcast::<Known>().ok());
        let known = known.ok_or_else(|| SqlError::internal("the size of a file is not known"))?;
        let startup_cost = r.baserestrictcost.startup;
        let line = cpu_tuple_cost(p.s) * LINE_COST + r.baserestrictcost.per_tuple;
        let run = seq_page_cost(p.s) * f64::from(known.pages) + line * known.rows;
        let costs = ForeignCosts {
            rows: r.rows,
            startup_cost,
            total_cost: startup_cost + run,
            ..ForeignCosts::default()
        };
        let lateral = r.lateral_relids.clone();
        let kept = ForeignPath { private, ..ForeignPath::default() };
        let path = foreign_path(p, root, rel, None, costs, &lateral, kept)?;
        offer(p.st, path);
        Ok(())
    }

    fn plan(
        &self,
        p: &mut Planner<'_>,
        _: RootId,
        call: ForeignPlanCall<'_>,
    ) -> SqlResult<ForeignScan> {
        let mut scan = Scan { scanrelid: p.st[call.rel].relid as u32, ..Scan::default() };
        scan.plan.qual = extract_actual_clauses(p.st, &call.clauses, false);
        (scan.plan.targetlist, scan.plan.lefttree) = (call.tlist, call.outer);
        let fdw_private = match &call.path.kind {
            PathKind::Foreign(kept) => kept.private.clone(),
            _ => Vec::new(),
        };
        let operation = CmdType::CmdSelect;
        Ok(ForeignScan { scan, operation, fdw_private, ..ForeignScan::default() })
    }
}

/// `check_selective_binary_conversion`: the names of the columns that are read, when they are not all of them.
fn selected(p: &mut Planner<'_>, rel: RelId, table: Oid) -> SqlResult<Option<Vec<Node>>> {
    let of = teseladb_rel_catalog::foreign::table(p.s, table)?;
    let format = of.options.iter().find(|(name, _)| name == "format");
    if format.is_some_and(|(_, value)| value == "binary") {
        return Ok(None);
    }
    let r = &p.st[rel];
    let mut used = Bitmapset::new();
    for expr in &r.reltarget.exprs {
        pull_varattnos(expr, r.relid, &mut used)?;
    }
    for rinfo in &r.baserestrictinfo {
        pull_varattnos(&p.st[*rinfo].clause, r.relid, &mut used)?;
    }
    let whole = usize::from(FIRST_LOW_INVALID_ATTRIBUTE.unsigned_abs());
    if used.contains(whole) {
        return Ok(None);
    }
    let desc = p.s.relation(table)?.desc.clone();
    let here = desc.attributes.iter().filter(|c| !c.dropped).count();
    // `COPY` does not take the name of a generated column.
    let is_read = |at: usize| {
        let column = &desc.attributes[at];
        let plain = !column.dropped && column.generated == 0;
        (plain && used.contains(at + 1 + whole)).then(|| Node::String(column.name.to_string()))
    };
    let names: Vec<_> = (0..desc.attributes.len()).filter_map(is_read).collect();
    Ok((names.len() != here).then_some(names))
}

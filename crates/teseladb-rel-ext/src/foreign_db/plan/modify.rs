//! What the plan of a change of the rows of another server has: `PlanForeignModify` and
//! `PlanDirectModify`.

use teseladb_rel_catalog::forms::{Form, PgTrigger};
use teseladb_rel_core::ids::{pg_attrdef, pg_class, pg_trigger as tg, pg_type};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{
    Bitmapset, CmdType, ForeignScan, ModifyTable, Node, OnConflictAction, TargetEntry, Var,
    from_text,
};
use teseladb_rel_plan::info::target::entry;
use teseladb_rel_plan::info::{Planner, RelId, Relids, RootId};
use teseladb_rel_plan::util::appendinfo::translated_update_targetlist;
use teseladb_rel_plan::util::var::{Pull, PullFlags, pull_var_clauses, pull_varattnos};

use super::super::deparse::{Change, Direct, RowChange, column_place, direct, is_safe, returned};
use super::super::info::info;
use super::node::{numbers, read_numbers};

/// `SelfItemPointerAttributeNumber`
pub const ROW_ID: i16 = -1;

/// What a change of rows one by one finds in the plan: `FdwModifyPrivateIndex`.
pub struct Private {
    /// The statement and the columns that come back.
    pub change: RowChange,
    /// The numbers of the columns that are sent.
    pub columns: Vec<i32>,
}

impl Private {
    /// As the plan has it.
    pub fn to_nodes(&self) -> Vec<Node> {
        vec![
            Node::String(self.change.sql.clone()),
            numbers(&self.columns),
            Node::Integer(i32::try_from(self.change.values_end).unwrap_or(-1)),
            Node::Boolean(!self.change.retrieved.is_empty()),
            numbers(&self.change.retrieved),
        ]
    }

    /// Reads it from the plan.
    pub fn of(nodes: &[Node]) -> SqlResult<Private> {
        if let [Node::String(sql), columns, Node::Integer(end), Node::Boolean(_), retrieved] = nodes
            && let (Some(columns), Some(retrieved)) =
                (read_numbers(columns), read_numbers(retrieved))
        {
            let values_end = usize::try_from(*end).unwrap_or(0);
            let change = RowChange { sql: sql.clone(), retrieved, values_end };
            return Ok(Private { change, columns });
        }
        Err(SqlError::internal("the plan of a foreign change is not of this wrapper"))
    }
}

/// Whether some trigger of a table runs for each row at a moment, `TRIGGER_TYPE_BEFORE` or 0 for after, of an event.
fn has_row_trigger(s: &mut Session, table: &Relation, time: i32, event: i32) -> SqlResult<bool> {
    if !table.row.bool(pg_class::RELHASTRIGGERS)? {
        return Ok(false);
    }
    let mask = tg::TRIGGER_TYPE_ROW | tg::TRIGGER_TYPE_BEFORE | tg::TRIGGER_TYPE_INSTEAD | event;
    let filter = [(tg::TGRELID, table.oid.into())];
    for row in s.catalog().scan(s, PgTrigger::CATALOG, &filter)? {
        let kind = i32::from(PgTrigger::of(&row)?.tgtype);
        if kind & mask == tg::TRIGGER_TYPE_ROW | time | event {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a trigger waits for each row after an event.
pub fn has_after_trigger(s: &mut Session, table: &Relation, of: CmdType) -> SqlResult<bool> {
    let event = match of {
        CmdType::CmdInsert => tg::TRIGGER_TYPE_INSERT,
        CmdType::CmdUpdate => tg::TRIGGER_TYPE_UPDATE,
        _ => tg::TRIGGER_TYPE_DELETE,
    };
    has_row_trigger(s, table, 0, event)
}

/// The numbers of all the columns of a table.
pub fn all_columns(table: &Relation) -> Vec<i32> {
    let columns = (1..).zip(&table.desc.attributes);
    columns.filter(|(_, c)| !c.dropped).map(|(number, _)| number).collect()
}

/// `get_rel_all_updated_cols`: the columns an `UPDATE` gives, and those that are worked out from them.
fn updated_columns(
    p: &mut Planner<'_>,
    root: RootId,
    table: &Relation,
    rti: i32,
) -> SqlResult<Vec<i32>> {
    let (_, given) = translated_update_targetlist(p, root, rti)?;
    let mut places = Bitmapset::new();
    for number in &given {
        let number = i16::try_from(*number).ok().filter(|n| *n > 0);
        let missing = || SqlError::internal("system-column update is not supported");
        places.insert(column_place(number.ok_or_else(missing)?));
    }
    let mut all = given;
    for (number, column) in (1i16..).zip(&table.desc.attributes) {
        if column.generated == 0 || column.dropped {
            continue;
        }
        let filter = [(pg_attrdef::ADRELID, table.oid.into()), (pg_attrdef::ADNUM, number.into())];
        let relation = pg_attrdef::ATTR_DEFAULT_RELATION_ID;
        for row in p.s.catalog().scan(p.s, relation, &filter)? {
            let Some(text) = row.get(pg_attrdef::ADBIN) else { continue };
            let expr: Node =
                from_text(text.as_str()?).map_err(|e| SqlError::internal(e.to_string()))?;
            let mut read = Bitmapset::new();
            pull_varattnos(&expr, 1, &mut read)?;
            if read.overlaps(&places) {
                all.push(number.into());
            }
        }
    }
    all.sort_unstable();
    all.dedup();
    Ok(all)
}

/// The list of a table in a list of lists; none when there are no lists.
fn list_of(lists: &[Node], at: usize) -> &[Node] {
    match lists.get(at) {
        Some(Node::List(list)) => list,
        _ => &[],
    }
}

/// `PlanForeignModify`
pub fn modify(
    p: &mut Planner<'_>,
    root: RootId,
    plan: &ModifyTable,
    (rti, at): (i32, usize),
) -> SqlResult<Vec<Node>> {
    let table = p.st[root].rte(rti)?.relid;
    let table = p.s.relation(table)?;
    let operation = plan.operation;
    let sends_all = operation == CmdType::CmdInsert
        || (operation == CmdType::CmdUpdate
            && has_row_trigger(p.s, &table, tg::TRIGGER_TYPE_BEFORE, tg::TRIGGER_TYPE_UPDATE)?);
    let columns = if sends_all {
        all_columns(&table)
    } else if operation == CmdType::CmdUpdate {
        updated_columns(p, root, &table, rti)?
    } else {
        Vec::new()
    };
    let does_nothing = match plan.on_conflict_action {
        OnConflictAction::OnconflictNone => false,
        OnConflictAction::OnconflictNothing => true,
        other => {
            let message = format!("unexpected ON CONFLICT specification: {}", other as i32);
            return Err(SqlError::internal(message));
        }
    };
    // The checks of a view are of the rows that are written.
    let checks = match operation {
        CmdType::CmdDelete => &[][..],
        _ => list_of(&plan.with_check_option_lists, at),
    };
    let returning = list_of(&plan.returning_lists, at);
    let waits = has_after_trigger(p.s, &table, operation)?;
    let returned = returned(rti, waits, checks, returning)?;
    let change = Change { varno: rti, table: &table, columns: &columns, returned: &returned };
    let change = match operation {
        CmdType::CmdInsert => change.insert(p.s, does_nothing)?,
        CmdType::CmdUpdate => change.update(p.s)?,
        CmdType::CmdDelete => change.delete(p.s)?,
        other => return Err(SqlError::internal(format!("unexpected operation: {}", other as i32))),
    };
    Ok(Private { change, columns }.to_nodes())
}

/// `AddForeignUpdateTargets`: the row is known by its place there.
pub fn row_identity(varno: i32) -> Vec<(Node, String)> {
    vec![(column(varno, ROW_ID, pg_type::TIDOID, -1, Oid::INVALID), "ctid".to_owned())]
}

fn column(varno: i32, number: i16, of: Oid, modifier: i32, collation: Oid) -> Node {
    let var = Var {
        varno,
        varattno: number,
        vartype: of,
        vartypmod: modifier,
        varcollid: collation,
        varnosyn: varno as u32,
        varattnosyn: number,
        location: -1,
        ..Var::default()
    };
    Node::Var(Box::new(var))
}

/// What a change that is made there whole finds in the plan: `FdwDirectModifyPrivateIndex`.
pub struct Whole {
    /// The statement.
    pub sql: String,
    /// The numbers of the columns that come back.
    pub retrieved: Vec<i32>,
    /// Whether the statement tells how many rows it changed.
    pub counts: bool,
    /// Whether the statement has `RETURNING`, though nothing of it comes from there.
    pub gives: bool,
}

impl Whole {
    fn to_nodes(&self) -> Vec<Node> {
        vec![
            Node::String(self.sql.clone()),
            Node::Boolean(!self.retrieved.is_empty()),
            numbers(&self.retrieved),
            Node::Boolean(self.counts),
            Node::Boolean(self.gives),
        ]
    }

    /// Reads it from the plan.
    pub fn of(nodes: &[Node]) -> SqlResult<Whole> {
        if let [
            Node::String(sql),
            Node::Boolean(_),
            retrieved,
            Node::Boolean(counts),
            Node::Boolean(gives),
        ] = nodes
            && let Some(retrieved) = read_numbers(retrieved)
        {
            return Ok(Whole { sql: sql.clone(), retrieved, counts: *counts, gives: *gives });
        }
        Err(SqlError::internal("the plan of a change made there is not of this wrapper"))
    }
}

/// `find_modifytable_subplan`: the scan of a table under a change. Any deeper would be a join done here.
fn scan_of(plan: &mut ModifyTable, rti: i32, at: usize) -> Option<&mut ForeignScan> {
    fn child(node: &mut Node, at: usize) -> Option<&mut Node> {
        match node {
            Node::Append(append) => append.appendplans.get_mut(at),
            other => Some(other),
        }
    }
    let mut below = plan.plan.lefttree.as_mut()?;
    let is_over_append = matches!(
        &*below,
        Node::ResultPlan(result) if matches!(result.plan.lefttree, Some(Node::Append(_)))
    );
    if is_over_append {
        let Node::ResultPlan(result) = below else { return None };
        below = result.plan.lefttree.as_mut()?;
    }
    match child(below, at)? {
        Node::ForeignScan(scan)
            if usize::try_from(rti).is_ok_and(|rti| scan.fs_base_relids.contains(rti)) =>
        {
            Some(scan)
        }
        _ => None,
    }
}

/// Whether two expressions of target lists are the same: `tlist_member`.
fn has(tlist: &[Node], expr: &Node) -> bool {
    tlist.iter().filter_map(entry).any(|e| e.expr.as_ref() == Some(expr))
}

fn add(tlist: &mut Vec<Node>, expr: Node) {
    let resno = tlist.len() as i16 + 1;
    tlist.push(TargetEntry { expr: Some(expr), resno, ..TargetEntry::default() }.into());
}

/// `build_remote_returning`: the columns that `RETURNING` uses of all the tables of a join.
fn returning_of_join(rti: i32, table: &Relation, returning: &[Node]) -> SqlResult<Vec<Node>> {
    let flags = PullFlags { placeholders: Pull::Include, ..PullFlags::default() };
    let vars = pull_var_clauses(returning, flags)?;
    let of_target = |node: &Node| match node {
        Node::Var(v) if v.varno == rti => Some(v.varattno),
        _ => None,
    };
    let mut tlist = Vec::new();
    if vars.iter().any(|v| of_target(v) == Some(0)) {
        for (number, c) in (1i16..).zip(&table.desc.attributes) {
            if !c.dropped {
                add(&mut tlist, column(rti, number, c.type_oid, c.type_mod, c.collation));
            }
        }
    }
    for var in vars {
        // Those of the system but the place are known here.
        let is_known = of_target(&var).is_some_and(|n| n <= 0 && n != ROW_ID);
        if !is_known && !has(&tlist, &var) {
            add(&mut tlist, var);
        }
    }
    Ok(tlist)
}

/// `PlanDirectModify`
pub fn modify_there(
    p: &mut Planner<'_>,
    root: RootId,
    plan: &mut ModifyTable,
    (rti, at): (i32, usize),
) -> SqlResult<bool> {
    let (operation, counts) = (plan.operation, plan.can_set_tag);
    if !matches!(operation, CmdType::CmdUpdate | CmdType::CmdDelete) {
        return Ok(false);
    }
    let gives = !plan.returning_lists.is_empty();
    let mut returning = list_of(&plan.returning_lists, at).to_vec();
    let Some(scan) = scan_of(plan, rti, at) else { return Ok(false) };
    if !scan.scan.plan.qual.is_empty() {
        return Ok(false);
    }
    let is_join = scan.scan.scanrelid == 0;
    let rel: RelId = if is_join {
        let relids: Relids = scan.fs_relids.iter().collect();
        let missing = || SqlError::internal("a foreign join without its relation");
        p.st.find_join_rel(root, &relids).ok_or_else(missing)?
    } else {
        p.st[root].base_rel(rti)?
    };
    let (mut tlist, mut columns) = (Vec::new(), Vec::new());
    if operation == CmdType::CmdUpdate {
        (tlist, columns) = translated_update_targetlist(p, root, rti)?;
    }
    let mut values = Vec::with_capacity(columns.len());
    for (node, number) in tlist.iter().zip(columns) {
        if number <= 0 {
            return Err(SqlError::internal("system-column update is not supported"));
        }
        let Some(value) = entry(node).and_then(|e| e.expr.as_ref()) else { continue };
        if !is_safe(p, rel, value)? {
            return Ok(false);
        }
        values.push((value.clone(), number));
    }
    let table = p.st[root].rte(rti)?.relid;
    let table = p.s.relation(table)?;
    if is_join {
        returning = returning_of_join(rti, &table, &returning)?;
    }
    let conditions = info(p, rel)?.final_remote_exprs.clone();
    let what = Direct {
        operation,
        varno: rti,
        table: &table,
        rel,
        values,
        conditions,
        returning: returning.clone(),
    };
    let made = direct(p, root, what)?;
    (scan.operation, scan.result_relation) = (operation, rti as u32);
    scan.fdw_exprs = made.params;
    let whole = Whole { sql: made.sql, retrieved: made.retrieved, counts, gives };
    scan.fdw_private = whole.to_nodes();
    if is_join {
        scan.scan.plan.lefttree = None;
        if !returning.is_empty() {
            // `rebuild_fdw_scan_tlist`: what the scan gave before has to be there still.
            for old in std::mem::take(&mut scan.fdw_scan_tlist) {
                if let Some(expr) = entry(&old).and_then(|e| e.expr.clone())
                    && !has(&returning, &expr)
                {
                    add(&mut returning, expr);
                }
            }
            scan.fdw_scan_tlist = returning;
        }
    }
    scan.scan.plan.async_capable = false;
    Ok(true)
}

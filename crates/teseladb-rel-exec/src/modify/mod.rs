//! The statements that change the rows of a table. Translated from executor/nodeModifyTable.c of the reference (see NOTICE).

mod changes;
#[cfg(test)]
mod changes_tests;
mod checks;
mod conflict;
#[cfg(test)]
mod current_tests;
mod describe;
mod fired;
mod foreign;
#[cfg(test)]
mod foreign_tests;
#[cfg(test)]
mod key_tests;
mod lock_rows;
mod merge;
#[cfg(test)]
mod merge_tests;
#[cfg(test)]
mod race_tests;
mod recheck;
mod replica;
mod route;
mod sink;
#[cfg(test)]
mod system_tests;
mod target;
#[cfg(test)]
mod tests;
mod together;
#[cfg(test)]
mod together_tests;
#[cfg(test)]
mod trigger_tests;
mod write;

use std::any::Any;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::services::{Direction, RowId};
use teseladb_rel_core::trigger::TriggerOp;
use teseladb_rel_core::{HashMap, Oid, Row, Session, SqlError, SqlResult, TupleDesc, record};
use teseladb_rel_nodes::instrument::{Detail, Facts};
use teseladb_rel_nodes::{Bitmapset, CmdType, ModifyTable, Node, OnConflictAction};

use crate::expr::{Env, Parent, row_id, tids_of, without_places};
use crate::node::{ExecNode, PlanNode, build};
use crate::state::{EState, Slot, numbers_of};
use conflict::{Conflict, OnConflict};
use foreign::{Orders, send_waiting};
use merge::Merge;
use recheck::{Mark, Recheck, junk};
use replica::check_command_identity;
use route::Template;
use target::{Assignments, Target, check_output, check_relation};
use together::Together;
use write::{Writer, there, unwritten};

pub(crate) use describe::{duplicate, schema_of};
pub use describe::{key_text, row_text};
pub(crate) use foreign::Waiting;
pub(crate) use lock_rows::{LockRowsNode, check_marks};
pub(crate) use merge::condition;
pub(crate) use recheck::lock_of;
pub use replica::{
    Applied, Conflicting, Publications, Published, Publishing, ReplicaWriter,
    check_subscription_target, find_by_index, find_by_scan,
};
pub use sink::insert;
pub(crate) use target::{VIRTUAL, expand, tree};
pub use together::sees_rows;

/// A row of a table to change: the place of the table, where the row is, and the row itself when it is one of a view.
type Found = (usize, RowId, Option<Slot>);

/// The name of the column with a whole row.
const WHOLE_ROW: &str = "wholerow";

pub(crate) struct ModifyNode {
    child: PlanNode,
    writer: Writer,
    /// How many of the columns of the plan are of the table, in an `INSERT`.
    columns: usize,
    /// The columns of the plan that can hold a `ctid` with the place of its row.
    tids: Vec<usize>,
    /// The column of the plan with the table of the row to change, when there are several.
    table: Option<usize>,
    /// The place of each table that changes.
    places: HashMap<Oid, usize>,
    /// The places of the tables that were not left out before running.
    kept: Vec<usize>,
    /// What the plan has for the foreign tables.
    orders: Orders,
    /// The column of the plan with the old row whole, of a view or of a foreign table.
    whole: Option<usize>,
    /// The rows that are read of the tables until they change.
    kept_rows: Vec<Rc<dyn Any>>,
    started: bool,
    done: bool,
}

/// The list at a place of a list of lists.
fn list_at(lists: &[Node], at: usize) -> SqlResult<&[Node]> {
    match lists.get(at) {
        Some(Node::List(list)) => Ok(list),
        _ => Err(SqlError::internal("a list of a table to change is missing")),
    }
}

/// What a statement does to the rows of its tables, in the order its triggers run before it.
fn events(n: &ModifyTable) -> Vec<TriggerOp> {
    use TriggerOp::{Delete, Insert, Update};
    match n.operation {
        CmdType::CmdInsert if n.on_conflict_action == OnConflictAction::OnconflictUpdate => {
            vec![Insert, Update]
        }
        CmdType::CmdInsert => vec![Insert],
        CmdType::CmdUpdate => vec![Update],
        CmdType::CmdDelete => vec![Delete],
        _ => {
            let does = |command: CmdType| {
                let mut lists = n.merge_action_lists.iter();
                let of = |a: &Node| matches!(a, Node::MergeAction(a) if a.command_type == command);
                lists.any(|l| matches!(l, Node::List(list) if list.iter().any(of)))
            };
            let all = [
                (Insert, CmdType::CmdInsert),
                (Update, CmdType::CmdUpdate),
                (Delete, CmdType::CmdDelete),
            ];
            all.into_iter().filter(|(_, command)| does(*command)).map(|(op, _)| op).collect()
        }
    }
}

/// What `RETURNING` and the checks of the views read.
fn returning_env<'a>(target: &Target, es: &'a Rc<EState>) -> Env<'a> {
    let merges = matches!(&es.stmt.command_type, CmdType::CmdMerge) || es.stmt.has_modifying_cte;
    let parent = if merges { Parent::Merge } else { Parent::Other };
    Env { parent, ..target.env(es) }
}

/// The places of the tables of a node that were not left out when the statement started.
fn kept(es: &EState, n: &ModifyTable) -> SqlResult<Vec<usize>> {
    let out = es.left_out.borrow();
    let numbers = numbers_of(&n.result_relations)?;
    let stays = |number: i32| usize::try_from(number).is_ok_and(|number| !out.contains(number));
    Ok((0..numbers.len()).filter(|at| stays(numbers[*at])).collect())
}

/// A node with only some of its tables.
fn without(n: &ModifyTable, kept: &[usize]) -> ModifyTable {
    let some = |list: &[Node]| match list {
        [] => Vec::new(),
        list => kept.iter().filter_map(|at| list.get(*at).cloned()).collect(),
    };
    let mut kept_plan = ModifyTable {
        result_relations: some(&n.result_relations),
        update_colnos_lists: some(&n.update_colnos_lists),
        with_check_option_lists: some(&n.with_check_option_lists),
        returning_lists: some(&n.returning_lists),
        merge_action_lists: some(&n.merge_action_lists),
        merge_join_conditions: some(&n.merge_join_conditions),
        fdw_priv_lists: some(&n.fdw_priv_lists),
        ..n.clone()
    };
    foreign::without(&mut kept_plan, kept);
    kept_plan
}

/// The tables a statement changes, and the place of the one it names.
fn targets(s: &mut Session, es: &Rc<EState>, n: &ModifyTable) -> SqlResult<(Vec<Target>, usize)> {
    let numbers = numbers_of(&n.result_relations)?;
    let first =
        *numbers.first().ok_or_else(|| SqlError::internal("a statement changes no table"))?;
    let named = if n.root_relation > 0 { n.root_relation } else { first as u32 };
    let root = Target::new(s, es, named)?;
    let mut targets = Vec::with_capacity(numbers.len() + 1);
    if n.root_relation > 0 {
        for number in &numbers {
            let rel = es.relation(s, *number as u32)?;
            targets.push(Target::child(s, rel, *number as u32, &root)?);
        }
    }
    let at = targets.len();
    targets.push(root);
    for target in &mut targets {
        target.load_triggers(s, es)?;
    }
    for (at, target) in targets[..at.max(1)].iter_mut().enumerate() {
        let actions = match n.merge_action_lists.get(at) {
            Some(Node::List(list)) => &list[..],
            _ => &[],
        };
        check_relation(s, target, n.operation, actions)?;
        // An `INSERT` that finds its key updates.
        if n.on_conflict_action == OnConflictAction::OnconflictUpdate {
            check_command_identity(s, &target.rel, CmdType::CmdUpdate)?;
        }
    }
    Ok((targets, at))
}

/// Sets what the statement does with each of its tables.
fn prepare(
    s: &mut Session,
    es: &Rc<EState>,
    n: &ModifyTable,
    list: &[Node],
    source: &Rc<TupleDesc>,
    (targets, root): (&mut [Target], usize),
) -> SqlResult<()> {
    for at in 0..n.result_relations.len() {
        let target = &mut targets[at];
        let env = Env { outer: Some(source.clone()), ..returning_env(target, es) };
        if !n.with_check_option_lists.is_empty() {
            target.check_options(s, &env, list_at(&n.with_check_option_lists, at)?)?;
        }
        if !n.returning_lists.is_empty() {
            target.returns(s, &env, list_at(&n.returning_lists, at)?)?;
        }
        if n.operation == CmdType::CmdUpdate {
            let columns = list_at(&n.update_colnos_lists, at)?;
            target.assignments = Some(Assignments::new(s, &target.rel, list, columns)?);
        }
        if n.operation == CmdType::CmdMerge && !n.merge_action_lists.is_empty() {
            let of = (list_at(&n.merge_action_lists, at)?, n.merge_join_conditions.get(at));
            let merge = Merge::new(s, es, &targets[at], &targets[root], source, of)?;
            targets[at].merge = merge;
        }
    }
    Ok(())
}

impl ModifyNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &ModifyTable) -> SqlResult<ModifyNode> {
        let kept = kept(es, n)?;
        // The rows with no match in the target still need one of its tables when all were left out.
        let first = [0];
        let opened = if kept.is_empty() { &first[..] } else { &kept[..] };
        let only = (opened.len() < n.result_relations.len()).then(|| without(n, opened));
        let n = only.as_ref().unwrap_or(n);
        let (mut targets, root) = targets(s, es, n)?;
        let below = crate::typing::need(n.plan.lefttree.as_ref())?;
        let list = below.plan().map_or(&[][..], |p| &p.targetlist);
        let child = build(s, es, below)?;
        prepare(s, es, n, list, &child.desc, (&mut targets, root))?;
        let (mut columns, mut place) = (0, None);
        if n.operation == CmdType::CmdInsert {
            columns = check_output(s, &targets[0].rel, list)?;
        } else {
            let name = if targets[0].is_view() { WHOLE_ROW } else { "ctid" };
            place = junk(list, name)?;
            // A table with partitions of which none is read has no rows to change, and a wrapper has its own columns.
            let all = &targets[..n.result_relations.len()];
            let only_foreign = all.iter().all(|t| t.foreign.is_some());
            if place.is_none()
                && !only_foreign
                && targets[0].rel.kind != pg_class::RELKIND_PARTITIONED_TABLE
            {
                return Err(SqlError::internal(format!("could not find junk {name} column")));
            }
        }
        let orders = Orders::new(&mut targets, n, list)?;
        let conflict = OnConflict::of(n)?;
        if let Some(conflict) = &conflict {
            let arbiters = conflict.arbiters.clone();
            targets[0].conflict = Some(Conflict::new(s, es, conflict, arbiters, &targets[0])?);
        }
        let template = template(n, &targets, root, conflict, &child.desc)?;
        if let Some(template) = &template
            && root > 0
            && targets[root].rel.kind != pg_class::RELKIND_PARTITIONED_TABLE
            && n.operation == CmdType::CmdMerge
        {
            // The new rows go to the table itself, and what is done with them is said for the ones under it.
            template.fill(s, es, &mut targets[root], true)?;
        }
        let places = targets[..n.result_relations.len()].iter().enumerate();
        let places = places.map(|(at, t)| (t.rel.oid, at)).collect();
        let marks = Mark::all(s, es, &n.row_marks, list)?;
        let recheck = Recheck::new(below.clone(), marks);
        let together = Together::new(together::is_blind(s, es, n)?);
        let writer = Writer {
            together,
            action: n.on_conflict_action,
            can_set_tag: n.can_set_tag,
            result_tables: numbers_of(&n.result_relations)?.into_iter().map(|n| n as u32).collect(),
            place,
            template,
            events: events(n),
            ..Writer::new(n.operation, targets, root, recheck)
        };
        let table = junk(list, "tableoid")?;
        let whole = junk(list, WHOLE_ROW)?;
        let (started, done) = (false, false);
        let tids = tids_of(es, list)?;
        Ok(ModifyNode {
            child,
            writer,
            columns,
            tids,
            table,
            places,
            kept,
            orders,
            whole,
            kept_rows: Vec::new(),
            started,
            done,
        })
    }

    /// The row of the target a row of the plan is of; `None` when it has none, which only happens in a `MERGE`.
    fn found(&self, s: &mut Session, plan: &Slot) -> SqlResult<Option<Found>> {
        let merges = self.writer.operation == CmdType::CmdMerge;
        let none = |what: &str| {
            if merges { Ok(None) } else { Err(SqlError::internal(format!("{what} is NULL"))) }
        };
        let mut at = 0;
        if let Some(table) = self.table {
            let Some(table) = &plan.row.0[table] else { return none("tableoid") };
            let table = table.as_oid()?;
            at = *self.places.get(&table).ok_or_else(|| {
                SqlError::internal(format!("incorrect result rel OID {table} in ModifyTable"))
            })?;
        }
        if let Some(foreign) = &self.writer.targets[at].foreign {
            // The wrapper has what says which row it is. One it has already changed is not read here.
            let old = match self.whole.filter(|_| !foreign.direct) {
                None => None,
                Some(whole) => {
                    let Some(whole) = &plan.row.0[whole] else { return none(WHOLE_ROW) };
                    let row = record::deform(s, whole)?.1;
                    Some(Slot::from(unwritten(&self.writer.targets[at].rel, row)))
                }
            };
            return Ok(Some((at, RowId(Rc::from([])), old)));
        }
        match self.writer.place.and_then(|place| plan.row.0[place].as_ref()) {
            // The rows of a view are in no place.
            Some(whole) if self.writer.targets[at].is_view() => {
                let row = record::deform(s, whole)?.1;
                Ok(Some((at, RowId(Rc::from([])), Some(Slot::new(row)))))
            }
            Some(place) => Ok(Some((at, row_id(place)?, None))),
            None if self.writer.targets[at].is_view() => none(WHOLE_ROW),
            None => none("ctid"),
        }
    }

    /// Keeps the rows that are read of the tables that change, for when each one does.
    fn keep_rows(&self, s: &mut Session) -> Vec<Rc<dyn Any>> {
        if self.writer.operation == CmdType::CmdInsert
            && self.writer.action != OnConflictAction::OnconflictUpdate
        {
            return Vec::new();
        }
        let tables = self.writer.targets.iter().filter(|t| t.foreign.is_none() && !t.is_view());
        let store = s.store();
        tables.filter_map(|t| store.keep_rows(s, &t.rel)).collect()
    }

    /// Writes what a row of the plan says. Gives what `RETURNING` does.
    fn change(&mut self, s: &mut Session, es: &Rc<EState>, plan: &Slot) -> SqlResult<Option<Slot>> {
        if self.writer.operation == CmdType::CmdInsert {
            let row = Row(plan.row.0[..self.columns].to_vec());
            return self.writer.insert(s, es, 0, plan, (row, None));
        }
        let found = self.found(s, plan)?;
        let writer = &mut self.writer;
        let (operation, (at, id, old)) = match (writer.operation, found) {
            (CmdType::CmdMerge, found) => {
                let (at, id) = found.as_ref().map_or((0, None), |(at, id, _)| (*at, Some(id)));
                if writer.leave_change(s, es, at, (plan, id))? {
                    return Ok(None);
                }
                return writer.merge(s, es, plan, found);
            }
            (operation, Some(found)) => (operation, found),
            (_, None) => return Ok(None),
        };
        if writer.targets[at].foreign.as_ref().is_some_and(|f| f.direct) {
            // It is changed already: the row of the plan is what `RETURNING` reads.
            let row = es.changed_there.borrow_mut().take();
            let row = row.map(|(row, place)| there(&writer.targets[at].rel, row, Some(place)));
            return writer.returned(s, es, at, plan, (None, row.as_ref()));
        }
        if writer.leave_change(s, es, at, (plan, Some(&id)))? {
            return Ok(None);
        }
        if operation == CmdType::CmdDelete {
            return writer.delete(s, es, at, plan, (id, old));
        }
        let old = match old {
            None => writer.read(s, at, &id)?,
            old => old,
        };
        let old = old.ok_or_else(|| SqlError::internal("failed to fetch tuple being updated"))?;
        let row = writer.assigned(at, &old, plan)?;
        writer.update(s, es, at, plan, (id, old, row))
    }
}

/// What the tables the plan does not name take from the first one; `None` when there can be none.
fn template(
    n: &ModifyTable,
    targets: &[Target],
    root: usize,
    conflict: Option<OnConflict>,
    source: &Rc<TupleDesc>,
) -> SqlResult<Option<Template>> {
    if root == 0 && targets[0].rel.kind != pg_class::RELKIND_PARTITIONED_TABLE {
        return Ok(None);
    }
    let list = |lists: &[Node]| match lists {
        [] => Ok(Vec::new()),
        lists => list_at(lists, 0).map(<[Node]>::to_vec),
    };
    Ok(Some(Template {
        rel: targets[0].rel.clone(),
        rti: targets[0].rti,
        options: list(&n.with_check_option_lists)?,
        returning: list(&n.returning_lists)?,
        conflict: conflict.filter(|c| c.action != OnConflictAction::OnconflictNone),
        source: source.clone(),
    }))
}

impl ExecNode for ModifyNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        if es.recheck.borrow().is_some() {
            let message = "ModifyTable should not be called during EvalPlanQual";
            return Err(SqlError::internal(message));
        }
        if !std::mem::replace(&mut self.started, true) {
            self.orders.open(s, es, &mut self.writer)?;
            self.kept_rows = self.keep_rows(s);
            self.writer.start(s, es)?;
        }
        while !self.done {
            s.check()?;
            let row = if let Some(plan) = self.writer.pending.take() {
                self.writer.merge_not_matched(s, es, &plan)?
            } else if let Some(plan) = self
                .child
                .next(s, es, Direction::Forward)
                .map_err(|e| self.writer.first_error(s, es, e))?
            {
                let plan = without_places(plan, &self.tids);
                self.writer.together.arrives();
                let row = self.change(s, es, &plan);
                let row = row.map_err(|e| self.writer.first_error(s, es, e))?;
                let split = std::mem::take(&mut self.writer.counts.split);
                self.child.stats.iter_mut().for_each(|stats| stats.add(split));
                row
            } else {
                self.done = true;
                self.writer.write_waiting(s, es)?;
                let split = std::mem::take(&mut self.writer.counts.split);
                self.child.stats.iter_mut().for_each(|stats| stats.add(split));
                send_waiting(s, es)?;
                self.writer.close_foreign(s)?;
                self.writer.end(s, es)?;
                None
            };
            if row.is_some() {
                return Ok(row);
            }
        }
        Ok(None)
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, _: &Bitmapset) -> SqlResult<()> {
        Err(SqlError::internal("ExecReScanModifyTable is not implemented"))
    }

    fn facts(&self) -> Facts {
        let counts = &self.writer.counts;
        let (inserted, updated, deleted) = counts.merged;
        let detail = match self.writer.operation {
            CmdType::CmdMerge => Detail::Merge(inserted, updated, deleted),
            _ => Detail::None,
        };
        let (filtered, kept) = ([counts.filtered, 0], Some(self.kept.clone()));
        Facts { filtered, second: counts.conflicts, kept, detail, ..Facts::default() }
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.child, Detail::None);
    }
}

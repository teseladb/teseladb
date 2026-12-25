//! `MERGE`. Translated from `ExecMerge`, `ExecMergeMatched`, `ExecMergeNotMatched` and `ExecInitMerge` of
//! executor/nodeModifyTable.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::{RowId, WaitPolicy};
use teseladb_rel_core::{Row, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::{CmdType, MergeAction, Node, WCOKind};

use super::Found;
use super::changes::{Does, Settled};
use super::recheck::{Locked, concurrent, lock_row, moved_away, one_snapshot};
use super::target::{Assignments, Target, check_output};
use super::write::{Tried, Writer, place, unwritten};
use crate::expr::{Context, Env, Program, Projection, passes};
use crate::state::{EState, Slot};

/// The kinds of `WHEN`, by the number of their `MergeMatchKind`.
const MATCHED: usize = 0;
const NOT_MATCHED_BY_SOURCE: usize = 1;
const NOT_MATCHED_BY_TARGET: usize = 2;

/// What a `WHEN` does.
struct Action {
    command: CmdType,
    condition: Option<Program>,
    values: Option<(Projection, Option<Assignments>)>,
}

/// What a `MERGE` does with the rows of a table.
#[derive(Default)]
pub(super) struct Merge {
    /// The condition of the join, when the plan leaves it to tell a match from a row without one.
    join: Option<Program>,
    actions: [Vec<Action>; 3],
}

impl Merge {
    /// `root` is the table the new rows go to, and `source` the columns of the plan.
    pub fn new(
        s: &mut Session,
        es: &Rc<EState>,
        target: &Target,
        root: &Target,
        source: &Rc<TupleDesc>,
        (list, join): (&[Node], Option<&Node>),
    ) -> SqlResult<Merge> {
        let env = Env { inner: Some(source.clone()), ..target.env(es) };
        let join = condition(s, &env, join)?;
        let mut merge = Merge { join, ..Merge::default() };
        for action in list {
            let Node::MergeAction(action) = action else {
                return Err(SqlError::internal("an action of MERGE is of another kind"));
            };
            let (kind, action) =
                (action.match_kind as usize, Action::new(s, &env, action, target, root)?);
            merge.actions[kind].push(action);
        }
        Ok(merge)
    }

    fn is_empty(&self, kind: usize) -> bool {
        self.actions[kind].is_empty()
    }
}

/// Some conditions, as a list or as one expression.
pub(crate) fn condition(
    s: &mut Session,
    env: &Env<'_>,
    node: Option<&Node>,
) -> SqlResult<Option<Program>> {
    match node {
        None | Some(Node::Null) => Ok(None),
        Some(Node::List(list)) => Program::qual(s, env, list),
        node => Program::option(s, env, node),
    }
}

impl Action {
    fn new(
        s: &mut Session,
        env: &Env<'_>,
        n: &MergeAction,
        target: &Target,
        root: &Target,
    ) -> SqlResult<Action> {
        let values = match n.command_type {
            CmdType::CmdInsert => {
                check_output(s, &root.rel, &n.target_list)?;
                Some((Projection::new(s, env, &n.target_list)?, None))
            }
            CmdType::CmdUpdate => {
                let columns = Assignments::new(s, &target.rel, &n.target_list, &n.update_colnos)?;
                Some((Projection::new(s, env, &n.target_list)?, Some(columns)))
            }
            CmdType::CmdDelete | CmdType::CmdNothing => None,
            _ => return Err(SqlError::internal("unknown action in MERGE WHEN clause")),
        };
        let condition = condition(s, env, n.qual.as_ref())?;
        Ok(Action { command: n.command_type, condition, values })
    }

    fn row(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<Row> {
        match &mut self.values {
            Some((values, _)) => values.row(s, cx),
            None => Err(SqlError::internal("an action of MERGE without its values")),
        }
    }
}

/// What came of the row of the target: what `RETURNING` gives, and whether it still has a match.
type Matched = (Option<Slot>, bool);

impl Writer {
    /// Does what the statement says for a row of the join. `found` is the row of the target, if it has one.
    pub fn merge(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        plan: &Slot,
        found: Option<Found>,
    ) -> SqlResult<Option<Slot>> {
        let Some((at, id, old)) = found else { return self.merge_not_matched(s, es, plan) };
        let (returned, matched) = self.merge_matched(s, es, at, plan, (id, old))?;
        if matched {
            return Ok(returned);
        }
        if returned.is_none() {
            return self.merge_not_matched(s, es, plan);
        }
        // Another transaction left the row without its match: its two parts each do something.
        self.pending = Some(plan.clone());
        Ok(returned)
    }

    fn merge_matched(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        (mut id, old): (RowId, Option<Slot>),
    ) -> SqlResult<Matched> {
        let merge = &self.targets[at].merge;
        if merge.is_empty(MATCHED) && merge.is_empty(NOT_MATCHED_BY_SOURCE) {
            return Ok((None, true));
        }
        let old = match old {
            None => self.read(s, at, &id)?,
            old => old,
        };
        let mut old = old.ok_or_else(|| SqlError::internal("failed to fetch the target tuple"))?;
        let mut kind =
            if self.joins(s, es, at, plan, &old)? { MATCHED } else { NOT_MATCHED_BY_SOURCE };
        let mut matched = true;
        'again: loop {
            for action in 0..self.targets[at].merge.actions[kind].len() {
                let cx = Context::new(es).joined(None, Some(plan)).scan(&old);
                let when = &mut self.targets[at].merge.actions[kind][action];
                if !passes(&mut when.condition, s, &cx)? {
                    continue;
                }
                let command = when.command;
                let tried = match command {
                    CmdType::CmdNothing => return Ok((None, matched)),
                    CmdType::CmdUpdate => {
                        let kind_of = WCOKind::WcoRlsMergeUpdateCheck;
                        self.targets[at].check_views(s, es, kind_of, &old)?;
                        let row = self.merged_row(s, at, (kind, action), &cx, &old)?;
                        self.merge_action = Some(command);
                        self.try_update(s, es, at, plan, (&id, &old, row))?
                    }
                    _ => {
                        let kind_of = WCOKind::WcoRlsMergeDeleteCheck;
                        self.targets[at].check_views(s, es, kind_of, &old)?;
                        self.merge_action = Some(command);
                        self.try_delete(s, es, at, plan, (&id, Some(&old)))?
                    }
                };
                let to = match tried {
                    Tried::Done(returned) => return Ok((returned, matched)),
                    Tried::SelfModified => return Err(self.merged_twice(s, es, at, &id)?),
                    Tried::MovedAway => return Err(moved_away(s)),
                    Tried::Deleted if one_snapshot(s) => return Err(concurrent("delete")),
                    Tried::Deleted => return Ok((None, matched && kind != MATCHED)),
                    Tried::Moved(..) if one_snapshot(s) => return Err(concurrent("update")),
                    Tried::Moved(to, _) => to,
                };
                let target = &self.targets[at];
                let lock = target.update_lock(s)?;
                let locked = lock_row(s, &target.rel, &to, lock, WaitPolicy::Block)?;
                let row = match locked {
                    Locked::Row(row, _) => Slot::stored(row, target.rel.oid),
                    Locked::Deleted => return Ok((None, matched && kind != MATCHED)),
                    Locked::MovedAway => return Err(moved_away(s)),
                    Locked::SelfModified => return Err(self.merged_twice(s, es, at, &to)?),
                    Locked::WouldBlock => {
                        return Err(SqlError::internal("a lock that waits did not wait"));
                    }
                };
                if kind == MATCHED {
                    let Some(again) = self.again(s, es, at, plan, &row)? else {
                        return Ok((None, matched));
                    };
                    matched = self.place.is_some_and(|p| again.row.0[p].is_some())
                        && self.joins(s, es, at, plan, &row)?;
                    if !matched {
                        kind = NOT_MATCHED_BY_SOURCE;
                        let merge = &self.targets[at].merge;
                        if !merge.is_empty(kind) && !merge.is_empty(NOT_MATCHED_BY_TARGET) {
                            self.counts.split += 1;
                        }
                    }
                }
                self.follow(es, at, &id, &place(&row)?);
                (id, old) = (place(&row)?, row);
                continue 'again;
            }
            return Ok((None, matched));
        }
    }

    /// What the statement says for a row of the join with a row of the target, as it sees it.
    pub(super) fn settle_matched(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        plan: &Slot,
        (id, old): (RowId, Option<Slot>),
    ) -> SqlResult<Settled> {
        let merge = &self.targets[0].merge;
        if merge.is_empty(MATCHED) && merge.is_empty(NOT_MATCHED_BY_SOURCE) {
            return Ok(Settled::Nothing);
        }
        let old = old.ok_or_else(|| SqlError::internal("failed to fetch the target tuple"))?;
        let kind = if self.joins(s, es, 0, plan, &old)? { MATCHED } else { NOT_MATCHED_BY_SOURCE };
        for action in 0..self.targets[0].merge.actions[kind].len() {
            let cx = Context::new(es).joined(None, Some(plan)).scan(&old);
            let when = &mut self.targets[0].merge.actions[kind][action];
            if !passes(&mut when.condition, s, &cx)? {
                continue;
            }
            let command = when.command;
            self.merge_action = Some(command);
            if command == CmdType::CmdUpdate {
                self.targets[0].check_views(s, es, WCOKind::WcoRlsMergeUpdateCheck, &old)?;
                let row = self.merged_row(s, 0, (kind, action), &cx, &old)?;
                return self.settle_change(s, es, 0, (id, old, row));
            }
            if command == CmdType::CmdDelete {
                self.targets[0].check_views(s, es, WCOKind::WcoRlsMergeDeleteCheck, &old)?;
                return Ok(Settled::Does(Does::Remove(id, Some(old))));
            }
            return Ok(Settled::Nothing);
        }
        Ok(Settled::Nothing)
    }

    /// What the statement says for a row of the source without a match.
    pub(super) fn settle_not_matched(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        plan: &Slot,
    ) -> SqlResult<Settled> {
        let Some(row) = self.row_not_matched(s, es, plan)? else { return Ok(Settled::Nothing) };
        let mut row = unwritten(&self.targets[0].rel, row);
        self.check_new_row(s, es, 0, &mut row)?;
        self.targets[0].check_overlaps(s, &row.row)?;
        Ok(Settled::Does(Does::Add(row, false)))
    }

    /// Whether a row of the target meets the condition of the join.
    fn joins(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        row: &Slot,
    ) -> SqlResult<bool> {
        let cx = Context::new(es).joined(None, Some(plan)).scan(row);
        passes(&mut self.targets[at].merge.join, s, &cx)
    }

    /// The row an `UPDATE` of a `WHEN` leaves.
    fn merged_row(
        &mut self,
        s: &mut Session,
        at: usize,
        (kind, action): (usize, usize),
        cx: &Context<'_>,
        old: &Slot,
    ) -> SqlResult<Row> {
        let target = &mut self.targets[at];
        let when = &mut target.merge.actions[kind][action];
        let values = when.row(s, cx)?;
        match &when.values {
            Some((_, Some(columns))) => Ok(columns.row(&target.rel, &old.row, &values)),
            _ => Err(SqlError::internal("an update without its columns")),
        }
    }

    #[cold]
    fn merged_twice(
        &self,
        s: &mut Session,
        es: &EState,
        at: usize,
        id: &RowId,
    ) -> SqlResult<SqlError> {
        if self.changed_by_another(s, es, at, id)? {
            return Ok(super::write::changed_by_trigger("updated or deleted"));
        }
        let message = "MERGE command cannot affect row a second time";
        let hint = "Ensure that not more than one source row matches any one target row.";
        Ok(SqlError::new(states::CARDINALITY_VIOLATION, message).hint(hint))
    }

    /// Does what the statement says for a row of the source without a match.
    pub fn merge_not_matched(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        plan: &Slot,
    ) -> SqlResult<Option<Slot>> {
        let Some(row) = self.row_not_matched(s, es, plan)? else { return Ok(None) };
        let returned = self.insert(s, es, self.root, plan, (row, None))?;
        self.counts.merged.0 += 1;
        Ok(returned)
    }

    /// The row that is added for a row of the source without a match, if one is.
    fn row_not_matched(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        plan: &Slot,
    ) -> SqlResult<Option<Row>> {
        let cx = Context::new(es).joined(None, Some(plan));
        for when in &mut self.targets[0].merge.actions[NOT_MATCHED_BY_TARGET] {
            if !passes(&mut when.condition, s, &cx)? {
                continue;
            }
            if when.command != CmdType::CmdInsert {
                return Ok(None);
            }
            let row = when.row(s, &cx)?;
            self.merge_action = Some(CmdType::CmdInsert);
            return Ok(Some(row));
        }
        Ok(None)
    }
}

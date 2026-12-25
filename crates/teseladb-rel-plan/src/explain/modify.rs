//! What a change of rows says of itself: its tables, what it does with a conflict and what became of its rows. Translated from
//! `show_modifytable_info` of commands/explain.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::trigger::TriggerOp;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_exec::foreign::{ForeignChangeExplain, access_of};
use teseladb_rel_exec::has_row_triggers;
use teseladb_rel_nodes::instrument::{Detail, NodeReport};
use teseladb_rel_nodes::{CmdType, LockClauseStrength, ModifyTable, Node, OnConflictAction};

use super::detail::conditions;
use super::node::{Spot, Writer};
use super::title::operation;

/// What is done with a row that is there already.
fn resolution(n: &ModifyTable) -> Option<&'static str> {
    match n.on_conflict_action {
        OnConflictAction::OnconflictNone => None,
        OnConflictAction::OnconflictNothing => Some("NOTHING"),
        OnConflictAction::OnconflictUpdate => Some("UPDATE"),
        OnConflictAction::OnconflictSelect => Some(match n.on_conflict_lock_strength {
            LockClauseStrength::LcsNone => "SELECT",
            LockClauseStrength::LcsForkeyshare => "SELECT FOR KEY SHARE",
            LockClauseStrength::LcsForshare => "SELECT FOR SHARE",
            LockClauseStrength::LcsFornokeyupdate => "SELECT FOR NO KEY UPDATE",
            LockClauseStrength::LcsForupdate => "SELECT FOR UPDATE",
        }),
    }
}

/// The places in the statement of the tables a change has open, once those without rows for it were left out: the first one when
/// all were.
fn tables(n: &ModifyTable, did: &NodeReport) -> SqlResult<Vec<(usize, u32)>> {
    let table = |node: &Node| match node {
        Node::IntItem(at) => u32::try_from(*at).ok(),
        _ => None,
    };
    let all: Option<Vec<u32>> = n.result_relations.iter().map(table).collect();
    let all = all.ok_or_else(|| SqlError::internal("a change has no number for its table"))?;
    Ok(match &did.facts.kept {
        Some(kept) if kept.is_empty() => all.into_iter().take(1).enumerate().collect(),
        Some(kept) => kept.iter().filter_map(|i| Some((*i, *all.get(*i)?))).collect(),
        None => all.into_iter().enumerate().collect(),
    })
}

impl Writer<'_> {
    /// Names the tables that are changed, when they are not just the one of the statement, and asks the wrappers of the foreign
    /// ones what they do.
    fn changed_tables(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        n: &ModifyTable,
        (tables, names): (&[(usize, u32)], bool),
    ) -> SqlResult<()> {
        for (place, at) in tables {
            let entry = self.table(*at)?.0;
            let foreign = (entry.relkind == pg_class::RELKIND_FOREIGN_TABLE).then_some(entry.relid);
            if names {
                self.out.open("Target Table", None, true);
                if self.out.is_text() {
                    let operation = operation(n.operation).unwrap_or("???");
                    self.out.indent_text();
                    self.out.push(if foreign.is_some() { "Foreign " } else { "" });
                    self.out.push(operation);
                }
                self.relation(s, spot.node, *at)?;
                if self.out.is_text() {
                    self.out.push("\n");
                    self.out.indent += 1;
                }
            }
            if let Some(table) = foreign
                && !n.fdw_direct_modify_plans.contains(*place)
            {
                self.foreign_change(s, n, *place, table)?;
            }
            if names {
                if self.out.is_text() {
                    self.out.indent -= 1;
                }
                self.out.close("Target Table", true);
            }
        }
        Ok(())
    }

    /// What the wrapper of a table says of its changes (`ExplainForeignModify`).
    fn foreign_change(
        &mut self,
        s: &mut Session,
        n: &ModifyTable,
        place: usize,
        table: Oid,
    ) -> SqlResult<()> {
        let relation = s.relation(table)?;
        let access = access_of(s, Some(table), Oid::INVALID)?;
        let Some(Node::List(private)) = n.fdw_priv_lists.get(place) else {
            return Err(SqlError::internal("a change has nothing for the wrapper of its table"));
        };
        let has = |lists: &[Node]| matches!(lists.get(place), Some(Node::List(l)) if !l.is_empty());
        let one_by_one = has(&n.returning_lists)
            || has(&n.with_check_option_lists)
            || has_row_triggers(s, &relation, TriggerOp::Insert)?;
        let asked = ForeignChangeExplain {
            relation: &relation,
            operation: n.operation,
            private,
            one_by_one,
            verbose: self.o.verbose,
            costs: self.o.costs,
        };
        let facts = access.explain_change(s, &asked)?;
        self.foreign_facts(&facts);
        Ok(())
    }

    pub(super) fn modify(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        n: &ModifyTable,
    ) -> SqlResult<()> {
        let tables = tables(n, spot.did)?;
        let names = match tables[..] {
            [] => false,
            // One that was left out is not told.
            [(_, only)] => {
                only != n.nominal_relation && spot.did.facts.kept.as_ref() != Some(&Vec::new())
            }
            _ => true,
        };
        if names {
            self.out.open("Target Tables", Some("Target Tables"), false);
        }
        self.changed_tables(s, spot, n, (&tables, names))?;
        if let Some(resolution) = resolution(n) {
            self.conflicts(s, spot, n, resolution)?;
        } else if n.operation == CmdType::CmdMerge && self.o.analyze {
            self.merged(spot);
        }
        if names {
            self.out.close("Target Tables", false);
        }
        Ok(())
    }

    /// The rows the node below gave.
    fn proposed(&self, spot: Spot<'_>) -> f64 {
        let child = spot.plan.lefttree.as_ref().and_then(Node::plan);
        let did = child.and_then(|plan| self.report.nodes.get(&plan.plan_node_id));
        did.map_or(0, |did| did.rows) as f64
    }

    fn conflicts(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        n: &ModifyTable,
        resolution: &str,
    ) -> SqlResult<()> {
        self.out.string("Conflict Resolution", resolution);
        let mut names = Vec::with_capacity(n.arbiter_indexes.len());
        for index in &n.arbiter_indexes {
            if let Node::OidItem(index) = index {
                names.extend(get_rel_name(s, *index)?);
            }
        }
        if !names.is_empty() {
            self.out.list("Conflict Arbiter Indexes", &names);
        }
        let condition = conditions(n.on_conflict_where.as_ref());
        if !condition.is_empty() {
            self.upper_qual(s, spot, "Conflict Filter", &condition)?;
            self.removed_by_conflict(spot.did);
        }
        if self.o.analyze {
            let other = spot.did.facts.second as f64;
            self.out.float("Tuples Inserted", None, self.proposed(spot) - other, 0);
            self.out.float("Conflicting Tuples", None, other, 0);
        }
        Ok(())
    }

    /// What a `MERGE` did with the rows it got.
    fn merged(&mut self, spot: Spot<'_>) {
        let (inserted, updated, deleted) = match spot.did.facts.detail {
            Detail::Merge(inserted, updated, deleted) => (inserted, updated, deleted),
            _ => (0, 0, 0),
        };
        let (inserted, updated, deleted) = (inserted as f64, updated as f64, deleted as f64);
        let total = self.proposed(spot);
        let parts = [
            ("inserted", "Tuples Inserted", inserted),
            ("updated", "Tuples Updated", updated),
            ("deleted", "Tuples Deleted", deleted),
            ("skipped", "Tuples Skipped", total - inserted - updated - deleted),
        ];
        if !self.out.is_text() {
            for (_, label, count) in parts {
                self.out.float(label, None, count, 0);
            }
        } else if total > 0.0 {
            self.out.indent_text();
            self.out.push("Tuples:");
            for (name, _, count) in parts.into_iter().filter(|(_, _, count)| *count > 0.0) {
                self.out.push(&format!(" {name}={count:.0}"));
            }
            self.out.push("\n");
        }
    }
}

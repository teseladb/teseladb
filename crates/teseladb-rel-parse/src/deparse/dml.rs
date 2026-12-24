//! Translated from the commands that change data of utils/adt/ruleutils.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::{get_attname, get_constraint_name};
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{
    CmdType, CoercionForm, LockClauseStrength, MergeAction, MergeMatchKind, Node, OnConflictAction,
    OnConflictExpr, OverridingKind, ParamKind, Query, RTEKind, SubLink, SubLinkType, TargetEntry,
};

use super::from::only;
use super::query::lock_text;
use super::writer::{INDENT_STD, Writer, internal, part};
use crate::analyze::build::strip_implicit_coercions;

fn target(node: &Node) -> SqlResult<&TargetEntry> {
    match node {
        Node::TargetEntry(entry) => Ok(entry),
        other => internal(format!("unrecognized node type: {}", other.tag())),
    }
}

/// What is assigned to a column, under its fields and its subscripts.
fn assigned(mut node: &Node) -> &Node {
    loop {
        let next = match node {
            Node::FieldStore(store) => store.newvals.first(),
            Node::SubscriptingRef(of) => of.refassgnexpr.as_ref(),
            Node::CoerceToDomain(c) if c.coercionformat == CoercionForm::CoerceImplicitCast => {
                c.arg.as_ref()
            }
            _ => None,
        };
        match next {
            Some(next) => node = next,
            None => return strip_implicit_coercions(node),
        }
    }
}

impl<'q> Writer<'q, '_> {
    /// The table a command changes, after its first words.
    fn changed_table(&mut self, query: &'q Query, words: &str) -> SqlResult<Oid> {
        self.with_clause(query)?;
        let space = self.here()?;
        let entry = space.entry(query.result_relation)?;
        self.start();
        self.put(words);
        if query.command_type != CmdType::CmdInsert {
            self.put(only(entry));
        }
        let name = self.relation_name(entry.relid, false)?;
        self.put(&name);
        self.table_alias(&space, query.result_relation, true)?;
        Ok(entry.relid)
    }

    fn column_of(&mut self, table: Oid, number: i16) -> SqlResult<()> {
        let name = get_attname(self.s, table, number, false)?.unwrap_or_default();
        self.quoted(&name);
        Ok(())
    }

    /// The columns of an INSERT; gives the values without their fields and subscripts.
    fn inserted_columns(&mut self, table: Oid, targets: &'q [Node]) -> SqlResult<Vec<&'q Node>> {
        let mut values = Vec::with_capacity(targets.len());
        for node in targets {
            let entry = target(node)?;
            if entry.resjunk {
                continue;
            }
            self.put(if values.is_empty() { "" } else { ", " });
            self.column_of(table, entry.resno)?;
            values.push(self.indirection(part(&entry.expr)?)?);
        }
        Ok(values)
    }

    fn inserted_values(&mut self, values: Vec<&'q Node>) -> SqlResult<()> {
        for (place, value) in values.into_iter().enumerate() {
            self.put(if place > 0 { ", " } else { "" });
            self.alone(value, false)?;
        }
        self.put(")");
        Ok(())
    }

    /// `get_insert_query_def`.
    pub fn insert(&mut self, query: &'q Query) -> SqlResult<()> {
        let mut select = None;
        let mut rows = None;
        for node in &query.rtable {
            let Node::RangeTblEntry(entry) = node else { continue };
            if entry.rtekind == RTEKind::RteSubquery && select.replace(entry).is_some() {
                return internal("too many subquery RTEs in INSERT");
            }
            if entry.rtekind == RTEKind::RteValues && rows.replace(entry).is_some() {
                return internal("too many values RTEs in INSERT");
            }
        }
        if select.is_some() && rows.is_some() {
            return internal("both subquery and values RTEs in INSERT");
        }
        let table = self.changed_table(query, "INSERT INTO ")?;
        self.put(if query.target_list.is_empty() { " " } else { " (" });
        let values = self.inserted_columns(table, &query.target_list)?;
        self.put(if query.target_list.is_empty() { "" } else { ") " });
        self.put(match query.override_ {
            OverridingKind::OverridingNotSet => "",
            OverridingKind::OverridingUserValue => "OVERRIDING USER VALUE ",
            OverridingKind::OverridingSystemValue => "OVERRIDING SYSTEM VALUE ",
        });
        if let Some(select) = select {
            let Some(select) = &select.subquery else {
                return internal("a subquery is missing");
            };
            self.subquery(select, None, false)?;
        } else if let Some(rows) = rows {
            self.values(&rows.values_lists)?;
        } else if values.is_empty() {
            self.put("DEFAULT VALUES");
        } else {
            self.clause("VALUES (", 2);
            self.inserted_values(values)?;
        }
        if let Some(conflict) = &query.on_conflict {
            self.on_conflict(query, conflict, table)?;
        }
        self.returning(query)
    }

    fn on_conflict(
        &mut self,
        query: &'q Query,
        conflict: &'q OnConflictExpr,
        table: Oid,
    ) -> SqlResult<()> {
        self.put(" ON CONFLICT");
        if !conflict.arbiter_elems.is_empty() {
            self.put("(");
            self.list(&conflict.arbiter_elems, false)?;
            self.put(")");
            if let Some(condition) = &conflict.arbiter_where {
                // Here a column cannot go with its table.
                let before = std::mem::replace(&mut self.at.prefix, false);
                self.clause(" WHERE ", 1);
                self.expr(condition, false)?;
                self.at.prefix = before;
            }
        } else if conflict.constraint.is_valid() {
            let name = get_constraint_name(self.s, conflict.constraint)?.ok_or_else(|| {
                let oid = conflict.constraint;
                SqlError::internal(format!("cache lookup failed for constraint {oid}"))
            })?;
            self.put(" ON CONSTRAINT ");
            self.quoted(&name);
        }
        match conflict.action {
            OnConflictAction::OnconflictNone | OnConflictAction::OnconflictNothing => {
                self.put(" DO NOTHING");
                return Ok(());
            }
            OnConflictAction::OnconflictUpdate => {
                self.put(" DO UPDATE SET ");
                self.assignments(query, &conflict.on_conflict_set, table)?;
            }
            OnConflictAction::OnconflictSelect => {
                self.put(" DO SELECT");
                if conflict.lock_strength != LockClauseStrength::LcsNone {
                    self.put(lock_text(conflict.lock_strength)?);
                }
            }
        }
        if let Some(condition) = &conflict.on_conflict_where {
            self.clause(" WHERE ", 1);
            self.expr(condition, false)?;
        }
        Ok(())
    }

    /// `get_update_query_def`.
    pub fn update(&mut self, query: &'q Query) -> SqlResult<()> {
        let table = self.changed_table(query, "UPDATE ")?;
        self.put(" SET ");
        self.assignments(query, &query.target_list, table)?;
        self.sources(query, " FROM ")?;
        self.where_clause(query)?;
        self.returning(query)
    }

    /// `get_update_query_targetlist_def`: the columns and what is assigned to each one. Those that take the columns of a
    /// subquery together go together.
    fn assignments(&mut self, query: &'q Query, targets: &'q [Node], table: Oid) -> SqlResult<()> {
        let mut shared: Vec<(&'q Node, &'q SubLink)> = Vec::new();
        if query.has_sub_links {
            for node in targets {
                let entry = target(node)?;
                if let Some(expr @ Node::SubLink(link)) = &entry.expr
                    && entry.resjunk
                    && link.sub_link_type == SubLinkType::MultiexprSublink
                {
                    shared.push((expr, link));
                }
            }
        }
        let mut shared = shared.into_iter().peekable();
        let mut current: Option<(&'q Node, usize)> = None;
        let mut separator = "";
        for node in targets {
            let entry = target(node)?;
            if entry.resjunk {
                continue;
            }
            self.put(separator);
            separator = ", ";
            let expr = part(&entry.expr)?;
            if current.is_none() && shared.peek().is_some() {
                let is_shared = matches!(assigned(expr), Node::Param(param)
                    if param.paramkind == ParamKind::ParamMultiexpr);
                if let Some((whole, link)) = shared.next_if(|_| is_shared) {
                    let Some(Node::Query(of)) = &link.subselect else {
                        return internal("a subquery is not analyzed");
                    };
                    let shown = |n: &&Node| matches!(n, Node::TargetEntry(entry) if !entry.resjunk);
                    current = Some((whole, of.target_list.iter().filter(shown).count()));
                    self.put("(");
                }
            }
            self.column_of(table, entry.resno)?;
            let mut value = self.indirection(expr)?;
            if let Some((whole, left)) = current {
                if left > 1 {
                    current = Some((whole, left - 1));
                    continue;
                }
                self.put(")");
                value = whole;
                current = None;
            }
            self.put(" = ");
            self.expr(value, false)?;
        }
        Ok(())
    }

    /// `get_delete_query_def`.
    pub fn delete(&mut self, query: &'q Query) -> SqlResult<()> {
        self.changed_table(query, "DELETE FROM ")?;
        self.sources(query, " USING ")?;
        self.where_clause(query)?;
        self.returning(query)
    }

    /// `get_merge_query_def`.
    pub fn merge(&mut self, query: &'q Query) -> SqlResult<()> {
        let table = self.changed_table(query, "MERGE INTO ")?;
        self.sources(query, " USING ")?;
        self.clause(" ON ", 2);
        self.maybe(&query.merge_join_condition, false)?;
        let actions = query.merge_action_list.iter().map(|node| match node {
            Node::MergeAction(action) => Ok(&**action),
            other => internal(format!("unrecognized node type: {}", other.tag())),
        });
        let actions = actions.collect::<SqlResult<Vec<_>>>()?;
        let by_source =
            |a: &&MergeAction| a.match_kind == MergeMatchKind::MergeWhenNotMatchedBySource;
        let by_source = actions.iter().any(by_source);
        for action in actions {
            self.clause(" WHEN ", 2);
            self.put(match action.match_kind {
                MergeMatchKind::MergeWhenMatched => "MATCHED",
                MergeMatchKind::MergeWhenNotMatchedBySource => "NOT MATCHED BY SOURCE",
                MergeMatchKind::MergeWhenNotMatchedByTarget if by_source => "NOT MATCHED BY TARGET",
                MergeMatchKind::MergeWhenNotMatchedByTarget => "NOT MATCHED",
            });
            if let Some(condition) = &action.qual {
                self.clause(" AND ", 3);
                self.expr(condition, false)?;
            }
            self.clause(" THEN ", 3);
            self.merge_action(query, action, table)?;
        }
        self.returning(query)
    }

    fn merge_action(
        &mut self,
        query: &'q Query,
        action: &'q MergeAction,
        table: Oid,
    ) -> SqlResult<()> {
        match action.command_type {
            CmdType::CmdInsert => {
                let targets = &action.target_list;
                self.put(if targets.is_empty() { "INSERT" } else { "INSERT (" });
                let values = self.inserted_columns(table, targets)?;
                self.put(if targets.is_empty() { "" } else { ")" });
                self.put(match action.override_ {
                    OverridingKind::OverridingNotSet => "",
                    OverridingKind::OverridingUserValue => " OVERRIDING USER VALUE",
                    OverridingKind::OverridingSystemValue => " OVERRIDING SYSTEM VALUE",
                });
                if values.is_empty() {
                    self.put(" DEFAULT VALUES");
                    return Ok(());
                }
                self.clause(" VALUES (", 4);
                self.inserted_values(values)
            }
            CmdType::CmdUpdate => {
                self.put("UPDATE SET ");
                self.assignments(query, &action.target_list, table)
            }
            CmdType::CmdDelete => {
                self.put("DELETE");
                Ok(())
            }
            CmdType::CmdNothing => {
                self.put("DO NOTHING");
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// `get_utility_query_def`: the only command of another kind that a rule can run.
    pub fn utility(&mut self, query: &'q Query) -> SqlResult<()> {
        let Some(Node::NotifyStmt(notify)) = &query.utility_stmt else {
            return internal("unexpected utility statement type");
        };
        self.keyword("", 0, INDENT_STD, 1);
        self.put("NOTIFY ");
        self.quoted(notify.conditionname.as_deref().unwrap_or_default());
        if let Some(payload) = &notify.payload {
            self.put(", ");
            self.literal(payload);
        }
        Ok(())
    }
}

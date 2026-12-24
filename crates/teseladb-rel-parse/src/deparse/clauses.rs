//! Translated from the lists, the orders and the windows of utils/adt/ruleutils.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::typcache;
use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    FRAMEOPTION_BETWEEN, FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_OFFSET_FOLLOWING,
    FRAMEOPTION_END_OFFSET_PRECEDING, FRAMEOPTION_END_UNBOUNDED_FOLLOWING,
    FRAMEOPTION_EXCLUDE_CURRENT_ROW, FRAMEOPTION_EXCLUDE_GROUP, FRAMEOPTION_EXCLUDE_TIES,
    FRAMEOPTION_GROUPS, FRAMEOPTION_NONDEFAULT, FRAMEOPTION_RANGE, FRAMEOPTION_ROWS,
    FRAMEOPTION_START_CURRENT_ROW, FRAMEOPTION_START_OFFSET_FOLLOWING,
    FRAMEOPTION_START_OFFSET_PRECEDING, FRAMEOPTION_START_UNBOUNDED_PRECEDING, GroupingSetKind,
    Node, Query, TargetEntry, WindowClause,
};

use super::query::sort_clause;
use super::space::Name;
use super::writer::{INDENT_VAR, Writer, internal, part};

/// `get_sortgroupref_tle`.
fn target_of(targets: &[Node], reference: u32) -> SqlResult<&TargetEntry> {
    let found = targets.iter().find_map(|node| match node {
        Node::TargetEntry(entry) if entry.ressortgroupref == reference => Some(&**entry),
        _ => None,
    });
    match found {
        Some(entry) => Ok(entry),
        None => internal("ORDER/GROUP BY expression not found in targetlist"),
    }
}

impl<'q> Writer<'q, '_> {
    /// Puts a part that was written apart, in a new line if this one gets too long.
    pub fn place(&mut self, text: &str, may_break: bool, always: bool) {
        if self.at.flags.indent && self.at.wrap >= 0 {
            if text.starts_with('\n') {
                self.trim();
            } else if may_break {
                let line = self.out.len() - self.out.rfind('\n').map_or(0, |at| at + 1);
                let too_long = usize::try_from(self.at.wrap).is_ok_and(|w| line + text.len() > w);
                if always || too_long {
                    self.clause("", INDENT_VAR);
                }
            }
        }
        self.put(text);
    }

    /// `get_target_list`.
    pub fn target_list(&mut self, targets: &'q [Node]) -> SqlResult<()> {
        let mut before_was_long = false;
        let shown = targets.iter().filter_map(|node| match node {
            Node::TargetEntry(entry) if !entry.resjunk => Some(entry),
            _ => None,
        });
        for (place, entry) in shown.enumerate() {
            self.put(if place > 0 { ", " } else { " " });
            let column = self.at.result.as_ref().and_then(|desc| desc.attributes.get(place));
            let name = column.map(|a| a.name.to_string()).or_else(|| entry.resname.clone());
            let text = self.apart(|w| {
                // The name it would have on its own.
                let own: Name = match &entry.expr {
                    Some(Node::Var(var)) => w.variable(var, 0, true)?,
                    expr => {
                        w.maybe(expr, true)?;
                        (!w.at.names_visible).then(|| Rc::from("?column?"))
                    }
                };
                if let Some(name) = name.filter(|name| own.as_deref() != Some(name)) {
                    w.put(" AS ");
                    w.quoted(&name);
                }
                Ok(())
            })?;
            self.place(&text, place > 0, before_was_long);
            before_was_long = text.strip_prefix('\n').unwrap_or(&text).contains('\n');
        }
        Ok(())
    }

    /// `get_returning_clause`.
    pub fn returning(&mut self, query: &'q Query) -> SqlResult<()> {
        if query.returning_list.is_empty() {
            return Ok(());
        }
        self.clause(" RETURNING", 1);
        let old = query.returning_old_alias.as_deref().filter(|name| *name != "old");
        let new = query.returning_new_alias.as_deref().filter(|name| *name != "new");
        let mut separator = " WITH (";
        for (word, name) in [("OLD AS ", old), ("NEW AS ", new)] {
            let Some(name) = name else { continue };
            self.put(separator);
            self.put(word);
            self.quoted(name);
            separator = ", ";
        }
        self.put(if old.or(new).is_some() { ")" } else { "" });
        self.target_list(&query.returning_list)
    }

    /// `get_rule_sortgroupclause`: a column to sort or to group by.
    fn sort_target(
        &mut self,
        reference: u32,
        targets: &'q [Node],
        numbers: bool,
    ) -> SqlResult<&'q TargetEntry> {
        let entry = target_of(targets, reference)?;
        match &entry.expr {
            _ if numbers => self.put(&entry.resno.to_string()),
            None => {}
            // With its type it is not taken for the number of a column.
            Some(Node::Const(value)) => self.constant(value, 1)?,
            Some(Node::Var(var)) => {
                let before = std::mem::replace(&mut self.at.in_order_by, true);
                self.variable(var, 0, false)?;
                self.at.in_order_by = before;
            }
            Some(expr) => {
                // A call that is written `f(x)` has parentheses here too: a type could be written like it.
                let needed = self.at.flags.paren
                    || matches!(
                        expr,
                        Node::FuncExpr(_)
                            | Node::Aggref(_)
                            | Node::WindowFunc(_)
                            | Node::JsonConstructorExpr(_)
                    );
                self.put(if needed { "(" } else { "" });
                self.expr(expr, true)?;
                self.put(if needed { ")" } else { "" });
            }
        }
        Ok(entry)
    }

    /// Some columns to group by.
    pub fn sort_list(&mut self, clauses: &[Node], targets: &'q [Node]) -> SqlResult<()> {
        for (place, node) in clauses.iter().enumerate() {
            self.put(if place > 0 { ", " } else { "" });
            self.sort_target(sort_clause(node)?.tle_sort_group_ref, targets, false)?;
        }
        Ok(())
    }

    /// `get_rule_groupingset`.
    pub fn grouping_set(&mut self, node: &Node, targets: &'q [Node], bare: bool) -> SqlResult<()> {
        let Node::GroupingSet(set) = node else {
            return internal(format!("unrecognized node type: {}", node.tag()));
        };
        self.s.check_stack()?;
        let bare_inside = match set.kind {
            GroupingSetKind::GroupingSetEmpty => {
                self.put("()");
                return Ok(());
            }
            GroupingSetKind::GroupingSetSimple => {
                let bare = bare && set.content.len() == 1;
                self.put(if bare { "" } else { "(" });
                for (place, reference) in set.content.iter().enumerate() {
                    let Node::IntItem(reference) = reference else {
                        return internal(format!("unrecognized node type: {}", reference.tag()));
                    };
                    self.put(if place > 0 { ", " } else { "" });
                    self.sort_target(*reference as u32, targets, false)?;
                }
                self.put(if bare { "" } else { ")" });
                return Ok(());
            }
            GroupingSetKind::GroupingSetRollup => {
                self.put("ROLLUP(");
                true
            }
            GroupingSetKind::GroupingSetCube => {
                self.put("CUBE(");
                true
            }
            GroupingSetKind::GroupingSetSets => {
                self.put("GROUPING SETS (");
                false
            }
        };
        for (place, inner) in set.content.iter().enumerate() {
            self.put(if place > 0 { ", " } else { "" });
            self.grouping_set(inner, targets, bare_inside)?;
        }
        self.put(")");
        Ok(())
    }

    /// `get_rule_orderby`.
    pub fn order_by(
        &mut self,
        clauses: &[Node],
        targets: &'q [Node],
        numbers: bool,
    ) -> SqlResult<()> {
        for (place, node) in clauses.iter().enumerate() {
            let clause = sort_clause(node)?;
            self.put(if place > 0 { ", " } else { "" });
            let entry = self.sort_target(clause.tle_sort_group_ref, targets, numbers)?;
            let of = expr_type(self.s, part(&entry.expr)?)?;
            let usual = typcache::lookup(self.s, of)?;
            if clause.sortop == usual.lt_opr {
                self.put(if clause.nulls_first { " NULLS FIRST" } else { "" });
            } else if clause.sortop == usual.gt_opr {
                self.put(if clause.nulls_first { " DESC" } else { " DESC NULLS LAST" });
            } else {
                let name = self.operator_name(clause.sortop, of, of)?;
                self.put(&format!(" USING {name}"));
                // What is usual for this operator is not known to who reads it.
                self.put(if clause.nulls_first { " NULLS FIRST" } else { " NULLS LAST" });
            }
        }
        Ok(())
    }

    /// `get_rule_windowclause`: the windows with a name.
    pub fn window_clause(&mut self, query: &'q Query) -> SqlResult<()> {
        let mut first = true;
        for node in &query.window_clause {
            let Node::WindowClause(window) = node else {
                return internal(format!("unrecognized node type: {}", node.tag()));
            };
            let Some(name) = &window.name else { continue };
            if first {
                self.clause(" WINDOW ", 1);
            } else {
                self.put(", ");
            }
            first = false;
            self.quoted(name);
            self.put(" AS ");
            self.window(window, &query.target_list)?;
        }
        Ok(())
    }

    /// `get_rule_windowspec`.
    pub fn window(&mut self, window: &'q WindowClause, targets: &'q [Node]) -> SqlResult<()> {
        self.put("(");
        let mut separator = "";
        if let Some(name) = &window.refname {
            self.quoted(name);
            separator = " ";
        } else if !window.partition_clause.is_empty() {
            self.put("PARTITION BY ");
            self.sort_list(&window.partition_clause, targets)?;
            separator = " ";
        }
        if !window.order_clause.is_empty() && !window.copied_order {
            self.put(separator);
            self.put("ORDER BY ");
            self.order_by(&window.order_clause, targets, false)?;
            separator = " ";
        }
        if window.frame_options & FRAMEOPTION_NONDEFAULT != 0 {
            self.put(separator);
            self.frame(window.frame_options, &window.start_offset, &window.end_offset)?;
        }
        self.put(")");
        Ok(())
    }

    /// `get_window_frame_options`.
    pub fn frame(
        &mut self,
        options: i32,
        start: &'q Option<Node>,
        end: &'q Option<Node>,
    ) -> SqlResult<()> {
        let has = |bit: i32| options & bit != 0;
        if !has(FRAMEOPTION_NONDEFAULT) {
            return Ok(());
        }
        if has(FRAMEOPTION_RANGE) {
            self.put("RANGE ");
        } else if has(FRAMEOPTION_ROWS) {
            self.put("ROWS ");
        } else if has(FRAMEOPTION_GROUPS) {
            self.put("GROUPS ");
        }
        self.put(if has(FRAMEOPTION_BETWEEN) { "BETWEEN " } else { "" });
        if has(FRAMEOPTION_START_UNBOUNDED_PRECEDING) {
            self.put("UNBOUNDED PRECEDING");
        } else if has(FRAMEOPTION_START_CURRENT_ROW) {
            self.put("CURRENT ROW");
        } else {
            self.maybe(start, false)?;
            if has(FRAMEOPTION_START_OFFSET_PRECEDING) {
                self.put(" PRECEDING");
            } else if has(FRAMEOPTION_START_OFFSET_FOLLOWING) {
                self.put(" FOLLOWING");
            }
        }
        if has(FRAMEOPTION_BETWEEN) {
            self.put(" AND ");
            if has(FRAMEOPTION_END_UNBOUNDED_FOLLOWING) {
                self.put("UNBOUNDED FOLLOWING");
            } else if has(FRAMEOPTION_END_CURRENT_ROW) {
                self.put("CURRENT ROW");
            } else {
                self.maybe(end, false)?;
                if has(FRAMEOPTION_END_OFFSET_PRECEDING) {
                    self.put(" PRECEDING");
                } else if has(FRAMEOPTION_END_OFFSET_FOLLOWING) {
                    self.put(" FOLLOWING");
                }
            }
        }
        if has(FRAMEOPTION_EXCLUDE_CURRENT_ROW) {
            self.put(" EXCLUDE CURRENT ROW");
        } else if has(FRAMEOPTION_EXCLUDE_GROUP) {
            self.put(" EXCLUDE GROUP");
        } else if has(FRAMEOPTION_EXCLUDE_TIES) {
            self.put(" EXCLUDE TIES");
        }
        Ok(())
    }
}

//! Translated from get_query_def and the parts of a SELECT of utils/adt/ruleutils.c of the reference (see NOTICE): the text
//! of a query.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::BOOLOID;
use teseladb_rel_core::{SqlResult, TupleDesc};
use teseladb_rel_nodes::{
    CTECycleClause, CTEMaterialize, CTESearchClause, CmdType, CommonTableExpr, Const, LimitOption,
    LockClauseStrength, LockWaitPolicy, Node, Query, RTEKind, RangeTblEntry, SetOperation,
    SetOperationStmt, SortGroupClause,
};

use super::space::{Space, entry_of};
use super::writer::{Context, INDENT_STD, Writer, internal};

/// `get_lock_clause_strength`.
pub(super) fn lock_text(strength: LockClauseStrength) -> SqlResult<&'static str> {
    Ok(match strength {
        LockClauseStrength::LcsNone => return internal("unrecognized LockClauseStrength 0"),
        LockClauseStrength::LcsForkeyshare => " FOR KEY SHARE",
        LockClauseStrength::LcsForshare => " FOR SHARE",
        LockClauseStrength::LcsFornokeyupdate => " FOR NO KEY UPDATE",
        LockClauseStrength::LcsForupdate => " FOR UPDATE",
    })
}

pub(super) fn sort_clause(node: &Node) -> SqlResult<&SortGroupClause> {
    match node {
        Node::SortGroupClause(clause) => Ok(clause),
        other => internal(format!("unrecognized node type: {}", other.tag())),
    }
}

/// Whether the mark of a cycle is the usual one, `true` and `false`.
fn is_usual_mark(value: &Option<Node>, usual: bool) -> bool {
    let is = |c: &Const| {
        let value = c.constvalue.as_ref().and_then(|v| v.as_bool().ok());
        c.consttype == BOOLOID && value == Some(usual)
    };
    matches!(value, Some(Node::Const(value)) if is(value))
}

/// `get_simple_values_rte`: the only thing a query does is to give some rows that are written in it.
fn only_values<'q>(query: &'q Query, result: Option<&TupleDesc>) -> Option<&'q RangeTblEntry> {
    let mut found = None;
    for node in &query.rtable {
        let Node::RangeTblEntry(entry) = node else { return None };
        match entry.rtekind {
            RTEKind::RteValues if entry.in_from_cl && found.is_none() => found = Some(&**entry),
            // In a rule there are also those of the old and the new row.
            RTEKind::RteRelation if !entry.in_from_cl => {}
            _ => return None,
        }
    }
    let values = found?;
    // The names of the columns cannot be other ones.
    let names = &values.eref.as_ref()?.colnames;
    if names.len() != query.target_list.len() {
        return None;
    }
    for (place, (node, name)) in query.target_list.iter().zip(names).enumerate() {
        let Node::TargetEntry(entry) = node else { return None };
        let column = result.and_then(|desc| desc.attributes.get(place));
        let own = column.map(|a| &*a.name).or(entry.resname.as_deref());
        if entry.resjunk || own.is_none() || own != name.as_string() {
            return None;
        }
    }
    Some(values)
}

impl<'q> Writer<'q, '_> {
    /// A query inside what is being written.
    pub fn subquery(
        &mut self,
        query: &'q Query,
        result: Option<Rc<TupleDesc>>,
        names_visible: bool,
    ) -> SqlResult<()> {
        self.query(query, result, names_visible, !self.at.spaces.is_empty())
    }

    /// `get_query_def`. The query has its locks and its `GROUP BY` ready, as `prepared` leaves it.
    pub fn query(
        &mut self,
        query: &'q Query,
        result: Option<Rc<TupleDesc>>,
        names_visible: bool,
        inside: bool,
    ) -> SqlResult<()> {
        self.s.check()?;
        self.s.check_stack()?;
        let tables = query.rtable.len() - usize::from(query.has_group_rte).min(query.rtable.len());
        let mut spaces = self.at.spaces.clone();
        spaces.push(Rc::new(Space::of_query(self.s, query, &spaces)?));
        let at = Context {
            result: result.filter(|_| query.command_type == CmdType::CmdSelect),
            flags: self.at.flags,
            wrap: self.at.wrap,
            indent: self.at.indent,
            // With only one table its name says nothing.
            prefix: inside || tables != 1,
            names_visible,
            ..Context::new(spaces)
        };
        self.within(at, |w| match query.command_type {
            CmdType::CmdSelect => w.select(query),
            CmdType::CmdUpdate => w.update(query),
            CmdType::CmdInsert => w.insert(query),
            CmdType::CmdDelete => w.delete(query),
            CmdType::CmdMerge => w.merge(query),
            CmdType::CmdNothing => {
                w.put("NOTHING");
                Ok(())
            }
            CmdType::CmdUtility => w.utility(query),
            CmdType::CmdUnknown => internal("unrecognized query command type: 0"),
        })
    }

    /// The first line of a command, which is not inside anything.
    pub fn start(&mut self) {
        if self.at.flags.indent {
            self.at.indent += INDENT_STD;
            self.put(" ");
        }
    }

    /// Some names between parentheses or after a word.
    pub fn names(&mut self, names: &[Node]) {
        for (place, name) in names.iter().enumerate() {
            self.put(if place > 0 { ", " } else { "" });
            self.quoted(name.as_string().unwrap_or_default());
        }
    }

    /// `get_values_def`.
    pub fn values(&mut self, rows: &'q [Node]) -> SqlResult<()> {
        self.put("VALUES ");
        for (place, row) in rows.iter().enumerate() {
            let Node::List(row) = row else {
                return internal(format!("unrecognized node type: {}", row.tag()));
            };
            self.put(if place > 0 { ", (" } else { "(" });
            for (place, value) in row.iter().enumerate() {
                self.put(if place > 0 { "," } else { "" });
                self.alone(value, false)?;
            }
            self.put(")");
        }
        Ok(())
    }

    /// `get_with_clause`.
    pub fn with_clause(&mut self, query: &'q Query) -> SqlResult<()> {
        if query.cte_list.is_empty() {
            return Ok(());
        }
        self.start();
        self.put(if query.has_recursive { "WITH RECURSIVE " } else { "WITH " });
        for (place, node) in query.cte_list.iter().enumerate() {
            let Node::CommonTableExpr(cte) = node else {
                return internal(format!("unrecognized node type: {}", node.tag()));
            };
            self.put(if place > 0 { ", " } else { "" });
            self.common_table(cte)?;
        }
        if self.at.flags.indent {
            self.at.indent -= INDENT_STD;
            self.keyword("", 0, 0, 0);
        } else {
            self.put(" ");
        }
        Ok(())
    }

    fn common_table(&mut self, cte: &'q CommonTableExpr) -> SqlResult<()> {
        self.quoted(cte.ctename.as_deref().unwrap_or_default());
        if !cte.aliascolnames.is_empty() {
            self.put("(");
            self.names(&cte.aliascolnames);
            self.put(")");
        }
        self.put(match cte.ctematerialized {
            CTEMaterialize::CTEMaterializeDefault => " AS (",
            CTEMaterialize::CTEMaterializeAlways => " AS MATERIALIZED (",
            CTEMaterialize::CTEMaterializeNever => " AS NOT MATERIALIZED (",
        });
        let Some(Node::Query(query)) = &cte.ctequery else {
            return internal("a WITH query is not analyzed");
        };
        self.keyword("", 0, 0, 0);
        self.subquery(query, None, true)?;
        self.keyword("", 0, 0, 0);
        self.put(")");
        if let Some(search) = &cte.search_clause {
            self.search(search);
        }
        match &cte.cycle_clause {
            Some(cycle) => self.cycle(cycle),
            None => Ok(()),
        }
    }

    fn search(&mut self, search: &CTESearchClause) {
        let order = if search.search_breadth_first { "BREADTH" } else { "DEPTH" };
        self.put(&format!(" SEARCH {order} FIRST BY "));
        self.names(&search.search_col_list);
        self.put(" SET ");
        self.quoted(search.search_seq_column.as_deref().unwrap_or_default());
    }

    fn cycle(&mut self, cycle: &'q CTECycleClause) -> SqlResult<()> {
        self.put(" CYCLE ");
        self.names(&cycle.cycle_col_list);
        self.put(" SET ");
        self.quoted(cycle.cycle_mark_column.as_deref().unwrap_or_default());
        let (value, other) = (&cycle.cycle_mark_value, &cycle.cycle_mark_default);
        if !is_usual_mark(value, true) || !is_usual_mark(other, false) {
            self.put(" TO ");
            self.maybe(value, false)?;
            self.put(" DEFAULT ");
            self.maybe(other, false)?;
        }
        self.put(" USING ");
        self.quoted(cycle.cycle_path_column.as_deref().unwrap_or_default());
        Ok(())
    }

    /// A part of a query that starts its own line.
    pub fn clause(&mut self, word: &str, plus: i32) {
        self.keyword(word, -INDENT_STD, INDENT_STD, plus);
    }

    /// `get_select_query_def`.
    fn select(&mut self, query: &'q Query) -> SqlResult<()> {
        self.with_clause(query)?;
        self.at.targets = &query.target_list;
        self.at.windows = &query.window_clause;
        match &query.set_operations {
            Some(node) => self.set_operation(node, query)?,
            None => self.basic_select(query)?,
        }
        if !query.sort_clause.is_empty() {
            self.clause(" ORDER BY ", 1);
            // The names of the columns of a UNION are of its first query: a number is always right.
            let numbers = query.set_operations.is_some();
            self.order_by(&query.sort_clause, &query.target_list, numbers)?;
        }
        if let Some(offset) = &query.limit_offset {
            self.clause(" OFFSET ", 0);
            self.expr(offset, false)?;
        }
        if let Some(count) = &query.limit_count {
            if query.limit_option == LimitOption::LimitOptionWithTies {
                self.clause(" FETCH FIRST ", 0);
                // What is not a number needs the parentheses.
                self.put("(");
                self.expr(count, false)?;
                self.put(") ROWS WITH TIES");
            } else {
                self.clause(" LIMIT ", 0);
                match count {
                    Node::Const(count) if count.constvalue.is_none() => self.put("ALL"),
                    count => self.expr(count, false)?,
                }
            }
        }
        if query.has_for_update {
            self.locks(query)?;
        }
        Ok(())
    }

    fn locks(&mut self, query: &Query) -> SqlResult<()> {
        for node in &query.row_marks {
            let Node::RowMarkClause(mark) = node else { continue };
            // Those that come from outside are of the query outside.
            if mark.pushed_down {
                continue;
            }
            self.clause(lock_text(mark.strength)?, 0);
            let name = self.here()?.name(i32::try_from(mark.rti).unwrap_or(0));
            self.put(" OF ");
            self.quoted(name.as_deref().unwrap_or_default());
            self.put(match mark.wait_policy {
                LockWaitPolicy::LockWaitBlock => "",
                LockWaitPolicy::LockWaitSkip => " SKIP LOCKED",
                LockWaitPolicy::LockWaitError => " NOWAIT",
            });
        }
        Ok(())
    }

    /// `get_basic_select_query`.
    fn basic_select(&mut self, query: &'q Query) -> SqlResult<()> {
        self.start();
        let result = self.at.result.clone();
        if let Some(values) = only_values(query, result.as_deref()) {
            return self.values(&values.values_lists);
        }
        self.put(if query.is_return { "RETURN" } else { "SELECT" });
        if query.has_distinct_on {
            self.put(" DISTINCT ON (");
            self.sort_list(&query.distinct_clause, &query.target_list)?;
            self.put(")");
        } else if !query.distinct_clause.is_empty() {
            self.put(" DISTINCT");
        }
        self.target_list(&query.target_list)?;
        self.sources(query, " FROM ")?;
        self.where_clause(query)?;
        if !query.group_clause.is_empty() || !query.grouping_sets.is_empty() {
            self.clause(" GROUP BY ", 1);
            self.put(if query.group_distinct { "DISTINCT " } else { "" });
            let before = std::mem::replace(&mut self.at.in_group_by, true);
            if query.grouping_sets.is_empty() {
                self.sort_list(&query.group_clause, &query.target_list)?;
            }
            for (place, set) in query.grouping_sets.iter().enumerate() {
                self.put(if place > 0 { ", " } else { "" });
                self.grouping_set(set, &query.target_list, true)?;
            }
            self.at.in_group_by = before;
        }
        if let Some(having) = &query.having_qual {
            self.clause(" HAVING ", 0);
            self.expr(having, false)?;
        }
        self.window_clause(query)
    }

    pub fn where_clause(&mut self, query: &'q Query) -> SqlResult<()> {
        match query.jointree.as_ref().and_then(|from| from.quals.as_ref()) {
            Some(condition) => {
                self.clause(" WHERE ", 1);
                self.expr(condition, false)
            }
            None => Ok(()),
        }
    }

    /// `get_setop_query`: the queries that a UNION, an INTERSECT or an EXCEPT joins.
    fn set_operation(&mut self, node: &'q Node, query: &'q Query) -> SqlResult<()> {
        self.s.check()?;
        self.s.check_stack()?;
        let operation: &'q SetOperationStmt = match node {
            Node::SetOperationStmt(operation) => operation,
            Node::RangeTblRef(table) => {
                let entry = entry_of(&query.rtable, table.rtindex)?;
                let Some(own) = &entry.subquery else {
                    return internal("a query of a set operation is missing");
                };
                let needed = !own.cte_list.is_empty()
                    || !own.sort_clause.is_empty()
                    || !own.row_marks.is_empty()
                    || own.limit_offset.is_some()
                    || own.limit_count.is_some()
                    || own.set_operations.is_some();
                self.put(if needed { "(" } else { "" });
                let result = self.at.result.clone();
                self.subquery(own, result, self.at.names_visible)?;
                self.put(if needed { ")" } else { "" });
                return Ok(());
            }
            other => return internal(format!("unrecognized node type: {}", other.tag())),
        };
        let (Some(left), Some(right)) = (&operation.larg, &operation.rarg) else {
            return internal("a set operation lacks a query");
        };
        // `a UNION b UNION c` is `(a UNION b) UNION c`.
        let needed = matches!(left, Node::SetOperationStmt(inner)
            if inner.op != operation.op || inner.all != operation.all);
        if needed {
            self.put("(");
            self.keyword("", INDENT_STD, 0, 0);
        }
        self.set_operation(left, query)?;
        if needed {
            self.keyword(") ", -INDENT_STD, 0, 0);
        } else if self.at.flags.indent {
            self.keyword("", 0, 0, 0);
        } else {
            self.put(" ");
        }
        self.put(match operation.op {
            SetOperation::SetopUnion => "UNION ",
            SetOperation::SetopIntersect => "INTERSECT ",
            SetOperation::SetopExcept => "EXCEPT ",
            SetOperation::SetopNone => return internal("unrecognized set op: 0"),
        });
        self.put(if operation.all { "ALL " } else { "" });
        let needed = matches!(right, Node::SetOperationStmt(_));
        let deeper = if needed { INDENT_STD } else { 0 };
        self.put(if needed { "(" } else { "" });
        self.keyword("", deeper, 0, 0);
        // The names of the columns are those of the first query.
        let before = std::mem::replace(&mut self.at.names_visible, false);
        self.set_operation(right, query)?;
        self.at.names_visible = before;
        if self.at.flags.indent {
            self.at.indent -= deeper;
        }
        if needed {
            self.keyword(")", 0, 0, 0);
        }
        Ok(())
    }
}

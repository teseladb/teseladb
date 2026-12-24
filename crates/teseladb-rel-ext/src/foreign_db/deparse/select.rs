//! The `SELECT` that reads a table, a join or a step above the joins.

use teseladb_rel_catalog::lsyscache::get_opfamily_member_for_cmptype;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{CmdType, JoinType, LockClauseStrength, Node};
use teseladb_rel_plan::info::clause::PathKey;
use teseladb_rel_plan::info::rel::RelKind;
use teseladb_rel_plan::info::target::{entry, make_entry};
use teseladb_rel_plan::info::{Planner, RelId, RinfoId, RootId};
use teseladb_rel_plan::util::expr::expr_type;
use teseladb_rel_plan::util::var::{Pull, PullFlags, pull_var_clause, pull_var_clauses};

use super::super::info::info;
use super::expr::Deparser;
use super::modes::portably;
use super::ship::{find_member, find_member_of_target};
use super::table::{List, relation_name, target_list};

/// What a `SELECT` has besides its relation.
#[derive(Clone, Debug, Default)]
pub struct Select {
    /// The columns that have to come; of a table, those of its `attrs_used`.
    pub tlist: Vec<Node>,
    /// The conditions: of a step above the joins, those on its groups.
    pub conditions: Vec<Node>,
    /// The order of its rows.
    pub pathkeys: Vec<PathKey>,
    /// Whether that order is the last step of the query.
    pub has_final_sort: bool,
    /// Whether it has the limit of the query.
    pub has_limit: bool,
}

/// A statement for the other server.
#[derive(Clone, Debug, Default)]
pub struct Statement {
    /// Its text.
    pub sql: String,
    /// The numbers of the columns that come.
    pub retrieved: Vec<i32>,
    /// The values this side has to send with it.
    pub params: Vec<Node>,
}

/// `deparseSelectStmtForRel`. Without `with_params` it is a statement to ask only for its cost.
pub fn select(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    what: &Select,
    with_params: bool,
) -> SqlResult<Statement> {
    let mut d = Deparser::new(p, root, rel, with_params.then(Vec::new));
    let retrieved = d.select(what, false)?;
    Ok(Statement { sql: d.sql, retrieved, params: d.params.unwrap_or_default() })
}

/// `get_jointype_name`.
pub fn join_name(kind: JoinType) -> SqlResult<&'static str> {
    Ok(match kind {
        JoinType::JoinInner => "INNER",
        JoinType::JoinLeft => "LEFT",
        JoinType::JoinRight => "RIGHT",
        JoinType::JoinFull => "FULL",
        JoinType::JoinSemi => "SEMI",
        kind => {
            return Err(SqlError::internal(format!("unsupported join type {}", kind as i32)));
        }
    })
}

/// `build_tlist_to_deparse`: the columns that have to come of a join or of a step above.
pub fn tlist_to_deparse(p: &Planner<'_>, rel: RelId) -> SqlResult<Vec<Node>> {
    let kept = info(p, rel)?;
    if p.st[rel].kind == RelKind::Upper {
        return Ok(kept.grouped_tlist.clone());
    }
    let flags = PullFlags { placeholders: Pull::Recurse, ..PullFlags::default() };
    let mut found = pull_var_clauses(&p.st[rel].reltarget.exprs, flags)?;
    for rinfo in &kept.local_conds {
        found.extend(pull_var_clause(&p.st[*rinfo].clause, flags)?);
    }
    let mut tlist = Vec::new();
    add_to_flat_tlist(&mut tlist, found);
    Ok(tlist)
}

/// `add_to_flat_tlist`: adds the expressions that are not there yet.
pub fn add_to_flat_tlist(tlist: &mut Vec<Node>, exprs: impl IntoIterator<Item = Node>) {
    for expr in exprs {
        if !tlist.iter().filter_map(entry).any(|e| e.expr.as_ref() == Some(&expr)) {
            tlist.push(make_entry(expr, tlist.len() + 1, None, false).into());
        }
    }
}

impl Deparser<'_, '_> {
    pub(super) fn clauses(&self, rinfos: &[RinfoId]) -> Vec<Node> {
        rinfos.iter().map(|r| self.p.st[*r].clause.clone()).collect()
    }

    /// Writes about another relation and gives the text apart.
    fn within<T>(
        &mut self,
        rel: RelId,
        f: impl FnOnce(&mut Self) -> SqlResult<T>,
    ) -> SqlResult<(String, T)> {
        let sql = std::mem::take(&mut self.sql);
        let before = (self.rel, self.scan);
        (self.rel, self.scan) = (rel, rel);
        let result = f(self);
        (self.rel, self.scan) = before;
        let text = std::mem::replace(&mut self.sql, sql);
        Ok((text, result?))
    }

    pub(super) fn portably(&mut self, f: impl FnOnce(&mut Self) -> SqlResult<()>) -> SqlResult<()> {
        portably(self, |d| &mut *d.p.s, f)
    }

    fn select(&mut self, what: &Select, is_subquery: bool) -> SqlResult<Vec<i32>> {
        let rel = self.rel;
        let kept = info(self.p, rel)?;
        let is_upper = self.p.st[rel].kind == RelKind::Upper;
        self.scan = if is_upper { kept.outer()? } else { rel };
        self.put("SELECT ");
        let mut retrieved = Vec::new();
        if is_subquery {
            let target = self.p.st[rel].reltarget.clone();
            self.exprs(&target.exprs)?;
            if target.exprs.is_empty() {
                self.put("NULL");
            }
        } else if self.p.st[rel].is_simple() {
            let varno = self.p.st[rel].relid;
            let table = self.p.st[self.root].rte(varno)?.relid;
            let table = self.p.s.relation(table)?;
            let used = &kept.attrs_used;
            retrieved = target_list(self.p.s, &mut self.sql, varno, &table, used, List::Select)?;
        } else {
            retrieved = self.explicit_target_list(&what.tlist, false)?;
        }
        // The conditions of a step above are on its groups: those of the rows are of its input.
        let on_rows = if is_upper {
            let input = info(self.p, self.scan)?;
            self.clauses(&input.remote_conds)
        } else {
            what.conditions.clone()
        };
        self.put(" FROM ");
        let is_join = self.qualifies();
        let (from, more) = self.from(self.scan, is_join, None, &mut Vec::new())?;
        self.put(&from);
        self.filter(&on_rows, &more)?;
        if is_upper {
            self.group_by(&what.tlist)?;
            if !what.conditions.is_empty() {
                self.put(" HAVING ");
                self.conditions(&what.conditions)?;
            }
        }
        if !what.pathkeys.is_empty() {
            self.portably(|d| d.order_by(&what.pathkeys, what.has_final_sort))?;
        }
        if what.has_limit {
            self.portably(Self::limit)?;
        }
        self.locks()?;
        Ok(retrieved)
    }

    /// `deparseExplicitTargetList`.
    pub(super) fn explicit_target_list(
        &mut self,
        tlist: &[Node],
        is_returning: bool,
    ) -> SqlResult<Vec<i32>> {
        let exprs: Vec<&Node> =
            tlist.iter().filter_map(entry).filter_map(|e| e.expr.as_ref()).collect();
        if exprs.is_empty() {
            if !is_returning {
                self.put("NULL");
            }
            return Ok(Vec::new());
        }
        if is_returning {
            self.put(" RETURNING ");
        }
        self.list(&exprs, |d, expr| d.expr(expr))?;
        Ok((1..).take(exprs.len()).collect())
    }

    /// `appendConditions`.
    pub(super) fn conditions(&mut self, clauses: &[Node]) -> SqlResult<()> {
        self.portably(|d| {
            for (i, clause) in clauses.iter().enumerate() {
                d.put(if i > 0 { " AND (" } else { "(" });
                d.expr(clause)?;
                d.put(")");
            }
            Ok(())
        })
    }

    /// `appendWhereClause`: the conditions, and those of the semijoins below, which are texts already.
    pub(super) fn filter(&mut self, clauses: &[Node], more: &[String]) -> SqlResult<()> {
        if clauses.is_empty() && more.is_empty() {
            return Ok(());
        }
        self.put(" WHERE ");
        self.conditions(clauses)?;
        for (i, condition) in more.iter().enumerate() {
            if i > 0 || !clauses.is_empty() {
                self.put(" AND ");
            }
            self.put(condition);
        }
        Ok(())
    }

    /// `deparseFromExprForRel`: what goes after `FROM`, and the conditions of the semijoins in it. The table of an `UPDATE` or
    /// a `DELETE` is left out, and the conditions of its joins go to `left_out`.
    pub(super) fn from(
        &mut self,
        rel: RelId,
        alias: bool,
        ignore: Option<i32>,
        left_out: &mut Vec<Node>,
    ) -> SqlResult<(String, Vec<String>)> {
        if !self.p.st[rel].is_join() {
            let varno = self.p.st[rel].relid;
            let table = self.p.st[self.root].rte(varno)?.relid;
            let table = self.p.s.relation(table)?;
            let name = relation_name(self.p.s, &table)?;
            let text = if alias { format!("{name} r{varno}") } else { name };
            return Ok((text, Vec::new()));
        }
        let kept = info(self.p, rel)?;
        let sides = kept.sides()?;
        let mut clauses = self.clauses(&kept.joinclauses);
        let relids = &self.p.st[rel].relids;
        let has = |n: &i32| usize::try_from(*n).is_ok_and(|n| relids.contains(n));
        let target = ignore.filter(has);
        // The table that changes is only in inner joins, so their conditions can go up.
        if target.is_some() && sides.kind == JoinType::JoinInner {
            left_out.append(&mut clauses);
        }
        let is_target = |side: RelId| target.is_some_and(|n| self.p.st[side].relid == n);
        let (is_outer_target, is_inner_target) = (is_target(sides.outer), is_target(sides.inner));
        let mut outer = (String::new(), Vec::new());
        if !is_outer_target {
            outer = self.side(sides.outer, sides.subquery.0, ignore, left_out)?;
            if is_inner_target {
                return Ok(outer);
            }
        }
        let mut inner = self.side(sides.inner, sides.subquery.1, ignore, left_out)?;
        let mut more = Vec::new();
        if sides.kind == JoinType::JoinSemi {
            // It names both sides, so it is a condition of what is above.
            let conditions = std::mem::take(&mut inner.1);
            let (exists, ()) = self.within(rel, |d| {
                d.put("EXISTS (SELECT NULL FROM ");
                d.put(&inner.0);
                d.filter(&clauses, &conditions)?;
                d.put(")");
                Ok(())
            })?;
            more.push(exists);
        }
        if is_outer_target {
            return Ok(inner);
        }
        more.append(&mut outer.1);
        more.append(&mut inner.1);
        if sides.kind == JoinType::JoinSemi {
            return Ok((outer.0, more));
        }
        let kind = join_name(sides.kind)?;
        let (on, ()) = self.within(rel, |d| {
            if clauses.is_empty() {
                d.put("TRUE");
                return Ok(());
            }
            d.conditions(&clauses)
        })?;
        Ok((format!("({} {kind} JOIN {} ON ({on}))", outer.0, inner.0), more))
    }

    /// `deparseRangeTblRef`: a side of a join.
    fn side(
        &mut self,
        rel: RelId,
        is_subquery: bool,
        ignore: Option<i32>,
        left_out: &mut Vec<Node>,
    ) -> SqlResult<(String, Vec<String>)> {
        if !is_subquery {
            return self.from(rel, true, ignore, left_out);
        }
        let kept = info(self.p, rel)?;
        let what = Select { conditions: self.clauses(&kept.remote_conds), ..Select::default() };
        let (text, _) = self.within(rel, |d| d.select(&what, true))?;
        let columns = self.p.st[rel].reltarget.exprs.len();
        let columns: Vec<String> = (1..=columns).map(|i| format!("c{i}")).collect();
        let columns =
            if columns.is_empty() { String::new() } else { format!("({})", columns.join(", ")) };
        Ok((format!("({text}) s{}{columns}", kept.relation_index), Vec::new()))
    }

    /// `appendGroupByClause`: the numbers of the columns. All the clauses go, also those that are not needed here.
    fn group_by(&mut self, tlist: &[Node]) -> SqlResult<()> {
        let clauses = self.p.st[self.root].parse.group_clause.clone();
        if clauses.is_empty() {
            return Ok(());
        }
        self.put(" GROUP BY ");
        self.list(&clauses, |d, clause| {
            let reference = match clause {
                Node::SortGroupClause(clause) => clause.tle_sort_group_ref,
                _ => 0,
            };
            let mut entries = tlist.iter().filter_map(entry);
            let found = entries.find(|e| e.ressortgroupref == reference).ok_or_else(|| {
                SqlError::internal("ORDER/GROUP BY expression not found in targetlist")
            })?;
            d.put(&found.resno.to_string());
            Ok(())
        })
    }

    /// `appendOrderByClause`.
    fn order_by(&mut self, pathkeys: &[PathKey], is_final: bool) -> SqlResult<()> {
        let mut has_one = false;
        for key in pathkeys {
            let member = if is_final {
                find_member_of_target(self.p, self.root, key.ec, self.rel)?
            } else {
                find_member(self.p, key.ec, self.scan)?
            };
            let member =
                member.ok_or_else(|| SqlError::internal("could not find pathkey item to sort"))?;
            let member = &self.p.st[member];
            let (expr, datatype) = (member.expr.clone(), member.datatype);
            // A constant has nothing to order, and a number would be a column.
            if matches!(expr, Node::Const(_)) {
                continue;
            }
            self.put(if has_one { ", " } else { " ORDER BY " });
            has_one = true;
            let operator = get_opfamily_member_for_cmptype(
                self.p.s,
                key.opfamily,
                datatype,
                datatype,
                key.cmptype,
            )?;
            if !operator.is_valid() {
                return Err(SqlError::internal(format!(
                    "missing operator {}({datatype},{datatype}) in opfamily {}",
                    key.cmptype as i32, key.opfamily
                )));
            }
            self.expr(&expr)?;
            let of = expr_type(self.p.s, &expr)?;
            self.order(operator, of, key.nulls_first)?;
        }
        Ok(())
    }

    /// `appendLimitClause`.
    fn limit(&mut self) -> SqlResult<()> {
        let query = &self.p.st[self.root].parse;
        let (count, offset) = (query.limit_count.clone(), query.limit_offset.clone());
        if let Some(count) = count {
            self.put(" LIMIT ");
            self.expr(&count)?;
        }
        if let Some(offset) = offset {
            self.put(" OFFSET ");
            self.expr(&offset)?;
        }
        Ok(())
    }

    /// `deparseLockingClause`: the rows are locked when they are read, not later as those of a table of this side.
    fn locks(&mut self) -> SqlResult<()> {
        let kept = info(self.p, self.scan)?;
        let (rel, root) = (&self.p.st[self.scan], &self.p.st[self.root]);
        let changes = matches!(root.parse.command_type, CmdType::CmdUpdate | CmdType::CmdDelete);
        let mut text = String::new();
        for relid in rel.relids.iter() {
            // That of a table inside a subquery is in the subquery.
            if kept.lower_subquery_rels.contains(relid) {
                continue;
            }
            let is_changed = changes && root.all_result_relids.contains(relid);
            let mark = root.row_marks.iter().find(|m| m.rti as usize == relid);
            let lock = match mark.map(|m| m.strength) {
                _ if is_changed => " FOR UPDATE",
                None | Some(LockClauseStrength::LcsNone) => continue,
                Some(LockClauseStrength::LcsForkeyshare | LockClauseStrength::LcsForshare) => {
                    " FOR SHARE"
                }
                Some(_) => " FOR UPDATE",
            };
            text.push_str(lock);
            if rel.relids.len() > 1 {
                text.push_str(&format!(" OF r{relid}"));
            }
        }
        self.put(&text);
        Ok(())
    }
}

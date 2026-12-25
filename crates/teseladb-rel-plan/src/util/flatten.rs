//! Translated from `flatten_join_alias_vars` and `flatten_group_exprs` of optimizer/util/var.c and
//! `query_outputs_are_not_nullable` of optimizer/util/clauses.c of the reference (see NOTICE): the columns of a join and of
//! a `GROUP BY` changed for what they stand for.

use teseladb_rel_core::ids::{pg_attribute, pg_class};
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::{
    Bitmapset, CoercionForm, Node, PlaceHolderVar, Query, RTEKind, RangeTblEntry, RowExpr, Var,
};

use super::clauses::{contain_sublink, contain_volatile_functions};
use super::expr::returns_set;
use super::manip::{add_nulling_relids, increment_levels};
use super::nonnull::{NotNull, expr_is_nonnullable, find_nonnullable_vars};
use super::var::{Placeholders, add_relid, pull_varnos_of_level};
use super::walk::{
    IGNORE_GROUP_EXPRS, IGNORE_JOIN_ALIASES, Mutate, mutate, mutate_children, mutate_list,
    mutate_query,
};
use crate::prep::jointree::{relids_for_join, relids_in_from, safe_quals};

/// Who makes the placeholders. Without it the parser is asking, and what needs one is an error.
pub trait FlattenRoot: Placeholders {
    /// A placeholder with a new number.
    fn make_placeholder(&mut self, expr: Node, rels: Bitmapset) -> PlaceHolderVar;
    /// Those made for the columns of the joins, so that the same column has only one.
    fn join_alias_placeholders(&mut self) -> &mut Vec<PlaceHolderVar>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Of {
    Joins,
    Groups,
}

struct Flatten<'a, 'r> {
    s: &'a mut Session,
    root: Option<&'a mut (dyn FlattenRoot + 'r)>,
    query: &'a Query,
    of: Of,
    level: u32,
    /// Whether what goes in can have a subquery, and whether one did.
    possible_sublink: bool,
    inserted_sublink: bool,
}

/// Changes the columns of the joins of a query for those of the relations they join.
pub fn flatten_join_alias_vars(
    s: &mut Session,
    root: Option<&mut dyn FlattenRoot>,
    query: &Query,
    node: &mut Node,
) -> SqlResult<()> {
    flatten(s, root, query, node, Of::Joins, 0)
}

/// The same for the parser, which looks at a query from `level` queries inside it.
pub fn flatten_join_alias_for_parser(
    s: &mut Session,
    query: &Query,
    node: &mut Node,
    level: u32,
) -> SqlResult<()> {
    flatten(s, None, query, node, Of::Joins, level)
}

/// Changes the columns of the `GROUP BY` of a query for their expressions.
pub fn flatten_group_exprs(
    s: &mut Session,
    root: Option<&mut dyn FlattenRoot>,
    query: &Query,
    node: &mut Node,
) -> SqlResult<()> {
    flatten(s, root, query, node, Of::Groups, 0)
}

fn flatten(
    s: &mut Session,
    root: Option<&mut dyn FlattenRoot>,
    query: &Query,
    node: &mut Node,
    of: Of,
    level: u32,
) -> SqlResult<()> {
    let sublinks = query.has_sub_links;
    let mut flatten = Flatten {
        s,
        root,
        query,
        of,
        level,
        possible_sublink: sublinks,
        inserted_sublink: sublinks,
    };
    mutate(node, &mut flatten)
}

impl Flatten<'_, '_> {
    fn entry(&self, varno: i32) -> SqlResult<&RangeTblEntry> {
        let entry = usize::try_from(varno).ok().and_then(|n| n.checked_sub(1));
        match entry.and_then(|n| self.query.rtable.get(n)) {
            Some(Node::RangeTblEntry(entry)) => Ok(entry),
            _ => Err(SqlError::internal(format!("invalid range table reference {varno}"))),
        }
    }

    /// What a column stands for, at the level where the column is.
    fn place(&mut self, mut new: Node, old: &Var) -> SqlResult<Node> {
        if self.level != 0 {
            increment_levels(&mut new, level_delta(self.level)?, 0)?;
        }
        if let Node::Var(v) = &mut new {
            v.location = old.location;
        }
        // The columns of a join can be columns of another one; those of a GROUP BY are not of another.
        if self.of == Of::Joins {
            mutate(&mut new, self)?;
        }
        if self.possible_sublink && !self.inserted_sublink {
            self.inserted_sublink = contain_sublink(&new)?;
        }
        Ok(new)
    }

    fn var(&mut self, v: &Var) -> SqlResult<Option<Node>> {
        if v.varlevelsup != self.level {
            return Ok(None);
        }
        let entry = self.entry(v.varno)?;
        let kind = if self.of == Of::Joins { RTEKind::RteJoin } else { RTEKind::RteGroup };
        if entry.rtekind != kind {
            return Ok(None);
        }
        let columns = match self.of {
            Of::Joins => &entry.joinaliasvars,
            Of::Groups => &entry.groupexprs,
        };
        if v.varattno == 0 && self.of == Of::Joins {
            // The parser leaves a whole row that a join makes null as it is.
            if self.root.is_none() && !v.varnullingrels.is_empty() {
                return Ok(None);
            }
            let names = entry.eref.iter().flat_map(|eref| &eref.colnames);
            // A column without expression was dropped.
            let columns: Vec<(Node, Node)> = columns
                .iter()
                .zip(names)
                .filter(|(column, _)| !matches!(column, Node::Null))
                .map(|(column, name)| (column.clone(), name.clone()))
                .collect();
            let (mut args, mut colnames) = (Vec::new(), Vec::new());
            for (column, name) in columns {
                args.push(self.place(column, v)?);
                colnames.push(name);
            }
            let row = RowExpr {
                args,
                row_typeid: v.vartype,
                row_format: CoercionForm::CoerceImplicitCast,
                colnames,
                location: v.location,
            };
            return self.made_null_by_joins(row.into(), v).map(Some);
        }
        let column = usize::try_from(v.varattno).ok().and_then(|n| n.checked_sub(1));
        let new = match column.and_then(|n| columns.get(n)) {
            None | Some(Node::Null) => {
                return Err(SqlError::internal(format!("invalid column {} of a join", v.varattno)));
            }
            Some(new) => new.clone(),
        };
        let new = self.place(new, v)?;
        match self.of {
            Of::Joins => self.made_null_by_joins(new, v),
            Of::Groups => self.made_null_by_grouping(new, v),
        }
        .map(Some)
    }

    /// Notes in what a column of a join stands for the outer joins that make the column null.
    fn made_null_by_joins(&mut self, mut new: Node, old: &Var) -> SqlResult<Node> {
        if old.varnullingrels.is_empty() {
            return Ok(new);
        }
        if is_standard_expression(&new, old.varlevelsup) {
            add_to_standard_expression(&mut new, old);
            return Ok(new);
        }
        let Some(root) = &mut self.root else {
            return Err(SqlError::internal("unsupported join alias expression"));
        };
        let joined = relids_for_join(self.query, old.varno)?;
        let used = pull_varnos_of_level(Some(&**root), &new, old.varlevelsup)?.intersect(&joined);
        let rels = if used.is_empty() { joined } else { used };
        let level = level_delta(old.varlevelsup)?;
        if level != 0 {
            increment_levels(&mut new, -level, 0)?;
        }
        let known = root
            .join_alias_placeholders()
            .iter()
            .find(|phv| phv.phrels == rels && phv.phexpr.as_ref() == Some(&new))
            .cloned();
        let placeholder = known.unwrap_or_else(|| {
            let phv = root.make_placeholder(new, rels);
            root.join_alias_placeholders().push(phv.clone());
            phv
        });
        let mut node = placeholder.into();
        if level != 0 {
            increment_levels(&mut node, level, 0)?;
        }
        if let Node::PlaceHolderVar(phv) = &mut node {
            phv.phnullingrels = old.varnullingrels.clone();
        }
        Ok(node)
    }

    /// Notes in an expression of the `GROUP BY` that the grouping sets make it null.
    fn made_null_by_grouping(&mut self, mut new: Node, old: &Var) -> SqlResult<Node> {
        let Some(root) = &mut self.root else { return Ok(new) };
        if old.varnullingrels.is_empty() {
            return Ok(new);
        }
        let relids = pull_varnos_of_level(Some(&**root), &new, old.varlevelsup)?;
        if !relids.is_empty() {
            add_nulling_relids(&mut new, Some(&relids), &old.varnullingrels)?;
            return Ok(new);
        }
        if contain_volatile_functions(self.s, &new)? || returns_set(&new)? {
            return Ok(new);
        }
        // Without columns there is nowhere to note it but in a placeholder of the whole query.
        let rels = match &self.query.jointree {
            Some(from) => relids_in_from(from, true, false)?,
            None => Bitmapset::new(),
        };
        let mut phv = root.make_placeholder(new, rels);
        phv.phlevelsup = old.varlevelsup;
        phv.phnullingrels = old.varnullingrels.clone();
        Ok(phv.into())
    }

    /// Changes the joins in a set of relations for the relations they join.
    fn without_joins(&self, relids: &Bitmapset) -> SqlResult<Bitmapset> {
        let mut result = Bitmapset::new();
        for relid in relids.iter() {
            let rtindex = i32::try_from(relid)
                .map_err(|_| SqlError::internal("invalid range table reference"))?;
            if self.entry(rtindex)?.rtekind == RTEKind::RteJoin {
                result = result.union(&relids_for_join(self.query, rtindex)?);
            } else {
                add_relid(&mut result, rtindex)?;
            }
        }
        Ok(result)
    }
}

impl Mutate for Flatten<'_, '_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        self.s.check_stack()?;
        match node {
            Node::Var(v) => {
                let v = v.clone();
                if let Some(new) = self.var(&v)? {
                    *node = new;
                }
                Ok(())
            }
            Node::PlaceHolderVar(phv) if self.of == Of::Joins => {
                let level = phv.phlevelsup;
                if level > self.level {
                    return Ok(());
                }
                // One of an outer query is flat already, but for its relations.
                if level != self.level || level == 0 {
                    mutate_children(node, self)?;
                }
                if let Node::PlaceHolderVar(phv) = node
                    && level == self.level
                {
                    phv.phrels = self.without_joins(&phv.phrels)?;
                }
                Ok(())
            }
            // The arguments of an aggregate are worked out before the groups are made.
            Node::Aggref(agg) if self.of == Of::Groups && agg.agglevelsup >= self.level => {
                if agg.agglevelsup == self.level {
                    mutate_list(&mut agg.aggdirectargs, self)?;
                }
                Ok(())
            }
            Node::GroupingFunc(grouping)
                if self.of == Of::Groups && grouping.agglevelsup >= self.level =>
            {
                Ok(())
            }
            node => mutate_children(node, self),
        }
    }

    fn query(&mut self, query: &mut Query) -> SqlResult<()> {
        let flags = if self.of == Of::Joins { IGNORE_JOIN_ALIASES } else { IGNORE_GROUP_EXPRS };
        let outer = std::mem::replace(&mut self.inserted_sublink, query.has_sub_links);
        self.level += 1;
        let result = mutate_query(query, self, flags);
        self.level -= 1;
        query.has_sub_links |= std::mem::replace(&mut self.inserted_sublink, outer);
        result
    }
}

fn level_delta(level: u32) -> SqlResult<i32> {
    i32::try_from(level).map_err(|_| SqlError::internal("too many levels of queries"))
}

/// Whether the parser made an expression to merge the columns of a join, so that noting the outer joins in its columns is
/// enough: columns under implicit casts and `COALESCE`.
fn is_standard_expression(node: &Node, level: u32) -> bool {
    let inside =
        |arg: &Option<Node>| arg.as_ref().is_some_and(|a| is_standard_expression(a, level));
    match node {
        Node::Var(v) => v.varlevelsup == level,
        Node::PlaceHolderVar(phv) => phv.phlevelsup == level,
        Node::FuncExpr(e) => {
            e.funcformat == CoercionForm::CoerceImplicitCast
                && e.args.first().is_some_and(|a| is_standard_expression(a, level))
        }
        Node::RelabelType(e) => inside(&e.arg),
        Node::CoerceViaIO(e) => inside(&e.arg),
        Node::ArrayCoerceExpr(e) => inside(&e.arg),
        Node::CoalesceExpr(e) => e.args.iter().all(|a| is_standard_expression(a, level)),
        _ => false,
    }
}

fn add_to_standard_expression(node: &mut Node, old: &Var) {
    let add = |set: &mut Bitmapset| *set = set.union(&old.varnullingrels);
    let arg = match node {
        Node::Var(v) => return add(&mut v.varnullingrels),
        Node::PlaceHolderVar(phv) => return add(&mut phv.phnullingrels),
        Node::CoalesceExpr(e) => {
            return e.args.iter_mut().for_each(|a| add_to_standard_expression(a, old));
        }
        Node::FuncExpr(e) => e.args.first_mut(),
        Node::RelabelType(e) => e.arg.as_mut(),
        Node::CoerceViaIO(e) => e.arg.as_mut(),
        Node::ArrayCoerceExpr(e) => e.arg.as_mut(),
        _ => None,
    };
    if let Some(arg) = arg {
        add_to_standard_expression(arg, old);
    }
}

/// What the catalog says of the columns of a query that has not been planned.
struct FromCatalog<'a>(&'a Query);

impl NotNull for FromCatalog<'_> {
    fn not_null(&mut self, s: &mut Session, varno: i32, attnum: i16) -> SqlResult<bool> {
        let entry = usize::try_from(varno).ok().and_then(|n| n.checked_sub(1));
        let Some(Node::RangeTblEntry(entry)) = entry.and_then(|n| self.0.rtable.get(n)) else {
            return Err(SqlError::internal(format!("invalid range table reference {varno}")));
        };
        if entry.rtekind != RTEKind::RteRelation {
            return Ok(false);
        }
        let partitioned = entry.relkind == pg_class::RELKIND_PARTITIONED_TABLE;
        let relation = s.relation(entry.relid)?;
        // A child can take nulls where its parent does not.
        if !partitioned && entry.inh && super::catalog::has_subclass(s, entry.relid)? {
            return Ok(false);
        }
        let Some(column) = relation.desc.attribute(attnum) else { return Ok(false) };
        // A partition can have another expression for a virtual column.
        let of_partition =
            partitioned && column.generated == pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
        Ok(column.not_null
            && !of_partition
            && !super::catalog::unproved_not_nulls(s, entry.relid)?.contains(&attnum))
    }
}

/// Whether no column a query gives can be null.
pub fn query_outputs_are_not_nullable(s: &mut Session, query: &Query) -> SqlResult<bool> {
    if query.set_operations.is_some() || !query.grouping_sets.is_empty() {
        return Ok(false);
    }
    let mut nonnullable = None;
    for node in &query.target_list {
        let Node::TargetEntry(entry) = node else { continue };
        if entry.resjunk {
            continue;
        }
        let mut expr = entry.expr.as_ref();
        while let Some(Node::RelabelType(relabel)) = expr {
            expr = relabel.arg.as_ref();
        }
        let Some(mut expr) = expr.cloned() else { return Ok(false) };
        if query.has_group_rte {
            flatten_group_exprs(s, None, query, &mut expr)?;
        }
        flatten_join_alias_vars(s, None, query, &mut expr)?;
        if expr_is_nonnullable(s, Some(&mut FromCatalog(query)), &expr)? {
            continue;
        }
        let Node::Var(v) = &expr else { return Ok(false) };
        if v.varlevelsup != 0 {
            return Ok(false);
        }
        // A condition every row fulfils can say that the column is not null.
        let known = match nonnullable.take() {
            Some(known) => known,
            None => {
                let mut quals = match &query.jointree {
                    Some(from) => safe_quals(from)?,
                    None => Vec::new(),
                };
                for qual in &mut quals {
                    flatten_join_alias_vars(s, None, query, qual)?;
                }
                find_nonnullable_vars(s, &quals)?
            }
        };
        if !known.contains(v.varno, v.varattno) {
            return Ok(false);
        }
        nonnullable = Some(known);
    }
    Ok(true)
}

#[cfg(test)]
#[path = "flatten_tests.rs"]
mod tests;

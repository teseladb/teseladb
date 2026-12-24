//! Translated from get_name_for_var_field of utils/adt/ruleutils.c of the reference (see NOTICE): the name of a field of a
//! row whose type is only known by where the row comes from.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::RECORDOID;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{
    INDEX_VAR, INNER_VAR, Node, OUTER_VAR, Query, RTEKind, RangeTblEntry, TargetEntry, Var,
};

use super::param::Referent;
use super::plan::column;
use super::space::Space;
use super::variable::{name_of_entry, written_place};
use super::writer::{Writer, internal, part};
use crate::analyze::relation::attribute_name;
use crate::analyze::result::expr_result_desc;

/// Where the row of a field comes from.
enum Source<'q> {
    /// The field has this name.
    Name(String),
    /// The type of this column says it, or it is not known.
    Var(&'q Var),
    /// The type of this expression says it.
    Of(&'q Node),
}

/// `GetCTETargetList`.
pub(super) fn cte_targets(query: &Query) -> &[Node] {
    use teseladb_rel_nodes::CmdType::CmdSelect;
    if query.command_type == CmdSelect { &query.target_list } else { &query.returning_list }
}

fn shown_column<'q>(
    list: &'q [Node],
    number: i16,
    what: &str,
    entry: &RangeTblEntry,
) -> SqlResult<&'q TargetEntry> {
    column(list, number).filter(|target| !target.resjunk).ok_or_else(|| {
        let of = name_of_entry(entry);
        SqlError::internal(format!("{what} {of} does not have attribute {number}"))
    })
}

impl<'q> Writer<'q, '_> {
    /// The name of a field, counted from one, of the rows an expression gives.
    pub fn field_name(&mut self, node: &'q Node, field: i16, up: u32) -> SqlResult<String> {
        self.s.check_stack()?;
        match node {
            Node::RowExpr(row) => {
                let place = usize::try_from(field).ok().and_then(|n| n.checked_sub(1));
                let name = place.and_then(|n| row.colnames.get(n)).and_then(Node::as_string);
                if let Some(name) = name {
                    return Ok(name.to_owned());
                }
            }
            Node::Param(param) => {
                if let Some((expr, number)) = self.referent(param)? {
                    let space = self.here()?.at_ancestor(number)?;
                    return self.with_space(0, space, |w| match expr {
                        Referent::Node(node) => w.field_name(node, field, 0),
                        Referent::Var(var) => w.field_of_var(var, field, 0),
                    });
                }
            }
            Node::Var(var) => return self.field_of_var(var, field, up),
            _ => {}
        }
        self.field_of_type(node, field)
    }

    /// The same for a column.
    fn field_of_var(&mut self, var: &'q Var, field: i16, up: u32) -> SqlResult<String> {
        let source = match var.vartype {
            RECORDOID => self.source(var, field, up)?,
            _ => Source::Var(var),
        };
        match source {
            Source::Name(name) => Ok(name),
            Source::Of(node) => self.field_of_type(node, field),
            Source::Var(var) => self.field_of_type(&Node::from(var.clone()), field),
        }
    }

    fn field_of_type(&mut self, node: &Node, field: i16) -> SqlResult<String> {
        let desc = expr_result_desc(self.s, node)?;
        let place = usize::try_from(field).ok().and_then(|n| n.checked_sub(1));
        match place.and_then(|n| desc.attributes.get(n)) {
            Some(column) => Ok(column.name.to_string()),
            None => internal(format!("invalid field {field}")),
        }
    }

    fn source(&mut self, var: &'q Var, field: i16, up: u32) -> SqlResult<Source<'q>> {
        let (level, space) = self.space_of(var, up)?;
        let (table, number) = written_place(var, &space);
        if table < 1 || table as usize > space.rtable.len() {
            return self.special_source(&space, level, (table, number), (field, up));
        }
        let entry = space.entry(table)?;
        if number == 0 {
            return Ok(Source::Name(attribute_name(self.s, entry, field)?));
        }
        match entry.rtekind {
            RTEKind::RteSubquery => match &entry.subquery {
                Some(query) => {
                    let list = &query.target_list;
                    let target = shown_column(list, number, "subquery", entry)?;
                    self.inside(query, level, part(&target.expr)?, field)
                }
                None => self.planned(&space, level, number, (field, up)),
            },
            RTEKind::RteJoin => {
                if entry.joinaliasvars.is_empty() {
                    return internal("cannot decompile join alias var in plan tree");
                }
                let place = usize::try_from(number).ok().and_then(|n| n.checked_sub(1));
                match place.and_then(|n| entry.joinaliasvars.get(n)) {
                    Some(Node::Var(real)) => {
                        self.field_of_var(real, field, var.varlevelsup + up).map(Source::Name)
                    }
                    Some(real) => Ok(Source::Of(real)),
                    None => internal(format!("invalid attnum {number} for a join")),
                }
            }
            RTEKind::RteCte => {
                let out = level + entry.ctelevelsup as usize;
                let ctes = self.space(out).map_or(&[][..], |space| space.ctes);
                let cte = ctes.iter().find_map(|node| match node {
                    Node::CommonTableExpr(cte) if cte.ctename == entry.ctename => Some(cte),
                    _ => None,
                });
                let Some(cte) = cte else {
                    return self.planned(&space, level, number, (field, up));
                };
                let Some(Node::Query(query)) = &cte.ctequery else {
                    return internal("a WITH query is not analyzed");
                };
                let target = shown_column(cte_targets(query), number, "CTE", entry)?;
                self.inside(query, out, part(&target.expr)?, field)
            }
            _ => Ok(Source::Var(var)),
        }
    }

    /// A column of a subquery that is `level` queries out: another column of it, or an expression.
    fn inside(
        &mut self,
        query: &'q Query,
        level: usize,
        node: &'q Node,
        field: i16,
    ) -> SqlResult<Source<'q>> {
        if !matches!(node, Node::Var(_)) {
            return Ok(Source::Of(node));
        }
        let count = self.at.spaces.len().saturating_sub(level);
        let mut spaces = self.at.spaces[..count].to_vec();
        let own = Space::of_query(self.s, query, &spaces)?;
        spaces.push(Rc::new(own));
        self.with_spaces(spaces, |w| w.field_name(node, field, 0)).map(Source::Name)
    }

    /// The column of a subquery that is already a plan.
    fn planned(
        &mut self,
        space: &Space<'q>,
        level: usize,
        number: i16,
        (field, up): (i16, u32),
    ) -> SqlResult<Source<'q>> {
        let place = space.place.as_ref().filter(|place| place.inner.is_some());
        let Some(place) = place else {
            // The planner found that the subquery gives no rows and it is not in the plan.
            return Ok(Source::Name(format!("f{field}")));
        };
        let Some(target) = column(place.inner_list, number) else {
            return internal(format!("bogus varattno for subquery var: {number}"));
        };
        let node = part(&target.expr)?;
        let child = space.at_child(place.inner)?;
        self.with_space(level, child, |w| w.field_name(node, field, up)).map(Source::Name)
    }

    /// A column of one of the lists of a plan.
    fn special_source(
        &mut self,
        space: &Space<'q>,
        level: usize,
        (table, number): (i32, i16),
        (field, up): (i16, u32),
    ) -> SqlResult<Source<'q>> {
        let bogus = || SqlError::internal(format!("bogus varno: {table}"));
        let place = space.place.as_ref().ok_or_else(bogus)?;
        let (list, which) = match table {
            OUTER_VAR => (place.outer_list, "OUTER_VAR"),
            INNER_VAR => (place.inner_list, "INNER_VAR"),
            INDEX_VAR => (place.index_list, "INDEX_VAR"),
            _ => return Err(bogus()),
        };
        if list.is_empty() {
            return Err(bogus());
        }
        let Some(target) = column(list, number) else {
            return internal(format!("bogus varattno for {which} var: {number}"));
        };
        let node = part(&target.expr)?;
        let space = match table {
            OUTER_VAR => space.at_child(place.outer)?,
            INNER_VAR => space.at_child(place.inner)?,
            _ => return self.field_name(node, field, up).map(Source::Name),
        };
        self.with_space(level, space, |w| w.field_name(node, field, up)).map(Source::Name)
    }
}

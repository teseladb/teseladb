//! Translated from the functions of GROUP BY of parser/parse_clause.c of the reference (see NOTICE).

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    CoercionForm, GroupingSet, GroupingSetKind, Node, SortGroupClause, TargetEntry, expr_location,
    list_location,
};

use super::sort::{add_to_group_list, find_expression, find_target};
use crate::analyze::kind::ExprKind;
use crate::analyze::state::ParseState;

/// The most columns of a `CUBE`: it is a set for each combination of them.
const MAX_CUBE: usize = 12;

fn set(kind: GroupingSetKind, content: Vec<Node>, location: i32) -> Node {
    GroupingSet { kind, content, location }.into()
}

fn simple(numbers: Vec<u32>, location: i32) -> Node {
    let content = numbers.into_iter().map(|n| Node::IntItem(n as i32)).collect();
    set(GroupingSetKind::GroupingSetSimple, content, location)
}

/// Takes out the parentheses that say nothing and the sets inside others. An empty list is nothing.
fn flatten(s: &mut Session, node: Node, top: bool, has_sets: &mut bool) -> SqlResult<Node> {
    s.check_stack()?;
    let nested = &mut false;
    Ok(match node {
        Node::RowExpr(row) if row.row_format == CoercionForm::CoerceImplicitCast => {
            return flatten(s, Node::List(row.args), false, nested);
        }
        Node::GroupingSet(sets) => {
            *has_sets = true;
            if top && sets.kind == GroupingSetKind::GroupingSetEmpty {
                return Ok(Node::List(Vec::new()));
            }
            let mut result = Vec::with_capacity(sets.content.len());
            for one in sets.content {
                let is_sets = matches!(&one, Node::GroupingSet(g) if g.kind == GroupingSetKind::GroupingSetSets);
                match flatten(s, one, false, nested)? {
                    Node::List(list) if is_sets => result.extend(list),
                    one => result.push(one),
                }
            }
            if top || sets.kind != GroupingSetKind::GroupingSetSets {
                set(sets.kind, result, sets.location)
            } else {
                Node::List(result)
            }
        }
        Node::List(list) => {
            let mut result = Vec::with_capacity(list.len());
            for one in list {
                match flatten(s, one, top, has_sets)? {
                    Node::List(list) => result.extend(list),
                    one => result.push(one),
                }
            }
            Node::List(result)
        }
        node => node,
    })
}

/// The analysis of a `GROUP BY` or of a `PARTITION BY`.
struct Grouping<'g> {
    /// The columns of the row.
    list: &'g mut Vec<TargetEntry>,
    /// What the query is ordered by, whose operators are used when they can be.
    order: &'g [SortGroupClause],
    kind: ExprKind,
    only_expressions: bool,
    /// The columns found.
    group: Vec<SortGroupClause>,
}

impl Grouping<'_> {
    /// The number of the column an expression is, or `None` when it is one of those seen.
    fn expression(
        &mut self,
        s: &mut Session,
        p: &mut ParseState<'_>,
        node: Node,
        seen: &[u32],
        top: bool,
    ) -> SqlResult<Option<u32>> {
        let location = expr_location(&node);
        let n = match self.only_expressions {
            true => find_expression(s, p, node, self.list, self.kind)?,
            false => find_target(s, p, node, self.list, self.kind)?,
        };
        let number = self.list[n].ressortgroupref;
        if number > 0 {
            if seen.contains(&number) {
                return Ok(None);
            }
            if self.group.iter().any(|c| c.tle_sort_group_ref == number) {
                return Ok(Some(number));
            }
            if let Some(clause) = self.order.iter().find(|c| c.tle_sort_group_ref == number) {
                // The order of the nulls of a set is of no use, since its nulls are of two kinds.
                let nulls_first = clause.nulls_first && top;
                self.group.push(SortGroupClause { nulls_first, ..clause.clone() });
                return Ok(Some(number));
            }
        }
        add_to_group_list(s, p, self.list, n, &mut self.group, location)?;
        Ok(Some(self.list[n].ressortgroupref))
    }

    fn set(
        &mut self,
        s: &mut Session,
        p: &mut ParseState<'_>,
        sets: GroupingSet,
    ) -> SqlResult<Node> {
        let mut content = Vec::with_capacity(sets.content.len());
        for one in sets.content {
            let location = expr_location(&one);
            content.push(match one {
                Node::List(list) => {
                    let mut seen = Vec::with_capacity(list.len());
                    for node in list {
                        seen.extend(self.expression(s, p, node, &seen, false)?);
                    }
                    simple(seen, location)
                }
                Node::GroupingSet(inner) => self.set(s, p, *inner)?,
                node => {
                    let number = self.expression(s, p, node, &[], false)?;
                    simple(number.into_iter().collect(), location)
                }
            });
        }
        if sets.kind == GroupingSetKind::GroupingSetCube && content.len() > MAX_CUBE {
            let message = format!("CUBE is limited to {MAX_CUBE} elements");
            return Err(p.error(states::TOO_MANY_COLUMNS, message, sets.location));
        }
        Ok(set(sets.kind, content, sets.location))
    }
}

/// The analysis of `GROUP BY`: its columns and its sets.
pub fn transform_group(
    s: &mut Session,
    p: &mut ParseState<'_>,
    written: Vec<Node>,
    list: &mut Vec<TargetEntry>,
    order: &[SortGroupClause],
    kind: ExprKind,
    only_expressions: bool,
) -> SqlResult<(Vec<SortGroupClause>, Vec<Node>)> {
    let location = list_location(&written);
    let mut has_sets = false;
    let Node::List(mut flat) = flatten(s, Node::List(written), true, &mut has_sets)? else {
        return Err(SqlError::internal("GROUP BY is not a list"));
    };
    // `GROUP BY ()` is one group with all the rows.
    if flat.is_empty() && has_sets {
        flat.push(set(GroupingSetKind::GroupingSetEmpty, Vec::new(), location));
    }
    let mut grouping = Grouping { list, order, kind, only_expressions, group: Vec::new() };
    let (mut sets, mut seen) = (Vec::new(), Vec::new());
    for node in flat {
        match node {
            Node::GroupingSet(one) if one.kind == GroupingSetKind::GroupingSetEmpty => {
                sets.push(Node::GroupingSet(one));
            }
            Node::GroupingSet(one) => sets.push(grouping.set(s, p, *one)?),
            node => {
                let location = expr_location(&node);
                if let Some(number) = grouping.expression(s, p, node, &seen, true)? {
                    seen.push(number);
                    if has_sets {
                        sets.push(simple(vec![number], location));
                    }
                }
            }
        }
    }
    Ok((grouping.group, sets))
}

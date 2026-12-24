//! Translated from transformSubLink and transformMultiAssignRef of parser/parse_expr.c of the reference (see NOTICE).

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, need};
use teseladb_rel_nodes::{
    CmdType, MultiAssignRef, Node, Param, ParamKind, Query, SubLink, SubLinkType, TargetEntry,
    expr_location,
};

use super::case::transform_row;
use super::{make_row_comparison, needed, part, recurse};
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::shown_columns;
use crate::analyze::state::ParseState;
use crate::analyze::statement::sub_analyze;

/// How many columns of a list are of the row.
pub fn shown_count(list: &[Node]) -> usize {
    shown_columns(list).count()
}

/// The parameter that stands for a column of the query of a `SubLink`.
pub fn subquery_param(s: &mut Session, column: &TargetEntry) -> SqlResult<Param> {
    let is = describe(s, need(column.expr.as_ref())?)?;
    Ok(Param {
        paramkind: ParamKind::ParamSublink,
        paramid: i32::from(column.resno),
        paramtype: is.oid,
        paramtypmod: is.modifier,
        paramcollid: is.collation,
        location: -1,
    })
}

/// Where a query cannot be used.
fn forbidden(kind: ExprKind) -> Option<&'static str> {
    Some(match kind {
        ExprKind::CheckConstraint | ExprKind::DomainCheck => "check constraint",
        ExprKind::ColumnDefault | ExprKind::FunctionDefault => "DEFAULT expression",
        ExprKind::IndexExpression => "index expression",
        ExprKind::IndexPredicate => "index predicate",
        ExprKind::StatsExpression => "statistics expression",
        ExprKind::AlterColTransform => "transform expression",
        ExprKind::ExecuteParameter => "EXECUTE parameter",
        ExprKind::TriggerWhen => "trigger WHEN condition",
        ExprKind::PartitionBound => "partition bound",
        ExprKind::PartitionExpression => "partition key expression",
        ExprKind::CallArgument => "CALL argument",
        ExprKind::CopyWhere => "COPY FROM WHERE condition",
        ExprKind::GeneratedColumn => "column generation expression",
        _ => return None,
    })
}

pub(super) fn transform_sub_link(
    s: &mut Session,
    p: &mut ParseState<'_>,
    link: SubLink,
) -> SqlResult<Node> {
    let location = link.location;
    if let Some(place) = forbidden(p.top.expr_kind) {
        let message = format!("cannot use subquery in {place}");
        return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, location));
    }
    p.top.has_sub_links = true;
    let query = sub_analyze(s, p, needed(link.subselect)?, None, false, true)?;
    if query.command_type != CmdType::CmdSelect {
        return Err(SqlError::internal("unexpected non-SELECT command in SubLink"));
    }
    let syntax =
        |p: &ParseState<'_>, message: &str| Err(p.error(states::SYNTAX_ERROR, message, location));
    let (mut testexpr, mut oper_name) = (None, Vec::new());
    match link.sub_link_type {
        SubLinkType::ExistsSublink | SubLinkType::MultiexprSublink => {}
        SubLinkType::ExprSublink | SubLinkType::ArraySublink => {
            if shown_count(&query.target_list) != 1 {
                return syntax(p, "subquery must return only one column");
            }
        }
        _ => {
            oper_name = link.oper_name;
            if oper_name.is_empty() {
                oper_name = vec![Node::string("=")];
            }
            let left = match part(s, p, link.testexpr)? {
                Node::RowExpr(row) => row.args,
                left => vec![left],
            };
            let right = columns(s, &query)?;
            if left.len() < right.len() {
                return syntax(p, "subquery has too many columns");
            }
            if left.len() > right.len() {
                return syntax(p, "subquery has too few columns");
            }
            testexpr = Some(make_row_comparison(s, p, &oper_name, left, right, location)?);
        }
    }
    if link.sub_link_type == SubLinkType::ExprSublink {
        // The column it is the value of has its name.
        let name = shown_columns(&query.target_list).next().and_then(|c| c.resname.clone());
        p.top.subquery_names.push((location, name));
    }
    let subselect = Some(query.into());
    Ok(SubLink {
        testexpr,
        oper_name,
        subselect,
        sub_link_type: link.sub_link_type,
        sub_link_id: link.sub_link_id,
        location,
    }
    .into())
}

fn columns(s: &mut Session, query: &Query) -> SqlResult<Vec<Node>> {
    shown_columns(&query.target_list).map(|c| Ok(subquery_param(s, c)?.into())).collect()
}

/// A column of `(a, b) = …` in an `UPDATE`. The source is analysed for the first one and kept for the others.
pub(super) fn transform_multi_assign(
    s: &mut Session,
    p: &mut ParseState<'_>,
    assign: MultiAssignRef,
) -> SqlResult<Node> {
    let wrong_count = |p: &ParseState<'_>, location: i32| {
        let message = "number of columns does not match number of values";
        Err(p.error(states::SYNTAX_ERROR, message, location))
    };
    if assign.colno == 1 {
        let source = match needed(assign.source)? {
            Node::SubLink(link) if link.sub_link_type == SubLinkType::ExprSublink => {
                let sub_link_type = SubLinkType::MultiexprSublink;
                let made = recurse(s, p, SubLink { sub_link_type, ..*link }.into())?;
                let Node::SubLink(mut link) = made else {
                    return Err(SqlError::internal("a query is not one after its analysis"));
                };
                let count = match &link.subselect {
                    Some(Node::Query(query)) => shown_count(&query.target_list),
                    _ => 0,
                };
                if count != assign.ncolumns as usize {
                    return wrong_count(p, link.location);
                }
                link.sub_link_id = p.top.multiassign.len() as i32 + 1;
                Node::SubLink(link)
            }
            Node::RowExpr(row) => {
                let row = transform_row(s, p, *row, true)?;
                if row.args.len() != assign.ncolumns as usize {
                    return wrong_count(p, row.location);
                }
                row.into()
            }
            other => {
                let message = "source for a multiple-column UPDATE item must be a sub-SELECT or ROW() expression";
                let location = expr_location(&other);
                return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, location));
            }
        };
        let entry = TargetEntry { expr: Some(source), resjunk: true, ..TargetEntry::default() };
        p.top.multiassign.push(entry);
    }
    let lost = || SqlError::internal("unexpected expr type in multiassign list");
    let place = assign.colno as usize - 1;
    let last = p.top.multiassign.last_mut().and_then(|entry| entry.expr.as_mut());
    let value = match last {
        Some(Node::SubLink(link)) => {
            let Some(Node::Query(query)) = &link.subselect else { return Err(lost()) };
            let Some(Node::TargetEntry(column)) = query.target_list.get(place) else {
                return Err(lost());
            };
            let param = Param {
                paramkind: ParamKind::ParamMultiexpr,
                paramid: (link.sub_link_id << 16) | assign.colno,
                location: column.expr.as_ref().map_or(-1, expr_location),
                ..subquery_param(s, column)?
            };
            return Ok(param.into());
        }
        Some(Node::RowExpr(row)) => match row.args.get_mut(place) {
            Some(value) => std::mem::take(value),
            None => return Err(lost()),
        },
        _ => return Err(lost()),
    };
    if assign.colno == assign.ncolumns {
        // A row leaves nothing for when the statement runs.
        p.top.multiassign.pop();
    }
    Ok(value)
}

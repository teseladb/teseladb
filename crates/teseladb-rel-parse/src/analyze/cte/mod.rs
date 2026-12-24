//! Translated from parser/parse_cte.c of the reference (see NOTICE): the queries of `WITH`.

mod raw;
mod recursion;

use teseladb_rel_catalog::lsyscache::{format_type, format_type_be, get_operator};
use teseladb_rel_catalog::typcache;
use teseladb_rel_core::ids::{pg_collation, pg_type as t};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{Typed, describe, need};
use teseladb_rel_nodes::{
    CTECycleClause, CmdType, CommonTableExpr, Node, Query, TargetEntry, WithClause, expr_location,
};

use super::coerce::{coerce_to_common_type, select_common_type, select_common_typmod};
use super::collate::select_common_collation;
use super::expr::{needed, transform_expr};
use super::kind::ExprKind;
use super::relation::{list_types, shown_columns};
use super::state::ParseState;
use super::statement::sub_analyze;
use super::target_list::cte_columns;

/// The analysis of `WITH`: its queries stay in the state, where the statement finds them.
pub fn transform_with(s: &mut Session, p: &mut ParseState<'_>, with: WithClause) -> SqlResult<()> {
    let mut ctes = Vec::with_capacity(with.ctes.len());
    for node in with.ctes {
        let Node::CommonTableExpr(cte) = node else {
            return Err(SqlError::internal("a query of WITH is not one"));
        };
        ctes.push(CommonTableExpr { cterecursive: false, cterefcount: 0, ..*cte });
    }
    for (n, cte) in ctes.iter().enumerate() {
        if let Some(other) = ctes[n + 1..].iter().find(|other| other.ctename == cte.ctename) {
            let name = other.ctename.as_deref().unwrap_or_default();
            let message = format!("WITH query name \"{name}\" specified more than once");
            return Err(p.error(states::DUPLICATE_ALIAS, message, other.location));
        }
        if !matches!(cte.ctequery, Some(Node::SelectStmt(_))) {
            p.top.has_modifying_cte = true;
        }
    }
    if with.recursive {
        // All of them can use all of them.
        let ctes = recursion::order(s, p, ctes)?;
        for cte in &ctes {
            recursion::check_form(s, p, cte)?;
        }
        p.top.ctes = ctes;
        for n in 0..p.top.ctes.len() {
            analyze_cte(s, p, n)?;
        }
        return Ok(());
    }
    // Each one can use those before it. The names of the others are for the errors.
    let name = |c: &CommonTableExpr| c.ctename.clone().unwrap_or_default();
    p.top.future_ctes = ctes.iter().map(name).collect();
    for mut cte in ctes {
        let written = needed(cte.ctequery.take())?;
        transform_mark(s, p, &mut cte)?;
        let query = analyze_query(s, p, written, None, cte.location)?;
        cte.ctequery = Some(query.into());
        let columns = shown_columns(cte_columns(&cte)?).cloned().collect::<Vec<_>>();
        set_columns(s, p, &mut cte, &columns)?;
        check_search_and_cycle(p, &cte)?;
        p.top.ctes.push(cte);
        p.top.future_ctes.remove(0);
    }
    Ok(())
}

/// The analysis of a query that is among those that can be used, and maybe uses itself.
fn analyze_cte(s: &mut Session, p: &mut ParseState<'_>, n: usize) -> SqlResult<()> {
    let written = needed(p.top.ctes[n].ctequery.take())?;
    if p.top.ctes[n].cycle_clause.is_some() {
        let mut cte = p.top.ctes[n].clone();
        transform_mark(s, p, &mut cte)?;
        p.top.ctes[n].cycle_clause = cte.cycle_clause;
    }
    let location = p.top.ctes[n].location;
    let query = analyze_query(s, p, written, Some(n), location)?;
    p.top.ctes[n].ctequery = Some(query.into());
    // Its columns, which came from the part that is not recursive, are of the query too.
    let mut cte = p.top.ctes[n].clone();
    let columns = shown_columns(cte_columns(&cte)?).cloned().collect::<Vec<_>>();
    if cte.cterecursive {
        check_columns(s, p, &cte, &columns)?;
    } else {
        set_columns(s, p, &mut cte, &columns)?;
    }
    check_search_and_cycle(p, &cte)?;
    p.top.ctes[n] = cte;
    Ok(())
}

fn analyze_query(
    s: &mut Session,
    p: &mut ParseState<'_>,
    written: Node,
    cte: Option<usize>,
    location: i32,
) -> SqlResult<Query> {
    let mut query = sub_analyze(s, p, written, cte, false, true)?;
    if query.utility_stmt.is_some() {
        return Err(SqlError::internal("unexpected utility statement in WITH"));
    }
    if query.command_type != CmdType::CmdSelect && !p.outer.is_empty() {
        let message = "WITH clause containing a data-modifying statement must be at the top level";
        return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, location));
    }
    // Its rows are not those of the statement.
    query.can_set_tag = false;
    Ok(query)
}

/// The analysis of the marks of `CYCLE`.
fn transform_mark(
    s: &mut Session,
    p: &mut ParseState<'_>,
    cte: &mut CommonTableExpr,
) -> SqlResult<()> {
    let Some(cycle) = &mut cte.cycle_clause else { return Ok(()) };
    let value = transform_expr(s, p, needed(cycle.cycle_mark_value.take())?, ExprKind::CycleMark)?;
    let default =
        transform_expr(s, p, needed(cycle.cycle_mark_default.take())?, ExprKind::CycleMark)?;
    let (of, _) = select_common_type(s, p, &[value.clone(), default.clone()], "CYCLE")?;
    let mut both = [
        coerce_to_common_type(s, p, value, of, "CYCLE/SET/TO")?,
        coerce_to_common_type(s, p, default, of, "CYCLE/SET/DEFAULT")?,
    ];
    let typmod = select_common_typmod(s, &both, of)?;
    let collation = select_common_collation(s, p, &mut both, true)?;
    let missing = |s: &mut Session, what: &str| {
        let message =
            format!("could not identify an {what} operator for type {}", format_type_be(s, of)?);
        Err(SqlError::new(states::UNDEFINED_FUNCTION, message))
    };
    let equal = typcache::lookup(s, of)?.eq_opr;
    if !equal.is_valid() {
        return missing(s, "equality");
    }
    let differs = get_operator(s, equal)?.map_or(Oid::INVALID, |op| op.oprnegate);
    if !differs.is_valid() {
        return missing(s, "inequality");
    }
    let [value, default] = both;
    **cycle = CTECycleClause {
        cycle_mark_value: Some(value),
        cycle_mark_default: Some(default),
        cycle_mark_type: of,
        cycle_mark_typmod: typmod,
        cycle_mark_collation: collation,
        cycle_mark_neop: differs,
        ..(**cycle).clone()
    };
    Ok(())
}

/// Leaves in a query of `WITH` the names and the types of its columns.
pub(super) fn set_columns(
    s: &mut Session,
    p: &ParseState<'_>,
    cte: &mut CommonTableExpr,
    columns: &[TargetEntry],
) -> SqlResult<()> {
    let given = cte.aliascolnames.len();
    cte.ctecolnames.clone_from(&cte.aliascolnames);
    for list in [&mut cte.ctecoltypes, &mut cte.ctecoltypmods, &mut cte.ctecolcollations] {
        list.clear();
    }
    for (n, column) in columns.iter().enumerate() {
        if n >= given {
            cte.ctecolnames.push(Node::String(column.resname.clone().unwrap_or_default()));
        }
        let mut is = describe(s, need(column.expr.as_ref())?)?;
        // The recursive part can only convert a constant without a type to a text.
        if cte.cterecursive && is.oid == t::UNKNOWNOID {
            let collation = match is.collation.is_valid() {
                true => is.collation,
                false => pg_collation::DEFAULT_COLLATION_OID,
            };
            is = Typed { oid: t::TEXTOID, modifier: -1, collation };
        }
        cte.ctecoltypes.push(Node::OidItem(is.oid));
        cte.ctecoltypmods.push(Node::IntItem(is.modifier));
        cte.ctecolcollations.push(Node::OidItem(is.collation));
    }
    let count = columns.len();
    if count < given {
        let name = cte.ctename.as_deref().unwrap_or_default();
        let message = format!(
            "WITH query \"{name}\" has {count} columns available but {given} columns specified"
        );
        return Err(p.error(states::INVALID_COLUMN_REFERENCE, message, cte.location));
    }
    Ok(())
}

fn collation_name(s: &mut Session, collation: Oid) -> SqlResult<String> {
    // The reference writes a null as this.
    let row = s.lookup(teseladb_rel_core::CacheId::Colloid, &[collation.into()])?;
    row.map_or(Ok("(null)".to_owned()), |r| Ok(r.str(pg_collation::COLLNAME)?.to_owned()))
}

/// Fails when the columns of a recursive query are not of the types of its first part.
fn check_columns(
    s: &mut Session,
    p: &ParseState<'_>,
    cte: &CommonTableExpr,
    columns: &[TargetEntry],
) -> SqlResult<()> {
    let known = list_types(&cte.ctecoltypes, &cte.ctecoltypmods, &cte.ctecolcollations);
    if known.len() != columns.len() {
        return Err(SqlError::internal("wrong number of output columns in WITH"));
    }
    let name = cte.ctename.as_deref().unwrap_or_default();
    for ((first, column), n) in known.iter().zip(columns).zip(1..) {
        let expr = need(column.expr.as_ref())?;
        let is = describe(s, expr)?;
        if (is.oid, is.modifier) != (first.oid, first.modifier) {
            let one = format_type(s, first.oid, Some(first.modifier), false)?;
            let all = format_type(s, is.oid, Some(is.modifier), false)?;
            let message = format!(
                "recursive query \"{name}\" column {n} has type {one} in non-recursive term but type {all} overall"
            );
            let error = p.error(states::DATATYPE_MISMATCH, message, expr_location(expr));
            return Err(
                error.hint("Cast the output of the non-recursive term to the correct type.")
            );
        }
        if is.collation != first.collation {
            let one = collation_name(s, first.collation)?;
            let all = collation_name(s, is.collation)?;
            let message = format!(
                "recursive query \"{name}\" column {n} has collation \"{one}\" in non-recursive term but collation \"{all}\" overall"
            );
            let error = p.error(states::COLLATION_MISMATCH, message, expr_location(expr));
            return Err(error
                .hint("Use the COLLATE clause to set the collation of the non-recursive term."));
        }
    }
    Ok(())
}

/// Fails for the columns of a `SEARCH` or a `CYCLE` that are not of the query or are repeated.
fn check_names(
    p: &ParseState<'_>,
    cte: &CommonTableExpr,
    what: &str,
    names: &[Node],
    location: i32,
) -> SqlResult<()> {
    for (n, column) in names.iter().enumerate() {
        let name = column.as_string().unwrap_or_default();
        if !cte.ctecolnames.contains(column) {
            let message = format!("{what} column \"{name}\" not in WITH query column list");
            return Err(p.error(states::SYNTAX_ERROR, message, location));
        }
        if names[..n].contains(column) {
            let message = format!("{what} column \"{name}\" specified more than once");
            return Err(p.error(states::DUPLICATE_COLUMN, message, location));
        }
    }
    Ok(())
}

fn check_search_and_cycle(p: &ParseState<'_>, cte: &CommonTableExpr) -> SqlResult<()> {
    let (search, cycle) = (cte.search_clause.as_deref(), cte.cycle_clause.as_deref());
    if search.is_none() && cycle.is_none() {
        return Ok(());
    }
    if !cte.cterecursive {
        let message = "WITH query is not recursive";
        return Err(p.error(states::SYNTAX_ERROR, message, cte.location));
    }
    let Some(Node::Query(query)) = &cte.ctequery else {
        return Err(SqlError::internal("a query of WITH is not analysed"));
    };
    let Some(Node::SetOperationStmt(union)) = &query.set_operations else {
        return Err(SqlError::internal("a recursive query is not a UNION"));
    };
    if !matches!(union.larg, Some(Node::RangeTblRef(_))) {
        let message = "with a SEARCH or CYCLE clause, the left side of the UNION must be a SELECT";
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message));
    }
    if !matches!(union.rarg, Some(Node::RangeTblRef(_))) {
        let message = "with a SEARCH or CYCLE clause, the right side of the UNION must be a SELECT";
        return Err(SqlError::new(states::SYNTAX_ERROR, message));
    }
    let used = |name: &Option<String>| {
        cte.ctecolnames.iter().any(|known| known.as_string() == name.as_deref())
    };
    let taken = |what: &str, name: &Option<String>, location: i32| {
        if !used(name) {
            return Ok(());
        }
        let name = name.as_deref().unwrap_or_default();
        let message = format!("{what} name \"{name}\" already used in WITH query column list");
        Err(p.error(states::SYNTAX_ERROR, message, location))
    };
    let same = |one: (&str, &Option<String>), other: (&str, &Option<String>), location: i32| {
        if one.1 != other.1 {
            return Ok(());
        }
        let message = format!("{} name and {} name are the same", one.0, other.0);
        Err(p.error(states::SYNTAX_ERROR, message, location))
    };
    if let Some(search) = search {
        check_names(p, cte, "search", &search.search_col_list, search.location)?;
        taken("search sequence column", &search.search_seq_column, search.location)?;
    }
    if let Some(cycle) = cycle {
        check_names(p, cte, "cycle", &cycle.cycle_col_list, cycle.location)?;
        let mark = ("cycle mark column", &cycle.cycle_mark_column);
        let path = ("cycle path column", &cycle.cycle_path_column);
        taken(mark.0, mark.1, cycle.location)?;
        taken(path.0, path.1, cycle.location)?;
        same(mark, path, cycle.location)?;
        if let Some(search) = search {
            let sequence = ("search sequence column", &search.search_seq_column);
            same(sequence, mark, search.location)?;
            same(sequence, path, search.location)?;
        }
    }
    Ok(())
}

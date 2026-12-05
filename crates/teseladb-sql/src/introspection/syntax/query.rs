//! The introspection's queries rewritten as wholes: a select over tables that hold no rows, a constant set, a query
//! sorted by a subquery, the set-returning functions as derived tables, and an `ARRAY(subquery)`.

use super::*;

/// Whether `factor` is a table of the catalogue that never has rows: under `pg_catalog`, as psql writes them, or
/// written alone (as the .NET driver writes `pg_range`) when the session's database has no collection of that name,
/// which is what the name is first ([`crate::catalog::StatementCatalog`]; a user's `pg_policy` has rows): such a
/// statement is normalized again over the collection ([`shadowable_tables`], [`normalize_over`]).
fn is_empty_table(factor: &TableFactor, reads: &CatalogueReads) -> bool {
    match factor {
        TableFactor::Table { name, args: None, .. } => {
            names_catalogue_table(name).is_some_and(|table| {
                ALWAYS_EMPTY.contains(&table.as_str())
                    && (name.0.len() == 2 || !reads.shadows(&table))
            })
        }
        _ => false,
    }
}

/// Whether the `FROM` of `select` has no rows: one of its tables, joined by an inner join or a comma, never has rows,
/// and no right or full join of the same item brings rows of another table without it.
fn from_is_empty(from: &[TableWithJoins], reads: &CatalogueReads) -> bool {
    from.iter().any(|item| {
        let keeps_other_rows = item.joins.iter().any(|join| {
            matches!(
                join.join_operator,
                JoinOperator::Right(_)
                    | JoinOperator::RightOuter(_)
                    | JoinOperator::FullOuter(_)
                    | JoinOperator::RightSemi(_)
                    | JoinOperator::RightAnti(_)
                    | JoinOperator::OuterApply
            )
        });
        !keeps_other_rows
            && (is_empty_table(&item.relation, reads)
                || item.joins.iter().any(|join| {
                    matches!(
                        join.join_operator,
                        JoinOperator::Join(_) | JoinOperator::Inner(_) | JoinOperator::CrossJoin(_)
                    ) && is_empty_table(&join.relation, reads)
                }))
    })
}

/// Whether `select` gives no rows because its `FROM` has none: without grouping, `HAVING` or an aggregate in its
/// columns, which over no rows still give one row (`SELECT count(*) FROM empty` is `0`, not nothing).
fn has_no_rows(select: &Select, reads: &CatalogueReads) -> bool {
    from_is_empty(&select.from, reads)
        && select.having.is_none()
        && is_not_grouped(select)
        && !select.projection.iter().any(|item| match item {
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                aggregates(expr)
            }
            _ => false,
        })
}

/// Whether `select` has no `GROUP BY`. The parser gives an empty list of expressions only without the clause:
/// `GROUP BY` takes at least one, or `ALL`, before any `WITH ROLLUP`, so the list alone says it.
fn is_not_grouped(select: &Select) -> bool {
    matches!(&select.group_by, GroupByExpr::Expressions(exprs, _) if exprs.is_empty())
}

/// Whether `expr` calls an aggregate outside its subqueries (theirs aggregate their own rows).
fn aggregates(expr: &Expr) -> bool {
    let mut outside = expr.clone();
    let _ = visit_expressions_mut(&mut outside, |inner| {
        match inner {
            Expr::Subquery(_) | Expr::Exists { .. } => {
                *inner = Expr::Value(SqlValue::Null.with_empty_span());
            }
            Expr::InSubquery { expr: needle, .. } => {
                let needle = (**needle).clone();
                *inner = needle;
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    let known = teseladb_sqlfn::aggregate::all_default_aggregate_functions();
    visit_expressions(&outside, |inner| match inner {
        Expr::Function(function)
            if function.over.is_none()
                && (function.filter.is_some()
                    || !function.within_group.is_empty()
                    || last_part(&function.name).is_some_and(|name| {
                        known.iter().any(|aggregate| {
                            aggregate.name() == name || aggregate.aliases().contains(&name)
                        })
                    })) =>
        {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

/// Whether `query` is a single `SELECT` that gives no rows because its `FROM` has none.
pub(super) fn reads_an_empty_table(query: &Query, reads: &CatalogueReads) -> bool {
    match query.body.as_ref() {
        SetExpr::Select(select) => has_no_rows(select, reads),
        _ => false,
    }
}

/// Whether `expr` holds a subquery.
fn has_subquery(expr: &Expr) -> bool {
    visit_expressions(expr, |inner| match inner {
        Expr::Subquery(_) | Expr::InSubquery { .. } | Expr::Exists { .. } => ControlFlow::Break(()),
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

/// Whether `select` has nothing but its columns, its `FROM`, its `WHERE` and, when `distinct` allows it, `DISTINCT`:
/// the rewrites that build a statement again from those parts would otherwise drop a clause and change its rows.
fn only_columns_from_and_filter(select: &Select, distinct: bool) -> bool {
    (distinct || select.distinct.is_none())
        && select.optimizer_hints.is_empty()
        && select.top.is_none()
        // The parser never sets `exclude` on a `SELECT` (an `EXCLUDE` belongs to its wildcard), so it is not asked.
        && select.into.is_none()
        && select.lateral_views.is_empty()
        && select.prewhere.is_none()
        && select.connect_by.is_empty()
        && is_not_grouped(select)
        && select.cluster_by.is_empty()
        && select.distribute_by.is_empty()
        && select.sort_by.is_empty()
        && select.having.is_none()
        && select.named_window.is_empty()
        && select.qualify.is_none()
}

/// Whether `query` has no clause around its body but `ORDER BY`, `LIMIT` and `OFFSET`.
fn only_order_and_limit(query: &Query) -> bool {
    query.with.is_none()
        && query.fetch.is_none()
        && query.locks.is_empty()
        && query.for_clause.is_none()
        && query.settings.is_none()
        && query.format_clause.is_none()
        && query.pipe_operators.is_empty()
}

/// `x [NOT] IN (SELECT e FROM <functions only>)` as `[NOT] array_has((SELECT array_agg(e) FROM ...), x)`: a set
/// that reads no table is computed once as a scalar subquery, which the node runs anywhere in an expression (inside
/// a `CASE`, as Grafana's query builder writes it), where an `IN` subquery is only planned as a top-level filter.
pub(super) fn constant_set(expr: &Expr) -> Option<Expr> {
    let Expr::InSubquery { expr: needle, subquery, negated } = expr else {
        return None;
    };
    let SetExpr::Select(select) = subquery.body.as_ref() else {
        return None;
    };
    let reads_no_table = !select.from.is_empty()
        && select.from.iter().all(|item| {
            is_function_table(&item.relation)
                && item.joins.iter().all(|join| is_function_table(&join.relation))
        });
    if !reads_no_table
        || subquery.order_by.is_some()
        || subquery.limit_clause.is_some()
        || !only_order_and_limit(subquery)
        || !only_columns_from_and_filter(select, true)
    {
        return None;
    }
    let [item] = select.projection.as_slice() else {
        return None;
    };
    let element = match item {
        SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => expr.to_string(),
        _ => return None,
    };
    let from = select.from.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
    let filter =
        select.selection.as_ref().map_or_else(String::new, |cond| format!(" WHERE {cond}"));
    let set = format!("FROM {from}{filter}");
    let not = if *negated { "NOT " } else { "" };
    // `IN`'s three values: false over no rows (where array_agg is NULL), NULL for a NULL `x` or when `x` is not
    // found and the set holds a NULL, else whether `x` is found; `NOT IN` is its negation.
    parsed(&format!(
        "{not}(CASE WHEN (SELECT count(*) {set}) = 0 THEN false \
         WHEN ({needle}) IS NULL THEN NULL \
         WHEN array_has((SELECT array_agg({element}) {set}), {needle}) THEN true \
         WHEN (SELECT count(*) - count({element}) {set}) > 0 THEN NULL \
         ELSE false END)"
    ))
}

/// Whether `factor` is a derived table that reads no table: what [`derived_of`] makes of a function in `FROM`.
fn is_function_table(factor: &TableFactor) -> bool {
    match factor {
        TableFactor::Derived { subquery, .. } => {
            matches!(subquery.body.as_ref(), SetExpr::Select(select) if select.from.is_empty())
        }
        _ => false,
    }
}

/// The rewrites of the `SELECT`s of `query`'s common table expressions and body (each branch of a set operation, each
/// derived table in their `FROM`), then of its `ORDER BY`.
pub(super) fn rewrite_query(query: &mut Query, reads: &CatalogueReads) {
    if let Some(with) = &mut query.with {
        for table in &mut with.cte_tables {
            rewrite_query(&mut table.query, reads);
        }
    }
    rewrite_body(&mut query.body, reads);
    if let Some(sorted) = sorted_by_subquery(query) {
        *query = sorted;
    }
}

/// A query whose `ORDER BY` holds a subquery, as the same query sorted by a hidden column of its `SELECT`:
/// `SELECT a AS x ... ORDER BY f(subquery), 1` is `SELECT x FROM (SELECT a AS x, f(subquery) AS __sort1 ...) AS
/// __sorted ORDER BY __sort1, x`, because the node plans subqueries in the columns of a `SELECT`, not in its order.
/// Only a single `SELECT` without grouping whose columns all have names.
fn sorted_by_subquery(query: &Query) -> Option<Query> {
    let order_by = query.order_by.as_ref()?;
    let OrderByKind::Expressions(keys) = &order_by.kind;
    if !keys.iter().any(|key| has_subquery(&key.expr)) {
        return None;
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if !only_order_and_limit(query) || !only_columns_from_and_filter(select, false) {
        return None;
    }
    let names: Vec<String> = select
        .projection
        .iter()
        .map(|item| match item {
            SelectItem::ExprWithAlias { alias, .. } => Some(alias.to_string()),
            SelectItem::UnnamedExpr(Expr::Identifier(ident)) => Some(ident.to_string()),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let mut columns: Vec<String> = select.projection.iter().map(ToString::to_string).collect();
    let mut order = Vec::new();
    for (at, key) in keys.iter().enumerate() {
        let target = match &key.expr {
            expr if has_subquery(expr) => {
                let hidden = format!("__sort{}", at + 1);
                columns.push(format!("{expr} AS {hidden}"));
                hidden
            }
            Expr::Value(value) => match &value.value {
                SqlValue::Number(number, _) => {
                    let position: usize = number.parse().ok()?;
                    names.get(position.checked_sub(1)?)?.clone()
                }
                _ => return None,
            },
            Expr::Identifier(ident) if names.contains(&ident.to_string()) => ident.to_string(),
            _ => return None,
        };
        order.push(format!("{target}{}", key.options));
    }
    let from = select.from.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
    let filter =
        select.selection.as_ref().map_or_else(String::new, |cond| format!(" WHERE {cond}"));
    let limit = query.limit_clause.as_ref().map_or_else(String::new, |limit| format!("{limit}"));
    let sql = format!(
        "SELECT {} FROM (SELECT {} FROM {from}{filter}) AS __sorted ORDER BY {}{limit}",
        names.join(", "),
        columns.join(", "),
        order.join(", ")
    );
    match Parser::parse_sql(&Dialect, &sql).ok()?.pop()? {
        Statement::Query(query) => Some(*query),
        _ => None,
    }
}

fn rewrite_body(body: &mut SetExpr, reads: &CatalogueReads) {
    match body {
        SetExpr::Select(select) => rewrite_select(select, reads),
        SetExpr::Query(query) => rewrite_query(query, reads),
        SetExpr::SetOperation { left, right, .. } => {
            rewrite_body(left, reads);
            rewrite_body(right, reads);
        }
        _ => {}
    }
}

/// A `SELECT` with its functions in `FROM` as derived tables and, when its `FROM` has no rows, its subqueries as
/// NULL.
fn rewrite_select(select: &mut Select, reads: &CatalogueReads) {
    if has_no_rows(select, reads) {
        for item in &mut select.projection {
            let expr = match item {
                SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => expr,
                _ => continue,
            };
            if has_subquery(expr)
                && let Some(null) = parsed(NULL_TEXT)
            {
                *expr = null;
            }
        }
    }
    let mut bare_series = Vec::new();
    for item in &mut select.from {
        rewrite_from(item, reads, &mut bare_series);
    }
    value_of_bare_alias(select, &bare_series);
}

/// The relations of one item of `FROM` with their functions as derived tables, at any depth: a derived table's
/// query, and the relations of a join written between parentheses, are rewritten too. The aliases of the series
/// written `AS t` alone at this level go to `bare_series`.
fn rewrite_from(item: &mut TableWithJoins, reads: &CatalogueReads, bare_series: &mut Vec<Ident>) {
    rewrite_factor(&mut item.relation, reads, bare_series);
    for join in &mut item.joins {
        rewrite_factor(&mut join.relation, reads, bare_series);
    }
}

fn rewrite_factor(factor: &mut TableFactor, reads: &CatalogueReads, bare_series: &mut Vec<Ident>) {
    if let Some((derived, bare)) = derived_of(factor) {
        *factor = derived;
        bare_series.extend(bare);
        return;
    }
    match factor {
        TableFactor::Derived { subquery, .. } => rewrite_query(subquery, reads),
        TableFactor::NestedJoin { table_with_joins, .. } => {
            rewrite_from(table_with_joins, reads, bare_series)
        }
        _ => {}
    }
}

/// The protocol's set-returning functions (a row per element) that the node has no list form of to unnest.
const UNEXPANDED_SET_FUNCTIONS: [&str; 30] = [
    "aclexplode",
    "json_array_elements",
    "json_array_elements_text",
    "json_each",
    "json_each_text",
    "json_object_keys",
    "json_populate_recordset",
    "json_to_recordset",
    "jsonb_array_elements",
    "jsonb_array_elements_text",
    "jsonb_each",
    "jsonb_each_text",
    "jsonb_object_keys",
    "jsonb_path_query",
    "jsonb_populate_recordset",
    "jsonb_to_recordset",
    "pg_available_extensions",
    "pg_config",
    "pg_cursor",
    "pg_get_keywords",
    "pg_listening_channels",
    "pg_ls_dir",
    "pg_options_to_table",
    "pg_partition_tree",
    "pg_show_all_settings",
    "pg_tablespace_databases",
    "pg_timezone_abbrevs",
    "pg_timezone_names",
    "regexp_matches",
    "regexp_split_to_table",
];

/// A function in `FROM` as the derived table it gives: `generate_series`, `range`, `string_to_table` and
/// `generate_subscripts` a row per element of their list, `unnest` a row per element, any other function one row
/// with its value (a scalar function in `FROM` is one row); the column takes the alias's name (or the function's).
/// A set-returning function without a list form ([`UNEXPANDED_SET_FUNCTIONS`]) is left for the planner to refuse.
fn derived_of(factor: &TableFactor) -> Option<(TableFactor, Option<Ident>)> {
    // `WITH ORDINALITY` adds a column, and `LATERAL` reads the tables before it: neither is this derived table.
    let (name, args, alias) = match factor {
        TableFactor::Table { name, args: Some(args), alias, with_ordinality: false, .. } => {
            (name, &args.args, alias)
        }
        TableFactor::Function { name, args, alias, lateral: false, with_ordinality: false } => {
            (name, args, alias)
        }
        _ => return None,
    };
    let function = last_part(name)?;
    // A search function (026 FR-054, FR-055) gives the rows of its search, and `chunks()` (FR-057) the passages of
    // its text: the planner reads them as tables.
    if crate::table_chunks::is_table_function(&function) {
        return None;
    }
    // `AS t(c)` names the table `t` and its column `c`; more than one column is not a function of one value. The
    // series (`generate_series`, `range`) name their column `value`, as the reference's table functions do, unless
    // the alias names it; under `AS t` alone, a bare `t` is that value too, as the protocol reads it
    // ([`value_of_bare_alias`]).
    let series = matches!(function.as_str(), "generate_series" | "range");
    let (alias, column, bare) = match alias {
        None if series => (function.clone(), SERIES_COLUMN.to_owned(), None),
        None => (function.clone(), function.clone(), None),
        Some(alias) => match alias.columns.as_slice() {
            [] if series => {
                (alias.name.to_string(), SERIES_COLUMN.to_owned(), Some(alias.name.clone()))
            }
            [] => (alias.name.to_string(), alias.name.to_string(), None),
            [column] => (alias.name.to_string(), column.name.to_string(), None),
            _ => return None,
        },
    };
    // A set-returning function the node cannot expand stays in FROM, where the planner refuses it: one row
    // holding its list would be a different answer.
    if UNEXPANDED_SET_FUNCTIONS.contains(&function.as_str()) {
        return None;
    }
    let texts: Vec<String> = args.iter().map(ToString::to_string).collect();
    let args = texts.join(", ");
    let value = match (function.as_str(), texts.as_slice()) {
        ("generate_series", _) => format!("unnest(generate_series({args}))"),
        ("range", _) => format!("unnest(range({args}))"),
        ("unnest", _) => format!("unnest({args})"),
        ("string_to_table", _) => format!("unnest(string_to_array({args}))"),
        // The subscripts of the one dimension of a list, from 1; none for another dimension.
        ("generate_subscripts", [list, dimension]) => format!(
            "unnest(generate_series(1, CASE WHEN ({dimension}) = 1 \
             THEN COALESCE(array_length({list}, 1), 0) ELSE 0 END))"
        ),
        ("generate_subscripts", _) => return None,
        _ => format!("{name}({args})"),
    };
    let sql = format!("SELECT * FROM (SELECT {value} AS {column}) AS {alias}");
    let mut statements = Parser::parse_sql(&Dialect, &sql).ok()?;
    let Statement::Query(query) = statements.pop()? else {
        return None;
    };
    let SetExpr::Select(select) = *query.body else {
        return None;
    };
    select.from.into_iter().next().map(|item| (item.relation, bare))
}

/// The column of a series in `FROM` (`generate_series`, `range`) without a column alias.
const SERIES_COLUMN: &str = "value";

/// Whether `factor` reads a collection: a table that is not one of the catalogue's (under `pg_catalog` or
/// `information_schema`, or a `pg_` name alone), whose columns the text does not tell.
fn reads_a_collection(factor: &TableFactor) -> bool {
    match factor {
        TableFactor::Table { name, args: None, .. } => match name.0.len() {
            1 => !last_part(name).is_some_and(|table| table.starts_with("pg_")),
            2 => !last_part(&ObjectName(vec![name.0[0].clone()]))
                .is_some_and(|schema| schema == PG_CATALOG || schema == INFORMATION_SCHEMA),
            _ => true,
        },
        TableFactor::NestedJoin { .. } => true,
        TableFactor::Derived { .. } => !is_function_table(factor),
        _ => false,
    }
}

/// `select` with each bare `t` of a series written `AS t` (in `aliases`) as `t.value`, as the protocol reads the
/// alias of a function of one column as its value (Grafana's builder writes `s[i]` over `generate_series(...) AS
/// i`); a bare `t` in its columns keeps the name `t`. Only when no collection is read beside, whose own column `t`
/// would come first.
fn value_of_bare_alias(select: &mut Select, aliases: &[Ident]) {
    let collection = select.from.iter().any(|item| {
        reads_a_collection(&item.relation)
            || item.joins.iter().any(|join| reads_a_collection(&join.relation))
    });
    if aliases.is_empty() || collection {
        return;
    }
    let names = |ident: &Ident| {
        aliases.iter().any(|alias| match (alias.quote_style, ident.quote_style) {
            (None, None) => alias.value.eq_ignore_ascii_case(&ident.value),
            _ => alias.value == ident.value,
        })
    };
    let value_of =
        |ident: &Ident| Expr::CompoundIdentifier(vec![ident.clone(), Ident::new(SERIES_COLUMN)]);
    for item in &mut select.projection {
        if let SelectItem::UnnamedExpr(Expr::Identifier(ident)) = item
            && names(ident)
        {
            let alias = ident.clone();
            *item = SelectItem::ExprWithAlias { expr: value_of(&alias), alias };
        }
    }
    let _ = visit_expressions_mut(select, |expr| {
        if let Expr::Identifier(ident) = expr
            && names(ident)
        {
            let value = value_of(ident);
            *expr = value;
        }
        ControlFlow::<()>::Continue(())
    });
}

/// `array(SELECT e FROM ... WHERE ... ORDER BY ...)` as `(SELECT array_agg(e ORDER BY ...) FROM ... WHERE ...)`.
/// Only that form: a `DISTINCT`, grouping or `LIMIT` would be lost in the aggregate.
pub(super) fn array_of(query: &Query) -> Option<Expr> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if query.limit_clause.is_some()
        || !only_order_and_limit(query)
        || !only_columns_from_and_filter(select, false)
    {
        return None;
    }
    let [item] = select.projection.as_slice() else {
        return None;
    };
    let element = match item {
        SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => expr.to_string(),
        _ => return None,
    };
    let order = match &query.order_by {
        Some(order_by) => {
            let OrderByKind::Expressions(exprs) = &order_by.kind;
            let keys: Vec<String> = exprs
                .iter()
                .map(|key| match &key.expr {
                    // `ORDER BY 1` is the only column.
                    Expr::Value(value) if matches!(value.value, SqlValue::Number(..)) => {
                        format!("{element}{}", key.options)
                    }
                    _ => key.to_string(),
                })
                .collect();
            format!(" ORDER BY {}", keys.join(", "))
        }
        None => String::new(),
    };
    let from = select.from.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
    let filter =
        select.selection.as_ref().map_or_else(String::new, |cond| format!(" WHERE {cond}"));
    // Over no rows array_agg is NULL and `array(...)` the empty list: the empty list's NULL elements take the
    // aggregate's type in COALESCE.
    parsed(&format!(
        "COALESCE((SELECT array_agg({element}{order}) FROM {from}{filter}), make_array())"
    ))
}

//! Translated from the definitions of the indexes, the statistics and the partitions of utils/adt/ruleutils.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::access_method::index_method;
use teseladb_rel_catalog::forms::{Form, PgAm, PgIndex, PgPartitionedTable, PgStatisticExt};
use teseladb_rel_catalog::lsyscache::{
    get_attname, get_attoptions, get_atttypetypmodcoll, get_class, get_namespace_name_or_temp,
    get_tablespace_name,
};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_class::RELKIND_PARTITIONED_INDEX;
use teseladb_rel_core::ids::pg_statistic_ext as x;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::quote::{quote_identifier, quote_qualified_identifier};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::partition::{
    PARTITION_STRATEGY_HASH, PARTITION_STRATEGY_LIST, PARTITION_STRATEGY_RANGE, partition_qual,
};
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{BoolExpr, BoolExprType, Node};

use super::constant::literal;
use super::expression_text;
use super::objects::{
    collation_name, missing, opclass_name, operator_name, plain_relation_name,
    qualified_relation_name, relation_name,
};
use super::simple::looks_like_function;
use super::writer::{PrettyFlags, internal};
use crate::analyze::utility::like::read_tree;

/// `INDOPTION_DESC`.
const DESCENDING: i16 = 1;
/// `INDOPTION_NULLS_FIRST`.
const NULLS_FIRST: i16 = 2;

/// The expressions of a list kept in a catalog.
pub(super) fn trees(text: &Option<String>) -> SqlResult<Vec<Node>> {
    match text.as_deref().map(read_tree).transpose()? {
        None => Ok(Vec::new()),
        Some(Node::List(list)) => Ok(list),
        Some(other) => internal(format!("unexpected node type found: {}", other.tag())),
    }
}

/// An expression, between parentheses if it is not a call.
fn key_text(
    s: &mut Session,
    node: &Node,
    table: (Oid, &str),
    flags: PrettyFlags,
) -> SqlResult<String> {
    let text = expression_text(s, node, Some(table), false, false, flags)?;
    Ok(if looks_like_function(node) { text } else { format!("({text})") })
}

fn column_name(s: &mut Session, table: Oid, number: i16) -> SqlResult<String> {
    let name = get_attname(s, table, number, false)?.unwrap_or_default();
    Ok(quote_identifier(s, &name))
}

/// What a key has: its text, its type and its collation.
fn key(
    s: &mut Session,
    table: (Oid, &str),
    number: i16,
    exprs: &mut std::vec::IntoIter<Node>,
    flags: PrettyFlags,
) -> SqlResult<(String, Oid, Oid)> {
    if number != 0 {
        let name = column_name(s, table.0, number)?;
        let (of, _, collation) = get_atttypetypmodcoll(s, table.0, number)?;
        return Ok((name, of, collation));
    }
    let Some(expr) = exprs.next() else { return internal("too few entries in indexprs list") };
    let text = key_text(s, &expr, table, flags)?;
    let typed = describe(s, &expr)?;
    Ok((text, typed.oid, typed.collation))
}

/// `get_reloptions`.
fn options_text(s: &Session, options: &[String]) -> String {
    let option = |option: &String| {
        let (name, value) = option.split_once('=').unwrap_or((option, ""));
        let is_plain = quote_identifier(s, value) == value;
        let value = if is_plain { value.to_owned() } else { literal(value) };
        format!("{}={value}", quote_identifier(s, name))
    };
    options.iter().map(option).collect::<Vec<_>>().join(", ")
}

fn texts(value: &Datum) -> SqlResult<Vec<String>> {
    let layout = ElementLayout::builtin(TEXTOID);
    let layout = layout.ok_or_else(|| SqlError::internal("the layout of text is missing"))?;
    let values = Array::from_datum(value, layout)?.values;
    values.iter().flatten().map(|v| v.as_str().map(str::to_owned)).collect()
}

/// `flatten_reloptions`.
pub(super) fn relation_options(s: &mut Session, oid: Oid) -> SqlResult<Option<String>> {
    let class = get_class(s, oid)?.ok_or_else(|| missing("relation", oid))?;
    Ok(class.reloptions.map(|options| options_text(s, &options)))
}

/// The tablespace of a relation if it is not that of the database.
pub(super) fn tablespace(s: &mut Session, oid: Oid) -> SqlResult<Option<String>> {
    let class = get_class(s, oid)?.ok_or_else(|| missing("relation", oid))?;
    if !class.reltablespace.is_valid() {
        return Ok(None);
    }
    let name = get_tablespace_name(s, class.reltablespace)?.unwrap_or_default();
    Ok(Some(quote_identifier(s, &name)))
}

/// What of an index is written.
#[derive(Clone, Copy, Default)]
pub(super) struct IndexParts<'a> {
    /// Only this column, by its number.
    pub column: i32,
    /// The operators of an exclusion constraint, which is what is written then.
    pub exclusion: Option<&'a [Oid]>,
    /// Only the columns.
    pub columns: bool,
    /// Without those that are not of the key.
    pub keys: bool,
    /// With its tablespace, and as of all the partitions.
    pub whole: bool,
    pub flags: PrettyFlags,
}

/// `pg_get_indexdef_worker`: the command that makes an index, or nothing if there is no such index.
pub(super) fn index(s: &mut Session, oid: Oid, parts: IndexParts<'_>) -> SqlResult<Option<String>> {
    let Some(row) = s.lookup(CacheId::Indexrelid, &[oid.into()])? else { return Ok(None) };
    let form = PgIndex::of(&row)?;
    let class = get_class(s, oid)?.ok_or_else(|| missing("relation", oid))?;
    let method = s.lookup(CacheId::Amoid, &[class.relam.into()])?;
    let method = PgAm::of(&*method.ok_or_else(|| missing("access method", class.relam))?)?;
    let ordered = index_method(s, method.amhandler)?.ordered;
    let mut exprs = trees(&form.indexprs)?.into_iter();
    let name = relation_name(s, form.indrelid)?;
    let table = (form.indrelid, &*name);
    let mut out = String::new();
    if !parts.columns {
        let method = quote_identifier(s, &method.amname);
        out = if parts.exclusion.is_some() {
            format!("EXCLUDE USING {method} (")
        } else {
            let unique = if form.indisunique { "UNIQUE " } else { "" };
            let index = quote_identifier(s, &class.relname);
            let is_partitioned = class.relkind == RELKIND_PARTITIONED_INDEX;
            let only = if is_partitioned && !parts.whole { "ONLY " } else { "" };
            let table = match parts.flags.schema {
                true => plain_relation_name(s, form.indrelid)?,
                false => qualified_relation_name(s, form.indrelid)?,
            };
            format!("CREATE {unique}INDEX {index} ON {only}{table} USING {method} (")
        };
    }
    let keys = form.indnkeyatts as usize;
    let mut separator = "";
    for (place, number) in form.indkey.0.iter().enumerate() {
        if parts.keys && place >= keys {
            break;
        }
        if parts.column == 0 {
            if place == keys {
                out.push_str(") INCLUDE (");
                separator = "";
            }
            out.push_str(separator);
        }
        separator = ", ";
        let (text, of, collation) = key(s, table, *number, &mut exprs, parts.flags)?;
        if parts.column != 0 && usize::try_from(parts.column) != Ok(place + 1) {
            continue;
        }
        out.push_str(&text);
        if parts.columns || place >= keys {
            continue;
        }
        let own = form.indcollation.0.get(place).copied().unwrap_or_default();
        if own.is_valid() && own != collation {
            out.push_str(&format!(" COLLATE {}", collation_name(s, own)?));
        }
        let class = form.indclass.0.get(place).copied().unwrap_or_default();
        let options = get_attoptions(s, oid, place as i16 + 1)?;
        out.push_str(&opclass_name(s, class, if options.is_some() { Oid::INVALID } else { of })?);
        if let Some(options) = &options {
            out.push_str(&format!(" ({})", options_text(s, &texts(options)?)));
        }
        if ordered {
            let option = form.indoption.0.get(place).copied().unwrap_or_default();
            out.push_str(match (option & DESCENDING != 0, option & NULLS_FIRST != 0) {
                (true, true) => " DESC",
                (true, false) => " DESC NULLS LAST",
                (false, true) => " NULLS FIRST",
                (false, false) => "",
            });
        }
        if let Some(operators) = parts.exclusion {
            let operator = operators.get(place).copied().unwrap_or_default();
            out.push_str(&format!(" WITH {}", operator_name(s, operator, of, of)?));
        }
    }
    if parts.columns {
        return Ok(Some(out));
    }
    out.push(')');
    out.push_str(if form.indnullsnotdistinct { " NULLS NOT DISTINCT" } else { "" });
    if let Some(options) = relation_options(s, oid)? {
        out.push_str(&format!(" WITH ({options})"));
    }
    if parts.whole
        && let Some(name) = tablespace(s, oid)?
    {
        out.push_str(if parts.exclusion.is_some() { " USING INDEX" } else { "" });
        out.push_str(&format!(" TABLESPACE {name}"));
    }
    if let Some(condition) = &form.indpred {
        let condition = read_tree(condition)?;
        let text = expression_text(s, &condition, Some(table), false, false, parts.flags)?;
        let is_constraint = parts.exclusion.is_some();
        let text = if is_constraint { format!("({text})") } else { text };
        out.push_str(&format!(" WHERE {text}"));
    }
    Ok(Some(out))
}

fn statistics_form(s: &mut Session, oid: Oid) -> SqlResult<Option<PgStatisticExt>> {
    let row = s.lookup(CacheId::Statextoid, &[oid.into()])?;
    row.map(|row| PgStatisticExt::of(&row)).transpose()
}

/// `pg_get_statisticsobj_worker`: the command that makes some extended statistics, or only their columns.
pub(super) fn statistics(
    s: &mut Session,
    oid: Oid,
    columns_only: bool,
) -> SqlResult<Option<String>> {
    let Some(form) = statistics_form(s, oid)? else { return Ok(None) };
    let mut columns = Vec::new();
    for number in &form.stxkeys.0 {
        columns.push(column_name(s, form.stxrelid, *number)?);
    }
    let name = relation_name(s, form.stxrelid)?;
    let flags = PrettyFlags { paren: true, ..PrettyFlags::default() };
    for expr in trees(&form.stxexprs)? {
        columns.push(key_text(s, &expr, (form.stxrelid, &name), flags)?);
    }
    let text = columns.join(", ");
    if columns_only {
        return Ok(Some(text));
    }
    let schema = get_namespace_name_or_temp(s, form.stxnamespace)?;
    let name = quote_qualified_identifier(s, schema.as_deref(), &form.stxname);
    let all = [
        (x::STATS_EXT_NDISTINCT, "ndistinct"),
        (x::STATS_EXT_DEPENDENCIES, "dependencies"),
        (x::STATS_EXT_MCV, "mcv"),
    ];
    let kinds = all.iter().filter(|(kind, _)| form.stxkind.contains(kind));
    let kinds: Vec<&str> = kinds.map(|(_, name)| *name).collect();
    let kinds = match columns.len() > 1 && kinds.len() < all.len() {
        true => format!(" ({})", kinds.join(", ")),
        false => String::new(),
    };
    let table = plain_relation_name(s, form.stxrelid)?;
    Ok(Some(format!("CREATE STATISTICS {name}{kinds} ON {text} FROM {table}")))
}

/// The expressions of some extended statistics.
pub(super) fn statistics_expressions(s: &mut Session, oid: Oid) -> SqlResult<Option<Vec<String>>> {
    let Some(form) = statistics_form(s, oid)? else { return Ok(None) };
    if form.stxexprs.is_none() {
        return Ok(None);
    }
    let name = relation_name(s, form.stxrelid)?;
    let mut texts = Vec::new();
    for expr in trees(&form.stxexprs)? {
        let table = Some((form.stxrelid, &*name));
        texts.push(expression_text(s, &expr, table, false, false, PrettyFlags::INDENT)?);
    }
    Ok(Some(texts))
}

/// `pg_get_partkeydef_worker`: what a table is partitioned by, or only its columns.
pub(super) fn partition_key_text(
    s: &mut Session,
    table: Oid,
    flags: PrettyFlags,
    columns_only: bool,
) -> SqlResult<Option<String>> {
    let Some(row) = s.lookup(CacheId::Partrelid, &[table.into()])? else { return Ok(None) };
    let form = PgPartitionedTable::of(&row)?;
    let strategy = match form.partstrat {
        PARTITION_STRATEGY_HASH => "HASH",
        PARTITION_STRATEGY_LIST => "LIST",
        PARTITION_STRATEGY_RANGE => "RANGE",
        other => return internal(format!("unexpected partition strategy: {other}")),
    };
    let name = relation_name(s, table)?;
    let mut exprs = trees(&form.partexprs)?.into_iter();
    let mut keys = Vec::new();
    for (place, number) in form.partattrs.0.iter().enumerate() {
        let (mut text, of, collation) = key(s, (table, &name), *number, &mut exprs, flags)?;
        if !columns_only {
            let own = form.partcollation.0.get(place).copied().unwrap_or_default();
            if own.is_valid() && own != collation {
                text.push_str(&format!(" COLLATE {}", collation_name(s, own)?));
            }
            let class = form.partclass.0.get(place).copied().unwrap_or_default();
            text.push_str(&opclass_name(s, class, of)?);
        }
        keys.push(text);
    }
    let keys = keys.join(", ");
    Ok(Some(if columns_only { keys } else { format!("{strategy} ({keys})") }))
}

/// `get_partition_qual_relid`: the condition a partition gives to its rows.
fn partition_condition(s: &mut Session, table: Oid) -> SqlResult<Option<Node>> {
    let conditions = partition_qual(s, table)?;
    Ok(match &conditions[..] {
        [] => None,
        [one] => Some(one.clone()),
        all => Some(Node::from(BoolExpr {
            boolop: BoolExprType::AndExpr,
            args: all.to_vec(),
            location: -1,
        })),
    })
}

/// `pg_get_partition_constraintdef`: the condition of a partition, or nothing without one.
pub(super) fn partition_condition_text(s: &mut Session, table: Oid) -> SqlResult<Option<String>> {
    let Some(condition) = partition_condition(s, table)? else { return Ok(None) };
    let name = relation_name(s, table)?;
    let table = Some((table, &*name));
    expression_text(s, &condition, table, false, false, PrettyFlags::INDENT).map(Some)
}

/// `pg_get_partconstrdef_string`: the condition a partition gives to its rows, over the columns of an alias, or an empty
/// text when it has none.
pub fn partition_text(s: &mut Session, table: Oid, alias: &str) -> SqlResult<String> {
    match partition_condition(s, table)? {
        Some(condition) => {
            let table = Some((table, alias));
            expression_text(s, &condition, table, true, false, PrettyFlags::default())
        }
        None => Ok(String::new()),
    }
}

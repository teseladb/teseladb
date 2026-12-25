//! Translated from utils/adt/misc.c, version.c and the part of tid.c that opens tables of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_names::rel::{PRODUCT, VERSION};
use teseladb_rel_core::functions::{F_HAS_TABLE_PRIVILEGE_OID_TEXT, F_REGCLASS, F_REGCOLLATIONOUT};
use teseladb_rel_core::ids::{pg_class, pg_rewrite, pg_type};
use teseladb_rel_core::result_type::type_name;
use teseladb_rel_core::services::{Direction, ScanSpec, WaitPolicy};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnTable, Oid, PgFn, Relation, Row, Session, SqlError, SqlResult,
    record, states,
};
use teseladb_rel_nodes::{Node, Query, from_text};

use crate::generated::keywords::KEYWORDS;
use crate::ids::Tid;
use crate::numutils::is_space;
use crate::support::{Ret, bad_parameter, get, get_opt, next_of_set, ok};
use crate::vector;

/// How many arguments a call has, or values its array if it was given as `VARIADIC`, and how many are null.
fn count_nulls(s: &mut Session, c: &FnCall<'_>) -> SqlResult<Option<(i32, i32)>> {
    let count = |all: &[Option<Datum>]| {
        (all.len() as i32, all.iter().filter(|v| v.is_none()).count() as i32)
    };
    if !c.info.variadic {
        return Ok(Some(count(c.args)));
    }
    let Some(array) = c.arg_opt(0) else { return Ok(None) };
    Ok(Some(count(&vector::open(s, array)?.values)))
}

fn num_nulls(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    Ok(count_nulls(s, c)?.map(|(_, nulls)| nulls.into()))
}

fn num_nonnulls(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    Ok(count_nulls(s, c)?.map(|(all, nulls)| (all - nulls).into()))
}

/// The type of the first argument.
fn type_of(c: &FnCall<'_>) -> Oid {
    c.info.arg_types.first().copied().unwrap_or(Oid::INVALID)
}

fn collation_for(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let of = type_of(c);
    if !of.is_valid() {
        return Ok(None);
    }
    if of != pg_type::UNKNOWNOID && !s.type_info(of)?.collation.is_valid() {
        let message = format!("collations are not supported by type {}", type_name(s, of));
        return Err(SqlError::new(states::DATATYPE_MISMATCH, message));
    }
    if !c.collation.is_valid() {
        return Ok(None);
    }
    s.call(F_REGCOLLATIONOUT, Oid::INVALID, &[Some(c.collation.into())])
}

fn keywords(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let desc = c.state.set.desc.clone();
    next_of_set(c, || {
        let desc = desc.ok_or_else(|| SqlError::internal("return type must be a row type"))?;
        let rows = KEYWORDS.iter().map(|(word, category, is_label)| {
            let category_text = match category {
                b'U' => "unreserved",
                b'C' => "unreserved (cannot be function or type name)",
                b'T' => "reserved (can be function or type name)",
                _ => "reserved",
            };
            let label_text = if *is_label { "can be bare label" } else { "requires AS" };
            let values: [Datum; 5] = [
                (*word).into(),
                Datum::Char(*category),
                (*is_label).into(),
                category_text.into(),
                label_text.into(),
            ];
            record::form(s, &desc, Row(values.into_iter().map(Some).collect()))
        });
        Ok(rows.collect::<SqlResult<Vec<Datum>>>()?.into_iter())
    })
}

/// The name between quotes that some text starts with, after its first quote, and what follows it.
fn quoted<'a>(text: &'a str, bad: &impl Fn(&str) -> SqlError) -> SqlResult<(String, &'a str)> {
    let mut rest = text;
    let mut name = String::new();
    loop {
        let (part, after) =
            rest.split_once('"').ok_or_else(|| bad("String has unclosed double quotes."))?;
        name.push_str(part);
        match after.strip_prefix('"') {
            Some(after) => {
                name.push('"');
                rest = after;
            }
            None if name.is_empty() => return Err(bad("Quoted identifier must not be empty.")),
            None => return Ok((name, after)),
        }
    }
}

fn is_first(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphabetic() || !byte.is_ascii()
}

/// The parts of a name, each one as the grammar would leave it.
fn identifier_parts(text: &str, is_strict: bool) -> SqlResult<Vec<String>> {
    let invalid = || bad_parameter(format!("string is not a valid identifier: \"{text}\""));
    let bad = |detail: &str| invalid().detail(detail);
    let skip = |t: &str| t.bytes().take_while(|b| is_space(*b)).count();
    let mut parts = Vec::new();
    let mut rest = &text[skip(text)..];
    loop {
        if let Some(inside) = rest.strip_prefix('"') {
            let (name, after) = quoted(inside, &bad)?;
            parts.push(name);
            rest = after;
        } else if rest.bytes().next().is_some_and(is_first) {
            let follows = |b: &u8| is_first(*b) || b.is_ascii_digit() || *b == b'$';
            let (name, after) = rest.split_at(rest.bytes().take_while(follows).count());
            parts.push(name.to_ascii_lowercase());
            rest = after;
        } else if rest.starts_with('.') {
            return Err(bad("No valid identifier before \".\"."));
        } else if !parts.is_empty() {
            return Err(bad("No valid identifier after \".\"."));
        } else {
            return Err(invalid());
        }
        rest = &rest[skip(rest)..];
        match rest.strip_prefix('.') {
            Some(after) => rest = &after[skip(after)..],
            None if rest.is_empty() || !is_strict => return Ok(parts),
            None => return Err(invalid()),
        }
    }
}

/// What a kind of relation is called.
fn noun(kind: u8) -> &'static str {
    match kind {
        pg_class::RELKIND_INDEX | pg_class::RELKIND_PARTITIONED_INDEX => "index",
        pg_class::RELKIND_SEQUENCE => "sequence",
        pg_class::RELKIND_VIEW => "view",
        pg_class::RELKIND_MATVIEW => "materialized view",
        pg_class::RELKIND_FOREIGN_TABLE => "foreign table",
        _ => "table",
    }
}

fn unsupported(message: impl Into<String>) -> SqlError {
    SqlError::unsupported(message)
}

/// Opens a relation that a statement can read.
fn open_table(s: &mut Session, oid: Oid) -> SqlResult<Rc<Relation>> {
    let access_share = 1;
    let txn = s.txn();
    txn.lock_table(s, oid, access_share, WaitPolicy::Block)?;
    let rel = s.relation(oid)?;
    let of = match rel.kind {
        pg_class::RELKIND_INDEX => "indexes",
        pg_class::RELKIND_PARTITIONED_INDEX => "partitioned indexes",
        pg_class::RELKIND_COMPOSITE_TYPE => "composite types",
        _ => return Ok(rel),
    };
    let message = format!("cannot open relation \"{}\"", rel.name);
    Err(SqlError::new(states::WRONG_OBJECT_TYPE, message)
        .detail(format!("This operation is not supported for {of}.")))
}

/// The relation that has the places of the rows of another one, which is itself or the one that a view shows them of.
fn with_places(s: &mut Session, rel: Rc<Relation>) -> SqlResult<Rc<Relation>> {
    s.check_stack()?;
    let args = [Some(rel.oid.into()), Some("SELECT".into())];
    let may = s.call(F_HAS_TABLE_PRIVILEGE_OID_TEXT, Oid::INVALID, &args)?;
    if !may.map(|m| m.as_bool()).transpose()?.unwrap_or_default() {
        let message = format!("permission denied for {} {}", noun(rel.kind), rel.name);
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    match rel.kind {
        pg_class::RELKIND_VIEW => {
            let table = table_of_view(s, &rel)?;
            let table = open_table(s, table)?;
            with_places(s, table)
        }
        pg_class::RELKIND_RELATION
        | pg_class::RELKIND_INDEX
        | pg_class::RELKIND_SEQUENCE
        | pg_class::RELKIND_TOASTVALUE
        | pg_class::RELKIND_MATVIEW => Ok(rel),
        _ => {
            let schema = s.need(CacheId::Namespaceoid, &[rel.namespace.into()])?;
            let schema = schema.str(teseladb_rel_core::ids::pg_namespace::NSPNAME)?.to_owned();
            let name = &rel.name;
            Err(unsupported(format!(
                "cannot look at latest visible tid for relation \"{schema}.{name}\""
            )))
        }
    }
}

fn has_rows(s: &mut Session, rel: &Rc<Relation>) -> SqlResult<bool> {
    if rel.kind == pg_class::RELKIND_SEQUENCE {
        return Ok(true);
    }
    let mut rows = s.store().scan(s, rel, ScanSpec::default())?;
    Ok(rows.next(s, Direction::Forward)?.is_some())
}

/// `ev_type` of the rule of a view.
const EVENT_SELECT: u8 = b'1';

/// The table whose `ctid` a view shows in its column of that name.
fn table_of_view(s: &mut Session, view: &Relation) -> SqlResult<Oid> {
    let at = view.desc.attributes.iter().position(|a| &*a.name == "ctid");
    let Some(at) = at else {
        return Err(unsupported("currtid cannot handle views with no CTID"));
    };
    if view.desc.attributes[at].type_oid != pg_type::TIDOID {
        return Err(unsupported("ctid isn't of type TID"));
    }
    let filter = [(pg_rewrite::EV_CLASS, view.oid.into())];
    let rules = s.catalog().scan(s, pg_rewrite::REWRITE_RELATION_ID, &filter)?;
    if rules.is_empty() {
        return Err(unsupported("the view has no rules"));
    }
    for rule in rules {
        let text = rule.str(pg_rewrite::EV_ACTION)?;
        let actions: Vec<Node> =
            from_text(text).map_err(|e| SqlError::internal(format!("a tree of a view: {e}")))?;
        if rule.need(pg_rewrite::EV_TYPE)?.as_char()? != EVENT_SELECT {
            continue;
        }
        let [Node::Query(query)] = &*actions else {
            return Err(unsupported("only one select rule is allowed in views"));
        };
        if let Some(table) = table_of_column(query, at as i16 + 1) {
            return Ok(table);
        }
        break;
    }
    Err(SqlError::internal("currtid cannot handle this view"))
}

/// The table whose `ctid` a column of a query is.
fn table_of_column(query: &Query, number: i16) -> Option<Oid> {
    let own_place = -1;
    let entry = query.target_list.iter().find_map(|t| match t {
        Node::TargetEntry(t) if t.resno == number => Some(t),
        _ => None,
    })?;
    let Some(Node::Var(var)) = &entry.expr else { return None };
    if var.varattno != own_place {
        return None;
    }
    let table = usize::try_from(var.varno).ok()?.checked_sub(1)?;
    match query.rtable.get(table)? {
        Node::RangeTblEntry(entry) => Some(entry.relid),
        _ => None,
    }
}

/// The last version of the row that was at a place. A row that is written again goes to another place and the old one does
/// not say which, as in the reference once it has cleaned the old version, so the answer is the place that was given. A
/// place says nothing of how large its table is: only one without rows has none.
fn latest_place(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let table = s.call(F_REGCLASS, Oid::INVALID, &[c.args[0].clone()])?;
    let table = table.map(|t| t.as_oid()).transpose()?.unwrap_or(Oid::INVALID);
    let rel = open_table(s, table)?;
    let rel = with_places(s, rel)?;
    let given = c.arg(1)?.clone();
    let Tid { block, offset } = Tid::read(given.as_bytes()?)?;
    if offset == 0 || !has_rows(s, &rel)? {
        let name = &rel.name;
        let message = format!("tid ({block}, {offset}) is not valid for relation \"{name}\"");
        return Err(bad_parameter(message));
    }
    ok(given)
}

/// The processor the server was made for.
const ARCH: &str = if cfg!(target_arch = "aarch64") { "aarch64" } else { "x86_64" };
/// The system the server was made for.
const SYSTEM: &str = if cfg!(target_os = "macos") { "apple-darwin" } else { "unknown-linux-gnu" };

fn version() -> String {
    let bits = usize::BITS;
    format!("{PRODUCT} {VERSION} on {ARCH}-{SYSTEM}, compiled by rustc, {bits}-bit")
}

/// The functions that give an index a faster way to order. The keys of `teseladb_rel_core::collate` are that way here, so
/// these only have to exist for the families of operators that name them.
const ORDER_SUPPORT: &[&str] = &[
    "btint2sortsupport",
    "btint2skipsupport",
    "btint4sortsupport",
    "btint4skipsupport",
    "btint8sortsupport",
    "btint8skipsupport",
    "btfloat4sortsupport",
    "btfloat8sortsupport",
    "btoidsortsupport",
    "btoidskipsupport",
    "btoid8sortsupport",
    "btoid8skipsupport",
    "btcharskipsupport",
    "btnamesortsupport",
    "bttextsortsupport",
    "bpchar_sortsupport",
    "date_sortsupport",
    "date_skipsupport",
    "macaddr_sortsupport",
    "network_sortsupport",
    "btboolskipsupport",
    "numeric_sortsupport",
    "bytea_sortsupport",
    "timestamp_sortsupport",
    "timestamp_skipsupport",
    "bttext_pattern_sortsupport",
    "btbpchar_pattern_sortsupport",
    "gist_point_sortsupport",
    "uuid_sortsupport",
    "uuid_skipsupport",
    "range_sortsupport",
];

pub(crate) fn register(table: &mut FnTable) {
    let nothing: PgFn = |_, _| ok(Datum::bytes([]));
    for name in ORDER_SUPPORT {
        table.add(&[(*name, nothing)]);
    }
    table.add(&[
        ("pg_num_nulls", num_nulls),
        ("pg_num_nonnulls", num_nonnulls),
        ("pg_error_on_null", |_, c| {
            let value: Option<&Datum> = get_opt(c.args, 0)?;
            let error = || SqlError::new(states::NULL_VALUE_NOT_ALLOWED, "null value not allowed");
            value.cloned().ok_or_else(error).map(Some)
        }),
        ("any_value_transfn", |_, c| Ok(c.arg_opt(0).cloned())),
        ("pg_typeof", |_, c| ok(type_of(c))),
        ("pg_collation_for", collation_for),
        ("pg_get_keywords", keywords),
        ("parse_ident", |_, c| {
            let parts = identifier_parts(get(c.args, 0)?, get(c.args, 1)?)?;
            let parts = parts.iter().map(String::as_str).collect();
            vector::array(pg_type::TEXTOID, parts).map(Some)
        }),
        ("currtid_byrelname", latest_place),
        ("pgsql_version", |_, _| ok(version())),
    ]);
}

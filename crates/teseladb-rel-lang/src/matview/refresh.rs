//! Translated from commands/matview.c of the reference (see NOTICE): `REFRESH MATERIALIZED VIEW`.

use teseladb_rel_catalog::acl::{class_check, relation_kind, require};
use teseladb_rel_catalog::forms::{Form, PgIndex, PgRewrite};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::{
    get_namespace_name, get_rel_relkind, quote_qualified_identifier,
};
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_class, pg_rewrite, pg_type};
use teseladb_rel_core::relation::{ElementLayout, Relation};
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::table_use::{ViewMaintenance, check_not_in_use};
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::Settings;
use teseladb_rel_nodes::pipeline::Params;
use teseladb_rel_nodes::{
    ACL_MAINTAIN, CmdType, Node, Query, RangeVar, RefreshMatViewStmt, from_text,
};
use teseladb_rel_parse::rewrite::acquire_rewrite_locks;

use teseladb_rel_plan::util::plancat::worked_index_predicate;

use super::{Fill, merge, plan_one, run};
use crate::links::Links;
use crate::tables::address;

const EXCLUSIVE_LOCK: i32 = 7;
const ACCESS_EXCLUSIVE_LOCK: i32 = 8;

/// The path no function can be hidden in: `RestrictSearchPath`.
const SAFE_PATH: &str = "search_path=pg_catalog, pg_temp";

/// What a refresh is asked to do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Refresh {
    /// Whether it is of a materialized view that was just made.
    pub create: bool,
    /// Whether it leaves it empty.
    pub skip_data: bool,
    /// Whether others can read it meanwhile.
    pub concurrent: bool,
}

/// That a relation is one of those `MAINTAIN` is about and the user can: `RangeVarCallbackMaintainsTable`.
fn check_maintains(s: &mut Session, name: &RangeVar, relation: Oid, _: Oid) -> SqlResult<()> {
    if !relation.is_valid() {
        return Ok(());
    }
    let kind = get_rel_relkind(s, relation)?;
    // It went away since its name was looked up.
    if kind == 0 {
        return Ok(());
    }
    let name = name.relname.as_deref().unwrap_or_default();
    let maintained = [
        pg_class::RELKIND_RELATION,
        pg_class::RELKIND_TOASTVALUE,
        pg_class::RELKIND_MATVIEW,
        pg_class::RELKIND_PARTITIONED_TABLE,
    ];
    if !maintained.contains(&kind) {
        let message = format!("\"{name}\" is not a table or materialized view");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
    }
    let user = s.user;
    require(class_check(s, relation, user, ACL_MAINTAIN)?, relation_kind(kind), name)
}

/// `REFRESH MATERIALIZED VIEW`
pub fn refresh(s: &mut Session, stmt: &RefreshMatViewStmt) -> SqlResult<ObjectAddress> {
    let malformed = || SqlError::internal("a refresh has no materialized view");
    let name = stmt.relation.as_deref().ok_or_else(malformed)?;
    let lock = if stmt.concurrent { EXCLUSIVE_LOCK } else { ACCESS_EXCLUSIVE_LOCK };
    let how = Lookup { lock, ..Lookup::default() };
    let view = range_var_relid(s, name, how, Some(&mut check_maintains))?;
    let what = Refresh { create: false, skip_data: stmt.skip_data, concurrent: stmt.concurrent };
    refresh_by_oid(s, view, what)?;
    Ok(address(view))
}

/// Fills a materialized view again, or empties it: `RefreshMatViewByOid`. Its owner runs its query, with nothing that
/// outlives it and with a path that nobody can hide a function in. Gives the number of rows of the query.
pub fn refresh_by_oid(s: &mut Session, view: Oid, what: Refresh) -> SqlResult<u64> {
    let view = s.relation(view)?;
    let owner = view.row.oid(pg_class::RELOWNER)?;
    let outside = *s.slot::<SecurityContext>();
    let restricted = SecurityContext { restricted: true, ..SecurityContext::default() };
    as_user(s, owner, restricted, |s| {
        let layout = ElementLayout::builtin(pg_type::TEXTOID)
            .ok_or_else(|| SqlError::internal("the texts have no layout"))?;
        let path = Array::vector(pg_type::TEXTOID, vec![Some(Datum::text(SAFE_PATH))]);
        let settings = *s.slot::<Settings>();
        let level = (settings.enter)(s, &path.to_datum(layout)?)?;
        let rows = replace_rows(s, &view, what, outside)?;
        // What the functions of the query set of the variables goes with it.
        (settings.undo)(s, level)?;
        Ok(rows)
    })
}

/// Whether the rows of two versions can be matched by an index: a unique one over plain columns and all the rows. A condition
/// that is always met leaves none out.
pub(super) fn is_usable_unique_index(s: &mut Session, index: &Relation) -> SqlResult<bool> {
    let Some(info) = &index.index else { return Ok(false) };
    let of = PgIndex::of(&info.row)?;
    Ok(of.indisunique
        && of.indimmediate
        && of.indisvalid
        && worked_index_predicate(s, info)?.is_empty()
        && of.indnatts > 0
        && of.indkey.0.iter().all(|column| *column > 0))
}

fn has_usable_index(s: &mut Session, view: &Relation) -> SqlResult<bool> {
    for index in &view.indexes {
        let index = s.relation(*index)?;
        if is_usable_unique_index(s, &index)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The only action of the only rule of a materialized view: its query.
fn query_of(s: &mut Session, view: &Relation) -> SqlResult<Query> {
    let name = &view.name;
    let wrong = |what: &str| Err(SqlError::internal(what.replace("%s", name)));
    let of_view = [(pg_rewrite::EV_CLASS, view.oid.into())];
    let rules = if view.row.bool(pg_class::RELHASRULES)? {
        s.catalog().scan(s, PgRewrite::CATALOG, &of_view)?
    } else {
        Vec::new()
    };
    let rule = match &rules[..] {
        [] => return wrong("materialized view \"%s\" is missing rewrite information"),
        [rule] => PgRewrite::of(rule)?,
        _ => return wrong("materialized view \"%s\" has too many rules"),
    };
    // The numbers of the catalog are those of `CmdType`.
    if rule.ev_type != b'0' + CmdType::CmdSelect as u8 || !rule.is_instead {
        return wrong("the rule for materialized view \"%s\" is not a SELECT INSTEAD OF rule");
    }
    let read = from_text(&rule.ev_action);
    match read.map_err(|e| SqlError::internal(format!("a rule is wrong: {e}")))? {
        Node::List(actions) => match <[Node; 1]>::try_from(actions) {
            Ok([Node::Query(query)]) => Ok(*query),
            _ => wrong("the rule for materialized view \"%s\" is not a single action"),
        },
        _ => wrong("the rule for materialized view \"%s\" is not a single action"),
    }
}

/// `SetMatViewPopulatedState`
pub(super) fn set_populated(s: &mut Session, view: Oid, populated: bool) -> SqlResult<()> {
    let row = s.need(CacheId::Reloid, &[view.into()])?;
    let row = row.with(pg_class::RELISPOPULATED, Some(populated.into()));
    s.catalog().update(s, pg_class::RELATION_RELATION_ID, row)?;
    increment(s)
}

fn check_options(view: &Relation, what: Refresh) -> SqlResult<()> {
    if view.kind != pg_class::RELKIND_MATVIEW {
        let message = format!("\"{}\" is not a materialized view", view.name);
        return Err(SqlError::unsupported(message));
    }
    if what.concurrent && !view.row.bool(pg_class::RELISPOPULATED)? {
        return Err(SqlError::unsupported(
            "CONCURRENTLY cannot be used when the materialized view is not populated",
        ));
    }
    if what.concurrent && what.skip_data {
        let message = "REFRESH options CONCURRENTLY and WITH NO DATA cannot be used together";
        return Err(SqlError::new(states::SYNTAX_ERROR, message));
    }
    Ok(())
}

fn replace_rows(
    s: &mut Session,
    view: &Relation,
    what: Refresh,
    outside: SecurityContext,
) -> SqlResult<u64> {
    check_options(view, what)?;
    let mut query = query_of(s, view)?;
    if what.concurrent && !has_usable_index(s, view)? {
        let schema = get_namespace_name(s, view.namespace)?;
        let name = quote_qualified_identifier(s, schema.as_deref(), &view.name);
        let message = format!("cannot refresh materialized view \"{name}\" concurrently");
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message)
            .hint("Create a unique index with no WHERE clause on one or more columns of the materialized view."));
    }
    let command =
        if what.create { "CREATE MATERIALIZED VIEW" } else { "REFRESH MATERIALIZED VIEW" };
    check_not_in_use(s, view.oid, &view.name, command)?;
    set_populated(s, view.oid, !what.skip_data)?;
    let persistence =
        if what.concurrent { pg_class::RELPERSISTENCE_TEMP } else { view.persistence };
    let links = *s.slot::<Links>();
    let table = (links.new_heap)(s, view.oid, persistence)?;
    let mut rows = 0;
    if !what.skip_data {
        acquire_rewrite_locks(s, &mut query, true, false)?;
        let plan = plan_one(s, query, None, command)?;
        rows = run(s, plan, Params::default(), &mut Fill { table })?;
    }
    if what.concurrent {
        let before = *s.slot::<ViewMaintenance>();
        let merged = merge::refresh_by_match(s, view.oid, table, outside);
        *s.slot::<ViewMaintenance>() = before;
        merged?;
    } else {
        (links.swap_heap)(s, view.oid, table, persistence)?;
    }
    Ok(rows)
}

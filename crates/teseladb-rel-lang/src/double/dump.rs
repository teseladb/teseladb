//! What the shell of the tests shows of the catalogs, in the columns of the queries that asked the reference the same.

use teseladb_rel_catalog::describe::description;
use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::fmgr::{FnCall, FnInfo, FnState};
use teseladb_rel_core::ids::{pg_authid, pg_class, pg_depend as dep, pg_type};
use teseladb_rel_core::{CacheId, Datum, Oid, Row, Session, SqlResult};
use teseladb_rel_nodes::hooks::Policies;
use teseladb_rel_nodes::{
    CmdType, Node, OnConflictAction, OnConflictExpr, Query, RTEPermissionInfo, RangeTblEntry,
    RangeVar, TargetEntry, to_text,
};

use super::resolve::expression;
use super::sql;
use crate::cast::text_of;

type View = fn(&mut Session) -> SqlResult<Vec<Vec<String>>>;

const VIEWS: [(&str, View); 16] = [
    ("functions", super::programs::functions),
    ("needs", super::programs::needs),
    ("casts", super::programs::casts),
    ("languages", super::programs::languages),
    ("transforms", super::programs::transforms),
    ("made", super::views::made),
    ("triggers", triggers),
    ("tree", tree),
    ("keys", keys),
    ("columns", columns),
    ("constraints", constraints),
    ("depends", depends),
    ("events", events),
    ("policies", policies),
    ("security", security),
    ("roles", roles),
];

/// The lines of a view, or those of a call.
pub fn run(s: &mut Session, asked: &str) -> SqlResult<Vec<String>> {
    if let Some(text) = asked.strip_prefix("call ") {
        return call(s, text);
    }
    if let Some(text) = asked.strip_prefix("secure ") {
        return secure(s, text);
    }
    if let Some(name) = asked.strip_prefix("rows ") {
        let mut lines: Vec<String> =
            super::views::rows_of(s, name)?.iter().map(|r| r.join("\t")).collect();
        lines.sort();
        return Ok(lines);
    }
    let view = VIEWS.iter().find(|v| v.0 == asked).unwrap_or_else(|| panic!("no view {asked}"));
    let mut lines: Vec<String> =
        view.1(s)?.iter().map(|r| r.join("\t").trim_end().to_owned()).collect();
    lines.sort();
    Ok(lines)
}

pub fn all<F: Form>(s: &mut Session) -> SqlResult<Vec<F>> {
    s.catalog().scan(s, F::CATALOG, &[])?.iter().map(|r| F::of(r)).collect()
}

pub fn told(value: bool) -> String {
    if value { "t" } else { "f" }.to_owned()
}

pub fn letter(value: u8) -> String {
    if value == 0 { String::new() } else { char::from(value).to_string() }
}

fn list<T: ToString>(values: &[T]) -> String {
    values.iter().map(T::to_string).collect::<Vec<_>>().join(" ")
}

fn name(s: &mut Session, relation: Oid) -> SqlResult<String> {
    if !relation.is_valid() {
        return Ok(String::new());
    }
    Ok(get_rel_name(s, relation)?.unwrap_or_else(|| "?".to_owned()))
}

pub fn is_new(oid: Oid) -> bool {
    oid.0 >= Oid::FIRST_NORMAL.0
}

fn triggers(s: &mut Session) -> SqlResult<Vec<Vec<String>>> {
    let found = all::<PgTrigger>(s)?;
    let known = all::<PgConstraint>(s)?;
    let mut out = Vec::new();
    for t in &found {
        let parent = found.iter().find(|p| p.oid == t.tgparentid);
        let args = match &t.tgargs {
            Some(value) => value.as_bytes()?.iter().map(|b| format!("{b:02x}")).collect(),
            None => String::new(),
        };
        out.push(vec![
            name(s, t.tgrelid)?,
            t.tgname.clone(),
            t.tgtype.to_string(),
            letter(t.tgenabled),
            told(t.tgisinternal),
            parent.map_or(Ok(String::new()), |p| name(s, p.tgrelid))?,
            told(t.tgdeferrable),
            told(t.tginitdeferred),
            t.tgnargs.to_string(),
            args,
            list(&t.tgattr.0),
            t.tgqual.clone().unwrap_or_default(),
            t.tgoldtable.clone().unwrap_or_default(),
            t.tgnewtable.clone().unwrap_or_default(),
            known
                .iter()
                .find(|c| c.oid == t.tgconstraint)
                .map_or(String::new(), |c| letter(c.contype)),
            name(s, t.tgconstrrelid)?,
        ]);
    }
    Ok(out)
}

fn tree(s: &mut Session) -> SqlResult<Vec<Vec<String>>> {
    let inherits = all::<PgInherits>(s)?;
    let indexes = all::<PgIndex>(s)?;
    let mut out = Vec::new();
    for c in all::<PgClass>(s)?.into_iter().filter(|c| is_new(c.oid)) {
        let mut from: Vec<_> = inherits.iter().filter(|i| i.inhrelid == c.oid).collect();
        from.sort_by_key(|i| i.inhseqno);
        let mut parents = Vec::new();
        for i in from {
            let pending = if i.inhdetachpending { "!" } else { "" };
            parents.push(format!("{}:{}{pending}", name(s, i.inhparent)?, i.inhseqno));
        }
        let index = indexes.iter().find(|i| i.indexrelid == c.oid);
        let default = s.lookup(CacheId::Partrelid, &[c.oid.into()])?;
        let default = default.map(|r| PgPartitionedTable::of(&r)).transpose()?;
        out.push(vec![
            c.relname.clone(),
            letter(c.relkind),
            told(c.relispartition),
            c.relpartbound.clone().unwrap_or_default(),
            told(c.relhassubclass),
            told(c.relhastriggers),
            parents.join(","),
            name(s, default.map_or(Oid::INVALID, |p| p.partdefid))?,
            index.map_or(String::new(), |i| told(i.indisvalid)),
        ]);
    }
    Ok(out)
}

fn keys(s: &mut Session) -> SqlResult<Vec<Vec<String>>> {
    let mut out = Vec::new();
    for p in all::<PgPartitionedTable>(s)? {
        out.push(vec![
            name(s, p.partrelid)?,
            letter(p.partstrat),
            p.partnatts.to_string(),
            list(&p.partattrs.0),
            list(&p.partclass.0),
            list(&p.partcollation.0),
            p.partexprs.clone().unwrap_or_default(),
        ]);
    }
    Ok(out)
}

fn columns(s: &mut Session) -> SqlResult<Vec<Vec<String>>> {
    let mut out = Vec::new();
    for a in all::<PgAttribute>(s)?.into_iter().filter(|a| is_new(a.attrelid) && a.attnum > 0) {
        out.push(vec![
            name(s, a.attrelid)?,
            a.attnum.to_string(),
            a.attname.clone(),
            told(a.attnotnull),
            told(a.attislocal),
            a.attinhcount.to_string(),
        ]);
    }
    Ok(out)
}

fn constraints(s: &mut Session) -> SqlResult<Vec<Vec<String>>> {
    let found = all::<PgConstraint>(s)?;
    let mut out = Vec::new();
    for c in found.iter().filter(|c| is_new(c.oid)) {
        let parent = found.iter().find(|p| p.oid == c.conparentid);
        out.push(vec![
            name(s, c.conrelid)?,
            c.conname.clone(),
            letter(c.contype),
            c.conkey.as_ref().map_or(String::new(), |k| list(k)),
            told(c.conislocal),
            c.coninhcount.to_string(),
            told(c.connoinherit),
            parent.map_or(Ok(String::new()), |p| name(s, p.conrelid))?,
            name(s, c.conindid)?,
            told(c.condeferrable),
            told(c.condeferred),
        ]);
    }
    Ok(out)
}

/// The dependencies of what this crate makes, and those of a table on another.
fn depends(s: &mut Session) -> SqlResult<Vec<Vec<String>>> {
    let own = [PgTrigger::CATALOG, PgPolicy::CATALOG, PgEventTrigger::CATALOG];
    let mut out = Vec::new();
    for row in s.catalog().scan(s, dep::DEPEND_RELATION_ID, &[])? {
        let (of, on) = (row.oid(dep::CLASSID)?, row.oid(dep::REFCLASSID)?);
        let how = row.char(dep::DEPTYPE)?;
        let relations = pg_class::RELATION_RELATION_ID;
        let object = row.oid(dep::OBJID)?;
        let table = of == relations && on == relations && {
            let kind = s.need(CacheId::Reloid, &[object.into()])?.char(pg_class::RELKIND)?;
            matches!(kind, pg_class::RELKIND_RELATION | pg_class::RELKIND_PARTITIONED_TABLE)
        };
        if !(own.contains(&of) || own.contains(&on) || table || matches!(how, b'P' | b'S')) {
            continue;
        }
        let of = ObjectAddress { catalog: of, object, sub: row.need(dep::OBJSUBID)?.as_i32()? };
        let sub = row.need(dep::REFOBJSUBID)?.as_i32()?;
        let on = ObjectAddress { catalog: on, object: row.oid(dep::REFOBJID)?, sub };
        let mut text = |of| description(s, of, false).map(Option::unwrap_or_default);
        out.push(vec![text(of)?, text(on)?, letter(how)]);
    }
    Ok(out)
}

fn events(s: &mut Session) -> SqlResult<Vec<Vec<String>>> {
    let mut out = Vec::new();
    for e in all::<PgEventTrigger>(s)? {
        let row = s.need(CacheId::Procoid, &[e.evtfoid.into()])?;
        let tags = e.evttags.unwrap_or_default().join(",");
        let function = PgProc::of(&row)?.proname;
        out.push(vec![e.evtname, e.evtevent, letter(e.evtenabled), tags, function]);
    }
    Ok(out)
}

/// The first superuser, who is called `ref` in the server that was asked.
pub fn role_is_first(role: Oid) -> bool {
    role.0 == pg_authid::BOOTSTRAP_SUPERUSERID as u32
}

fn policies(s: &mut Session) -> SqlResult<Vec<Vec<String>>> {
    let mut out = Vec::new();
    for p in all::<PgPolicy>(s)? {
        let mut roles = Vec::new();
        for role_oid in &p.polroles {
            let role = teseladb_rel_catalog::acl::role_name_opt(s, *role_oid)?;
            let first = role.is_some() && role_is_first(*role_oid);
            let role = if first { Some("ref".to_owned()) } else { role };
            roles.push(role.unwrap_or_else(|| "public".to_owned()));
        }
        out.push(vec![
            name(s, p.polrelid)?,
            p.polname,
            letter(p.polcmd),
            told(p.polpermissive),
            roles.join(","),
            p.polqual.unwrap_or_default(),
            p.polwithcheck.unwrap_or_default(),
        ]);
    }
    Ok(out)
}

fn security(s: &mut Session) -> SqlResult<Vec<Vec<String>>> {
    let tables = [pg_class::RELKIND_RELATION, pg_class::RELKIND_PARTITIONED_TABLE];
    let mut out = Vec::new();
    for c in all::<PgClass>(s)?.into_iter().filter(|c| is_new(c.oid)) {
        if tables.contains(&c.relkind) {
            out.push(vec![c.relname, told(c.relrowsecurity), told(c.relforcerowsecurity)]);
        }
    }
    Ok(out)
}

/// What the policies add to a query: `table command entry result permissions conflict returning`, from the tree that the
/// reference makes of a statement.
fn secure(s: &mut Session, text: &str) -> SqlResult<Vec<String>> {
    let (table, rest) = text.split_once(' ').expect("a table");
    let given: Vec<i32> = rest.split(' ').map(|n| n.parse().expect("a number")).collect();
    let [command, entry, result, permissions, conflict, returning] = given[..] else {
        panic!("{text}")
    };
    let var = RangeVar { relname: Some(table.to_owned()), inh: true, ..RangeVar::default() };
    let relation = crate::tables::open(s, &var, 1)?;
    let command = [
        CmdType::CmdSelect,
        CmdType::CmdUpdate,
        CmdType::CmdInsert,
        CmdType::CmdDelete,
        CmdType::CmdMerge,
    ][command as usize - 1];
    let action = [
        OnConflictAction::OnconflictNone,
        OnConflictAction::OnconflictNothing,
        OnConflictAction::OnconflictUpdate,
        OnConflictAction::OnconflictSelect,
    ][conflict as usize];
    let of = RangeTblEntry {
        relid: relation.oid,
        relkind: relation.kind,
        perminfoindex: 1,
        ..RangeTblEntry::default()
    };
    let mut rtable = vec![Node::from(RangeTblEntry::default()); entry as usize - 1];
    rtable.push(of.into());
    let info = RTEPermissionInfo {
        relid: relation.oid,
        required_perms: permissions as u64,
        ..RTEPermissionInfo::default()
    };
    let query = Query {
        command_type: command,
        result_relation: result,
        rtable,
        rteperminfos: vec![info.into()],
        on_conflict: (conflict != 0)
            .then(|| Box::new(OnConflictExpr { action, ..OnConflictExpr::default() })),
        returning_list: vec![TargetEntry::default().into(); returning as usize],
        ..Query::default()
    };
    let secure = s.slot::<Policies>().0;
    let found = secure(s, &query, entry)?;
    let mut out = vec![format!("depends\t{}", told(found.depends))];
    out.extend(found.quals.iter().map(|q| format!("qual\t{}", to_text(q))));
    for check in &found.checks {
        let Node::WithCheckOption(c) = check else { panic!("{check:?}") };
        let policy = c.polname.clone().unwrap_or_default();
        let (kind, table) = (c.kind as i32, c.relname.clone().unwrap_or_default());
        let qual = to_text(c.qual.as_ref().expect("a condition"));
        out.push(format!("check\t{kind}\t{table}\t{policy}\t{qual}"));
    }
    Ok(out)
}

/// Who the policies and the event triggers depend on.
fn roles(s: &mut Session) -> SqlResult<Vec<Vec<String>>> {
    let mut out = Vec::new();
    for d in all::<PgShdepend>(s)? {
        if ![PgPolicy::CATALOG, PgEventTrigger::CATALOG].contains(&d.classid) {
            continue;
        }
        let of = ObjectAddress::new(d.classid, d.objid);
        let role = teseladb_rel_catalog::acl::role_name(s, d.refobjid)?;
        let catalog = name(s, d.classid)?;
        let of = description(s, of, false)?.unwrap_or_default();
        out.push(vec![catalog, of, role, letter(d.deptype)]);
    }
    Ok(out)
}

/// `name(arguments)`: a table is written as `'t'::regclass`.
fn call(s: &mut Session, text: &str) -> SqlResult<Vec<String>> {
    let whole = format!("select {text}");
    let parsed = teseladb_rel_parse::parse(s, &whole)?;
    let Some(teseladb_rel_nodes::Node::SelectStmt(n)) = &parsed[0].stmt else { panic!("{text}") };
    let teseladb_rel_nodes::Node::ResTarget(target) = &n.target_list[0] else { panic!("{text}") };
    let Some(teseladb_rel_nodes::Node::FuncCall(f)) = &target.val else { panic!("{text}") };
    let name = f.funcname.last().and_then(|n| n.as_string()).expect("a name").to_owned();
    let mut p = teseladb_rel_parse::analyze::state::ParseState::default();
    let (mut args, mut types) = (Vec::new(), Vec::new());
    for arg in &f.args {
        let arg = expression(s, &mut p, arg, &[])?;
        types.push(teseladb_rel_nodes::typing::describe(s, &arg)?.oid);
        args.push(sql::evaluate(s, &arg, &Row(Vec::new()))?);
    }
    let filter = [(teseladb_rel_core::ids::pg_proc::PRONAME, Datum::text(&name))];
    let rows = s.catalog().scan(s, PgProc::CATALOG, &filter)?;
    let mut chosen = Oid::INVALID;
    for row in &rows {
        let row = PgProc::of(row)?;
        // A literal is a text, as far as the functions asked here go.
        let fits = |(given, wanted): (&Oid, &Oid)| {
            given == wanted || (*given == pg_type::UNKNOWNOID && *wanted == pg_type::TEXTOID)
        };
        if !chosen.is_valid() || types.iter().zip(&row.proargtypes.0).all(fits) {
            chosen = row.oid;
        }
    }
    let info = s.function(chosen)?;
    let info = FnInfo { arg_types: types, variadic: f.func_variadic, ..(*info).clone() };
    let mut state = FnState::default();
    let collation = Oid::INVALID;
    let mut call = FnCall { args: &args, collation, info: &info, state: &mut state };
    let result = s.invoke(&mut call)?;
    let rows = match state.set.rows.take() {
        Some(rows) => rows,
        None => vec![Row(vec![result])],
    };
    let mut out = Vec::new();
    for row in rows {
        let mut line = Vec::new();
        for value in &row.0 {
            line.push(match value {
                // The identifiers in the answers are all of relations.
                Some(Datum::Oid(relation)) => self::name(s, *relation)?,
                Some(Datum::Bool(b)) => told(*b),
                Some(value) => text_of(s, value, pg_type::INT4OID)?,
                None => "<null>".to_owned(),
            });
        }
        out.push(line.join("\t"));
    }
    Ok(out)
}

//! A session in memory over the catalogs of this crate.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_am::BTREE_AM_OID;
use teseladb_rel_core::{Oid, PgFn, Services, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Node, ObjectType, ObjectWithArgs, TypeName};
use teseladb_rel_testkit::Kit;

use crate::bootstrap::{BOOTSTRAP_SUPERUSER, HEAP_TABLE_AM, initial};
use crate::forms::{Form, PgAttribute, PgAuthid, PgClass, PgIndex, PgType, Vector};
use crate::known::PG_PUBLIC_NAMESPACE;
use crate::lease::{Leases, MemoryHost};
use crate::lsyscache::get_type;
use crate::namespace::{FunctionSearch, function_candidates, operator_by_types};
use crate::syscache::RelCatalog;
use crate::typcache::default_opclass;

/// A session with the initial catalogs.
pub fn kit() -> Kit {
    kit_with(&[])
}

/// The same with some functions.
pub fn kit_with(functions: &[(&'static str, PgFn)]) -> Kit {
    let initial = initial().expect("the initial catalogs");
    let versions = Rc::new(Leases::new(Rc::new(MemoryHost::new())));
    let catalog = RelCatalog::new(&initial, versions).expect("the catalogs");
    Kit::with_catalogs(functions, initial.tables, |services| Services {
        catalog: Rc::new(catalog),
        ..services
    })
}

/// Adds a role.
pub fn role(s: &mut Session, oid: Oid, name: &str, superuser: bool) {
    let row = PgAuthid {
        oid,
        rolname: name.to_owned(),
        rolsuper: superuser,
        rolinherit: true,
        rolconnlimit: -1,
        ..PgAuthid::default()
    };
    s.catalog().insert(s, PgAuthid::CATALOG, row.row()).expect("the role");
}

/// Writes the rows of a relation of a kind.
pub fn relation(s: &mut Session, name: &str, kind: u8, columns: &[(&str, Oid)]) -> Oid {
    let catalog = s.catalog();
    let oid = catalog.new_oid(s, PgClass::CATALOG).expect("an identifier");
    let class = PgClass {
        oid,
        relname: name.to_owned(),
        relnamespace: PG_PUBLIC_NAMESPACE,
        relowner: BOOTSTRAP_SUPERUSER,
        relam: if kind == b'i' { BTREE_AM_OID } else { HEAP_TABLE_AM },
        relfilenode: oid,
        relhasindex: kind == b'r',
        relpersistence: b'p',
        relkind: kind,
        relnatts: columns.len() as i16,
        relreplident: b'd',
        ..PgClass::default()
    };
    catalog.insert(s, PgClass::CATALOG, class.row()).expect("the relation");
    for (i, (name, type_oid)) in columns.iter().enumerate() {
        let form = get_type(s, *type_oid).expect("the type");
        let column = PgAttribute {
            attrelid: oid,
            attname: (*name).to_owned(),
            atttypid: *type_oid,
            attlen: form.typlen,
            attnum: i as i16 + 1,
            atttypmod: -1,
            attbyval: form.typbyval,
            attalign: form.typalign,
            attstorage: form.typstorage,
            attislocal: true,
            attcollation: form.typcollation,
            ..PgAttribute::default()
        };
        catalog.insert(s, PgAttribute::CATALOG, column.row()).expect("the column");
    }
    oid
}

/// Makes a table in `public` with the rows a statement would write, without its key.
pub fn table(s: &mut Session, name: &str, columns: &[(&str, Oid)]) -> Oid {
    let oid = relation(s, name, b'r', columns);
    crate::increment(s).expect("the change");
    oid
}

/// Makes a B-tree over some columns of a table.
pub fn index(s: &mut Session, table: Oid, name: &str, columns: &[i16], primary: bool) -> Oid {
    let rel = s.relation(table).expect("the table");
    let named: Vec<(&str, Oid)> = columns
        .iter()
        .map(|c| rel.desc.attribute(*c).map(|a| (&*a.name, a.type_oid)).expect("a column"))
        .collect();
    let oid = relation(s, name, b'i', &named);
    let class = |t: &(&str, Oid)| default_opclass(s, t.1, BTREE_AM_OID).expect("a class");
    let classes: Vec<Oid> = named.iter().map(class).collect();
    let row = PgIndex {
        indexrelid: oid,
        indrelid: table,
        indnatts: columns.len() as i16,
        indnkeyatts: columns.len() as i16,
        indisunique: primary,
        indisprimary: primary,
        indimmediate: true,
        indisvalid: true,
        indisready: true,
        indislive: true,
        indkey: Vector(columns.to_vec()),
        indcollation: Vector(vec![Oid::INVALID; columns.len()]),
        indclass: Vector(classes),
        indoption: Vector(vec![0; columns.len()]),
        ..PgIndex::default()
    };
    s.catalog().insert(s, PgIndex::CATALOG, row.row()).expect("the index");
    crate::increment(s).expect("the change");
    oid
}

/// The stages of 028 the tests of the names need: types written with their name alone or with their schema, and functions
/// and operators by their types.
pub fn names(s: &mut Session) {
    use teseladb_rel_nodes::definitions::Definitions;
    use teseladb_rel_nodes::pipeline::Pipeline;
    let stages = Pipeline { parse_type, find_type, ..Pipeline::default() };
    *s.slot::<Pipeline>() = stages;
    *s.slot::<Definitions>() =
        Definitions { find_function, find_operator, ..Definitions::default() };
}

fn parse_type(_: &mut Session, text: &str) -> SqlResult<TypeName> {
    let text = text.replace('"', "");
    let (text, bounds) = match text.strip_suffix("[]") {
        Some(element) => (element.to_owned(), vec![Node::Integer(-1)]),
        None => (text, Vec::new()),
    };
    let alias = match &*text {
        "integer" => "int4",
        "bigint" => "int8",
        "smallint" => "int2",
        "boolean" => "bool",
        "real" => "float4",
        "double precision" => "float8",
        "character" => "bpchar",
        "character varying" => "varchar",
        "bit varying" => "varbit",
        "time without time zone" => "time",
        "time with time zone" => "timetz",
        "timestamp without time zone" => "timestamp",
        "timestamp with time zone" => "timestamptz",
        other => other,
    };
    let names = alias.split('.').map(Node::string).collect();
    Ok(TypeName { names, array_bounds: bounds, ..TypeName::default() })
}

fn find_type(s: &mut Session, name: &TypeName) -> SqlResult<Option<(Oid, i32)>> {
    if let Some(schema) = crate::namespace::qualified_name(s, &name.names)?.schema {
        crate::namespace::lookup_explicit_namespace(s, &schema, false)?;
    }
    let oid = crate::namespace::by_name(s, PgType::CATALOG, &name.names, true)?;
    let oid = if name.array_bounds.is_empty() || !oid.is_valid() {
        oid
    } else {
        crate::lsyscache::get_array_type(s, oid)?
    };
    Ok(oid.is_valid().then_some((oid, -1)))
}

fn arguments(s: &mut Session, args: &[Node]) -> SqlResult<Vec<Oid>> {
    args.iter()
        .map(|arg| match arg {
            Node::TypeName(name) => crate::object::address::type_oid(s, name, false),
            _ => Ok(Oid::INVALID),
        })
        .collect()
}

fn find_function(
    s: &mut Session,
    _: ObjectType,
    of: &ObjectWithArgs,
    missing_ok: bool,
) -> SqlResult<Oid> {
    let args = arguments(s, &of.objargs)?;
    let search = FunctionSearch { nargs: Some(args.len()), ..FunctionSearch::default() };
    let found = function_candidates(s, &of.objname, search)?;
    let found = found.list.iter().find(|c| c.args == args).map(|c| c.oid);
    let missing = || SqlError::new(states::UNDEFINED_FUNCTION, "the function does not exist");
    if missing_ok { Ok(found.unwrap_or_default()) } else { found.ok_or_else(missing) }
}

fn find_operator(s: &mut Session, of: &ObjectWithArgs, missing_ok: bool) -> SqlResult<Oid> {
    let args = arguments(s, &of.objargs)?;
    let found = operator_by_types(s, &of.objname, args[0], args[1])?;
    let missing = || SqlError::new(states::UNDEFINED_FUNCTION, "the operator does not exist");
    if found.is_valid() || missing_ok { Ok(found) } else { Err(missing()) }
}

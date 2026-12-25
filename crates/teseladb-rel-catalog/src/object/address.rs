//! Translated from `get_object_address` of catalog/objectaddress.c of the reference (see NOTICE): the object a command
//! names, whatever its kind.

use teseladb_rel_core::ids::*;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::definitions::Definitions;
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Node, ObjectType, ObjectWithArgs, TypeName};

use super::{ObjectAddress, names, oid_by_name};
use crate::acl::role_oid;
use crate::dependency::is_shared;
use crate::describe;
use crate::forms::{Form, PgAm, PgPublicationRel, PgType};
use crate::lsyscache::{
    format_type_be, get_attnum, get_cast_oid, get_language_name, get_oid, get_rel_name,
    get_rel_relkind,
};
use crate::namespace::{
    Lookup, by_name, find_in_path, lookup_explicit_namespace, name_list_to_string, qualified_name,
    range_var, range_var_relid,
};

/// The object of a command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// The object. It has no identifier when it is not there and may not be.
    pub address: ObjectAddress,
    /// The relation it is or it is of, locked; 0 for none.
    pub relation: Oid,
}

impl From<ObjectAddress> for Found {
    fn from(address: ObjectAddress) -> Found {
        Found { address, relation: Oid::INVALID }
    }
}

/// How an object is looked for.
#[derive(Clone, Copy, Debug)]
pub struct Search {
    /// The mode of the lock it is left with.
    pub lock: i32,
    /// Whether it is no error that it does not exist.
    pub missing_ok: bool,
}

fn undefined(text: String) -> SqlError {
    SqlError::new(states::UNDEFINED_OBJECT, text)
}

/// The identifier, or the error of its absence.
fn or_missing(oid: Oid, missing_ok: bool, text: impl FnOnce() -> String) -> SqlResult<Oid> {
    if oid.is_valid() || missing_ok { Ok(oid) } else { Err(undefined(text())) }
}

pub(super) fn malformed(kind: ObjectType) -> SqlError {
    SqlError::internal(format!("the name of an object of the type {kind:?} is not of its shape"))
}

pub(super) fn list(kind: ObjectType, object: &Node) -> SqlResult<&[Node]> {
    if let Node::List(items) = object { Ok(items) } else { Err(malformed(kind)) }
}

pub(super) fn text(kind: ObjectType, object: Option<&Node>) -> SqlResult<&str> {
    object.and_then(Node::as_string).ok_or_else(|| malformed(kind))
}

pub(super) fn type_name(kind: ObjectType, object: Option<&Node>) -> SqlResult<&TypeName> {
    if let Some(Node::TypeName(name)) = object { Ok(name) } else { Err(malformed(kind)) }
}

pub(super) fn with_args(kind: ObjectType, object: &Node) -> SqlResult<&ObjectWithArgs> {
    if let Node::ObjectWithArgs(of) = object { Ok(of) } else { Err(malformed(kind)) }
}

/// Locks an object that is not a relation. The identifiers of two catalogs can be the same, and then one waits for the
/// other without need. Those the whole cluster has are locked for the sessions of every database.
pub fn lock_object(s: &mut Session, address: ObjectAddress, mode: i32) -> SqlResult<()> {
    let lock = |s: &mut Session| s.txn().lock_table(s, address.object, mode, WaitPolicy::Block);
    where_it_is(s, address, lock).map(|_| ())
}

/// Releases a lock that [`lock_object`] took.
pub fn unlock_object(s: &mut Session, address: ObjectAddress, mode: i32) {
    where_it_is(s, address, |s| s.txn().unlock_table(s, address.object, mode));
}

/// Does something in the database of an object, which is none for those of the whole cluster.
fn where_it_is<R>(s: &mut Session, address: ObjectAddress, work: impl Fn(&mut Session) -> R) -> R {
    let database = s.database;
    if is_shared(address.catalog) {
        s.database = Oid::INVALID;
    }
    let done = work(s);
    s.database = database;
    done
}

/// The kind of relation a command is for, for the message of when it is another.
fn relation_noun(kind: ObjectType) -> Option<(&'static str, &'static [u8])> {
    use pg_class::*;
    Some(match kind {
        ObjectType::ObjectIndex => ("an index", &[RELKIND_INDEX, RELKIND_PARTITIONED_INDEX]),
        ObjectType::ObjectSequence => ("a sequence", &[RELKIND_SEQUENCE]),
        ObjectType::ObjectTable => ("a table", &[RELKIND_RELATION, RELKIND_PARTITIONED_TABLE]),
        ObjectType::ObjectView => ("a view", &[RELKIND_VIEW]),
        ObjectType::ObjectMatview => ("a materialized view", &[RELKIND_MATVIEW]),
        ObjectType::ObjectForeignTable => ("a foreign table", &[RELKIND_FOREIGN_TABLE]),
        _ => return None,
    })
}

fn open(s: &mut Session, names: &[Node], how: Search) -> SqlResult<Oid> {
    let var = range_var(names)?;
    let how = Lookup { lock: how.lock, missing_ok: how.missing_ok, wait: WaitPolicy::Block };
    range_var_relid(s, &var, how, None)
}

fn relation(s: &mut Session, kind: ObjectType, names: &[Node], how: Search) -> SqlResult<Found> {
    let oid = open(s, names, how)?;
    let address = ObjectAddress::new(pg_class::RELATION_RELATION_ID, oid);
    if !oid.is_valid() {
        return Ok(address.into());
    }
    let relkind = get_rel_relkind(s, oid)?;
    let (noun, kinds) = relation_noun(kind).ok_or_else(|| malformed(kind))?;
    if !kinds.contains(&relkind) {
        let name = get_rel_name(s, oid)?.unwrap_or_default();
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, format!("\"{name}\" is not {noun}")));
    }
    Ok(Found { address, relation: oid })
}

/// The relation and the name of something of it, from their names in one list.
fn split_last<'a>(
    kind: ObjectType,
    object: &'a Node,
    short: &'static str,
) -> SqlResult<(&'a [Node], &'a str)> {
    match list(kind, object)? {
        [] | [_] => Err(SqlError::new(states::SYNTAX_ERROR, short)),
        [relation @ .., last] => Ok((relation, text(kind, Some(last))?)),
    }
}

fn column(s: &mut Session, kind: ObjectType, object: &Node, how: Search) -> SqlResult<Found> {
    let (names, name) = split_last(kind, object, "column name must be qualified")?;
    // The table has to be there, even when the column may not.
    let table = open(s, names, Search { missing_ok: false, ..how })?;
    let number = get_attnum(s, table, name)?;
    let missing = |what: &str| {
        let table = name_list_to_string(names);
        let text = format!("{what}column \"{name}\" of relation \"{table}\" does not exist");
        Err(SqlError::new(states::UNDEFINED_COLUMN, text))
    };
    if kind != ObjectType::ObjectDefault {
        return match number {
            0 if how.missing_ok => {
                Ok(ObjectAddress::new(pg_class::RELATION_RELATION_ID, Oid::INVALID).into())
            }
            0 => missing(""),
            _ => Ok(Found { address: ObjectAddress::column(table, number), relation: table }),
        };
    }
    let default = if number == 0 { Oid::INVALID } else { attribute_default(s, table, number)? };
    let address = ObjectAddress::new(pg_attrdef::ATTR_DEFAULT_RELATION_ID, default);
    match default.is_valid() {
        true => Ok(Found { address, relation: table }),
        false if how.missing_ok => Ok(address.into()),
        false => missing("default value for "),
    }
}

/// The default value of a column, or 0.
pub fn attribute_default(s: &mut Session, table: Oid, number: i16) -> SqlResult<Oid> {
    let keys = [(pg_attrdef::ADRELID, table.into()), (pg_attrdef::ADNUM, number.into())];
    first(s, pg_attrdef::ATTR_DEFAULT_RELATION_ID, &keys)
}

/// The first row with these values, which is of an object, or 0.
fn first(s: &mut Session, catalog: Oid, keys: &[(i16, Datum)]) -> SqlResult<Oid> {
    let rows = s.catalog().scan(s, catalog, keys)?;
    rows.first().map_or(Ok(Oid::INVALID), |r| r.oid(1))
}

/// A constraint of a relation or of a domain, by its name.
fn constraint(s: &mut Session, relation: Oid, domain: Oid, name: &str) -> SqlResult<Oid> {
    let keys = [
        (pg_constraint::CONRELID, relation.into()),
        (pg_constraint::CONTYPID, domain.into()),
        (pg_constraint::CONNAME, name.into()),
    ];
    first(s, pg_constraint::CONSTRAINT_RELATION_ID, &keys)
}

/// A constraint of a relation.
pub fn relation_constraint(
    s: &mut Session,
    relation: Oid,
    name: &str,
    missing_ok: bool,
) -> SqlResult<Oid> {
    let oid = constraint(s, relation, Oid::INVALID, name)?;
    of_table(s, oid, ("constraint", name, "table"), relation, missing_ok)
}

/// A constraint of a domain.
pub fn domain_constraint(
    s: &mut Session,
    domain: Oid,
    name: &str,
    missing_ok: bool,
) -> SqlResult<Oid> {
    let oid = constraint(s, Oid::INVALID, domain, name)?;
    let of = if oid.is_valid() { String::new() } else { format_type_be(s, domain)? };
    or_missing(oid, missing_ok, || format!("constraint \"{name}\" for domain {of} does not exist"))
}

/// A rule of a relation.
pub fn relation_rule(
    s: &mut Session,
    relation: Oid,
    name: &str,
    missing_ok: bool,
) -> SqlResult<Oid> {
    let oid = get_oid(s, CacheId::Rulerelname, &[relation.into(), name.into()])?;
    of_table(s, oid, ("rule", name, "relation"), relation, missing_ok)
}

/// A trigger of a table.
pub fn relation_trigger(
    s: &mut Session,
    relation: Oid,
    name: &str,
    missing_ok: bool,
) -> SqlResult<Oid> {
    let keys = [(pg_trigger::TGRELID, relation.into()), (pg_trigger::TGNAME, name.into())];
    let oid = first(s, pg_trigger::TRIGGER_RELATION_ID, &keys)?;
    of_table(s, oid, ("trigger", name, "table"), relation, missing_ok)
}

/// A policy of a table.
pub fn relation_policy(
    s: &mut Session,
    relation: Oid,
    name: &str,
    missing_ok: bool,
) -> SqlResult<Oid> {
    let keys = [(pg_policy::POLRELID, relation.into()), (pg_policy::POLNAME, name.into())];
    let oid = first(s, pg_policy::POLICY_RELATION_ID, &keys)?;
    of_table(s, oid, ("policy", name, "table"), relation, missing_ok)
}

fn of_table(
    s: &mut Session,
    oid: Oid,
    (noun, name, of): (&str, &str, &str),
    relation: Oid,
    missing_ok: bool,
) -> SqlResult<Oid> {
    if oid.is_valid() || missing_ok {
        return Ok(oid);
    }
    let relation = get_rel_name(s, relation)?.unwrap_or_default();
    Err(undefined(format!("{noun} \"{name}\" for {of} \"{relation}\" does not exist")))
}

/// What the detail of an error says of a kind of relation an operation is not for.
pub fn relkind_not_supported(relkind: u8) -> String {
    use pg_class::*;
    let noun = match relkind {
        RELKIND_RELATION => "tables",
        RELKIND_INDEX => "indexes",
        RELKIND_SEQUENCE => "sequences",
        RELKIND_TOASTVALUE => "TOAST tables",
        RELKIND_VIEW => "views",
        RELKIND_MATVIEW => "materialized views",
        RELKIND_COMPOSITE_TYPE => "composite types",
        RELKIND_FOREIGN_TABLE => "foreign tables",
        RELKIND_PARTITIONED_TABLE => "partitioned tables",
        RELKIND_PARTITIONED_INDEX => "partitioned indexes",
        _ => return format!("unrecognized relkind: '{}'", char::from(relkind)),
    };
    format!("This operation is not supported for {noun}.")
}

/// Fails for the relations that are not opened as a table: the indexes and the composite types.
fn as_table(s: &mut Session, relation: Oid) -> SqlResult<()> {
    let kind = get_rel_relkind(s, relation)?;
    let other = [
        pg_class::RELKIND_INDEX,
        pg_class::RELKIND_PARTITIONED_INDEX,
        pg_class::RELKIND_COMPOSITE_TYPE,
    ];
    if !other.contains(&kind) {
        return Ok(());
    }
    let name = get_rel_name(s, relation)?.unwrap_or_default();
    let error =
        SqlError::new(states::WRONG_OBJECT_TYPE, format!("cannot open relation \"{name}\""));
    Err(error.detail(relkind_not_supported(kind)))
}

/// The lock a table is read with.
const ACCESS_SHARE: i32 = 1;

fn of_relation(s: &mut Session, kind: ObjectType, object: &Node, how: Search) -> SqlResult<Found> {
    let (names, name) = split_last(kind, object, "must specify relation and object name")?;
    let table = open(s, names, Search { lock: ACCESS_SHARE, ..how })?;
    if table.is_valid() {
        as_table(s, table)?;
    }
    type Find = fn(&mut Session, Oid, &str, bool) -> SqlResult<Oid>;
    let (catalog, find): (Oid, Find) = match kind {
        ObjectType::ObjectRule => (pg_rewrite::REWRITE_RELATION_ID, relation_rule),
        ObjectType::ObjectTrigger => (pg_trigger::TRIGGER_RELATION_ID, relation_trigger),
        ObjectType::ObjectTabconstraint => {
            (pg_constraint::CONSTRAINT_RELATION_ID, relation_constraint)
        }
        _ => (pg_policy::POLICY_RELATION_ID, relation_policy),
    };
    let oid = if table.is_valid() { find(s, table, name, how.missing_ok)? } else { Oid::INVALID };
    let relation = if oid.is_valid() { table } else { Oid::INVALID };
    Ok(Found { address: ObjectAddress::new(catalog, oid), relation })
}

/// Whether what the name of a type goes through is not there, which is an error of its own when the type has to be: its
/// schema or, with `%TYPE`, the relation and the column.
pub(crate) fn is_lost(s: &mut Session, name: &TypeName) -> SqlResult<bool> {
    if name.names.is_empty() {
        return Ok(false);
    }
    if !name.pct_type {
        let Some(schema) = qualified_name(s, &name.names)?.schema else { return Ok(false) };
        return Ok(!lookup_explicit_namespace(s, &schema, true)?.is_valid());
    }
    let (Some((column, table)), 2..=4) = (name.names.split_last(), name.names.len()) else {
        return Ok(false);
    };
    let how = Lookup { lock: 0, missing_ok: true, wait: WaitPolicy::Block };
    let table = range_var_relid(s, &range_var(table)?, how, None)?;
    let column = column.as_string().unwrap_or_default();
    Ok(!table.is_valid() || get_attnum(s, table, column)? == 0)
}

/// The type of a name, also one that is only declared; 0 when it is not there and may not be.
pub fn type_oid(s: &mut Session, name: &TypeName, missing_ok: bool) -> SqlResult<Oid> {
    let stages = *s.slot::<Pipeline>();
    if missing_ok && is_lost(s, name)? {
        return Ok(Oid::INVALID);
    }
    let found = (stages.find_type)(s, name)?.map(|(oid, _)| oid).unwrap_or_default();
    or_missing(found, missing_ok, || {
        format!("type \"{}\" does not exist", (stages.type_text)(name))
    })
}

fn type_or_domain(
    s: &mut Session,
    kind: ObjectType,
    name: &TypeName,
    missing_ok: bool,
) -> SqlResult<ObjectAddress> {
    let oid = type_oid(s, name, missing_ok)?;
    if oid.is_valid() && kind == ObjectType::ObjectDomain {
        let row = s.need(CacheId::Typeoid, &[oid.into()])?;
        if PgType::of(&row)?.typtype != pg_type::TYPTYPE_DOMAIN {
            let name = (s.slot::<Pipeline>().type_text)(name);
            let text = format!("\"{name}\" is not a domain");
            return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
        }
    }
    Ok(ObjectAddress::new(pg_type::TYPE_RELATION_ID, oid))
}

/// An access method, of this kind if one is given.
pub fn access_method(
    s: &mut Session,
    name: &str,
    of: Option<u8>,
    missing_ok: bool,
) -> SqlResult<Oid> {
    let row = s.lookup(CacheId::Amname, &[name.into()])?;
    let Some(row) = row else {
        return or_missing(Oid::INVALID, missing_ok, || {
            format!("access method \"{name}\" does not exist")
        });
    };
    let form = PgAm::of(&row)?;
    if let Some(of) = of.filter(|of| *of != form.amtype) {
        let kind = if of == pg_am::AMTYPE_INDEX { "INDEX" } else { "TABLE" };
        return Err(SqlError::new(
            states::OBJECT_NOT_IN_PREREQUISITE_STATE,
            format!("access method \"{}\" is not of type {kind}", form.amname),
        ));
    }
    Ok(form.oid)
}

/// An operator class or an operator family of an access method; 0 when it is not there and may not be.
pub fn operator_group(
    s: &mut Session,
    catalog: Oid,
    method: Oid,
    names: &[Node],
    missing_ok: bool,
) -> SqlResult<Oid> {
    let name = qualified_name(s, names)?;
    let family = catalog == pg_opfamily::OPERATOR_FAMILY_RELATION_ID;
    let oid = match &name.schema {
        Some(schema) => {
            let schema = lookup_explicit_namespace(s, schema, missing_ok)?;
            if !schema.is_valid() {
                return Ok(Oid::INVALID);
            }
            let cache = if family { CacheId::Opfamilyamnamensp } else { CacheId::Claamnamensp };
            get_oid(s, cache, &[method.into(), (*name.name).into(), schema.into()])?
        }
        None => find_in_path(s, catalog, &[method.into()], &name.name)?,
    };
    if oid.is_valid() || missing_ok {
        return Ok(oid);
    }
    let method = s.lookup(CacheId::Amoid, &[method.into()])?;
    let method = method.map(|r| r.str(pg_am::AMNAME).map(str::to_owned)).transpose()?;
    let noun = if family { "operator family" } else { "operator class" };
    Err(undefined(format!(
        "{noun} \"{}\" does not exist for access method \"{}\"",
        name_list_to_string(names),
        method.unwrap_or_default()
    )))
}

fn class_or_family(
    s: &mut Session,
    kind: ObjectType,
    object: &[Node],
    missing_ok: bool,
) -> SqlResult<ObjectAddress> {
    let method = access_method(s, text(kind, object.first())?, Some(pg_am::AMTYPE_INDEX), false)?;
    let catalog = if kind == ObjectType::ObjectOpclass {
        pg_opclass::OPERATOR_CLASS_RELATION_ID
    } else {
        pg_opfamily::OPERATOR_FAMILY_RELATION_ID
    };
    let oid = operator_group(s, catalog, method, object.get(1..).unwrap_or_default(), missing_ok)?;
    Ok(ObjectAddress::new(catalog, oid))
}

/// The number a text starts with, or 0.
fn leading_number(text: &str) -> i32 {
    let text = text.trim_start();
    let digits = text.trim_start_matches(['-', '+']);
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    let number: i32 = digits[..end].parse().unwrap_or(0);
    if text.starts_with('-') { -number } else { number }
}

/// An operator or a function of a family.
fn member(
    s: &mut Session,
    kind: ObjectType,
    object: &Node,
    missing_ok: bool,
) -> SqlResult<ObjectAddress> {
    let [Node::List(names), Node::List(types)] = list(kind, object)? else {
        return Err(malformed(kind));
    };
    let [names @ .., number] = names.as_slice() else { return Err(malformed(kind)) };
    let number = leading_number(text(kind, Some(number))?) as i16;
    let family = class_or_family(s, ObjectType::ObjectOpfamily, names, false)?;
    let [left, right] = [types.first(), types.get(1)];
    let [left, right] = [type_name(kind, left)?, type_name(kind, right)?];
    let sides = [type_oid(s, left, missing_ok)?, type_oid(s, right, missing_ok)?];
    let (cache, catalog, noun) = if kind == ObjectType::ObjectAmop {
        let catalog = pg_amop::ACCESS_METHOD_OPERATOR_RELATION_ID;
        (CacheId::Amopstrategy, catalog, "operator")
    } else {
        (CacheId::Amprocnum, pg_amproc::ACCESS_METHOD_PROCEDURE_RELATION_ID, "function")
    };
    let keys = [family.object.into(), sides[0].into(), sides[1].into(), number.into()];
    let oid = get_oid(s, cache, &keys)?;
    if !oid.is_valid() && !missing_ok {
        let of = describe::description(s, family, false)?.unwrap_or_default();
        let text = s.slot::<Pipeline>().type_text;
        let (left, right) = (text(left), text(right));
        return Err(undefined(format!("{noun} {number} ({left}, {right}) of {of} does not exist")));
    }
    Ok(ObjectAddress::new(catalog, oid))
}

fn user_mapping(s: &mut Session, user: &str, server: &str, missing_ok: bool) -> SqlResult<Oid> {
    let lost = || format!("user mapping for user \"{user}\" on server \"{server}\" does not exist");
    let role = if user == "public" { Oid::INVALID } else { role_oid(s, user, true)? };
    if !role.is_valid() && user != "public" {
        return or_missing(Oid::INVALID, missing_ok, lost);
    }
    let of = oid_by_name(s, pg_foreign_server::FOREIGN_SERVER_RELATION_ID, server, missing_ok)?;
    if !of.is_valid() {
        return Ok(Oid::INVALID);
    }
    let oid = get_oid(s, CacheId::Usermappinguserserver, &[role.into(), of.into()])?;
    or_missing(oid, missing_ok, lost)
}

fn publication(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    oid_by_name(s, pg_publication::PUBLICATION_RELATION_ID, name, missing_ok)
}

fn publication_relation(
    s: &mut Session,
    kind: ObjectType,
    object: &Node,
    missing_ok: bool,
) -> SqlResult<Found> {
    let [Node::List(names), name] = list(kind, object)? else { return Err(malformed(kind)) };
    let name = text(kind, Some(name))?;
    let catalog = pg_publication_rel::PUBLICATION_REL_RELATION_ID;
    let none = Found::from(ObjectAddress::new(catalog, Oid::INVALID));
    let table = open(s, names, Search { lock: ACCESS_SHARE, missing_ok })?;
    if !table.is_valid() {
        return Ok(none);
    }
    let of = publication(s, name, missing_ok)?;
    if !of.is_valid() {
        return Ok(none);
    }
    let excluded = kind == ObjectType::ObjectPublicationExcludedRel;
    let row = s.lookup(CacheId::Publicationrelmap, &[table.into(), of.into()])?;
    let relation = get_rel_name(s, table)?.unwrap_or_default();
    let Some(row) = row else {
        let noun = if excluded { "excluded relation" } else { "relation" };
        or_missing(Oid::INVALID, missing_ok, || {
            format!("publication {noun} \"{relation}\" in publication \"{name}\" does not exist")
        })?;
        return Ok(none);
    };
    let form = PgPublicationRel::of(&row)?;
    if form.prexcept != excluded {
        let noun = if excluded { "an excluded relation" } else { "a published relation" };
        let text = format!("\"{relation}\" is not {noun} of publication \"{name}\"");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    Ok(Found { address: ObjectAddress::new(catalog, form.oid), relation: table })
}

fn publication_schema(
    s: &mut Session,
    schema: &str,
    name: &str,
    missing_ok: bool,
) -> SqlResult<Oid> {
    let of = oid_by_name(s, pg_namespace::NAMESPACE_RELATION_ID, schema, missing_ok)?;
    if !of.is_valid() {
        return Ok(of);
    }
    let publication = publication(s, name, missing_ok)?;
    if !publication.is_valid() {
        return Ok(publication);
    }
    let keys = [of.into(), publication.into()];
    let oid = get_oid(s, CacheId::Publicationnamespacemap, &keys)?;
    or_missing(oid, missing_ok, || {
        format!("publication schema \"{schema}\" in publication \"{name}\" does not exist")
    })
}

fn default_acl(s: &mut Session, object: &[Node], missing_ok: bool) -> SqlResult<Oid> {
    use pg_default_acl::*;
    let kind = ObjectType::ObjectDefacl;
    let letter = text(kind, object.first())?;
    let user = text(kind, object.get(1))?;
    let schema = object.get(2).map(|n| text(kind, Some(n))).transpose()?;
    let kinds = [
        (DEFACLOBJ_RELATION, "tables"),
        (DEFACLOBJ_SEQUENCE, "sequences"),
        (DEFACLOBJ_FUNCTION, "functions"),
        (DEFACLOBJ_TYPE, "types"),
        (DEFACLOBJ_NAMESPACE, "schemas"),
        (DEFACLOBJ_LARGEOBJECT, "large objects"),
    ];
    let first = letter.bytes().next().unwrap_or(0);
    let Some((of, noun)) = kinds.iter().find(|(k, _)| *k == first) else {
        let shown = letter.chars().next().map(String::from).unwrap_or_default();
        let valid = kinds.map(|(k, _)| format!("\"{}\"", char::from(k))).join(", ");
        let error = SqlError::new(
            states::INVALID_PARAMETER_VALUE,
            format!("unrecognized default ACL object type \"{shown}\""),
        );
        return Err(error.hint(format!("Valid object types are {valid}.")));
    };
    let role = role_oid(s, user, true)?;
    let namespace = match schema {
        Some(schema) => oid_by_name(s, pg_namespace::NAMESPACE_RELATION_ID, schema, true)?,
        None => Oid::INVALID,
    };
    let oid = if role.is_valid() && (schema.is_none() || namespace.is_valid()) {
        let keys = [role.into(), namespace.into(), Datum::Char(*of)];
        get_oid(s, CacheId::Defaclrolenspobj, &keys)?
    } else {
        Oid::INVALID
    };
    or_missing(oid, missing_ok, || {
        let within = schema.map(|n| format!(" in schema \"{n}\"")).unwrap_or_default();
        format!("default ACL for user \"{user}\"{within} on {noun} does not exist")
    })
}

/// A transform of a type for a language.
pub fn transform(s: &mut Session, of: Oid, language: Oid, missing_ok: bool) -> SqlResult<Oid> {
    let oid = get_oid(s, CacheId::Trftypelang, &[of.into(), language.into()])?;
    if oid.is_valid() || missing_ok {
        return Ok(oid);
    }
    let of = format_type_be(s, of)?;
    let language = get_language_name(s, language)?.unwrap_or_default();
    Err(undefined(format!("transform for type {of} language \"{language}\" does not exist")))
}

/// A large object by the number of a tree.
fn large_object(s: &mut Session, object: &Node, missing_ok: bool) -> SqlResult<Oid> {
    let written = match object {
        Node::Integer(number) => return existing(s, Oid(*number as u32), missing_ok),
        Node::Float(text) => text,
        _ => return Err(malformed(ObjectType::ObjectLargeobject)),
    };
    let args = [Some(written.as_str().into())];
    let oid = s.call(functions::F_OIDIN, Oid::INVALID, &args)?;
    existing(s, oid.map(|o| o.as_oid()).transpose()?.unwrap_or_default(), missing_ok)
}

fn existing(s: &mut Session, oid: Oid, missing_ok: bool) -> SqlResult<Oid> {
    if !describe::large_object_exists(s, oid)? && !missing_ok {
        return Err(undefined(format!("large object {oid} does not exist")));
    }
    Ok(oid)
}

fn find(s: &mut Session, kind: ObjectType, object: &Node, how: Search) -> SqlResult<Found> {
    use ObjectType as K;
    let missing_ok = how.missing_ok;
    let pair = |object: &'_ Node| -> SqlResult<(String, String)> {
        let of = list(kind, object)?;
        Ok((text(kind, of.first())?.to_owned(), text(kind, of.get(1))?.to_owned()))
    };
    let (catalog, oid) = match kind {
        K::ObjectIndex
        | K::ObjectSequence
        | K::ObjectTable
        | K::ObjectView
        | K::ObjectMatview
        | K::ObjectForeignTable => return relation(s, kind, list(kind, object)?, how),
        K::ObjectAttribute | K::ObjectColumn | K::ObjectDefault => {
            return column(s, kind, object, how);
        }
        K::ObjectRule | K::ObjectTrigger | K::ObjectTabconstraint | K::ObjectPolicy => {
            return of_relation(s, kind, object, how);
        }
        K::ObjectPublicationExcludedRel | K::ObjectPublicationRel => {
            return publication_relation(s, kind, object, missing_ok);
        }
        K::ObjectType | K::ObjectDomain => {
            return type_or_domain(s, kind, type_name(kind, Some(object))?, missing_ok)
                .map(Found::from);
        }
        K::ObjectOpclass | K::ObjectOpfamily => {
            return class_or_family(s, kind, list(kind, object)?, missing_ok).map(Found::from);
        }
        K::ObjectAmop | K::ObjectAmproc => {
            return member(s, kind, object, missing_ok).map(Found::from);
        }
        K::ObjectDomconstraint => {
            let of = list(kind, object)?;
            let domain =
                type_or_domain(s, K::ObjectDomain, type_name(kind, of.first())?, missing_ok)?;
            let name = text(kind, of.get(1))?;
            let oid = domain_constraint(s, domain.object, name, missing_ok)?;
            (pg_constraint::CONSTRAINT_RELATION_ID, oid)
        }
        K::ObjectAggregate | K::ObjectFunction | K::ObjectProcedure | K::ObjectRoutine => {
            let look = s.slot::<Definitions>().find_function;
            let oid = look(s, kind, with_args(kind, object)?, missing_ok)?;
            (pg_proc::PROCEDURE_RELATION_ID, oid)
        }
        K::ObjectOperator => {
            let look = s.slot::<Definitions>().find_operator;
            (pg_operator::OPERATOR_RELATION_ID, look(s, with_args(kind, object)?, missing_ok)?)
        }
        K::ObjectLargeobject => {
            (pg_largeobject::LARGE_OBJECT_RELATION_ID, large_object(s, object, missing_ok)?)
        }
        K::ObjectCast => {
            let of = list(kind, object)?;
            let from = type_oid(s, type_name(kind, of.first())?, missing_ok)?;
            let to = type_oid(s, type_name(kind, of.get(1))?, missing_ok)?;
            (pg_cast::CAST_RELATION_ID, get_cast_oid(s, from, to, missing_ok)?)
        }
        K::ObjectTransform => {
            let of = list(kind, object)?;
            let from = type_oid(s, type_name(kind, of.first())?, missing_ok)?;
            let name = text(kind, of.get(1))?;
            let language = oid_by_name(s, pg_language::LANGUAGE_RELATION_ID, name, missing_ok)?;
            (pg_transform::TRANSFORM_RELATION_ID, transform(s, from, language, missing_ok)?)
        }
        K::ObjectUserMapping => {
            let (user, server) = pair(object)?;
            let oid = user_mapping(s, &user, &server, missing_ok)?;
            (pg_user_mapping::USER_MAPPING_RELATION_ID, oid)
        }
        K::ObjectPublicationNamespace => {
            let (schema, name) = pair(object)?;
            let oid = publication_schema(s, &schema, &name, missing_ok)?;
            (pg_publication_namespace::PUBLICATION_NAMESPACE_RELATION_ID, oid)
        }
        K::ObjectDefacl => {
            let oid = default_acl(s, list(kind, object)?, missing_ok)?;
            (pg_default_acl::DEFAULT_ACL_RELATION_ID, oid)
        }
        K::ObjectRole => {
            let oid = role_oid(s, text(kind, Some(object))?, missing_ok)?;
            (pg_authid::AUTH_ID_RELATION_ID, oid)
        }
        _ => match names::catalog_of(kind) {
            Some((catalog, true)) => {
                (catalog, by_name(s, catalog, list(kind, object)?, missing_ok)?)
            }
            Some((catalog, false)) => {
                (catalog, oid_by_name(s, catalog, text(kind, Some(object))?, missing_ok)?)
            }
            None => return Err(malformed(kind)),
        },
    };
    Ok(ObjectAddress::new(catalog, oid).into())
}

/// The object of a kind that a tree names, locked. While its lock is waited for the name can become that of another, so it
/// is looked for again until it stays.
pub fn object_address(
    s: &mut Session,
    kind: ObjectType,
    object: &Node,
    how: Search,
) -> SqlResult<Found> {
    let mut old: Option<Found> = None;
    loop {
        let version = s.catalog().version(s);
        let found = find(s, kind, object, how)?;
        let address = found.address;
        if !address.object.is_valid() || old == Some(found) {
            return Ok(found);
        }
        let own = |a: ObjectAddress| a.catalog != pg_class::RELATION_RELATION_ID;
        if let Some(old) = old.filter(|o| own(o.address)) {
            unlock_object(s, old.address, how.lock);
        }
        if own(address) {
            lock_object(s, address, how.lock)?;
        }
        if s.catalog().version(s) == version || found.relation.is_valid() {
            return Ok(found);
        }
        old = Some(found);
    }
}

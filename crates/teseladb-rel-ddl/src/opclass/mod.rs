//! Translated from commands/opclasscmds.c of the reference (see NOTICE): the classes and the families of operators.

mod adjust;
mod members;
#[cfg(test)]
mod tests;

use members::{Kind, Member, drop_members, member_of, read_types, store};
use teseladb_rel_catalog::access_method::{IndexMethod, index_method};
use teseladb_rel_catalog::acl::is_superuser;
use teseladb_rel_catalog::dependency::{
    DependencyType, record, record_on_current_extension, record_owner,
};
use teseladb_rel_catalog::forms::{Form, PgAm, PgNamespace, PgOpclass, PgOpfamily, PgType};
use teseladb_rel_catalog::namespace::{creation_namespace, qualified_name};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::{access_method, operator_group};
use teseladb_rel_core::ids::pg_am::{AMTYPE_INDEX, BTREE_AM_OID};
use teseladb_rel_core::ids::pg_opclass;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    AlterOpFamilyStmt, CreateOpClassItem, CreateOpClassStmt, CreateOpFamilyStmt, Node,
    OPCLASS_ITEM_FUNCTION, OPCLASS_ITEM_OPERATOR, OPCLASS_ITEM_STORAGETYPE, ObjectType,
};
use teseladb_rel_parse::analyze::func::lookup_function_with_args;
use teseladb_rel_parse::analyze::oper::{lookup_operator, lookup_operator_with_args};
use teseladb_rel_parse::analyze::state::ParseState;
use teseladb_rel_parse::analyze::type_name::typename_type_id_and_mod;

use crate::define;
use crate::rows::{add, cached, forms, new_oid};
use crate::schema::can_create_in;
use crate::utility::tell;

fn invalid(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, text.into())
}

fn syntax(text: &str) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, text)
}

fn need_superuser(s: &mut Session, to: &str) -> SqlResult<()> {
    let user = s.user;
    if is_superuser(s, user)? {
        return Ok(());
    }
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, format!("must be superuser to {to}")))
}

/// The access method of a class or of a family.
struct Method {
    oid: Oid,
    name: String,
    can: IndexMethod,
}

fn method(s: &mut Session, name: Option<&str>) -> SqlResult<Method> {
    let oid = access_method(s, name.unwrap_or_default(), None, false)?;
    let form: PgAm = cached(s, CacheId::Amoid, &[oid.into()], &format!("access method {oid}"))?;
    if form.amtype != AMTYPE_INDEX {
        let text = format!("access method \"{}\" is not of type INDEX", form.amname);
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text));
    }
    let can = index_method(s, form.amhandler)?;
    Ok(Method { oid, name: form.amname, can })
}

fn family(s: &mut Session, method: Oid, names: &[Node]) -> SqlResult<Oid> {
    operator_group(s, PgOpfamily::CATALOG, method, names, false)
}

/// The name and the schema of a new class or family.
fn place(s: &mut Session, names: &[Node]) -> SqlResult<(String, Oid)> {
    let name = qualified_name(s, names)?;
    let schema = creation_namespace(s, name.schema.as_deref())?;
    can_create_in(s, schema)?;
    Ok((name.name, schema))
}

fn create_family(
    s: &mut Session,
    stmt: &CreateOpFamilyStmt,
    name: &str,
    schema: Oid,
    method: Oid,
) -> SqlResult<ObjectAddress> {
    let keys = [method.into(), name.into(), schema.into()];
    if s.lookup(CacheId::Opfamilyamnamensp, &keys)?.is_some() {
        let method = stmt.amname.as_deref().unwrap_or_default();
        let text =
            format!("operator family \"{name}\" for access method \"{method}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
    }
    let form = PgOpfamily {
        oid: new_oid::<PgOpfamily>(s)?,
        opfmethod: method,
        opfname: name.to_owned(),
        opfnamespace: schema,
        opfowner: s.user,
    };
    add(s, &form)?;
    let itself = ObjectAddress::new(PgOpfamily::CATALOG, form.oid);
    record(s, itself, ObjectAddress::new(PgAm::CATALOG, method), DependencyType::Auto)?;
    record(s, itself, ObjectAddress::new(PgNamespace::CATALOG, schema), DependencyType::Normal)?;
    record_owner(s, itself.catalog, itself.object, form.opfowner)?;
    record_on_current_extension(s, itself, false)?;
    Ok(itself)
}

/// `CREATE OPERATOR FAMILY`.
pub fn define_family(s: &mut Session, stmt: &CreateOpFamilyStmt) -> SqlResult<ObjectAddress> {
    let (name, schema) = place(s, &stmt.opfamilyname)?;
    let method =
        access_method(s, stmt.amname.as_deref().unwrap_or_default(), Some(AMTYPE_INDEX), false)?;
    need_superuser(s, "create an operator family")?;
    create_family(s, stmt, &name, schema, method)
}

fn items(list: &[Node]) -> SqlResult<Vec<&CreateOpClassItem>> {
    let mut out = Vec::with_capacity(list.len());
    for node in list {
        let Node::CreateOpClassItem(item) = node else {
            return Err(SqlError::internal(format!("unrecognized node type: {}", node.tag())));
        };
        out.push(&**item);
    }
    Ok(out)
}

fn unrecognized(item: &CreateOpClassItem) -> SqlError {
    SqlError::internal(format!("unrecognized item type: {}", item.itemtype))
}

/// What an item is, unless its number is not one of the method.
fn kind_of(method: &Method, item: &CreateOpClassItem) -> SqlResult<Option<Kind>> {
    let (kind, noun, most) = match item.itemtype {
        OPCLASS_ITEM_OPERATOR => {
            let most = if method.can.strategies > 0 { method.can.strategies } else { i16::MAX };
            (Kind::Operator, "operator", most)
        }
        OPCLASS_ITEM_FUNCTION => (Kind::Function, "function", method.can.support),
        _ => return Ok(None),
    };
    let number = item.number;
    if number <= 0 || number > i32::from(most) {
        let text = format!("invalid {noun} number {number}, must be between 1 and {most}");
        return Err(invalid(text));
    }
    Ok(Some(kind))
}

/// Reads an operator or a function of a class for a type, or of a family alone.
fn read_member(
    s: &mut Session,
    method: &Method,
    kind: Kind,
    item: &CreateOpClassItem,
    class_type: Option<Oid>,
) -> SqlResult<Member> {
    let named = item.name.as_ref();
    let named = named.ok_or_else(|| SqlError::internal("a member of a class has no name"))?;
    let mut member = Member { kind, number: item.number as i16, ..Member::default() };
    if kind == Kind::Function {
        member.object = lookup_function_with_args(s, ObjectType::ObjectFunction, named, false)?;
        if !item.class_args.is_empty() {
            (member.left, member.right) = read_types(s, &item.class_args)?;
        }
        return member_of(s, method, member, class_type);
    }
    member.object = match class_type {
        _ if !named.objargs.is_empty() => lookup_operator_with_args(s, named, false)?,
        Some(of) => {
            lookup_operator(s, &ParseState::default(), &named.objname, (of, of), false, -1)?
        }
        None => {
            let text = "operator argument types must be specified in ALTER OPERATOR FAMILY";
            return Err(syntax(text));
        }
    };
    if !item.order_family.is_empty() {
        member.sort_family = family(s, BTREE_AM_OID, &item.order_family)?;
    }
    member_of(s, method, member, class_type)
}

/// The class that is the usual one of its type for a method, if there is one.
fn default_class(s: &mut Session, method: Oid, of: Oid) -> SqlResult<Option<PgOpclass>> {
    let classes: Vec<PgOpclass> = forms(s, &[(pg_opclass::OPCMETHOD, method.into())])?;
    Ok(classes.into_iter().find(|c| c.opcintype == of && c.opcdefault))
}

/// `CREATE OPERATOR CLASS`.
pub fn define_class(s: &mut Session, stmt: &CreateOpClassStmt) -> SqlResult<ObjectAddress> {
    let (name, schema) = place(s, &stmt.opclassname)?;
    let method = method(s, stmt.amname.as_deref())?;
    need_superuser(s, "create an operator class")?;
    let datatype = stmt.datatype.as_ref();
    let datatype = datatype.ok_or_else(|| SqlError::internal("the class has no type"))?;
    let of = typename_type_id_and_mod(s, datatype, None)?.0;
    let family = class_family(s, stmt, &name, schema, method.oid)?;

    let mut members: Vec<Member> = Vec::new();
    let mut storage = Oid::INVALID;
    for item in items(&stmt.items)? {
        if let Some(kind) = kind_of(&method, item)? {
            let member = read_member(s, &method, kind, item, Some(of))?;
            members::push(s, &mut members, member)?;
            continue;
        }
        let stored = item.storedtype.as_ref().filter(|_| item.itemtype == OPCLASS_ITEM_STORAGETYPE);
        let stored = stored.ok_or_else(|| unrecognized(item))?;
        if storage.is_valid() {
            return Err(invalid("storage type specified more than once"));
        }
        storage = typename_type_id_and_mod(s, stored, None)?.0;
    }
    if storage == of {
        storage = Oid::INVALID;
    }
    if storage.is_valid() && !method.can.storage {
        return Err(invalid(format!(
            "storage type cannot be different from data type for access method \"{}\"",
            method.name
        )));
    }
    if s.lookup(CacheId::Claamnamensp, &[method.oid.into(), (&*name).into(), schema.into()])?
        .is_some()
    {
        let method = &method.name;
        let text =
            format!("operator class \"{name}\" for access method \"{method}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
    }
    if stmt.is_default
        && let Some(usual) = default_class(s, method.oid, of)?
    {
        let written = define::type_text(s, datatype);
        let text =
            format!("could not make operator class \"{name}\" be default for type {written}");
        let error = SqlError::new(states::DUPLICATE_OBJECT, text);
        let detail = format!("Operator class \"{}\" already is the default.", usual.opcname);
        return Err(error.detail(detail));
    }
    let form = PgOpclass {
        oid: new_oid::<PgOpclass>(s)?,
        opcmethod: method.oid,
        opcname: name,
        opcnamespace: schema,
        opcowner: s.user,
        opcfamily: family,
        opcintype: of,
        opcdefault: stmt.is_default,
        opckeytype: storage,
    };
    add(s, &form)?;
    let itself = ObjectAddress::new(PgOpclass::CATALOG, form.oid);
    for member in &mut members {
        (member.hard, member.on) = (true, itself);
    }
    adjust::adjust(s, &method, family, form.oid, &mut members)?;
    store(s, &stmt.opfamilyname, method.oid, family, &members, false)?;

    let needs = [
        (PgNamespace::CATALOG, schema, DependencyType::Normal),
        (PgOpfamily::CATALOG, family, DependencyType::Auto),
        (PgType::CATALOG, of, DependencyType::Normal),
        (PgType::CATALOG, storage, DependencyType::Normal),
    ];
    for (catalog, object, how) in needs.into_iter().filter(|(_, o, _)| o.is_valid()) {
        record(s, itself, ObjectAddress::new(catalog, object), how)?;
    }
    record_owner(s, itself.catalog, itself.object, form.opcowner)?;
    record_on_current_extension(s, itself, false)?;
    Ok(itself)
}

/// The family of a new class: the one it says, or that of its own name, which is made if it is not there.
fn class_family(
    s: &mut Session,
    stmt: &CreateOpClassStmt,
    name: &str,
    schema: Oid,
    method: Oid,
) -> SqlResult<Oid> {
    if !stmt.opfamilyname.is_empty() {
        return family(s, method, &stmt.opfamilyname);
    }
    let keys = [method.into(), name.into(), schema.into()];
    if let Some(row) = s.lookup(CacheId::Opfamilyamnamensp, &keys)? {
        return Ok(PgOpfamily::of(&row)?.oid);
    }
    let made =
        CreateOpFamilyStmt { opfamilyname: stmt.opclassname.clone(), amname: stmt.amname.clone() };
    let address = create_family(s, &made, name, schema, method)?;
    tell(s, address, &Node::from(made))?;
    Ok(address.object)
}

/// `ALTER OPERATOR FAMILY … ADD` and `… DROP`.
pub fn alter_family(s: &mut Session, stmt: &AlterOpFamilyStmt) -> SqlResult<ObjectAddress> {
    let method = method(s, stmt.amname.as_deref())?;
    let family = family(s, method.oid, &stmt.opfamilyname)?;
    need_superuser(s, "alter an operator family")?;
    let itself = ObjectAddress::new(PgOpfamily::CATALOG, family);
    let mut members: Vec<Member> = Vec::new();
    for item in items(&stmt.items)? {
        let Some(kind) = kind_of(&method, item)? else {
            let storage = item.itemtype == OPCLASS_ITEM_STORAGETYPE && !stmt.is_drop;
            return Err(match storage {
                true => syntax("STORAGE cannot be specified in ALTER OPERATOR FAMILY"),
                false => unrecognized(item),
            });
        };
        let member = if stmt.is_drop {
            let (left, right) = read_types(s, &item.class_args)?;
            Member { kind, number: item.number as i16, left, right, ..Member::default() }
        } else {
            let member = read_member(s, &method, kind, item, None)?;
            Member { hard: false, on: itself, ..member }
        };
        members::push(s, &mut members, member)?;
    }
    if stmt.is_drop {
        drop_members(s, &stmt.opfamilyname, family, &members)?;
    } else {
        adjust::adjust(s, &method, family, Oid::INVALID, &mut members)?;
        store(s, &stmt.opfamilyname, method.oid, family, &members, true)?;
    }
    Ok(itself)
}

//! Translated from commands/extension.c of the reference (see NOTICE). The files of the extensions come with the binary.

mod contents;
pub(crate) mod control;
mod functions;
mod script;
#[cfg(test)]
mod tests;
pub(crate) mod versions;

pub use contents::{change_contents, set_schema};
pub use functions::FUNCTIONS;

use teseladb_rel_catalog::acl::{AclResult, denied, owner_check};
use teseladb_rel_catalog::dependency::{
    CurrentExtension, DependencyType, delete_records_of_class, record, record_all, record_owner,
};
use teseladb_rel_catalog::forms::{Form, PgExtension, PgNamespace};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_oid};
use teseladb_rel_catalog::namespace::fetch_search_path;
use teseladb_rel_catalog::object::address::lock_object;
use teseladb_rel_catalog::object::{ObjectAddress, Search, object_address};
use teseladb_rel_core::ids::pg_extension;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    AlterExtensionStmt, CreateExtensionStmt, CreateSchemaStmt, Node, ObjectType,
};

use crate::comment::set_comment;
use crate::define;
use crate::rows::{add, erase, forms, new_oid, save};
use crate::schema::create_schema;
use control::{Control, check_extension_name, check_version_name};
use script::Place;
use versions::Versions;

fn address(extension: Oid) -> ObjectAddress {
    ObjectAddress::new(PgExtension::CATALOG, extension)
}

/// The extension of a name; 0 when it is not there and may not be.
pub fn extension_oid(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    let found = get_oid(s, CacheId::Extensionname, &[name.into()])?;
    if !found.is_valid() && !missing_ok {
        let text = format!("extension \"{name}\" does not exist");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    }
    Ok(found)
}

pub(super) fn form(s: &mut Session, extension: Oid) -> SqlResult<PgExtension> {
    let found = forms::<PgExtension>(s, &[(pg_extension::OID, extension.into())])?.pop();
    found.ok_or_else(|| {
        SqlError::internal(format!("could not find tuple for extension {extension}"))
    })
}

/// Finds an extension by its name and keeps others from changing it.
fn locked(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    let how = Search { lock: lock::SHARE_UPDATE_EXCLUSIVE, missing_ok };
    let found = object_address(s, ObjectType::ObjectExtension, &Node::string(name), how)?;
    Ok(found.address.object)
}

/// Finds a schema by its name and keeps it from going.
fn schema_of(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    let how = Search { lock: lock::ACCESS_SHARE, missing_ok };
    let found = object_address(s, ObjectType::ObjectSchema, &Node::string(name), how)?;
    Ok(found.address.object)
}

fn keep_schema(s: &mut Session, schema: Oid) -> SqlResult<()> {
    lock_object(s, ObjectAddress::new(PgNamespace::CATALOG, schema), lock::ACCESS_SHARE)
}

/// What a command asks of the extensions it installs.
#[derive(Clone, Copy)]
struct Wanted<'a> {
    /// The schema it names.
    schema: Option<&'a str>,
    /// Whether what an extension needs is installed too.
    cascade: bool,
    /// Whether the command creates one, and does not update it.
    create: bool,
}

/// `CREATE EXTENSION`.
pub fn create_extension(
    s: &mut Session,
    stmt: &CreateExtensionStmt,
    text: &str,
) -> SqlResult<ObjectAddress> {
    let name = stmt.extname.as_deref().unwrap_or_default();
    check_extension_name(name)?;
    if extension_oid(s, name, true)?.is_valid() {
        let text = format!("extension \"{name}\" already exists");
        if stmt.if_not_exists {
            let notice = SqlError::notice(format!("{text}, skipping"));
            s.notice(SqlError { code: states::DUPLICATE_OBJECT, ..notice });
            return Ok(ObjectAddress::default());
        }
        return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
    }
    if s.slot::<CurrentExtension>().0.is_some() {
        return Err(SqlError::unsupported("nested CREATE EXTENSION is not supported"));
    }
    let (mut schema, mut version, mut cascade) = (None, None, None);
    for option in define::options(&stmt.options)? {
        let place = match define::name(option) {
            "schema" => &mut schema,
            "new_version" => &mut version,
            "cascade" => &mut cascade,
            other => return Err(SqlError::internal(format!("unrecognized option: {other}"))),
        };
        define::once(place, option, text)?;
    }
    let schema = schema.map(|o| define::string(s, o)).transpose()?;
    let version = version.map(|o| define::string(s, o)).transpose()?;
    let cascade = cascade.map(|o| define::boolean(s, o)).transpose()?.unwrap_or_default();
    let wanted = Wanted { schema: schema.as_deref(), cascade, create: true };
    install(s, name, version.as_deref(), wanted, &[]).map(address)
}

/// Installs an extension: `CreateExtensionInternal`. `parents` are those that need it.
fn install(
    s: &mut Session,
    name: &str,
    version: Option<&str>,
    wanted: Wanted<'_>,
    parents: &[&str],
) -> SqlResult<Oid> {
    let control = Control::of(s, name)?;
    let target = match version {
        Some(version) => version,
        None => control.default()?,
    };
    check_version_name(target)?;
    let (first, updates) = Versions::of(control.of).install(target).ok_or_else(|| {
        let text = format!(
            "extension \"{name}\" has no installation script nor update path for version \"{target}\""
        );
        SqlError::new(states::INVALID_PARAMETER_VALUE, text)
    })?;
    let mut schema = match wanted.schema {
        Some(name) => schema_of(s, name, false)?,
        None => Oid::INVALID,
    };
    let schema_name = match (&control.schema, wanted.schema) {
        (Some(own), given) => {
            if given.is_some_and(|given| given != own) && !wanted.cascade {
                let text = format!("extension \"{name}\" must be installed in schema \"{own}\"");
                return Err(SqlError::unsupported(text));
            }
            schema = schema_of(s, own, true)?;
            if !schema.is_valid() {
                let stmt = CreateSchemaStmt { schemaname: Some(own.clone()), ..Default::default() };
                create_schema(s, &stmt, "(generated CREATE SCHEMA command)")?;
                schema = schema_of(s, own, false)?;
            }
            own.clone()
        }
        (None, Some(given)) => given.to_owned(),
        (None, None) => {
            let none = || {
                let text = "no schema has been selected to create in";
                SqlError::new(states::UNDEFINED_SCHEMA, text)
            };
            schema = *fetch_search_path(s, false)?.first().ok_or_else(none)?;
            keep_schema(s, schema)?;
            get_namespace_name(s, schema)?.ok_or_else(none)?
        }
    };
    let owner = s.user;
    let (required, schemas) = requirements(s, &control, wanted, parents)?;
    let row = PgExtension {
        oid: new_oid::<PgExtension>(s)?,
        extname: name.to_owned(),
        extowner: owner,
        extnamespace: schema,
        extrelocatable: control.relocatable,
        extversion: first.clone(),
        extconfig: None,
        extcondition: None,
    };
    insert(s, &row, &required)?;
    if let Some(comment) = &control.comment {
        set_comment(s, address(row.oid), Some(comment))?;
    }
    let place = Place { extension: row.oid, schema: &schema_name, required: &schemas };
    script::run(s, &control, None, &first, &place)?;
    update(s, row.oid, &control, &first, &updates, wanted)?;
    Ok(row.oid)
}

/// Writes the row of an extension with what it depends on: `InsertExtensionTuple`.
fn insert(s: &mut Session, row: &PgExtension, required: &[Oid]) -> SqlResult<()> {
    add(s, row)?;
    record_owner(s, PgExtension::CATALOG, row.oid, row.extowner)?;
    let schema = ObjectAddress::new(PgNamespace::CATALOG, row.extnamespace);
    let mut on = vec![schema];
    on.extend(required.iter().copied().map(address));
    record_all(s, address(row.oid), &on, DependencyType::Normal)
}

/// The extensions one needs and the schemas they are in, which are installed first if the command asks for it.
fn requirements(
    s: &mut Session,
    control: &Control,
    wanted: Wanted<'_>,
    parents: &[&str],
) -> SqlResult<(Vec<Oid>, Vec<Oid>)> {
    let (mut extensions, mut schemas) = (Vec::new(), Vec::new());
    for name in &control.requires {
        let mut found = locked(s, name, true)?;
        if !found.is_valid() {
            found = install_required(s, name, control.of.name, wanted, parents)?;
        }
        let schema = form(s, found)?.extnamespace;
        keep_schema(s, schema)?;
        extensions.push(found);
        schemas.push(schema);
    }
    Ok((extensions, schemas))
}

/// `get_required_extension`, for one that is not installed.
fn install_required(
    s: &mut Session,
    name: &str,
    by: &str,
    wanted: Wanted<'_>,
    parents: &[&str],
) -> SqlResult<Oid> {
    if !wanted.cascade {
        let text = format!("required extension \"{name}\" is not installed");
        let error = SqlError::new(states::UNDEFINED_OBJECT, text);
        return Err(if wanted.create {
            error.hint("Use CREATE EXTENSION ... CASCADE to install required extensions too.")
        } else {
            error
        });
    }
    check_extension_name(name)?;
    if parents.contains(&name) {
        let text = format!("cyclic dependency detected between extensions \"{name}\" and \"{by}\"");
        return Err(SqlError::new(states::INVALID_RECURSION, text));
    }
    s.notice(SqlError::notice(format!("installing required extension \"{name}\"")));
    let mut all = parents.to_vec();
    all.push(by);
    install(s, name, None, wanted, &all)
}

/// `ALTER EXTENSION … UPDATE`.
pub fn update_extension(
    s: &mut Session,
    stmt: &AlterExtensionStmt,
    text: &str,
) -> SqlResult<ObjectAddress> {
    let name = stmt.extname.as_deref().unwrap_or_default();
    if s.slot::<CurrentExtension>().0.is_some() {
        return Err(SqlError::unsupported("nested ALTER EXTENSION is not supported"));
    }
    let extension = locked(s, name, false)?;
    let old = form(s, extension)?.extversion;
    own(s, extension, name)?;
    let control = Control::of(s, name)?;
    let mut version = None;
    for option in define::options(&stmt.options)? {
        match define::name(option) {
            "new_version" => define::once(&mut version, option, text)?,
            other => return Err(SqlError::internal(format!("unrecognized option: {other}"))),
        }
    }
    let target = match version.filter(|o| o.arg.is_some()) {
        Some(option) => define::string(s, option)?,
        None => control.default()?.to_owned(),
    };
    check_version_name(&target)?;
    if old == target {
        let text = format!("version \"{target}\" of extension \"{name}\" is already installed");
        s.notice(SqlError::notice(text));
        return Ok(ObjectAddress::default());
    }
    let path = Versions::of(control.of).update(name, &old, &target)?;
    let wanted = Wanted { schema: None, cascade: false, create: false };
    update(s, extension, &control, &old, &path, wanted)?;
    Ok(address(extension))
}

/// Fails for an extension of another role.
fn own(s: &mut Session, extension: Oid, name: &str) -> SqlResult<()> {
    let user = s.user;
    if owner_check(s, PgExtension::CATALOG, extension, user)? {
        return Ok(());
    }
    Err(denied(AclResult::NotOwner, ObjectType::ObjectExtension, name))
}

/// Takes an extension through some versions: `ApplyExtensionUpdates`.
fn update(
    s: &mut Session,
    extension: Oid,
    control: &Control,
    from: &str,
    path: &[String],
    wanted: Wanted<'_>,
) -> SqlResult<()> {
    let mut old = from;
    for version in path {
        let row = form(s, extension)?;
        let schema = row.extnamespace;
        keep_schema(s, schema)?;
        let schema_name = get_namespace_name(s, schema)?.ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for schema {schema}"))
        })?;
        let row =
            PgExtension { extrelocatable: control.relocatable, extversion: version.clone(), ..row };
        save(s, &row)?;
        let (required, schemas) = requirements(s, control, wanted, &[])?;
        let (own, how) = (PgExtension::CATALOG, DependencyType::Normal);
        delete_records_of_class(s, own, extension, own, how)?;
        for other in required {
            record(s, address(extension), address(other), how)?;
        }
        let place = Place { extension, schema: &schema_name, required: &schemas };
        script::run(s, control, Some(old), version, &place)?;
        old = version;
    }
    Ok(())
}

/// Takes an extension out of its catalog, with its members gone: `RemoveExtensionById`.
pub(crate) fn drop_extension(s: &mut Session, extension: Oid) -> SqlResult<()> {
    if s.slot::<CurrentExtension>().0 == Some(extension) {
        let name = form(s, extension)?.extname;
        let text = format!("cannot drop extension \"{name}\" because it is being modified");
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text));
    }
    erase(s, PgExtension::CATALOG, &[(pg_extension::OID, extension.into())]).map(|_| ())
}

//! Translated from commands/collationcmds.c and catalog/pg_collation.c of the reference (see NOTICE): the collations.
//!
//! The collations of the library of the system take the order of the Unicode provider, so that it is the same in every node
//! (DP-011). For the same reason `pg_import_system_collations` does not ask the system for its locales: it makes those of the
//! Unicode provider, which are in the binary.

pub(crate) mod locale_name;
mod tag;
#[cfg(test)]
mod tests;

use locale_name::{encoding_of, has_locale, standard, validate};
use tag::locales;
use teseladb_rel_catalog::acl::{AclResult, denied, is_superuser, owner_check};
use teseladb_rel_catalog::dependency::{
    DependencyType, check_membership, record, record_on_current_extension, record_owner,
};
use teseladb_rel_catalog::forms::{Form, PgCollation, PgDatabase, PgNamespace};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::get_oid;
use teseladb_rel_catalog::namespace::{
    by_name, creation_namespace, name_list_to_string, qualified_name,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_collation::{
    COLLPROVIDER_BUILTIN, COLLPROVIDER_DEFAULT, COLLPROVIDER_ICU, COLLPROVIDER_LIBC,
    DEFAULT_COLLATION_OID,
};
use teseladb_rel_core::{CacheId, Datum, FnCall, Oid, PgFn, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterCollationStmt, DefElem, DefineStmt, ObjectType};
use teseladb_rel_types::collation::{actual_version, locale, validate_builtin};
use teseladb_rel_types::encoding::names as encodings;

use crate::comment::set_comment;
use crate::define;
use crate::names::{NAME_MAX, clip};
use crate::rows::{add, cached, new_oid, save};
use crate::schema::can_create_in;

/// The encoding of every database.
const ENCODING: i32 = encodings::UTF8;
/// The encoding of a collation that is for any of them.
const ANY_ENCODING: i32 = -1;

/// The functions of this module.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_collation_actual_version", collation_actual_version),
    ("pg_import_system_collations", import_system_collations),
];

fn invalid(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, text)
}

/// The options of `CREATE COLLATION`.
#[derive(Default)]
struct Written<'a> {
    from: Option<&'a DefElem>,
    locale: Option<&'a DefElem>,
    lc_collate: Option<&'a DefElem>,
    lc_ctype: Option<&'a DefElem>,
    provider: Option<&'a DefElem>,
    deterministic: Option<&'a DefElem>,
    rules: Option<&'a DefElem>,
    version: Option<&'a DefElem>,
}

impl<'a> Written<'a> {
    fn read(options: &[&'a DefElem], text: &str) -> SqlResult<Written<'a>> {
        let mut out = Written::default();
        for option in options {
            let place = match define::name(option) {
                "from" => &mut out.from,
                "locale" => &mut out.locale,
                "lc_collate" => &mut out.lc_collate,
                "lc_ctype" => &mut out.lc_ctype,
                "provider" => &mut out.provider,
                "deterministic" => &mut out.deterministic,
                "rules" => &mut out.rules,
                "version" => &mut out.version,
                other => {
                    let what = format!("collation attribute \"{other}\" not recognized");
                    let error = SqlError::new(states::SYNTAX_ERROR, what);
                    return Err(error.at(text, option.location));
                }
            };
            define::once(place, option, text)?;
        }
        let conflict = |detail: &str| {
            let text = "conflicting or redundant options";
            Err(SqlError::new(states::SYNTAX_ERROR, text).detail(detail))
        };
        if out.locale.is_some() && (out.lc_collate.is_some() || out.lc_ctype.is_some()) {
            return conflict("LOCALE cannot be specified together with LC_COLLATE or LC_CTYPE.");
        }
        if out.from.is_some() && options.len() != 1 {
            return conflict("FROM cannot be specified together with any other options.");
        }
        Ok(out)
    }
}

fn text_of(s: &mut Session, option: Option<&DefElem>) -> SqlResult<Option<String>> {
    option.map(|option| define::string(s, option)).transpose()
}

fn row(s: &mut Session, oid: Oid) -> SqlResult<PgCollation> {
    cached(s, CacheId::Colloid, &[oid.into()], &format!("collation {oid}"))
}

/// A copy of another collation. The name of a locale of the Unicode provider stays as it is.
fn copied(s: &mut Session, from: &DefElem) -> SqlResult<PgCollation> {
    let name = define::qualified_name(from)?;
    let oid = by_name(s, PgCollation::CATALOG, &name, false)?;
    let form = row(s, oid)?;
    if form.collprovider == COLLPROVIDER_DEFAULT {
        return Err(invalid("collation \"default\" cannot be copied"));
    }
    Ok(PgCollation { collversion: None, ..form })
}

fn needed(value: Option<String>, name: &str) -> SqlResult<String> {
    value.ok_or_else(|| invalid(format!("parameter \"{name}\" must be specified")))
}

/// A collation from its options.
fn described(s: &mut Session, options: &Written<'_>) -> SqlResult<PgCollation> {
    let provider = text_of(s, options.provider)?;
    let deterministic = match options.deterministic {
        Some(option) => define::boolean(s, option)?,
        None => true,
    };
    let rules = text_of(s, options.rules)?;
    let version = text_of(s, options.version)?;
    let provider = match provider {
        None => COLLPROVIDER_LIBC,
        Some(name) if name.eq_ignore_ascii_case("builtin") => COLLPROVIDER_BUILTIN,
        Some(name) if name.eq_ignore_ascii_case("icu") => COLLPROVIDER_ICU,
        Some(name) if name.eq_ignore_ascii_case("libc") => COLLPROVIDER_LIBC,
        Some(name) => return Err(invalid(format!("unrecognized collation provider: {name}"))),
    };
    let mut form = PgCollation {
        collprovider: provider,
        collisdeterministic: deterministic,
        collencoding: ANY_ENCODING,
        collicurules: rules,
        collversion: version,
        ..PgCollation::default()
    };
    let whole = text_of(s, options.locale)?;
    let (collate, ctype) = (text_of(s, options.lc_collate)?, text_of(s, options.lc_ctype)?);
    match provider {
        COLLPROVIDER_BUILTIN => {
            let name = needed(whole, "locale")?;
            form.colllocale = Some(validate_builtin(&name)?.to_owned());
        }
        COLLPROVIDER_ICU => {
            let name = needed(whole, "locale")?;
            let name = standard(s, name)?;
            validate(s, &name)?;
            form.colllocale = Some(name);
        }
        _ => {
            form.collcollate = Some(needed(collate.or_else(|| whole.clone()), "lc_collate")?);
            form.collctype = Some(needed(ctype.or(whole), "lc_ctype")?);
        }
    }
    if !deterministic && provider != COLLPROVIDER_ICU {
        let text = "nondeterministic collations not supported with this provider";
        return Err(SqlError::unsupported(text));
    }
    if form.collicurules.is_some() && provider != COLLPROVIDER_ICU {
        return Err(invalid("ICU rules cannot be specified unless locale provider is ICU"));
    }
    match provider {
        // The locale `C` of the built-in provider is for any encoding; the others are of Unicode.
        COLLPROVIDER_BUILTIN if form.colllocale.as_deref() != Some("C") => {
            form.collencoding = ENCODING;
        }
        COLLPROVIDER_LIBC => {
            form.collencoding = ENCODING;
            check_encoding(ENCODING, &form)?;
        }
        _ => {}
    }
    Ok(form)
}

/// Fails if the locales of the system are of another encoding.
fn check_encoding(encoding: i32, form: &PgCollation) -> SqlResult<()> {
    let both = [(&form.collctype, "LC_CTYPE"), (&form.collcollate, "LC_COLLATE")];
    for (locale, setting) in both {
        let locale = locale.as_deref().unwrap_or_default();
        let Some(other) = encoding_of(locale).filter(|other| *other != encoding) else { continue };
        let name = |encoding| encodings::name(encoding).unwrap_or_default();
        let text = format!("encoding \"{}\" does not match locale \"{locale}\"", name(encoding));
        let detail = format!("The chosen {setting} setting requires encoding \"{}\".", name(other));
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text).detail(detail));
    }
    Ok(())
}

/// Fails for a locale the system would not have.
fn check_system_locale(form: &PgCollation) -> SqlResult<()> {
    if form.collprovider != COLLPROVIDER_LIBC {
        return Ok(());
    }
    let both = [&form.collcollate, &form.collctype];
    let Some(name) = both.into_iter().flatten().find(|name| !has_locale(name)) else {
        return Ok(());
    };
    let text = format!("could not create locale \"{name}\": No such file or directory");
    let detail = format!(
        "The operating system could not find any locale data for the locale name \"{name}\"."
    );
    Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text).detail(detail))
}

/// What to do with a collation whose name is taken.
#[derive(Clone, Copy, PartialEq, Eq)]
enum IfTaken {
    Fail,
    /// `IF NOT EXISTS`.
    Tell,
    /// The import of the collations of the system.
    Skip,
}

/// The collation that has a name in a schema, with whether it is of the same encoding.
fn taken(s: &mut Session, form: &PgCollation) -> SqlResult<Option<(Oid, bool)>> {
    let other = if form.collencoding == ANY_ENCODING { ENCODING } else { ANY_ENCODING };
    for (encoding, same) in [(form.collencoding, true), (other, false)] {
        let keys: [Datum; 3] =
            [form.collname.as_str().into(), encoding.into(), form.collnamespace.into()];
        let found = get_oid(s, CacheId::Collnameencnsp, &keys)?;
        if found.is_valid() {
            return Ok(Some((found, same)));
        }
    }
    Ok(None)
}

/// Writes a collation, whose name and schema it has already. It is 0 if there was one.
fn create(s: &mut Session, form: PgCollation, if_taken: IfTaken) -> SqlResult<Oid> {
    if let Some((found, same)) = taken(s, &form)? {
        if if_taken == IfTaken::Skip {
            return Ok(Oid::INVALID);
        }
        let encoding = Some(form.collencoding).filter(|e| same && *e != ANY_ENCODING);
        let of = encoding.and_then(encodings::name);
        let of = of.map(|name| format!(" for encoding \"{name}\"")).unwrap_or_default();
        let text = format!("collation \"{}\"{of} already exists", form.collname);
        if if_taken == IfTaken::Fail {
            return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
        }
        check_membership(s, ObjectAddress::new(PgCollation::CATALOG, found))?;
        let text = format!("{text}, skipping");
        s.notice(SqlError::message(Severity::Notice, states::DUPLICATE_OBJECT, text));
        return Ok(Oid::INVALID);
    }
    let form = PgCollation { oid: new_oid::<PgCollation>(s)?, collowner: s.user, ..form };
    add(s, &form)?;
    let itself = ObjectAddress::new(PgCollation::CATALOG, form.oid);
    let schema = ObjectAddress::new(PgNamespace::CATALOG, form.collnamespace);
    record(s, itself, schema, DependencyType::Normal)?;
    record_owner(s, itself.catalog, itself.object, form.collowner)?;
    record_on_current_extension(s, itself, false)?;
    Ok(form.oid)
}

/// `CREATE COLLATION`. It gives no object if there was one with the name.
pub(crate) fn define_collation(
    s: &mut Session,
    stmt: &DefineStmt,
    text: &str,
) -> SqlResult<Option<ObjectAddress>> {
    let name = qualified_name(s, &stmt.defnames)?;
    let schema = creation_namespace(s, name.schema.as_deref())?;
    can_create_in(s, schema)?;
    let options = Written::read(&define::options(&stmt.definition)?, text)?;
    let mut form = match options.from {
        Some(from) => copied(s, from)?,
        None => described(s, &options)?,
    };
    if form.collversion.is_none() {
        form.collversion = actual_version(form.collprovider).map(str::to_owned);
    }
    form.collname = clip(&name.name, NAME_MAX).to_owned();
    form.collnamespace = schema;
    check_system_locale(&form)?;
    let if_taken = if stmt.if_not_exists { IfTaken::Tell } else { IfTaken::Fail };
    let oid = create(s, form, if_taken)?;
    if !oid.is_valid() {
        return Ok(None);
    }
    increment(s)?;
    locale(s, oid)?;
    Ok(Some(ObjectAddress::new(PgCollation::CATALOG, oid)))
}

/// `ALTER COLLATION … REFRESH VERSION`.
pub(crate) fn refresh_version(
    s: &mut Session,
    stmt: &AlterCollationStmt,
) -> SqlResult<ObjectAddress> {
    let oid = by_name(s, PgCollation::CATALOG, &stmt.collname, false)?;
    if oid == DEFAULT_COLLATION_OID {
        let error = SqlError::internal("cannot refresh version of default collation");
        return Err(error.hint("Use ALTER DATABASE ... REFRESH COLLATION VERSION instead."));
    }
    let user = s.user;
    if !owner_check(s, PgCollation::CATALOG, oid, user)? {
        let name = name_list_to_string(&stmt.collname);
        return Err(denied(AclResult::NotOwner, ObjectType::ObjectCollation, &name));
    }
    let form = row(s, oid)?;
    let new = actual_version(form.collprovider);
    match (form.collversion.as_deref(), new) {
        (Some(old), Some(new)) if old != new => {
            s.notice(SqlError::notice(format!("changing version from {old} to {new}")));
        }
        (Some(_), Some(_)) | (None, None) => {
            s.notice(SqlError::notice("version has not changed"));
        }
        _ => return Err(SqlError::internal("invalid collation version change")),
    }
    save(s, &PgCollation { collversion: new.map(str::to_owned), ..form })?;
    Ok(ObjectAddress::new(PgCollation::CATALOG, oid))
}

fn collation_actual_version(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let missing = |what: &str, oid: Oid| {
        let text = format!("{what} with OID {oid} does not exist");
        SqlError::new(states::UNDEFINED_OBJECT, text)
    };
    let oid = call.arg_oid(0)?;
    let provider = if oid == DEFAULT_COLLATION_OID {
        let database = s.database;
        let row = s.lookup(CacheId::Databaseoid, &[database.into()])?;
        PgDatabase::of(&*row.ok_or_else(|| missing("database", database))?)?.datlocprovider
    } else {
        let row = s.lookup(CacheId::Colloid, &[oid.into()])?;
        PgCollation::of(&*row.ok_or_else(|| missing("collation", oid))?)?.collprovider
    };
    Ok(actual_version(provider).map(Datum::from))
}

/// `pg_import_system_collations`: the locales of the Unicode provider that are not there yet.
fn import_system_collations(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let schema = call.arg_oid(0)?;
    let user = s.user;
    if !is_superuser(s, user)? {
        let text = "must be superuser to import system collations";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
    }
    if s.lookup(CacheId::Namespaceoid, &[schema.into()])?.is_none() {
        let text = format!("schema with OID {schema} does not exist");
        return Err(SqlError::new(states::UNDEFINED_SCHEMA, text));
    }
    let mut created = 0i32;
    for (tag, about) in locales() {
        let form = PgCollation {
            collname: format!("{tag}-x-icu"),
            collnamespace: schema,
            collprovider: COLLPROVIDER_ICU,
            collisdeterministic: true,
            collencoding: ANY_ENCODING,
            colllocale: Some(tag.to_owned()),
            collversion: actual_version(COLLPROVIDER_ICU).map(str::to_owned),
            ..PgCollation::default()
        };
        let oid = create(s, form, IfTaken::Skip)?;
        if !oid.is_valid() {
            continue;
        }
        created += 1;
        if about.is_some() {
            set_comment(s, ObjectAddress::new(PgCollation::CATALOG, oid), about)?;
        }
    }
    // The names are different, so none has to see those before it.
    increment(s)?;
    Ok(Some(created.into()))
}

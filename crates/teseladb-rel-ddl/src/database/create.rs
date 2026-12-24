//! `CREATE DATABASE`: `createdb` of commands/dbcommands.c of the reference (see NOTICE).

use teseladb_names::rel;
use teseladb_rel_catalog::acl::{check_can_set_role, object_check, owner_check, require, role_oid};
use teseladb_rel_catalog::bootstrap::{CONNLIMIT_INVALID, ENCODING_UTF8, GLOBAL_TABLESPACE};
use teseladb_rel_catalog::dependency::{copy_template, record_owner};
use teseladb_rel_catalog::forms::PgDatabase;
use teseladb_rel_catalog::lock::SHARE;
use teseladb_rel_catalog::lsyscache::quote_identifier;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_collation::{
    COLLPROVIDER_BUILTIN, COLLPROVIDER_ICU, COLLPROVIDER_LIBC,
};
use teseladb_rel_core::ids::pg_database;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_CREATE, CreatedbStmt, DefElem, Node, ObjectType};
use teseladb_rel_types::collation::{actual_version, validate_builtin};
use teseladb_rel_types::encoding::names;

use super::{
    DATABASES, can_create, check_alone, check_name, exists, flag, has_relations_in, invalid, limit,
    locked, named, no_global, no_name, not_recognized,
};
use crate::collation::locale_name::{encoding_of, has_locale, standard, validate};
use crate::define;
use crate::links::Links;
use crate::rows::{add, forms, new_oid};
use crate::tablespace::{TABLESPACES, tablespace_oid};

/// The template nobody writes in, whose data goes with any locale.
const PRISTINE: &str = "template0";
/// The template of who names none.
const TEMPLATE: &str = "template1";
/// The locale of the system that a server gives when it is asked for its own.
const SYSTEM_LOCALE: &str = "C.UTF-8";

/// The options of the command, each one once.
#[derive(Default)]
struct Options<'a> {
    tablespace: Option<&'a DefElem>,
    owner: Option<&'a DefElem>,
    template: Option<&'a DefElem>,
    encoding: Option<&'a DefElem>,
    locale: Option<&'a DefElem>,
    builtin_locale: Option<&'a DefElem>,
    collate: Option<&'a DefElem>,
    ctype: Option<&'a DefElem>,
    icu_locale: Option<&'a DefElem>,
    icu_rules: Option<&'a DefElem>,
    provider: Option<&'a DefElem>,
    is_template: Option<&'a DefElem>,
    allow_connections: Option<&'a DefElem>,
    limit: Option<&'a DefElem>,
    version: Option<&'a DefElem>,
    strategy: Option<&'a DefElem>,
    oid: Oid,
}

fn wrong(text: String) -> SqlError {
    SqlError::new(states::WRONG_OBJECT_TYPE, text)
}

fn definition(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, text.into())
}

/// The number of an option with an object identifier.
fn object_id(option: &DefElem) -> SqlResult<Oid> {
    let number = define::int64(option)?;
    u32::try_from(number).map(Oid).map_err(|_| {
        let text = format!("value \"{number}\" is out of range for type oid");
        SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, text)
    })
}

impl<'a> Options<'a> {
    fn read(s: &mut Session, stmt: &'a CreatedbStmt, text: &str) -> SqlResult<Options<'a>> {
        let mut out = Options::default();
        for option in define::options(&stmt.options)? {
            let place = match define::name(option) {
                "tablespace" => &mut out.tablespace,
                "owner" => &mut out.owner,
                "template" => &mut out.template,
                "encoding" => &mut out.encoding,
                "locale" => &mut out.locale,
                "builtin_locale" => &mut out.builtin_locale,
                "lc_collate" => &mut out.collate,
                "lc_ctype" => &mut out.ctype,
                "icu_locale" => &mut out.icu_locale,
                "icu_rules" => &mut out.icu_rules,
                "locale_provider" => &mut out.provider,
                "is_template" => &mut out.is_template,
                "allow_connections" => &mut out.allow_connections,
                "connection_limit" => &mut out.limit,
                "collation_version" => &mut out.version,
                "strategy" => &mut out.strategy,
                "location" => {
                    let said = "LOCATION is not supported anymore";
                    let code = states::FEATURE_NOT_SUPPORTED;
                    let said = SqlError::message(Severity::Warning, code, said)
                        .hint("Consider using tablespaces instead.");
                    s.notice(said.at(text, option.location));
                    continue;
                }
                "oid" => {
                    out.oid = object_id(option)?;
                    if out.oid < Oid::FIRST_NORMAL && !s.guc.on("allow_system_table_mods", false) {
                        let first = Oid::FIRST_NORMAL;
                        let said =
                            format!("OIDs less than {first} are reserved for system objects");
                        return Err(invalid(said));
                    }
                    continue;
                }
                _ => return Err(not_recognized(option, text)),
            };
            define::once(place, option, text)?;
        }
        Ok(out)
    }
}

/// The text of an option that has one.
fn given(s: &mut Session, option: Option<&DefElem>) -> SqlResult<Option<String>> {
    option.filter(|o| o.arg.is_some()).map(|o| define::string(s, o)).transpose()
}

/// The encoding that the command says.
fn encoding(s: &mut Session, option: Option<&DefElem>, text: &str) -> SqlResult<Option<i32>> {
    let Some(option) = option.filter(|o| o.arg.is_some()) else { return Ok(None) };
    let of_server = |number: &i32| (0..=names::LAST_OF_SERVER).contains(number);
    let (found, said) = if let Some(Node::Integer(_)) = option.arg {
        let number = define::int32(option)?;
        let known = Some(number).filter(of_server).filter(|n| names::name(*n).is_some());
        (known, format!("{number} is not a valid encoding code"))
    } else {
        let name = define::string(s, option)?;
        let known = names::by_name(&name).filter(of_server);
        (known, format!("{name} is not a valid encoding name"))
    };
    match found {
        Some(number) => Ok(Some(number)),
        None => Err(SqlError::new(states::UNDEFINED_OBJECT, said).at(text, option.location)),
    }
}

fn provider(name: &str) -> SqlResult<u8> {
    let known =
        [("builtin", COLLPROVIDER_BUILTIN), ("icu", COLLPROVIDER_ICU), ("libc", COLLPROVIDER_LIBC)];
    let found = known.iter().find(|(known, _)| name.eq_ignore_ascii_case(known));
    found
        .map(|(_, provider)| *provider)
        .ok_or_else(|| definition(format!("unrecognized locale provider: {name}")))
}

fn provider_name(provider: u8) -> &'static str {
    match provider {
        COLLPROVIDER_BUILTIN => "builtin",
        COLLPROVIDER_ICU => "icu",
        COLLPROVIDER_LIBC => "libc",
        _ => "???",
    }
}

fn encoding_name(encoding: i32) -> &'static str {
    names::name(encoding).unwrap_or_default()
}

/// How a database is ordered and written.
#[derive(Clone)]
struct Locale {
    encoding: i32,
    provider: u8,
    collate: String,
    ctype: String,
    locale: Option<String>,
    rules: Option<String>,
}

impl Locale {
    fn of(form: &PgDatabase) -> Locale {
        Locale {
            encoding: form.encoding,
            provider: form.datlocprovider,
            collate: form.datcollate.clone(),
            ctype: form.datctype.clone(),
            locale: form.datlocale.clone(),
            rules: form.daticurules.clone(),
        }
    }

    /// The canonical name of a locale of the system: `check_locale`.
    fn of_system(&self, variable: &str, name: &str) -> SqlResult<(String, Option<i32>)> {
        let name = if name.is_empty() { SYSTEM_LOCALE } else { name };
        if has_locale(name) {
            return Ok((name.to_owned(), encoding_of(name)));
        }
        let error = wrong(format!("invalid {variable} locale name: \"{name}\""));
        Err(match self.provider {
            COLLPROVIDER_BUILTIN => error.hint(
                "If the locale name is specific to the builtin provider, use BUILTIN_LOCALE.",
            ),
            COLLPROVIDER_ICU => {
                error.hint("If the locale name is specific to the ICU provider, use ICU_LOCALE.")
            }
            _ => error,
        })
    }

    /// Fails if a locale of the system is for another encoding: `check_encoding_locale_matches`.
    fn check_encoding(&self, variable: &str, name: &str, needs: Option<i32>) -> SqlResult<()> {
        let Some(needs) = needs.filter(|needs| *needs != self.encoding) else { return Ok(()) };
        let encoding = encoding_name(self.encoding);
        let text = format!("encoding \"{encoding}\" does not match locale \"{name}\"");
        let needs = encoding_name(needs);
        let detail = format!("The chosen {variable} setting requires encoding \"{needs}\".");
        Err(invalid(text).detail(detail))
    }

    /// Checks the locales and leaves their canonical names.
    fn check(
        mut self,
        s: &mut Session,
        options: &Options<'_>,
        source: &Locale,
    ) -> SqlResult<Locale> {
        let (collate, collate_needs) = self.of_system("LC_COLLATE", &self.collate)?;
        let (ctype, ctype_needs) = self.of_system("LC_CTYPE", &self.ctype)?;
        self.check_encoding("LC_CTYPE", &ctype, ctype_needs)?;
        self.check_encoding("LC_COLLATE", &collate, collate_needs)?;
        (self.collate, self.ctype) = (collate, ctype);
        if self.provider != COLLPROVIDER_BUILTIN && options.builtin_locale.is_some() {
            let text = "BUILTIN_LOCALE cannot be specified unless locale provider is builtin";
            return Err(definition(text));
        }
        if self.provider != COLLPROVIDER_ICU {
            let what = match (options.icu_locale, &self.rules) {
                (Some(_), _) => Some("ICU locale"),
                (None, Some(_)) => Some("ICU rules"),
                (None, None) => None,
            };
            if let Some(what) = what {
                let text = format!("{what} cannot be specified unless locale provider is ICU");
                return Err(definition(text));
            }
        }
        self.locale = match (self.provider, self.locale) {
            (COLLPROVIDER_BUILTIN, None) => {
                return Err(invalid("LOCALE or BUILTIN_LOCALE must be specified".to_owned()));
            }
            (COLLPROVIDER_BUILTIN, Some(name)) => {
                let name = validate_builtin(&name)?;
                if name != "C" && self.encoding != ENCODING_UTF8 {
                    let encoding = encoding_name(self.encoding);
                    let text = format!("encoding \"{encoding}\" does not match locale \"{name}\"");
                    return Err(wrong(text));
                }
                Some(name.to_owned())
            }
            (COLLPROVIDER_ICU, None) => {
                return Err(invalid("LOCALE or ICU_LOCALE must be specified".to_owned()));
            }
            (COLLPROVIDER_ICU, Some(name)) => {
                // That of the template is as it was written.
                let said = [options.locale, options.builtin_locale, options.icu_locale];
                let own = said.iter().flatten().any(|o| o.arg.is_some());
                let name = if own || source.locale.is_none() { standard(s, name)? } else { name };
                validate(s, &name)?;
                Some(name)
            }
            _ => None,
        };
        Ok(self)
    }

    /// Fails unless it is that of the template, whose data is copied as it is.
    fn check_same(&self, source: &Locale) -> SqlResult<()> {
        let differ = |text: String, what: &str| {
            let hint = format!(
                "Use the same {what} as in the template database, or use {PRISTINE} as template."
            );
            Err(invalid(text).hint(hint))
        };
        if self.encoding != source.encoding {
            let (new, old) = (encoding_name(self.encoding), encoding_name(source.encoding));
            return differ(
                format!(
                    "new encoding ({new}) is incompatible with the encoding of the template database ({old})"
                ),
                "encoding",
            );
        }
        if self.collate != source.collate {
            let (new, old) = (&self.collate, &source.collate);
            return differ(
                format!(
                    "new collation ({new}) is incompatible with the collation of the template database ({old})"
                ),
                "collation",
            );
        }
        if self.ctype != source.ctype {
            let (new, old) = (&self.ctype, &source.ctype);
            return differ(
                format!(
                    "new LC_CTYPE ({new}) is incompatible with the LC_CTYPE of the template database ({old})"
                ),
                "LC_CTYPE",
            );
        }
        if self.provider != source.provider {
            let (new, old) = (provider_name(self.provider), provider_name(source.provider));
            return differ(
                format!(
                    "new locale provider ({new}) does not match locale provider of the template database ({old})"
                ),
                "locale provider",
            );
        }
        if self.provider != COLLPROVIDER_ICU {
            return Ok(());
        }
        if self.locale != source.locale {
            let new = self.locale.as_deref().unwrap_or_default();
            let old = source.locale.as_deref().unwrap_or_default();
            return differ(
                format!(
                    "new ICU locale ({new}) is incompatible with the ICU locale of the template database ({old})"
                ),
                "ICU locale",
            );
        }
        let new = self.rules.as_deref().unwrap_or_default();
        let old = source.rules.as_deref().unwrap_or_default();
        if new != old {
            return differ(
                format!(
                    "new ICU collation rules ({new}) are incompatible with the ICU collation rules of the template database ({old})"
                ),
                "ICU collation rules",
            );
        }
        Ok(())
    }
}

/// Fails if the order of the template is not of the version there is now.
fn check_version(s: &mut Session, template: &str, version: &str, provider: u8) -> SqlResult<()> {
    let Some(now) = actual_version(provider) else {
        let text = format!(
            "template database \"{template}\" has a collation version, but no actual collation version could be determined"
        );
        return Err(SqlError::new(states::INTERNAL_ERROR, text));
    };
    if now == version {
        return Ok(());
    }
    let text = format!("template database \"{template}\" has a collation version mismatch");
    let detail = format!(
        "The template database was created using collation version {version}, but the operating system provides version {now}."
    );
    let hint = format!(
        "Rebuild all objects in the template database that use the default collation and run ALTER DATABASE {} REFRESH COLLATION VERSION, or build {} with the right library version.",
        quote_identifier(s, template),
        rel::PRODUCT
    );
    Err(SqlError::new(states::INTERNAL_ERROR, text).detail(detail).hint(hint))
}

/// The tablespace of the new database.
fn tablespace(s: &mut Session, option: Option<&DefElem>, source: &PgDatabase) -> SqlResult<Oid> {
    let Some(name) = given(s, option)? else { return Ok(source.dattablespace) };
    let to = tablespace_oid(s, &name, false)?;
    let user = s.user;
    let result = object_check(s, TABLESPACES, to, user, ACL_CREATE)?;
    require(result, ObjectType::ObjectTablespace, &name)?;
    if to == GLOBAL_TABLESPACE {
        return Err(no_global());
    }
    if to != source.dattablespace && has_relations_in(s, source.oid, to)? {
        let text = format!("cannot assign new default tablespace \"{name}\"");
        let template = &source.datname;
        let detail = format!(
            "There is a conflict because database \"{template}\" already has some tables in this tablespace."
        );
        return Err(SqlError::unsupported(text).detail(detail));
    }
    Ok(to)
}

/// The identifier of the new database.
fn number(s: &mut Session, asked: Oid) -> SqlResult<Oid> {
    if !asked.is_valid() {
        return new_oid::<PgDatabase>(s);
    }
    match forms::<PgDatabase>(s, &[(pg_database::OID, asked.into())])?.first() {
        None => Ok(asked),
        Some(other) => {
            let name = &other.datname;
            Err(invalid(format!("database OID {asked} is already in use by database \"{name}\"")))
        }
    }
}

/// The template, locked so that nobody drops it or enters it: whether the user can copy it is checked.
fn source(s: &mut Session, name: &str) -> SqlResult<PgDatabase> {
    let found = locked(s, name, SHARE)?.ok_or_else(|| {
        let text = format!("template database \"{name}\" does not exist");
        SqlError::new(states::UNDEFINED_DATABASE, text)
    })?;
    if found.datconnlimit == CONNLIMIT_INVALID {
        let text = format!("cannot use invalid database \"{name}\" as template");
        let hint = "Use DROP DATABASE to drop invalid databases.";
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text).hint(hint));
    }
    let user = s.user;
    if !found.datistemplate && !owner_check(s, DATABASES, found.oid, user)? {
        let text = format!("permission denied to copy database \"{name}\"");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
    }
    Ok(found)
}

/// `CREATE DATABASE`. What is in the template is copied by keys, whatever the strategy that is asked for.
pub(crate) fn create_database(s: &mut Session, stmt: &CreatedbStmt, text: &str) -> SqlResult<()> {
    let name = stmt.dbname.as_deref().ok_or_else(no_name)?;
    check_name(name)?;
    let options = Options::read(s, stmt, text)?;
    let owner = given(s, options.owner)?;
    let template = given(s, options.template)?;
    let encoding = encoding(s, options.encoding, text)?;
    let both = given(s, options.locale)?;
    let builtin = given(s, options.builtin_locale)?;
    let collate = given(s, options.collate)?.or_else(|| both.clone());
    let ctype = given(s, options.ctype)?.or_else(|| both.clone());
    let locale = given(s, options.icu_locale)?.or(builtin).or(both);
    let rules = given(s, options.icu_rules)?;
    let provider = given(s, options.provider)?.map(|name| provider(&name)).transpose()?;
    let datistemplate = flag(s, options.is_template, false)?;
    let datallowconn = flag(s, options.allow_connections, true)?;
    let datconnlimit = limit(options.limit)?;
    let version = options.version.map(|o| define::string(s, o)).transpose()?;

    let user = s.user;
    let datdba = match &owner {
        Some(name) => role_oid(s, name, false)?,
        None => user,
    };
    if !can_create(s)? {
        let text = "permission denied to create database";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
    }
    check_can_set_role(s, user, datdba)?;
    let template = template.as_deref().unwrap_or(TEMPLATE);
    let from = source(s, template)?;
    if let Some(strategy) = given(s, options.strategy)?
        && !["wal_log", "file_copy"].iter().any(|known| strategy.eq_ignore_ascii_case(known))
    {
        let text = format!("invalid create database strategy \"{strategy}\"");
        let hint = "Valid strategies are \"wal_log\" and \"file_copy\".";
        return Err(invalid(text).hint(hint));
    }
    let old = Locale::of(&from);
    let same_provider = provider.is_none_or(|p| p == old.provider);
    let new = Locale {
        encoding: encoding.unwrap_or(old.encoding),
        provider: provider.unwrap_or(old.provider),
        collate: collate.unwrap_or_else(|| old.collate.clone()),
        ctype: ctype.unwrap_or_else(|| old.ctype.clone()),
        locale: locale.or_else(|| old.locale.clone().filter(|_| same_provider)),
        rules: rules.or_else(|| old.rules.clone()),
    };
    let new = new.check(s, &options, &old)?;
    if template != PRISTINE {
        new.check_same(&old)?;
    }
    if new.encoding != ENCODING_UTF8 {
        let name = encoding_name(new.encoding);
        let text = format!("databases with the encoding \"{name}\" are not supported");
        return Err(SqlError::unsupported(text).hint("Use the encoding \"UTF8\"."));
    }
    if let (Some(old), None) = (&from.datcollversion, &version) {
        check_version(s, template, old, new.provider)?;
    }
    let datcollversion = version
        .or_else(|| from.datcollversion.clone())
        .or_else(|| actual_version(new.provider).map(str::to_owned));
    let dattablespace = tablespace(s, options.tablespace, &from)?;
    if named(s, name)?.is_some() {
        return Err(exists(name));
    }
    let busy = format!("source database \"{template}\" is being accessed by other users");
    check_alone(s, from.oid, busy)?;

    let oid = number(s, options.oid)?;
    let template = from.oid;
    let form = PgDatabase {
        oid,
        datname: name.to_owned(),
        datdba,
        encoding: new.encoding,
        datlocprovider: new.provider,
        datistemplate,
        datallowconn,
        datconnlimit,
        dattablespace,
        datcollate: new.collate,
        datctype: new.ctype,
        datlocale: new.locale,
        daticurules: new.rules,
        datcollversion,
        datacl: None,
        ..from
    };
    add(s, &form)?;
    record_owner(s, DATABASES, oid, datdba)?;
    copy_template(s, template, oid)?;
    let copy = s.slot::<Links>().copy_database;
    copy(s, template, oid)
}

//! `CREATE FUNCTION` and `CREATE PROCEDURE`.

use teseladb_rel_catalog::acl::{AclResult, is_superuser, object_check, require};
use teseladb_rel_catalog::forms::{Form, PgLanguage, PgNamespace, PgProc, Vector};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_base_element_type, get_namespace_name};
use teseladb_rel_catalog::namespace::{creation_namespace, qualified_name};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::transform;
use teseladb_rel_core::ids::pg_language::{CLANGUAGE_ID, INTERNALLANGUAGE_ID, SQLLANGUAGE_ID};
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    ACL_CREATE, ACL_USAGE, CreateFunctionStmt, DefElem, Node, ObjectType, TypeName,
};
use teseladb_rel_parse::analyze::type_name::{lookup_type_name, typename_type_id_and_mod};
use teseladb_rel_parse::type_text;

use super::attributes::{self, Attributes};
use super::body::{self, Written};
use super::procedure::{self, NewFunction};
use super::{invalid, parameters, require_type};
use crate::links::Links;

/// What a row takes of a function whose cost nobody says: the ones with a body are dearer.
const COST_OF_NATIVE: f32 = 1.0;
const COST_WITH_BODY: f32 = 100.0;
/// The rows of a set whose size nobody says.
const ROWS_OF_SET: f32 = 1000.0;

/// Makes a function or a procedure. The text is that of the command.
pub fn create(s: &mut Session, stmt: &CreateFunctionStmt, text: &str) -> SqlResult<ObjectAddress> {
    let name = qualified_name(s, &stmt.funcname)?;
    let schema = creation_namespace(s, name.schema.as_deref())?;
    require_create(s, schema)?;
    let given = Attributes::read(&stmt.options, stmt.is_procedure, text)?;
    let common = &given.common;
    let mut form = PgProc {
        proname: name.name,
        pronamespace: schema,
        proowner: s.user,
        prokind: kind(stmt, &given)?,
        provolatile: pg_proc::PROVOLATILE_VOLATILE,
        proparallel: pg_proc::PROPARALLEL_UNSAFE,
        ..PgProc::default()
    };
    if let Some(option) = common.volatility {
        form.provolatile = attributes::volatility(option)?;
    }
    if let Some(option) = common.strict {
        form.proisstrict = attributes::condition(option)?;
    }
    if let Some(option) = common.security {
        form.prosecdef = attributes::condition(option)?;
    }
    if let Some(option) = common.leakproof {
        form.proleakproof = attributes::condition(option)?;
    }
    let config = attributes::settings(s, None, &common.set)?;
    let cost = common.cost.map(|o| attributes::estimate(o, "COST")).transpose()?;
    let rows = common.rows.map(|o| attributes::estimate(o, "ROWS")).transpose()?;
    if let Some(option) = common.support {
        form.prosupport = attributes::support(s, option)?;
    }
    if let Some(option) = common.parallel {
        form.proparallel = attributes::parallel(option)?;
    }
    let language_name = match given.language {
        Some(option) => attributes::word(option)?,
        None if stmt.sql_body.is_some() => "sql",
        None => return Err(invalid("no language specified")),
    };
    let language = language(s, language_name)?;
    form.prolang = language.oid;
    attributes::check_leakproof(s, form.proleakproof)?;
    let (types, transforms) = transforms(s, given.transform, language.oid)?;
    form.protrftypes = (!types.is_empty()).then_some(types);

    let kind =
        if stmt.is_procedure { ObjectType::ObjectProcedure } else { ObjectType::ObjectFunction };
    let parameters = parameters::interpret(s, &stmt.parameters, language.oid, kind, text)?;
    result(s, stmt, parameters.result, &mut form)?;
    let items = match given.body.map(|o| &o.arg) {
        None => None,
        Some(Some(Node::List(items))) => Some(&items[..]),
        Some(_) => return Err(SqlError::internal("AS has no list")),
    };
    let written = Written {
        language: (language.oid, language_name),
        function: &form.proname,
        items,
        unquoted: stmt.sql_body.as_ref(),
        text,
    };
    let body = body::interpret(s, &written, &parameters)?;
    form.prosrc = body.source;
    form.probin = body.library;
    let is_native = matches!(language.oid, INTERNALLANGUAGE_ID | CLANGUAGE_ID);
    form.procost = cost.unwrap_or(if is_native { COST_OF_NATIVE } else { COST_WITH_BODY });
    form.prorows = match rows {
        Some(_) if !form.proretset => return Err(attributes::rows_without_set()),
        Some(rows) => rows,
        None if form.proretset => ROWS_OF_SET,
        None => 0.0,
    };
    form.proargtypes = Vector(parameters.input);
    form.proallargtypes = parameters.all;
    form.proargmodes = parameters.modes;
    form.proargnames = parameters.names;
    let new = NewFunction {
        form,
        replace: stmt.replace,
        validator: language.lanvalidator,
        body: body.statements,
        defaults: parameters.defaults,
        transforms,
        config,
    };
    procedure::define(s, new)
}

fn kind(stmt: &CreateFunctionStmt, given: &Attributes<'_>) -> SqlResult<u8> {
    if stmt.is_procedure {
        return Ok(pg_proc::PROKIND_PROCEDURE);
    }
    let window = given.window.map(attributes::condition).transpose()?.unwrap_or(false);
    Ok(if window { pg_proc::PROKIND_WINDOW } else { pg_proc::PROKIND_FUNCTION })
}

/// Fails when the user cannot make objects in a schema.
fn require_create(s: &mut Session, schema: Oid) -> SqlResult<()> {
    let user = s.user;
    let result = object_check(s, PgNamespace::CATALOG, schema, user, ACL_CREATE)?;
    if result == AclResult::Ok {
        return Ok(());
    }
    let name = get_namespace_name(s, schema)?.unwrap_or_default();
    require(result, ObjectType::ObjectSchema, &name)
}

/// The language, which the user has to be able to use.
fn language(s: &mut Session, name: &str) -> SqlResult<PgLanguage> {
    let Some(row) = s.lookup(CacheId::Langname, &[name.into()])? else {
        let message = format!("language \"{name}\" does not exist");
        let error = SqlError::new(states::UNDEFINED_OBJECT, message);
        let is_known = s.functions().extensions().iter().any(|e| e.name == name);
        let hint = "Use CREATE EXTENSION to load the language into the database.";
        return Err(if is_known { error.hint(hint) } else { error });
    };
    let form = PgLanguage::of(&row)?;
    let user = s.user;
    let allowed = if form.lanpltrusted {
        object_check(s, PgLanguage::CATALOG, form.oid, user, ACL_USAGE)?
    } else if is_superuser(s, user)? {
        AclResult::Ok
    } else {
        AclResult::NoPrivilege
    };
    require(allowed, ObjectType::ObjectLanguage, &form.lanname)?;
    Ok(form)
}

/// The types of `TRANSFORM` and the transforms of the language for them.
fn transforms(
    s: &mut Session,
    option: Option<&DefElem>,
    language: Oid,
) -> SqlResult<(Vec<Oid>, Vec<Oid>)> {
    let Some(option) = option else { return Ok((Vec::new(), Vec::new())) };
    let Some(Node::List(names)) = &option.arg else {
        return Err(SqlError::internal("TRANSFORM has no list of types"));
    };
    let (mut types, mut found) = (Vec::new(), Vec::new());
    for name in names {
        let Node::TypeName(name) = name else {
            return Err(SqlError::internal("a type of TRANSFORM is not one"));
        };
        let of = typename_type_id_and_mod(s, name, None)?.0;
        let element = get_base_element_type(s, of)?;
        let of = if element.is_valid() { element } else { of };
        found.push(transform(s, of, language, false)?);
        types.push(of);
    }
    Ok((types, found))
}

/// The type of the result: that of `RETURNS`, or that of the parameters of output.
fn result(
    s: &mut Session,
    stmt: &CreateFunctionStmt,
    required: Oid,
    form: &mut PgProc,
) -> SqlResult<()> {
    form.prorettype = match &stmt.return_type {
        _ if stmt.is_procedure => {
            if required.is_valid() {
                required
            } else {
                pg_type::VOIDOID
            }
        }
        Some(name) => {
            let of = return_type(s, name, form.prolang)?;
            form.proretset = name.setof;
            if required.is_valid() && of != required {
                let required = format_type_be(s, required)?;
                return Err(invalid(format!(
                    "function result type must be {required} because of OUT parameters"
                )));
            }
            of
        }
        None if required.is_valid() => required,
        None => return Err(invalid("function result type must be specified")),
    };
    Ok(())
}

/// The type of `RETURNS`. The function that reads the values of a type comes before the type: a name nobody has yet is
/// declared as one, for the languages those functions can be in.
fn return_type(s: &mut Session, name: &TypeName, language: Oid) -> SqlResult<Oid> {
    let can_declare = !name.pct_type
        && name.array_bounds.is_empty()
        && name.typmods.is_empty()
        && matches!(language, INTERNALLANGUAGE_ID | CLANGUAGE_ID);
    let written = type_text(name);
    let of = match lookup_type_name(s, name, true, false, None)? {
        Some((form, _)) => {
            if !form.typisdefined {
                if language == SQLLANGUAGE_ID {
                    let message = format!("SQL function cannot return shell type {written}");
                    return Err(invalid(message));
                }
                let message = format!("return type {written} is only a shell");
                let mut notice = SqlError::notice(message);
                notice.code = states::WRONG_OBJECT_TYPE;
                s.notice(notice);
            }
            form.oid
        }
        None if !can_declare => {
            let message = format!("type \"{written}\" does not exist");
            return Err(SqlError::new(states::UNDEFINED_OBJECT, message));
        }
        None => {
            let mut notice = SqlError::notice(format!("type \"{written}\" is not yet defined"));
            notice.code = states::UNDEFINED_OBJECT;
            s.notice(notice.detail("Creating a shell type definition."));
            let name = qualified_name(s, &name.names)?;
            let schema = creation_namespace(s, name.schema.as_deref())?;
            require_create(s, schema)?;
            let declare = s.slot::<Links>().shell_type;
            let owner = s.user;
            let of = declare(s, &name.name, schema, owner)?;
            increment(s)?;
            of
        }
    };
    require_type(s, of)?;
    Ok(of)
}

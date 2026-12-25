//! Translated from src/backend/utils/fmgr/fmgr.c of the reference (see NOTICE): how a function of the catalogs reaches its
//! language, as its owner and with its own variables when it says so.

use std::any::Any;
use std::rc::Rc;

use teseladb_rel_catalog::acl;
use teseladb_rel_core::fmgr::{self, FnState};
use teseladb_rel_core::ids::{pg_language, pg_proc};
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::hooks::Settings;
use teseladb_rel_nodes::{ACL_EXECUTE, ACL_USAGE, ObjectType};

use crate::language::Language;
use crate::sql_fn::SqlLanguage;

/// What a `DO` gives to the handler of its language, as the context of the call.
#[derive(Debug)]
pub struct InlineCodeBlock {
    /// The text.
    pub text: String,
}

/// [`Languages`](teseladb_rel_nodes::hooks::Languages): calls a function that is not only one of Rust.
pub fn call(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    s.check_stack()?;
    let row = s.need(CacheId::Procoid, &[call.info.oid.into()])?;
    let owner =
        if row.bool(pg_proc::PROSECDEF)? { Some(row.oid(pg_proc::PROOWNER)?) } else { None };
    let mut run = |s: &mut Session| match row.get(pg_proc::PROCONFIG) {
        None => call_language(s, &row, call),
        Some(settings) => {
            // When it fails, the transaction that is undone puts back the variables.
            let hooks = *s.slot::<Settings>();
            let level = (hooks.enter)(s, settings)?;
            let result = call_language(s, &row, call)?;
            (hooks.leave)(s, level)?;
            Ok(result)
        }
    };
    match owner {
        None => run(s),
        Some(owner) => {
            let add = SecurityContext { local_user: true, ..SecurityContext::default() };
            as_user(s, owner, add, run)
        }
    }
}

fn call_language(s: &mut Session, row: &Row, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let source = row.str(pg_proc::PROSRC)?;
    let function = match row.oid(pg_proc::PROLANG)? {
        pg_language::SQLLANGUAGE_ID => return SqlLanguage.call(s, call),
        pg_language::INTERNALLANGUAGE_ID => s.functions().get(source).ok_or_else(|| {
            let message = format!("internal function \"{source}\" is not in internal lookup table");
            SqlError::new(states::UNDEFINED_FUNCTION, message)
        })?,
        pg_language::CLANGUAGE_ID => {
            let library = row.str(pg_proc::PROBIN)?;
            s.functions()
                .in_library(library, source)
                .flatten()
                .ok_or_else(|| fmgr::missing(call.info))?
        }
        language => {
            let language = s.need(CacheId::Langoid, &[language.into()])?;
            handler(s, language.oid(pg_language::LANPLCALLFOID)?)?
        }
    };
    function(s, call)
}

/// The function that a language gives to call its functions.
fn handler(s: &mut Session, oid: Oid) -> SqlResult<PgFn> {
    let info = s.function(oid)?;
    info.function.ok_or_else(|| fmgr::missing(&info))
}

/// Runs the text of a `DO` with the function a language has for it.
pub fn call_inline(s: &mut Session, oid: Oid, text: String) -> SqlResult<()> {
    let info = s.function(oid)?;
    let function = info.function.ok_or_else(|| fmgr::missing(&info))?;
    let context: Rc<dyn Any> = Rc::new(InlineCodeBlock { text });
    let mut state = FnState { context: Some(context), ..FnState::default() };
    // The argument is of the type `internal`, which has no values here.
    let mut call =
        FnCall { args: &[None], collation: Oid::INVALID, info: &info, state: &mut state };
    function(s, &mut call).map(|_| ())
}

/// `CheckFunctionValidatorAccess`: whether the user can have a function checked by its language. Gives the function.
fn check_access(s: &mut Session, call: &FnCall<'_>) -> SqlResult<Oid> {
    let function = call.arg_oid(0)?;
    let validator = call.info.oid;
    let Some(row) = s.lookup(CacheId::Procoid, &[function.into()])? else {
        let message = format!("function with OID {function} does not exist");
        return Err(SqlError::new(states::UNDEFINED_FUNCTION, message));
    };
    let of = row.oid(pg_proc::PROLANG)?;
    let language = s.need(CacheId::Langoid, &[of.into()])?;
    let expected = language.oid(pg_language::LANVALIDATOR)?;
    if expected != validator {
        let message = format!(
            "language validation function {validator} called for language {of} instead of {expected}"
        );
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    let user = s.user;
    let languages = pg_language::LANGUAGE_RELATION_ID;
    let allowed = acl::object_check(s, languages, of, user, ACL_USAGE)?;
    acl::require(allowed, ObjectType::ObjectLanguage, language.str(pg_language::LANNAME)?)?;
    let functions = pg_proc::PROCEDURE_RELATION_ID;
    let allowed = acl::object_check(s, functions, function, user, ACL_EXECUTE)?;
    acl::require(allowed, ObjectType::ObjectFunction, row.str(pg_proc::PRONAME)?)?;
    Ok(function)
}

/// Has a language check a function the user can use.
pub fn validate(
    s: &mut Session,
    call: &FnCall<'_>,
    language: &dyn Language,
) -> SqlResult<Option<Datum>> {
    let function = check_access(s, call)?;
    language.validate(s, function).map(|()| None)
}

fn validate_internal(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let function = check_access(s, call)?;
    let row = s.need(CacheId::Procoid, &[function.into()])?;
    let source = row.str(pg_proc::PROSRC)?;
    if s.functions().get(source).is_none() {
        let message = format!("there is no built-in function named \"{source}\"");
        return Err(SqlError::new(states::UNDEFINED_FUNCTION, message));
    }
    Ok(None)
}

/// The folder of the libraries of the server, in the name of a file.
const LIBRARIES: &str = "$libdir";

/// The name that the error of a file that is not there shows: one right inside of the folder of the libraries goes
/// without the folder, and a path can start with no other macro.
fn shown_file(file: &str) -> SqlResult<&str> {
    let Some((folder, name)) = file.split_once('/') else { return Ok(file) };
    if folder == LIBRARIES {
        return Ok(if name.contains('/') { file } else { name });
    }
    if folder.starts_with('$') {
        let message = format!("invalid macro name in path: {file}");
        return Err(SqlError::new(states::INVALID_NAME, message));
    }
    Ok(file)
}

fn validate_c(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let function = check_access(s, call)?;
    let row = s.need(CacheId::Procoid, &[function.into()])?;
    let (file, source) = (row.str(pg_proc::PROBIN)?, row.str(pg_proc::PROSRC)?);
    let (state, message) = match s.functions().in_library(file, source) {
        Some(Some(_)) => {
            return s.load_library(file).map(|_| None);
        }
        Some(None) => (
            states::UNDEFINED_FUNCTION,
            format!("could not find function \"{source}\" in file \"{file}\""),
        ),
        None => (
            states::UNDEFINED_FILE,
            format!("could not access file \"{}\": No such file or directory", shown_file(file)?),
        ),
    };
    Err(SqlError::new(state, message))
}

/// The functions of the initial catalogs that check others.
pub const VALIDATORS: &[(&str, PgFn)] = &[
    ("fmgr_internal_validator", validate_internal),
    ("fmgr_c_validator", validate_c),
    ("fmgr_sql_validator", |s, call| validate(s, call, &SqlLanguage)),
];

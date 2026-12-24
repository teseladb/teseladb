//! `CREATE CAST`: a conversion between two types.

use teseladb_rel_catalog::acl::{is_superuser, owner_check};
use teseladb_rel_catalog::dependency::{
    DependencyType, record_on_current_extension, record_unique,
};
use teseladb_rel_catalog::forms::{Form, PgCast, PgProc, PgType};
use teseladb_rel_catalog::lsyscache::{format_type_be, get_element_type};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::typcache::{
    COERCION_CODE_ASSIGNMENT, COERCION_CODE_EXPLICIT, COERCION_CODE_IMPLICIT,
    COERCION_METHOD_BINARY, COERCION_METHOD_FUNCTION, COERCION_METHOD_INOUT, coercible_cast,
};
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::{CacheId, Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::{CoercionContext, CreateCastStmt, ObjectType, ObjectWithArgs, TypeName};
use teseladb_rel_parse::analyze::func::lookup_function_with_args;
use teseladb_rel_parse::analyze::type_name::typename_type_id_and_mod;
use teseladb_rel_parse::type_text;

use super::{invalid_object, require_type};

/// The functions a conversion needs.
#[derive(Default)]
struct Through {
    function: Oid,
    /// The conversions without a function that take a value to the function and its result to the type.
    casts: [Oid; 2],
    arguments: usize,
}

fn type_of(s: &mut Session, name: Option<&TypeName>) -> SqlResult<(PgType, String)> {
    let name = name.ok_or_else(|| SqlError::internal("a conversion lacks a type"))?;
    let oid = typename_type_id_and_mod(s, name, None)?.0;
    Ok((PgType::of(&*s.need(CacheId::Typeoid, &[oid.into()])?)?, type_text(name)))
}

/// Makes a conversion.
pub fn create(s: &mut Session, stmt: &CreateCastStmt) -> SqlResult<ObjectAddress> {
    let (source, source_name) = type_of(s, stmt.sourcetype.as_deref())?;
    let (target, target_name) = type_of(s, stmt.targettype.as_deref())?;
    for (of, name, which) in [(&source, &source_name, "source"), (&target, &target_name, "target")]
    {
        if of.typtype == pg_type::TYPTYPE_PSEUDO {
            let message = format!("{which} data type {name} is a pseudo-type");
            return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
        }
    }
    let user = s.user;
    if !owner_check(s, PgType::CATALOG, source.oid, user)?
        && !owner_check(s, PgType::CATALOG, target.oid, user)?
    {
        let (one, other) = (format_type_be(s, source.oid)?, format_type_be(s, target.oid)?);
        let message = format!("must be owner of type {one} or type {other}");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    require_type(s, source.oid)?;
    require_type(s, target.oid)?;
    let is_domain = |of: &PgType| of.typtype == pg_type::TYPTYPE_DOMAIN;
    let ignored =
        if is_domain(&source) { Some("source") } else { is_domain(&target).then_some("target") };
    if let Some(which) = ignored {
        let message = format!("cast will be ignored because the {which} data type is a domain");
        s.notice(SqlError::message(Severity::Warning, states::WRONG_OBJECT_TYPE, message));
    }
    let (method, through) = match &stmt.func {
        Some(name) => (COERCION_METHOD_FUNCTION, function(s, name, source.oid, target.oid)?),
        None if stmt.inout => (COERCION_METHOD_INOUT, Through::default()),
        None => {
            check_binary(s, &source, &target)?;
            (COERCION_METHOD_BINARY, Through::default())
        }
    };
    // A function with more arguments than the value makes it of the length of the type.
    if source.oid == target.oid && through.arguments < 2 {
        return Err(invalid_object("source data type and target data type are the same"));
    }
    let context = match stmt.context {
        CoercionContext::CoercionImplicit => COERCION_CODE_IMPLICIT,
        CoercionContext::CoercionAssignment => COERCION_CODE_ASSIGNMENT,
        CoercionContext::CoercionExplicit => COERCION_CODE_EXPLICIT,
        other => {
            let message = format!("unrecognized CoercionContext: {}", other as i32);
            return Err(SqlError::internal(message));
        }
    };
    let new = NewCast {
        source: source.oid,
        target: target.oid,
        function: through.function,
        casts: through.casts,
        context,
        method,
    };
    store(s, &new, DependencyType::Normal)
}

fn function(
    s: &mut Session,
    name: &ObjectWithArgs,
    source: Oid,
    target: Oid,
) -> SqlResult<Through> {
    let function = lookup_function_with_args(s, ObjectType::ObjectFunction, name, false)?;
    let form = PgProc::of(&*s.need(CacheId::Procoid, &[function.into()])?)?;
    let arguments = &form.proargtypes.0;
    if !(1..=3).contains(&arguments.len()) {
        return Err(invalid_object("cast function must take one to three arguments"));
    }
    let Some(into) = coercible_cast(s, source, arguments[0])? else {
        return Err(invalid_object(
            "argument of cast function must match or be binary-coercible from source data type",
        ));
    };
    if arguments.get(1).is_some_and(|of| *of != pg_type::INT4OID) {
        return Err(invalid_object("second argument of cast function must be type integer"));
    }
    if arguments.get(2).is_some_and(|of| *of != pg_type::BOOLOID) {
        return Err(invalid_object("third argument of cast function must be type boolean"));
    }
    let Some(out) = coercible_cast(s, form.prorettype, target)? else {
        return Err(invalid_object(
            "return data type of cast function must match or be binary-coercible to target data type",
        ));
    };
    if form.prokind != pg_proc::PROKIND_FUNCTION {
        return Err(invalid_object("cast function must be a normal function"));
    }
    if form.proretset {
        return Err(invalid_object("cast function must not return a set"));
    }
    Ok(Through { function, casts: [into, out], arguments: arguments.len() })
}

/// Two types whose values can be taken one for the other have to be alike.
fn check_binary(s: &mut Session, source: &PgType, target: &PgType) -> SqlResult<()> {
    let user = s.user;
    if !is_superuser(s, user)? {
        let message = "must be superuser to create a cast WITHOUT FUNCTION";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    let shape = |of: &PgType| (of.typlen, of.typbyval, of.typalign);
    if shape(source) != shape(target) {
        return Err(invalid_object("source and target data types are not physically compatible"));
    }
    let either = |kinds: &[u8]| kinds.contains(&source.typtype) || kinds.contains(&target.typtype);
    let is_array =
        get_element_type(s, source.oid)?.is_valid() || get_element_type(s, target.oid)?.is_valid();
    let what = if either(&[pg_type::TYPTYPE_COMPOSITE]) {
        "composite"
    } else if is_array {
        "array"
    } else if either(&[pg_type::TYPTYPE_RANGE, pg_type::TYPTYPE_MULTIRANGE]) {
        "range"
    } else if either(&[pg_type::TYPTYPE_ENUM]) {
        "enum"
    } else if either(&[pg_type::TYPTYPE_DOMAIN]) {
        return Err(invalid_object("domain data types must not be marked binary-compatible"));
    } else {
        return Ok(());
    };
    Err(invalid_object(format!("{what} data types are not binary-compatible")))
}

/// A conversion that has been checked.
#[derive(Clone, Copy, Debug)]
pub struct NewCast {
    /// The type of the value.
    pub source: Oid,
    /// The type it becomes.
    pub target: Oid,
    /// The function; 0 for none.
    pub function: Oid,
    /// The conversions the function needs for its argument and for its result; 0 for none.
    pub casts: [Oid; 2],
    /// `castcontext`.
    pub context: u8,
    /// `castmethod`.
    pub method: u8,
}

/// Keeps a conversion, which depends in a way on what it uses: `CastCreate`.
pub fn store(s: &mut Session, new: &NewCast, how: DependencyType) -> SqlResult<ObjectAddress> {
    let keys = [new.source.into(), new.target.into()];
    if s.lookup(CacheId::Castsourcetarget, &keys)?.is_some() {
        let (one, other) = (format_type_be(s, new.source)?, format_type_be(s, new.target)?);
        let message = format!("cast from type {one} to type {other} already exists");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, message));
    }
    let catalog = s.catalog();
    let form = PgCast {
        oid: catalog.new_oid(s, PgCast::CATALOG)?,
        castsource: new.source,
        casttarget: new.target,
        castfunc: new.function,
        castcontext: new.context,
        castmethod: new.method,
    };
    catalog.insert(s, PgCast::CATALOG, form.row())?;
    let itself = ObjectAddress::new(PgCast::CATALOG, form.oid);
    let mut needs = vec![
        ObjectAddress::new(PgType::CATALOG, new.source),
        ObjectAddress::new(PgType::CATALOG, new.target),
    ];
    if new.function.is_valid() {
        needs.push(ObjectAddress::new(PgProc::CATALOG, new.function));
    }
    let casts = new.casts.iter().filter(|of| of.is_valid());
    needs.extend(casts.map(|of| ObjectAddress::new(PgCast::CATALOG, *of)));
    record_unique(s, itself, needs, how)?;
    record_on_current_extension(s, itself, false)?;
    Ok(itself)
}

//! Translated from commands/aggregatecmds.c and catalog/pg_aggregate.c of the reference (see NOTICE): the aggregates.

mod create;
#[cfg(test)]
mod tests;

use teseladb_rel_catalog::acl::is_superuser;
use teseladb_rel_catalog::coercion::is_polymorphic;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_type_input_info, get_typtype};
use teseladb_rel_catalog::namespace::{creation_namespace, qualified_name};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_aggregate::{
    AGGKIND_HYPOTHETICAL, AGGKIND_NORMAL, AGGKIND_ORDERED_SET, AGGMODIFY_READ_ONLY,
    AGGMODIFY_READ_WRITE, AGGMODIFY_SHAREABLE,
};
use teseladb_rel_core::ids::pg_proc::{
    PROPARALLEL_RESTRICTED, PROPARALLEL_SAFE, PROPARALLEL_UNSAFE,
};
use teseladb_rel_core::ids::pg_type::{INTERNALOID, TYPTYPE_PSEUDO};
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::function_ddl::{Parameters, interpret_parameters};
use teseladb_rel_nodes::{DefElem, DefineStmt, Node, ObjectType, TypeName};
use teseladb_rel_parse::analyze::type_name::typename_type_id_and_mod;

use crate::define;
use crate::schema::can_create_in;

fn invalid(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_FUNCTION_DEFINITION, text.into())
}

fn superuser(s: &mut Session) -> SqlResult<bool> {
    let user = s.user;
    is_superuser(s, user)
}

/// The names of one of the two ways of an aggregate: the usual, and that of a window that moves.
#[derive(Default)]
struct Way {
    transition: Vec<Node>,
    last: Vec<Node>,
    last_extra: bool,
    last_modify: Option<u8>,
    state: Option<TypeName>,
    space: i32,
    initial: Option<String>,
}

/// The names of what an aggregate is made of.
#[derive(Default)]
struct Written {
    plain: Way,
    moving: Way,
    inverse: Vec<Node>,
    combine: Vec<Node>,
    serial: Vec<Node>,
    deserial: Vec<Node>,
    sort_operator: Vec<Node>,
    support: Vec<Node>,
    base: Option<TypeName>,
    parallel: Option<String>,
}

fn modify(s: &mut Session, option: &DefElem) -> SqlResult<Option<u8>> {
    Ok(Some(match &*define::string(s, option)? {
        "read_only" => AGGMODIFY_READ_ONLY,
        "shareable" => AGGMODIFY_SHAREABLE,
        "read_write" => AGGMODIFY_READ_WRITE,
        _ => {
            let name = define::name(option);
            let text = format!("parameter \"{name}\" must be READ_ONLY, SHAREABLE, or READ_WRITE");
            return Err(SqlError::new(states::SYNTAX_ERROR, text));
        }
    }))
}

fn read(s: &mut Session, options: &[Node], kind: &mut u8) -> SqlResult<Written> {
    let mut w = Written::default();
    for option in define::options(options)? {
        match define::name(option) {
            "sfunc" | "sfunc1" => w.plain.transition = define::qualified_name(option)?,
            "finalfunc" => w.plain.last = define::qualified_name(option)?,
            "combinefunc" => w.combine = define::qualified_name(option)?,
            "serialfunc" => w.serial = define::qualified_name(option)?,
            "deserialfunc" => w.deserial = define::qualified_name(option)?,
            "msfunc" => w.moving.transition = define::qualified_name(option)?,
            "minvfunc" => w.inverse = define::qualified_name(option)?,
            "mfinalfunc" => w.moving.last = define::qualified_name(option)?,
            "finalfunc_extra" => w.plain.last_extra = define::boolean(s, option)?,
            "mfinalfunc_extra" => w.moving.last_extra = define::boolean(s, option)?,
            "finalfunc_modify" => w.plain.last_modify = modify(s, option)?,
            "mfinalfunc_modify" => w.moving.last_modify = modify(s, option)?,
            "sortop" => w.sort_operator = define::qualified_name(option)?,
            "support" => w.support = define::qualified_name(option)?,
            "basetype" => w.base = Some(define::type_name(option)?),
            "hypothetical" => {
                if define::boolean(s, option)? {
                    if *kind == AGGKIND_NORMAL {
                        return Err(invalid("only ordered-set aggregates can be hypothetical"));
                    }
                    *kind = AGGKIND_HYPOTHETICAL;
                }
            }
            "stype" | "stype1" => w.plain.state = Some(define::type_name(option)?),
            "sspace" => w.plain.space = define::int32(option)?,
            "mstype" => w.moving.state = Some(define::type_name(option)?),
            "msspace" => w.moving.space = define::int32(option)?,
            "initcond" | "initcond1" => w.plain.initial = Some(define::string(s, option)?),
            "minitcond" => w.moving.initial = Some(define::string(s, option)?),
            "parallel" => w.parallel = Some(define::string(s, option)?),
            other => {
                let text = format!("aggregate attribute \"{other}\" not recognized");
                s.notice(SqlError::message(Severity::Warning, states::SYNTAX_ERROR, text));
            }
        }
    }
    Ok(w)
}

/// What cannot be missing, and what is only said with something else.
fn check_written(w: &Written) -> SqlResult<()> {
    if w.plain.state.is_none() {
        return Err(invalid("aggregate stype must be specified"));
    }
    if w.plain.transition.is_empty() {
        return Err(invalid("aggregate sfunc must be specified"));
    }
    if w.moving.state.is_some() {
        for (name, missing) in
            [("msfunc", w.moving.transition.is_empty()), ("minvfunc", w.inverse.is_empty())]
        {
            if missing {
                let text = format!("aggregate {name} must be specified when mstype is specified");
                return Err(invalid(text));
            }
        }
        return Ok(());
    }
    let given = [
        ("msfunc", !w.moving.transition.is_empty()),
        ("minvfunc", !w.inverse.is_empty()),
        ("mfinalfunc", !w.moving.last.is_empty()),
        ("msspace", w.moving.space != 0),
        ("minitcond", w.moving.initial.is_some()),
    ];
    match given.iter().find(|(_, given)| *given) {
        Some((name, _)) => {
            Err(invalid(format!("aggregate {name} must not be specified without mstype")))
        }
        None => Ok(()),
    }
}

/// The type of the state, which can be `internal` when a superuser says so.
fn state_type(s: &mut Session, name: &TypeName) -> SqlResult<Oid> {
    let found = typename_type_id_and_mod(s, name, None)?.0;
    if get_typtype(s, found)? == TYPTYPE_PSEUDO
        && !is_polymorphic(found)
        && !(found == INTERNALOID && superuser(s)?)
    {
        let name = format_type_be(s, found)?;
        return Err(invalid(format!("aggregate transition data type cannot be {name}")));
    }
    Ok(found)
}

/// Fails for an initial value that its type does not read. Of a polymorphic one it is not known.
fn check_initial(s: &mut Session, state: Oid, initial: Option<&str>) -> SqlResult<()> {
    let Some(text) = initial else { return Ok(()) };
    if state.is_valid() && get_typtype(s, state)? == TYPTYPE_PSEUDO {
        return Ok(());
    }
    let (input, parameter) = get_type_input_info(s, state)?;
    let args = [Some(Datum::from(text)), Some(parameter.into()), Some((-1i32).into())];
    s.call(input, Oid::INVALID, &args).map(|_| ())
}

/// The parameters of the old way to say an aggregate, which takes at most one.
fn old_parameters(s: &mut Session, base: Option<&TypeName>) -> SqlResult<Parameters> {
    let base = base.ok_or_else(|| invalid("aggregate input type must be specified"))?;
    let input = if define::type_text(s, base).eq_ignore_ascii_case("ANY") {
        Vec::new()
    } else {
        vec![typename_type_id_and_mod(s, base, None)?.0]
    };
    Ok(Parameters { input, ..Parameters::default() })
}

/// `CREATE AGGREGATE`.
pub fn define_aggregate(
    s: &mut Session,
    stmt: &DefineStmt,
    text: &str,
) -> SqlResult<ObjectAddress> {
    let place = qualified_name(s, &stmt.defnames)?;
    let schema = creation_namespace(s, place.schema.as_deref())?;
    can_create_in(s, schema)?;
    let (mut kind, mut direct, mut list) = (AGGKIND_NORMAL, 0, &[][..]);
    if !stmt.oldstyle {
        let [arguments, Node::Integer(number)] = &stmt.args[..] else {
            return Err(SqlError::internal("the arguments of an aggregate are not a pair"));
        };
        // The one that counts the rows, written `(*)`, has no list.
        if let Node::List(arguments) = arguments {
            list = arguments;
        }
        if *number >= 0 {
            (kind, direct) = (AGGKIND_ORDERED_SET, *number as usize);
        }
    }
    let w = read(s, &stmt.definition, &mut kind)?;
    check_written(&w)?;
    let parameters = if stmt.oldstyle {
        old_parameters(s, w.base.as_ref())?
    } else {
        if w.base.is_some() {
            let text = "basetype is redundant with aggregate input type specification";
            return Err(invalid(text));
        }
        interpret_parameters(s, list, Oid::INVALID, ObjectType::ObjectAggregate, text)?
    };
    let mut state = Oid::INVALID;
    if let Some(name) = &w.plain.state {
        state = state_type(s, name)?;
    }
    match (w.serial.is_empty(), w.deserial.is_empty()) {
        (true, true) => {}
        (false, false) if state == INTERNALOID => {}
        (false, false) => {
            return Err(invalid(
                "serialization functions may be specified only when the aggregate transition data type is internal",
            ));
        }
        _ => {
            return Err(invalid(
                "must specify both or neither of serialization and deserialization functions",
            ));
        }
    }
    let mut moving_state = Oid::INVALID;
    if let Some(name) = &w.moving.state {
        moving_state = state_type(s, name)?;
    }
    check_initial(s, state, w.plain.initial.as_deref())?;
    check_initial(s, moving_state, w.moving.initial.as_deref())?;
    let parallel = match w.parallel.as_deref() {
        Some("safe") => PROPARALLEL_SAFE,
        Some("restricted") => PROPARALLEL_RESTRICTED,
        None | Some("unsafe") => PROPARALLEL_UNSAFE,
        Some(_) => {
            let text = "parameter \"parallel\" must be SAFE, RESTRICTED, or UNSAFE";
            return Err(SqlError::new(states::SYNTAX_ERROR, text));
        }
    };
    let new = create::NewAggregate {
        name: place.name,
        schema,
        replace: stmt.replace,
        kind,
        direct,
        parameters,
        written: w,
        state,
        moving_state,
        parallel,
    };
    create::create_aggregate(s, new)
}

//! The row of a function in `pg_proc` and all that goes with it: `ProcedureCreate`. The functions, the procedures and the
//! aggregates are made here.

use teseladb_rel_catalog::acl::{self, AclResult, owner_check, record_new, user_default};
use teseladb_rel_catalog::coercion::{
    check_valid_internal_signature, check_valid_polymorphic_signature,
};
use teseladb_rel_catalog::dependency::{
    DependencyType, delete_records, record_on_current_extension, record_owner, record_unique,
    references_of,
};
use teseladb_rel_catalog::describe::regtypes::{FUNC_MAX_ARGS, format_procedure};
use teseladb_rel_catalog::forms::{
    Form, PgLanguage, PgNamespace, PgProc, PgTransform, PgType, Vector,
};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_catalog::lsyscache::get_element_type;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::lock_object;
use teseladb_rel_core::ids::pg_language::SQLLANGUAGE_ID;
use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::result_type::{input_names, output_columns};
use teseladb_rel_core::{
    CacheId, Datum, Oid, Row, Session, SqlError, SqlResult, TupleDesc, states,
};
use teseladb_rel_nodes::hooks::Settings;
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{Node, ObjectType, from_text, to_text};

use super::{invalid, tell_temporary};
use crate::partition::check_usage_of_types;

/// What a function is made with.
#[derive(Clone, Debug, Default)]
pub struct NewFunction {
    /// Its row. The columns `oid`, `pronargs`, `pronargdefaults`, `proargdefaults`, `provariadic`, `prosqlbody`,
    /// `proconfig` and `proacl` come from the rest.
    pub form: PgProc,
    /// Whether it replaces the one with the same name and arguments.
    pub replace: bool,
    /// The function its language checks it with; 0 for none.
    pub validator: Oid,
    /// The body, analysed, of a function whose body has no quotes.
    pub body: Option<Node>,
    /// The default values of its last arguments.
    pub defaults: Vec<Node>,
    /// The transforms it needs.
    pub transforms: Vec<Oid>,
    /// The variables it runs with (`proconfig`).
    pub config: Option<Datum>,
}

/// The function of a schema with a name and the types of its arguments.
pub(super) fn existing(
    s: &mut Session,
    name: &str,
    arguments: &[Oid],
    schema: Oid,
) -> SqlResult<Option<PgProc>> {
    let key = PgProc { proargtypes: Vector(arguments.to_vec()), ..PgProc::default() }.row();
    let arguments = key.need(pg_proc::PROARGTYPES)?.clone();
    let row = s.lookup(CacheId::Procnameargsnsp, &[name.into(), arguments, schema.into()])?;
    row.map(|r| PgProc::of(&r)).transpose()
}

/// Makes a function, or changes the one there is.
pub fn define(s: &mut Session, new: NewFunction) -> SqlResult<ObjectAddress> {
    let NewFunction { mut form, replace, validator, body, defaults, transforms, config } = new;
    if form.proargtypes.0.len() > FUNC_MAX_ARGS {
        let message = format!("functions cannot have more than {FUNC_MAX_ARGS} arguments");
        return Err(SqlError::new(states::TOO_MANY_ARGUMENTS, message));
    }
    check_results(s, &form)?;
    form.provariadic = variadic(s, &form)?;
    form.pronargs = form.proargtypes.0.len() as i16;
    form.pronargdefaults = defaults.len() as i16;
    let defaults = (!defaults.is_empty()).then_some(Node::List(defaults));
    form.proargdefaults = defaults.as_ref().map(to_text);
    form.prosqlbody = body.as_ref().map(to_text);
    form.proacl = None;

    let old = existing(s, &form.proname, &form.proargtypes.0, form.pronamespace)?;
    let is_update = old.is_some();
    let owner = form.proowner;
    let mut privileges = None;
    match &old {
        Some(old) => {
            check_replace(s, old, &form, replace, defaults.as_ref())?;
            form.oid = old.oid;
            form.proowner = old.proowner;
            form.proacl.clone_from(&old.proacl);
        }
        None => {
            let kind = ObjectType::ObjectFunction;
            privileges = user_default(s, kind, owner, form.pronamespace)?;
            form.proacl = privileges.as_ref().map(acl::Acl::to_datum).transpose()?;
            form.oid = s.catalog().new_oid(s, PgProc::CATALOG)?;
        }
    }
    let row = form.row().with(pg_proc::PROCONFIG, config);
    let (catalog, row) = (s.catalog(), &row);
    match is_update {
        true => catalog.update(s, PgProc::CATALOG, row.clone())?,
        false => catalog.insert(s, PgProc::CATALOG, row.clone())?,
    }
    let itself = ObjectAddress::new(PgProc::CATALOG, form.oid);
    if is_update {
        delete_records(s, PgProc::CATALOG, form.oid, true)?;
    }
    let mut needs = objects(&form, &transforms);
    let sql = body.filter(|_| form.prolang == SQLLANGUAGE_ID);
    for tree in [sql, defaults].iter().flatten() {
        check_usage_of_types(s, tree, &[])?;
        needs.extend(references_of(s, tree, &[])?);
    }
    tell_temporary(s, &form.proname, form.pronamespace, &needs)?;
    record_unique(s, itself, needs, DependencyType::Normal)?;
    if !is_update {
        record_owner(s, PgProc::CATALOG, form.oid, owner)?;
        record_new(s, itself, owner, privileges.as_ref())?;
    }
    record_on_current_extension(s, itself, is_update)?;
    if validator.is_valid() {
        validate(s, validator, form.oid, row)?;
    }
    Ok(itself)
}

/// Has its language look at a function, with the variables it will run with.
fn validate(s: &mut Session, validator: Oid, function: Oid, row: &Row) -> SqlResult<()> {
    increment(s)?;
    let config = row.get(pg_proc::PROCONFIG).filter(|_| s.guc.on("check_function_bodies", true));
    let hooks = *s.slot::<Settings>();
    let level = config.map(|c| (hooks.enter)(s, c)).transpose()?;
    s.call(validator, Oid::INVALID, &[Some(function.into())])?;
    level.map_or(Ok(()), |level| (hooks.leave)(s, level))
}

/// A function gives a polymorphic type, or an `internal`, only from arguments that say which.
fn check_results(s: &mut Session, form: &PgProc) -> SqlResult<()> {
    let mut results = vec![form.prorettype];
    if let (Some(all), Some(modes)) = (&form.proallargtypes, &form.proargmodes) {
        let only_input = [pg_proc::PROARGMODE_IN, pg_proc::PROARGMODE_VARIADIC];
        let outputs = all.iter().zip(modes).filter(|(_, mode)| !only_input.contains(mode));
        results.extend(outputs.map(|(of, _)| *of));
    }
    let inputs = &form.proargtypes.0;
    for of in results {
        if let Some(detail) = check_valid_polymorphic_signature(s, of, inputs)? {
            return Err(invalid("cannot determine result data type").detail(detail));
        }
        if let Some(detail) = check_valid_internal_signature(of, inputs) {
            return Err(invalid("unsafe use of pseudo-type \"internal\"").detail(detail));
        }
    }
    Ok(())
}

/// The type of the elements of the `VARIADIC` argument; 0 without one.
fn variadic(s: &mut Session, form: &PgProc) -> SqlResult<Oid> {
    let Some(modes) = &form.proargmodes else { return Ok(Oid::INVALID) };
    let all = form.proallargtypes.as_ref().unwrap_or(&form.proargtypes.0);
    if modes.len() != all.len() {
        return Err(SqlError::internal("parameterModes is not a 1-D char array"));
    }
    let mut found = Oid::INVALID;
    for (of, mode) in all.iter().zip(modes) {
        let after = match *mode {
            pg_proc::PROARGMODE_IN | pg_proc::PROARGMODE_INOUT | pg_proc::PROARGMODE_VARIADIC => {
                true
            }
            pg_proc::PROARGMODE_OUT => form.prokind == pg_proc::PROKIND_PROCEDURE,
            pg_proc::PROARGMODE_TABLE => false,
            other => {
                let message = format!("invalid parameter mode '{}'", char::from(other));
                return Err(SqlError::internal(message));
            }
        };
        if after && found.is_valid() {
            return Err(SqlError::internal("variadic parameter must be last"));
        }
        if *mode != pg_proc::PROARGMODE_VARIADIC {
            continue;
        }
        found = match *of {
            pg_type::ANYOID => pg_type::ANYOID,
            pg_type::ANYARRAYOID => pg_type::ANYELEMENTOID,
            pg_type::ANYCOMPATIBLEARRAYOID => pg_type::ANYCOMPATIBLEOID,
            of => get_element_type(s, of)?,
        };
        if !found.is_valid() {
            return Err(SqlError::internal("variadic parameter is not an array"));
        }
    }
    Ok(found)
}

/// What a function needs, but for what is in its trees.
fn objects(form: &PgProc, transforms: &[Oid]) -> Vec<ObjectAddress> {
    let mut found = vec![
        ObjectAddress::new(PgNamespace::CATALOG, form.pronamespace),
        ObjectAddress::new(PgLanguage::CATALOG, form.prolang),
        ObjectAddress::new(PgType::CATALOG, form.prorettype),
    ];
    let arguments = form.proallargtypes.as_ref().unwrap_or(&form.proargtypes.0);
    found.extend(arguments.iter().map(|of| ObjectAddress::new(PgType::CATALOG, *of)));
    found.extend(transforms.iter().map(|of| ObjectAddress::new(PgTransform::CATALOG, *of)));
    if form.prosupport.is_valid() {
        found.push(ObjectAddress::new(PgProc::CATALOG, form.prosupport));
    }
    found
}

/// Whether two rows of output have the same columns.
fn same_columns(one: &TupleDesc, other: &TupleDesc) -> bool {
    one.len() == other.len()
        && one.attributes.iter().zip(&other.attributes).all(|(a, b)| {
            (&a.name, a.type_oid, a.type_mod, a.collation)
                == (&b.name, b.type_oid, b.type_mod, b.collation)
        })
}

/// What a new definition cannot change of the function there is, because those that use it count on it.
fn check_replace(
    s: &mut Session,
    old: &PgProc,
    new: &PgProc,
    replace: bool,
    defaults: Option<&Node>,
) -> SqlResult<()> {
    let name = &new.proname;
    if !replace {
        let message = format!("function \"{name}\" already exists with same argument types");
        return Err(SqlError::new(states::DUPLICATE_FUNCTION, message));
    }
    lock_object(s, ObjectAddress::new(PgProc::CATALOG, old.oid), ACCESS_EXCLUSIVE)?;
    if !owner_check(s, PgProc::CATALOG, old.oid, new.proowner)? {
        return Err(acl::denied(AclResult::NotOwner, ObjectType::ObjectFunction, name));
    }
    if old.prokind != new.prokind {
        let error = SqlError::new(states::WRONG_OBJECT_TYPE, "cannot change routine kind");
        let what = match old.prokind {
            pg_proc::PROKIND_AGGREGATE => "an aggregate function",
            pg_proc::PROKIND_FUNCTION => "a function",
            pg_proc::PROKIND_PROCEDURE => "a procedure",
            pg_proc::PROKIND_WINDOW => "a window function",
            _ => return Err(error),
        };
        return Err(error.detail(format!("\"{name}\" is {what}.")));
    }
    let Some(error) = difference(s, old, new, defaults)? else { return Ok(()) };
    let command = match new.prokind {
        pg_proc::PROKIND_PROCEDURE => "DROP PROCEDURE",
        pg_proc::PROKIND_AGGREGATE => "DROP AGGREGATE",
        _ => "DROP FUNCTION",
    };
    let signature = format_procedure(s, old.oid)?;
    Err(error.hint(format!("Use {command} {signature} first.")))
}

/// The first of those changes.
fn difference(
    s: &mut Session,
    old: &PgProc,
    new: &PgProc,
    defaults: Option<&Node>,
) -> SqlResult<Option<SqlError>> {
    const OF_RESULT: &str = "cannot change return type of existing function";
    if (old.prorettype, old.proretset) != (new.prorettype, new.proretset) {
        // The result of a procedure only says whether it has arguments of output.
        return Ok(Some(invalid(match new.prokind {
            pg_proc::PROKIND_PROCEDURE => "cannot change whether a procedure has output parameters",
            _ => OF_RESULT,
        })));
    }
    let (old_row, new_row) = (old.row(), new.row());
    if new.prorettype == pg_type::RECORDOID {
        let same = match (output_columns(s, &old_row)?, output_columns(s, &new_row)?) {
            (None, None) => true,
            (Some(one), Some(other)) => same_columns(&one, &other),
            _ => false,
        };
        if !same {
            let detail = "Row type defined by OUT parameters is different.";
            return Ok(Some(invalid(OF_RESULT).detail(detail)));
        }
    }
    let names = input_names(&new_row)?;
    for (place, name) in input_names(&old_row)?.into_iter().enumerate() {
        let Some(name) = name else { continue };
        if names.get(place).and_then(Option::as_ref) != Some(&name) {
            let message = format!("cannot change name of input parameter \"{name}\"");
            return Ok(Some(invalid(message)));
        }
    }
    let kept = usize::try_from(old.pronargdefaults).unwrap_or(0);
    if kept == 0 {
        return Ok(None);
    }
    let defaults = match defaults {
        Some(Node::List(list)) => &list[..],
        _ => &[],
    };
    let Some(more) = defaults.len().checked_sub(kept) else {
        return Ok(Some(invalid("cannot remove parameter defaults from existing function")));
    };
    let tree = from_text(old.proargdefaults.as_deref().unwrap_or_default());
    let tree: Node =
        tree.map_err(|e| SqlError::internal(format!("the defaults of a function are wrong: {e}")))?;
    let Node::List(before) = tree else {
        return Err(SqlError::internal("the defaults of a function are not a list"));
    };
    for (before, after) in before.iter().zip(&defaults[more..]) {
        if expr_type(s, before)? != expr_type(s, after)? {
            let message = "cannot change data type of existing parameter default value";
            return Ok(Some(invalid(message)));
        }
    }
    Ok(None)
}

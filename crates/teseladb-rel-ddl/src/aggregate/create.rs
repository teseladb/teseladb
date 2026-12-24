//! Translated from catalog/pg_aggregate.c of the reference (see NOTICE): a new aggregate.

use teseladb_rel_catalog::acl::{AclResult, denied_type, object_check, require};
use teseladb_rel_catalog::coercion::{
    check_valid_internal_signature, check_valid_polymorphic_signature,
    enforce_generic_type_consistency,
};
use teseladb_rel_catalog::dependency::{DependencyType, record_all, unique};
use teseladb_rel_catalog::forms::{Form, PgAggregate, PgOperator, PgProc, PgType, Vector};
use teseladb_rel_catalog::lsyscache::{format_type_be, func_strict, get_func_name};
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::typcache::is_binary_coercible;
use teseladb_rel_core::ids::pg_aggregate::{
    AGGKIND_HYPOTHETICAL, AGGKIND_NORMAL, AGGKIND_ORDERED_SET, AGGMODIFY_READ_ONLY,
    AGGMODIFY_READ_WRITE,
};
use teseladb_rel_core::ids::pg_language::INTERNALLANGUAGE_ID;
use teseladb_rel_core::ids::pg_proc::{PROKIND_AGGREGATE, PROVOLATILE_IMMUTABLE};
use teseladb_rel_core::ids::pg_type::{ANYOID, BYTEAOID, INTERNALOID};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::function_ddl::{NewFunction, Parameters, define};
use teseladb_rel_nodes::{ACL_EXECUTE, ACL_USAGE, Node, ObjectType};
use teseladb_rel_parse::analyze::func::{
    CallShape, FuncDetail, FuncKind, function_detail, function_signature,
};
use teseladb_rel_parse::analyze::oper::lookup_operator;
use teseladb_rel_parse::analyze::state::ParseState;

use super::{Way, Written, invalid, superuser};
use crate::rows::{add, save};

/// How many arguments an aggregate can have: its functions take the state too.
const MAX_ARGUMENTS: usize = 99;

/// An aggregate to make.
pub(super) struct NewAggregate {
    pub name: String,
    pub schema: Oid,
    pub replace: bool,
    pub kind: u8,
    /// How many arguments are not of its rows.
    pub direct: usize,
    pub parameters: Parameters,
    pub written: Written,
    pub state: Oid,
    pub moving_state: Oid,
    pub parallel: u8,
}

fn mismatch(text: String) -> SqlError {
    SqlError::new(states::DATATYPE_MISMATCH, text)
}

/// A function that takes some arguments, and the type it gives for them.
fn function_for(
    s: &mut Session,
    name: &[Node],
    types: &[Oid],
    variadic: Oid,
) -> SqlResult<(Oid, Oid)> {
    let written = name_list_to_string(name);
    let found = function_detail(s, name, &mut [], types, CallShape::default())?;
    let mut found = match found {
        FuncDetail::Found(found) if found.kind == FuncKind::Normal && found.oid.is_valid() => found,
        _ => {
            let signature = function_signature(s, &written, &[], types)?;
            let text = format!("function {signature} does not exist");
            return Err(SqlError::new(states::UNDEFINED_FUNCTION, text));
        }
    };
    if found.returns_set {
        let signature = function_signature(s, &written, &[], types)?;
        return Err(mismatch(format!("function {signature} returns a set")));
    }
    if variadic == ANYOID && found.variadic_type != ANYOID {
        let signature = function_signature(s, &written, &[], types)?;
        return Err(mismatch(format!(
            "function {signature} must accept VARIADIC ANY to be used in this aggregate"
        )));
    }
    let result =
        enforce_generic_type_consistency(s, types, &mut found.declared, found.result, true)?;
    for (given, declared) in types.iter().zip(&found.declared) {
        if !is_binary_coercible(s, *given, *declared)? {
            let signature = function_signature(s, &written, &[], &found.declared)?;
            let text = format!("function {signature} requires run-time type coercion");
            return Err(mismatch(text));
        }
    }
    let user = s.user;
    let allowed = object_check(s, PgProc::CATALOG, found.oid, user, ACL_EXECUTE)?;
    if allowed != AclResult::Ok {
        let name = get_func_name(s, found.oid)?.unwrap_or_default();
        require(allowed, ObjectType::ObjectFunction, &name)?;
    }
    Ok((found.oid, result))
}

/// The same, when it has to give a type.
fn function_giving(
    s: &mut Session,
    what: &str,
    name: &[Node],
    types: &[Oid],
    variadic: Oid,
    wanted: Oid,
) -> SqlResult<Oid> {
    let (function, result) = function_for(s, name, types, variadic)?;
    if result == wanted {
        return Ok(function);
    }
    let (name, wanted) = (name_list_to_string(name), format_type_be(s, wanted)?);
    Err(mismatch(format!("return type of {what} function {name} is not {wanted}")))
}

fn optional(
    s: &mut Session,
    what: &str,
    name: &[Node],
    types: &[Oid],
    wanted: Oid,
) -> SqlResult<Oid> {
    if name.is_empty() {
        return Ok(Oid::INVALID);
    }
    function_giving(s, what, name, types, Oid::INVALID, wanted)
}

impl NewAggregate {
    fn inputs(&self) -> &[Oid] {
        &self.parameters.input
    }

    fn check_arguments(&self, s: &mut Session) -> SqlResult<()> {
        let count = self.inputs().len();
        if self.direct > count {
            let text = "incorrect number of direct arguments for aggregate";
            return Err(SqlError::internal(text));
        }
        if count > MAX_ARGUMENTS {
            let text = format!("aggregates cannot have more than {MAX_ARGUMENTS} arguments");
            return Err(SqlError::new(states::TOO_MANY_ARGUMENTS, text));
        }
        for state in [self.state, self.moving_state].into_iter().filter(|t| t.is_valid()) {
            if let Some(detail) = check_valid_polymorphic_signature(s, state, self.inputs())? {
                return Err(invalid("cannot determine transition data type").detail(detail));
            }
        }
        let variadic = self.parameters.variadic;
        if self.kind != AGGKIND_NORMAL && variadic.is_valid() && variadic != ANYOID {
            let text = "a variadic ordered-set aggregate must use VARIADIC type ANY";
            return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, text));
        }
        let (direct, rows) = self.inputs().split_at(self.direct);
        if self.kind == AGGKIND_HYPOTHETICAL
            && !rows.is_empty()
            && (variadic.is_valid() || !direct.ends_with(rows))
        {
            return Err(invalid(
                "a hypothetical-set aggregate must have direct arguments matching its aggregated arguments",
            ));
        }
        Ok(())
    }

    /// The arguments of a function that takes a state and a row.
    fn row_arguments(&self, state: Oid) -> Vec<Oid> {
        let inputs = self.inputs();
        let from = match self.kind {
            AGGKIND_NORMAL => 0,
            _ if self.direct < inputs.len() => self.direct,
            // The last direct argument is any number of them, which stand for the rows too.
            _ => inputs.len().saturating_sub(1),
        };
        [&[state], &inputs[from..]].concat()
    }

    /// The function that takes a row, and whether it is strict.
    fn transition(&self, s: &mut Session, way: &Way, state: Oid) -> SqlResult<(Oid, bool)> {
        let types = self.row_arguments(state);
        let variadic = self.parameters.variadic;
        let function = function_giving(s, "transition", &way.transition, &types, variadic, state)?;
        let strict = func_strict(s, function)?;
        if strict && way.initial.is_none() {
            let same = match self.inputs().first() {
                Some(first) => is_binary_coercible(s, *first, state)?,
                None => false,
            };
            if !same {
                return Err(invalid(
                    "must not omit initial value when transition function is strict and transition type is not compatible with input type",
                ));
            }
        }
        Ok((function, strict))
    }

    /// The function that gives the result, 0 when it is the state, and the type of the result.
    fn last(&self, s: &mut Session, way: &Way, state: Oid) -> SqlResult<(Oid, Oid)> {
        if way.last.is_empty() {
            return Ok((Oid::INVALID, state));
        }
        let inputs = self.inputs();
        let mut variadic = self.parameters.variadic;
        let taken = if way.last_extra {
            inputs
        } else {
            if self.direct < inputs.len() {
                variadic = Oid::INVALID;
            }
            &inputs[..self.direct]
        };
        let types = [&[state], taken].concat();
        let (function, result) = function_for(s, &way.last, &types, variadic)?;
        if way.last_extra && func_strict(s, function)? {
            return Err(invalid("final function with extra arguments must not be declared STRICT"));
        }
        Ok((function, result))
    }

    /// Its two ways: the row says what they are, and the type of the result comes with it.
    fn functions(&self, s: &mut Session) -> SqlResult<(PgAggregate, Oid)> {
        let w = &self.written;
        let (state, moving) = (self.state, self.moving_state);
        let aggtransfn = self.transition(s, &w.plain, state)?.0;
        let mut form = PgAggregate { aggtransfn, ..PgAggregate::default() };
        if moving.is_valid() {
            let (function, strict) = self.transition(s, &w.moving, moving)?;
            form.aggmtransfn = function;
            let types = self.row_arguments(moving);
            let variadic = self.parameters.variadic;
            let what = "inverse transition";
            let inverse = function_giving(s, what, &w.inverse, &types, variadic, moving)?;
            if func_strict(s, inverse)? != strict {
                return Err(invalid(
                    "strictness of aggregate's forward and inverse transition functions must match",
                ));
            }
            form.aggminvtransfn = inverse;
        }
        let (last, result) = self.last(s, &w.plain, state)?;
        form.aggfinalfn = last;
        form.aggcombinefn = optional(s, "combine", &w.combine, &[state, state], state)?;
        if state == INTERNALOID
            && form.aggcombinefn.is_valid()
            && func_strict(s, form.aggcombinefn)?
        {
            return Err(invalid(
                "combine function with transition type internal must not be declared STRICT",
            ));
        }
        form.aggserialfn = optional(s, "serialization", &w.serial, &[INTERNALOID], BYTEAOID)?;
        let types = [BYTEAOID, INTERNALOID];
        form.aggdeserialfn = optional(s, "deserialization", &w.deserial, &types, INTERNALOID)?;
        if let Some(detail) = check_valid_polymorphic_signature(s, result, self.inputs())? {
            return Err(mismatch("cannot determine result data type".to_owned()).detail(detail));
        }
        if let Some(detail) = check_valid_internal_signature(result, self.inputs()) {
            return Err(invalid("unsafe use of pseudo-type \"internal\"").detail(detail));
        }
        if moving.is_valid() {
            let (last, other) = self.last(s, &w.moving, moving)?;
            form.aggmfinalfn = last;
            if other != result {
                let (other, result) = (format_type_be(s, other)?, format_type_be(s, result)?);
                return Err(invalid(format!(
                    "moving-aggregate implementation returns type {other}, but plain implementation returns type {result}"
                )));
            }
        }
        Ok((form, result))
    }

    fn sort_operator(&self, s: &mut Session) -> SqlResult<Oid> {
        let name = &self.written.sort_operator;
        if name.is_empty() {
            return Ok(Oid::INVALID);
        }
        let [of] = self.inputs() else {
            return Err(invalid(
                "sort operator can only be specified for single-argument aggregates",
            ));
        };
        lookup_operator(s, &ParseState::default(), name, (*of, *of), false, -1)
    }

    fn support(&self, s: &mut Session) -> SqlResult<Oid> {
        let name = &self.written.support;
        let found = optional(s, "support", name, &[INTERNALOID], INTERNALOID)?;
        if found.is_valid() && !superuser(s)? {
            let text = "must be superuser to specify a support function";
            return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
        }
        Ok(found)
    }

    fn check_types(&self, s: &mut Session, result: Oid) -> SqlResult<()> {
        let user = s.user;
        let mut types = self.inputs().to_vec();
        types.extend([self.state, self.moving_state, result]);
        for of in types.into_iter().filter(|t| t.is_valid()) {
            let allowed = object_check(s, PgType::CATALOG, of, user, ACL_USAGE)?;
            if allowed != AclResult::Ok {
                return Err(denied_type(s, allowed, of)?);
            }
        }
        Ok(())
    }
}

/// Fails when the aggregate there is cannot become the new one.
fn check_replace(old: &PgAggregate, new: &PgAggregate, name: &str) -> SqlResult<()> {
    if old.aggkind != new.aggkind {
        let is = match old.aggkind {
            AGGKIND_ORDERED_SET => "an ordered-set aggregate",
            AGGKIND_HYPOTHETICAL => "a hypothetical-set aggregate",
            _ => "an ordinary aggregate function",
        };
        let error = SqlError::new(states::WRONG_OBJECT_TYPE, "cannot change routine kind");
        return Err(error.detail(format!("\"{name}\" is {is}.")));
    }
    if old.aggnumdirectargs != new.aggnumdirectargs {
        return Err(invalid("cannot change number of direct arguments of an aggregate function"));
    }
    Ok(())
}

/// The functions and the operator of an aggregate.
fn needs(form: &PgAggregate) -> Vec<ObjectAddress> {
    let functions = [
        form.aggtransfn,
        form.aggfinalfn,
        form.aggcombinefn,
        form.aggserialfn,
        form.aggdeserialfn,
        form.aggmtransfn,
        form.aggminvtransfn,
        form.aggmfinalfn,
    ];
    let functions = functions.into_iter().map(|f| (PgProc::CATALOG, f));
    let all = functions.chain([(PgOperator::CATALOG, form.aggsortop)]);
    let all = all.filter(|(_, o)| o.is_valid());
    unique(all.map(|(catalog, o)| ObjectAddress::new(catalog, o)).collect())
}

/// Makes an aggregate: the function it is called with, and what it is made of.
pub(super) fn create_aggregate(s: &mut Session, new: NewAggregate) -> SqlResult<ObjectAddress> {
    new.check_arguments(s)?;
    let (form, result) = new.functions(s)?;
    let sort_operator = new.sort_operator(s)?;
    let support = new.support(s)?;
    new.check_types(s, result)?;
    let NewAggregate { name, parameters, written, .. } = new;
    let function = PgProc {
        proname: name.clone(),
        pronamespace: new.schema,
        proowner: s.user,
        prolang: INTERNALLANGUAGE_ID,
        procost: 1.0,
        prosupport: support,
        prokind: PROKIND_AGGREGATE,
        provolatile: PROVOLATILE_IMMUTABLE,
        proparallel: new.parallel,
        prorettype: result,
        proargtypes: Vector(parameters.input),
        proallargtypes: parameters.all,
        proargmodes: parameters.modes,
        proargnames: parameters.names,
        prosrc: "aggregate_dummy".to_owned(),
        ..PgProc::default()
    };
    let itself = define(
        s,
        NewFunction {
            form: function,
            replace: new.replace,
            validator: Oid::INVALID,
            body: None,
            defaults: parameters.defaults,
            transforms: Vec::new(),
            config: None,
        },
    )?;
    let usual = if new.kind == AGGKIND_NORMAL { AGGMODIFY_READ_ONLY } else { AGGMODIFY_READ_WRITE };
    let form = PgAggregate {
        aggfnoid: itself.object,
        aggkind: new.kind,
        aggnumdirectargs: new.direct as i16,
        aggfinalextra: written.plain.last_extra,
        aggmfinalextra: written.moving.last_extra,
        aggfinalmodify: written.plain.last_modify.unwrap_or(usual),
        aggmfinalmodify: written.moving.last_modify.unwrap_or(usual),
        aggsortop: sort_operator,
        aggtranstype: new.state,
        aggtransspace: written.plain.space,
        aggmtranstype: new.moving_state,
        aggmtransspace: written.moving.space,
        agginitval: written.plain.initial,
        aggminitval: written.moving.initial,
        ..form
    };
    let old = match new.replace {
        true => s.lookup(CacheId::Aggfnoid, &[itself.object.into()])?,
        false => None,
    };
    match old {
        Some(row) => {
            check_replace(&PgAggregate::of(&row)?, &form, &name)?;
            save(s, &form)?;
        }
        None => add(s, &form)?,
    }
    record_all(s, itself, &needs(&form), DependencyType::Normal)?;
    Ok(itself)
}

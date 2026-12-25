//! Translated from src/pl/plpgsql/src/pl_comp.c of the reference (see NOTICE): a function of the catalogs made ready to
//! run, and the ones already made.

pub mod build;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::{CacheId, HashMap, Oid, Row, Session, SqlError, SqlResult, states};

use self::build::{Builder, var_type};
use super::ast::{
    Block, Checks, Conflict, Function, Promise, Slot, Stmt, StmtKind, TriggerKind, TypeClass,
};
use super::grammar::Parser;
use super::lexer::{Lexer, Named, Names};
use crate::transpose::transpose;
use crate::types::{self, Arguments};

/// The name of the function of a `DO`.
pub const INLINE: &str = "inline_code_block";

/// How a function is called, which is a part of what it is compiled to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CallShape {
    /// The function.
    pub function: Oid,
    /// What calls it.
    pub trigger: TriggerKind,
    /// The relation or the trigger it is called for: each one can have its own types.
    pub of: Oid,
    /// The collation.
    pub collation: Oid,
    /// The types of the arguments.
    pub arguments: Vec<Oid>,
    /// The type of the result.
    pub result: Oid,
}

/// The functions compiled in the session, with the row of `pg_proc` each one came from.
#[derive(Default)]
struct Compiled(HashMap<CallShape, (Rc<Row>, Rc<Function>)>);

/// The function ready to run, compiled only if its definition is new. One that is running goes on with its own.
pub fn function(s: &mut Session, shape: CallShape) -> SqlResult<Rc<Function>> {
    let row = s.need(CacheId::Procoid, &[shape.function.into()])?;
    if let Some((from, function)) = s.slot::<Compiled>().0.get(&shape)
        && (Rc::ptr_eq(from, &row) || **from == *row)
    {
        return Ok(function.clone());
    }
    let function = Rc::new(compile(s, &row, &shape, false)?);
    s.slot::<Compiled>().0.insert(shape, (row, function.clone()));
    Ok(function)
}

/// Compiles a function that has just been defined, as `CREATE FUNCTION` does. The calls of the session with the types it
/// declares find it ready, with the name it had for the path of then.
pub fn check(s: &mut Session, oid: Oid, trigger: TriggerKind) -> SqlResult<()> {
    let row = s.need(CacheId::Procoid, &[oid.into()])?;
    let declared = Arguments::of(&row)?;
    let inputs = (0..declared.types.len()).filter(|i| declared.is_input(*i));
    let (arguments, result) = match trigger {
        TriggerKind::Not => (
            inputs.map(|i| types::stand_in(declared.types[i])).collect(),
            types::stand_in(row.oid(pg_proc::PRORETTYPE)?),
        ),
        _ => (Vec::new(), Oid::INVALID),
    };
    let shape = CallShape { function: oid, trigger, arguments, result, ..CallShape::default() };
    let function = compile(s, &row, &shape, true)?;
    // Each trigger has its own function: nobody calls one that is of none.
    if trigger != TriggerKind::Row {
        s.slot::<Compiled>().0.insert(shape, (row, Rc::new(function)));
    }
    Ok(())
}

/// The checks a variable of the session asks for.
pub fn checks(s: &Session, variable: &str) -> Checks {
    let value = s.guc.get(variable).unwrap_or("none").to_ascii_lowercase();
    let has = |word: &str| {
        value.split(',').any(|v| {
            let v = v.trim().trim_matches('"');
            v == word || v == "all"
        })
    };
    Checks {
        shadowed: has("shadowed_variables"),
        too_many_rows: has("too_many_rows"),
        multi_assignment: has("strict_multi_assignment"),
    }
}

/// What the variables of the session say about every function.
fn defaults(s: &Session) -> Function {
    Function {
        conflict: match s.guc.get("plpgsql.variable_conflict") {
            Some("use_variable") => Conflict::Variable,
            Some("use_column") => Conflict::Column,
            _ => Conflict::Error,
        },
        print_strict_params: s.guc.on("plpgsql.print_strict_params", false),
        kind: pg_proc::PROKIND_FUNCTION,
        ..Function::default()
    }
}

/// Compiles a function. With `check`, as `CREATE FUNCTION` does: the statements of SQL are read too, and the polymorphic
/// types are any that will do.
pub fn compile(s: &mut Session, row: &Row, shape: &CallShape, check: bool) -> SqlResult<Function> {
    let source = row.str(pg_proc::PROSRC)?.to_owned();
    let name = row.str(pg_proc::PRONAME)?.to_owned();
    let mut builder = Builder::new(defaults(s), check);
    builder.given_now = check.then(|| source.clone());
    let function = &mut builder.function;
    function.oid = shape.function;
    function.trigger = shape.trigger;
    function.collation = shape.collation;
    function.kind = row.char(pg_proc::PROKIND)?;
    function.read_only = row.char(pg_proc::PROVOLATILE)? != pg_proc::PROVOLATILE_VOLATILE;
    if check {
        function.warnings = checks(s, "plpgsql.extra_warnings");
        function.errors = checks(s, "plpgsql.extra_errors");
    }
    let mut lexer = Lexer::new(&source);
    lexer.names.push(Some(&name), Named::Block);
    let mut parser = Parser { s, lexer, builder: &mut builder };
    let result = declare_call(&mut parser, row, shape, &name, check)
        .and_then(|outputs| parser.function().map(|()| outputs));
    let line = parser.lexer.latest_line();
    match result {
        Ok(outputs) => {
            let f = &builder.function;
            let returns = outputs || f.result_type == pg_type::VOIDOID || f.returns_set;
            Ok(finish(builder.function, returns))
        }
        Err(e) => Err(in_compilation(s, e, &name, line, check.then_some(&*source))),
    }
}

/// Compiles the text of a `DO`.
pub fn compile_inline(s: &mut Session, source: &str) -> SqlResult<Function> {
    let check_syntax = s.guc.on("check_function_bodies", true);
    let mut builder = Builder::new(defaults(s), check_syntax);
    builder.given_now = Some(source.to_owned());
    builder.function.signature = INLINE.to_owned();
    builder.function.result_type = pg_type::VOIDOID;
    let mut lexer = Lexer::new(source);
    lexer.names.push(Some(INLINE), Named::Block);
    let mut parser = Parser { s, lexer, builder: &mut builder };
    let result = declare_found(&mut parser).and_then(|()| parser.function());
    let line = parser.lexer.latest_line();
    match result {
        Ok(()) => Ok(finish(builder.function, true)),
        Err(e) => Err(in_compilation(s, e, INLINE, line, Some(source))),
    }
}

/// Says where an error of the compilation is.
fn in_compilation(
    s: &mut Session,
    error: SqlError,
    name: &str,
    line: u32,
    source: Option<&str>,
) -> SqlError {
    let error = match source {
        Some(source) => match transpose(s, error, source) {
            Ok(done) => return done,
            Err(error) => error,
        },
        None => error,
    };
    error.within(format!("compilation of PL/pgSQL function \"{name}\" near line {line}"))
}

/// Adds the `RETURN` that the text can leave out.
fn finish(mut function: Function, returns: bool) -> Function {
    if !returns {
        return function;
    }
    let add = |line, kind| Stmt { line, kind };
    if function.action.handlers.is_some() || function.action.label.is_some() {
        let inner = std::mem::take(&mut function.action);
        let body = vec![add(function.line, StmtKind::Block(inner))];
        function.action = Block { body, ..Block::default() };
        function.line = 0;
    }
    let last = function.action.body.last();
    if !matches!(last, Some(Stmt { kind: StmtKind::Return { .. }, .. })) {
        let var = function.output;
        function.action.body.push(add(0, StmtKind::Return { value: None, var }));
    }
    function
}

fn declare_found(parser: &mut Parser<'_, '_>) -> SqlResult<()> {
    let of = (pg_type::BOOLOID, Oid::INVALID);
    let names = &mut parser.lexer.names;
    parser.builder.function.found = parser.builder.builtin(parser.s, "found", 0, of, names)?;
    Ok(())
}

/// Makes the variables a call gives values to. Says whether the function has results in its arguments.
fn declare_call(
    parser: &mut Parser<'_, '_>,
    row: &Row,
    shape: &CallShape,
    name: &str,
    check: bool,
) -> SqlResult<bool> {
    parser.builder.function.signature = types::signature(parser.s, shape.function)?;
    let outputs = match shape.trigger {
        TriggerKind::Not => declare_arguments(parser, row, shape, name, check)?,
        TriggerKind::Row => {
            declare_trigger(parser, row)?;
            false
        }
        TriggerKind::Event => {
            declare_event_trigger(parser, row)?;
            false
        }
    };
    declare_found(parser)?;
    Ok(outputs)
}

fn unsupported_type(s: &mut Session, what: &str, oid: Oid) -> SqlResult<SqlError> {
    let of = types::format_type(s, oid)?;
    Ok(SqlError::unsupported(format!("PL/pgSQL functions cannot {what} type {of}")))
}

fn parameter_name(names: &mut Names, named: Named, name: &str) -> SqlResult<()> {
    if names.find(true, &[name]).is_some() {
        let message = format!("parameter name \"{name}\" used more than once");
        return Err(SqlError::new(states::INVALID_FUNCTION_DEFINITION, message));
    }
    names.add(named, name);
    Ok(())
}

fn declare_arguments(
    parser: &mut Parser<'_, '_>,
    row: &Row,
    shape: &CallShape,
    name: &str,
    check: bool,
) -> SqlResult<bool> {
    let arguments = Arguments::of(row)?;
    let found = if check {
        arguments.types.iter().map(|t| types::stand_in(*t)).collect()
    } else {
        types::resolve(parser.s, &arguments, &shape.arguments)?
            .ok_or_else(|| types::undetermined("argument", name))?
    };
    let (s, builder) = (&mut *parser.s, &mut *parser.builder);
    let mut outputs = Vec::new();
    for (i, oid) in found.iter().enumerate() {
        let of = Rc::new(var_type(s, *oid, -1, shape.collation)?);
        if of.class == TypeClass::Pseudo {
            return Err(unsupported_type(s, "accept", *oid)?);
        }
        let numbered = format!("${}", i + 1);
        let given = &arguments.names[i];
        let var_name = if given.is_empty() { &numbered } else { given };
        let var = builder.variable(s, var_name, 0, of, None)?;
        let is_record = matches!(builder.function.slots[var], Slot::Record(_));
        let named = if is_record { Named::Rec(var) } else { Named::Var(var) };
        if arguments.is_input(i) {
            builder.function.arguments.push(var);
        }
        if arguments.is_output(i) {
            outputs.push(var);
        }
        parameter_name(&mut parser.lexer.names, named, &numbered)?;
        if !given.is_empty() {
            parameter_name(&mut parser.lexer.names, named, given)?;
        }
    }
    let is_procedure = builder.function.kind == pg_proc::PROKIND_PROCEDURE;
    let has_outputs = !outputs.is_empty();
    if outputs.len() > 1 || (has_outputs && is_procedure) {
        builder.function.output = Some(builder.output_row(outputs));
    } else if let [only] = outputs[..] {
        builder.function.output = Some(only);
    }
    let declared = row.oid(pg_proc::PRORETTYPE)?;
    let polymorphic = types::is_polymorphic(declared);
    let result = match (polymorphic, check) {
        (false, _) => declared,
        (true, true) => types::stand_in(declared),
        (true, false) if shape.result.is_valid() => shape.result,
        _ => return Err(types::undetermined("return", name)),
    };
    let info = s.type_info(result)?;
    if info.kind == pg_type::TYPTYPE_PSEUDO
        && !matches!(result, pg_type::VOIDOID | pg_type::RECORDOID)
    {
        if matches!(result, pg_type::TRIGGEROID | pg_type::EVENT_TRIGGEROID) {
            let message = "trigger functions can only be called as triggers";
            return Err(SqlError::unsupported(message));
        }
        return Err(unsupported_type(s, "return", result)?);
    }
    let function = &mut builder.function;
    function.result_type = result;
    function.returns_set = row.bool(pg_proc::PRORETSET)?;
    function.returns_domain = info.kind == pg_type::TYPTYPE_DOMAIN;
    function.returns_row = types::is_row_type(s, result)?;
    if polymorphic && !has_outputs {
        let of = (result, shape.collation);
        builder.builtin(s, "$0", 0, of, &mut parser.lexer.names)?;
    }
    Ok(has_outputs)
}

/// The variables of a trigger, whose value is found when they are read.
fn promises(parser: &mut Parser<'_, '_>, list: &[(&str, Oid, Promise)]) -> SqlResult<()> {
    let collation = parser.builder.function.collation;
    for (name, oid, promise) in list {
        let names = &mut parser.lexer.names;
        let var = parser.builder.builtin(parser.s, name, 0, (*oid, collation), names)?;
        if let Slot::Scalar(v) = &mut parser.builder.function.slots[var] {
            v.promise = Some(*promise);
        }
    }
    Ok(())
}

fn no_arguments(row: &Row, error: SqlError) -> SqlResult<()> {
    if row.need(pg_proc::PRONARGS)?.as_i16()? == 0 { Ok(()) } else { Err(error) }
}

fn declare_trigger(parser: &mut Parser<'_, '_>, row: &Row) -> SqlResult<()> {
    no_arguments(
        row,
        SqlError::new(
            states::INVALID_FUNCTION_DEFINITION,
            "trigger functions cannot have declared arguments",
        )
        .hint("The arguments of the trigger can be accessed through TG_NARGS and TG_ARGV instead."),
    )?;
    parser.builder.function.returns_row = true;
    let mut record = |name| {
        let names = Some(&mut parser.lexer.names);
        parser.builder.record(name, 0, None, names)
    };
    let (new, old) = (record("new"), record("old"));
    parser.builder.function.new_old = Some((new, old));
    use pg_type::{INT4OID, NAMEOID, OIDOID, TEXTARRAYOID, TEXTOID};
    promises(
        parser,
        &[
            ("tg_name", NAMEOID, Promise::Name),
            ("tg_when", TEXTOID, Promise::When),
            ("tg_level", TEXTOID, Promise::Level),
            ("tg_op", TEXTOID, Promise::Operation),
            ("tg_relid", OIDOID, Promise::Relation),
            ("tg_relname", NAMEOID, Promise::TableName),
            ("tg_table_name", NAMEOID, Promise::TableName),
            ("tg_table_schema", NAMEOID, Promise::TableSchema),
            ("tg_nargs", INT4OID, Promise::ArgumentCount),
            ("tg_argv", TEXTARRAYOID, Promise::Arguments),
        ],
    )
}

fn declare_event_trigger(parser: &mut Parser<'_, '_>, row: &Row) -> SqlResult<()> {
    let message = "event trigger functions cannot have declared arguments";
    no_arguments(row, SqlError::new(states::INVALID_FUNCTION_DEFINITION, message))?;
    parser.builder.function.result_type = pg_type::VOIDOID;
    parser.builder.function.returns_row = true;
    promises(
        parser,
        &[
            ("tg_event", pg_type::TEXTOID, Promise::Event),
            ("tg_tag", pg_type::TEXTOID, Promise::Tag),
        ],
    )
}

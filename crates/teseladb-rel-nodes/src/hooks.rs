//! What the languages written over SQL tell the analysis: how to read a piece of text, which names are variables of a
//! function, and where the statement in course comes from. It goes in slots of the session, because the text reaches the
//! analysis through `Spi` and `Pipeline`.

use std::rc::Rc;

use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlError, SqlResult};

use crate::{
    CoercionContext, ColumnRef, FuncExpr, Node, ParamRef, Query, RangeTblFunction, VariableSetStmt,
};

/// What a text is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RawParseMode {
    /// Statements.
    #[default]
    Default,
    /// The name of a type: the only statement is its `TypeName`.
    TypeName,
    /// An expression, which can go on as a query does: a `SelectStmt`.
    PlpgsqlExpr,
    /// An assignment to a target of one name: a `PLAssignStmt`.
    PlpgsqlAssign1,
    /// The same, of two names.
    PlpgsqlAssign2,
    /// The same, of three.
    PlpgsqlAssign3,
}

/// How a function resolves the names of its variables. The position of its errors is that of the text in analysis.
pub trait NameHooks {
    /// Before the columns are looked for.
    fn pre_column_ref(&self, _: &mut Session, _: &ColumnRef) -> SqlResult<Option<Node>> {
        Ok(None)
    }

    /// After, with the column found if there is one. What it gives replaces an absent column.
    fn post_column_ref(
        &self,
        s: &mut Session,
        name: &ColumnRef,
        found: Option<&Node>,
    ) -> SqlResult<Option<Node>>;

    /// A `$n`.
    fn param_ref(&self, s: &mut Session, param: &ParamRef) -> SqlResult<Option<Node>>;
}

/// How the text given to the analysis is read.
#[derive(Clone, Default)]
pub struct ParseContext {
    /// What it is.
    pub mode: RawParseMode,
    /// Whose names it can use.
    pub hooks: Option<Rc<dyn NameHooks>>,
}

impl ParseContext {
    /// Runs something that reads a text in this context, and puts back the one there was.
    pub fn scope<T>(
        self,
        s: &mut Session,
        run: impl FnOnce(&mut Session) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let before = std::mem::replace(s.slot::<ParseContext>(), self);
        let result = run(s);
        *s.slot::<ParseContext>() = before;
        result
    }
}

/// Gives the only query in the body of a function written in SQL, analysed for a call and with its result of the type the
/// call gives; `None` when the body is not one query, its result is a row to put together, or the user cannot call it.
pub type SqlBodyFn = fn(&mut Session, &FuncExpr) -> SqlResult<Option<Query>>;

/// 037: how the planner reads the body of a function written in SQL, to put it in the place of a call. Without it, the
/// function is called.
#[derive(Clone, Copy, Debug, Default)]
pub struct SqlBody(pub Option<SqlBodyFn>);

/// Gives the only `SELECT` of a function written in SQL that is called in the `FROM`, analysed for the call, rewritten and
/// with the columns the call gives; `None` when the body is something else or its result is a row in one column.
pub type SqlTableFn = fn(&mut Session, &RangeTblFunction) -> SqlResult<Option<Query>>;

/// 037: how the planner reads the body of a function of the `FROM`, to put it in the place of the call. Without it, the
/// function is called.
#[derive(Clone, Copy, Debug, Default)]
pub struct SqlTable(pub Option<SqlTableFn>);

/// The statement in course, which whoever runs it sets.
#[derive(Clone, Debug, Default)]
pub struct StatementContext {
    /// The text the client sent.
    pub text: Option<Rc<str>>,
    /// Whether `CALL` and `DO` can end the transaction: the statement is outside a block, or in a procedure that can.
    pub nonatomic: bool,
}

/// Makes an expression of a type (the third argument) be of another type with a modifier, as `coerce_to_target_type` does:
/// `None` when there is no way in that context. The nodes it adds have their collations assigned.
pub type Coerce =
    fn(&mut Session, Node, Oid, (Oid, i32), CoercionContext) -> SqlResult<Option<Node>>;

/// The conversions between types, in a slot of the session, which the analysis (028) fills.
#[derive(Clone, Copy)]
pub struct Coercer(pub Coerce);

impl Default for Coercer {
    fn default() -> Coercer {
        Coercer(|_, _, _, _, _| Err(SqlError::internal("the session has no conversions of types")))
    }
}

/// Whether some function a node calls meets a condition.
pub type AskFunctions = fn(
    &mut Session,
    &Node,
    &mut dyn FnMut(&mut Session, Oid) -> SqlResult<bool>,
) -> SqlResult<bool>;

/// What the planner (034) knows of an expression, for those kept in the catalogs. In a slot of the session.
#[derive(Clone, Copy)]
pub struct ExpressionFacts {
    /// `contain_mutable_functions_after_planning`: whether its result can change with the same input.
    pub mutable: fn(&mut Session, &Node) -> SqlResult<bool>,
    /// `check_functions_in_node`: asks for the functions of one node, not of those below it.
    pub functions: AskFunctions,
}

impl Default for ExpressionFacts {
    fn default() -> ExpressionFacts {
        const NONE: &str = "the session has no planner of expressions";
        ExpressionFacts {
            mutable: |_, _| Err(SqlError::internal(NONE)),
            functions: |_, _, _| Err(SqlError::internal(NONE)),
        }
    }
}

/// Fails for the name of a configuration variable that does not exist and cannot be one of an extension that is not loaded:
/// `check_GUC_name_for_parameter_acl`. In a slot of the session, which 036 fills.
#[derive(Clone, Copy)]
pub struct SettingName(pub fn(&mut Session, &str) -> SqlResult<()>);

impl Default for SettingName {
    fn default() -> SettingName {
        SettingName(|_, _| no_settings())
    }
}

/// Fails for a statement that cannot run inside a block of a transaction nor in a function, given whether it came by itself
/// from the client and its name: `PreventInTransactionBlock`. In a slot of the session, which 033 fills.
#[derive(Clone, Copy)]
pub struct OutsideBlocks(pub fn(&mut Session, bool, &str) -> SqlResult<()>);

impl Default for OutsideBlocks {
    fn default() -> OutsideBlocks {
        OutsideBlocks(|_, _, _| Err(SqlError::internal("the session has no blocks")))
    }
}

/// The configuration variables kept in a catalog, as an array of `name=value`: those of a function (`proconfig`) and those of
/// a role or a database (`setconfig`). The session (036) fills it, in a slot.
#[derive(Clone, Copy)]
pub struct Settings {
    /// The value a `SET` gives, or `None` for one that takes it out.
    pub value: fn(&mut Session, &VariableSetStmt) -> SqlResult<Option<String>>,
    /// The array with a value for a variable, after checking both and the right to set it.
    pub add: fn(&mut Session, Option<&Datum>, &str, &str) -> SqlResult<Datum>,
    /// The array without a variable; `None` when nothing is left.
    pub remove: fn(&mut Session, Option<&Datum>, &str) -> SqlResult<Option<Datum>>,
    /// The array without the variables the role can set; `None` when nothing is left.
    pub reset: fn(&mut Session, Option<&Datum>) -> SqlResult<Option<Datum>>,
    /// Sets the variables of a function that is about to run. Gives the level to [leave](Self::leave).
    pub enter: fn(&mut Session, &Datum) -> SqlResult<usize>,
    /// Puts back the variables when the function ends. When it fails, the transaction that is undone does it.
    pub leave: fn(&mut Session, usize) -> SqlResult<()>,
    /// Puts back every variable that changed since [enter](Self::enter), also those a `SET` inside it changed.
    pub undo: fn(&mut Session, usize) -> SqlResult<()>,
}

fn no_settings<T>() -> SqlResult<T> {
    Err(SqlError::internal("the session has no configuration variables"))
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            value: |_, _| no_settings(),
            add: |_, _, _, _| no_settings(),
            remove: |_, _, _| no_settings(),
            reset: |_, _| no_settings(),
            enter: |_, _| no_settings(),
            leave: |_, _| no_settings(),
            undo: |_, _| no_settings(),
        }
    }
}

/// The tag of a command, such as `CREATE TABLE`, from its statement or its plan: the messages name commands by it. In a slot
/// of the session, which the dispatch (036) fills.
#[derive(Clone, Copy, Debug)]
pub struct CommandTag(pub fn(&Node) -> &'static str);

impl Default for CommandTag {
    fn default() -> CommandTag {
        CommandTag(|_| "???")
    }
}

/// Reads the numbers the values of the options are written with, as those of the configuration variables: `parse_int` and
/// `parse_real`, without units. `None` for a text that is not one. In a slot of the session, which 036 fills.
#[derive(Clone, Copy)]
pub struct WrittenNumbers {
    /// A whole number, which can come with decimals and is rounded.
    pub int: fn(&str) -> SqlResult<Option<i32>>,
    /// A real number.
    pub real: fn(&str) -> SqlResult<Option<f64>>,
}

impl Default for WrittenNumbers {
    fn default() -> WrittenNumbers {
        const NONE: &str = "the session has no numbers of variables";
        WrittenNumbers {
            int: |_| Err(SqlError::internal(NONE)),
            real: |_| Err(SqlError::internal(NONE)),
        }
    }
}

/// Calls a function of the catalogs that is not written in Rust.
pub type CallLanguage = fn(&mut Session, &mut FnCall<'_>) -> SqlResult<Option<Datum>>;

/// The languages of the functions, in a slot of the session, which 037 fills: `Spi::call` calls it.
#[derive(Clone, Copy)]
pub struct Languages(pub CallLanguage);

impl Default for Languages {
    fn default() -> Languages {
        Languages(|_, _| Err(SqlError::internal("the session has no languages")))
    }
}

/// Makes an identifier a name of XML; the second argument escapes also the characters that are only wrong in part of the
/// names. The crate of `xml` (030) fills it, in a slot of the session.
#[derive(Clone, Copy)]
pub struct XmlNames(pub fn(&str, bool) -> SqlResult<String>);

impl Default for XmlNames {
    fn default() -> XmlNames {
        XmlNames(|_, _| Err(SqlError::unsupported("unsupported XML feature")))
    }
}

/// Where an expression of a definition is, which says what it can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefinitionPlace {
    /// The condition of a trigger, over the old and the new row.
    TriggerWhen,
    /// The condition of a policy.
    Policy,
    /// A value in the bound of a partition.
    PartitionBound,
    /// An expression in the key of a partitioned table.
    PartitionExpression,
}

/// What an expression of a definition is analysed with.
#[derive(Clone, Copy, Debug)]
pub struct DefinitionScope<'a> {
    /// Where it is.
    pub place: DefinitionPlace,
    /// The text it is in, when its errors say their position.
    pub text: Option<&'a str>,
    /// The relations whose columns it can use, each with the alias it has.
    pub relations: &'a [(Oid, Option<&'a str>)],
    /// The name of the clause, such as `WHEN`, when it has to be a condition.
    pub condition: Option<&'a str>,
}

/// An expression with its names resolved and its collations assigned.
#[derive(Clone, Debug, Default)]
pub struct Definition {
    /// The expression.
    pub expr: Node,
    /// The entries its variables are of, those of the scope first.
    pub rtable: Vec<Node>,
}

/// Analyses an expression of a definition.
pub type Define = fn(&mut Session, &Node, &DefinitionScope<'_>) -> SqlResult<Definition>;

/// The analysis of the expressions of the definitions, in a slot of the session, which the analysis (028) fills.
#[derive(Clone, Copy)]
pub struct Definitions(pub Define);

impl Default for Definitions {
    fn default() -> Definitions {
        Definitions(|_, _, _| Err(SqlError::internal("the session has no analysis of definitions")))
    }
}

/// Whether some conditions that are all met prove others: the second list proves the first one. The last argument says that
/// the first list has to be not false rather than true (`weak`).
pub type Prove = fn(&mut Session, &[Node], &[Node], bool) -> SqlResult<bool>;

/// What proves a condition from others, in a slot of the session, which the planner (034) fills. Without it nothing is proved
/// and the rows are read.
#[derive(Clone, Copy)]
pub struct Prover(pub Prove);

impl Default for Prover {
    fn default() -> Prover {
        Prover(|_, _, _, _| Ok(false))
    }
}

/// What the policies of a table add to its entry in a query.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RowSecurity {
    /// What the rows read have to meet, the first ones before.
    pub quals: Vec<Node>,
    /// What the rows written have to meet: `WithCheckOption` nodes, which go before those of the views.
    pub checks: Vec<Node>,
    /// Whether the query depends on the role that runs it and on `row_security`.
    pub depends: bool,
    /// Whether there are subqueries, whose tables are not locked yet and can have rules and policies of their own.
    pub sublinks: bool,
}

/// Gives what the policies add for the entry with a number, from 1, of a query: `get_row_security_policies`.
pub type Secure = fn(&mut Session, &Query, i32) -> SqlResult<RowSecurity>;

/// The policies of the tables, in a slot of the session, which 037 fills and the rewriting of the queries asks.
#[derive(Clone, Copy)]
pub struct Policies(pub Secure);

impl Default for Policies {
    fn default() -> Policies {
        Policies(|_, _, _| Err(SqlError::internal("the session has no policies of the tables")))
    }
}

/// Says of an error which statement of a function it comes from: with a position it becomes the position inside the
/// statement, and without one the statement is a line of the context.
#[must_use]
pub fn in_statement(mut error: SqlError, text: &str, mode: RawParseMode) -> SqlError {
    if let Some(position) = error.fields.position.take() {
        error.fields.internal_position = Some(position);
        error.fields.internal_query = Some(text.to_owned());
        return error;
    }
    let line = match mode {
        RawParseMode::PlpgsqlExpr => format!("PL/pgSQL expression \"{text}\""),
        RawParseMode::PlpgsqlAssign1
        | RawParseMode::PlpgsqlAssign2
        | RawParseMode::PlpgsqlAssign3 => format!("PL/pgSQL assignment \"{text}\""),
        _ => format!("SQL statement \"{text}\""),
    };
    error.within(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_says_its_statement_once() {
        let e = SqlError::internal("x").at("a b", 2);
        let e = in_statement(e, "a b", RawParseMode::Default);
        assert_eq!((e.fields.position, e.fields.internal_position), (None, Some(3)));
        assert!(e.fields.context.is_empty());
        let e = in_statement(SqlError::internal("x"), "a", RawParseMode::PlpgsqlAssign2);
        assert_eq!(e.fields.context, ["PL/pgSQL assignment \"a\""]);
    }
}

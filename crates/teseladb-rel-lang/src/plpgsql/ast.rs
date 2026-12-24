//! Translated from src/pl/plpgsql/src/plpgsql.h of the reference (see NOTICE): a compiled function.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::services::FetchDirection;
use teseladb_rel_core::{Oid, Row, Severity, SqlState, TupleDesc};
use teseladb_rel_nodes::hooks::RawParseMode;

use super::expr::PlanCell;
use super::lexer::Names;

/// How the language holds the values of a type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeClass {
    /// As one value.
    Scalar,
    /// As a row whose fields can be used.
    Rec,
    /// Not at all.
    Pseudo,
}

/// A type as a variable was declared with it.
#[derive(Clone, Debug, PartialEq)]
pub struct VarType {
    /// `typname`.
    pub name: String,
    /// Its identifier.
    pub oid: Oid,
    /// How it is held.
    pub class: TypeClass,
    /// `typtype`.
    pub kind: u8,
    /// Its modifier.
    pub type_mod: i32,
    /// Its collation.
    pub collation: Oid,
    /// Whether it is an array that can be kept apart.
    pub is_array: bool,
    /// How the function names it, if it has rows: it is looked up again when it changes.
    pub written: Option<String>,
    /// What was known of its rows the last time, unless it is `record`.
    pub rows: RefCell<Option<RowType>>,
}

/// A type of rows as it was when it was looked up.
#[derive(Clone, Debug, PartialEq)]
pub struct RowType {
    /// Which writes of the catalogs say how it is: with others, its name is looked up again.
    pub changes: u64,
    /// Its identifier.
    pub oid: Oid,
    /// The row of `pg_class` of its table or of itself.
    pub class: Rc<Row>,
    /// Its columns.
    pub desc: Rc<TupleDesc>,
}

/// What a variable of a trigger's function gets its value from the first time it is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Promise {
    Name,
    When,
    Level,
    Operation,
    Relation,
    TableName,
    TableSchema,
    ArgumentCount,
    Arguments,
    Event,
    Tag,
}

/// The query of a cursor variable declared with one.
#[derive(Debug)]
pub struct BoundCursor {
    /// The query.
    pub query: Expr,
    /// The variable that holds its arguments, if it has any.
    pub arguments: Option<usize>,
    /// `SCROLL` or `NO SCROLL`.
    pub scroll: Option<bool>,
}

/// A variable.
#[derive(Debug)]
pub struct Scalar {
    /// Its name.
    pub name: String,
    /// The line of its declaration.
    pub line: u32,
    /// Whether it is `CONSTANT`.
    pub constant: bool,
    /// Whether it is `NOT NULL`.
    pub not_null: bool,
    /// Its initial value.
    pub default: Option<Expr>,
    /// Its type.
    pub var_type: Rc<VarType>,
    /// The query of a cursor.
    pub cursor: Option<BoundCursor>,
    /// Where its value comes from, when it is of a trigger.
    pub promise: Option<Promise>,
}

/// A variable whose value is a row.
#[derive(Debug)]
pub struct Record {
    /// Its name.
    pub name: String,
    /// The line of its declaration.
    pub line: u32,
    /// Whether it is `CONSTANT`.
    pub constant: bool,
    /// Whether it is `NOT NULL`.
    pub not_null: bool,
    /// Its initial value.
    pub default: Option<Expr>,
    /// Its type, when it was declared with one.
    pub var_type: Option<Rc<VarType>>,
    /// The numbers of the fields the function names, the last one first.
    pub fields: Vec<usize>,
}

/// Several variables as one row.
#[derive(Clone, Debug)]
pub struct Several {
    /// The line where it is made.
    pub line: u32,
    /// The names of the fields.
    pub names: Vec<String>,
    /// The variables.
    pub vars: Vec<usize>,
    /// The columns, for the results of a function.
    pub desc: Option<Rc<TupleDesc>>,
}

/// A field of a record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// Its name.
    pub name: String,
    /// The record.
    pub record: usize,
}

/// Something an assignment can change or an expression can read.
#[derive(Debug)]
#[allow(missing_docs)]
pub enum Slot {
    Scalar(Scalar),
    Record(Record),
    Several(Several),
    Field(Field),
}

/// A text of SQL in the function.
#[derive(Debug)]
pub struct Expr {
    /// The text.
    pub text: String,
    /// What it is.
    pub mode: RawParseMode,
    /// The names in sight at its place.
    pub names: Names,
    /// Its plan, made the first time it runs.
    pub plan: PlanCell,
}

/// A condition of an exception handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    /// Any error that can be caught without naming it.
    Others,
    /// A code or a class.
    State(SqlState),
}

/// The handler of some errors.
#[derive(Debug)]
pub struct Handler {
    /// Which.
    pub conditions: Vec<Condition>,
    /// What it does.
    pub action: Vec<Stmt>,
}

/// The handlers of a block.
#[derive(Debug)]
pub struct Handlers {
    /// The variable `sqlstate`.
    pub sqlstate: usize,
    /// The variable `sqlerrm`.
    pub sqlerrm: usize,
    /// The handlers, in order.
    pub list: Vec<Handler>,
}

/// A block.
#[derive(Debug, Default)]
pub struct Block {
    /// Its label.
    pub label: Option<String>,
    /// The variables that get their initial value when it starts.
    pub variables: Vec<usize>,
    /// Its statements.
    pub body: Vec<Stmt>,
    /// Its handlers.
    pub handlers: Option<Handlers>,
}

/// The item of `GET DIAGNOSTICS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Diagnostic {
    RowCount,
    RoutineOid,
    Context,
    ErrorContext,
    ErrorDetail,
    ErrorHint,
    ReturnedSqlState,
    ColumnName,
    ConstraintName,
    DatatypeName,
    MessageText,
    TableName,
    SchemaName,
}

impl Diagnostic {
    /// The items, by their word.
    pub const WORDS: [(&'static str, Diagnostic); 13] = [
        ("row_count", Diagnostic::RowCount),
        ("pg_routine_oid", Diagnostic::RoutineOid),
        ("pg_context", Diagnostic::Context),
        ("pg_exception_detail", Diagnostic::ErrorDetail),
        ("pg_exception_hint", Diagnostic::ErrorHint),
        ("pg_exception_context", Diagnostic::ErrorContext),
        ("column_name", Diagnostic::ColumnName),
        ("constraint_name", Diagnostic::ConstraintName),
        ("pg_datatype_name", Diagnostic::DatatypeName),
        ("message_text", Diagnostic::MessageText),
        ("table_name", Diagnostic::TableName),
        ("schema_name", Diagnostic::SchemaName),
        ("returned_sqlstate", Diagnostic::ReturnedSqlState),
    ];

    /// Its word, as the errors write it.
    pub fn name(self) -> String {
        let word = Diagnostic::WORDS.iter().find(|(_, d)| *d == self).map_or("", |(w, _)| w);
        word.to_ascii_uppercase()
    }
}

/// An option of `RAISE … USING`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum RaiseOption {
    ErrCode,
    Message,
    Detail,
    Hint,
    Column,
    Constraint,
    Datatype,
    Table,
    Schema,
}

impl RaiseOption {
    /// The options, by their word.
    pub const WORDS: [(&'static str, RaiseOption); 9] = [
        ("errcode", RaiseOption::ErrCode),
        ("message", RaiseOption::Message),
        ("detail", RaiseOption::Detail),
        ("hint", RaiseOption::Hint),
        ("column", RaiseOption::Column),
        ("constraint", RaiseOption::Constraint),
        ("datatype", RaiseOption::Datatype),
        ("table", RaiseOption::Table),
        ("schema", RaiseOption::Schema),
    ];
}

/// `RAISE`.
#[derive(Debug)]
pub struct Raise {
    /// How serious the message is.
    pub severity: Severity,
    /// The condition it names.
    pub condition: Option<String>,
    /// The format of the message.
    pub message: Option<String>,
    /// What goes in the format.
    pub params: Vec<Expr>,
    /// The options.
    pub options: Vec<(RaiseOption, Expr)>,
}

/// The query of a loop or of a result that comes from a text worked out when it runs.
#[derive(Debug)]
pub struct Dynamic {
    /// The text.
    pub query: Expr,
    /// Its parameters.
    pub params: Vec<Expr>,
}

/// What a loop reads its rows from.
#[derive(Debug)]
pub enum RowSource {
    /// A query.
    Query(Expr),
    /// A query worked out.
    Dynamic(Dynamic),
    /// A cursor variable, with the arguments of its query.
    Cursor {
        /// The variable.
        cursor: usize,
        /// The arguments.
        arguments: Option<Expr>,
    },
}

/// What `OPEN` opens a cursor over.
#[derive(Debug)]
pub enum CursorSource {
    /// The query it was declared with, with its arguments.
    Bound(Option<Expr>),
    /// A query.
    Query(Expr),
    /// A query worked out.
    Dynamic(Dynamic),
}

/// `FETCH` or `MOVE`.
#[derive(Debug)]
pub struct Fetch {
    /// The variable of the cursor.
    pub cursor: usize,
    /// Where the row goes; `None` for `MOVE`.
    pub target: Option<usize>,
    /// Which rows.
    pub direction: FetchDirection,
    /// How many, `i64::MAX` for all.
    pub count: i64,
    /// How many, when it is worked out.
    pub count_expr: Option<Expr>,
}

/// An arm of `CASE`.
#[derive(Debug)]
pub struct When {
    /// The line where it starts.
    pub line: u32,
    /// Its condition.
    pub condition: Expr,
    /// What it does.
    pub body: Vec<Stmt>,
}

/// What a statement does.
#[derive(Debug)]
#[allow(missing_docs)]
pub enum StmtKind {
    Block(Block),
    Assign {
        target: usize,
        value: Expr,
    },
    If {
        arms: Vec<(Expr, Vec<Stmt>)>,
        otherwise: Vec<Stmt>,
    },
    Case {
        /// The value compared, and the variable that holds it.
        subject: Option<(Expr, usize)>,
        arms: Vec<When>,
        /// `None` without `ELSE`.
        otherwise: Option<Vec<Stmt>>,
    },
    Loop {
        label: Option<String>,
        body: Vec<Stmt>,
    },
    While {
        label: Option<String>,
        condition: Expr,
        body: Vec<Stmt>,
    },
    ForInteger {
        label: Option<String>,
        var: usize,
        lower: Expr,
        upper: Expr,
        step: Option<Expr>,
        reverse: bool,
        body: Vec<Stmt>,
    },
    ForRows {
        label: Option<String>,
        target: usize,
        source: RowSource,
        body: Vec<Stmt>,
    },
    ForEach {
        label: Option<String>,
        target: usize,
        slice: i32,
        array: Expr,
        body: Vec<Stmt>,
    },
    Exit {
        /// `EXIT`, or else `CONTINUE`.
        exit: bool,
        label: Option<String>,
        condition: Option<Expr>,
    },
    Return {
        value: Option<Expr>,
        var: Option<usize>,
    },
    ReturnNext {
        value: Option<Expr>,
        var: Option<usize>,
    },
    ReturnQuery(Expr),
    ReturnExecute(Dynamic),
    Raise(Raise),
    Assert {
        condition: Expr,
        message: Option<Expr>,
    },
    Sql {
        query: Expr,
        into: Option<usize>,
        strict: bool,
    },
    Execute {
        query: Dynamic,
        into: Option<usize>,
        strict: bool,
    },
    GetDiagnostics {
        stacked: bool,
        items: Vec<(usize, Diagnostic)>,
    },
    Open {
        cursor: usize,
        source: CursorSource,
        scroll: Option<bool>,
    },
    Fetch(Fetch),
    Close {
        cursor: usize,
    },
    Perform(Expr),
    Call {
        query: Expr,
        /// `CALL`, or else `DO`.
        is_call: bool,
    },
    Commit {
        chain: bool,
    },
    Rollback {
        chain: bool,
    },
}

/// A statement.
#[derive(Debug)]
pub struct Stmt {
    /// The line where it starts; 0 for the ones the text does not have.
    pub line: u32,
    /// What it does.
    pub kind: StmtKind,
}

impl Stmt {
    /// What the context of an error calls it.
    pub fn name(&self) -> &'static str {
        match &self.kind {
            StmtKind::Block(_) => "statement block",
            StmtKind::Assign { .. } => "assignment",
            StmtKind::If { .. } => "IF",
            StmtKind::Case { .. } => "CASE",
            StmtKind::Loop { .. } => "LOOP",
            StmtKind::While { .. } => "WHILE",
            StmtKind::ForInteger { .. } => "FOR with integer loop variable",
            StmtKind::ForRows { source: RowSource::Query(_), .. } => "FOR over SELECT rows",
            StmtKind::ForRows { source: RowSource::Cursor { .. }, .. } => "FOR over cursor",
            StmtKind::ForRows { source: RowSource::Dynamic(_), .. } => "FOR over EXECUTE statement",
            StmtKind::ForEach { .. } => "FOREACH over array",
            StmtKind::Exit { exit: true, .. } => "EXIT",
            StmtKind::Exit { .. } => "CONTINUE",
            StmtKind::Return { .. } => "RETURN",
            StmtKind::ReturnNext { .. } => "RETURN NEXT",
            StmtKind::ReturnQuery(_) | StmtKind::ReturnExecute(_) => "RETURN QUERY",
            StmtKind::Raise(_) => "RAISE",
            StmtKind::Assert { .. } => "ASSERT",
            StmtKind::Sql { .. } => "SQL statement",
            StmtKind::Execute { .. } => "EXECUTE",
            StmtKind::GetDiagnostics { stacked: true, .. } => "GET STACKED DIAGNOSTICS",
            StmtKind::GetDiagnostics { .. } => "GET DIAGNOSTICS",
            StmtKind::Open { .. } => "OPEN",
            StmtKind::Fetch(Fetch { target: None, .. }) => "MOVE",
            StmtKind::Fetch(_) => "FETCH",
            StmtKind::Close { .. } => "CLOSE",
            StmtKind::Perform(_) => "PERFORM",
            StmtKind::Call { is_call: true, .. } => "CALL",
            StmtKind::Call { .. } => "DO",
            StmtKind::Commit { .. } => "COMMIT",
            StmtKind::Rollback { .. } => "ROLLBACK",
        }
    }
}

/// What a function is called by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TriggerKind {
    /// A statement.
    #[default]
    Not,
    /// A trigger of a table.
    Row,
    /// An event trigger.
    Event,
}

/// What to do with a name that is a variable and a column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Conflict {
    /// Fail.
    #[default]
    Error,
    /// Take the variable.
    Variable,
    /// Take the column.
    Column,
}

/// The checks that a function can ask for, as warnings or errors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Checks {
    /// A variable that hides another.
    pub shadowed: bool,
    /// `SELECT INTO` with more than one row.
    pub too_many_rows: bool,
    /// An assignment of a row to another number of variables.
    pub multi_assignment: bool,
}

/// A function ready to run.
#[derive(Debug, Default)]
pub struct Function {
    /// Its name with its arguments.
    pub signature: String,
    /// Its identifier.
    pub oid: Oid,
    /// What it is called by.
    pub trigger: TriggerKind,
    /// The collation of its call.
    pub collation: Oid,
    /// The type of its result.
    pub result_type: Oid,
    /// Whether its result is a row.
    pub returns_row: bool,
    /// Whether the type of its result is a domain.
    pub returns_domain: bool,
    /// Whether it returns a set.
    pub returns_set: bool,
    /// Whether it cannot change data.
    pub read_only: bool,
    /// `prokind`.
    pub kind: u8,
    /// The variables of its arguments.
    pub arguments: Vec<usize>,
    /// The variable of its results.
    pub output: Option<usize>,
    /// The variable `found`.
    pub found: usize,
    /// The variables `new` and `old` of a trigger.
    pub new_old: Option<(usize, usize)>,
    /// What to do with an ambiguous name.
    pub conflict: Conflict,
    /// Whether the errors of `STRICT` say the parameters.
    pub print_strict_params: bool,
    /// The checks that warn.
    pub warnings: Checks,
    /// The checks that fail.
    pub errors: Checks,
    /// Its variables.
    pub slots: Vec<Slot>,
    /// Its body.
    pub action: Block,
    /// The line of its body.
    pub line: u32,
}

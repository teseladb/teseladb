//! What the commands that define objects (031) take from the analysis (028): the transformations of their trees and the
//! search of functions and operators by their types. It goes in a slot of the session, which the node and the tests fill:
//! `*s.slot::<Definitions>() = …`; a caller copies the function it needs and calls it with the session.

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};

use crate::{
    AlterTableStmt, CmdType, CreateForeignTableStmt, CreateStatsStmt, CreateStmt, DefElem,
    IndexStmt, Node, ObjectType, ObjectWithArgs, PartitionBoundSpec, Query, RuleStmt,
    TableLikeClause,
};

/// Where an expression of a definition is, which decides what it can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefinitionExpr {
    /// `CHECK` of a table.
    CheckConstraint,
    /// `CHECK` of a domain.
    DomainCheck,
    /// The default value of a column.
    ColumnDefault,
    /// The default value of a parameter of a function.
    FunctionDefault,
    /// The expression of a generated column.
    GeneratedColumn,
    /// An expression of an index.
    IndexExpression,
    /// The condition of a partial index.
    IndexPredicate,
    /// An expression of extended statistics.
    StatsExpression,
    /// `USING` of the new type of a column.
    AlterColTransform,
    /// The condition of a trigger, whose rows are `old` (1) and `new` (2).
    TriggerWhen,
    /// The condition of a policy.
    Policy,
    /// A bound of a partition.
    PartitionBound,
    /// An expression of the key of a partitioned table.
    PartitionExpression,
    /// `WHERE` of a publication, which is that of a query.
    Where,
    /// `WHERE` of `COPY FROM`.
    CopyWhere,
}

impl DefinitionExpr {
    /// Whether the expression ends as a condition: a `bool`, which the messages call by the name of its clause.
    pub fn is_condition(self) -> bool {
        use DefinitionExpr::*;
        matches!(
            self,
            CheckConstraint
                | DomainCheck
                | IndexPredicate
                | TriggerWhen
                | Policy
                | Where
                | CopyWhere
        )
    }
}

/// What the names of an expression mean.
#[derive(Clone, Copy, Debug)]
pub struct ExprScope<'a> {
    /// What it is.
    pub kind: DefinitionExpr,
    /// The relation whose columns it can name, as the entry 1; 0 for none.
    pub relation: Oid,
    /// What the name `value` is in the condition of a domain: its type, its modifier and its collation.
    pub value: Option<(Oid, i32, Oid)>,
    /// The text of the statement, which gives the errors their position.
    pub text: &'a str,
}

/// What `ALTER TABLE` becomes: what goes before, the command and what goes after.
#[derive(Clone, Debug, Default)]
pub struct AlterTableParts {
    /// The commands to run before.
    pub before: Vec<Node>,
    /// The command.
    pub stmt: AlterTableStmt,
    /// The commands to run after.
    pub after: Vec<Node>,
}

/// A rule ready to be kept.
#[derive(Clone, Debug)]
pub struct RuleDefinition<'a> {
    /// Its name.
    pub name: &'a str,
    /// Its relation.
    pub relation: Oid,
    /// Its condition.
    pub condition: Option<Node>,
    /// The event it is for.
    pub event: CmdType,
    /// Whether it runs in place of the command.
    pub instead: bool,
    /// Whether it replaces the one there is.
    pub replace: bool,
    /// Its actions.
    pub actions: Vec<Query>,
}

/// The actions of a rule and its condition.
pub type RuleBody = (Vec<Query>, Option<Node>);

/// An index like another of a relation with other column numbers.
#[derive(Clone, Copy, Debug)]
pub struct IndexClone<'a> {
    /// The table of the new index; 0 when it is not made yet.
    pub table: Oid,
    /// The index to copy.
    pub source: Oid,
    /// For each column of its table, its number in the new one.
    pub columns: &'a [i16],
}

/// The functions.
#[derive(Clone, Copy)]
pub struct Definitions {
    /// `LookupFuncWithArgs`: the function, procedure or aggregate of a command; 0 when it is not there and may not be.
    pub find_function: fn(&mut Session, ObjectType, &ObjectWithArgs, bool) -> SqlResult<Oid>,
    /// `LookupOperWithArgs`: the operator of a command; 0 when it is not there and may not be.
    pub find_operator: fn(&mut Session, &ObjectWithArgs, bool) -> SqlResult<Oid>,
    /// `transformExpr`, with `assign_expr_collations` and, for a condition, the conversion to `bool`.
    pub expression: fn(&mut Session, &Node, &ExprScope) -> SqlResult<Node>,
    /// `transformCreateStmt`: the commands `CREATE TABLE` is.
    pub create_table: fn(&mut Session, &CreateStmt, &str) -> SqlResult<Vec<Node>>,
    /// The same for `CREATE FOREIGN TABLE`, which stays one among them.
    pub create_foreign_table:
        fn(&mut Session, &CreateForeignTableStmt, &str) -> SqlResult<Vec<Node>>,
    /// `expandTableLikeClause`: the commands a `LIKE` leaves for when the table is made.
    pub table_like: fn(&mut Session, Oid, &TableLikeClause) -> SqlResult<Vec<Node>>,
    /// `transformAlterTableStmt`.
    pub alter_table: fn(&mut Session, Oid, &AlterTableStmt, &str) -> SqlResult<AlterTableParts>,
    /// `transformIndexStmt`.
    pub index: fn(&mut Session, Oid, &IndexStmt, &str) -> SqlResult<IndexStmt>,
    /// `generateClonedIndexStmt`, with the constraint of the index copied, or 0.
    pub clone_index: fn(&mut Session, &IndexClone) -> SqlResult<(IndexStmt, Oid)>,
    /// `transformStatsStmt`.
    pub statistics: fn(&mut Session, Oid, &CreateStatsStmt, &str) -> SqlResult<CreateStatsStmt>,
    /// `transformPartitionBound`, for a partition of this table.
    pub partition_bound:
        fn(&mut Session, Oid, &PartitionBoundSpec, &str) -> SqlResult<PartitionBoundSpec>,
    /// `transformCreateSchemaStmtElements`: the commands inside `CREATE SCHEMA`, in the order they run.
    /// It gets the name of the schema and the text of the statement, for the positions of the errors.
    pub schema_elements: fn(&mut Session, &[Node], &str, &str) -> SqlResult<Vec<Node>>,
    /// `transformRuleStmt`: the actions of a rule and its condition.
    pub rule: fn(&mut Session, &RuleStmt, &str) -> SqlResult<RuleBody>,
    /// `view_query_is_auto_updatable`: why the rows of a view with this query cannot be changed through it, or `None` when
    /// they can. With `true` it also needs a column that can be.
    pub not_updatable: fn(&mut Session, &Query, bool) -> SqlResult<Option<String>>,
    /// `DefineQueryRewrite`: keeps a rule and gives its identifier.
    pub define_rule: fn(&mut Session, &RuleDefinition) -> SqlResult<Oid>,
}

macro_rules! absent {
    ($name:literal) => {
        Err(SqlError::internal(concat!("the definition of ", $name, " of the session is not set")))
    };
}

impl Default for Definitions {
    fn default() -> Definitions {
        Definitions {
            find_function: |_, _, _, _| absent!("find_function"),
            find_operator: |_, _, _| absent!("find_operator"),
            expression: |_, _, _| absent!("expression"),
            create_table: |_, _, _| absent!("create_table"),
            create_foreign_table: |_, _, _| absent!("create_foreign_table"),
            table_like: |_, _, _| absent!("table_like"),
            alter_table: |_, _, _, _| absent!("alter_table"),
            index: |_, _, _, _| absent!("index"),
            clone_index: |_, _| absent!("clone_index"),
            statistics: |_, _, _, _| absent!("statistics"),
            partition_bound: |_, _, _, _| absent!("partition_bound"),
            schema_elements: |_, _, _, _| absent!("schema_elements"),
            rule: |_, _, _| absent!("rule"),
            not_updatable: |_, _, _| absent!("not_updatable"),
            define_rule: |_, _| absent!("define_rule"),
        }
    }
}

/// The commands that make objects there are, as text (028), for those a change of type makes again. In a slot of the session.
#[derive(Clone, Copy)]
pub struct WrittenCommands {
    /// `pg_get_constraintdef_command`: the `ALTER TABLE` or `ALTER DOMAIN` that adds a constraint.
    pub constraint: fn(&mut Session, Oid) -> SqlResult<String>,
    /// `pg_get_indexdef_string`: the `CREATE INDEX` of an index, with its tablespace.
    pub index: fn(&mut Session, Oid) -> SqlResult<String>,
    /// `pg_get_statisticsobjdef_string`: the `CREATE STATISTICS` of some statistics.
    pub statistics: fn(&mut Session, Oid) -> SqlResult<String>,
}

impl Default for WrittenCommands {
    fn default() -> WrittenCommands {
        const NONE: &str = "the session does not write the commands of its objects";
        WrittenCommands {
            constraint: |_, _| Err(SqlError::internal(NONE)),
            index: |_, _| Err(SqlError::internal(NONE)),
            statistics: |_, _| Err(SqlError::internal(NONE)),
        }
    }
}

/// What the analysis of the commands takes in turn from the crate that runs them (031), in a slot of the session, which it
/// fills.
#[derive(Clone, Copy)]
pub struct CommandFacts {
    /// `ChooseRelationName`: a name nothing has in a schema, from that of a table, that of a column and a label; with `true`
    /// no constraint has it either.
    pub free_name: fn(&mut Session, &str, Option<&str>, &str, Oid, bool) -> SqlResult<String>,
    /// `sequence_options`: the options that make a sequence like another.
    pub sequence_options: fn(&mut Session, Oid) -> SqlResult<Vec<DefElem>>,
    /// `untransformRelOptions`: the options of a relation, as a command writes them.
    pub written_options: fn(&[String]) -> SqlResult<Vec<DefElem>>,
}

impl Default for CommandFacts {
    fn default() -> CommandFacts {
        const NONE: &str = "the session has no commands that define objects";
        CommandFacts {
            free_name: |_, _, _, _, _, _| Err(SqlError::internal(NONE)),
            sequence_options: |_, _| Err(SqlError::internal(NONE)),
            written_options: |_| Err(SqlError::internal(NONE)),
        }
    }
}

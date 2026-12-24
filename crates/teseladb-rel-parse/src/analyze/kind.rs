//! Translated from parser/parse_node.h and ParseExprKindName of parser/parse_expr.c of the reference (see NOTICE). The
//! place an expression is in, which says what it can have.

/// The place an expression is in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExprKind {
    /// Not in an expression.
    #[default]
    None,
    /// One of an extension.
    Other,
    /// The condition of a join.
    JoinOn,
    /// The columns of a join.
    JoinUsing,
    /// A query in `FROM`.
    FromSubselect,
    /// A function in `FROM`.
    FromFunction,
    /// `WHERE`.
    Where,
    /// `HAVING`.
    Having,
    /// `FILTER`.
    Filter,
    /// The partition of a window.
    WindowPartition,
    /// The order of a window.
    WindowOrder,
    /// The frame of a window by its values.
    WindowFrameRange,
    /// The frame of a window by its rows.
    WindowFrameRows,
    /// The frame of a window by its groups.
    WindowFrameGroups,
    /// A column of a `SELECT`.
    SelectTarget,
    /// A column of an `INSERT`.
    InsertTarget,
    /// The value of a column of an `UPDATE`.
    UpdateSource,
    /// A column of an `UPDATE`.
    UpdateTarget,
    /// The condition of an action of `MERGE`.
    MergeWhen,
    /// `GROUP BY`.
    GroupBy,
    /// `ORDER BY`.
    OrderBy,
    /// `DISTINCT ON`.
    DistinctOn,
    /// `LIMIT`.
    Limit,
    /// `OFFSET`.
    Offset,
    /// `RETURNING`.
    Returning,
    /// `RETURNING` of a `MERGE`.
    MergeReturning,
    /// `VALUES`.
    Values,
    /// The only row of the `VALUES` of an `INSERT`.
    ValuesSingle,
    /// A constraint of a table.
    CheckConstraint,
    /// A constraint of a domain.
    DomainCheck,
    /// The default value of a column.
    ColumnDefault,
    /// The default value of an argument.
    FunctionDefault,
    /// A column of an index.
    IndexExpression,
    /// The condition of an index.
    IndexPredicate,
    /// A column of extended statistics.
    StatsExpression,
    /// The value of a column that changes its type.
    AlterColTransform,
    /// A parameter of `EXECUTE`.
    ExecuteParameter,
    /// The condition of a trigger.
    TriggerWhen,
    /// The condition of a policy.
    Policy,
    /// A bound of a partition.
    PartitionBound,
    /// The key of a partitioned table.
    PartitionExpression,
    /// An argument of `CALL`.
    CallArgument,
    /// The condition of `COPY FROM`.
    CopyWhere,
    /// The value of a generated column.
    GeneratedColumn,
    /// The mark of a cycle.
    CycleMark,
}

impl ExprKind {
    /// The name the messages give it.
    pub fn name(self) -> &'static str {
        match self {
            ExprKind::None => "invalid expression context",
            ExprKind::Other => "extension expression",
            ExprKind::JoinOn => "JOIN/ON",
            ExprKind::JoinUsing => "JOIN/USING",
            ExprKind::FromSubselect => "sub-SELECT in FROM",
            ExprKind::FromFunction => "function in FROM",
            ExprKind::Where => "WHERE",
            ExprKind::Having => "HAVING",
            ExprKind::Filter => "FILTER",
            ExprKind::WindowPartition => "window PARTITION BY",
            ExprKind::WindowOrder => "window ORDER BY",
            ExprKind::WindowFrameRange => "window RANGE",
            ExprKind::WindowFrameRows => "window ROWS",
            ExprKind::WindowFrameGroups => "window GROUPS",
            ExprKind::SelectTarget => "SELECT",
            ExprKind::InsertTarget => "INSERT",
            ExprKind::UpdateSource => "UPDATE",
            ExprKind::UpdateTarget => "UPDATE",
            ExprKind::MergeWhen => "MERGE WHEN",
            ExprKind::GroupBy => "GROUP BY",
            ExprKind::OrderBy => "ORDER BY",
            ExprKind::DistinctOn => "DISTINCT ON",
            ExprKind::Limit => "LIMIT",
            ExprKind::Offset => "OFFSET",
            ExprKind::Returning => "RETURNING",
            ExprKind::MergeReturning => "RETURNING",
            ExprKind::Values => "VALUES",
            ExprKind::ValuesSingle => "VALUES",
            ExprKind::CheckConstraint => "CHECK",
            ExprKind::DomainCheck => "CHECK",
            ExprKind::ColumnDefault => "DEFAULT",
            ExprKind::FunctionDefault => "DEFAULT",
            ExprKind::IndexExpression => "index expression",
            ExprKind::IndexPredicate => "index predicate",
            ExprKind::StatsExpression => "statistics expression",
            ExprKind::AlterColTransform => "USING",
            ExprKind::ExecuteParameter => "EXECUTE",
            ExprKind::TriggerWhen => "WHEN",
            ExprKind::Policy => "POLICY",
            ExprKind::PartitionBound => "partition bound",
            ExprKind::PartitionExpression => "PARTITION BY",
            ExprKind::CallArgument => "CALL",
            ExprKind::CopyWhere => "WHERE",
            ExprKind::GeneratedColumn => "GENERATED AS",
            ExprKind::CycleMark => "CYCLE",
        }
    }

    /// The place the messages say something is not allowed in.
    pub fn place(self) -> &'static str {
        match self {
            ExprKind::JoinOn | ExprKind::JoinUsing => "JOIN conditions",
            ExprKind::FromFunction => "functions in FROM",
            ExprKind::Policy => "policy expressions",
            ExprKind::MergeWhen => "MERGE WHEN conditions",
            ExprKind::CheckConstraint | ExprKind::DomainCheck => "check constraints",
            ExprKind::ColumnDefault | ExprKind::FunctionDefault => "DEFAULT expressions",
            ExprKind::IndexExpression => "index expressions",
            ExprKind::IndexPredicate => "index predicates",
            ExprKind::StatsExpression => "statistics expressions",
            ExprKind::AlterColTransform => "transform expressions",
            ExprKind::ExecuteParameter => "EXECUTE parameters",
            ExprKind::TriggerWhen => "trigger WHEN conditions",
            ExprKind::PartitionBound => "partition bound",
            ExprKind::PartitionExpression => "partition key expressions",
            ExprKind::CallArgument => "CALL arguments",
            ExprKind::CopyWhere => "COPY FROM WHERE conditions",
            ExprKind::GeneratedColumn => "column generation expressions",
            _ => self.name(),
        }
    }
}

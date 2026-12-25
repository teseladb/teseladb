//! Translated from `CreateCommandTag` of tcop/utility.c of the reference (see NOTICE): the name of each command, which the
//! client reads when it ends.

use teseladb_rel_nodes::{
    CmdType, DiscardMode, LockClauseStrength, Node, ObjectType, RepackCommand, TransactionStmtKind,
    VariableSetKind,
};

const UNKNOWN: &str = "???";

/// The tag of a command over a kind of object.
macro_rules! over {
    ($verb:literal, $kind:expr) => {
        match $kind {
            ObjectType::ObjectAccessMethod => concat!($verb, " ACCESS METHOD"),
            ObjectType::ObjectAggregate => concat!($verb, " AGGREGATE"),
            ObjectType::ObjectAttribute | ObjectType::ObjectType => concat!($verb, " TYPE"),
            ObjectType::ObjectCast => concat!($verb, " CAST"),
            ObjectType::ObjectCollation => concat!($verb, " COLLATION"),
            ObjectType::ObjectColumn
            | ObjectType::ObjectTable
            | ObjectType::ObjectTabconstraint => concat!($verb, " TABLE"),
            ObjectType::ObjectConversion => concat!($verb, " CONVERSION"),
            ObjectType::ObjectDatabase => concat!($verb, " DATABASE"),
            ObjectType::ObjectDomain | ObjectType::ObjectDomconstraint => concat!($verb, " DOMAIN"),
            ObjectType::ObjectEventTrigger => concat!($verb, " EVENT TRIGGER"),
            ObjectType::ObjectExtension => concat!($verb, " EXTENSION"),
            ObjectType::ObjectFdw => concat!($verb, " FOREIGN DATA WRAPPER"),
            ObjectType::ObjectForeignServer => concat!($verb, " SERVER"),
            ObjectType::ObjectForeignTable => concat!($verb, " FOREIGN TABLE"),
            ObjectType::ObjectFunction => concat!($verb, " FUNCTION"),
            ObjectType::ObjectIndex => concat!($verb, " INDEX"),
            ObjectType::ObjectLanguage => concat!($verb, " LANGUAGE"),
            ObjectType::ObjectLargeobject => concat!($verb, " LARGE OBJECT"),
            ObjectType::ObjectMatview => concat!($verb, " MATERIALIZED VIEW"),
            ObjectType::ObjectOpclass => concat!($verb, " OPERATOR CLASS"),
            ObjectType::ObjectOperator => concat!($verb, " OPERATOR"),
            ObjectType::ObjectOpfamily => concat!($verb, " OPERATOR FAMILY"),
            ObjectType::ObjectPolicy => concat!($verb, " POLICY"),
            ObjectType::ObjectProcedure => concat!($verb, " PROCEDURE"),
            ObjectType::ObjectPublication => concat!($verb, " PUBLICATION"),
            ObjectType::ObjectRole => concat!($verb, " ROLE"),
            ObjectType::ObjectRoutine => concat!($verb, " ROUTINE"),
            ObjectType::ObjectRule => concat!($verb, " RULE"),
            ObjectType::ObjectSchema => concat!($verb, " SCHEMA"),
            ObjectType::ObjectSequence => concat!($verb, " SEQUENCE"),
            ObjectType::ObjectSubscription => concat!($verb, " SUBSCRIPTION"),
            ObjectType::ObjectStatisticExt => concat!($verb, " STATISTICS"),
            ObjectType::ObjectTablespace => concat!($verb, " TABLESPACE"),
            ObjectType::ObjectTransform => concat!($verb, " TRANSFORM"),
            ObjectType::ObjectTrigger => concat!($verb, " TRIGGER"),
            ObjectType::ObjectTsconfiguration => concat!($verb, " TEXT SEARCH CONFIGURATION"),
            ObjectType::ObjectTsdictionary => concat!($verb, " TEXT SEARCH DICTIONARY"),
            ObjectType::ObjectTsparser => concat!($verb, " TEXT SEARCH PARSER"),
            ObjectType::ObjectTstemplate => concat!($verb, " TEXT SEARCH TEMPLATE"),
            ObjectType::ObjectView => concat!($verb, " VIEW"),
            _ => UNKNOWN,
        }
    };
}

/// The tag of a query, analysed or planned. That of one that locks rows says how, for the complaints of what only reads.
fn of_query(kind: CmdType, utility: Option<&Node>, row_marks: &[Node]) -> &'static str {
    match kind {
        CmdType::CmdSelect => match row_marks.first() {
            Some(Node::PlanRowMark(mark)) => of_lock(mark.strength),
            Some(Node::RowMarkClause(mark)) => of_lock(mark.strength),
            _ => "SELECT",
        },
        CmdType::CmdUpdate => "UPDATE",
        CmdType::CmdInsert => "INSERT",
        CmdType::CmdDelete => "DELETE",
        CmdType::CmdMerge => "MERGE",
        CmdType::CmdUtility => utility.map_or(UNKNOWN, of),
        _ => UNKNOWN,
    }
}

fn of_lock(strength: LockClauseStrength) -> &'static str {
    match strength {
        LockClauseStrength::LcsNone => "SELECT",
        LockClauseStrength::LcsForkeyshare => "SELECT FOR KEY SHARE",
        LockClauseStrength::LcsForshare => "SELECT FOR SHARE",
        LockClauseStrength::LcsFornokeyupdate => "SELECT FOR NO KEY UPDATE",
        LockClauseStrength::LcsForupdate => "SELECT FOR UPDATE",
    }
}

fn of_transaction(kind: TransactionStmtKind) -> &'static str {
    match kind {
        TransactionStmtKind::TransStmtBegin => "BEGIN",
        TransactionStmtKind::TransStmtStart => "START TRANSACTION",
        TransactionStmtKind::TransStmtCommit => "COMMIT",
        TransactionStmtKind::TransStmtRollback | TransactionStmtKind::TransStmtRollbackTo => {
            "ROLLBACK"
        }
        TransactionStmtKind::TransStmtSavepoint => "SAVEPOINT",
        TransactionStmtKind::TransStmtRelease => "RELEASE",
        TransactionStmtKind::TransStmtPrepare => "PREPARE TRANSACTION",
        TransactionStmtKind::TransStmtCommitPrepared => "COMMIT PREPARED",
        TransactionStmtKind::TransStmtRollbackPrepared => "ROLLBACK PREPARED",
    }
}

/// The tag of a statement, before it is analyzed.
pub fn of(node: &Node) -> &'static str {
    match node {
        Node::RawStmt(n) => n.stmt.as_ref().map_or(UNKNOWN, of),
        Node::PlannedStmt(n) => of_query(n.command_type, n.utility_stmt.as_ref(), &n.row_marks),
        Node::Query(n) => of_query(n.command_type, n.utility_stmt.as_ref(), &n.row_marks),
        Node::InsertStmt(_) => "INSERT",
        Node::DeleteStmt(_) => "DELETE",
        Node::UpdateStmt(_) => "UPDATE",
        Node::MergeStmt(_) => "MERGE",
        Node::SelectStmt(_) | Node::PLAssignStmt(_) => "SELECT",
        Node::TransactionStmt(n) => of_transaction(n.kind),
        Node::DeclareCursorStmt(_) => "DECLARE CURSOR",
        Node::ClosePortalStmt(n) if n.portalname.is_none() => "CLOSE CURSOR ALL",
        Node::ClosePortalStmt(_) => "CLOSE CURSOR",
        Node::FetchStmt(n) if n.ismove => "MOVE",
        Node::FetchStmt(_) => "FETCH",
        Node::CopyStmt(_) => "COPY",
        Node::PrepareStmt(_) => "PREPARE",
        Node::ExecuteStmt(_) => "EXECUTE",
        Node::DeallocateStmt(n) if n.name.is_none() => "DEALLOCATE ALL",
        Node::DeallocateStmt(_) => "DEALLOCATE",
        Node::NotifyStmt(_) => "NOTIFY",
        Node::ListenStmt(_) => "LISTEN",
        Node::UnlistenStmt(_) => "UNLISTEN",
        Node::VariableSetStmt(n) => match n.kind {
            VariableSetKind::VarReset | VariableSetKind::VarResetAll => "RESET",
            _ => "SET",
        },
        Node::VariableShowStmt(_) => "SHOW",
        Node::AlterSystemStmt(_) => "ALTER SYSTEM",
        Node::DiscardStmt(n) => match n.target {
            DiscardMode::DiscardAll => "DISCARD ALL",
            DiscardMode::DiscardPlans => "DISCARD PLANS",
            DiscardMode::DiscardTemp => "DISCARD TEMP",
            DiscardMode::DiscardSequences => "DISCARD SEQUENCES",
        },
        Node::DropStmt(n) => over!("DROP", n.remove_type),
        Node::RenameStmt(n) if n.rename_type == ObjectType::ObjectColumn => {
            over!("ALTER", n.relation_type)
        }
        Node::RenameStmt(n) => over!("ALTER", n.rename_type),
        Node::AlterObjectDependsStmt(n) => over!("ALTER", n.object_type),
        Node::AlterObjectSchemaStmt(n) => over!("ALTER", n.object_type),
        Node::AlterOwnerStmt(n) => over!("ALTER", n.object_type),
        Node::AlterTableMoveAllStmt(n) => over!("ALTER", n.objtype),
        Node::AlterTableStmt(n) => over!("ALTER", n.objtype),
        Node::AlterFunctionStmt(n) => over!("ALTER", n.objtype),
        Node::DefineStmt(n) => over!("CREATE", n.kind),
        Node::GrantStmt(n) if n.is_grant => "GRANT",
        Node::GrantStmt(_) => "REVOKE",
        Node::GrantRoleStmt(n) if n.is_grant => "GRANT ROLE",
        Node::GrantRoleStmt(_) => "REVOKE ROLE",
        Node::CreateFunctionStmt(n) if n.is_procedure => "CREATE PROCEDURE",
        Node::CreateFunctionStmt(_) => "CREATE FUNCTION",
        Node::VacuumStmt(n) if n.is_vacuumcmd => "VACUUM",
        Node::VacuumStmt(_) => "ANALYZE",
        Node::RepackStmt(n) if n.command == RepackCommand::RepackCommandCluster => "CLUSTER",
        Node::RepackStmt(_) => "REPACK",
        Node::CreateTableAsStmt(n) => match n.objtype {
            ObjectType::ObjectTable if n.is_select_into => "SELECT INTO",
            ObjectType::ObjectTable => "CREATE TABLE AS",
            ObjectType::ObjectMatview => "CREATE MATERIALIZED VIEW",
            _ => UNKNOWN,
        },
        other => of_definition(other),
    }
}

/// The tag of a command that has always the same.
fn of_definition(node: &Node) -> &'static str {
    match node {
        Node::CreateDomainStmt(_) => "CREATE DOMAIN",
        Node::CreateSchemaStmt(_) => "CREATE SCHEMA",
        Node::CreateStmt(_) => "CREATE TABLE",
        Node::CreateTableSpaceStmt(_) => "CREATE TABLESPACE",
        Node::DropTableSpaceStmt(_) => "DROP TABLESPACE",
        Node::AlterTableSpaceOptionsStmt(_) => "ALTER TABLESPACE",
        Node::CreateExtensionStmt(_) => "CREATE EXTENSION",
        Node::AlterExtensionStmt(_) | Node::AlterExtensionContentsStmt(_) => "ALTER EXTENSION",
        Node::CreateFdwStmt(_) => "CREATE FOREIGN DATA WRAPPER",
        Node::AlterFdwStmt(_) => "ALTER FOREIGN DATA WRAPPER",
        Node::CreateForeignServerStmt(_) => "CREATE SERVER",
        Node::AlterForeignServerStmt(_) => "ALTER SERVER",
        Node::CreateUserMappingStmt(_) => "CREATE USER MAPPING",
        Node::AlterUserMappingStmt(_) => "ALTER USER MAPPING",
        Node::DropUserMappingStmt(_) => "DROP USER MAPPING",
        Node::CreateForeignTableStmt(_) => "CREATE FOREIGN TABLE",
        Node::ImportForeignSchemaStmt(_) => "IMPORT FOREIGN SCHEMA",
        Node::TruncateStmt(_) => "TRUNCATE TABLE",
        Node::CommentStmt(_) => "COMMENT",
        Node::SecLabelStmt(_) => "SECURITY LABEL",
        Node::AlterDomainStmt(_) => "ALTER DOMAIN",
        Node::AlterDefaultPrivilegesStmt(_) => "ALTER DEFAULT PRIVILEGES",
        Node::CompositeTypeStmt(_) | Node::CreateEnumStmt(_) | Node::CreateRangeStmt(_) => {
            "CREATE TYPE"
        }
        Node::AlterEnumStmt(_) | Node::AlterTypeStmt(_) => "ALTER TYPE",
        Node::ViewStmt(_) => "CREATE VIEW",
        Node::IndexStmt(_) => "CREATE INDEX",
        Node::RuleStmt(_) => "CREATE RULE",
        Node::CreateSeqStmt(_) => "CREATE SEQUENCE",
        Node::AlterSeqStmt(_) => "ALTER SEQUENCE",
        Node::DoStmt(_) => "DO",
        Node::CreatedbStmt(_) => "CREATE DATABASE",
        Node::AlterDatabaseStmt(_)
        | Node::AlterDatabaseRefreshCollStmt(_)
        | Node::AlterDatabaseSetStmt(_) => "ALTER DATABASE",
        Node::DropdbStmt(_) => "DROP DATABASE",
        Node::LoadStmt(_) => "LOAD",
        Node::CallStmt(_) => "CALL",
        Node::ExplainStmt(_) => "EXPLAIN",
        Node::RefreshMatViewStmt(_) => "REFRESH MATERIALIZED VIEW",
        Node::CreateTransformStmt(_) => "CREATE TRANSFORM",
        Node::CreateTrigStmt(_) => "CREATE TRIGGER",
        Node::CreateEventTrigStmt(_) => "CREATE EVENT TRIGGER",
        Node::AlterEventTrigStmt(_) => "ALTER EVENT TRIGGER",
        Node::CreatePLangStmt(_) => "CREATE LANGUAGE",
        Node::CreateRoleStmt(_) => "CREATE ROLE",
        Node::AlterRoleStmt(_) | Node::AlterRoleSetStmt(_) => "ALTER ROLE",
        Node::DropRoleStmt(_) => "DROP ROLE",
        Node::DropOwnedStmt(_) => "DROP OWNED",
        Node::ReassignOwnedStmt(_) => "REASSIGN OWNED",
        Node::LockStmt(_) => "LOCK TABLE",
        Node::ConstraintsSetStmt(_) => "SET CONSTRAINTS",
        Node::CheckPointStmt(_) => "CHECKPOINT",
        Node::ReindexStmt(_) => "REINDEX",
        Node::CreateConversionStmt(_) => "CREATE CONVERSION",
        Node::CreateCastStmt(_) => "CREATE CAST",
        Node::CreateOpClassStmt(_) => "CREATE OPERATOR CLASS",
        Node::CreateOpFamilyStmt(_) => "CREATE OPERATOR FAMILY",
        Node::AlterOpFamilyStmt(_) => "ALTER OPERATOR FAMILY",
        Node::AlterOperatorStmt(_) => "ALTER OPERATOR",
        Node::AlterTSDictionaryStmt(_) => "ALTER TEXT SEARCH DICTIONARY",
        Node::AlterTSConfigurationStmt(_) => "ALTER TEXT SEARCH CONFIGURATION",
        Node::CreatePolicyStmt(_) => "CREATE POLICY",
        Node::AlterPolicyStmt(_) => "ALTER POLICY",
        Node::CreateAmStmt(_) => "CREATE ACCESS METHOD",
        Node::CreatePublicationStmt(_) => "CREATE PUBLICATION",
        Node::AlterPublicationStmt(_) => "ALTER PUBLICATION",
        Node::CreateSubscriptionStmt(_) => "CREATE SUBSCRIPTION",
        Node::AlterSubscriptionStmt(_) => "ALTER SUBSCRIPTION",
        Node::DropSubscriptionStmt(_) => "DROP SUBSCRIPTION",
        Node::AlterCollationStmt(_) => "ALTER COLLATION",
        Node::CreateStatsStmt(_) => "CREATE STATISTICS",
        Node::AlterStatsStmt(_) => "ALTER STATISTICS",
        Node::WaitStmt(_) => "WAIT",
        _ => UNKNOWN,
    }
}

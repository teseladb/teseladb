//! Translated from `alter_table_type_to_string` of commands/tablecmds.c of the reference (see NOTICE).

use teseladb_rel_nodes::AlterTableType::{self, *};

/// What the errors call a step of the command. One that only this server makes has no name.
pub(super) fn action(step: AlterTableType) -> Option<&'static str> {
    Some(match step {
        AtAddColumn | AtAddColumnToView => "ADD COLUMN",
        AtColumnDefault | AtCookedColumnDefault => "ALTER COLUMN ... SET DEFAULT",
        AtDropNotNull => "ALTER COLUMN ... DROP NOT NULL",
        AtSetNotNull => "ALTER COLUMN ... SET NOT NULL",
        AtSetExpression => "ALTER COLUMN ... SET EXPRESSION",
        AtDropExpression => "ALTER COLUMN ... DROP EXPRESSION",
        AtSetStatistics => "ALTER COLUMN ... SET STATISTICS",
        AtSetOptions => "ALTER COLUMN ... SET",
        AtResetOptions => "ALTER COLUMN ... RESET",
        AtSetStorage => "ALTER COLUMN ... SET STORAGE",
        AtSetCompression => "ALTER COLUMN ... SET COMPRESSION",
        AtDropColumn => "DROP COLUMN",
        AtAddConstraint | AtReAddConstraint | AtReAddDomainConstraint | AtAddIndexConstraint => {
            "ADD CONSTRAINT"
        }
        AtAlterConstraint => "ALTER CONSTRAINT",
        AtValidateConstraint => "VALIDATE CONSTRAINT",
        AtDropConstraint => "DROP CONSTRAINT",
        AtAlterColumnType => "ALTER COLUMN ... SET DATA TYPE",
        AtAlterColumnGenericOptions => "ALTER COLUMN ... OPTIONS",
        AtChangeOwner => "OWNER TO",
        AtClusterOn => "CLUSTER ON",
        AtDropCluster => "SET WITHOUT CLUSTER",
        AtSetAccessMethod => "SET ACCESS METHOD",
        AtSetLogged => "SET LOGGED",
        AtSetUnLogged => "SET UNLOGGED",
        AtDropOids => "SET WITHOUT OIDS",
        AtSetTableSpace => "SET TABLESPACE",
        AtSetRelOptions => "SET",
        AtResetRelOptions => "RESET",
        AtEnableTrig => "ENABLE TRIGGER",
        AtEnableAlwaysTrig => "ENABLE ALWAYS TRIGGER",
        AtEnableReplicaTrig => "ENABLE REPLICA TRIGGER",
        AtDisableTrig => "DISABLE TRIGGER",
        AtEnableTrigAll => "ENABLE TRIGGER ALL",
        AtDisableTrigAll => "DISABLE TRIGGER ALL",
        AtEnableTrigUser => "ENABLE TRIGGER USER",
        AtDisableTrigUser => "DISABLE TRIGGER USER",
        AtEnableRule => "ENABLE RULE",
        AtEnableAlwaysRule => "ENABLE ALWAYS RULE",
        AtEnableReplicaRule => "ENABLE REPLICA RULE",
        AtDisableRule => "DISABLE RULE",
        AtAddInherit => "INHERIT",
        AtDropInherit => "NO INHERIT",
        AtAddOf => "OF",
        AtDropOf => "NOT OF",
        AtReplicaIdentity => "REPLICA IDENTITY",
        AtEnableRowSecurity => "ENABLE ROW SECURITY",
        AtDisableRowSecurity => "DISABLE ROW SECURITY",
        AtForceRowSecurity => "FORCE ROW SECURITY",
        AtNoForceRowSecurity => "NO FORCE ROW SECURITY",
        AtGenericOptions => "OPTIONS",
        AtAttachPartition => "ATTACH PARTITION",
        AtDetachPartition => "DETACH PARTITION",
        AtDetachPartitionFinalize => "DETACH PARTITION ... FINALIZE",
        AtAddIdentity => "ALTER COLUMN ... ADD IDENTITY",
        AtSetIdentity => "ALTER COLUMN ... SET",
        AtDropIdentity => "ALTER COLUMN ... DROP IDENTITY",
        AtAddIndex | AtReAddIndex | AtReAddComment | AtReplaceRelOptions | AtReAddStatistics => {
            return None;
        }
    })
}

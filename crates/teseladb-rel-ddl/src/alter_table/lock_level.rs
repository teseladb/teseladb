//! Translated from `AlterTableGetLockLevel` of commands/tablecmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::lock;
use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::AlterTableType::*;
use teseladb_rel_nodes::{AlterTableCmd, ConstrType, Node};

use super::options::list;
use crate::reloptions;

fn of_step(step: &AlterTableCmd) -> SqlResult<i32> {
    Ok(match step.subtype {
        AtEnableTrig | AtEnableAlwaysTrig | AtEnableReplicaTrig | AtEnableTrigAll
        | AtEnableTrigUser | AtDisableTrig | AtDisableTrigAll | AtDisableTrigUser => {
            lock::SHARE_ROW_EXCLUSIVE
        }
        AtAddConstraint | AtReAddConstraint | AtReAddDomainConstraint => match &step.def {
            Some(Node::Constraint(c)) if c.contype == ConstrType::ConstrForeign => {
                lock::SHARE_ROW_EXCLUSIVE
            }
            _ => lock::ACCESS_EXCLUSIVE,
        },
        AtSetStatistics
        | AtClusterOn
        | AtDropCluster
        | AtSetOptions
        | AtResetOptions
        | AtValidateConstraint
        | AtAttachPartition
        | AtDetachPartitionFinalize => lock::SHARE_UPDATE_EXCLUSIVE,
        AtSetRelOptions | AtResetRelOptions => reloptions::lock_level(list(step.def.as_ref())?)?,
        AtDetachPartition => match &step.def {
            Some(Node::PartitionCmd(detach)) if detach.concurrent => lock::SHARE_UPDATE_EXCLUSIVE,
            _ => lock::ACCESS_EXCLUSIVE,
        },
        _ => lock::ACCESS_EXCLUSIVE,
    })
}

/// The lock a command needs on its table and on its children: the strongest of those of its steps.
pub(crate) fn lock_level(steps: &[AlterTableCmd]) -> SqlResult<i32> {
    let mut level = lock::SHARE_UPDATE_EXCLUSIVE;
    for step in steps {
        level = level.max(of_step(step)?);
    }
    Ok(level)
}

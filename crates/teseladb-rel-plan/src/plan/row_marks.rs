//! Translated from `preprocess_rowmarks` and `select_rowmark_type` of optimizer/plan/planner.c of the reference (see NOTICE): the
//! rows that are locked.

use teseladb_rel_core::ids::pg_class::RELKIND_FOREIGN_TABLE;
use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::{
    CmdType, LockClauseStrength, LockWaitPolicy, Node, PlanRowMark, RTEKind, RangeTblEntry,
    RowMarkClause, RowMarkType,
};
use teseladb_rel_parse::analyze::statement::check_select_locking;

use crate::foreign;
use crate::info::{Planner, RootId};
use crate::prep::jointree::relids_in_from;

/// `preprocess_rowmarks`: which rows are locked, and which have to be found again if another transaction changed the one that
/// is written.
pub(super) fn preprocess_rowmarks(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let parse = &p.st[root].parse;
    let writes =
        matches!(parse.command_type, CmdType::CmdUpdate | CmdType::CmdDelete | CmdType::CmdMerge);
    if parse.row_marks.is_empty() && !writes {
        return Ok(());
    }
    let parse = parse.clone();
    if let Some(Node::RowMarkClause(first)) = parse.row_marks.first() {
        // The one that wrote the query could not see it when the lock is of a view.
        check_select_locking(&parse, first.strength)?;
    }
    let from = parse.jointree.unwrap_or_default();
    let mut rels = relids_in_from(&from, false, false)?;
    rels.remove(parse.result_relation as usize);
    let mut marks = Vec::new();
    let mut mark = |p: &mut Planner<'_>, clause: RowMarkClause, kind: RowMarkType| {
        p.st.glob.last_row_mark_id += 1;
        marks.push(PlanRowMark {
            rti: clause.rti,
            prti: clause.rti,
            rowmark_id: p.st.glob.last_row_mark_id,
            mark_type: kind,
            all_mark_types: 1 << kind as i32,
            strength: clause.strength,
            wait_policy: clause.wait_policy,
            is_parent: false,
        });
    };
    for node in parse.row_marks {
        let Node::RowMarkClause(clause) = node else { continue };
        let rte = p.st[root].rte(clause.rti as i32)?;
        // The rows of a subquery are locked by the marks inside it.
        if rte.rtekind != RTEKind::RteRelation {
            continue;
        }
        let kind = row_mark_type(p.s, rte, clause.strength)?;
        rels.remove(clause.rti as usize);
        mark(p, *clause, kind);
    }
    for rti in rels.iter() {
        let kind = row_mark_type(p.s, p.st[root].rte(rti as i32)?, LockClauseStrength::LcsNone)?;
        let clause = RowMarkClause {
            rti: rti as u32,
            strength: LockClauseStrength::LcsNone,
            wait_policy: LockWaitPolicy::LockWaitBlock,
            pushed_down: false,
        };
        mark(p, clause, kind);
    }
    p.st[root].row_marks = marks;
    Ok(())
}

/// `select_rowmark_type`.
pub(crate) fn row_mark_type(
    s: &mut Session,
    rte: &RangeTblEntry,
    strength: LockClauseStrength,
) -> SqlResult<RowMarkType> {
    if rte.rtekind != RTEKind::RteRelation {
        return Ok(RowMarkType::RowMarkCopy);
    }
    if rte.relkind == RELKIND_FOREIGN_TABLE {
        return foreign::row_mark(s, rte, strength);
    }
    Ok(match strength {
        LockClauseStrength::LcsNone => RowMarkType::RowMarkReference,
        LockClauseStrength::LcsForkeyshare => RowMarkType::RowMarkKeyshare,
        LockClauseStrength::LcsForshare => RowMarkType::RowMarkShare,
        LockClauseStrength::LcsFornokeyupdate => RowMarkType::RowMarkNokeyexclusive,
        LockClauseStrength::LcsForupdate => RowMarkType::RowMarkExclusive,
    })
}

//! Applying the commands of the rows of SQL (033, contract `range-commands-sql.md`): the intents as the leader worked
//! them out, the versions of those that committed and the numbers of the sequences.

use teseladb_lsm::{Kind, VersionWrite};

use super::{ApplyCtx, ApplyError, RangeSm};
use crate::command::{DedupKey, RowsKind};
use crate::intents::{IntentOp, TxnId};
use crate::rows::Change;
use teseladb_types::GroupId;

/// The type of the value that keeps where a sequence is.
pub const SEQUENCE_VALUE: u8 = 1;

/// The bytes of a version.
fn stored(op: &IntentOp) -> (Kind, Vec<u8>) {
    match op {
        IntentOp::Put { value_type, value } => {
            (Kind::Put, [&[*value_type][..], value.as_slice()].concat())
        }
        IntentOp::Delete => (Kind::Delete, Vec::new()),
    }
}

/// What names the commit in one entry of a transaction among the idempotence records of its range.
pub(crate) fn done_name(txn: TxnId) -> DedupKey {
    DedupKey { lsid: txn.0, txn_number: 0, stmt_id: crate::onepc::COMMIT_STMT }
}

fn done_key(g: GroupId, txn: TxnId) -> Vec<u8> {
    let name = done_name(txn);
    super::dedup_key(g, name.lsid, name.txn_number, name.stmt_id)
}

impl RangeSm {
    pub(super) fn apply_rows(
        &mut self,
        kind: &RowsKind,
        changes: &[Change],
        live_delta: i64,
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        self.check_txn_keys(changes.iter().map(|c| c.key.as_slice()), ctx)?;
        let commits: Vec<_> =
            changes.iter().map(|c| c.commit.as_ref().map(|(ts, op)| (*ts, stored(op)))).collect();
        let intents: Vec<_> =
            changes.iter().map(|c| c.intent.as_ref().map(crate::intents::Intent::encode)).collect();
        let mut versions = Vec::with_capacity(changes.len() * 2 + 2);
        for ((c, commit), intent) in changes.iter().zip(&commits).zip(&intents) {
            let key = c.key.as_slice();
            // What takes the mark of the intent takes its place.
            let at = c.replaces.filter(|_| c.stays).unwrap_or(ctx.ts);
            let covered = |old| {
                (intent.is_some() && at == old) || commit.as_ref().is_some_and(|(ts, _)| *ts == old)
            };
            if let Some(ts) = c.replaces.filter(|old| !covered(*old)) {
                versions.push(VersionWrite { key, ts, kind: Kind::Retract, value: &[] });
            }
            if let Some((ts, (kind, value))) = commit {
                versions.push(VersionWrite { key, ts: *ts, kind: *kind, value });
            }
            if let Some(value) = intent {
                versions.push(VersionWrite { key, ts: at, kind: Kind::Intent, value });
            }
        }
        // Whoever asks again for a commit whose answer was lost finds that it was done (`spec/tla/KeptWrites.tla`).
        let decision = match kind {
            RowsKind::Commit(done) => {
                let result = crate::onepc::COMMITTED;
                Some((
                    done_key(self.range, done.txn),
                    super::record_value_reaching(ctx.ts, &done.reach, result),
                ))
            }
            _ => None,
        };
        if let Some((key, value)) = &decision {
            versions.push(VersionWrite { key, ts: ctx.ts, kind: Kind::Put, value });
        }
        // It writes below the mark of the entry, as a resolution does: a scan outside the core that misses it finds the
        // note when it ends (005 FR-031).
        let below = |c: &Change| c.stays || c.commit.as_ref().is_some_and(|(ts, _)| *ts < ctx.ts);
        if changes.iter().any(below) {
            self.resolved.fetch_max(ctx.index, std::sync::atomic::Ordering::SeqCst);
        }
        let live = self.live.saturating_add_signed(live_delta);
        self.write_txn_entry(versions, (Some(live), None), 0, ctx)?;
        // Once they can be read: who counts first and reads after finds them in one or in the other.
        if let Some(written) = &self.written {
            written.note_changes(self.core.map_or(0, usize::from), changes);
        }
        Ok(())
    }

    pub(super) fn apply_sequence(
        &mut self,
        key: &[u8],
        state: &[u8],
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        self.check_txn_keys([key], ctx)?;
        let value = [&[SEQUENCE_VALUE][..], state].concat();
        let versions = vec![VersionWrite { key, ts: ctx.ts, kind: Kind::Put, value: &value }];
        self.write_txn_entry(versions, (None, None), 0, ctx)
    }
}

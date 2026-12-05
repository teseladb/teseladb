//! Applying the commands of 008 (contract `txn-protocol.md`): `PutIntents` writes intents at the
//! entry's mark, retracting the transaction's own earlier intent on each key; `EndTxn` and
//! `PushTxn` write the record the leader evaluated; `ResolveIntents` retracts intents and writes
//! their commits. Every version of an entry goes into one memtable, with the range's last mark
//! (and its live bytes for a resolution) at the entry's mark.

use teseladb_lsm::{Kind, VersionWrite};

use super::{ApplyCtx, ApplyError, RangeSm, encode_hlc, last_mark_key, live_key};
use crate::command::{IntentPut, Resolution};
use crate::intents::{Intent, IntentOp, TxnId, TxnRecord, TxnStatus, record_key};

impl RangeSm {
    /// Fails the entry if the range is frozen or a key is outside it.
    fn check_txn_keys<'k>(
        &self,
        keys: impl IntoIterator<Item = &'k [u8]>,
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        if self.frozen != 0 {
            return Err(ApplyError(format!(
                "range {}: entry {} writes while the range is frozen for merge {}",
                self.range.0, ctx.index, self.frozen
            )));
        }
        match keys.into_iter().find(|k| !self.inside(k)) {
            Some(key) => Err(ApplyError(format!(
                "range {}: entry {} writes {key:?} outside the range",
                self.range.0, ctx.index
            ))),
            None => Ok(()),
        }
    }

    /// Writes `versions` and the range's last mark as entry `ctx.index`, with the change of each
    /// collection's live documents the leader computed, if it did, and `intents`, the change of
    /// the intents not resolved yet on keys of documents (007 FR-039), which goes in its own
    /// eight-byte local key.
    fn write_txn_entry(
        &mut self,
        versions: Vec<VersionWrite<'_>>,
        (live, docs): (Option<u64>, Option<&[(crate::doc_count::Coll, crate::doc_count::Change)]>),
        intents: i64,
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        // An entry the LSM held when the range opened is in the intents, the counts and the live
        // bytes it opened with (`held_mark`): it changes none of them again.
        let held = ctx.ts <= self.held_mark;
        let live = live.filter(|_| !held);
        // The intents change in place (no copy of the counts) and their own eight-byte key goes
        // with the entry; once per entry, whatever its number of keys.
        let intents_writes = match intents {
            0 => Vec::new(),
            _ if held => {
                self.intents_at = ctx.index;
                Vec::new()
            }
            delta => self.change_intents(delta, ctx.index),
        };
        let (mark_key, mark) = (last_mark_key(self.range), encode_hlc(ctx.ts));
        let (live_key, live_value) =
            (live_key(self.range), live.unwrap_or(self.live).to_be_bytes());
        let mut versions: Vec<VersionWrite<'_>> = versions.into_iter().collect();
        // A commit of documents that does not say by how many each collection changes leaves the
        // counts estimated from this entry (007 FR-039, T073 step 6).
        let documents = versions.iter().any(|v| {
            matches!(v.kind, Kind::Put | Kind::Delete)
                && crate::doc_count::document_of(v.key).is_some()
        });
        let counts = match docs {
            // Kept for a recount at an earlier entry, as every counted change.
            Some(delta) if held => {
                if !delta.is_empty() {
                    self.remember(ctx.index, delta.to_vec());
                }
                None
            }
            Some(delta) => self.counts_change_write(ctx.index, delta),
            None if held => None,
            None => documents.then(|| self.counts_dirty_write(ctx.index)).flatten(),
        };
        if let Some((key, value)) = &counts {
            versions.push(VersionWrite { key, ts: ctx.ts, kind: Kind::Put, value });
        }
        // A key once per entry: the counts' key written above, if any, holds the newest counts.
        for (key, value) in &intents_writes {
            if counts.as_ref().is_none_or(|(k, _)| k != key) {
                versions.push(VersionWrite { key, ts: ctx.ts, kind: Kind::Put, value });
            }
        }
        versions.push(VersionWrite { key: &mark_key, ts: ctx.ts, kind: Kind::Put, value: &mark });
        if live.is_some() {
            versions.push(VersionWrite {
                key: &live_key,
                ts: ctx.ts,
                kind: Kind::Put,
                value: &live_value,
            });
        }
        self.note_multikey(ctx.index, versions.iter().map(|v| v.key));
        if ctx.index > self.in_files {
            self.lsm.borrow_mut().write_versions(self.range, ctx.index, &versions).map_err(
                |e| ApplyError(format!("range {}: entry {}: {e}", self.range.0, ctx.index)),
            )?;
        }
        self.last_write = ctx.index;
        self.last_mark = ctx.ts;
        if let Some(live) = live {
            self.live = live;
        }
        Ok(())
    }

    pub(super) fn apply_put_intents(
        &mut self,
        txn: TxnId,
        record_key: &[u8],
        intents: &[IntentPut],
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        self.check_txn_keys(intents.iter().map(|i| i.key.as_slice()), ctx)?;
        let payloads: Vec<Vec<u8>> = intents
            .iter()
            .map(|i| Intent { txn, record_key: record_key.to_vec(), op: i.op.clone() }.encode())
            .collect();
        let mut versions = Vec::with_capacity(intents.len() * 2 + 1);
        for (i, payload) in intents.iter().zip(&payloads) {
            if let Some(old) = i.replaces {
                versions.push(VersionWrite {
                    key: &i.key,
                    ts: old,
                    kind: Kind::Retract,
                    value: &[],
                });
            }
            versions.push(VersionWrite {
                key: &i.key,
                ts: ctx.ts,
                kind: Kind::Intent,
                value: payload,
            });
        }
        // An intent that replaces its transaction's own earlier one on the key adds none.
        let added = documents(intents.iter().filter(|i| i.replaces.is_none()).map(|i| &i.key));
        self.write_txn_entry(versions, (None, None), added, ctx)
    }

    pub(super) fn apply_record(
        &mut self,
        record: &TxnRecord,
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        let key = record_key(record.txn);
        self.check_txn_keys([key.as_slice()], ctx)?;
        let value = record.encode();
        let versions = vec![VersionWrite { key: &key, ts: ctx.ts, kind: Kind::Put, value: &value }];
        self.write_txn_entry(versions, (None, None), 0, ctx)
    }

    /// Deletes the record of `txn` at the entry's mark (008 record GC).
    pub(super) fn apply_forget(&mut self, txn: TxnId, ctx: &ApplyCtx) -> Result<(), ApplyError> {
        let key = record_key(txn);
        self.check_txn_keys([key.as_slice()], ctx)?;
        let versions = vec![VersionWrite { key: &key, ts: ctx.ts, kind: Kind::Delete, value: &[] }];
        self.write_txn_entry(versions, (None, None), 0, ctx)
    }

    pub(super) fn apply_resolve(
        &mut self,
        (status, commit_ts): (TxnStatus, teseladb_hlc::Hlc),
        resolutions: &[Resolution],
        (live_delta, docs): (i64, Option<&[(crate::doc_count::Coll, crate::doc_count::Change)]>),
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        self.check_txn_keys(resolutions.iter().map(|r| r.key.as_slice()), ctx)?;
        let committed = status == TxnStatus::Committed;
        if status == TxnStatus::Pending
            || resolutions.iter().any(|r| r.commit.is_some() != committed)
        {
            return Err(ApplyError(format!(
                "range {}: entry {} resolves intents of a transaction in state {status:?} with \
                 commits that do not match it",
                self.range.0, ctx.index
            )));
        }
        let stored: Vec<Option<(Kind, Vec<u8>)>> = resolutions
            .iter()
            .map(|r| {
                r.commit.as_ref().map(|op| match op {
                    IntentOp::Put { value_type, value } => {
                        (Kind::Put, [&[*value_type][..], value].concat())
                    }
                    IntentOp::Delete => (Kind::Delete, Vec::new()),
                })
            })
            .collect();
        let mut versions = Vec::with_capacity(resolutions.len() * 2 + 2);
        for (r, commit) in resolutions.iter().zip(&stored) {
            // A commit at the intent's own mark replaces it; otherwise the intent is retracted.
            if commit.is_none() || r.intent_ts != commit_ts {
                versions.push(VersionWrite {
                    key: &r.key,
                    ts: r.intent_ts,
                    kind: Kind::Retract,
                    value: &[],
                });
            }
            if let Some((kind, value)) = commit {
                versions.push(VersionWrite { key: &r.key, ts: commit_ts, kind: *kind, value });
            }
        }
        // The versions a commit gives the documents of an index's collection wait for their
        // derived write at the commit mark, a deletion too (026 FR-068, FR-069).
        let pending = if committed {
            let committed_puts = resolutions.iter().filter_map(|r| match &r.commit {
                Some(IntentOp::Put { value_type, value }) => {
                    Some((r.key.as_slice(), *value_type, value.as_slice()))
                }
                _ => None,
            });
            let deletes: Vec<Vec<u8>> = resolutions
                .iter()
                .filter(|r| matches!(r.commit, Some(IntentOp::Delete)))
                .map(|r| r.key.clone())
                .collect();
            self.derived.pending_writes(self.range, commit_ts, committed_puts, &deletes)
        } else {
            Vec::new()
        };
        for (_, _, key) in &pending {
            versions.push(VersionWrite {
                key,
                ts: ctx.ts,
                kind: Kind::Put,
                value: &super::derived::FIRST_ORDINAL,
            });
        }
        // The counter never goes below zero: a delta the leader got wrong cannot wrap it.
        let live = self.live.saturating_add_signed(live_delta);
        // Before the versions: a scan outside the core that reads any of them, or misses an
        // intent they retract, finds the note when it ends (005 FR-031).
        self.resolved.fetch_max(ctx.index, std::sync::atomic::Ordering::SeqCst);
        // Each resolution takes the intent of its key away, committed or aborted.
        let resolved = -documents(resolutions.iter().map(|r| &r.key));
        self.write_txn_entry(versions, (Some(live), docs), resolved, ctx)?;
        self.derived.note_pending(commit_ts, pending);
        Ok(())
    }
}

/// How many of `keys` are keys of documents: the intents a recount meets (007 FR-039).
fn documents<'k>(keys: impl Iterator<Item = &'k Vec<u8>>) -> i64 {
    let n = keys.filter(|k| crate::doc_count::document_of(k).is_some()).count();
    i64::try_from(n).unwrap_or(i64::MAX)
}

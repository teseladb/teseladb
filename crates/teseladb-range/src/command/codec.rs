//! A range's command as the payload of its envelope: [`Command::encode`] and [`Command::decode`], with the records,
//! documents' counts and marks each kind carries.

use super::*;

fn put_record(e: &mut Encoder, r: &DedupRecord) {
    e.u128(r.lsid).i64(r.txn_number).u32(r.stmt_id).bytes(&r.result);
}

fn get_record(d: &mut Decoder<'_>) -> Result<DedupRecord, DecodeError> {
    Ok(DedupRecord {
        lsid: d.u128()?,
        txn_number: d.i64()?,
        stmt_id: d.u32()?,
        result: d.bytes()?.to_vec(),
        reaching: false,
    })
}

/// Writes the change of each collection's live documents of a counted command.
/// The change of each collection's documents of a command; with `sized`, its bytes too.
type Docs = [(crate::doc_count::Coll, crate::doc_count::Change)];

/// Whether a change of documents says the bytes of every collection it changes, so that its
/// command goes in a kind of [`FORMAT_SIZED`]. An empty one changes nothing.
pub(super) fn sized(docs: &Docs) -> bool {
    !docs.is_empty() && docs.iter().all(|(_, c)| c.size.is_some())
}

fn put_docs(e: &mut Encoder, docs: &Docs) {
    let sized = sized(docs);
    e.var(docs.len() as u64);
    for ((tenant, collection), c) in docs {
        e.u32(*tenant).u32(*collection).var(zigzag(c.docs));
        if let (true, Some((bytes, keys))) = (sized, c.size) {
            e.var(zigzag(bytes)).var(zigzag(keys));
        }
    }
}

/// Reads what [`put_docs`] wrote; `sized` for a kind of [`FORMAT_SIZED`].
fn get_docs(
    d: &mut Decoder<'_>,
    sized: bool,
) -> Result<Vec<(crate::doc_count::Coll, crate::doc_count::Change)>, DecodeError> {
    let n = d.var()?;
    let mut docs = Vec::new();
    for _ in 0..n {
        let coll = (d.u32()?, d.u32()?);
        let n = unzigzag(d.var()?);
        let change = match sized {
            true => crate::doc_count::Change::sized(n, unzigzag(d.var()?), unzigzag(d.var()?)),
            false => crate::doc_count::Change::docs(n),
        };
        docs.push((coll, change));
    }
    Ok(docs)
}

fn put_hlc(e: &mut Encoder, ts: Hlc) {
    e.u64(ts.physical).u32(ts.logical);
}

fn get_hlc(d: &mut Decoder<'_>) -> Result<Hlc, DecodeError> {
    Ok(Hlc { physical: d.u64()?, logical: d.u32()? })
}

fn put_copied(e: &mut Encoder, records: &[CopiedRecord]) {
    e.var(records.len() as u64);
    for r in records {
        e.u128(r.key.lsid).i64(r.key.txn_number).u32(r.key.stmt_id);
        put_hlc(e, r.mark);
        e.bytes(&r.result);
    }
}

fn get_copied(d: &mut Decoder<'_>) -> Result<Vec<CopiedRecord>, DecodeError> {
    let n = d.var()?;
    let mut records = Vec::new();
    for _ in 0..n {
        let key = DedupKey { lsid: d.u128()?, txn_number: d.i64()?, stmt_id: d.u32()? };
        let mark = get_hlc(d)?;
        records.push(CopiedRecord { key, mark, result: d.bytes()?.to_vec(), reach: None });
    }
    Ok(records)
}

/// The greatest key of each copied record, after everything else the entry carries (FR-022).
fn put_reaches(e: &mut Encoder, records: &[CopiedRecord]) {
    e.var(records.len() as u64);
    for r in records {
        e.bool(r.reach.is_some());
        if let Some(k) = &r.reach {
            e.bytes(k);
        }
    }
}

fn get_reaches(d: &mut Decoder<'_>, records: &mut [CopiedRecord]) -> Result<(), DecodeError> {
    let offset = d.position();
    if usize::try_from(d.var()?).ok() != Some(records.len()) {
        return Err(DecodeError::InvalidValue { offset });
    }
    for r in records {
        r.reach = if d.bool()? { Some(d.bytes()?.to_vec()) } else { None };
    }
    Ok(())
}

/// The right range's embedding marks and versions waiting for their order (026 FR-066): `var`
/// with the number of marks and, per mark, its index (u64) and mark; `var` with the number of
/// versions and, per version, its index (u64), version, document with its length, next ordinal
/// (u32) and the retired bytes its first order brought (u64); `var` with the number of indexes it
/// holds as built and, per index, its identifier (u64) and the version of the definition (u64).
fn put_embed(e: &mut Encoder, embed: &AbsorbedEmbed) {
    e.var(embed.marks.len() as u64);
    for m in &embed.marks {
        e.u64(m.index);
        put_hlc(e, m.mark);
    }
    e.var(embed.halfway.len() as u64);
    for h in &embed.halfway {
        e.u64(h.index);
        put_hlc(e, h.version);
        e.bytes(&h.document).u32(h.next).u64(h.retired);
    }
    e.var(embed.backfilled.len() as u64);
    for (index, definition) in &embed.backfilled {
        e.u64(*index).u64(*definition);
    }
}

fn get_embed(d: &mut Decoder<'_>) -> Result<AbsorbedEmbed, DecodeError> {
    let mut embed = AbsorbedEmbed::default();
    for _ in 0..d.var()? {
        let index = d.u64()?;
        embed.marks.push(crate::local_keys::EmbedMark { index, mark: get_hlc(d)? });
    }
    for _ in 0..d.var()? {
        let (index, version) = (d.u64()?, get_hlc(d)?);
        let (document, next, retired) = (d.bytes()?.to_vec(), d.u32()?, d.u64()?);
        embed.halfway.push(Halfway { index, version, document, next, retired });
    }
    for _ in 0..d.var()? {
        embed.backfilled.push((d.u64()?, d.u64()?));
    }
    Ok(embed)
}

impl Command {
    /// Encodes the command as an envelope payload.
    pub fn encode(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        e.u16(self.kind());
        match self {
            Command::Noop => {}
            Command::Write { puts, deletes, dedup, live_delta, docs } => {
                e.var(puts.len() as u64);
                for p in puts {
                    e.bytes(&p.key).u8(p.value_type).bytes(&p.value);
                }
                e.var(deletes.len() as u64);
                for k in deletes {
                    e.bytes(k);
                }
                e.bool(dedup.is_some());
                if let Some(r) = dedup {
                    put_record(&mut e, r);
                }
                e.var(zigzag(*live_delta));
                if let Some(docs) = docs {
                    put_docs(&mut e, docs);
                    if sized(docs) {
                        e.bool(dedup.as_ref().is_some_and(|r| r.reaching));
                    }
                }
            }
            Command::SetGcThreshold { ts } => put_hlc(&mut e, *ts),
            Command::SetClosedTs { closed } => put_hlc(&mut e, *closed),
            Command::ComputeChecksum { at } => put_hlc(&mut e, *at),
            Command::PurgeDedup { keys } => {
                e.var(keys.len() as u64);
                for k in keys {
                    e.bytes(k);
                }
            }
            Command::Relocate { core, intent } => {
                e.u16(*core).u64(*intent);
            }
            Command::ForgetRecord { txn } => {
                e.u128(txn.0);
            }
            Command::Split { at, new_range, records, right_live } => {
                e.bytes(at).u64(new_range.0);
                put_copied(&mut e, records);
                e.u64(*right_live);
                if self.kind() == KIND_SPLIT_REACHING {
                    put_reaches(&mut e, records);
                }
            }
            Command::MergeFreeze { merge } => {
                e.u64(*merge);
            }
            Command::Merge { right, merge, absorb } => {
                e.u64(right.0).u64(*merge).bool(absorb.is_some());
                if let Some(a) = absorb {
                    e.bytes(&a.end);
                    put_hlc(&mut e, a.gc);
                    put_hlc(&mut e, a.mark);
                    e.u64(a.live);
                    put_copied(&mut e, &a.records);
                    crate::fence::put(&mut e, &a.fences);
                    let kind = self.kind();
                    if matches!(kind, KIND_MERGE_REACHING | KIND_MERGE_ARCHIVE | KIND_MERGE_DERIVED)
                    {
                        put_reaches(&mut e, &a.records);
                    }
                    if matches!(kind, KIND_MERGE_ARCHIVE | KIND_MERGE_DERIVED) {
                        a.archive.put(&mut e);
                    }
                    if kind == KIND_MERGE_DERIVED {
                        put_embed(&mut e, &a.embed);
                    }
                }
            }
            Command::Fence { start, end, on } => {
                e.bytes(start).bytes(end).bool(*on);
            }
            Command::Freeze { start, end, field, below } => {
                e.bytes(start).bytes(end).str(field).i64(*below);
            }
            Command::Release { start, end, from, to, low, high, entry, no_indexes } => {
                e.bytes(start).bytes(end).bytes(from).bytes(to).i64(*low).i64(*high).u64(*entry);
                e.bool(*no_indexes);
            }
            Command::ClearedIndexes { start, end, from, to, low, high } => {
                e.bytes(start).bytes(end).bytes(from).bytes(to).i64(*low).i64(*high);
            }
            Command::AdjustCounts { base, counts, sizes } => {
                e.u64(*base).var(counts.len() as u64);
                for ((tenant, collection), n) in counts {
                    e.u32(*tenant).u32(*collection).u64(*n);
                }
                if let Some(sizes) = sizes {
                    e.var(sizes.len() as u64);
                    for ((tenant, collection), (bytes, keys)) in sizes {
                        e.u32(*tenant).u32(*collection).u64(*bytes).u64(*keys);
                    }
                }
            }
            Command::SplitGenesis { parent, at_index, end } => {
                e.u64(parent.0).u64(*at_index).bytes(end);
            }
            Command::DerivedWrite { body } => {
                e.raw(body);
            }
            Command::EmbedBackfill { index, definition, documents, last } => {
                e.u64(*index).u64(*definition).var(documents.len() as u64);
                for (document, version) in documents {
                    e.bytes(document);
                    put_hlc(&mut e, *version);
                }
                e.bool(*last);
            }
            Command::PutIntents { txn, record_key, intents } => {
                e.u128(txn.0).bytes(record_key).var(intents.len() as u64);
                for i in intents {
                    e.bytes(&i.key);
                    put_op(&mut e, &i.op);
                    e.bool(i.replaces.is_some());
                    if let Some(ts) = i.replaces {
                        put_hlc(&mut e, ts);
                    }
                }
            }
            Command::EndTxn { record } | Command::PushTxn { record } => record.encode_into(&mut e),
            Command::Rows { kind, changes, live_delta } => {
                if let RowsKind::Commit(done) = kind {
                    crate::rows::put_done(&mut e, done);
                }
                crate::rows::put_changes(&mut e, changes);
                e.var(zigzag(*live_delta));
            }
            Command::SequenceReserve { key, state } => {
                e.bytes(key).bytes(state);
            }
            Command::ResolveIntents { txn, status, commit_ts, resolutions, live_delta, docs } => {
                e.u128(txn.0).u8(status.code());
                put_hlc(&mut e, *commit_ts);
                e.var(resolutions.len() as u64);
                for r in resolutions {
                    e.bytes(&r.key);
                    put_hlc(&mut e, r.intent_ts);
                    e.bool(r.commit.is_some());
                    if let Some(op) = &r.commit {
                        put_op(&mut e, op);
                    }
                }
                e.var(zigzag(*live_delta));
                if let Some(docs) = docs {
                    put_docs(&mut e, docs);
                }
            }
        }
        e.finish()
    }

    /// Decodes a payload written by [`Command::encode`]; an unknown `kind` or trailing bytes are
    /// an error.
    pub fn decode(payload: &[u8]) -> Result<Command, DecodeError> {
        let mut d = Decoder::new(payload);
        let at = d.position();
        let kind = d.u16()?;
        let command = match kind {
            KIND_NOOP => Command::Noop,
            KIND_WRITE | KIND_WRITE_COUNTED | KIND_WRITE_REACHING | KIND_WRITE_SIZED => {
                let n = d.var()?;
                let mut puts = Vec::new();
                for _ in 0..n {
                    let key = d.bytes()?.to_vec();
                    let value_type = d.u8()?;
                    let value = d.bytes()?.to_vec();
                    puts.push(Put { key, value_type, value });
                }
                let n = d.var()?;
                let mut deletes = Vec::new();
                for _ in 0..n {
                    deletes.push(d.bytes()?.to_vec());
                }
                let offset = d.position();
                let mut dedup = if d.bool()? { Some(get_record(&mut d)?) } else { None };
                if kind == KIND_WRITE_REACHING {
                    let r = dedup.as_mut().ok_or(DecodeError::InvalidValue { offset })?;
                    r.reaching = true;
                }
                let live_delta = unzigzag(d.var()?);
                let docs = match kind != KIND_WRITE {
                    true => Some(get_docs(&mut d, kind == KIND_WRITE_SIZED)?),
                    false => None,
                };
                if kind == KIND_WRITE_SIZED && d.bool()? {
                    let r = dedup.as_mut().ok_or(DecodeError::InvalidValue { offset })?;
                    r.reaching = true;
                }
                Command::Write { puts, deletes, dedup, live_delta, docs }
            }
            KIND_SET_GC_THRESHOLD => Command::SetGcThreshold { ts: get_hlc(&mut d)? },
            KIND_SET_CLOSED_TS => Command::SetClosedTs { closed: get_hlc(&mut d)? },
            KIND_COMPUTE_CHECKSUM => Command::ComputeChecksum { at: get_hlc(&mut d)? },
            KIND_PURGE_DEDUP => {
                let n = d.var()?;
                let mut keys = Vec::new();
                for _ in 0..n {
                    keys.push(d.bytes()?.to_vec());
                }
                Command::PurgeDedup { keys }
            }
            KIND_RELOCATE => Command::Relocate { core: d.u16()?, intent: d.u64()? },
            KIND_FORGET_RECORD => Command::ForgetRecord { txn: crate::intents::TxnId(d.u128()?) },
            KIND_SPLIT | KIND_SPLIT_REACHING => {
                let at = d.bytes()?.to_vec();
                let new_range = GroupId(d.u64()?);
                let mut records = get_copied(&mut d)?;
                let right_live = d.u64()?;
                if kind == KIND_SPLIT_REACHING {
                    get_reaches(&mut d, &mut records)?;
                }
                Command::Split { at, new_range, records, right_live }
            }
            KIND_SPLIT_GENESIS => {
                let (parent, at_index) = (GroupId(d.u64()?), d.u64()?);
                Command::SplitGenesis { parent, at_index, end: d.bytes()?.to_vec() }
            }
            KIND_MERGE_FREEZE => Command::MergeFreeze { merge: d.u64()? },
            KIND_DERIVED_WRITE => Command::DerivedWrite { body: d.raw(d.remaining())?.to_vec() },
            KIND_EMBED_BACKFILL => {
                let (index, definition) = (d.u64()?, d.u64()?);
                let mut documents = Vec::new();
                for _ in 0..d.var()? {
                    let document = d.bytes()?.to_vec();
                    documents.push((document, get_hlc(&mut d)?));
                }
                Command::EmbedBackfill { index, definition, documents, last: d.bool()? }
            }
            KIND_FENCE => {
                let (start, end) = (d.bytes()?.to_vec(), d.bytes()?.to_vec());
                Command::Fence { start, end, on: d.bool()? }
            }
            KIND_FREEZE => {
                let (start, end) = (d.bytes()?.to_vec(), d.bytes()?.to_vec());
                let field = d.str()?.to_owned();
                Command::Freeze { start, end, field, below: d.i64()? }
            }
            KIND_RELEASE => {
                let (start, end) = (d.bytes()?.to_vec(), d.bytes()?.to_vec());
                let (from, to) = (d.bytes()?.to_vec(), d.bytes()?.to_vec());
                let (low, high, entry) = (d.i64()?, d.i64()?, d.u64()?);
                Command::Release { start, end, from, to, low, high, entry, no_indexes: d.bool()? }
            }
            KIND_CLEARED_INDEXES => {
                let (start, end) = (d.bytes()?.to_vec(), d.bytes()?.to_vec());
                let (from, to) = (d.bytes()?.to_vec(), d.bytes()?.to_vec());
                Command::ClearedIndexes { start, end, from, to, low: d.i64()?, high: d.i64()? }
            }
            KIND_ADJUST_COUNTS | KIND_ADJUST_SIZED => {
                let (base, n) = (d.u64()?, d.var()?);
                let mut counts = Vec::new();
                for _ in 0..n {
                    counts.push(((d.u32()?, d.u32()?), d.u64()?));
                }
                let sizes = match kind == KIND_ADJUST_SIZED {
                    true => {
                        let m = d.var()?;
                        let mut sizes = Vec::new();
                        for _ in 0..m {
                            sizes.push(((d.u32()?, d.u32()?), (d.u64()?, d.u64()?)));
                        }
                        Some(sizes)
                    }
                    false => None,
                };
                Command::AdjustCounts { base, counts, sizes }
            }
            KIND_MERGE | KIND_MERGE_REACHING | KIND_MERGE_ARCHIVE | KIND_MERGE_DERIVED => {
                let (right, merge) = (GroupId(d.u64()?), d.u64()?);
                let absorb = if d.bool()? {
                    let end = d.bytes()?.to_vec();
                    let (gc, mark, live) = (get_hlc(&mut d)?, get_hlc(&mut d)?, d.u64()?);
                    let mut records = get_copied(&mut d)?;
                    let fences = crate::fence::get(&mut d)?;
                    if kind != KIND_MERGE {
                        get_reaches(&mut d, &mut records)?;
                    }
                    let archive = match matches!(kind, KIND_MERGE_ARCHIVE | KIND_MERGE_DERIVED) {
                        true => crate::archive::Archive::get(&mut d)?,
                        false => crate::archive::Archive::default(),
                    };
                    let embed = match kind == KIND_MERGE_DERIVED {
                        true => get_embed(&mut d)?,
                        false => AbsorbedEmbed::default(),
                    };
                    Some(Absorbed { end, gc, mark, live, records, fences, archive, embed })
                } else {
                    None
                };
                Command::Merge { right, merge, absorb }
            }
            KIND_PUT_INTENTS => {
                let (txn, record_key) = (TxnId(d.u128()?), d.bytes()?.to_vec());
                let n = d.var()?;
                let mut intents = Vec::new();
                for _ in 0..n {
                    let key = d.bytes()?.to_vec();
                    let op = get_op(&mut d)?;
                    let replaces = if d.bool()? { Some(get_hlc(&mut d)?) } else { None };
                    intents.push(IntentPut { key, op, replaces });
                }
                Command::PutIntents { txn, record_key, intents }
            }
            KIND_LOCK_ROWS | KIND_RELEASE_LOCKS | KIND_PUT_ROWS | KIND_COMMIT_ROWS => {
                Command::Rows {
                    kind: match kind {
                        KIND_COMMIT_ROWS => RowsKind::Commit(crate::rows::get_done(&mut d)?),
                        KIND_LOCK_ROWS => RowsKind::Lock,
                        KIND_RELEASE_LOCKS => RowsKind::Release,
                        _ => RowsKind::Put,
                    },
                    changes: crate::rows::get_changes(&mut d)?,
                    live_delta: unzigzag(d.var()?),
                }
            }
            KIND_SEQUENCE_RESERVE => {
                Command::SequenceReserve { key: d.bytes()?.to_vec(), state: d.bytes()?.to_vec() }
            }
            KIND_END_TXN | KIND_END_ROWS | KIND_PREPARE_TXN => {
                Command::EndTxn { record: TxnRecord::decode_from(&mut d)? }
            }
            KIND_PUSH_TXN => Command::PushTxn { record: TxnRecord::decode_from(&mut d)? },
            KIND_RESOLVE_INTENTS | KIND_RESOLVE_INTENTS_COUNTED | KIND_RESOLVE_INTENTS_SIZED => {
                let txn = TxnId(d.u128()?);
                let offset = d.position();
                let status =
                    TxnStatus::from_code(d.u8()?).ok_or(DecodeError::InvalidValue { offset })?;
                let commit_ts = get_hlc(&mut d)?;
                let n = d.var()?;
                let mut resolutions = Vec::new();
                for _ in 0..n {
                    let (key, intent_ts) = (d.bytes()?.to_vec(), get_hlc(&mut d)?);
                    let commit = if d.bool()? { Some(get_op(&mut d)?) } else { None };
                    resolutions.push(Resolution { key, intent_ts, commit });
                }
                let live_delta = unzigzag(d.var()?);
                let docs = match kind {
                    KIND_RESOLVE_INTENTS => None,
                    _ => Some(get_docs(&mut d, kind == KIND_RESOLVE_INTENTS_SIZED)?),
                };
                Command::ResolveIntents { txn, status, commit_ts, resolutions, live_delta, docs }
            }
            _ => return Err(DecodeError::InvalidValue { offset: at }),
        };
        d.finish()?;
        Ok(command)
    }
}

/// A signed number as the unsigned one LEB128 writes short when it is near zero (zigzag:
/// 0, −1, 1, −2… become 0, 1, 2, 3…).
fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)).cast_unsigned()
}

/// The inverse of [`zigzag`].
fn unzigzag(z: u64) -> i64 {
    (z >> 1).cast_signed() ^ -((z & 1).cast_signed())
}

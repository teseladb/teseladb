//! How [`Lsm`] picks its next background job and installs what a job leaves: deletions of unused
//! files first, then queued requests, compactions and a manifest rotation; finished jobs change
//! the version, the manifest state and the completions. Compactions spend a budget refilled at
//! `compaction_bytes_per_sec`.

use std::sync::Arc;

use teseladb_types::Nanos;

use super::clearing::Step;
use super::{Job, Lsm};
use crate::compaction::{self, CompactJob};
use crate::config::Codec;
use crate::dict::Training;
use crate::jobs::{Outcome, Script};
use crate::sst::reader::Table;
use crate::version::Version;

/// Nodes and values of flushed memtables [`Lsm::bury`] frees per call. With 4,096 a call held its
/// shard for 2 ms or more 54 times in 300 s of the one-node load, 5.7 ms each (run n5s): what a
/// value's memory costs to give back varies with what the allocator does with it.
pub(crate) const BURY_BUDGET: usize = 1024;

impl Lsm {
    pub(super) fn schedule(&mut self) -> Option<Job> {
        let (free, held): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.obsolete).into_iter().partition(|t| Arc::strong_count(t) == 1);
        self.obsolete = held;
        if !free.is_empty() {
            // Each file goes with its history file (FR-031), which only its file holds.
            let gone: Vec<&Arc<Table>> =
                free.iter().flat_map(|t| std::iter::once(t).chain(t.history.as_ref())).collect();
            let numbers: Vec<u64> = gone.iter().map(|t| t.number).collect();
            for t in gone {
                self.reader.cache.forget(t.number, t.blocks());
                self.shared.forget(t.number, t.blocks());
            }
            return Some(Job::Delete(Script::delete(&self.cfg, &numbers)));
        }
        // An export passed over enough goes before everything that goes ahead of the exports.
        if self.export_due()
            && let Some(job) = self.take_request()
        {
            return Some(job);
        }
        // The steps of a clearing whose tombstones reached a file go first: an ingestion waits for
        // it, and each rewrites only the few files over its intervals. A clearing asked for
        // meanwhile goes before them, to join those that have taken no step yet.
        if (self.clear_next() || self.ingestion_apart())
            && let Some(job) = self.take_request()
        {
            return Some(job);
        }
        match self.clearing_step() {
            Step::Job(job) => return Some(Job::Compact(job)),
            Step::Wait => return None,
            Step::Nothing => {}
        }
        let first = self.compaction_first() && !self.ingestion_next();
        if !first && let Some(job) = self.take_request() {
            return Some(job);
        }
        // The compactions asked for run once the memtables frozen for them are in files, not
        // those frozen after them.
        let flushed = self.flushed;
        let ready = |(_, needs): &mut (u64, u64)| *needs <= flushed;
        let asked: Vec<u64> = self.manual.extract_if(.., ready).map(|(id, _)| id).collect();
        if !asked.is_empty() {
            self.compact_all = true;
            self.manual_compacting.extend(asked);
        }
        if !self.compact_all && !self.full_running && self.space_amplified() {
            self.compact_all = true;
            self.full_running = true;
            let newest = self.version.levels.iter().flatten().map(|t| t.props.max_ts).max();
            self.full_ts = newest.map(|ts| (self.gc_handed.highest(), ts));
        }
        let all = std::mem::take(&mut self.compact_all);
        if let Some(mut plan) = compaction::pick(&self.version, &self.cfg, &mut self.pointers, all)
        {
            if plan.output_level == 0 {
                // A tier of level 0 goes above every file older than its inputs and below every
                // newer one (FR-036): a flush in flight took its number already, and its file,
                // newer than the tier, would end below it. The tier waits for it.
                if self.flush_job.is_some() {
                    return None;
                }
                plan.reserved = Some(self.alloc_file());
            }
            return Some(Job::Compact(Box::new(self.compaction(plan))));
        }
        self.full_running = false;
        // Nothing to compact: the compactions asked for are done.
        self.done.compacted.extend(std::mem::take(&mut self.manual_compacting));
        // Nothing could be compacted now: the requests go on.
        if first && let Some(job) = self.take_request() {
            return Some(job);
        }
        if let Some(plan) = compaction::collect_values(&self.version) {
            return Some(Job::Compact(Box::new(self.compaction(plan))));
        }
        // Background jobs start only when no flush runs (`poll_flush` came back empty).
        if self.manifest.tail > self.cfg.manifest_rotate_bytes {
            let number = self.alloc_file();
            let mut snapshot = self.state.snapshot();
            snapshot.next_file = self.next_file;
            return Some(Job::Rotate(Script::rotate(
                &self.cfg,
                self.manifest.number,
                number,
                &snapshot,
            )));
        }
        None
    }

    /// Whether a compaction goes before the queued exports, ingestions and clearings, and an export does not set
    /// it aside: level 0 has as many files as slow the writers down ([`LsmConfig::l0_slow`](crate::LsmConfig)).
    /// Each request adds to level 0 (the flush it waits for, the files it ingests) and an export reads every file
    /// of level 0 over its interval: with requests always queued (ranges changing core every second) no compaction
    /// ran, level 0 reached 350 files, writes were refused as overloaded and each export read hundreds of files
    /// (lane STOR).
    pub(super) fn compaction_first(&self) -> bool {
        self.version.levels[0].len() >= self.cfg.l0_slow
    }

    /// Frees part of the flushed memtables nothing reads any more: those of the graveyard that
    /// only it holds begin their teardown, and the teardowns free up to [`BURY_BUDGET`] nodes
    /// and values in all. Dropping the last view of a large memtable freed it whole on the
    /// shard that dropped it (a stall of 170 ms on the one-node load).
    pub(super) fn bury(&mut self) {
        if self.graveyard.is_empty() && self.tearing.is_empty() {
            return;
        }
        let mut kept = Vec::with_capacity(self.graveyard.len());
        for m in std::mem::take(&mut self.graveyard) {
            match Arc::try_unwrap(m) {
                Ok(table) => self.tearing.push(crate::memtable::MemTeardown::new(table)),
                Err(held) => kept.push(held),
            }
        }
        self.graveyard = kept;
        if let Some(t) = self.tearing.last_mut()
            && t.step(BURY_BUDGET)
        {
            self.tearing.pop();
        }
    }

    /// Bytes of every file of the current version, its value files included (FR-034).
    pub(super) fn files_bytes(&self) -> u64 {
        self.version.files_bytes()
    }

    /// Takes the value files that joined the version since `before`, and leaves those that
    /// left it to go from the disk once nothing holds them (FR-034).
    fn note_values(&mut self, before: &Version) {
        let (old, new) = (before.value_files(), self.version.value_files());
        for (n, v) in &new {
            if !old.contains_key(n) {
                self.reader.cache.pin_meta(v.number, v.meta.clone());
                self.counters.written_bytes += v.size;
                self.counters.value_written += v.size;
                self.counters.note_codes(v);
            }
        }
        for (_, v) in old.into_iter().filter(|(n, _)| !new.contains_key(n)) {
            self.retire(v);
        }
    }

    /// Leaves `t`, which left the current version, to go from the disk once nothing holds it,
    /// and drops its blocks, and those of its history file, from both caches now: the views that
    /// still hold it are those of reads under way, which read what they still need from the
    /// disk, and its blocks would otherwise hold memory of the caches until it goes.
    fn retire(&mut self, t: Arc<Table>) {
        for f in std::iter::once(&t).chain(t.history.as_ref()) {
            self.reader.cache.retire(f.number, f.blocks(), true);
            self.shared.retire(f.number, f.blocks());
        }
        self.obsolete.push(t);
    }

    /// Whether the files take more space than the live data allows (see [`Lsm::set_live_bytes`])
    /// and a compaction of everything could collect more than the last one did: the highest GC
    /// threshold handed passed half the span between the one handed when it started and the
    /// newest version the files held then, so that at least half of what it kept can go.
    /// Waiting for every range's let an idle range, whose threshold no longer rises, keep the
    /// others' garbage; waiting for the whole span left the history of the last compaction on
    /// disk for a whole window after the writes stopped (H-054). The thresholds of clearings are
    /// not counted: they are above every version, and their own compaction collects them.
    fn space_amplified(&self) -> bool {
        let Some(live) = self.live_bytes else { return false };
        let limit = live.saturating_mul(super::SPACE_AMP).saturating_add(super::SPACE_FLOOR);
        if self.files_bytes() <= limit {
            return false;
        }
        let Some((from, newest)) = self.full_ts else { return true };
        let Some(now) = self.gc_handed.highest() else { return false };
        let wanted = match from {
            Some(from) if from < newest => {
                let half = (newest.physical - from.physical) / 2;
                teseladb_keys::Hlc { physical: from.physical + half, logical: 0 }.max(from)
            }
            _ => newest,
        };
        now > wanted
    }

    /// The compaction of `plan`, which trains the collections' dictionaries with
    /// [`Codec::ZstdDict`].
    pub(super) fn compaction(&self, plan: compaction::Plan) -> CompactJob {
        let job = CompactJob::new(&self.cfg, plan, self.gc.clone());
        let job = match self.cfg.track_values {
            true => job.tracking(self.value_track.clone()),
            false => job,
        };
        match self.cfg.codec {
            Codec::ZstdDict => {
                let written = self.dict_written.clone();
                job.with_training(Training::new(&self.cfg, &self.state, &self.version, written))
            }
            Codec::None | Codec::Zlib | Codec::Zstd | Codec::Lz4 => job,
        }
    }

    pub(super) fn install(&mut self, o: Outcome) {
        match o {
            Outcome::Flushed { table, edit } => {
                self.state.apply(&edit);
                let mut v = self.version.clone_shallow();
                if let Some(flushed) = v.memtables.pop() {
                    self.graveyard.push(flushed);
                    self.flushed += 1;
                }
                if let Some(t) = table {
                    self.adopt(0, &t);
                    v.levels[0].insert(0, Arc::new(*t));
                }
                let before = std::mem::replace(&mut self.version, Arc::new(v));
                self.note_values(&before);
                self.done.flushed.extend(edit.flushed);
            }
            Outcome::Rotated { manifest } => self.manifest = manifest,
            Outcome::Deleted => {}
            Outcome::Exported { id, files } => {
                self.end_running(id);
                self.done.exported.push((id, files));
            }
            Outcome::Ingested { id, result: Err(e) } => {
                self.end_running(id);
                self.ingesting.remove(&id);
                self.done.ingested.push((id, Err(e)));
            }
            // The cleared intervals it fills take the thresholds handed for them.
            Outcome::Ingested { id, result: Ok((added, edit)) } => {
                self.end_running(id);
                let filled = self.ingesting.remove(&id).unwrap_or_default();
                self.clearing = std::mem::take(&mut self.clearing)
                    .iter()
                    .flat_map(|(s, e)| crate::gc::outside(s, e, &filled))
                    .collect();
                self.refresh_gc();
                self.apply_files(added, &[], &edit);
                self.done.ingested.push((id, Ok(())));
            }
            // The index is down on disk: now the data goes. Tombstones mark the clearing on disk
            // until its steps rewrite the files over its intervals without them; a drop leaves
            // them to hide the rest until ordinary compactions collect it.
            Outcome::Reset { id, range, intervals, edit, removed, compact } => {
                self.apply_files(Vec::new(), &removed, &edit);
                for (start, end) in &intervals {
                    self.insert_tombstone(range, start, end);
                }
                self.clearing.extend(intervals.iter().cloned());
                self.refresh_gc();
                // A clearing's memtable is frozen when its steps are next (`Lsm::clearing_step`):
                // clearings asked together share one flush, where each froze it and left a file
                // of level 0. A drop's tombstones go to disk now, for a restart.
                if !compact {
                    self.freeze();
                }
                if compact {
                    // Its steps wait until the tombstones are in a file.
                    self.start_clearing(id, intervals);
                } else {
                    self.end_running(id);
                    self.done.cleared.push(id);
                }
            }
            Outcome::Changed { added, removed, edit, dict_written, ingest } => {
                self.counters.ingest_compactions += u64::from(ingest);
                // The keys of the files written, for the statistics of their ranges (010 FR-029).
                let lo = added.iter().map(|(_, t)| &t.props.lo).min().cloned();
                let hi = added.iter().map(|(_, t)| &t.props.hi).max().cloned();
                if let (Some(lo), Some(hi)) = (lo, hi) {
                    self.done.rewritten.push((lo, hi));
                }
                self.apply_files(added, &removed, &edit);
                if let Some(w) = dict_written {
                    self.dict_written = w;
                }
                self.counters.compactions += 1;
                if self.full_running && !ingest {
                    self.full_running = false;
                    self.full_after = self.files_bytes();
                }
            }
        }
    }

    /// Takes a file this LSM wrote or ingested into `level`, and its history file: their
    /// metadata stays in the cache and their bytes count as written, and as written into the level.
    fn adopt(&mut self, level: u8, t: &Table) {
        let level = usize::from(level);
        if self.counters.level_written.len() <= level {
            self.counters.level_written.resize(level + 1, 0);
        }
        for f in std::iter::once(t).chain(t.history.as_deref()) {
            self.reader.cache.pin_meta(f.number, f.meta.clone());
            self.counters.written_bytes += f.size;
            self.counters.level_written[level] += f.size;
            self.counters.note_codes(f);
        }
    }

    /// Installs a change of files: `removed` leave the version (and the disk once no view holds
    /// them), `added` join their levels.
    fn apply_files(
        &mut self,
        added: Vec<(u8, Table)>,
        removed: &[u64],
        edit: &crate::manifest::Edit,
    ) {
        self.state.apply(edit);
        let mut v = self.version.clone_shallow();
        for level in &mut v.levels {
            let (gone, kept): (Vec<_>, Vec<_>) =
                std::mem::take(level).into_iter().partition(|t| removed.contains(&t.number));
            *level = kept;
            for t in gone {
                self.retire(t);
            }
        }
        for (level, t) in added {
            self.adopt(level, &t);
            v.levels[usize::from(level)].push(Arc::new(t));
        }
        // Level 0 from the newest file, as recovery orders it: an ingested file of level 0 has a
        // higher number than the files below it in precedence (FR-033).
        v.levels[0].sort_by_key(|t| std::cmp::Reverse(t.number));
        for level in &mut v.levels[1..] {
            level.sort_by(|a, b| a.props.lo.cmp(&b.props.lo));
        }
        let before = std::mem::replace(&mut self.version, Arc::new(v));
        self.note_values(&before);
    }

    /// Adds the compaction budgets earned since the last call, up to one second of each.
    pub(super) fn refill(&mut self, now: Nanos) {
        match self.budget_at {
            Some(at) if now > at => {
                let elapsed = now - at;
                self.budget = earn(self.budget, self.cfg.compaction_bytes_per_sec, elapsed);
                let rate = self.cfg.ingest_compaction_bytes_per_sec;
                self.ingest_budget = earn(self.ingest_budget, rate, elapsed);
                self.budget_at = Some(now);
            }
            Some(_) => {}
            None => self.budget_at = Some(now),
        }
    }
}

/// `budget` after `elapsed` at `rate` bytes per second, up to one second of it.
fn earn(budget: i64, rate: u64, elapsed: Nanos) -> i64 {
    let earned = u128::from(rate) * u128::from(elapsed.0) / 1_000_000_000;
    let earned = i64::try_from(earned).unwrap_or(i64::MAX);
    budget.saturating_add(earned).min(i64::try_from(rate).unwrap_or(i64::MAX))
}

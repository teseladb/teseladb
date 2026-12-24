//! What the sorts, the hash tables and the kept rows took. Translated from commands/explain.c of the reference (see NOTICE).

use std::fmt::Write;

use teseladb_rel_nodes::instrument::{
    AggReport, Detail, MemoizeReport, NodeReport, SortGroups, SortReport,
};
use teseladb_rel_nodes::{AggStrategy, Memoize};

use super::node::Writer;
use super::usage::kilobytes;

/// The place of something, in memory or in a file, as a sort calls it.
fn space_name(on_disk: bool) -> &'static str {
    if on_disk { "Disk" } else { "Memory" }
}

fn sort_of(did: &NodeReport) -> Option<&SortReport> {
    if let Detail::Sort(sort) = &did.facts.detail { Some(sort) } else { None }
}

fn groups_of(did: &NodeReport) -> Option<(&SortGroups, &SortGroups)> {
    match &did.facts.detail {
        Detail::IncrementalSort(whole, prefix) if whole.count > 0 => Some((whole, prefix)),
        _ => None,
    }
}

fn agg_of(did: &NodeReport) -> Option<&AggReport> {
    if let Detail::Agg(agg) = &did.facts.detail { Some(agg) } else { None }
}

fn memoize_of(did: &NodeReport) -> Option<&MemoizeReport> {
    match &did.facts.detail {
        Detail::Memoize(memoize) if memoize.misses > 0 => Some(memoize),
        _ => None,
    }
}

fn blocks_of(did: &NodeReport) -> (u64, u64) {
    if let Detail::Blocks(exact, lossy) = did.facts.detail { (exact, lossy) } else { (0, 0) }
}

impl Writer<'_> {
    /// `show_storage_info`.
    pub(super) fn storage(&mut self, did: &NodeReport) {
        let Detail::Storage(space) = did.facts.detail else { return };
        if !self.o.analyze {
            return;
        }
        let kind = if space.on_disk { "Disk" } else { "Memory" };
        let most = kilobytes(space.bytes);
        if self.out.is_text() {
            self.out.indent_text();
            self.out.push(&format!("Storage: {kind}  Maximum Storage: {most}kB\n"));
        } else {
            self.out.string("Storage", kind);
            self.out.number("Maximum Storage", Some("kB"), most);
        }
    }

    fn a_sort(&mut self, sort: &SortReport) {
        let (method, kind) = (sort.method.name(), space_name(sort.space.on_disk));
        let used = kilobytes(sort.space.bytes);
        if self.out.is_text() {
            self.out.indent_text();
            self.out.push(&format!("Sort Method: {method}  {kind}: {used}kB\n"));
        } else {
            self.out.string("Sort Method", method);
            self.out.number("Sort Space Used", Some("kB"), used);
            self.out.string("Sort Space Type", kind);
        }
    }

    /// `show_sort_info`.
    pub(super) fn sorted(&mut self, did: &NodeReport) {
        if !self.o.analyze {
            return;
        }
        if let Some(sort) = sort_of(did) {
            self.a_sort(sort);
        }
        self.each_worker(
            did,
            |w| sort_of(w).is_some(),
            |this, worker| {
                if let Some(sort) = sort_of(worker) {
                    this.a_sort(sort);
                }
            },
        );
    }

    /// `show_incremental_sort_group_info`, without the end of its line.
    fn sort_groups(&mut self, groups: &SortGroups, label: &str, indents: bool) {
        let methods: Vec<&str> = groups.methods.iter().map(|m| m.name()).collect();
        let spaces = [(false, groups.memory), (true, groups.disk)];
        let spaces = spaces.into_iter().filter(|(_, (most, _))| *most > 0).map(|(disk, of)| {
            (space_name(disk), kilobytes(of.1) / groups.count.max(1), kilobytes(of.0))
        });
        if self.out.is_text() {
            if indents {
                let spaces = "  ".repeat(self.out.indent);
                self.out.push(&spaces);
            }
            let count = groups.count;
            let plural = if methods.len() > 1 { "s" } else { "" };
            let methods = methods.join(", ");
            self.out.push(&format!("{label} Groups: {count}  Sort Method{plural}: {methods}"));
            for (kind, average, most) in spaces {
                self.out.push(&format!("  Average {kind}: {average}kB  Peak {kind}: {most}kB"));
            }
            return;
        }
        let name = format!("{label} Groups");
        self.out.open("Incremental Sort Groups", Some(&name), true);
        self.out.number("Group Count", None, groups.count);
        self.out.list("Sort Methods Used", &methods);
        for (kind, average, most) in spaces {
            self.out.open("Sort Space", Some(&format!("Sort Space {kind}")), true);
            self.out.number("Average Sort Space Used", Some("kB"), average);
            self.out.number("Peak Sort Space Used", Some("kB"), most);
            self.out.close("Sort Space", true);
        }
        self.out.close("Incremental Sort Groups", true);
    }

    fn both_groups(&mut self, whole: &SortGroups, prefix: &SortGroups, indents: bool) {
        self.sort_groups(whole, "Full-sort", indents);
        let end = if self.out.is_text() { "\n" } else { "" };
        if prefix.count > 0 {
            self.out.push(end);
            self.sort_groups(prefix, "Pre-sorted", true);
        }
        self.out.push(end);
    }

    /// `show_incremental_sort_info`.
    pub(super) fn sorted_by_groups(&mut self, did: &NodeReport) {
        if !self.o.analyze {
            return;
        }
        if let Some((whole, prefix)) = groups_of(did) {
            self.both_groups(whole, prefix, true);
        }
        let indents = self.workers.is_none() || self.o.verbose;
        self.each_worker(
            did,
            |w| groups_of(w).is_some(),
            |this, worker| {
                if let Some((whole, prefix)) = groups_of(worker) {
                    this.both_groups(whole, prefix, indents);
                }
            },
        );
    }

    /// `show_hash_info`: the greatest numbers of the session and its workers.
    pub(super) fn hashed(&mut self, did: &NodeReport) {
        let tables =
            std::iter::once(did).chain(&did.workers).filter_map(|r| match r.facts.detail {
                Detail::Hash(table) => Some(table),
                _ => None,
            });
        let table = tables.reduce(|a, b| a.most(b)).unwrap_or_default();
        if !self.o.analyze || table.batches == 0 {
            return;
        }
        let peak = kilobytes(table.peak);
        if !self.out.is_text() {
            self.out.number("Hash Buckets", None, table.buckets);
            self.out.number("Original Hash Buckets", None, table.first_buckets);
            self.out.number("Hash Batches", None, table.batches);
            self.out.number("Original Hash Batches", None, table.first_batches);
            self.out.number("Peak Memory Usage", Some("kB"), peak);
            return;
        }
        let grew = (table.buckets, table.batches) != (table.first_buckets, table.first_batches);
        let first = |n: u64| if grew { format!(" (originally {n})") } else { String::new() };
        let (buckets, batches) = (first(table.first_buckets), first(table.first_batches));
        self.out.indent_text();
        self.out.push(&format!(
            "Buckets: {}{buckets}  Batches: {}{batches}  Memory Usage: {peak}kB\n",
            table.buckets, table.batches
        ));
    }

    fn a_memoize(&mut self, of: &MemoizeReport) {
        let peak = kilobytes(of.peak);
        let parts = [
            ("Hits", "Cache Hits", of.hits),
            ("Misses", "Cache Misses", of.misses),
            ("Evictions", "Cache Evictions", of.evictions),
            ("Overflows", "Cache Overflows", of.overflows),
        ];
        if self.out.is_text() {
            self.out.indent_text();
            for (name, _, count) in parts {
                self.out.push(&format!("{name}: {count}  "));
            }
            self.out.push(&format!("Memory Usage: {peak}kB\n"));
            return;
        }
        for (_, label, count) in parts {
            self.out.number(label, None, count);
        }
        self.out.number("Peak Memory Usage", Some("kB"), peak);
    }

    /// `show_memoize_info`.
    pub(super) fn memoize(&mut self, n: &Memoize, keys: &[String], did: &NodeReport) {
        self.out.string("Cache Key", &keys.join(", "));
        self.out.string("Cache Mode", if n.binary_mode { "binary" } else { "logical" });
        if self.o.costs {
            let (entries, keys, calls) = (n.est_entries, n.est_unique_keys, n.est_calls);
            let hits = n.est_hit_ratio * 100.0;
            if self.out.is_text() {
                self.out.indent_text();
                self.out.push(&format!(
                    "Estimates: capacity={entries} distinct keys={keys:.0} lookups={calls:.0} hit percent={hits:.2}%\n"
                ));
            } else {
                self.out.number("Estimated Capacity", None, entries);
                self.out.float("Estimated Distinct Lookup Keys", None, keys, 0);
                self.out.float("Estimated Lookups", None, calls, 0);
                self.out.float("Estimated Hit Percent", None, hits, 2);
            }
        }
        if !self.o.analyze {
            return;
        }
        if let Some(of) = memoize_of(did) {
            self.a_memoize(of);
        }
        self.each_worker(
            did,
            |w| memoize_of(w).is_some(),
            |this, worker| {
                if let Some(of) = memoize_of(worker) {
                    this.a_memoize(of);
                }
            },
        );
    }

    fn a_hashed_group(&mut self, of: &AggReport) {
        let (peak, disk) = (kilobytes(of.peak), kilobytes(of.disk));
        if !self.out.is_text() {
            self.out.number("HashAgg Batches", None, of.batches);
            self.out.number("Peak Memory Usage", Some("kB"), peak);
            self.out.number("Disk Usage", Some("kB"), disk);
            return;
        }
        let mut text = format!("Batches: {}  Memory Usage: {peak}kB", of.batches);
        if of.batches > 1 {
            let _ = write!(text, "  Disk Usage: {disk}kB");
        }
        self.out.push(&text);
    }

    /// `show_hashagg_info`.
    pub(super) fn hashed_groups(&mut self, strategy: AggStrategy, did: &NodeReport) {
        if !matches!(strategy, AggStrategy::AggHashed | AggStrategy::AggMixed) {
            return;
        }
        // A session that left all to its workers used no memory.
        let of = agg_of(did).copied().unwrap_or_default();
        let ran = self.o.analyze && of.peak > 0;
        if self.out.is_text() {
            let planned = self.o.costs && of.planned > 0;
            if planned || ran {
                self.out.indent_text();
            }
            if planned {
                self.out.push(&format!("Planned Partitions: {}", of.planned));
            }
            if ran {
                self.out.push(if planned { "  " } else { "" });
                self.a_hashed_group(&of);
            }
            if planned || ran {
                self.out.push("\n");
            }
        } else {
            if self.o.costs {
                self.out.number("Planned Partitions", None, of.planned);
            }
            if ran {
                self.a_hashed_group(&of);
            }
        }
        if !self.o.analyze {
            return;
        }
        self.each_worker(
            did,
            |w| agg_of(w).is_some_and(|a| a.peak > 0),
            |this, worker| {
                let Some(of) = agg_of(worker) else { return };
                if this.out.is_text() {
                    this.out.indent_text();
                }
                this.a_hashed_group(of);
                if this.out.is_text() {
                    this.out.push("\n");
                }
            },
        );
    }

    fn some_blocks(&mut self, (exact, lossy): (u64, u64)) {
        if !self.out.is_text() {
            self.out.number("Exact Heap Blocks", None, exact);
            self.out.number("Lossy Heap Blocks", None, lossy);
        } else if exact > 0 || lossy > 0 {
            self.out.indent_text();
            self.out.push("Heap Blocks:");
            for (name, count) in [("exact", exact), ("lossy", lossy)] {
                if count > 0 {
                    self.out.push(&format!(" {name}={count}"));
                }
            }
            self.out.push("\n");
        }
    }

    /// `show_tidbitmap_info`.
    pub(super) fn blocks(&mut self, did: &NodeReport) {
        if !self.o.analyze {
            return;
        }
        self.some_blocks(blocks_of(did));
        self.each_worker(
            did,
            |w| blocks_of(w) != (0, 0),
            |this, worker| {
                this.some_blocks(blocks_of(worker));
            },
        );
    }
}

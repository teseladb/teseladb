//! What was read, written and logged, and the memory. Translated from commands/explain.c of the reference (see NOTICE).

use std::fmt::Write;

use teseladb_rel_core::usage::{BlockUsage, Usage};
use teseladb_rel_nodes::explain::MemoryUse;

use super::format::Output;

/// Bytes in units of 1024, rounded up.
pub(super) fn kilobytes(bytes: u64) -> u64 {
    bytes.div_ceil(1024)
}

/// Microseconds in milliseconds.
pub(super) fn millis(micros: u64) -> f64 {
    micros as f64 / 1000.0
}

fn has_blocks(of: &BlockUsage) -> bool {
    of.hit > 0 || of.read > 0 || of.dirtied > 0 || of.written > 0
}

fn has_times(of: &BlockUsage) -> bool {
    of.read_time > 0 || of.write_time > 0
}

fn kinds(usage: &Usage) -> [(&'static str, &BlockUsage); 3] {
    [("shared", &usage.shared), ("local", &usage.local), ("temp", &usage.temporary)]
}

/// Whether there is something to show: `peek_buffer_usage`. In the formats for programs there always is.
pub(super) fn has_buffers(out: &Output, usage: &Usage) -> bool {
    !out.is_text() || kinds(usage).iter().any(|(_, of)| has_blocks(of) || has_times(of))
}

fn blocks(of: &BlockUsage) -> String {
    let mut text = String::new();
    let parts =
        [("hit", of.hit), ("read", of.read), ("dirtied", of.dirtied), ("written", of.written)];
    for (name, count) in parts.into_iter().filter(|(_, count)| *count > 0) {
        let _ = write!(text, " {name}={count}");
    }
    text
}

fn times(of: &BlockUsage) -> String {
    let mut text = String::new();
    for (name, took) in [("read", of.read_time), ("write", of.write_time)] {
        if took > 0 {
            let _ = write!(text, " {name}={:.3}", millis(took));
        }
    }
    text
}

fn line(
    out: &mut Output,
    usage: &Usage,
    title: &str,
    has: fn(&BlockUsage) -> bool,
    text: fn(&BlockUsage) -> String,
) {
    let parts: Vec<String> = kinds(usage)
        .iter()
        .filter(|(_, of)| has(of))
        .map(|(name, of)| format!(" {name}{}", text(of)))
        .collect();
    if !parts.is_empty() {
        out.indent_text();
        out.push(&format!("{title}:{}\n", parts.join(",")));
    }
}

/// `show_buffer_usage`. The times are only told to programs when they are taken.
pub(super) fn buffers(out: &mut Output, usage: &Usage, timed: bool) {
    if out.is_text() {
        line(out, usage, "Buffers", has_blocks, blocks);
        line(out, usage, "I/O Timings", has_times, times);
        return;
    }
    for (name, of) in [("Shared", &usage.shared), ("Local", &usage.local)] {
        out.number(&format!("{name} Hit Blocks"), None, of.hit);
        out.number(&format!("{name} Read Blocks"), None, of.read);
        out.number(&format!("{name} Dirtied Blocks"), None, of.dirtied);
        out.number(&format!("{name} Written Blocks"), None, of.written);
    }
    out.number("Temp Read Blocks", None, usage.temporary.read);
    out.number("Temp Written Blocks", None, usage.temporary.written);
    if !timed {
        return;
    }
    for (name, of) in
        [("Shared", &usage.shared), ("Local", &usage.local), ("Temp", &usage.temporary)]
    {
        out.float(&format!("{name} I/O Read Time"), Some("ms"), millis(of.read_time), 3);
        out.float(&format!("{name} I/O Write Time"), Some("ms"), millis(of.write_time), 3);
    }
}

/// `show_wal_usage`. The log has no whole blocks (032), so they take nothing of it.
pub(super) fn log(out: &mut Output, usage: &Usage) {
    let parts = [
        ("WAL Records", "records", usage.log_records),
        ("WAL FPI", "fpi", usage.log_images),
        ("WAL Bytes", "bytes", usage.log_bytes),
        ("WAL FPI Bytes", "fpi bytes", 0),
        ("WAL Buffers Full", "buffers full", usage.log_full),
    ];
    if !out.is_text() {
        for (label, _, count) in parts {
            out.number(label, None, count);
        }
        return;
    }
    if parts.iter().any(|(_, _, count)| *count > 0) {
        out.indent_text();
        out.push("WAL:");
        for (_, name, count) in parts.into_iter().filter(|(_, _, count)| *count > 0) {
            out.push(&format!(" {name}={count}"));
        }
        out.push("\n");
    }
}

/// `show_memory_counters`.
pub(super) fn memory(out: &mut Output, memory: MemoryUse) {
    let (used, allocated) = (kilobytes(memory.used), kilobytes(memory.allocated));
    if out.is_text() {
        out.indent_text();
        out.push(&format!("Memory: used={used}kB  allocated={allocated}kB\n"));
    } else {
        out.number("Memory Used", Some("kB"), used);
        out.number("Memory Allocated", Some("kB"), allocated);
    }
}

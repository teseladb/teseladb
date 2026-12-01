//! Traces of two seeds under study, written only when `TESELADB_SIM_DUMP=<dir>` is set; without it
//! the test passes at once. `range-docs` seed `TESELADB_SIM_SEED` (574 when unset) runs with the
//! configuration of `a_retried_write_acknowledged_with_w1_names_no_predecessor` (`range_docs.rs`)
//! and its trace goes to `<dir>/range_docs_<seed>.trace`, with the notes of the replicas' state at the heal, every
//! 250 ms after it and at the end, and of each snapshot transfer. `special-collections` seed 3
//! (the one that fails with the default flags) goes to `<dir>/special_3.trace`, and the versions
//! of the first range that each node holds when the counts check fails (the trace's `keys` notes)
//! also to `<dir>/special_3.keys`.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;

use teseladb_sim::faults::FaultPlan;
use teseladb_sim::workloads::range_docs::RangeDocsWorkload;
use teseladb_sim::workloads::special_collections::SpecialCollections;
use teseladb_sim::{SeedResult, SimConfig, run_workload};

/// Twice the default fault rate, as in `range_docs.rs`.
const DOUBLE_FAULTS: u32 = 200;
/// The `range-docs` seed traced when `TESELADB_SIM_SEED` names none.
const RANGE_DOCS_SEED: u64 = 574;
/// What marks the lines of the keys among the trace's notes.
const KEYS_NOTE: &str = " note keys ";

fn lines(r: &SeedResult) -> &[String] {
    r.trace_lines.as_deref().expect("a run with `trace` keeps its lines")
}

/// The trace's lines, then the verdict, as a file.
fn write_trace(dir: &Path, name: &str, r: &SeedResult) {
    let text = format!("{}\nverdict {:?} events {}\n", lines(r).join("\n"), r.verdict, r.events);
    std::fs::write(dir.join(name), text).expect("the dump directory takes the trace");
}

#[test]
fn the_traces_of_the_seeds_under_study_go_to_the_dump_directory() {
    let Some(dir) = std::env::var_os("TESELADB_SIM_DUMP") else { return };
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).expect("the dump directory");

    let stats = Rc::new(Cell::new(Default::default()));
    let range_docs = SimConfig {
        workload: "range-docs".into(),
        faults: FaultPlan::Heavy,
        fault_rate_pct: DOUBLE_FAULTS,
        trace: true,
        ..SimConfig::default()
    };
    let seed = std::env::var("TESELADB_SIM_SEED")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(RANGE_DOCS_SEED);
    let r = run_workload(&range_docs, seed, RangeDocsWorkload::counting(3, 2, stats));
    write_trace(dir, &format!("range_docs_{seed}.trace"), &r);

    let special = SimConfig {
        workload: "special-collections".into(),
        faults: FaultPlan::Default,
        trace: true,
        ..SimConfig::default()
    };
    let r = run_workload(&special, 3, SpecialCollections::boxed(3, 2));
    write_trace(dir, "special_3.trace", &r);
    let keys: Vec<&str> =
        lines(&r).iter().filter(|l| l.contains(KEYS_NOTE)).map(String::as_str).collect();
    let mut text = keys.join("\n");
    text.push('\n');
    std::fs::write(dir.join("special_3.keys"), text).expect("the dump directory takes the keys");
}

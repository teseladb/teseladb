//! `EXPLAIN ANALYZE` of the plans of the reference server with the numbers it gave to each node, compared with what it
//! writes.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::usage::{BlockUsage, Usage};
use teseladb_rel_core::{Attribute, Row, TupleDesc};
use teseladb_rel_nodes::instrument::{
    AggReport, Detail, Facts, HashReport, MemoizeReport, NodeReport, Report, SortGroups,
    SortMethod, SortReport, Space,
};
use teseladb_rel_nodes::{PlannedStmt, from_text};

use super::explain::explained;
use super::{TABLES, kit, on_a_thread};

const KB: u64 = 1024;

fn in_memory(kb: u64) -> Space {
    Space { on_disk: false, bytes: kb * KB }
}

/// What a node did: how many times it ran and the rows it gave in all of them.
fn ran(loops: u64, rows: u64) -> NodeReport {
    NodeReport { loops, rows, ..NodeReport::default() }
}

fn with(did: NodeReport, change: impl FnOnce(&mut Facts)) -> NodeReport {
    let mut facts = did.facts.clone();
    change(&mut facts);
    NodeReport { facts, ..did }
}

fn has(did: NodeReport, detail: Detail) -> NodeReport {
    with(did, |f| f.detail = detail)
}

fn removed(did: NodeReport, rows: u64) -> NodeReport {
    with(did, |f| f.filtered = [rows, 0])
}

fn searched(did: NodeReport, times: u64) -> NodeReport {
    with(did, |f| f.searches = times)
}

fn quicksort(kb: u64) -> Detail {
    Detail::Sort(SortReport { method: SortMethod::Quick, space: in_memory(kb) })
}

/// The nodes by their number.
fn report(nodes: Vec<NodeReport>) -> Report {
    Report { nodes: (0..).zip(nodes).collect(), triggers: Vec::new() }
}

fn timed(did: NodeReport, (startup, total): (u64, u64), hit: u64) -> NodeReport {
    let usage = Usage { shared: BlockUsage { hit, ..BlockUsage::default() }, ..Usage::default() };
    NodeReport { startup, total, usage, ..did }
}

fn sorts() -> Vec<Report> {
    let sort = || has(ran(1, 70), quicksort(27));
    let scan = || removed(ran(1, 70), 30);
    vec![
        report(vec![sort(), scan()]),
        report(vec![timed(sort(), (27, 29), 4), timed(scan(), (11, 14), 1)]),
    ]
}

fn joins() -> Vec<Report> {
    let table = || {
        let sizes = HashReport {
            buckets: 1024,
            first_buckets: 1024,
            batches: 1,
            first_batches: 1,
            peak: 9 * KB,
        };
        has(ran(1, 4), Detail::Hash(sizes))
    };
    let join = |top| report(vec![top, ran(1, 100), table(), ran(1, 5)]);
    vec![join(removed(ran(1, 29), 11)), join(ran(1, 40)), join(ran(1, 40))]
}

fn groups() -> Vec<Report> {
    let groups = |rows, batches, peak: u64, disk: u64| {
        let agg = AggReport { planned: 0, batches, peak: peak * KB, disk: disk * KB };
        report(vec![has(ran(1, rows), Detail::Agg(agg)), ran(1, 10000)])
    };
    vec![groups(901, 1, 105, 0), groups(950, 5, 97, 240), groups(950, 5, 97, 240)]
}

fn memoized() -> Report {
    let kept = MemoizeReport { hits: 950, misses: 50, evictions: 0, overflows: 0, peak: 7 * KB };
    let memoize = has(ran(1000, 980), Detail::Memoize(kept));
    report(vec![ran(1, 980), ran(1, 1000), memoize, searched(ran(50, 49), 50)])
}

fn sorted_by_groups() -> Report {
    let whole = SortGroups {
        count: 32,
        methods: vec![SortMethod::Quick],
        memory: (26 * KB, 26 * 32 * KB),
        disk: (0, 0),
    };
    let sort = has(ran(1, 1000), Detail::IncrementalSort(whole, SortGroups::default()));
    // The number 1 was of a subquery that the planner took out.
    report(vec![sort, ran(0, 0), ran(1, 1000), searched(ran(1, 1000), 1)])
}

fn bitmaps() -> Vec<Report> {
    let index = || searched(ran(1, 100), 1);
    let table = |did| has(did, Detail::Blocks(81, 0));
    vec![
        report(vec![table(removed(ran(1, 80), 20)), index()]),
        report(vec![table(ran(1, 100)), index()]),
    ]
}

fn stored() -> Report {
    let kept = |did, kb| has(did, Detail::Storage(in_memory(kb)));
    let scan = kept(removed(ran(1, 50), 50), 20);
    report(vec![kept(ran(1, 50), 17), has(ran(1, 50), quicksort(25)), scan, ran(1, 100)])
}

/// A plan with two workers that had nothing to do.
fn in_parallel() -> Report {
    let idle = |did| NodeReport { workers: vec![ran(1, 0), ran(1, 0)], ..did };
    let slept = || has(ran(1, 0), quicksort(25));
    let sort = NodeReport { workers: vec![slept(), slept()], ..ran(3, 5000) };
    report(vec![
        ran(1, 126),
        has(ran(1, 126), Detail::Launched(2)),
        idle(ran(3, 126)),
        has(sort, quicksort(193)),
        idle(ran(3, 5000)),
    ])
}

/// What each plan of the file did.
fn reports() -> Vec<Report> {
    let mut all = sorts();
    all.extend(joins());
    all.extend(groups());
    all.extend([memoized(), memoized(), sorted_by_groups(), sorted_by_groups()]);
    all.extend(bitmaps());
    all.push(report(vec![searched(ran(1, 3), 3)]));
    all.push(stored());
    all.push(report(vec![ran(1, 0), removed(ran(1, 0), 100), ran(0, 0)]));
    all.extend([in_parallel(), in_parallel()]);
    let agg = AggReport { planned: 0, batches: 1, peak: 32 * KB, disk: 0 };
    all.push(report(vec![has(ran(1, 126), Detail::Agg(agg)), searched(ran(1, 5000), 1)]));
    all.push(report(vec![ran(1, 5), NodeReport { workers: vec![ran(1, 5)], ..ran(1, 5) }]));
    all.push(report(vec![ran(1, 3), ran(1, 3)]));
    all
}

/// The rows of `small`.
fn rows() -> (Rc<TupleDesc>, Vec<Row>) {
    let column = |name, of| Attribute::new(name, of, -1, teseladb_rel_core::Oid::INVALID);
    let columns = vec![
        column("id", pg_type::INT4OID),
        column("v", pg_type::INT4OID),
        column("w", pg_type::TEXTOID),
    ];
    let row =
        |i: i32| Row(vec![Some(i.into()), Some(i.into()), Some(format!("w{i}").as_str().into())]);
    (Rc::new(TupleDesc::new(columns)), (1..=3).map(row).collect())
}

/// Checks the text of every plan of a file that ran.
pub fn check_analyzed(cases: &'static str) {
    on_a_thread(move || {
        let mut kit = kit(TABLES);
        let reports = reports();
        let cases: Vec<&str> = cases.trim_end().split("\n%%\n").collect();
        assert_eq!(cases.len(), reports.len());
        let mut wrong = Vec::new();
        for (case, report) in cases.iter().zip(reports) {
            let parts: Vec<&str> = case.split("\n--\n").collect();
            let [statement, _, plan, shown] = parts[..] else { panic!("{case:.80}") };
            let stmt = from_text::<PlannedStmt>(plan).expect("a plan");
            let made = explained(&mut kit.session, statement, (stmt, report), rows());
            let made = made.unwrap_or_else(|error| error.message);
            // The numbers of the queries are of another crate, and what the planner read depends on what was in memory.
            let known = |text: &str| {
                let kept = text.lines().filter(|l| !l.contains("Query Identifier"));
                kept.collect::<Vec<_>>().join("\n").replace("Blocks\": 70,", "Blocks\": 0,")
            };
            let (shown, made) = (known(shown), known(&made));
            if shown != made {
                wrong.push(format!("{statement}\nwanted\n{shown}\nmade\n{made}"));
            }
        }
        assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n\n"));
    });
}

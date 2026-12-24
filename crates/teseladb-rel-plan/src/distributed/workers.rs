//! Translated from `compute_parallel_worker` of optimizer/path/allpaths.c and from `get_parallel_divisor` and
//! `compute_gather_rows` of optimizer/path/costsize.c of the reference (see NOTICE): how many sessions work on a part of a plan and
//! what each of them does.

use teseladb_rel_core::Session;

use crate::info::path::Path;
use crate::info::rel::{RelKind, RelOptInfo};
use crate::selfuncs::clamp_row_est;

/// `max_parallel_workers_per_gather`.
pub fn max_workers(s: &Session) -> i32 {
    s.guc.int("max_parallel_workers_per_gather", 2) as i32
}

/// The workers for some pages, three times as many for each one more, starting at the size worth one.
fn for_pages(pages: f64, least: i64) -> i32 {
    const MOST: i64 = i32::MAX as i64 / 3;
    let mut threshold = least.max(1);
    let mut workers = 1;
    while pages >= (threshold * 3) as f64 {
        workers += 1;
        threshold *= 3;
        if threshold > MOST {
            break;
        }
    }
    workers
}

/// `compute_parallel_worker`: the workers to read some pages of a table, of an index or of both.
pub fn compute_parallel_worker(
    s: &Session,
    rel: &RelOptInfo,
    heap_pages: Option<f64>,
    index_pages: Option<f64>,
    most: i32,
) -> i32 {
    if rel.rel_parallel_workers != -1 {
        return rel.rel_parallel_workers.min(most);
    }
    let least_heap = s.guc.int("min_parallel_table_scan_size", 1024);
    let least_index = s.guc.int("min_parallel_index_scan_size", 64);
    let is_little = |pages: Option<f64>, least: i64| pages.is_some_and(|n| n < least as f64);
    // A small table with others of its inheritance can be worth it.
    if rel.kind == RelKind::Base
        && (is_little(heap_pages, least_heap) || is_little(index_pages, least_index))
    {
        return 0;
    }
    let heap = heap_pages.map(|n| for_pages(n, least_heap));
    let index = index_pages.map(|n| for_pages(n, least_index));
    let workers = match (heap, index) {
        (Some(heap), Some(index)) => heap.min(index),
        (heap, index) => heap.or(index).unwrap_or(0),
    };
    workers.min(most)
}

/// `get_parallel_divisor`: among how many the work of a path is divided. The session of the statement does less the more
/// workers it reads from.
pub fn divisor(s: &Session, workers: i32) -> f64 {
    let own = 1.0 - 0.3 * f64::from(workers);
    let leads = own > 0.0 && s.guc.on("parallel_leader_participation", true);
    f64::from(workers) + if leads { own } else { 0.0 }
}

/// The rows and the cost of the processor of a path that every worker does a part of.
pub fn share(s: &Session, path: &mut Path, cpu: &mut f64) {
    if path.parallel_workers > 0 {
        let divisor = divisor(s, path.parallel_workers);
        path.rows = clamp_row_est(path.rows / divisor);
        *cpu /= divisor;
    }
}

/// `compute_gather_rows`: the rows all the workers of a path give.
pub fn gather_rows(s: &Session, path: &Path) -> f64 {
    clamp_row_est(path.rows * divisor(s, path.parallel_workers))
}

#[cfg(test)]
mod tests {
    use teseladb_rel_testkit::Kit;

    use super::*;

    #[test]
    fn a_table_three_times_as_large_has_another_worker() {
        let mut kit = Kit::new(&[]);
        let s = &mut kit.session;
        let mut rel = RelOptInfo { rel_parallel_workers: -1, ..RelOptInfo::default() };
        let of = |s: &Session, rel: &RelOptInfo, heap, index| {
            compute_parallel_worker(s, rel, heap, index, 8)
        };
        assert_eq!(rel.kind, RelKind::Base);
        assert_eq!(of(s, &rel, Some(1023.0), None), 0);
        assert_eq!(of(s, &rel, Some(1024.0), None), 1);
        assert_eq!(of(s, &rel, Some(3071.0), None), 1);
        assert_eq!(of(s, &rel, Some(3072.0), None), 2);
        assert_eq!(of(s, &rel, Some(9216.0), None), 3);
        assert_eq!(of(s, &rel, Some(1e12), None), 8);
        assert_eq!(of(s, &rel, Some(9216.0), Some(64.0)), 1);
        assert_eq!(of(s, &rel, Some(9216.0), Some(63.0)), 0);
        assert_eq!(of(s, &rel, None, Some(192.0)), 2);
        assert_eq!(compute_parallel_worker(s, &rel, Some(9216.0), None, 2), 2);
        // The option of the table says it whatever its size.
        rel.rel_parallel_workers = 5;
        assert_eq!(of(s, &rel, Some(1.0), None), 5);
        // One of an inheritance is read by workers whatever its size.
        let child =
            RelOptInfo { rel_parallel_workers: -1, kind: RelKind::OtherMember, ..rel.clone() };
        assert_eq!(of(s, &child, Some(1.0), None), 1);
    }

    #[test]
    fn the_session_of_the_statement_helps_until_there_are_four() {
        let mut kit = Kit::new(&[]);
        let s = &mut kit.session;
        let all: Vec<_> = (1..=4).map(|n| (divisor(s, n) * 10.0).round()).collect();
        assert_eq!(all, [17.0, 24.0, 31.0, 40.0]);
        s.guc.set("parallel_leader_participation", "off");
        assert_eq!(divisor(s, 2), 2.0);
    }
}

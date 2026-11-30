//! 025 T113 (FR-055, contract `exchange-frames.md`, "Trozos e intentos"): a leader change or a node's fall in the
//! middle of a statement, with pieces already consumed and pieces half sent, gives no row twice and loses none; the
//! next attempt reads the pieces of the first at the same mark, also when the range was split or merged meanwhile;
//! three attempts end the statement with a `RetryableError`, and so does the fall of a node that runs a stage other
//! than a leaf.

mod sql_frag_host;

use sql_frag_host::*;
use teseladb_io::peer::{SqlEndReason, SqlFragment, SqlFrame};
use teseladb_server::sql_fragments::{
    Coordination, FragmentRun, MAX_ATTEMPTS, Outcome, Progress, Verdict,
};
use teseladb_sqlexec::fragment::OutKind;
use teseladb_types::{Bytes, NodeId};

const OLD_LEADER: NodeId = NodeId(2);
const NEW_LEADER: NodeId = NodeId(3);

/// The frame a coordinator's list of frames sends to `node` to open a fragment.
fn opened(frames: &[(NodeId, SqlFrame)], node: NodeId) -> SqlFragment {
    frames
        .iter()
        .find_map(|(to, frame)| match frame {
            SqlFrame::Fragment(f) if *to == node => Some((**f).clone()),
            _ => None,
        })
        .expect("a fragment opened there")
}

/// Runs attempt 1 for `steps` steps against `exchange`, then hands the coordinator what reached it.
fn first_attempt(
    coordination: &mut Coordination,
    exchange: &mut Exchange,
    steps: usize,
) -> FragmentRun {
    let mut host = Host::new(10_000, 1_000);
    let (_, open) = coordination.open(OLD_LEADER, frame(&spec(OutKind::Hash, 2), 0));
    let SqlFrame::Fragment(open) = open else { panic!("a fragment") };
    let mut fragment = FragmentRun::open(COORDINATOR, *open, &mut host).expect("opened");
    exchange.open(&mut fragment);
    assert_eq!(run(&mut fragment, &mut host, exchange, steps), None, "still running");
    for frame in std::mem::take(&mut exchange.to_coordinator) {
        coordination.on_frame(OLD_LEADER, &frame, &|_| None);
    }
    fragment
}

fn second_attempt(open: SqlFragment, host: &mut Host, exchange: &mut Exchange) {
    assert_eq!(open.attempt, 2);
    let mut fragment = FragmentRun::open(COORDINATOR, open, host).expect("opened");
    exchange.next_attempt(&mut fragment);
    let progress = run(&mut fragment, host, exchange, 1_000_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
}

#[test]
fn a_leader_change_in_the_middle_repeats_no_row_and_loses_none() {
    let mut coordination = Coordination::new(STATEMENT);
    let mut exchange = Exchange::new(2, 1);
    // 10 pieces of 10 batches: after 35 steps some pieces are whole at the receivers and one is half sent.
    let _old = first_attempt(&mut coordination, &mut exchange, 35);
    let taken_before: usize = exchange.numbers().len();
    assert!(taken_before > 0, "some pieces were consumed already");
    let retry = coordination.leader_moved(0, NEW_LEADER);
    assert!(
        retry.iter().any(|(to, f)| *to == OLD_LEADER
            && matches!(
                f,
                SqlFrame::End { fragment: Some(0), reason: SqlEndReason::Cancelled, .. }
            )),
        "{retry:?}"
    );
    let open = opened(&retry, NEW_LEADER);
    assert_eq!(open.mark, MARK, "the same mark");
    assert_eq!(open.pieces.len(), 10, "the pieces of the first attempt");
    second_attempt(open, &mut Host::new(10_000, 1_000), &mut exchange);
    assert_eq!(coordination.retries(), 1);
    // What the receivers took before the retry plus what they took after is every row once.
    let numbers = exchange.numbers();
    let mut every = numbers.clone();
    every.dedup();
    assert_eq!(every.len(), numbers.len(), "no row twice");
    assert_eq!(numbers.len() + taken_before, 10_000, "no row lost");
}

/// 025 FR-086: the coordinator counts each retry where it sends the fragment again, and the attempt that ends counts
/// by its result, in the text the node's `/metrics` writes (`teseladb_sql_fragment_retries_total`,
/// `teseladb_sql_fragments_total{result}`), after the same simulated leader change as the test above.
#[test]
fn a_retry_and_the_end_of_its_attempt_count_in_the_node_s_metrics() {
    use teseladb_server::sql::metrics::{
        FragmentResult, fragment_retries, fragments_ended, render,
    };
    let sample = |text: &str, name: &str| -> f64 {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
            .unwrap_or_else(|| panic!("{name} in {text}"))
    };
    let mut before = String::new();
    render(&mut before);
    let (retries, done) = (fragment_retries(), fragments_ended(FragmentResult::Ok));
    let mut coordination = Coordination::new(STATEMENT);
    let mut exchange = Exchange::new(2, 1);
    let _old = first_attempt(&mut coordination, &mut exchange, 35);
    let retry = coordination.leader_moved(0, NEW_LEADER);
    second_attempt(opened(&retry, NEW_LEADER), &mut Host::new(10_000, 1_000), &mut exchange);
    assert!(fragment_retries() > retries, "the retry was not counted");
    assert!(fragments_ended(FragmentResult::Ok) > done, "the second attempt's end was not counted");
    let mut after = String::new();
    render(&mut after);
    let name = "teseladb_sql_fragment_retries_total";
    assert!(sample(&after, name) > sample(&before, name), "{after}");
    let ok = "teseladb_sql_fragments_total{result=\"ok\"}";
    assert!(sample(&after, ok) > sample(&before, ok), "{after}");
}

#[test]
fn the_fall_of_a_node_runs_its_fragments_again_on_their_new_leaders() {
    let mut coordination = Coordination::new(STATEMENT);
    let mut exchange = Exchange::new(2, 1);
    let _old = first_attempt(&mut coordination, &mut exchange, 52);
    let taken_before = exchange.numbers().len();
    let retry = coordination.node_down(OLD_LEADER, &|_| Some(NEW_LEADER));
    second_attempt(opened(&retry, NEW_LEADER), &mut Host::new(10_000, 1_000), &mut exchange);
    let numbers = exchange.numbers();
    let mut every = numbers.clone();
    every.dedup();
    assert_eq!(every.len(), numbers.len(), "no row twice");
    assert_eq!(numbers.len() + taken_before, 10_000, "no row lost");
}

#[test]
fn a_range_split_or_merged_between_attempts_reads_the_pieces_of_the_first_attempt() {
    let mut coordination = Coordination::new(STATEMENT);
    let mut exchange = Exchange::new(2, 1);
    let _old = first_attempt(&mut coordination, &mut exchange, 35);
    let taken_before = exchange.numbers().len();
    let retry = coordination.leader_moved(0, NEW_LEADER);
    // The new leader would cut its range otherwise (its view changed with the split).
    let mut host = Host::new(10_000, 333);
    second_attempt(opened(&retry, NEW_LEADER), &mut host, &mut exchange);
    let numbers = exchange.numbers();
    assert_eq!(numbers.len() + taken_before, 10_000, "the same rows");
    assert_eq!(host.planned.borrow().len(), 10, "the ten pieces of the first attempt");
}

#[test]
fn a_retryable_error_of_a_fragment_runs_it_again_and_another_error_ends_the_statement() {
    let mut coordination = Coordination::new(STATEMENT);
    coordination.open(OLD_LEADER, frame(&spec(OutKind::Gather, 1), 0));
    let moved = SqlFrame::End {
        statement: STATEMENT,
        fragment: Some(0),
        reason: SqlEndReason::Error { code: 10107, message: "not the leader".into() },
        counters: Bytes::default(),
    };
    let retry = coordination.on_frame(OLD_LEADER, &moved, &|_| Some(NEW_LEADER));
    assert_eq!(opened(&retry, NEW_LEADER).attempt, 2);
    assert_eq!(coordination.verdict(), Verdict::Running);
    // The old attempt's late end changes nothing.
    assert!(coordination.on_frame(OLD_LEADER, &moved, &|_| Some(NEW_LEADER)).is_empty());
    let full = SqlFrame::End {
        statement: STATEMENT,
        fragment: Some(0),
        reason: SqlEndReason::Error { code: 146, message: "over the limit".into() },
        counters: Bytes::default(),
    };
    assert!(coordination.on_frame(NEW_LEADER, &full, &|_| None).is_empty());
    let Verdict::Failed(error) = coordination.verdict() else { panic!("failed") };
    assert_eq!((error.code, error.retryable), (146, false));
}

#[test]
fn a_fragment_that_failed_with_a_retryable_error_is_not_told_to_end_where_its_next_attempt_runs() {
    // The attempt that answered the error ended. An end sent to its node would wait there, for an endpoint nobody
    // listens to, until the next attempt (on the same node, its range's leader unknown) registers it and ends with it,
    // telling the coordinator nothing.
    let mut coordination = Coordination::new(STATEMENT);
    coordination.open(OLD_LEADER, frame(&spec(OutKind::Gather, 1), 0));
    let moved = SqlFrame::End {
        statement: STATEMENT,
        fragment: Some(0),
        reason: SqlEndReason::Error { code: 11602, message: "interrupted at shutdown".into() },
        counters: Bytes::default(),
    };
    let retry = coordination.on_frame(OLD_LEADER, &moved, &|_| None);
    assert_eq!(opened(&retry, OLD_LEADER).attempt, 2, "the same node runs it again");
    assert!(
        retry.iter().all(|(to, f)| *to != OLD_LEADER || matches!(f, SqlFrame::Fragment(_))),
        "only the next attempt goes to the node: {retry:?}"
    );
    // The receivers still drop the chunks the failed attempt left half sent.
    assert!(
        retry.iter().any(|(to, f)| *to == NodeId(10)
            && matches!(
                f,
                SqlFrame::End { fragment: Some(0), reason: SqlEndReason::Cancelled, .. }
            )),
        "{retry:?}"
    );
    // A leader change, where the old attempt may still run, still ends it.
    let moved_on = coordination.leader_moved(0, NEW_LEADER);
    assert!(moved_on.iter().any(|(to, f)| *to == OLD_LEADER && matches!(f, SqlFrame::End { .. })));
}

#[test]
fn three_attempts_end_the_statement_with_a_retryable_error() {
    let mut coordination = Coordination::new(STATEMENT);
    coordination.open(NodeId(2), frame(&spec(OutKind::Gather, 1), 0));
    for attempt in 2..=MAX_ATTEMPTS {
        let retry = coordination.leader_moved(0, NodeId(u64::from(attempt) + 2));
        assert_eq!(opened(&retry, NodeId(u64::from(attempt) + 2)).attempt, attempt);
    }
    let last = coordination.leader_moved(0, NodeId(9));
    assert!(last.iter().all(|(_, frame)| !matches!(frame, SqlFrame::Fragment(_))), "{last:?}");
    let Verdict::Failed(error) = coordination.verdict() else { panic!("failed") };
    assert!(error.retryable, "{error:?}");
    assert_eq!(error.name, "RetryableError");
}

#[test]
fn a_keyed_cut_opened_again_elsewhere_is_followed_no_more_and_the_fall_of_its_old_node_ends_nothing()
 {
    // The coordinator opens a keyed cut again on the partitions left (FR-055): the old partition and its leaf are
    // abandoned; the fall of their node then retries nothing and fails nothing, and the statement waits only for the
    // new opening.
    let mut coordination = Coordination::new(STATEMENT);
    coordination.open(NodeId(2), frame(&spec(OutKind::Hash, 2), 0));
    let mut partition = frame(&spec(OutKind::Gather, 1), 0);
    partition.fragment = 1;
    coordination.open_stage(NodeId(5), partition);
    assert_eq!(coordination.stages_on(NodeId(5)), std::collections::BTreeSet::from([1]));
    coordination.abandon(&std::collections::BTreeSet::from([0, 1]));
    assert!(coordination.stages_on(NodeId(5)).is_empty());
    assert!(coordination.node_down(NodeId(5), &|_| Some(NodeId(2))).is_empty());
    assert!(coordination.node_down(NodeId(2), &|_| Some(NodeId(3))).is_empty());
    assert_eq!(coordination.verdict(), Verdict::Done, "nothing left to wait for");
    // The new opening on node 6.
    let mut moved = frame(&spec(OutKind::Gather, 1), 0);
    moved.fragment = 7;
    coordination.open_stage(NodeId(6), moved);
    assert_eq!(coordination.verdict(), Verdict::Running);
    // A node named as running a stage other than a leaf stays so.
    coordination.inner_stage_on(NodeId(8));
    coordination.abandon(&std::collections::BTreeSet::from([7]));
    coordination.node_down(NodeId(8), &|_| None);
    let Verdict::Failed(error) = coordination.verdict() else { panic!("failed") };
    assert!(error.retryable);
}

#[test]
fn only_the_end_of_the_attempt_that_runs_now_counts_as_its_fragments_end() {
    // A replaced attempt may still end well (it finished before its end reached it): the coordinator must not take
    // that for the end of the fragment, whose next attempt still reads and still takes dynamic filters, and whose
    // counters are those of the attempt that runs now.
    let mut coordination = Coordination::new(STATEMENT);
    coordination.open(OLD_LEADER, frame(&spec(OutKind::Hash, 2), 0));
    assert!(coordination.is_current_end(OLD_LEADER, 0));
    assert!(!coordination.is_current_end(NEW_LEADER, 0), "no attempt runs there");
    coordination.leader_moved(0, NEW_LEADER);
    assert!(!coordination.is_current_end(OLD_LEADER, 0), "the attempt replaced");
    assert!(coordination.is_current_end(NEW_LEADER, 0));
    let done = SqlFrame::End {
        statement: STATEMENT,
        fragment: Some(0),
        reason: SqlEndReason::Done,
        counters: Bytes::default(),
    };
    coordination.on_frame(NEW_LEADER, &done, &|_| None);
    assert!(!coordination.is_current_end(NEW_LEADER, 0), "it ended already");
    // A partition: from its node until it ends, and never once its cut was opened again elsewhere.
    let mut partition = frame(&spec(OutKind::Gather, 1), 0);
    partition.fragment = 1;
    coordination.open_stage(NodeId(5), partition);
    assert!(coordination.is_current_end(NodeId(5), 1));
    assert!(!coordination.is_current_end(NodeId(6), 1));
    coordination.abandon(&std::collections::BTreeSet::from([1]));
    assert!(!coordination.is_current_end(NodeId(5), 1));
    assert!(!coordination.is_current_end(OLD_LEADER, 9), "a fragment it never opened");
}

#[test]
fn the_fall_of_a_node_that_runs_a_stage_other_than_a_leaf_ends_the_statement() {
    let mut coordination = Coordination::new(STATEMENT);
    coordination.open(NodeId(2), frame(&spec(OutKind::Gather, 1), 0));
    coordination.inner_stage_on(NodeId(5));
    assert!(coordination.node_down(NodeId(5), &|_| Some(NodeId(2))).is_empty());
    let Verdict::Failed(error) = coordination.verdict() else { panic!("failed") };
    assert!(error.retryable);
}

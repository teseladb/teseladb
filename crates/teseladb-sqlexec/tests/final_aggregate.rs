//! The final aggregation spread by the hash of the key of the group (025 FR-048): the partial states of the leaves
//! go through an exchange by hash to the cores of the final stage, and no core holds the whole table of groups.

mod common;

use std::collections::BTreeMap;

use common::aggregates::{Kind, aggregate};
use common::*;
use teseladb_columns::account::MemoryAccount;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_sqlexec::aggregate::{AggregateMode, HashAggregate};
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::exchange::{ExchangeReceiver, ExchangeSender, Partitioning};
use teseladb_sqlexec::operator::{Batch, StatementEnv};
use teseladb_sqlexec::physical_expr::expressions::col;
use teseladb_sqlexec::source::BatchSource;

const LEAVES: usize = 4;
const CORES: usize = 4;
const ROWS: i64 = 200_000;

fn aggregation(mode: AggregateMode, input: Node) -> Node {
    let schema = input.op().schema();
    let source = numbers_schema();
    let op = HashAggregate::try_new(
        mode,
        vec![(col("n", &schema).expect("n"), "n".to_owned())],
        vec![
            aggregate(Kind::Sum, "n", &source, "total"),
            aggregate(Kind::Count, "n", &source, "rows"),
        ],
        schema,
    )
    .expect("an aggregation");
    Node::new(Box::new(op), vec![input])
}

/// The partial states of each leaf, which reads every `LEAVES`-th batch of the input.
fn leaves() -> (SchemaRef, Vec<Vec<Batch>>) {
    let batches = numbers(ROWS, 1000);
    let mut schema = None;
    let states = (0..LEAVES)
        .map(|leaf| {
            let mine: Vec<Batch> = batches.iter().skip(leaf).step_by(LEAVES).cloned().collect();
            let mut node = aggregation(
                AggregateMode::Partial,
                Node::leaf(Box::new(BatchSource::new(numbers_schema(), mine))),
            );
            schema = Some(node.op().schema());
            run_with(&env(), &mut node, Some(4096)).0
        })
        .collect();
    (schema.expect("a leaf"), states)
}

/// The states of the leaves, sent through an exchange by the hash of the key to `CORES` receivers.
fn shuffle(schema: &SchemaRef, leaves: &[Vec<Batch>]) -> Vec<Vec<Batch>> {
    let mut receivers: Vec<ExchangeReceiver> = (0..CORES)
        .map(|_| {
            ExchangeReceiver::try_new(1, LEAVES as u32, 1 << 20, schema.clone())
                .expect("a receiver")
        })
        .collect();
    for (leaf, states) in leaves.iter().enumerate() {
        let mut sender = ExchangeSender::try_new(
            1,
            leaf as u32,
            1,
            Partitioning::Hash { keys: vec![0] },
            CORES,
            schema.clone(),
            9,
        )
        .expect("a sender");
        for (partition, receiver) in receivers.iter().enumerate() {
            sender.grant(partition, receiver.initial_credit());
        }
        for (chunk, batch) in states.iter().enumerate() {
            sender.push(chunk as u32, batch).expect("pushed");
            sender.end_chunk(chunk as u32);
            while let Some((partition, frame)) = sender.next_frame() {
                receivers[partition].receive(frame).expect("received");
                for credit in receivers[partition].credits() {
                    sender.grant(partition, credit.bytes.into());
                }
            }
        }
        sender.finish();
        while let Some((partition, frame)) = sender.next_frame() {
            receivers[partition].receive(frame).expect("received");
        }
    }
    receivers
        .iter_mut()
        .map(|receiver| {
            let mut out = Vec::new();
            while let Some(batch) = receiver.take_batch() {
                out.push(batch);
            }
            assert!(receiver.is_finished());
            out
        })
        .collect()
}

/// The final aggregation of `states` in a statement of its own account: its groups and the most it held.
fn finish(schema: &SchemaRef, states: Vec<Batch>) -> (BTreeMap<i64, i64>, usize) {
    let account = MemoryAccount::new(1 << 34);
    let env = StatementEnv::new(0, 9, account.clone());
    let mut node = aggregation(
        AggregateMode::Final,
        Node::leaf(Box::new(BatchSource::new(schema.clone(), states))),
    );
    let out = Driver::with_units(&env, 4096).run(&mut node).expect("the run ends");
    let groups = ints(&out, 0)
        .into_iter()
        .zip(ints(&out, 1))
        .map(|(n, sum)| (n.expect("n"), sum.expect("sum")))
        .collect();
    (groups, account.peak())
}

#[test]
fn the_final_aggregation_by_the_hash_of_the_key_gives_every_group_once() {
    let (schema, leaves) = leaves();
    let mut all = BTreeMap::new();
    for states in shuffle(&schema, &leaves) {
        let (groups, _) = finish(&schema, states);
        for (key, sum) in groups {
            assert!(all.insert(key, sum).is_none(), "group {key} in two cores");
        }
    }
    assert_eq!(all.len(), ROWS as usize);
    assert!(all.iter().all(|(key, sum)| key == sum));
}

#[test]
fn no_core_holds_the_whole_table_of_groups() {
    let (schema, leaves) = leaves();
    let (_, whole) = finish(&schema, leaves.iter().flatten().cloned().collect());
    for states in shuffle(&schema, &leaves) {
        let rows: usize = states.iter().map(|batch| batch.num_rows()).sum();
        assert!(rows < ROWS as usize * 2 / CORES, "a core got {rows} states");
        let (_, peak) = finish(&schema, states);
        assert!(peak < whole / 2, "a core held {peak} bytes, the whole table {whole}");
    }
}

//! Arbitrary bytes give a keyed stage's specification or an error, never a fault (025 FR-039, FR-046, FR-092): the
//! specifications of both versions (a final aggregation over a leaf; joins fed by leaves and by stages, with a chain
//! of steps after them, the anti join of `NOT IN` with its build side sent `hashNullAware`, every kind of output, and
//! sides whose names repeat), as random bytes, with bytes changed, cut or added, and changed field by field before
//! they are written. What decodes writes again to bytes that decode to the same specification, holds at most a bound
//! proportional to its bytes while it decodes, and builds the operators of a partition or refuses them, never panics.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::rc::Rc;
use std::time::Instant;

use teseladb_sqlexec::driver::Node;
use teseladb_sqlexec::fragment::{
    AggregateSpec, ExprSpec, FragmentSpec, Literal, OrderSpec, OutKind, OutSpec, PartialSpec,
    ScanSpec, StatementSpec,
};
use teseladb_sqlexec::fragment_expr::{NodeFunctions, node_functions};
use teseladb_sqlexec::join::{BuildSide, JoinType};
use teseladb_sqlexec::keyed::{
    StageInput, StageOp, StageSource, StageSpec, input_schema, stage_operators,
};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqltest::fuzz::{self, Budget, assert_bounded};
use teseladb_sqltest::rand::StdRng;

teseladb_sqltest::peak_allocator!();

const CASES: u64 = if cfg!(miri) { 100 } else { 10_000 };
/// The bytes a decoder may hold for each byte of a specification: a document of small values is many times its
/// bytes once read (a key and a value of the node's BSON per element), and the specification as many again.
const PER_BYTE: usize = 96;
const SLACK: usize = 256 << 10;

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn column(name: &str) -> ExprSpec {
    ExprSpec::Column(name.to_owned())
}

fn call(name: &str, args: Vec<ExprSpec>) -> ExprSpec {
    ExprSpec::Call { name: name.to_owned(), args }
}

fn out(kind: OutKind, keys: &[&str]) -> OutSpec {
    OutSpec {
        kind,
        keys: keys.iter().map(|k| column(k)).collect(),
        destinations: vec![(0, 0), (1, 1)],
    }
}

/// A fragment's specification over `columns` (name and type), sending by `out`.
fn spec(columns: &[(&str, &str)], partial: Option<PartialSpec>, out: OutSpec) -> FragmentSpec {
    FragmentSpec {
        statement: StatementSpec {
            now_micros: 1_700_000_000_000_000,
            seed: 7,
            ..StatementSpec::default()
        },
        scan: ScanSpec {
            collection: "shop.orders".to_owned(),
            schema_version: 2,
            start: Vec::new(),
            end: Vec::new(),
            columns: columns.iter().map(|(name, _)| (*name).to_owned()).collect(),
            types: columns.iter().map(|(_, ty)| (*ty).to_owned()).collect(),
            limit: None,
        },
        filter: None,
        project: Vec::new(),
        partial,
        archive: false,
        out,
        batch_rows: 4096,
        client_batch_rows: None,
        statistics: false,
        vector: None,
    }
}

fn input(exchange: u32, first_sender: u32, source: StageSource) -> StageInput {
    StageInput { exchange, first_sender, senders: 2, source }
}

fn join(kind: JoinType, build: BuildSide, null_aware: bool, filter: Option<ExprSpec>) -> StageOp {
    StageOp::HashJoin {
        kind,
        left_keys: vec![0],
        right_keys: vec![0],
        filter,
        null_equal: false,
        build,
        null_aware,
    }
}

/// The final half of an aggregation over a leaf, gathered: the first version.
fn final_aggregate() -> StageSpec {
    let partial = PartialSpec::Aggregate {
        group_by: vec![("user".to_owned(), column("user"))],
        aggregates: vec![AggregateSpec {
            function: "sum".to_owned(),
            args: vec![column("total")],
            name: "t".to_owned(),
            distinct: false,
            ignore_nulls: false,
            order: Vec::new(),
            filter: None,
        }],
        top: None,
    };
    let leaf = spec(
        &[("user", "Int64"), ("total", "Int64")],
        Some(partial),
        out(OutKind::Hash, &["user"]),
    );
    StageSpec {
        partition: 1,
        core: 3,
        inputs: vec![input(4, 0, StageSource::Leaf(leaf))],
        op: StageOp::FinalAggregate,
        post: Vec::new(),
        out: out(OutKind::Gather, &[]),
        batch_rows: 8192,
        credit: 8 << 20,
    }
}

/// `NOT IN`: the anti join that builds its right side, sent by the hash of its keys with nulls everywhere.
fn not_in() -> StageSpec {
    let left = spec(&[("k", "Int64"), ("v", "Utf8")], None, out(OutKind::Hash, &["k"]));
    let right = spec(&[("k", "Int64")], None, out(OutKind::HashNullAware, &["k"]));
    StageSpec {
        partition: 0,
        core: 0,
        inputs: vec![input(1, 0, StageSource::Leaf(left)), input(2, 2, StageSource::Leaf(right))],
        op: join(JoinType::Anti, BuildSide::Right, true, None),
        post: Vec::new(),
        out: out(OutKind::Gather, &[]),
        batch_rows: 1,
        credit: 1,
    }
}

/// A join fed by a stage and a leaf whose names repeat (`_id` and `k` on both sides), with a condition, a chain of a
/// filter over the joined names and a top-k, sent to the partition on its own core.
fn chained() -> StageSpec {
    let below = spec(&[("_id", "Int64"), ("k", "Int64")], None, out(OutKind::Hash, &["k"]));
    let leaf = spec(&[("_id", "Int64"), ("k", "Int64")], None, out(OutKind::Broadcast, &[]));
    let joined = [("_id", "Int64"), ("k", "Int64"), ("_id#2", "Int64"), ("k#3", "Int64")];
    let mut filter = spec(&joined, None, out(OutKind::Gather, &[]));
    filter.filter = Some(call(">", vec![column("_id#2"), ExprSpec::Literal(Literal::Int64(-5))]));
    let top = spec(
        &joined,
        Some(PartialSpec::TopK {
            order: vec![OrderSpec { expr: column("k"), descending: true, nulls_first: false }],
            limit: 10,
        }),
        out(OutKind::Gather, &[]),
    );
    StageSpec {
        partition: 1,
        core: 1,
        inputs: vec![input(5, 0, StageSource::Stage(below)), input(6, 2, StageSource::Leaf(leaf))],
        op: join(
            JoinType::Inner,
            BuildSide::Left,
            false,
            Some(call("<>", vec![column("_id"), column("_id#2")])),
        ),
        post: vec![filter, top],
        out: out(OutKind::Local(1), &["k"]),
        batch_rows: 8192,
        credit: u64::MAX >> 1,
    }
}

/// The seed corpus: one specification of each shape, and the same sending by every kind.
fn corpus() -> Vec<StageSpec> {
    let mut all = vec![final_aggregate(), not_in(), chained()];
    for kind in [OutKind::Hash, OutKind::HashNullAware, OutKind::Broadcast, OutKind::Local(0)] {
        let mut sent = final_aggregate();
        sent.out = out(kind, &["user"]);
        all.push(sent);
    }
    all
}

/// The name of a list of a list … of integers, `depth` lists deep.
fn nested(depth: usize) -> String {
    format!("{}Int64{}", "List(".repeat(depth), ")".repeat(depth))
}

/// `stage` with one field changed, as another node might write it.
fn changed(rng: &mut StdRng, stage: &StageSpec, other: &StageSpec) -> StageSpec {
    let mut s = stage.clone();
    match rng.random_range(0..13u8) {
        0 => {
            s.out.kind = fuzz::pick(
                rng,
                &[OutKind::Hash, OutKind::HashNullAware, OutKind::Gather, OutKind::Local(u32::MAX)],
            )
            .clone()
        }
        1 => {
            if let StageOp::HashJoin { null_aware, .. } = &mut s.op {
                *null_aware = !*null_aware;
            }
        }
        2 => {
            if let StageOp::HashJoin { kind, build, .. } = &mut s.op {
                *kind = *fuzz::pick(
                    rng,
                    &[
                        JoinType::Inner,
                        JoinType::Left,
                        JoinType::Right,
                        JoinType::Full,
                        JoinType::Semi,
                        JoinType::Anti,
                    ],
                );
                *build = if rng.random_bool(0.5) { BuildSide::Left } else { BuildSide::Right };
            }
        }
        3 => {
            if let StageOp::HashJoin { left_keys, right_keys, .. } = &mut s.op {
                let key = *fuzz::pick(rng, &[0, 1, 7, usize::MAX >> 1]);
                if rng.random_bool(0.5) { left_keys.push(key) } else { right_keys[0] = key }
            }
        }
        4 => s.post = other.post.clone(),
        5 => {
            if let Some(step) = other.post.first() {
                s.post.insert(0, step.clone());
            }
        }
        6 => s.post.clear(),
        7 => {
            // A leaf becomes what a stage sends, or the other way.
            if let Some(first) = s.inputs.first_mut() {
                first.source = match first.source.clone() {
                    StageSource::Leaf(spec) => StageSource::Stage(spec),
                    StageSource::Stage(spec) => StageSource::Leaf(spec),
                };
            }
        }
        8 => s.inputs = other.inputs.clone(),
        9 => s.op = other.op.clone(),
        10 => s.batch_rows = *fuzz::pick(rng, &[0, 1, u32::MAX]),
        11 => {
            // A column's type nested as deep as a frame can carry, or a little.
            if let Some(first) = s.inputs.first_mut()
                && let Some(ty) = first.source.spec_mut().scan.types.first_mut()
            {
                *ty = nested(*fuzz::pick(rng, &[2, 40, 100_000]));
            }
        }
        _ => {
            if let Some(first) = s.inputs.first_mut() {
                first.senders = *fuzz::pick(rng, &[0, 1, u32::MAX]);
                first.first_sender = rng.random();
            }
        }
    }
    s
}

/// Builds the operators of one partition of `stage` over empty inputs: they are built or refused.
fn build(stage: &StageSpec, functions: &NodeFunctions, config: &Rc<ConfigOptions>) {
    let _ = stage.check_functions(|name| functions.knows(name));
    let _ = (stage.functions(), stage.chained(), stage.statement());
    let inputs: Option<Vec<Node>> = stage
        .inputs
        .iter()
        .map(|input| {
            let schema = input_schema(input, functions, config).ok()?;
            Some(Node::leaf(Box::new(BatchSource::new(schema, Vec::new()))))
        })
        .collect();
    if let Some(inputs) = inputs {
        let _ = stage_operators(stage, inputs, functions, config);
    }
}

/// Decodes `bytes` within the bound; what decodes writes again to the same specification, and is built.
fn decode(bytes: &[u8], functions: &NodeFunctions, config: &Rc<ConfigOptions>) {
    let (decoded, peak) = peak_bytes(|| StageSpec::decode(bytes));
    assert_bounded(peak, bytes.len(), PER_BYTE, SLACK, "a keyed stage specification");
    let Ok(stage) = decoded else {
        return;
    };
    let again = stage.encode().expect("a specification the node read writes again");
    let back = StageSpec::decode(&again).expect("a specification the node wrote");
    // NaN is the one value not equal to itself.
    if !format!("{stage:?}").contains("NaN") {
        assert_eq!(back, stage);
    }
    assert!(StageSpec::is_stage(&again));
    build(&stage, functions, config);
}

#[test]
fn every_stage_of_the_corpus_reads_back_as_written() {
    let (functions, config) = (node_functions(), Rc::new(ConfigOptions::default()));
    for stage in corpus() {
        let bytes = stage.encode().expect("encodes");
        assert_eq!(StageSpec::decode(&bytes).expect("decodes"), stage);
        decode(&bytes, &functions, &config);
    }
    assert!(
        !final_aggregate().chained(),
        "a final aggregation over a leaf, gathered, is of the first version"
    );
    assert!(not_in().chained() && chained().chained());
}

/// `stage` written, changed by `edit`, and read back.
fn edited(
    stage: &StageSpec,
    edit: impl FnOnce(&mut teseladb_bson::Document),
) -> teseladb_sqlplan::common::Result<StageSpec> {
    let mut doc = stage.to_document();
    edit(&mut doc);
    StageSpec::decode(&doc.to_bytes().expect("a document"))
}

/// The join of a stage's document.
fn op_of(doc: &mut teseladb_bson::Document) -> &mut teseladb_bson::Document {
    use teseladb_bson::Value;
    let Some(Value::Document(stage)) = doc.get_mut("stage") else { panic!("a stage") };
    let Some(Value::Document(op)) = stage.get_mut("op") else { panic!("its operation") };
    op
}

#[test]
fn a_stage_reads_back_only_the_joins_columns_and_chains_its_version_carries() {
    use teseladb_bson::Value;
    let refused = |result: teseladb_sqlplan::common::Result<StageSpec>, what: &str| {
        let error = result.expect_err(what);
        assert!(error.to_string().contains(what), "{error} does not say {what}");
    };
    // A cross join has no name of its own: it travels as an inner join.
    let mut cross = not_in();
    cross.op = join(JoinType::Cross, BuildSide::Right, false, None);
    let back = StageSpec::decode(&cross.encode().expect("encodes")).expect("decodes");
    assert!(matches!(back.op, StageOp::HashJoin { kind: JoinType::Inner, .. }), "{back:?}");
    // Key columns written as 32-bit integers read back; any other value, other counts, sides or kinds do not.
    let narrow = edited(&not_in(), |doc| {
        op_of(doc).insert("leftKeys", Value::Array(vec![Value::Int32(0)]));
    })
    .expect("32-bit key columns");
    assert!(matches!(narrow.op, StageOp::HashJoin { ref left_keys, .. } if left_keys == &[0]));
    refused(
        edited(&not_in(), |doc| {
            op_of(doc).insert("leftKeys", Value::Array(vec![Value::String("k".into())]));
        }),
        "leftKeys",
    );
    refused(
        edited(&not_in(), |doc| {
            op_of(doc).insert("rightKeys", Value::Array(vec![Value::Int64(0), Value::Int64(1)]));
        }),
        "keys of a join",
    );
    refused(edited(&not_in(), |doc| drop(op_of(doc).insert("build", "middle"))), "build side");
    refused(edited(&not_in(), |doc| drop(op_of(doc).insert("join", "sideways"))), "kind of join");
    // A chain under the first version, and a chain with a limit before its last step.
    refused(
        edited(&chained(), |doc| drop(doc.insert("v", Value::Int32(1)))),
        "version 1 with a chain",
    );
    let mut limited = chained();
    limited.post[0].scan.limit = Some(1);
    refused(StageSpec::decode(&limited.encode().expect("encodes")), "chain of a keyed stage");
}

#[test]
fn every_input_of_a_stage_takes_the_statement_and_the_rows_the_client_asks_for() {
    let mut stage = chained();
    let statement = StatementSpec { now_micros: 5, seed: 9, ..StatementSpec::default() };
    stage.set_statement(&statement, Some(100));
    assert_eq!(stage.statement(), statement);
    for input in &stage.inputs {
        assert_eq!(input.source.spec().client_batch_rows, Some(100));
    }
}

#[test]
fn a_column_type_nested_deeper_than_any_column_is_refused_where_the_stage_is_built() {
    // Before, the type's name was parsed by recursion without a bound: a peer's specification with a type a hundred
    // thousand lists deep overflowed the stack of the core that built the partition.
    let (functions, config) = (node_functions(), Rc::new(ConfigOptions::default()));
    let mut stage = final_aggregate();
    stage.inputs[0].source.spec_mut().scan.types[1] = nested(100_000);
    let bytes = stage.encode().expect("encodes");
    let back = StageSpec::decode(&bytes).expect("the type travels as a name");
    assert!(input_schema(&back.inputs[0], &functions, &config).is_err());
    build(&back, &functions, &config);
}

#[test]
fn random_bytes_give_a_stage_or_an_error() {
    let (functions, config) = (node_functions(), Rc::new(ConfigOptions::default()));
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5354_4731,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mut bytes = fuzz::random_bytes(rng, 512);
            let len = bytes.len();
            if len >= 4 && rng.random_bool(0.5) {
                bytes[..4].copy_from_slice(&(len as u32).to_le_bytes());
            }
            decode(&bytes, &functions, &config);
        },
    );
}

#[test]
fn damaged_stages_give_a_stage_or_an_error() {
    let (functions, config) = (node_functions(), Rc::new(ConfigOptions::default()));
    let valid: Vec<Vec<u8>> = corpus().iter().map(|s| s.encode().expect("encodes")).collect();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5354_4732,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let bytes = fuzz::pick(rng, &valid);
            let other = fuzz::pick(rng, &valid);
            decode(&fuzz::damage(rng, bytes, 8, other), &functions, &config);
        },
    );
}

#[test]
fn stages_changed_field_by_field_read_back_or_are_refused() {
    let (functions, config) = (node_functions(), Rc::new(ConfigOptions::default()));
    let all = corpus();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5354_4733,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mut stage = fuzz::pick(rng, &all).clone();
            for _ in 0..rng.random_range(1..4u8) {
                let other = fuzz::pick(rng, &all);
                stage = changed(rng, &stage, other);
            }
            let bytes = stage.encode().expect("encodes");
            // Whatever a node writes reads back as it was, or is refused whole.
            if let Ok(back) = StageSpec::decode(&bytes) {
                assert_eq!(back, stage);
            }
            decode(&bytes, &functions, &config);
        },
    );
}

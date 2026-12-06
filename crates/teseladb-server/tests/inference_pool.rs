//! 026 T315 (FR-069, FR-082, FR-124, SC-023): the inference threads of a node, which run the models of level 2.
//!
//! - No reactor runs a model: a job runs on an inference thread, outside every shard.
//! - The queue of queries and the queue of indexing between the reactors and the threads are bounded: a full queue of
//!   queries answers `EmbeddingInferenceUnavailable`, and a full queue of indexing gives the job back so that its texts
//!   stay pending in their queue.
//! - The threads serve the two queues by turns and, within each, the tenants by turns: an initial build leaves room to
//!   the queries, and a tenant to the others.
//! - With `--inference-threads 0` on every node the cluster refuses an index of level 2, and `embed()` with a model of
//!   level 2 answers `EmbeddingInferenceUnavailable`; one node with threads is enough.
//! - The CPU quota is kept: at 25 % a thread works a quarter of the time.
//! - A job of the queue of queries takes up to `--inference-job-threads` of the threads free when it starts, a job of
//!   indexing one; the threads of a job wait actively between two splits for a bounded time, and with the queues empty
//!   every thread is blocked and takes no CPU.
//! - The memory of each thread is back at rest after each job, and a job that does not fit in its thread's share of
//!   `--inference-memory-bytes` fails without stopping the node and leaves its texts without vector, with that reason.

#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/graph_model.rs"]
mod graph_model;
/// The writer of the graph format of the importer's tests.
#[cfg(target_os = "linux")]
#[path = "../../teseladb-embed/src/import/tests/onnx.rs"]
#[allow(dead_code)]
mod onnx;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::sync::mpsc;
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_embed::encoder::input::{Role, TextTokenizer, WithSpecialTokens};
#[cfg(target_os = "linux")]
use teseladb_embed::encoder::job::{EmbedRequest, Embedding};
#[cfg(target_os = "linux")]
use teseladb_embed::tokenizer::stream::Scratch;
#[cfg(target_os = "linux")]
use teseladb_embed::weights::model_file::ModelFile;
#[cfg(target_os = "linux")]
use teseladb_infer::exec::{Budget, NoDeadline, NotCancelled};
#[cfg(target_os = "linux")]
use teseladb_server::embed_prepare::{self, ModelBytes};
#[cfg(target_os = "linux")]
use teseladb_server::inference_pool::{
    InferJob, InferencePool, JobFailure, PoolOpts, QueueKind, Refused, Submission, check_cpu_list,
    refusal,
};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node_versions::inference;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};
#[cfg(target_os = "linux")]
use teseladb_wire::commands::embedding_models::{
    LIST_EMBEDDING_MODELS, LOAD_EMBEDDING_MODEL, MODELS_DB,
};
#[cfg(target_os = "linux")]
use teseladb_wire::error::EMBEDDING_INFERENCE_UNAVAILABLE;

#[cfg(target_os = "linux")]
use common::Client;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            ("no_reactor_runs_a_model", no_reactor_runs_a_model),
            ("the_two_queues_are_bounded", the_two_queues_are_bounded),
            (
                "the_queues_and_the_tenants_are_served_by_turns",
                the_queues_and_the_tenants_are_served_by_turns,
            ),
            ("the_cpu_quota_is_kept", the_cpu_quota_is_kept),
            (
                "a_query_job_takes_the_free_threads_and_an_indexing_job_one",
                a_query_job_takes_the_free_threads_and_an_indexing_job_one,
            ),
            (
                "the_threads_wait_actively_only_between_splits_and_block_when_idle",
                the_threads_wait_actively_only_between_splits_and_block_when_idle,
            ),
            (
                "the_memory_of_a_thread_is_at_rest_after_each_job_and_a_job_too_large_fails_alone",
                the_memory_of_a_thread_is_at_rest_after_each_job_and_a_job_too_large_fails_alone,
            ),
            (
                "an_inference_cpu_list_on_the_reactors_is_refused",
                an_inference_cpu_list_on_the_reactors_is_refused,
            ),
            (
                "without_inference_threads_on_every_node_level_two_is_unavailable",
                without_inference_threads_on_every_node_level_two_is_unavailable,
            ),
        ],
        &[("none", |a| config(a, 0)), ("two", |a| config(a, 2))],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

/// The memory of models of the nodes.
#[cfg(target_os = "linux")]
const MEMORY: u64 = 64 * 1024 * 1024;
/// The model of the node cases.
#[cfg(target_os = "linux")]
const MODEL: &str = "acme/graph";
/// Bytes of each portion of a load.
#[cfg(target_os = "linux")]
const PORTION: usize = 1024;
/// How long a node may take to settle.
#[cfg(target_os = "linux")]
const SETTLE: Duration = Duration::from_secs(60);
/// The memory of the threads of the in-process pools.
#[cfg(target_os = "linux")]
const POOL_MEMORY: u64 = 64 << 20;

/// A node with one core and `threads` inference threads.
#[cfg(target_os = "linux")]
fn config(a: &NodeArgs, threads: u32) -> NodeConfig {
    let mut i = inference(&[], MEMORY);
    i.inference_threads = threads;
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        inference: i,
        inference_pool: PoolOpts { threads: threads as usize, ..PoolOpts::default() },
        ..common::config(a.join.clone())
    }
}

/// A pool of `threads` threads, `job_threads` a query job may take, at `quota` % of a CPU, with queues of `queue`
/// jobs.
#[cfg(target_os = "linux")]
fn pool(threads: usize, job_threads: usize, quota: u32, queue: usize) -> Arc<InferencePool> {
    let opts = PoolOpts {
        threads,
        cpu_list: Vec::new(),
        cpu_quota_percent: quota,
        memory_bytes: POOL_MEMORY,
        job_threads,
        queue_jobs: queue,
    };
    InferencePool::start(&opts, None).expect("threads")
}

/// A job of `queue` for `tenant`.
#[cfg(target_os = "linux")]
fn job(queue: QueueKind, tenant: u32, f: InferJob) -> Submission {
    Submission { queue, tenant, model: MODEL.to_owned(), job: f }
}

/// A job that waits until `gate` lets it go, after saying it started on `started`.
#[cfg(target_os = "linux")]
fn held(started: &mpsc::Sender<()>, gate: &Arc<Mutex<mpsc::Receiver<()>>>) -> InferJob {
    let (started, gate) = (started.clone(), Arc::clone(gate));
    Box::new(move |_| {
        let _ = started.send(());
        let _ = gate.lock().unwrap().recv();
        Ok(())
    })
}

/// Waits until `pool` runs no job and its queues are empty.
#[cfg(target_os = "linux")]
fn quiet(pool: &InferencePool) {
    let end = Instant::now() + SETTLE;
    while pool.busy_threads() > 0
        || pool.idle_threads() < pool.threads()
        || pool.queue_depth(QueueKind::Query) > 0
        || pool.queue_depth(QueueKind::Indexing) > 0
    {
        assert!(Instant::now() < end, "the pool did not go quiet");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[cfg(target_os = "linux")]
fn no_reactor_runs_a_model() {
    let p = pool(2, 1, 100, 8);
    let (tx, rx) = mpsc::channel();
    for queue in [QueueKind::Query, QueueKind::Indexing] {
        let tx = tx.clone();
        let s = job(
            queue,
            1,
            Box::new(move |_| {
                let name = std::thread::current().name().map(str::to_owned);
                let _ = tx.send((name, teseladb_io::engine::wait::this_shard()));
                Ok(())
            }),
        );
        assert!(p.submit(s).is_ok());
    }
    for _ in 0..2 {
        let (name, shard) = rx.recv_timeout(SETTLE).expect("the job ran");
        assert!(name.is_some_and(|n| n.starts_with("inference-")), "an inference thread");
        assert_eq!(shard, None, "outside every shard");
    }
}

#[cfg(target_os = "linux")]
fn the_two_queues_are_bounded() {
    const QUEUE: usize = 3;
    let p = pool(1, 1, 100, QUEUE);
    let (started, on) = mpsc::channel();
    let (open, gate) = mpsc::channel::<()>();
    let gate = Arc::new(Mutex::new(gate));
    assert!(p.submit(job(QueueKind::Query, 1, held(&started, &gate))).is_ok());
    on.recv_timeout(SETTLE).expect("the thread is busy");
    for kind in [QueueKind::Query, QueueKind::Indexing] {
        for _ in 0..QUEUE {
            assert!(p.submit(job(kind, 1, Box::new(|_| Ok(())))).is_ok());
        }
        assert_eq!(p.queue_depth(kind), QUEUE);
    }
    // A query over the bound is answered at once.
    let Err(Refused::Full(back)) = p.submit(job(QueueKind::Query, 2, Box::new(|_| Ok(())))) else {
        panic!("a full queue of queries takes no more");
    };
    assert_eq!(back.tenant, 2);
    let e = refusal(&Refused::Full(back));
    assert_eq!(e.code, EMBEDDING_INFERENCE_UNAVAILABLE, "{e:?}");
    // A batch of indexing over the bound comes back to its leader, whose texts stay pending.
    let Err(Refused::Full(back)) = p.submit(job(QueueKind::Indexing, 3, Box::new(|_| Ok(()))))
    else {
        panic!("a full queue of indexing takes no more");
    };
    assert_eq!((back.queue, back.tenant), (QueueKind::Indexing, 3));
    for _ in 0..1 {
        open.send(()).unwrap();
    }
    quiet(&p);
    assert!(p.submit(back).is_ok(), "taken once there is room");
    quiet(&p);
}

#[cfg(target_os = "linux")]
fn the_queues_and_the_tenants_are_served_by_turns() {
    let p = pool(1, 1, 100, 16);
    let (started, on) = mpsc::channel();
    let (open, gate) = mpsc::channel::<()>();
    let gate = Arc::new(Mutex::new(gate));
    assert!(p.submit(job(QueueKind::Indexing, 9, held(&started, &gate))).is_ok());
    on.recv_timeout(SETTLE).expect("the thread is busy");
    let order = Arc::new(Mutex::new(Vec::new()));
    let note = |kind: QueueKind, tenant: u32, n: u32| {
        let order = Arc::clone(&order);
        job(
            kind,
            tenant,
            Box::new(move |_| {
                order.lock().unwrap().push((kind, tenant, n));
                Ok(())
            }),
        )
    };
    // An initial build of tenant 1 before anything else, then a smaller one of tenant 2, then queries.
    for n in 0..4 {
        assert!(p.submit(note(QueueKind::Indexing, 1, n)).is_ok());
    }
    assert!(p.submit(note(QueueKind::Indexing, 2, 0)).is_ok());
    for n in 0..2 {
        assert!(p.submit(note(QueueKind::Query, 1, n)).is_ok());
    }
    assert!(p.submit(note(QueueKind::Query, 3, 0)).is_ok());
    open.send(()).unwrap();
    quiet(&p);
    use QueueKind::{Indexing as I, Query as Q};
    // The held job was of indexing: the queries go first, then the queues alternate, and the tenants within each.
    let want = vec![
        (Q, 1, 0),
        (I, 1, 0),
        (Q, 3, 0),
        (I, 2, 0),
        (Q, 1, 1),
        (I, 1, 1),
        (I, 1, 2),
        (I, 1, 3),
    ];
    assert_eq!(*order.lock().unwrap(), want);
}

/// Works on the CPU for `d`.
#[cfg(target_os = "linux")]
fn spin(d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end {
        std::hint::spin_loop();
    }
}

/// How long `jobs` jobs of `each` of work take on one thread at `quota` %.
#[cfg(target_os = "linux")]
fn worked(quota: u32, jobs: u32, each: Duration) -> Duration {
    let p = pool(1, 1, quota, 16);
    let (tx, rx) = mpsc::channel();
    let began = Instant::now();
    for _ in 0..jobs {
        let tx = tx.clone();
        let s = job(
            QueueKind::Indexing,
            1,
            Box::new(move |_| {
                spin(each);
                let _ = tx.send(Instant::now());
                Ok(())
            }),
        );
        assert!(p.submit(s).is_ok());
    }
    let last = (0..jobs).map(|_| rx.recv_timeout(SETTLE).expect("a job")).max().unwrap();
    last - began
}

#[cfg(target_os = "linux")]
fn the_cpu_quota_is_kept() {
    const EACH: Duration = Duration::from_millis(40);
    const JOBS: u32 = 5;
    let whole = worked(100, JOBS, EACH);
    assert!(whole < EACH * JOBS * 2, "at 100 % a thread works without pause: {whole:?}");
    // At 25 %, each job of 40 ms is followed by 120 ms of rest: five jobs end after four rests.
    let quarter = worked(25, JOBS, EACH);
    assert!(quarter >= EACH * JOBS + EACH * 3 * (JOBS - 1), "at 25 %: {quarter:?}");
}

/// The threads a job of `queue` gets on `p`, and the threads its tasks ran on.
#[cfg(target_os = "linux")]
fn threads_of(p: &InferencePool, queue: QueueKind) -> (usize, usize) {
    let (tx, rx) = mpsc::channel();
    let s = job(
        queue,
        1,
        Box::new(move |run| {
            let degree = run.parallel.degree_of_parallelism();
            let ran = Mutex::new(std::collections::HashSet::new());
            let mut parts: Vec<Box<dyn FnMut() + Send + '_>> = (0..64)
                .map(|_| {
                    Box::new(|| {
                        spin(Duration::from_micros(300));
                        ran.lock().unwrap().insert(std::thread::current().id());
                    }) as Box<dyn FnMut() + Send>
                })
                .collect();
            let mut tasks: Vec<&mut (dyn FnMut() + Send)> =
                parts.iter_mut().map(|b| &mut **b as &mut (dyn FnMut() + Send)).collect();
            run.parallel.run(&mut tasks);
            drop(tasks);
            drop(parts);
            let _ = tx.send((degree, ran.lock().unwrap().len()));
            Ok(())
        }),
    );
    assert!(p.submit(s).is_ok());
    rx.recv_timeout(SETTLE).expect("the job ran")
}

#[cfg(target_os = "linux")]
fn a_query_job_takes_the_free_threads_and_an_indexing_job_one() {
    let p = pool(4, 3, 100, 8);
    quiet(&p);
    let (degree, ran) = threads_of(&p, QueueKind::Query);
    assert_eq!(degree, 3, "up to --inference-job-threads");
    assert!(ran > 1, "its tasks ran on {ran} threads");
    quiet(&p);
    assert_eq!(threads_of(&p, QueueKind::Indexing), (1, 1), "a job of indexing takes one");
    quiet(&p);
    // With two threads busy a query takes the two free ones: itself and one more.
    let (started, on) = mpsc::channel();
    let (open, gate) = mpsc::channel::<()>();
    let gate = Arc::new(Mutex::new(gate));
    for _ in 0..2 {
        assert!(p.submit(job(QueueKind::Indexing, 1, held(&started, &gate))).is_ok());
        on.recv_timeout(SETTLE).expect("a busy thread");
    }
    assert_eq!(threads_of(&p, QueueKind::Query).0, 2, "the threads free when it starts");
    for _ in 0..2 {
        open.send(()).unwrap();
    }
    quiet(&p);
}

/// The CPU time of the inference threads of this process, by thread.
#[cfg(target_os = "linux")]
fn cpu_ticks() -> Vec<u64> {
    let mut out = Vec::new();
    for t in std::fs::read_dir("/proc/self/task").expect("the threads").flatten() {
        let comm = std::fs::read_to_string(t.path().join("comm")).unwrap_or_default();
        if !comm.starts_with("inference-") {
            continue;
        }
        let stat = std::fs::read_to_string(t.path().join("stat")).unwrap_or_default();
        let after = stat.rsplit_once(')').map_or("", |s| s.1);
        let f: Vec<u64> = after.split_whitespace().filter_map(|v| v.parse().ok()).collect();
        // utime and stime: the 14th and 15th fields of the line, the 12th and 13th after the name.
        out.push(f.get(10).copied().unwrap_or(0) + f.get(11).copied().unwrap_or(0));
    }
    out
}

#[cfg(target_os = "linux")]
fn the_threads_wait_actively_only_between_splits_and_block_when_idle() {
    const PAUSE: Duration = Duration::from_millis(300);
    let p = pool(4, 4, 100, 8);
    let (tx, rx) = mpsc::channel();
    // One job with two splits and a pause between them: its lent threads spin only for a bounded time.
    let s = job(
        QueueKind::Query,
        1,
        Box::new(move |run| {
            let mut count = 0;
            for _ in 0..2 {
                let mut parts: Vec<Box<dyn FnMut() + Send + '_>> =
                    (0..8).map(|_| Box::new(|| spin(Duration::from_micros(100))) as _).collect();
                let mut tasks: Vec<&mut (dyn FnMut() + Send)> =
                    parts.iter_mut().map(|b| &mut **b as &mut (dyn FnMut() + Send)).collect();
                run.parallel.run(&mut tasks);
                count += 1;
                if count == 1 {
                    let before: u64 = cpu_ticks().iter().sum();
                    std::thread::sleep(PAUSE);
                    let after: u64 = cpu_ticks().iter().sum();
                    let _ = tx.send(after - before);
                }
            }
            Ok(())
        }),
    );
    assert!(p.submit(s).is_ok());
    let paused = rx.recv_timeout(SETTLE).expect("the pause");
    // 300 ms is 30 ticks of 10 ms: the three lent threads spinning would take 90.
    assert!(paused <= 6, "{paused} ticks of CPU while the job paused");
    quiet(&p);
    let before = cpu_ticks();
    assert_eq!(before.len(), 4, "the four threads");
    std::thread::sleep(PAUSE);
    let after = cpu_ticks();
    let spent: u64 = after.iter().zip(&before).map(|(a, b)| a - b).sum();
    assert!(spent <= 1, "{spent} ticks of CPU with the queues empty");
}

/// The same tokens as the node's encoder reads them.
#[cfg(target_os = "linux")]
struct Bytes;

#[cfg(target_os = "linux")]
impl TextTokenizer for Bytes {
    fn encode(&self, text: &str, max_tokens: usize, _: &mut Scratch, out: &mut Vec<u32>) -> bool {
        out.extend(text.bytes().take(max_tokens).map(|b| 4 + u32::from(b) % 90));
        text.len() > max_tokens
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&[], &[])
    }
}

/// A job that embeds `texts` with `prepared` and sends what each text got.
#[cfg(target_os = "linux")]
fn embed_job(
    prepared: &Arc<embed_prepare::PreparedGraph>,
    tx: &mpsc::Sender<Vec<Result<usize, String>>>,
) -> InferJob {
    let (prepared, tx) = (Arc::clone(prepared), tx.clone());
    Box::new(move |run| {
        const TEXTS: [&str; 2] = ["gato negro", "un texto algo más largo que el otro"];
        let tokenizer = WithSpecialTokens { tokenizer: Bytes, before: vec![1], after: vec![2] };
        let request = EmbedRequest { texts: &TEXTS, role: Role::Document, dimensions: None };
        let mut budget = Budget::new(&NoDeadline, &NotCancelled);
        let parallel = run.parallel;
        let memory = &mut *run.memory;
        let out = prepared.with_model(|m| {
            embed_prepare::encoder(m, &tokenizer, parallel).run(memory, &request, &mut budget)
        });
        let texts = match out {
            Ok(texts) => texts
                .into_iter()
                .map(|t| {
                    t.result.map(|e| match e {
                        Embedding::Dense(v) => v.len(),
                        Embedding::Sparse(v) => v.len(),
                        Embedding::Score(_) => 1,
                    })
                })
                .collect(),
            Err(e) => vec![Err(e.to_string())],
        };
        let failed = texts.iter().any(Result::is_err);
        let _ = tx.send(texts);
        if failed { Err(JobFailure::Memory) } else { Ok(()) }
    })
}

#[cfg(target_os = "linux")]
fn the_memory_of_a_thread_is_at_rest_after_each_job_and_a_job_too_large_fails_alone() {
    let file = graph_model::graph_file(MODEL);
    let cpu = teseladb_infer_ops::cpu::detected_cpu();
    let prepared = embed_prepare::prepare(ModelBytes::Heap(file), cpu).expect("prepared");
    let (tx, rx) = mpsc::channel();
    let p = pool(2, 1, 100, 8);
    for _ in 0..3 {
        assert!(p.submit(job(QueueKind::Indexing, 1, embed_job(&prepared, &tx))).is_ok());
        let texts = rx.recv_timeout(SETTLE).expect("the job");
        assert!(texts.iter().all(Result::is_ok), "{texts:?}");
    }
    quiet(&p);
    for thread in 0..p.threads() {
        assert_eq!(p.memory_in_use(thread), 0, "thread {thread} back at rest");
    }
    // Threads whose share of the memory cannot hold the job.
    let small = PoolOpts { threads: 2, memory_bytes: 2048, ..PoolOpts::default() };
    let tight = InferencePool::start(&small, None).expect("threads");
    assert!(tight.submit(job(QueueKind::Indexing, 1, embed_job(&prepared, &tx))).is_ok());
    let texts = rx.recv_timeout(SETTLE).expect("the job");
    assert!(!texts.is_empty() && texts.iter().all(Result::is_err), "{texts:?}");
    assert!(texts.iter().flatten().count() == 0);
    let reason = texts[0].as_ref().unwrap_err();
    // The reason of the memory refused: what the job had left and what it needed.
    assert!(reason.contains("bytes left") && reason.contains("needs"), "{reason}");
    quiet(&tight);
    assert_eq!(tight.failed(MODEL, JobFailure::Memory), 1);
    // The threads go on: the next job that fits runs.
    assert!(tight.submit(job(QueueKind::Indexing, 1, Box::new(|_| Ok(())))).is_ok());
    quiet(&tight);
    assert_eq!(tight.jobs(MODEL, QueueKind::Indexing), 2);
}

#[cfg(target_os = "linux")]
fn an_inference_cpu_list_on_the_reactors_is_refused() {
    let e = check_cpu_list(&[2, 3], &[0, 1, 2]).expect_err("CPU 2 is a reactor's");
    assert!(e.contains('2'), "{e}");
    assert!(check_cpu_list(&[2, 3], &[0, 1]).is_ok());
    assert!(check_cpu_list(&[], &[0, 1]).is_ok());
    // Pinned to its list: the first CPU this process may use.
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let allowed = status.lines().find_map(|l| l.strip_prefix("Cpus_allowed_list:")).unwrap();
    let first: usize = allowed.trim().split([',', '-']).next().unwrap().parse().unwrap();
    let opts = PoolOpts { threads: 1, cpu_list: vec![first], ..PoolOpts::default() };
    let p = InferencePool::start(&opts, None).expect("threads");
    let (tx, rx) = mpsc::channel();
    let s = job(
        QueueKind::Query,
        1,
        Box::new(move |_| {
            let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
            let cpus = status.lines().find_map(|l| l.strip_prefix("Cpus_allowed_list:"));
            let _ = tx.send(cpus.map(|c| c.trim().to_owned()));
            Ok(())
        }),
    );
    assert!(p.submit(s).is_ok());
    let pinned = rx.recv_timeout(SETTLE).expect("ran");
    assert_eq!(pinned, Some(first.to_string()));
}

/// Sends the model file by portions and waits until it is `READY`.
#[cfg(target_os = "linux")]
fn load(c: &mut Client, file: &[u8]) {
    let parsed = ModelFile::parse(file).expect("a model file");
    let memory = parsed
        .descriptor()
        .parameter(teseladb_embed::executor::PARAM_MEMORY_BYTES)
        .and_then(teseladb_embed::weights::descriptor::ParamValue::as_uint)
        .expect("declared");
    let sha = file[file.len() - 32..].to_vec();
    let mut at = 0;
    while at < file.len() {
        let end = (at + PORTION).min(file.len());
        let portion = Document::new()
            .with(LOAD_EMBEDDING_MODEL, MODEL)
            .with("offset", Value::Int64(at as i64))
            .with("totalBytes", Value::Int64(file.len() as i64))
            .with("sha256", Value::Binary { subtype: 0, bytes: sha.clone() })
            .with("memoryBytes", Value::Int64(memory as i64))
            .with("data", Value::Binary { subtype: 0, bytes: file[at..end].to_vec() });
        let r = c.run(MODELS_DB, portion);
        assert!(common::ok(&r), "{r:?}");
        at = end;
    }
    let end = Instant::now() + SETTLE;
    loop {
        let r = c.run(MODELS_DB, Document::new().with(LIST_EMBEDDING_MODELS, 1));
        let ready = matches!(r.get("models"), Some(Value::Array(ms)) if ms.iter().any(|m| matches!(m,
            Value::Document(d) if d.get("state") == Some(&Value::from("READY")))));
        if ready {
            return;
        }
        assert!(Instant::now() < end, "the model READY");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Creates an `autoEmbed` index of the level-2 model.
#[cfg(target_os = "linux")]
fn create(c: &mut Client) -> Document {
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "t")
        .with("model", MODEL)
        .with("modality", "text");
    let def = Document::new().with("fields", Value::Array(vec![Value::Document(field)]));
    let spec =
        Document::new().with("name", "ae").with("type", "vectorSearch").with("definition", def);
    c.run(
        "db",
        Document::new()
            .with("createSearchIndexes", "c")
            .with("indexes", Value::Array(vec![Value::Document(spec)])),
    )
}

#[cfg(target_os = "linux")]
fn without_inference_threads_on_every_node_level_two_is_unavailable() {
    let one = start_self("none", &[], None, &[]);
    assert!(one.wait_ready(common::READY));
    let two = start_self("none", &[one.peer_addr().to_string()], None, &[]);
    assert!(two.wait_ready(common::READY));
    let mut c = Client::new(&one);
    load(&mut c, &graph_model::graph_file(MODEL));
    let doc = Document::new().with("t", "gato negro");
    let r = c.run(
        "db",
        Document::new()
            .with("insert", "c")
            .with("documents", Value::Array(vec![Value::Document(doc)])),
    );
    assert!(common::ok(&r), "{r:?}");
    let r = create(&mut c);
    assert!(!common::ok(&r), "an index of level 2 without inference threads: {r:?}");
    assert!(
        matches!(r.get("errmsg"), Some(Value::String(m)) if m.contains("inference threads")),
        "{r:?}"
    );
    let sql = format!("SELECT embed('{MODEL}', 'gato negro') AS v");
    let r = c.run("db", Document::new().with("sql", sql).with("maxTimeMS", 30_000));
    assert_eq!(r.get("code"), Some(&Value::Int32(EMBEDDING_INFERENCE_UNAVAILABLE.code)), "{r:?}");
    // One node with inference threads is enough for the cluster to take the index.
    let three = start_self("two", &[one.peer_addr().to_string()], None, &[]);
    assert!(three.wait_ready(common::READY));
    let end = Instant::now() + SETTLE;
    loop {
        let r = create(&mut c);
        if common::ok(&r) {
            break;
        }
        assert!(Instant::now() < end, "the index of level 2 with a node of threads: {r:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
    three.stop();
    two.stop();
    one.stop();
}

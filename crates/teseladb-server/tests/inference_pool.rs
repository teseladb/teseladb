//! 026 T315 (FR-069, FR-082, FR-124, SC-023): the inference threads of a node, which run the models of level 2.
//!
//! - No reactor runs a model: a job runs on an inference thread, outside every shard.
//! - The queue of queries and the queue of indexing between the reactors and the threads are bounded: a full queue of
//!   queries answers `EmbeddingInferenceUnavailable`, and a full queue of indexing gives the job back so that its texts
//!   stay pending in their queue.
//! - The threads serve the two queues by turns and, within each, the tenants by turns: an initial build leaves room to
//!   the queries, and a tenant to the others.
//! - With `--inference-threads 0` on every node, a row of an index of level 2 and `tesela_embed` with its model are refused
//!   with `57P03`; one node with threads and the tag `workload=inference` is enough.
//! - The CPU quota is kept: at 25 % a thread works a quarter of the time.
//! - A job of the queue of queries takes up to `--inference-job-threads` of the threads free when it starts, a job of
//!   indexing one; the threads of a job wait actively between two splits for a bounded time, and with the queues empty
//!   every thread is blocked and takes no CPU.
//! - The memory of each thread is back at rest after each job, and a job that does not fit in its thread's share of
//!   `--inference-memory-bytes` fails without stopping the node and leaves its texts without vector, with that reason.

#[cfg(target_os = "linux")]
#[path = "common/admin.rs"]
mod admin;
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
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
use std::sync::mpsc;
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use std::cell::Cell;
#[cfg(target_os = "linux")]
use teseladb_embed::encoder::input::{Role, TextTokenizer, WithSpecialTokens};
#[cfg(target_os = "linux")]
use teseladb_embed::encoder::job::{EmbedRequest, Embedding};
#[cfg(target_os = "linux")]
use teseladb_embed::tokenizer::stream::Scratch;
#[cfg(target_os = "linux")]
use teseladb_infer::exec::{Budget, NoDeadline, NotCancelled};
#[cfg(target_os = "linux")]
use teseladb_rel_core::{SqlError, states};
#[cfg(target_os = "linux")]
use teseladb_server::embed_infer::{self, InferAsk, InferError};
#[cfg(target_os = "linux")]
use teseladb_server::embed_prepare::{self, ModelBytes};
#[cfg(target_os = "linux")]
use teseladb_server::error::EMBEDDING_INFERENCE_UNAVAILABLE;
#[cfg(target_os = "linux")]
use teseladb_server::inference_pool::{
    InferJob, InferencePool, JobFailure, PoolOpts, QueueKind, Refused, Submission, check_cpu_list,
    refusal, set_node_pool,
};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node_versions::inference;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};
#[cfg(target_os = "linux")]
use teseladb_server::statement_watch::Watch;

#[cfg(target_os = "linux")]
use admin::{Admin, SETTLE, settle};
#[cfg(target_os = "linux")]
use rel_client::Client;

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
            (
                "the_threads_embed_the_texts_and_a_full_queue_or_a_late_job_is_answered",
                the_threads_embed_the_texts_and_a_full_queue_or_a_late_job_is_answered,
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
/// The memory of the threads of the in-process pools.
#[cfg(target_os = "linux")]
const POOL_MEMORY: u64 = 64 << 20;

/// A node with one core and `threads` inference threads, tagged `workload=inference` when it has any.
#[cfg(target_os = "linux")]
fn config(a: &NodeArgs, threads: u32) -> NodeConfig {
    let mut i = inference(&[], MEMORY);
    i.inference_threads = threads;
    let tag = (threads > 0).then(|| ("workload".to_owned(), "inference".to_owned()));
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        inference: i,
        inference_pool: PoolOpts { threads: threads as usize, ..PoolOpts::default() },
        tags: tag.into_iter().collect(),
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

/// A table with a search index of the model of level 2 takes rows only while some node has inference threads.
#[cfg(target_os = "linux")]
fn without_inference_threads_on_every_node_level_two_is_unavailable() {
    let one = start_self("none", &[], None, &[]);
    assert!(one.wait_ready(common::READY));
    let two = start_self("none", &[one.peer_addr().to_string()], None, &[]);
    assert!(two.wait_ready(common::READY));
    Admin::of(one.admin_addr()).load(MODEL, &graph_model::graph_file(MODEL));
    let mut c = Client::new(one.rel_addrs()[0]);
    c.values("create extension tesela_search");
    c.values("create table c (id int primary key, t text)");
    c.values(&format!("create index on c using tesela_search (t) with (model = '{MODEL}')"));
    let insert = "insert into c values (1, 'gato negro')";
    let embed = format!("select cardinality(tesela_embed('{MODEL}', 'gato negro'))");
    for text in [insert, embed.as_str()] {
        assert_eq!(c.failure(text), "57P03", "{text}");
    }
    assert_eq!(c.values("select count(*) from c"), ["0"], "a row without its vector is not kept");
    // One node with inference threads that embeds for the others is enough.
    let three = start_self("two", &[one.peer_addr().to_string()], None, &[]);
    assert!(three.wait_ready(common::READY));
    settle("a row of level 2 with a node of threads", || {
        let answer = c.query(insert);
        let state = rel_client::state(&answer);
        assert!(matches!(state.as_deref(), None | Some("57P03")), "{answer:?}");
        state.is_none()
    });
    assert_eq!(c.values(&embed), [graph_model::WIDTH.to_string()]);
    three.stop();
    two.stop();
    one.stop();
}

/// What a job of `queue` asks for `MODEL`'s file `sha256`, waiting `wait` at most.
#[cfg(target_os = "linux")]
fn ask(queue: QueueKind, sha256: [u8; 32], wait: Duration) -> InferAsk<'static> {
    InferAsk {
        queue,
        tenant: 1,
        model: MODEL,
        sha256,
        role: Role::Document,
        dimensions: None,
        deadline: Instant::now() + wait,
        watch: None,
    }
}

#[cfg(target_os = "linux")]
fn the_threads_embed_the_texts_and_a_full_queue_or_a_late_job_is_answered() {
    let file = graph_model::graph_file(MODEL);
    let sha: [u8; 32] = file[file.len() - 32..].try_into().unwrap();
    let cpu = teseladb_infer_ops::cpu::detected_cpu();
    let _prepared = embed_prepare::prepare(ModelBytes::Heap(file), cpu).expect("prepared");
    // Without threads the node cannot embed a model of level 2.
    set_node_pool(None);
    let none = embed_infer::embed(&ask(QueueKind::Query, sha, SETTLE), vec!["gato".into()]);
    let Err(InferError::Unavailable(e)) = none else { panic!("no threads: {none:?}") };
    assert_eq!(e.code, EMBEDDING_INFERENCE_UNAVAILABLE, "{e:?}");

    let opts = PoolOpts { threads: 1, queue_jobs: 1, ..PoolOpts::default() };
    let pool = InferencePool::start(&opts, None).expect("threads");
    set_node_pool(Some(Arc::clone(&pool)));
    let texts = vec!["gato negro".to_owned(), graph_model::BROKEN_WORD.to_owned(), "perro".into()];
    let out = embed_infer::embed(&ask(QueueKind::Indexing, sha, SETTLE), texts).expect("embedded");
    assert_eq!(out.len(), 3);
    for i in [0, 2] {
        let Ok(Embedding::Dense(v)) = &out[i].result else { panic!("text {i}: {:?}", out[i]) };
        assert_eq!(v.len(), graph_model::WIDTH as usize);
        assert!(v.iter().all(|x| x.is_finite()));
    }
    assert!(out[1].result.is_err(), "the encoder fails with the broken word: {:?}", out[1]);
    assert_eq!(pool.jobs(MODEL, QueueKind::Indexing), 1, "one job on the threads");

    // The thread busy and each queue full.
    let (started, on) = mpsc::channel();
    let (open, gate) = mpsc::channel::<()>();
    let gate = Arc::new(Mutex::new(gate));
    let held = move |queue| {
        let (started, gate) = (started.clone(), Arc::clone(&gate));
        Submission {
            queue,
            tenant: 1,
            model: MODEL.to_owned(),
            job: Box::new(move |_| {
                let _ = started.send(());
                let _ = gate.lock().unwrap().recv();
                Ok(())
            }),
        }
    };
    assert!(pool.submit(held(QueueKind::Indexing)).is_ok());
    on.recv_timeout(SETTLE).expect("the thread is busy");
    // The queue of queries has room: a job no thread takes before its deadline is answered at the deadline.
    let began = Instant::now();
    let late = embed_infer::embed(
        &ask(QueueKind::Query, sha, Duration::from_millis(200)),
        vec!["gato".into()],
    );
    let Err(InferError::Unavailable(e)) = late else { panic!("past its deadline: {late:?}") };
    assert_eq!(e.code, EMBEDDING_INFERENCE_UNAVAILABLE, "{e:?}");
    assert!(began.elapsed() < Duration::from_secs(5), "answered at its deadline");
    assert!(pool.submit(held(QueueKind::Indexing)).is_ok(), "the queue of indexing full");
    let full = embed_infer::embed(&ask(QueueKind::Indexing, sha, SETTLE), vec!["gato".into()]);
    assert_eq!(full, Err(InferError::QueueFull), "the texts stay pending");
    // The late job still holds the only place of the queue of queries: a query past the bound is answered at once.
    assert_eq!(pool.queue_depth(QueueKind::Query), 1, "the queue of queries full");
    let refused = embed_infer::embed(&ask(QueueKind::Query, sha, SETTLE), vec!["gato".into()]);
    let Err(InferError::Unavailable(e)) = refused else { panic!("queries full: {refused:?}") };
    assert_eq!(e.code, EMBEDDING_INFERENCE_UNAVAILABLE, "{e:?}");
    for _ in 0..2 {
        let _ = open.send(());
    }
    on.recv_timeout(SETTLE).expect("the job held in the queue of indexing ran");
    // The late job, abandoned, stops before it runs the model and wakes nobody.
    let quiet = || {
        let end = Instant::now() + SETTLE;
        while pool.queue_depth(QueueKind::Query) > 0 || pool.busy_threads() > 0 {
            assert!(Instant::now() < end, "the threads did not go quiet");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    quiet();
    assert_eq!(pool.failed(MODEL, teseladb_server::inference_pool::JobFailure::Budget), 1);
    // A statement that is cancelled while its job waits stops waiting, and so does the job.
    assert!(pool.submit(held(QueueKind::Indexing)).is_ok());
    on.recv_timeout(SETTLE).expect("the thread is busy");
    let looks = Cell::new(0);
    let watch = Watch::new(move || {
        looks.set(looks.get() + 1);
        if looks.get() < 3 { Ok(()) } else { Err(SqlError::new(states::QUERY_CANCELED, "stop")) }
    });
    let ask = InferAsk { watch: Some(&watch), ..ask(QueueKind::Query, sha, SETTLE) };
    assert_eq!(embed_infer::embed(&ask, vec!["gato".into()]), Err(InferError::Ended));
    assert_eq!(watch.take_error().map(|e| e.code), Some(states::QUERY_CANCELED));
    let _ = open.send(());
    quiet();
    assert_eq!(pool.failed(MODEL, teseladb_server::inference_pool::JobFailure::Budget), 2);
    set_node_pool(None);
}

//! The node's queue of SQL statements (025 T066, FR-038): `sqlMaxConcurrentStatements` statements at a time, the
//! others waiting in their order of arrival from any shard, and `maxTimeMS` running while a statement waits.
//!
//! One engine per process (D4): a program with its own `main` that runs the cases one after another in an engine of
//! two shards.

#[cfg(target_os = "linux")]
mod cases {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use teseladb::engine::core::reactor::internal_misc::run_in_background;
    use teseladb::engine::core::thread::async_ as in_thread;
    use teseladb_io::engine::{EngineConfig, NodeEngine, answer, wait};
    use teseladb_server::sql::{admission, metrics};
    use teseladb_sqlexec::error::{MAX_TIME_MS_EXPIRED, code_of};
    use teseladb_wire::commands::server_params::SqlParams;

    /// How long a case may wait for an answer before it is taken for stuck.
    const LIMIT: Duration = Duration::from_secs(30);

    type Case = fn();

    pub fn run() {
        let engine = NodeEngine::start(&EngineConfig { shards: 2, ..EngineConfig::default() })
            .expect("an engine");
        let cases: &[(&str, Case)] = &[
            ("the_places_default_to_one_for_each_core", default_places),
            ("statements_run_up_to_the_limit_and_the_others_wait_in_their_order", in_order),
            ("the_wait_in_the_queue_counts_for_max_time_ms", wait_counts),
        ];
        for (name, case) in cases {
            let at = Instant::now();
            case();
            println!("test {name} ... ok ({:?})", at.elapsed());
        }
        engine.stop();
        println!("test result: ok. {} passed", cases.len());
    }

    fn within<T>(rx: &mpsc::Receiver<T>, what: &str) -> T {
        rx.recv_timeout(LIMIT).unwrap_or_else(|e| {
            eprintln!("FAILED: {what} did not answer within {LIMIT:?} ({e})");
            std::process::exit(1);
        })
    }

    fn on_shard(shard: u32, f: impl FnOnce() + Send + 'static) {
        assert!(
            wait::post(shard, Box::new(move || run_in_background(in_thread(f)))),
            "the engine runs"
        );
    }

    /// A statement on `shard` that takes a place among `limit` and holds it until it is told to let it go: it reports
    /// `label` once it has its place.
    fn hold(
        shard: u32,
        label: &'static str,
        limit: usize,
        got: mpsc::SyncSender<&'static str>,
    ) -> answer::Sender<()> {
        // The channel is made on the shard, so its receiver parks the engine thread instead of blocking the shard.
        let (handed, release) = mpsc::sync_channel(1);
        on_shard(shard, move || {
            let (tx, released) = answer::channel::<()>();
            let _ = handed.send(tx);
            let permit = admission::acquire(limit, None).expect("a place");
            let _ = got.send(label);
            let _ = released.recv();
            drop(permit);
        });
        within(&release, "the statement's release")
    }

    /// Waits until the queue holds `running` and `waiting` statements.
    fn until_queue(running: usize, waiting: usize) {
        let at = Instant::now();
        loop {
            let (tx, rx) = mpsc::sync_channel(1);
            on_shard(1, move || {
                let _ = tx.send(admission::state().expect("the queue"));
            });
            if within(&rx, "the queue") == (running, waiting) {
                return;
            }
            assert!(
                at.elapsed() < LIMIT,
                "the queue did not reach {running} running and {waiting} waiting"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn default_places() {
        let (tx, rx) = mpsc::sync_channel(1);
        on_shard(0, move || {
            let _ = tx.send(admission::limit_of(&SqlParams::default()));
        });
        assert_eq!(within(&rx, "the limit"), 2, "one for each of the two shards");
        let given = SqlParams { max_concurrent_statements: 5, ..SqlParams::default() };
        let (tx, rx) = mpsc::sync_channel(1);
        on_shard(0, move || {
            let _ = tx.send(admission::limit_of(&given));
        });
        assert_eq!(within(&rx, "the limit"), 5);
    }

    fn in_order() {
        let (got, order) = mpsc::sync_channel(8);
        let a = hold(0, "a", 2, got.clone());
        let b = hold(1, "b", 2, got.clone());
        let first: Vec<_> = (0..2).map(|_| within(&order, "a place")).collect();
        assert!(first.contains(&"a") && first.contains(&"b"));
        until_queue(2, 0);
        let c = hold(1, "c", 2, got.clone());
        until_queue(2, 1);
        assert_eq!(metrics::queued(), 1, "one statement in the queue");
        let d = hold(0, "d", 2, got.clone());
        until_queue(2, 2);
        assert!(order.try_recv().is_err(), "nobody past the limit runs");
        let _ = a.send(());
        assert_eq!(within(&order, "a place"), "c", "the first to arrive goes first");
        let _ = b.send(());
        assert_eq!(within(&order, "a place"), "d");
        let _ = c.send(());
        let _ = d.send(());
        until_queue(0, 0);
        assert_eq!((metrics::running(), metrics::queued()), (0, 0));
    }

    fn wait_counts() {
        let (got, order) = mpsc::sync_channel(4);
        let holder = hold(0, "holder", 1, got);
        assert_eq!(within(&order, "a place"), "holder");
        let (tx, rx) = mpsc::sync_channel(1);
        on_shard(1, move || {
            let at = Instant::now();
            let r = admission::acquire(1, Some(at + Duration::from_millis(20)));
            let _ = tx.send((r.map(drop).map_err(|e| code_of(&e)), at.elapsed()));
        });
        let (r, waited) = within(&rx, "the statement that waits");
        assert_eq!(r, Err(Some(MAX_TIME_MS_EXPIRED)));
        assert!(waited >= Duration::from_millis(20), "it waited its time: {waited:?}");
        until_queue(1, 0);
        let _ = holder.send(());
        until_queue(0, 0);
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    cases::run();
}

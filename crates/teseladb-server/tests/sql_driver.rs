//! How a shard drives a statement of the native SQL (025 T064, FR-028, FR-083): a node without SQL has no scheduling
//! group of it until its first statement, an operator gives the core back between two steps, the planning of a
//! statement between two rules, a kill and a deadline end a statement between two steps, and a step longer than its
//! budget counts in the metric of the steps over budget.
//!
//! One engine per process (D4): a program with its own `main` that runs the cases one after another in an engine of
//! two shards, then starts a second engine to see that the group went with the first.

#[cfg(target_os = "linux")]
mod cases {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use teseladb::engine::core::reactor::internal_misc::run_in_background;
    use teseladb::engine::core::scheduling::{current_scheduling_group, default_scheduling_group};
    use teseladb::engine::core::thread::{Thread, async_ as in_thread};
    use teseladb_columns::array::{Int64Array, RecordBatch};
    use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
    use teseladb_io::engine::{EngineConfig, NodeEngine, wait};
    use teseladb_server::sql::driver::{self, Control, StepOptions};
    use teseladb_server::sql::{group, metrics};
    use teseladb_sql::catalog::{StatementCatalog, TableName};
    use teseladb_sql::session::{Answer, Session};
    use teseladb_sql::vars::Vars;
    use teseladb_sqlexec::budget::Budget;
    use teseladb_sqlexec::driver::Node;
    use teseladb_sqlexec::error::{INTERRUPTED, MAX_TIME_MS_EXPIRED, code_of};
    use teseladb_sqlexec::operator::{Batch, Inputs, Operator, StatementEnv, Step};
    use teseladb_sqlexec::source::BatchSource;
    use teseladb_wire::commands::server_params::SqlParams;

    /// How long a case may take before it is taken for stuck.
    const LIMIT: Duration = Duration::from_secs(30);
    /// The shares the cases make the group with.
    const SHARES: f32 = 100.0;

    type Case = fn();

    pub fn run() {
        let engine = start();
        let cases: &[(&str, Case)] = &[
            ("a_node_without_sql_has_no_group_until_its_first_statement_makes_it", first_statement),
            ("an_operator_gives_the_core_back_between_its_steps", operator_yields),
            (
                "the_planning_of_a_large_statement_gives_the_core_back_between_rules",
                planning_yields,
            ),
            ("a_kill_and_a_deadline_end_a_statement_between_two_steps", kill_and_deadline),
            ("a_step_longer_than_its_budget_counts_over_budget", over_budget),
            ("set_parameter_sql_shares_reaches_the_group_already_made", shares_change),
        ];
        for (name, case) in cases {
            let at = Instant::now();
            case();
            println!("test {name} ... ok ({:?})", at.elapsed());
        }
        engine.stop();
        let at = Instant::now();
        let engine = start();
        group_goes_with_its_engine();
        engine.stop();
        println!("test the_group_goes_with_its_engine ... ok ({:?})", at.elapsed());
        println!("test result: ok. {} passed", cases.len() + 1);
    }

    fn start() -> NodeEngine {
        NodeEngine::start(&EngineConfig { shards: 2, ..EngineConfig::default() })
            .expect("an engine")
    }

    /// Runs `f` in an engine thread of `shard` and gives its result to the test's thread.
    fn on_shard<T: Send + 'static>(shard: u32, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::sync_channel(1);
        assert!(
            wait::post(
                shard,
                Box::new(move || {
                    run_in_background(in_thread(move || {
                        assert!(wait::in_engine_thread());
                        drop(tx.send(f()));
                    }));
                })
            ),
            "the engine runs"
        );
        match rx.recv_timeout(LIMIT) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("FAILED: shard {shard} did not answer within {LIMIT:?} ({e})");
                std::process::exit(1);
            }
        }
    }

    thread_local! {
        /// The steps of a [`Spin`] that ran outside an engine thread on this shard: an operator may wait for an
        /// answer of a core (a scan of a range), which only an engine thread may do.
        static STEPS_OUTSIDE_A_THREAD: Cell<u32> = const { Cell::new(0) };
    }

    /// An operator that works `spin` in each of `steps` steps, then gives one batch of one row and ends.
    #[derive(Debug)]
    struct Spin {
        steps: u32,
        spin: Duration,
        gave: bool,
    }

    impl Spin {
        fn node(steps: u32, spin: Duration) -> Node {
            Node::leaf(Box::new(Spin { steps, spin, gave: false }))
        }
    }

    fn schema() -> SchemaRef {
        Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]))
    }

    fn one_row() -> Batch {
        RecordBatch::try_new(schema(), vec![Rc::new(Int64Array::from(vec![1_i64]))])
            .expect("a batch")
    }

    impl Operator for Spin {
        fn step(&mut self, budget: &mut Budget, _: &mut Inputs, _: &StatementEnv) -> Step {
            if !wait::in_engine_thread() {
                STEPS_OUTSIDE_A_THREAD.set(STEPS_OUTSIDE_A_THREAD.get() + 1);
            }
            if self.steps > 0 {
                self.steps -= 1;
                let until = Instant::now() + self.spin;
                while Instant::now() < until {
                    std::hint::spin_loop();
                }
                budget.charge(1, 0);
                return Step::Yield;
            }
            if self.gave {
                return Step::Done;
            }
            self.gave = true;
            Step::Output(one_row())
        }

        fn schema(&self) -> SchemaRef {
            schema()
        }

        fn inputs(&self) -> usize {
            0
        }

        fn name(&self) -> &'static str {
            "spin"
        }
    }

    fn env() -> Rc<StatementEnv> {
        Rc::new(driver::statement_env(1_700_000_000_000_000, 7, &SqlParams::default()))
    }

    fn options() -> StepOptions {
        StepOptions::of(&SqlParams::default())
    }

    /// Drives `root` in the SQL's group of the calling shard and gives its rows or its error's code.
    fn statement(
        root: impl FnOnce() -> Node + 'static,
        control: Control,
        options: StepOptions,
    ) -> Result<usize, Option<i32>> {
        driver::in_sql_group(SHARES, move || {
            assert_eq!(
                group::known(),
                Some(current_scheduling_group()),
                "it runs in the SQL's group"
            );
            driver::drive_here(root(), env(), control, options)
        })
        .get()
        .expect("the statement's thread")
        .map(|batches| batches.iter().map(RecordBatch::num_rows).sum())
        .map_err(|e| code_of(&e))
    }

    fn first_statement() {
        for shard in 0..2 {
            let (known, made, yields) = on_shard(shard, || {
                (group::known(), group::made().get().expect("asked"), driver::yield_points())
            });
            assert_eq!(known, None, "shard {shard} knows no SQL group");
            assert!(!made, "no statement made the group");
            assert_eq!(yields, 0, "nothing was planned");
        }
        assert_eq!((metrics::running(), metrics::queued()), (0, 0));
        let rows = on_shard(1, || {
            statement(|| Spin::node(1, Duration::ZERO), Control::new(None), options())
        });
        assert_eq!(rows, Ok(1));
        let (name, other) = on_shard(1, || {
            let g = group::known().expect("the shard knows the group now");
            (g.name().to_string(), g != default_scheduling_group())
        });
        assert_eq!(name.trim(), group::GROUP_NAME);
        assert!(other, "a group of its own");
        assert!(on_shard(0, || group::made().get().expect("asked")), "made for the whole engine");
    }

    /// The times a thread of the default group ran while `f` ran on the same shard.
    fn others_ran_during(f: impl FnOnce() + 'static) -> u64 {
        let ticks = Rc::new(Cell::new(0_u64));
        let stop = Rc::new(Cell::new(false));
        let (t, s) = (Rc::clone(&ticks), Rc::clone(&stop));
        run_in_background(in_thread(move || {
            while !s.get() {
                t.set(t.get() + 1);
                Thread::yield_();
            }
        }));
        Thread::yield_();
        let before = ticks.get();
        f();
        let during = ticks.get() - before;
        stop.set(true);
        during
    }

    fn operator_yields() {
        let (rows, during, outside) = on_shard(0, || {
            STEPS_OUTSIDE_A_THREAD.set(0);
            let rows = Rc::new(Cell::new(None));
            let out = Rc::clone(&rows);
            let during = others_ran_during(move || {
                out.set(Some(statement(
                    || Spin::node(40, Duration::from_millis(1)),
                    Control::new(None),
                    options(),
                )));
            });
            (rows.get(), during, STEPS_OUTSIDE_A_THREAD.get())
        });
        assert_eq!(rows, Some(Ok(1)));
        assert!(
            during >= 10,
            "the shard ran its other work between the steps: {during} times in 40 ms"
        );
        // After the shard gave the core back, the next step still runs in the statement's engine thread: an operator
        // that waits there for a core's answer (a table's scan) would otherwise abort the engine.
        assert_eq!(outside, 0, "steps that ran outside an engine thread");
    }

    /// A statement with many joins, filters and aggregates: many rules have work on it.
    fn large_statement() -> String {
        let mut sql = String::from("SELECT t0.k, count(*), sum(t0.v) FROM t t0");
        for i in 1..12 {
            sql.push_str(&format!(" JOIN t t{i} ON t{i}.k = t{}.k AND t{i}.v > {i}", i - 1));
        }
        sql.push_str(" WHERE t0.v + 1 > 2 AND (t0.k = 'a' OR t0.k = 'b') GROUP BY t0.k ORDER BY 2 DESC LIMIT 5");
        sql
    }

    fn planning_yields() {
        let (points, during) = on_shard(0, || {
            let before = driver::yield_points();
            let during = others_ran_during(|| {
                driver::in_sql_group(SHARES, || {
                    let table = Schema::new(vec![
                        Field::new("k", DataType::Utf8, true),
                        Field::new("v", DataType::Int64, true),
                    ]);
                    let catalog =
                        StatementCatalog::new("db").with_table(TableName::new("db", "t"), &table);
                    let mut session = Session::new(Vars::new(Vec::new()).expect("vars"));
                    let statements = session.analyse(&large_statement()).expect("analysed");
                    let Answer::Plan(plan) =
                        session.run(&statements[0], &catalog, &[]).expect("planned")
                    else {
                        panic!("a query gives a plan");
                    };
                    driver::optimize(plan, catalog.config(), 0).expect("optimized");
                })
                .get()
                .expect("the planning's thread");
            });
            (driver::yield_points() - before, during)
        });
        assert!(points >= 30, "a point after each rule: {points}");
        // A thread that may yield lets the default group run once the engine asks; the planning of one statement is
        // short, so only the points are certain, not that the engine asked.
        println!("    the shard ran other work {during} times during the planning");
    }

    fn kill_and_deadline() {
        let killed = on_shard(0, || {
            let control = Control::new(None);
            let killer = control.killer();
            run_in_background(in_thread(move || {
                wait::sleep(Duration::from_millis(5));
                killer.store(true, Ordering::Release);
            }));
            let at = Instant::now();
            let r =
                statement(|| Spin::node(100_000, Duration::from_micros(50)), control, options());
            (r, at.elapsed())
        });
        assert_eq!(killed.0, Err(Some(INTERRUPTED)));
        assert!(killed.1 < Duration::from_secs(2), "it ended at its next step: {:?}", killed.1);
        let expired = on_shard(1, || {
            let at = Instant::now();
            let control = Control::new(Some(at + Duration::from_millis(5)));
            let r =
                statement(|| Spin::node(100_000, Duration::from_micros(50)), control, options());
            (r, at.elapsed())
        });
        assert_eq!(expired.0, Err(Some(MAX_TIME_MS_EXPIRED)));
        assert!(expired.1 < Duration::from_secs(2), "it ended at its next step: {:?}", expired.1);
    }

    fn over_budget() {
        let (long, short) = on_shard(0, || {
            let before = metrics::shard_steps();
            let options = StepOptions { budget: Duration::from_micros(200) };
            let r =
                statement(|| Spin::node(3, Duration::from_millis(2)), Control::new(None), options);
            assert_eq!(r, Ok(1));
            let after_long = metrics::shard_steps();
            let source = || Node::leaf(Box::new(BatchSource::new(schema(), vec![one_row(); 4])));
            let generous = StepOptions { budget: Duration::from_secs(1) };
            assert_eq!(statement(source, Control::new(None), generous), Ok(4));
            let after_short = metrics::shard_steps();
            (
                (
                    after_long.over_budget.get("spin").copied().unwrap_or(0)
                        - before.over_budget.get("spin").copied().unwrap_or(0),
                    after_long.steps - before.steps,
                ),
                after_short.over_budget_total() - after_long.over_budget_total(),
            )
        });
        assert_eq!(long.0, 3, "the three long steps of spin");
        assert!(long.1 >= 5, "every step counted: {}", long.1);
        assert_eq!(short, 0, "steps within their budget");
    }

    /// FR-028, FR-084: `setParameter sqlShares` gives the group a statement already made the new share on every shard
    /// that knows it.
    fn shares_change() {
        let known = || {
            let _ = group::get_or_create(SHARES).get().expect("the group");
            group::shares()
        };
        assert_eq!(on_shard(0, known), Some(SHARES), "made with the share of its first statement");
        on_shard(0, || driver::apply_shares(&SqlParams { shares: 250, ..SqlParams::default() }));
        let end = Instant::now() + LIMIT;
        for shard in 0..2 {
            loop {
                let now = on_shard(shard, known);
                if now == Some(250.0) {
                    break;
                }
                assert!(Instant::now() < end, "shard {shard} kept {now:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        // Back to the share the other cases were made with.
        on_shard(0, || driver::apply_shares(&SqlParams { shares: 100, ..SqlParams::default() }));
    }

    fn group_goes_with_its_engine() {
        let (known, made) = on_shard(0, || (group::known(), group::made().get().expect("asked")));
        assert_eq!(known, None);
        assert!(!made, "a new engine has no SQL group until its first statement");
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    cases::run();
}

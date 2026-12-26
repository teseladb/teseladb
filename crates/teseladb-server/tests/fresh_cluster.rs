//! Changes of the catalog in the first seconds of a cluster (009 FR-006, 006 FR-027): a three-node
//! cluster that has just started takes tables, indexes and rules well inside a statement's
//! deadline, also with the machine busy, and each node reports the ranges of a table whole instead
//! of the part it has filled.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/ranges.rs"]
mod ranges;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
fn main() {
    cases::main();
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod cases {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use teseladb_server::admin_http::{Method, request};
    use teseladb_server::cli::DevOpts;
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};

    use crate::common::{READY, config, local, until};
    use crate::procs;
    use crate::ranges::{self, admin, relocate};
    use crate::rel_client::{Client, Rows};

    pub fn main() {
        procs::main(
            &[
                (
                    "a_dev_cluster_takes_catalog_changes_at_once",
                    a_dev_cluster_takes_catalog_changes_at_once,
                ),
                (
                    "a_dev_cluster_on_a_busy_machine_takes_catalog_changes_at_once",
                    a_dev_cluster_on_a_busy_machine_takes_catalog_changes_at_once,
                ),
                (
                    "a_cluster_whose_nodes_just_joined_takes_catalog_changes_at_once",
                    a_cluster_whose_nodes_just_joined_takes_catalog_changes_at_once,
                ),
                (
                    "a_rule_set_on_one_node_holds_for_the_next_write_on_another",
                    a_rule_set_on_one_node_holds_for_the_next_write_on_another,
                ),
                (
                    "writes_answer_at_once_while_their_ranges_change_cores_on_every_node",
                    writes_answer_at_once_while_their_ranges_change_cores_on_every_node,
                ),
                (
                    "statements_keep_their_writes_while_their_ranges_are_cut_merged_and_moved",
                    statements_keep_their_writes_while_their_ranges_are_cut_merged_and_moved,
                ),
                (
                    "the_pieces_of_a_file_deleted_right_after_they_were_written_are_gone",
                    the_pieces_of_a_file_deleted_right_after_they_were_written_are_gone,
                ),
                (
                    "a_table_made_or_dropped_on_one_node_is_so_for_the_next_statement_on_another",
                    a_table_made_or_dropped_on_one_node_is_so_for_the_next_statement_on_another,
                ),
                (
                    "a_drop_answers_at_once_while_the_ranges_of_its_table_are_cut_and_moved",
                    a_drop_answers_at_once_while_the_ranges_of_its_table_are_cut_and_moved,
                ),
                (
                    "the_first_statements_on_a_new_table_answer_at_once",
                    the_first_statements_on_a_new_table_answer_at_once,
                ),
                (
                    "a_merge_keeps_the_statements_on_its_ranges_waiting_for_little",
                    a_merge_keeps_the_statements_on_its_ranges_waiting_for_little,
                ),
                (
                    "a_statement_reads_the_ranges_other_nodes_lead_in_a_few_requests",
                    a_statement_reads_the_ranges_other_nodes_lead_in_a_few_requests,
                ),
            ],
            &[("node", recipe)],
        );
    }

    fn recipe(of: &NodeArgs) -> NodeConfig {
        NodeConfig { admin_listen: Some(local()), ..config(of.join.clone()) }
    }

    /// Well inside the 30 s a statement waits for the cluster: a change waits for Group 0 and the
    /// locks, not for that deadline.
    const PROMPT: Duration = Duration::from_secs(10);

    /// Threads that keep every processor busy until dropped.
    struct Load {
        stop: Arc<AtomicBool>,
        threads: Vec<JoinHandle<()>>,
    }

    impl Load {
        fn start() -> Load {
            let stop = Arc::new(AtomicBool::new(false));
            let n = std::thread::available_parallelism().map_or(4, |n| n.get()) * 2;
            let threads = (0..n)
                .map(|_| {
                    let stop = stop.clone();
                    std::thread::spawn(move || {
                        let mut x = 1u64;
                        while !stop.load(Ordering::Relaxed) {
                            x = std::hint::black_box(x.wrapping_mul(6_364_136_223_846_793_005) | 1);
                        }
                    })
                })
                .collect();
            Load { stop, threads }
        }
    }

    impl Drop for Load {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            for t in self.threads.drain(..) {
                let _ = t.join();
            }
        }
    }

    /// The cluster that `teseladb dev` starts: the first node is ready and the others may still be joining.
    fn dev(cores: u16) -> Vec<NodeProc> {
        let opts = DevOpts { nodes: 3, cores, port: 0 };
        teseladb_server::dev::start(Path::new(env!("CARGO_BIN_EXE_teseladb")), &opts, None).unwrap()
    }

    /// Stops the nodes one after another: the last ones without a majority.
    fn stop_all(nodes: Vec<NodeProc>) {
        let ended = nodes.into_iter().map(NodeProc::stop).enumerate();
        let bad: Vec<_> = ended.filter(|(_, status)| !status.success()).collect();
        assert!(bad.is_empty(), "nodes that did not stop in order: {bad:?}");
    }

    fn admin_of(n: &NodeProc) -> String {
        n.admin_addr().expect("an administration port").to_string()
    }

    /// The rows of a statement, which has to go well within [`PROMPT`].
    fn prompt(c: &mut Client, text: &str) -> Vec<Vec<String>> {
        let t = Instant::now();
        let rows = c.attempt(text);
        let took = t.elapsed();
        let rows = rows.unwrap_or_else(|e| panic!("{text}: {e} after {took:?}"));
        assert!(took < PROMPT, "{text} took {took:?}");
        rows
    }

    /// The ranges of a table just made as each node reports them right away: the whole of it, from
    /// before its first row to after its last one, never a part.
    fn routes_on_every_node(nodes: &[NodeProc]) {
        for (k, n) in nodes.iter().enumerate() {
            let mut c = Client::of(n);
            let table = format!("s{k}");
            prompt(&mut c, &format!("create table {table} (a int primary key)"));
            let bounds = ranges::bounds_of_table(&admin_of(n), &table).unwrap();
            assert_eq!(bounds, [[None, None]], "node {k}");
            prompt(&mut c, &format!("drop table {table}"));
        }
    }

    /// The changes of a table of its own on each node, right away.
    fn changes_on_every_node(nodes: &[NodeProc]) {
        for (k, n) in nodes.iter().enumerate() {
            let mut c = Client::of(n);
            for text in [
                format!("drop table if exists c{k}"),
                format!("create table c{k} (a int primary key, v int, w int)"),
                format!("create index c{k}_w on c{k} (w)"),
                format!("insert into c{k} select i, i * 10, i from generate_series(0, 4) i"),
                format!("create index c{k}_v on c{k} (v)"),
                format!("alter table c{k} add constraint positive check (v >= 0)"),
                format!("drop index c{k}_w"),
            ] {
                prompt(&mut c, &text);
            }
            let indexes = format!(
                "select indexname from pg_indexes where tablename = 'c{k}' order by indexname"
            );
            let names = [[format!("c{k}_pkey")], [format!("c{k}_v")]];
            assert_eq!(prompt(&mut c, &indexes), names);
            prompt(&mut c, &format!("drop table c{k}"));
        }
    }

    /// As `teseladb dev` and the benchmarks start a cluster: the founder ready, the other two still
    /// joining.
    fn dev_cluster(loaded: bool) {
        let load = loaded.then(Load::start);
        let nodes = dev(1);
        routes_on_every_node(&nodes);
        changes_on_every_node(&nodes);
        drop(load);
        stop_all(nodes);
    }

    fn a_dev_cluster_takes_catalog_changes_at_once() {
        dev_cluster(false);
    }

    fn a_dev_cluster_on_a_busy_machine_takes_catalog_changes_at_once() {
        dev_cluster(true);
    }

    fn a_cluster_whose_nodes_just_joined_takes_catalog_changes_at_once() {
        let _load = Load::start();
        let first = start_self("node", &[], None, &[]);
        assert!(first.wait_ready(READY));
        let seed = vec![first.peer_addr().to_string()];
        let mut nodes = vec![first];
        for _ in 0..2 {
            let n = start_self("node", &seed, None, &[]);
            until("a node that joined", || n.wait_ready(Duration::from_millis(100)).then_some(()));
            nodes.push(n);
        }
        routes_on_every_node(&nodes);
        changes_on_every_node(&nodes);
        stop_all(nodes);
    }

    /// Sends `signal` (`STOP`, `CONT`) to the process of `node`.
    fn signal(node: &NodeProc, signal: &str) {
        let sent = std::process::Command::new("kill")
            .args([format!("-{signal}"), node.pid().to_string()])
            .status()
            .expect("kill runs");
        assert!(sent.success(), "kill -{signal}");
    }

    /// Runs `change` on one node while the process of another is stopped, and then `next` on that
    /// one, whose copy of the cluster's state is behind when the statement reaches it: what `next`
    /// answers.
    fn behind(
        nodes: &[NodeProc],
        clients: &mut [Client],
        (on, then): (usize, usize),
        change: &str,
        next: &str,
    ) -> Rows {
        signal(&nodes[then], "STOP");
        let t = Instant::now();
        let changed = clients[on].attempt(change);
        let took = t.elapsed();
        if changed.is_ok() {
            clients[then].send(next);
        }
        signal(&nodes[then], "CONT");
        assert!(changed.is_ok(), "{change}: {changed:?} after {took:?}");
        clients[then].rows_to_come()
    }

    /// How many times the rule is set on one node and checked on another.
    const RULE_ROUNDS: usize = 6;

    /// A table made again and given a rule on one node holds both for the next write on any
    /// other (007 FR-001, 006 FR-022): a pool of connections sends the write after the change to
    /// whichever node it picks.
    fn a_rule_set_on_one_node_holds_for_the_next_write_on_another() {
        let nodes = dev(2);
        // Every node a voter with its lease first: changes on each, as a cluster takes them.
        changes_on_every_node(&nodes);
        let mut clients: Vec<Client> = nodes.iter().map(Client::of).collect();
        for round in 0..RULE_ROUNDS {
            let (on, then) = (round % 3, (round + 1) % 3);
            prompt(&mut clients[on], "drop table if exists rules");
            prompt(&mut clients[on], "create table rules (a int primary key, x text)");
            prompt(&mut clients[on], "insert into rules values (1, 'foo')");
            let set = "alter table rules add constraint letters check (x ~ '^[a-z]+$')";
            let update = "update rules set x = '1' where a = 1";
            let answer = behind(&nodes, &mut clients, (on, then), set, update);
            assert!(
                answer.as_ref().is_err_and(|e| e.starts_with("23514")),
                "round {round}: the rule set on node {on} did not hold on node {then}: {answer:?}"
            );
        }
        drop(clients);
        stop_all(nodes);
    }

    /// The ranges of the cluster as `at` gives them: identifier and core.
    fn range_cores(at: &str) -> Vec<(u64, u16)> {
        ranges::all(at).unwrap_or_default().iter().map(|r| (r.id, r.core)).collect()
    }

    /// Asks for every range to change its core; how many moves the cluster took. A range busy with
    /// a cut or a move is left alone.
    fn move_all(at: &str) -> usize {
        range_cores(at).into_iter().filter(|&(id, core)| relocate(at, id, 1 - core).0 == 0).count()
    }

    /// How long a write may take while its range changes cores: well under the 10 to 30 s seen.
    const MOVE_WRITE: Duration = Duration::from_secs(3);

    /// Six writers that go on until they are told: each runs the statements that `text` gives for
    /// it and its next number, and keeps what went wrong. The third value is how many it ran.
    struct Writers {
        stop: Arc<AtomicBool>,
        each: Vec<JoinHandle<(Vec<String>, usize)>>,
    }

    impl Writers {
        fn start(nodes: &[NodeProc], most: Duration, text: fn(usize, usize) -> String) -> Writers {
            let stop = Arc::new(AtomicBool::new(false));
            let each = (0..6)
                .map(|k| {
                    let stop = stop.clone();
                    let mut w = Client::of(&nodes[k % 3]);
                    std::thread::spawn(move || {
                        let (mut wrong, mut ran) = (Vec::new(), 0);
                        while !stop.load(Ordering::Acquire) {
                            let text = text(k, 1_000 + k * 100_000 + ran);
                            let t = Instant::now();
                            let r = w.attempt(&text);
                            let took = t.elapsed();
                            if r.is_err() || took > most {
                                wrong.push(format!("{text}: {r:?} after {took:?}"));
                            }
                            ran += 1;
                        }
                        (wrong, ran)
                    })
                })
                .collect();
            Writers { stop, each }
        }

        /// What went wrong for all, and how many statements each one ran.
        fn end(self) -> (Vec<String>, Vec<usize>) {
            self.stop.store(true, Ordering::Release);
            let (mut wrong, mut ran) = (Vec::new(), Vec::new());
            for w in self.each {
                let (w, r) = w.join().unwrap();
                wrong.extend(w);
                ran.push(r);
            }
            (wrong, ran)
        }
    }

    /// Writes keep answering at once while their ranges change cores on every node of a cluster (007
    /// FR-011): a write proposed on a range's leader right after the range arrived on its new core
    /// went unanswered for 10 to 30 s, while the range cut in 50 ms a moment later.
    fn writes_answer_at_once_while_their_ranges_change_cores_on_every_node() {
        let nodes = dev(2);
        changes_on_every_node(&nodes);
        // With the machine busy the moves take longer, and writes land in them.
        let _load = Load::start();
        let at = admin_of(&nodes[0]);
        let mut c = Client::of(&nodes[0]);
        prompt(&mut c, "create table m (a int primary key, v int)");
        prompt(&mut c, "insert into m select i, i * 10 from generate_series(0, 19) i");
        // Each write has a row and an index entry.
        prompt(&mut c, "create index m_v on m (v)");
        let writers = Writers::start(&nodes, MOVE_WRITE, |_, id| {
            format!("insert into m values ({id}, {})", id * 10)
        });
        let mut moved = 0;
        for round in 0..12 {
            // A table made now moves while it is filled and gets a unique index.
            let table = format!("p{round}");
            prompt(&mut c, &format!("create table {table} (a int primary key, v int)"));
            let fill = |from: i32| {
                let to = from + 29;
                format!("insert into {table} select i, i * 10 from generate_series({from}, {to}) i")
            };
            prompt(&mut c, &fill(0));
            admin(&at, &["range", "split", "--table", &ranges::whole(&table), "--at", "(15)"]);
            moved += move_all(&at);
            prompt(&mut c, &format!("create unique index on {table} (v)"));
            prompt(&mut c, &fill(30));
            // The moves of the round run while the writers write.
            std::thread::sleep(Duration::from_secs(1 + round % 2));
        }
        std::thread::sleep(Duration::from_secs(5));
        let (slow, _) = writers.end();
        assert!(moved > 6, "only {moved} moves taken");
        eprintln!("{moved} moves taken");
        assert!(slow.is_empty(), "{} slow or failed writes: {:?}", slow.len(), slow.first());
        drop(c);
        stop_all(nodes);
    }

    /// The moves and cuts the next test needs the cluster to have taken (more than these), the
    /// rounds of range changes it always runs, and the most it runs while they are not taken yet.
    const MIN_MOVES: usize = 6;
    const MIN_CUTS: usize = 3;
    const MIN_ROUNDS: usize = 16;
    const MAX_ROUNDS: usize = 48;

    /// A statement that writes a row of its writer and changes all those it had.
    fn several(k: usize, id: usize) -> String {
        format!(
            "with one as (insert into bulk values ({id}, {k}, 0)) \
             update bulk set n = n + 1 where w = {k}"
        )
    }

    /// A statement of several writes never fails nor leaves its writes in doubt while its ranges are
    /// cut, merged and change cores (005 FR-036, 007 FR-011). Each write a leader took is followed to
    /// its range's leader as it is now.
    fn statements_keep_their_writes_while_their_ranges_are_cut_merged_and_moved() {
        let nodes = dev(2);
        changes_on_every_node(&nodes);
        let load = Load::start();
        let at = admin_of(&nodes[0]);
        let mut c = Client::of(&nodes[0]);
        prompt(&mut c, "create table bulk (a int primary key, w int, n int)");
        prompt(&mut c, "create index bulk_w on bulk (w)");
        let writers = Writers::start(&nodes, Duration::MAX, several);
        let (mut moved, mut cut) = (0, 0);
        // At least 16 rounds, and more while the cluster has not yet taken the moves and cuts the test
        // needs: a split asked while the range's previous change still settles is refused.
        let enough = |moved: usize, cut: usize| moved > MIN_MOVES && cut > MIN_CUTS;
        let mut round = 0;
        while round < MIN_ROUNDS || (!enough(moved, cut) && round < MAX_ROUNDS) {
            match round % 3 {
                1 => moved += move_all(&at),
                change => {
                    let change = if change == 0 { "split" } else { "merge" };
                    let took = |(id, _): &(u64, u16)| {
                        admin(&at, &["range", change, &id.to_string()]).0 == 0
                    };
                    let taken = range_cores(&at).iter().filter(|r| took(r)).count();
                    cut += if change == "split" { taken } else { 0 };
                }
            }
            std::thread::sleep(Duration::from_millis(700));
            round += 1;
        }
        std::thread::sleep(Duration::from_secs(3));
        let (failed, ran) = writers.end();
        drop(load);
        eprintln!("{} statements, {moved} moves, {cut} cuts", ran.iter().sum::<usize>());
        // How late each node's core ticks ran: a node whose ticks all ran late was not given the CPU.
        for (k, n) in nodes.iter().enumerate() {
            eprintln!("node {k}: {}", ticks_late(n));
        }
        assert!(enough(moved, cut), "only {moved} moves and {cut} cuts taken in {round} rounds");
        assert!(
            failed.is_empty(),
            "{} statements failed: {:?}; {:#?}",
            failed.len(),
            failed.first(),
            why(&nodes)
        );
        // Every statement that answered left what it wrote, once.
        for (k, ran) in ran.into_iter().enumerate() {
            let rows = format!("select count(*), coalesce(sum(n), 0) from bulk where w = {k}");
            // The row of the first statement was changed by all the others, that of the last by none.
            let sum = ran * ran.saturating_sub(1) / 2;
            assert_eq!(c.rows(&rows), [[ran.to_string(), sum.to_string()]], "writer {k}");
        }
        drop(c);
        stop_all(nodes);
    }

    /// The lines of the nodes' logs that say why a write could be in doubt: the barriers that failed, the changes of a
    /// range's leader and the links between live nodes that went down.
    fn why(nodes: &[NodeProc]) -> Vec<String> {
        let told = |l: &&str| {
            l.contains("barrier")
                || l.contains(teseladb_server::leader_log::LEADER_CHANGED)
                || l.contains(teseladb_server::link_log::LINK_DOWN)
        };
        let of = |(k, n): (usize, &NodeProc)| -> Vec<String> {
            n.log_text().lines().filter(told).map(|l| format!("node {k}: {l}")).collect()
        };
        nodes.iter().enumerate().flat_map(of).collect()
    }

    fn metrics(n: &NodeProc) -> String {
        let (status, body) = request(&admin_of(n), Method::Get, "/metrics", b"").unwrap();
        assert_eq!(status, 200);
        String::from_utf8(body).unwrap()
    }

    /// The value of the sample `name`, with its labels, or 0 if the node has not given it yet.
    fn sample(metrics: &str, name: &str) -> f64 {
        let value = |l: &str| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok();
        metrics.lines().find_map(value).unwrap_or(0.0)
    }

    /// The stages of a node that took longer than some seconds since `before` was taken, each with how many times, and
    /// what it wrote in its log since then but for the dials that failed: where the slow statements of a round waited.
    fn waited_since(n: &NodeProc, over: f64, before: &(Stages, usize)) -> Vec<String> {
        let now = long_stages(n, over);
        let more = |(stage, count): (&String, &f64)| {
            let more = count - before.0.get(stage).copied().unwrap_or(0.0);
            (more > 0.0).then(|| format!("{stage}: {more}"))
        };
        let log = n.log_text();
        let told = |l: &&str| !l.contains("\"how\":\"dial\"") && !l.contains("went down");
        let said = log.lines().skip(before.1).filter(told);
        now.iter()
            .filter_map(more)
            .chain(said.take(4).map(|l| l.chars().take(260).collect()))
            .collect()
    }

    /// How many times each stage took longer than some seconds.
    type Stages = std::collections::BTreeMap<String, f64>;

    /// The stages of a node that took longer than some seconds, each with how many times (012 FR-015).
    fn long_stages(n: &NodeProc, over: f64) -> Stages {
        let text = metrics(n);
        // By stage: how many took `over` at most, and how many there were.
        let mut stages: std::collections::BTreeMap<&str, (f64, f64)> = Default::default();
        for line in text.lines() {
            let bucket = line.strip_prefix("teseladb_stage_seconds_bucket{stage=\"");
            let Some((stage, rest)) = bucket.and_then(|l| l.split_once("\",le=\"")) else {
                continue;
            };
            let Some((le, count)) = rest.split_once("\"} ") else { continue };
            let (Ok(le), Ok(count)) = (le.parse::<f64>(), count.trim().parse::<f64>()) else {
                continue;
            };
            let (within, all) = stages.entry(stage).or_default();
            if le <= over {
                *within = count;
            }
            *all = count.max(*all);
        }
        let long = stages.into_iter().filter(|(_, (within, all))| all > within);
        long.map(|(stage, (within, all))| (stage.to_owned(), all - within)).collect()
    }

    /// How many of node `n`'s core ticks ran past their time by more than 128 ms, 512 ms, 1 s and 2 s,
    /// of all of them (`core_tick_late`, 012 FR-015).
    fn ticks_late(n: &NodeProc) -> String {
        let text = metrics(n);
        let bucket = |le: &str| {
            let name =
                format!("teseladb_stage_seconds_bucket{{stage=\"core_tick_late\",le=\"{le}\"}}");
            sample(&text, &name)
        };
        let all = bucket("+Inf");
        let over = ["0.131072", "0.524288", "1.048576", "2.097152"].map(|le| all - bucket(le));
        format!("core ticks late >128 ms, >512 ms, >1 s and >2 s: {over:?} of {all}")
    }

    /// The pieces a file is stored in, and their bytes.
    const PIECES: usize = 49;
    const PIECE_BYTES: usize = 1024;

    /// The pieces of a file deleted by its number right after they were written are gone at once
    /// (007 FR-040, 006), from whichever node they are written, deleted and counted.
    fn the_pieces_of_a_file_deleted_right_after_they_were_written_are_gone() {
        let nodes = dev(2);
        changes_on_every_node(&nodes);
        let mut clients: Vec<Client> = nodes.iter().map(Client::of).collect();
        let mut left = Vec::new();
        for file in 0..12 {
            let on = file % 3;
            // Odd files reuse the table of the file before, dropped first. It is made right before its
            // rows are written on another node.
            let table = format!("pieces{}", file / 2);
            if file % 2 == 1 {
                prompt(&mut clients[(on + 2) % 3], &format!("drop table {table}"));
            }
            let made = &mut clients[(on + 1) % 3];
            prompt(
                made,
                &format!("create table {table} (id int primary key, file int, n int, data bytea)"),
            );
            prompt(made, &format!("create unique index on {table} (file, n)"));
            for n in 0..PIECES {
                let data = format!("decode(repeat('{n:02x}', {PIECE_BYTES}), 'hex')");
                let text = format!("insert into {table} values ({n}, {file}, {n}, {data})");
                prompt(&mut clients[on], &text);
            }
            // An even file's pieces stay: the drop before the next file takes them.
            if file % 2 == 0 {
                continue;
            }
            // The delete goes to the node of the inserts or to another one.
            let by = if file % 4 == 1 { on } else { (on + 1) % 3 };
            let gone = clients[by].attempt(&format!(
                "with gone as (delete from {table} where file = {file} returning n) \
                 select count(*) from gone"
            ));
            let of_file = format!("select count(*) from {table} where file = {file}");
            let of_file = clients[(on + 2) % 3].attempt(&of_file);
            let all = clients[on].attempt(&format!("select n from {table}"));
            let deleted = gone == Ok(vec![vec![PIECES.to_string()]]);
            if !deleted || of_file != Ok(vec![vec!["0".into()]]) || all != Ok(Vec::new()) {
                left.push(format!("file {file}: delete {gone:?}, count {of_file:?}, {all:?}"));
            }
        }
        drop(clients);
        assert!(left.is_empty(), "{} files kept pieces: {left:?}", left.len());
        stop_all(nodes);
    }

    /// How many times a table is dropped, made again and made new on one node and used on another.
    const NAME_ROUNDS: usize = 6;

    /// A table dropped and made again on one node, and one made new there, are so for the next
    /// statement on any other (007 FR-001). A node whose copy of the cluster's state was behind still
    /// wrote into the dropped one, so the row went with it, and did not know one just made.
    fn a_table_made_or_dropped_on_one_node_is_so_for_the_next_statement_on_another() {
        let nodes = dev(2);
        changes_on_every_node(&nodes);
        let mut clients: Vec<Client> = nodes.iter().map(Client::of).collect();
        let mut wrong = Vec::new();
        let xs = "select x from again";
        let made_again = "create table again (a int primary key, x text)";
        prompt(&mut clients[0], made_again);
        for round in 0..NAME_ROUNDS {
            let at = (round % 3, (round + 1) % 3);
            let (on, then) = at;
            prompt(&mut clients[on], &format!("drop table again; {made_again}"));
            prompt(&mut clients[on], "insert into again values (1, 'old')");
            // The other node knows the table and its row before the drop.
            assert_eq!(prompt(&mut clients[then], xs), [["old"]], "round {round}");
            let change = format!("drop table again; {made_again}");
            let insert = "insert into again values (1, 'new')";
            let r = behind(&nodes, &mut clients, at, &change, insert);
            if r.is_err() {
                wrong.push(format!("round {round}: insert on node {then} after the drop: {r:?}"));
            }
            let found = clients[on].attempt(xs);
            if found != Ok(vec![vec!["new".into()]]) {
                wrong.push(format!("round {round}: node {on} found {found:?} after the drop"));
            }
            // A table made new on one node is there for the next statement on another.
            let make = format!("create table made{round} (a int)");
            let look = format!("select count(*) from pg_tables where tablename = 'made{round}'");
            let r = behind(&nodes, &mut clients, at, &make, &look);
            if r != Ok(vec![vec!["1".into()]]) {
                wrong.push(format!("round {round}: node {then} saw {r:?} right after the create"));
            }
        }
        drop(clients);
        assert!(wrong.is_empty(), "{} wrong answers: {wrong:#?}", wrong.len());
        stop_all(nodes);
    }

    /// How many tables the drop test makes and drops while their ranges change.
    const DROP_ROUNDS: usize = 12;

    /// A drop answers well inside a statement's deadline while the ranges of its table are cut and
    /// moved between cores (007 FR-011, FR-040), the table made again under the same name holds only
    /// its new rows, and the store ends without what the dropped ones left.
    fn a_drop_answers_at_once_while_the_ranges_of_its_table_are_cut_and_moved() {
        let nodes = dev(2);
        changes_on_every_node(&nodes);
        let load = Load::start();
        let at = admin_of(&nodes[0]);
        let mut clients: Vec<Client> = nodes.iter().map(Client::of).collect();
        let mut wrong = Vec::new();
        for round in 0..DROP_ROUNDS {
            let table = format!("d{}", round % 4);
            let (on, by) = (round % 3, (round + 1) % 3);
            let make = format!("create table {table} (a int primary key, v int)");
            prompt(&mut clients[on], &make);
            let fill =
                format!("insert into {table} select i, i * 10 from generate_series(0, 29) i");
            prompt(&mut clients[on], &fill);
            prompt(&mut clients[on], &format!("create index on {table} (v)"));
            admin(&at, &["range", "split", "--table", &ranges::whole(&table), "--at", "(15)"]);
            move_all(&at);
            let t = Instant::now();
            let r = clients[by].attempt(&format!("drop table {table}"));
            let took = t.elapsed();
            if r.is_err() || took > PROMPT {
                wrong.push(format!("round {round}: drop on node {by}: {r:?} after {took:?}"));
            }
            prompt(&mut clients[on], &make);
            prompt(&mut clients[on], &format!("insert into {table} values (100), (101), (102)"));
            let r = clients[by].attempt(&format!("select count(*) from {table}"));
            if r != Ok(vec![vec!["3".into()]]) {
                wrong.push(format!("round {round}: node {by} counted {r:?} after the drop"));
            }
            prompt(&mut clients[by], &format!("drop table {table}"));
        }
        drop(load);
        assert!(wrong.is_empty(), "{} wrong answers: {wrong:#?}", wrong.len());
        what_a_dropped_table_took_is_freed(&mut clients);
        drop(clients);
        stop_all(nodes);
    }

    /// The nodes free the rows of a dropped table by themselves, once no transaction of any of them reads from before.
    fn what_a_dropped_table_took_is_freed(clients: &mut [Client]) {
        const SIZE: &str = "select pg_database_size(current_database())";
        let size = |c: &mut Client| c.one(SIZE).parse::<u64>().unwrap();
        clients[0].run("alter system set autovacuum_naptime = 1");
        clients[0].run("select pg_reload_conf()");
        clients[0].run("create table big (a int primary key, v text)");
        clients[0]
            .run("insert into big select i, repeat('x', 1000) from generate_series(1, 5000) i");
        let full = size(&mut clients[0]);
        // The rows alone.
        let rows = 5_000_000;
        assert!(full > rows, "{full}");
        clients[2].run("begin isolation level repeatable read");
        clients[2].run("select 1");
        clients[1].run("drop table big");
        std::thread::sleep(Duration::from_secs(5));
        let held = size(&mut clients[0]);
        assert!(held > full - rows / 2, "freed under an open transaction: {held} of {full}");
        clients[2].run("commit");
        let until = Instant::now() + crate::rel_client::MADE;
        while size(&mut clients[0]) > full - rows / 2 {
            assert!(Instant::now() < until, "a dropped table still takes its space");
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// How many tables the first-statements test makes, and for how long it times the statements on
    /// each after its first write.
    const FIRST_ROUNDS: usize = 12;
    const FIRST_WINDOW: Duration = Duration::from_millis(1_500);

    /// The p99 the first statements on a new table must keep (007 SC-002: a cut stops no
    /// write for more than 50 ms p99), and the slowest any of them may take.
    const FIRST_P99: Duration = Duration::from_millis(50);
    const FIRST_MOST: Duration = Duration::from_millis(100);

    /// The first statements on a small table just made answer within the budgets of a write and a
    /// read while its ranges are cut and moved between cores (007 FR-040, FR-011, SC-002).
    fn the_first_statements_on_a_new_table_answer_at_once() {
        let nodes = dev(2);
        changes_on_every_node(&nodes);
        // The table is dropped and made again under the same name: the ranges of the one before merge
        // and move while the new one's are cut and moved. No threads keep the processors busy here: a
        // node whose process the host held up for a third of a second elects all its ranges again,
        // which says nothing of the cuts.
        let at = admin_of(&nodes[0]);
        let mut clients: Vec<Client> = nodes.iter().map(Client::of).collect();
        let (mut took, mut slow, mut waited) = (Vec::new(), Vec::new(), Vec::new());
        let over = FIRST_P99.as_secs_f64();
        for round in 0..FIRST_ROUNDS {
            let before: Vec<(Stages, usize)> = nodes
                .iter()
                .map(|n| (long_stages(n, over), n.log_text().lines().count()))
                .collect();
            let slow_before = slow.len();
            let table = format!("first{}", round % 2);
            let on = round % 3;
            prompt(&mut clients[on], &format!("drop table if exists {table}"));
            prompt(&mut clients[on], &format!("create table {table} (a int primary key, v int)"));
            let fill = format!("insert into {table} select i, i * 10 from generate_series(0, 4) i");
            prompt(&mut clients[on], &fill);
            admin(&at, &["range", "split", "--table", &ranges::whole(&table), "--at", "(3)"]);
            move_all(&at);
            let made = Instant::now();
            let mut id = 1_000;
            while made.elapsed() < FIRST_WINDOW {
                let first = [
                    format!("select count(*) from {table}"),
                    format!("select distinct v from {table}"),
                    format!("select * from {table}"),
                    format!("delete from {table} where a = -1"),
                    format!("insert into {table} values ({id}, 0)"),
                    "select datname from pg_database".to_owned(),
                ];
                for (k, text) in first.iter().enumerate() {
                    let by = (on + k) % 3;
                    let t = Instant::now();
                    let r = clients[by].attempt(text);
                    let d = t.elapsed();
                    assert!(r.is_ok(), "round {round}: {text} on node {by}: {r:?} after {d:?}");
                    took.push(d);
                    if d > FIRST_MOST {
                        let at = made.elapsed();
                        slow.push(format!("round {round}: {text} on node {by} {d:?}, {at:?} in"));
                    }
                }
                id += 1;
            }
            if slow.len() > slow_before {
                let of = |(k, n): (usize, &NodeProc)| (round, k, waited_since(n, over, &before[k]));
                waited.extend(nodes.iter().enumerate().map(of));
            }
        }
        took.sort();
        let p99 = took[took.len() * 99 / 100];
        let (p50, most) = (took[took.len() / 2], took[took.len() - 1]);
        drop(clients);
        // What the script of the tests shows of a failure is short: the first lines say where they waited.
        let lines = |(round, node, said): &(usize, usize, Vec<String>)| -> Vec<String> {
            said.iter().map(|l| format!("round {round} node {node}: {l}")).collect()
        };
        let waited: Vec<String> = waited.iter().flat_map(lines).take(30).collect();
        assert!(
            p99 <= FIRST_P99 && slow.is_empty(),
            "{} statements, p50 {p50:?}, p99 {p99:?}, most {most:?}; by round and node, the stages that took longer \
             than {FIRST_P99:?} and what the log says:\n{}\n{} slow: {slow:?}",
            took.len(),
            waited.join("\n"),
            slow.len()
        );
        stop_all(nodes);
    }

    /// How many times the merge test cuts its table and joins it again.
    const MERGE_ROUNDS: usize = 8;
    /// The longest a merge may keep a statement waiting on a machine that does nothing else (007 FR-009), and for how long
    /// the statements go on after one is asked for that cannot be.
    const MERGE_PAUSE: Duration = Duration::from_millis(150);
    const MERGE_WINDOW: Duration = Duration::from_secs(3);

    /// The longest that a statement on the second half of `halves` takes until `is_over`.
    fn longest_until(c: &mut Client, is_over: impl Fn() -> bool) -> Duration {
        let mut longest = Duration::ZERO;
        while !is_over() {
            let t = Instant::now();
            prompt(c, "update halves set v = v + 1 where a = 1500");
            longest = longest.max(t.elapsed());
        }
        longest
    }

    /// Asks for the merge of the ranges of `halves` until it is one, for as long as [`READY`]; whether it is.
    fn join_halves(at: &str) -> bool {
        let until = Instant::now() + READY;
        while Instant::now() < until {
            let of = ranges::of_table(at, "halves").unwrap();
            if of.len() == 1 {
                return true;
            }
            admin(at, &["range", "merge", &of[0].to_string()]);
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// The right range of a merge answers nothing until each node has its data on disk and the left one takes it: the
    /// statements on it wait for that, which is little, and for no node that does not answer.
    fn a_merge_keeps_the_statements_on_its_ranges_waiting_for_little() {
        let mut nodes = dev(1);
        changes_on_every_node(&nodes);
        let at = admin_of(&nodes[0]);
        let mut c = Client::of(&nodes[0]);
        prompt(&mut c, "create table halves (a int primary key, v int)");
        prompt(&mut c, "insert into halves select i, 0 from generate_series(1, 2000) i");
        let mut pauses = Vec::new();
        for _ in 0..MERGE_ROUNDS {
            ranges::cut(&at, "halves", &["(1000)"]);
            let over = AtomicBool::new(false);
            let joined = std::thread::scope(|s| {
                let join = s.spawn(|| {
                    let joined = join_halves(&at);
                    over.store(true, Ordering::Release);
                    joined
                });
                pauses.push(longest_until(&mut c, || over.load(Ordering::Acquire)));
                join.join().unwrap()
            });
            assert!(joined, "the ranges were not merged");
        }
        pauses.sort();
        eprintln!("the longest statement of each merge: {pauses:?}");

        nodes.pop().unwrap().kill();
        ranges::cut(&at, "halves", &["(1000)"]);
        let left = ranges::of_table(&at, "halves").unwrap()[0].to_string();
        let until = Instant::now() + READY;
        while admin(&at, &["range", "merge", &left]).0 != 0 {
            assert!(Instant::now() < until, "the merge was not taken");
            std::thread::sleep(Duration::from_millis(50));
        }
        let asked = Instant::now();
        let alone = longest_until(&mut c, || asked.elapsed() > MERGE_WINDOW);
        eprintln!("the longest statement with a node gone: {alone:?}");
        assert!(pauses[MERGE_ROUNDS / 2] <= MERGE_PAUSE, "{pauses:?}");
        assert!(alone <= MERGE_PAUSE, "{alone:?} with a node gone");
        drop(c);
        stop_all(nodes);
    }

    /// The rows of the table whose reads are counted: `c` is one of [`COST_OWNERS`] values and `n`
    /// counts within it.
    const COST_ROWS: usize = 1_200;
    const COST_OWNERS: usize = 6;
    /// The rows a statement finds by the index.
    const COST_FOUND: usize = 30;
    /// The rounds of each node's client: the rows by the index, their sum and one that reads the whole table.
    const COST_ROUNDS: usize = 20;
    /// The requests to the cores that a statement makes at most, on average: with one for each row
    /// there were more than thirty for those of the index alone.
    const READS_A_STATEMENT: f64 = 15.0;

    /// The requests that the cores of all the nodes answered.
    fn requests(nodes: &[NodeProc]) -> f64 {
        use teseladb_server::data::CoreRead;
        let name =
            |kind: CoreRead| format!("teseladb_core_reads_total{{kind=\"{}\"}}", kind.label());
        let of = |n: &NodeProc| {
            let text = metrics(n);
            CoreRead::ALL.iter().map(|k| sample(&text, &name(*k))).sum::<f64>()
        };
        nodes.iter().map(of).sum()
    }

    /// 005 FR-044 on several nodes: the reads of a statement keep their fast paths on the ranges another
    /// node leads, which gets the rows of an index in batches and the parts of an aggregation as work.
    fn a_statement_reads_the_ranges_other_nodes_lead_in_a_few_requests() {
        let nodes = dev(2);
        changes_on_every_node(&nodes);
        let mut clients: Vec<Client> = nodes.iter().map(Client::of).collect();
        let c = &mut clients[0];
        prompt(c, "create table cost (a int primary key, c int, n int, v int)");
        let fill = format!(
            "insert into cost select i, i % {COST_OWNERS}, i / {COST_OWNERS}, 1 \
             from generate_series(0, {}) i",
            COST_ROWS - 1
        );
        prompt(c, &fill);
        prompt(c, "create index cost_c_n on cost (c, n)");
        prompt(c, "analyze cost");
        let at = admin_of(&nodes[0]);
        for half in ["(600)", "(300)", "(900)"] {
            until("the cut", || {
                let cut = ["range", "split", "--table", &ranges::whole("cost"), "--at", half];
                (admin(&at, &cut).0 == 0).then_some(())
            });
        }
        until("the four ranges", || (ranges::of_table(&at, "cost").ok()?.len() == 4).then_some(()));
        let before = requests(&nodes);
        // A range is led by one node: from each of the three, two read it on another node.
        for (on, c) in clients.iter_mut().enumerate() {
            for round in 0..COST_ROUNDS {
                let owner = round % COST_OWNERS;
                let from = (round * 7) % (COST_ROWS / COST_OWNERS - COST_FOUND);
                let some = format!("c = {owner} and n >= {from} and n < {}", from + COST_FOUND);
                let found = prompt(c, &format!("select a, v from cost where {some}"));
                assert_eq!(found.len(), COST_FOUND, "node {on}, round {round}");
                let sum = prompt(c, &format!("select sum(v) from cost where {some}"));
                assert_eq!(sum, [[COST_FOUND.to_string()]], "node {on}, round {round}");
                // And one that reads every row of the table: `v` has no index.
                let all = prompt(c, "select count(*) from cost where v = 1");
                assert_eq!(all, [[COST_ROWS.to_string()]], "node {on}, round {round}");
            }
        }
        let each = (requests(&nodes) - before) / (3 * 3 * COST_ROUNDS) as f64;
        drop(clients);
        assert!(each > 0.0 && each <= READS_A_STATEMENT, "{each} requests a statement");
        stop_all(nodes);
    }
}

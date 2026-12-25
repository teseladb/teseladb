//! The workers of a statement, each in the node that leads the rows it reads (034 T015). Three nodes in memory: a worker runs
//! from its start to its end when the session of the statement waits for it.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::{Rc, Weak};

use teseladb_rel_core::SqlResult;
use teseladb_rel_session::crew::{self, Address, Exchange, News, Terms};

use crate::cluster::Interval;
use crate::statements::Client;

/// The node of the session of the statement.
const HERE: u64 = 1;
const NODES: u64 = 3;
const ROWS: i32 = 3_000;

/// Something that happens between a worker and the next one.
type Meanwhile = Rc<dyn Fn()>;

/// The boxes of the three nodes.
struct Boxes {
    client: Client,
    me: Weak<Boxes>,
    next: Cell<u64>,
    news: RefCell<BTreeMap<u64, VecDeque<News>>>,
    /// Those hired that did not start.
    idle: RefCell<VecDeque<(Address, Terms)>>,
    /// Where each statement asked for its workers.
    asked: RefCell<Vec<Vec<Option<u64>>>>,
    meanwhile: RefCell<Option<Meanwhile>>,
}

impl Exchange for Boxes {
    fn open(&self) -> Address {
        self.add(HERE)
    }

    fn close(&self, own: Address) {
        self.news.borrow_mut().remove(&own.number);
    }

    fn hire(&self, wanted: &[Option<u64>], terms: &Terms) -> SqlResult<Vec<Address>> {
        self.asked.borrow_mut().push(wanted.to_vec());
        let team: Vec<_> = wanted.iter().map(|node| self.add(node.unwrap_or(HERE))).collect();
        self.idle.borrow_mut().extend(team.iter().map(|at| (*at, *terms)));
        Ok(team)
    }

    fn send(&self, to: Address, news: News) -> bool {
        self.news.borrow_mut().get_mut(&to.number).map(|all| all.push_back(news)).is_some()
    }

    fn take(&self, own: Address) -> Option<News> {
        self.news.borrow_mut().get_mut(&own.number)?.pop_front()
    }

    fn wait(&self, _: Address) {
        let next = self.idle.borrow_mut().pop_front();
        let (own, terms) = next.expect("a worker that has not started");
        let mut worker = match own.node {
            HERE => self.client.another(),
            node => self.client.in_node(node as usize),
        };
        let boxes = self.me.upgrade().expect("the boxes");
        crew::work(&mut worker.session, boxes, own, &terms).expect("the work of a worker");
        let meanwhile = self.meanwhile.borrow().clone();
        if let Some(run) = meanwhile {
            run();
        }
    }

    fn is_free(&self, _: Address) {}
}

impl Boxes {
    fn add(&self, node: u64) -> Address {
        let number = self.next.replace(self.next.get() + 1);
        self.news.borrow_mut().insert(number, VecDeque::new());
        Address { node, number }
    }
}

/// A client whose statements have workers, and the table `t (n, m)` whose rows three nodes lead, a third each.
struct Three {
    c: Client,
    boxes: Rc<Boxes>,
    rows: Interval,
    /// Where the second and the third part of the rows start.
    cuts: [Vec<u8>; 2],
}

impl Three {
    fn new() -> Three {
        let mut c = Client::new();
        c.send("create table t (n int primary key, m int) with (parallel_workers = 2)");
        c.send(&format!("insert into t select g, g % 10 from generate_series(1, {ROWS}) g"));
        c.cluster.scans();
        assert_eq!(c.send("select count(*) from t"), format!("count\n{ROWS}\n[SELECT 1]\n"));
        // The last page is of the table, and so are those that end where it does.
        let pages: Vec<_> = c.cluster.scans().into_iter().map(|(_, page)| page).collect();
        let end = pages.last().expect("a page").1.clone();
        let start = pages.into_iter().filter(|p| p.1 == end).map(|p| p.0).min();
        let rows = (start.expect("a page"), end);
        let keys = c.cluster.keys((&rows.0, &rows.1));
        assert_eq!(keys.len(), ROWS as usize);
        let cuts = [keys[1_000].clone(), keys[2_000].clone()];
        for set in [
            "set parallel_setup_cost = 0",
            "set parallel_tuple_cost = 0",
            "set min_parallel_table_scan_size = 0",
            "set enable_indexscan = off; set enable_indexonlyscan = off; set enable_bitmapscan = off",
        ] {
            assert!(!c.send(set).contains("ERROR"), "{set}");
        }
        let boxes = Rc::new_cyclic(|me| Boxes {
            client: c.another(),
            me: me.clone(),
            next: Cell::new(1),
            news: RefCell::default(),
            idle: RefCell::default(),
            asked: RefCell::default(),
            meanwhile: RefCell::default(),
        });
        crew::attach(&mut c.session, boxes.clone());
        let three = Three { c, boxes, rows, cuts };
        three.lead([1, 2, 3]);
        three
    }

    /// Which node leads each third of the rows.
    fn lead(&self, [a, b, c]: [u64; 3]) {
        let [second, third] = self.cuts.clone();
        self.c.cluster.lead(vec![(vec![1], a), (second, b), (third, c)]);
    }

    /// Runs a query, and gives what it answers and the nodes that each third was read from.
    fn run(&mut self, text: &str) -> (String, [Vec<u64>; 3]) {
        let cluster = self.c.cluster.clone();
        cluster.scans();
        let answer = self.c.send(text);
        let mut from: [Vec<u64>; 3] = Default::default();
        let (first, last) = &self.rows;
        let starts = [first, &self.cuts[0], &self.cuts[1]];
        let ends = [&self.cuts[0], &self.cuts[1], last];
        for (session, (start, end)) in cluster.scans() {
            for at in 0..3 {
                // What is read of the third at this place.
                let (start, end) = (starts[at].max(&start), ends[at].min(&end));
                if start < end && !cluster.keys((start, end)).is_empty() {
                    from[at].push(cluster.node_of(session));
                }
            }
        }
        from.iter_mut().for_each(|nodes| nodes.dedup());
        (answer, from)
    }
}

/// Every row once.
const ALL: &str = "select count(*), count(distinct n), sum(n) from t";
const EACH: &str = "select n from t where m = 7";

fn all() -> String {
    format!("count|count|sum\n{ROWS}|{ROWS}|{}\n[SELECT 1]\n", ROWS * (ROWS + 1) / 2)
}

/// The rows of [`EACH`], in any order.
fn check_each(answer: &str) {
    let mut found: Vec<i32> = answer.lines().filter_map(|line| line.parse().ok()).collect();
    found.sort_unstable();
    assert_eq!(found, (7..=ROWS).step_by(10).collect::<Vec<_>>());
}

#[test]
fn each_worker_reads_what_its_node_leads() {
    let mut three = Three::new();
    // This session reads too: the workers are of the other nodes.
    let (answer, from) = three.run(EACH);
    check_each(&answer);
    assert_eq!(three.boxes.asked.take(), [[Some(2), Some(3)]]);
    assert_eq!(from, [[1], [2], [3]]);
    let (answer, from) = three.run("select sum(n), count(*) from t");
    assert_eq!(answer, format!("sum|count\n{}|{ROWS}\n[SELECT 1]\n", ROWS * (ROWS + 1) / 2));
    assert_eq!(from, [[1], [2], [3]]);

    // The workers do it all.
    three.boxes.asked.take();
    three.c.send("alter table t set (parallel_workers = 3)");
    three
        .c
        .send("set parallel_leader_participation = off; set max_parallel_workers_per_gather = 3");
    let (answer, from) = three.run(EACH);
    check_each(&answer);
    let mut asked = three.boxes.asked.take().concat();
    asked.sort_unstable();
    assert_eq!(asked, (1..=NODES).map(Some).collect::<Vec<_>>());
    assert_eq!(from, [[1], [2], [3]]);
    assert_eq!(three.run(ALL).0, all());
}

/// Whoever leads the rows, each one is read once.
#[test]
fn no_row_is_lost_or_repeated_when_the_leaders_change_in_the_middle() {
    for leads in ["on", "off"] {
        let mut three = Three::new();
        three.c.send(&format!("set parallel_leader_participation = {leads}"));
        let (cluster, cuts) = (three.c.cluster.clone(), three.cuts.clone());
        let turn = Cell::new(0);
        three.boxes.meanwhile.replace(Some(Rc::new(move || {
            let at = turn.replace(turn.get() + 1);
            let leaders = [[2, 3, 1], [3, 1, 2], [2, 2, 2]][at % 3];
            let from = [vec![1], cuts[0].clone(), cuts[1].clone()];
            cluster.lead(from.into_iter().zip(leaders).collect());
        })));
        for _ in 0..4 {
            check_each(&three.run(EACH).0);
            assert_eq!(three.run(ALL).0, all());
        }
    }
}

//! The zone and the ranges of a table in a cluster of four nodes, each in a process of its own (039, D-265): the replicas of
//! a table with a rule end in the nodes of its zone, also once it is emptied or has another partition, and its ranges are
//! split by the values of its key.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/statements.rs"]
mod statements;

#[cfg(target_os = "linux")]
fn main() {
    zones::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod zones {
    use std::collections::BTreeSet;
    use std::net::SocketAddr;
    use std::time::{Duration, Instant};

    use teseladb_bson::{Value, extjson};
    use teseladb_http::server::Settings;
    use teseladb_names::rel::PRODUCT_LOWER;
    use teseladb_server::admin;
    use teseladb_server::http_listener::HttpPortConfig;
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
    use teseladb_server::rel::{Access, RelPortConfig};

    use crate::common::{READY, config, until};
    use crate::procs;
    use crate::statements::{OWNER, ROOT, Statements};

    /// The tag of a node with its zone, and the parameter of a recipe with it.
    const ZONE: &str = teseladb_meta::table_zones::ZONE_TAG;

    /// How long the balancer may take: it gives an order every two seconds, and a rule asks for some ten of them.
    const PLACED: Duration = Duration::from_secs(180);

    pub fn main() {
        procs::main(
            &[("the_replicas_of_a_table_end_in_its_zone", the_replicas_of_a_table_end_in_its_zone)],
            &[("node", recipe)],
        );
    }

    fn recipe(of: &NodeArgs) -> NodeConfig {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        let http = HttpPortConfig { addrs: vec![local], tls: None, settings: Settings::default() };
        let access = Access { password: Some(OWNER.into()), ..Access::default() };
        let rel = RelPortConfig { addrs: vec![local], tls: None, access };
        let tags = of.param(ZONE).map(|zone| (ZONE.to_owned(), zone.to_owned()));
        let tags = tags.into_iter().collect();
        NodeConfig { http: Some(http), rel: Some(rel), tags, ..config(of.join.clone()) }
    }

    struct Member {
        process: NodeProc,
        asks: Statements,
    }

    impl Member {
        fn start(zone: &str, join: &[String]) -> Member {
            let process = start_self("node", join, None, &[&format!("{ZONE}={zone}")]);
            assert!(process.wait_ready(READY));
            let asks = Statements { at: process.http_addrs()[0], node: process.node_id().0 };
            asks.wait_made();
            Member { process, asks }
        }

        /// What `teseladb admin` writes, or what it complains of.
        fn admin(&self, words: &[&str]) -> Result<String, String> {
            let node = self.process.admin_addr().expect("the port").to_string();
            let args = [&["--node", &node][..], words].concat();
            let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = admin::run(&admin::parse(&args)?, &mut out, &mut err);
            let text = |bytes| String::from_utf8(bytes).unwrap();
            if code == 0 { Ok(text(out)) } else { Err(text(err)) }
        }

        fn did(&self, words: &[&str]) -> String {
            self.admin(words).unwrap_or_else(|e| panic!("{words:?}: {e}"))
        }

        fn run(&self, text: &str) {
            let (status, answer) = self.asks.sql(ROOT, text, "");
            assert_eq!(status, 200, "{text}: {answer:?}");
        }

        /// The ranges of a table.
        fn ranges(&self, table: &str) -> Vec<Range> {
            let said = self.did(&["ranges", "--table", &whole(table), "--format", "json"]);
            let doc = extjson::parse(said.trim()).unwrap();
            let Some(Value::Array(all)) = doc.get("ranges") else { panic!("{said}") };
            all.iter().map(Range::of).collect()
        }
    }

    #[derive(Debug)]
    struct Range {
        id: u64,
        bounds: [Option<String>; 2],
        voters: BTreeSet<u64>,
    }

    impl Range {
        fn of(value: &Value) -> Range {
            let Value::Document(d) = value else { panic!("{value:?}") };
            let bound = |field: &str| match d.get(field) {
                Some(Value::String(at)) => Some(at.clone()),
                _ => None,
            };
            let Some(Value::Array(voters)) = d.get("voters") else { panic!("{d:?}") };
            Range {
                id: number(d.get("_id")),
                bounds: ["start", "end"].map(bound),
                voters: voters.iter().map(|n| number(Some(n))).collect(),
            }
        }
    }

    fn number(value: Option<&Value>) -> u64 {
        match value {
            Some(Value::Int64(n)) => u64::try_from(*n).unwrap(),
            Some(Value::Int32(n)) => u64::try_from(*n).unwrap(),
            other => panic!("{other:?}"),
        }
    }

    fn whole(table: &str) -> String {
        format!("{PRODUCT_LOWER}.public.{table}")
    }

    /// Waits until what a node says of its cluster is what is expected.
    fn becomes<T: std::fmt::Debug>(what: &str, now: impl Fn() -> T, met: impl Fn(&T) -> bool) {
        let end = Instant::now() + PLACED;
        loop {
            let state = now();
            if met(&state) {
                return;
            }
            assert!(Instant::now() < end, "{what}: {state:#?}");
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Waits until the replicas of all the ranges of a table are in these nodes.
    fn ends_in(node: &Member, table: &str, nodes: &BTreeSet<u64>) {
        let what = format!("the replicas of {table} in {nodes:?}");
        let placed = |all: &Vec<Range>| !all.is_empty() && all.iter().all(|r| r.voters == *nodes);
        becomes(&what, || node.ranges(table), placed);
    }

    fn the_replicas_of_a_table_end_in_its_zone() {
        // The first one has every range at the beginning, and it is out of the zone.
        let first = Member::start("us", &[]);
        let join = [first.process.peer_addr().to_string()];
        let others: Vec<Member> = (0..3).map(|_| Member::start("eu", &join)).collect();
        let eu: BTreeSet<u64> = others.iter().map(|m| m.asks.node).collect();
        first.run("create table t (a int primary key, b text)");
        first.run("insert into t select i, 'x' from generate_series(1, 100) i");
        first.run("create table p (a int primary key, b int) partition by range (a)");
        first.run("create table p1 partition of p for values from (0) to (10)");
        first.run("create table elsewhere (a int)");

        // What cannot be is said, and leaves no rule.
        let set = |table: &str, zone: &str| {
            others[0].admin(&["zone", "set", "--table", table, "--zone", zone])
        };
        for (zone, said) in [
            ("us", "zone \"us\" has 1 node and each range has 3 replicas"),
            ("mars", "zone \"mars\" has 0 nodes and each range has 3 replicas"),
        ] {
            until("the refusal", || {
                let refused = set(&whole("t"), zone).expect_err(zone);
                refused.contains(said).then_some(())
            });
        }
        let catalog = format!("{PRODUCT_LOWER}.pg_catalog.pg_class");
        assert!(set(&catalog, "eu").unwrap_err().contains("is a catalog"));
        assert!(set(&whole("none"), "eu").unwrap_err().contains("does not exist"));
        assert_eq!(first.did(&["zone", "list"]), "");

        set(&whole("t"), "eu").unwrap();
        set(&whole("p"), "eu").unwrap();
        let met = |table: &str| format!("{}\teu\tmet\n", whole(table));
        let rules = |list: String| {
            let state = || (first.did(&["zone", "list"]), first.did(&["ranges"]));
            becomes("the rules met", state, |(now, _)| *now == list);
        };
        rules(met("t") + &met("p"));
        ends_in(&first, "t", &eu);
        ends_in(&first, "p", &eu);
        // The rows of another table are in none of its ranges.
        let ids =
            |table: &str| -> BTreeSet<u64> { first.ranges(table).iter().map(|r| r.id).collect() };
        assert!(ids("t").is_disjoint(&ids("elsewhere")));
        assert!(ids("p").is_disjoint(&ids("elsewhere")));

        // The storage of the one is another, and the other has one more.
        first.run("truncate t");
        first.run("insert into t select i, 'y' from generate_series(1, 100) i");
        first.run("create table p2 partition of p for values from (10) to (20)");
        first.run("alter table t rename to u");
        ends_in(&others[1], "u", &eu);
        ends_in(&others[1], "p2", &eu);
        rules(met("u") + &met("p"));

        // Split by the values of its key.
        let split =
            |at: &str| others[2].admin(&["range", "split", "--table", &whole("u"), "--at", at]);
        let done = split("(50)").unwrap();
        assert!(done.ends_with(" splits at (50)\n"), "{done}");
        let at = Some("(50)".to_owned());
        let halves = [[None, at.clone()], [at, None]];
        let bounds = || first.ranges("u").into_iter().map(|r| r.bounds).collect::<Vec<_>>();
        becomes("the split", bounds, |now| *now == halves);
        assert!(split("('x')").unwrap_err().contains("invalid input syntax"));
        assert!(split("(1, 2)").unwrap_err().contains("has 1 columns, not 2"));
        ends_in(&first, "u", &eu);
        assert_eq!(first.asks.rows(ROOT, "select count(*) from u where b = 'y'", ""), ["100"]);

        // One goes with its table and the other when it is asked.
        first.run("drop table u");
        others[0].did(&["zone", "unset", "--table", &whole("p")]);
        rules(String::new());
        let again = others[0].admin(&["zone", "unset", "--table", &whole("p")]);
        assert!(again.unwrap_err().contains("has no zone of its own"));
        for other in others {
            other.process.stop();
        }
        first.process.stop();
    }
}

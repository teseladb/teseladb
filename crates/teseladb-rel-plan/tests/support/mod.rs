//! Plans the statements of a file of answers and compares each plan with the one of the reference server (`answers.py`).

pub mod analyze;
mod catalogs;
pub mod commands;
pub mod explain;
mod tree;

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{FnTable, Oid};
use teseladb_rel_nodes::hooks::{SqlBody, SqlTable};
use teseladb_rel_nodes::instrument::Report;
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{CURSOR_OPT_PARALLEL_OK, Node, PlannedStmt, Query, from_text, to_text};
use teseladb_rel_plan::util::const_fold::mutable_after_planning;
use teseladb_rel_plan::util::make::ands_implicit;
use teseladb_rel_plan::util::predtest::{implied_by, refuted_by};
use teseladb_rel_testkit::Kit;

use explain::explained;
use tree::{Tree, differences, outline};

/// What a planning needs of the stack is more than what the thread of a test has.
const STACK: usize = 64 << 20;

/// The first identifier of what is not of the initial catalogs.
const FIRST_OWN: u32 = 16_384;
const TABLES: &str = include_str!("../plans/tables.txt");
const METHODS: &str = include_str!("../plans/vector_tables.txt");
const HELPERS: &str = include_str!("../plans/helper_tables.txt");
const ODD: &str = include_str!("../plans/odd_tables.txt");
const STATISTICS: &str = include_str!("../plans/stats_tables.txt");
/// The functions the reference made the method of the searches with, as their rows in the catalogs say them, and ours.
const SEARCHES: [[&str; 2]; 2] =
    [["\thashhandler\t", "\ttesela_search_handler\t"], ["\thash_record\t", "\ttesela_score\t"]];

/// The functions of the types and those of the planner.
fn functions() -> FnTable {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    teseladb_rel_data::register(&mut table);
    teseladb_rel_store::register(&mut table);
    table.add(teseladb_rel_plan::selfuncs::FUNCTIONS);
    teseladb_rel_regress::register(&mut table);
    for extension in teseladb_rel_ext::EXTENSIONS {
        match extension.name {
            "vector" => table.add_extension(extension),
            // Its functions are here as those of the server: the reference, which made the rows, has no such library.
            "tesela_search" => table.add(extension.functions),
            _ => {}
        }
    }
    table
}

/// A session with the tables of the reference server.
fn kit(tables: &str) -> Kit {
    let mut kit = Kit::with_table(functions());
    teseladb_rel_types::prepare(&mut kit.session);
    teseladb_rel_parse::prepare(&mut kit.session);
    teseladb_rel_plan::prepare(&mut kit.session);
    *kit.session.slot::<SqlBody>() = SqlBody(Some(teseladb_rel_lang::sql_fn::body));
    *kit.session.slot::<SqlTable>() = SqlTable(Some(teseladb_rel_lang::sql_fn::table));
    kit.session.slot::<Pipeline>().evaluate = teseladb_rel_exec::evaluate;
    let ours = SEARCHES.iter().fold(tables.to_owned(), |text, [a, b]| text.replace(a, b));
    catalogs::load(&mut kit, &ours);
    kit
}

/// What is different in the plan of a case; nothing when it is the same.
fn check(kit: &mut Kit, case: &str) -> Option<String> {
    let parts: Vec<&str> = case.split("\n--\n").collect();
    let [statement, settings, query, plan, shown] = parts[..] else {
        return Some(format!("a case with {} parts: {case:.80}", parts.len()));
    };
    let query: Query = match from_text::<Vec<Query>>(query) {
        Ok(mut queries) => queries.remove(0),
        Err(error) => return Some(format!("{statement}\n  the query is not read: {error}")),
    };
    let settings: Vec<_> = settings.split(' ').filter_map(|s| s.split_once('=')).collect();
    // As the server that gave the answers has it.
    kit.session.guc.set("max_parallel_workers_per_gather", "0");
    kit.session.guc.set("tesela.distributed_plans", "off");
    for (name, value) in &settings {
        kit.session.guc.set(name, value);
    }
    let stage = kit.session.slot::<Pipeline>().plan;
    let made = stage(&mut kit.session, query, CURSOR_OPT_PARALLEL_OK, None);
    for (name, _) in &settings {
        kit.session.guc.clear(name);
    }
    let made = match made {
        Ok(made) => Tree::read(&to_text(&made)),
        Err(error) => return Some(format!("{statement}\n  {}\n{shown}", error.message)),
    };
    let wanted = Tree::read(plan);
    let found = differences(&wanted, &made);
    if found.is_empty() {
        return None;
    }
    let lines: Vec<_> = found.iter().take(12).map(|d| format!("  {d}")).collect();
    Some(format!("{statement}\n{}\nwanted\n{shown}\nmade\n{}", lines.join("\n"), outline(&made)))
}

/// The nodes of the plans of the cases of a file, with what the reference does not have, each one with its statement.
pub fn check_nodes(cases: &'static str, wanted: &'static [(&'static str, &'static str)]) {
    nodes(cases, wanted, &[]);
}

/// The same with the ranges of every table led by three nodes. The plans do not change with the order of the nodes, and without
/// what the reference does not have they are its own.
pub fn check_placed(cases: &'static str, wanted: &'static [(&'static str, &'static str)]) {
    nodes(cases, wanted, &[1, 2, 3]);
    nodes(cases, wanted, &[3, 1, 2, 3]);
    on_a_thread(move || {
        let mut kit = placed(&[1, 2, 3]);
        let cases = cases.trim_end().split("\n%%\n");
        let wrong: Vec<_> = cases.filter_map(|case| check(&mut kit, case)).collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    });
}

/// What `EXPLAIN` writes of some of the statements of a file over the tables of three nodes.
pub fn check_placed_texts(cases: &'static str, wanted: &'static [(&'static str, &'static str)]) {
    on_a_thread(move || {
        let mut kit = placed(&[1, 2, 3]);
        for (named, text) in wanted {
            let made = plan_of(&mut kit, case_of(cases, named));
            let given = (made, Report::default());
            // The stages of the session change with it.
            let mut kit = self::kit(TABLES);
            let s = &mut kit.session;
            let made = explained(s, "explain (costs off)", given, Default::default());
            assert_eq!(made.expect("a text"), *text, "{named}");
        }
    });
}

fn case_of(cases: &'static str, named: &str) -> &'static str {
    let is_it = |case: &&str| case.split("\n--\n").next() == Some(named);
    cases.trim_end().split("\n%%\n").find(is_it).expect("a case")
}

/// The plan of a case with its settings.
fn plan_of(kit: &mut Kit, case: &str) -> PlannedStmt {
    let parts: Vec<&str> = case.split("\n--\n").collect();
    let query = from_text::<Vec<Query>>(parts[2]).expect("a query").remove(0);
    let settings: Vec<_> = parts[1].split(' ').filter_map(|s| s.split_once('=')).collect();
    settings.iter().for_each(|(name, value)| kit.session.guc.set(name, value));
    let stage = kit.session.slot::<Pipeline>().plan;
    let made = stage(&mut kit.session, query, CURSOR_OPT_PARALLEL_OK, None);
    settings.iter().for_each(|(name, _)| kit.session.guc.clear(name));
    made.expect("a plan")
}

/// The tables with their ranges in some nodes.
fn placed(leaders: &[u64]) -> Kit {
    let mut kit = kit(TABLES);
    if leaders.is_empty() {
        return kit;
    }
    let s = &mut kit.session;
    let rows = s.catalog().scan(s, pg_class::RELATION_RELATION_ID, &[]).expect("the tables");
    let tables = rows.iter().map(|row| row.oid(pg_class::OID).expect("a table"));
    let tables: Vec<Oid> = tables.filter(|table| table.0 >= FIRST_OWN).collect();
    tables.iter().for_each(|table| kit.placed(*table, leaders));
    kit
}

fn nodes(
    cases: &'static str,
    wanted: &'static [(&'static str, &'static str)],
    leaders: &'static [u64],
) {
    on_a_thread(move || {
        let mut kit = placed(leaders);
        let cases: Vec<_> = cases.trim_end().split("\n%%\n").collect();
        assert_eq!(cases.len(), wanted.len());
        for (case, (named, nodes)) in cases.into_iter().zip(wanted) {
            let parts: Vec<&str> = case.split("\n--\n").collect();
            assert_eq!(parts[0], *named);
            let made = outline(&Tree::read(&to_text(&plan_of(&mut kit, case))));
            let names = made.lines().map(|line| line.split(" (").next().unwrap_or(line));
            assert_eq!(names.collect::<Vec<_>>().join("\n"), *nodes, "{named}");
        }
    });
}

/// Checks every case of a file. `ONLY` in the environment leaves the cases that have its text.
pub fn check_all(cases: &'static str) {
    check_over(TABLES, cases);
}

/// The same with the tables that have statistics of several columns.
pub fn check_statistics(cases: &'static str) {
    check_over(STATISTICS, cases);
}

/// The same with functions whose helpers are of a user.
pub fn check_helpers(cases: &'static str) {
    check_over(HELPERS, cases);
}

/// The same with the tables whose statistics are out of the ordinary.
pub fn check_odd(cases: &'static str) {
    check_over(ODD, cases);
}

/// The same with the tables of the access methods of the extensions.
pub fn check_methods(cases: &'static str) {
    check_over(METHODS, cases);
}

fn check_over(tables: &'static str, cases: &'static str) {
    on_a_thread(move || {
        let mut kit = kit(tables);
        let only = std::env::var("ONLY").unwrap_or_default();
        let cases = cases.trim_end().split("\n%%\n").filter(|c| c.contains(&only));
        let (mut count, mut wrong) = (0, Vec::new());
        for case in cases {
            count += 1;
            wrong.extend(check(&mut kit, case));
        }
        assert!(count > 0);
        assert!(wrong.is_empty(), "{} of {count}\n{}", wrong.len(), wrong.join("\n\n"));
    });
}

/// The two conditions a statement gives, as the planner leaves them.
fn conditions(kit: &mut Kit, query: &str) -> Vec<Vec<Node>> {
    let query = from_text::<Vec<Query>>(query).expect("a query").remove(0);
    let stage = kit.session.slot::<Pipeline>().plan;
    let made = stage(&mut kit.session, query, CURSOR_OPT_PARALLEL_OK, None).expect("a plan");
    let plan = made.plan_tree.as_ref().and_then(Node::plan).expect("a plan");
    let condition = |node: &Node| match node {
        Node::TargetEntry(e) => ands_implicit(e.expr.clone()),
        other => panic!("{}", other.tag()),
    };
    plan.targetlist.iter().map(condition).collect()
}

/// Checks what a condition says of another: whether it implies it and refutes it, in the strong sense and in the weak one.
pub fn check_predicates(cases: &'static str) {
    on_a_thread(move || {
        let mut kit = kit(TABLES);
        let mut wrong = Vec::new();
        for case in cases.trim_end().split("\n%%\n") {
            let parts: Vec<&str> = case.split("\n--\n").collect();
            let [statement, wanted, query] = parts[..] else { panic!("{case:.80}") };
            let both = conditions(&mut kit, query);
            let s = &mut kit.session;
            let mut made = String::new();
            for proof in [implied_by, refuted_by] {
                for weak in [false, true] {
                    let holds = proof(s, &both[0], &both[1], weak).expect("an answer");
                    made.push(if holds { 't' } else { 'f' });
                }
            }
            if made != wanted {
                wrong.push(format!("{statement}: {made} and not {wanted}"));
            }
        }
        assert!(wrong.is_empty(), "{}\n{}", wrong.len(), wrong.join("\n\n"));
    });
}

/// Checks that a condition of a search is of its index, what it costs, and that its rows come by their score.
pub fn check_search(cases: &'static str) {
    on_a_thread(move || {
        let mut kit = kit(METHODS);
        let mut plan = |case: &str| {
            let parts: Vec<&str> = case.split("\n--\n").collect();
            let query = from_text::<Vec<Query>>(parts[2]).expect("a query").remove(0);
            let stage = kit.session.slot::<Pipeline>().plan;
            let made = stage(&mut kit.session, query, CURSOR_OPT_PARALLEL_OK, None);
            made.expect("a plan").plan_tree.expect("a tree")
        };
        let made: Vec<_> = cases.trim_end().split("\n%%\n").map(&mut plan).collect();
        let [whole, by_score, backwards, without, few] = &made[..] else { panic!("{made:?}") };
        let Node::IndexScan(scan) = whole else { panic!("{}", to_text(whole)) };
        assert_eq!(scan.indexqual.len(), 1);
        assert!(scan.scan.plan.qual.is_empty());
        // The lists and the score of each of the five rows, its entry, and then its page, wherever it is.
        let (rows, found) = (5000.0_f64, 5.0);
        let index = (100.0 + rows.ln() + found) * 0.0025 + found * 0.005;
        let least = index + found * 0.01;
        let cost = scan.scan.plan.total_cost;
        assert!(cost > least && cost <= least + found * 4.0, "{cost} and not from {least}");
        let under = |node: &Node| match node {
            Node::Limit(limit) => limit.plan.lefttree.clone().expect("a plan under it"),
            other => panic!("{}", to_text(other)),
        };
        assert!(matches!(under(by_score), Node::IndexScan(_)), "{}", to_text(by_score));
        // The least first is another order, and without a search nothing has one.
        assert!(matches!(under(backwards), Node::Sort(_)), "{}", to_text(backwards));
        assert!(matches!(under(without), Node::Sort(_)), "{}", to_text(without));
        // However few rows there are, they are those its index finds.
        assert!(matches!(few, Node::IndexScan(_)), "{}", to_text(few));
    });
}

/// Checks whether the value of an expression of the list of a query can change, before and after its functions are put in it.
pub fn check_mutable(cases: &'static str) {
    on_a_thread(move || {
        let mut kit = kit(TABLES);
        for case in cases.trim_end().split("\n%%\n") {
            let parts: Vec<&str> = case.split("\n--\n").collect();
            let query = from_text::<Vec<Query>>(parts[2]).expect("a query").remove(0);
            let Node::TargetEntry(entry) = &query.target_list[0] else { panic!("a column") };
            let expr = entry.expr.as_ref().expect("an expression");
            let planned = mutable_after_planning(&mut kit.session, expr);
            assert_eq!(planned, Ok(parts[0].contains(" at ")), "{}", parts[0]);
        }
    });
}

fn on_a_thread(run: impl FnOnce() + Send + 'static) {
    let thread = std::thread::Builder::new().stack_size(STACK).spawn(run);
    if let Err(panic) = thread.expect("a thread").join() {
        std::panic::resume_unwind(panic);
    }
}

/// An identifier as the files have it.
fn oid(text: &str) -> Oid {
    Oid(text.parse().expect("an identifier"))
}

/// Checks that a table and its indexes of a tablespace with its own costs of a page cost what they do with those costs for all.
pub fn check_tablespaces(cases: &'static str) {
    on_a_thread(move || {
        let moved: Vec<String> = TABLES
            .lines()
            .map(|line| {
                let mut fields: Vec<&str> = line.split('\t').collect();
                if fields[0] == "pg_class" {
                    assert_eq!(fields[9], "0", "the tablespace of the database");
                    fields[9] = "90000";
                }
                fields.join("\t")
            })
            .collect();
        let space = "pg_tablespace\t90000\tslow\t10\t\\N\t{random_page_cost=9,seq_page_cost=3}";
        let mut there = kit(&format!("{}\n{space}\n", moved.join("\n")));
        let mut here = kit(TABLES);
        here.session.guc.set("random_page_cost", "9");
        here.session.guc.set("seq_page_cost", "3");
        let statements = [
            "select * from found where k = 7",
            "select * from found where t = 'k7'",
            "select * from found where tags @> array[7]",
            "select * from found where k > 7",
        ];
        for named in statements {
            let case = case_of(cases, named);
            let plan = |kit: &mut Kit| outline(&Tree::read(&to_text(&plan_of(kit, case))));
            assert_eq!(plan(&mut there), plan(&mut here), "{named}");
        }
    });
}

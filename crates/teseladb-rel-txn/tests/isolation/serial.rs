//! The cases in SERIALIZABLE. Which transaction gives up, and when, is up to each implementation: here what is read is
//! looked at when it commits (D-254). What has to hold is that those that commit read and leave what they would one after
//! another, in some order.

use std::collections::{BTreeMap, HashMap};

use teseladb_rel_testkit::isolation::{Answer, Notified, Planned, Sessions, Spec, run};

use super::node::Node;

/// After how many orders the node is another one: it keeps every table that was made.
const RENEW: usize = 50;

/// What a step answered, or a table held.
type Told = (String, Vec<Answer>);

/// The sessions, which note what each step answers and what the tables hold at the end.
struct Noting<'a> {
    node: &'a mut Node,
    teardown: &'a str,
    tables: &'a [String],
    asked: Vec<String>,
    steps: BTreeMap<usize, Vec<Told>>,
    left: Vec<Told>,
}

/// Rows in no order.
fn sorted(mut answers: Vec<Answer>) -> Vec<Answer> {
    for answer in &mut answers {
        if let Answer::Failed(_, message) = answer {
            assert!(!message.contains("the bench does not run"), "{message}");
        }
        if let Answer::Rows(_, rows) = answer {
            rows.sort_unstable();
        }
    }
    answers
}

impl Sessions for Noting<'_> {
    fn run(&mut self, session: Option<usize>, sql: &str) -> Vec<Answer> {
        if session.is_none() && sql == self.teardown {
            for table in self.tables {
                let held = self.node.run(None, &format!("SELECT * FROM {table}"));
                self.left.push((table.clone(), sorted(held)));
            }
        }
        self.node.run(session, sql)
    }

    fn send(&mut self, session: usize, sql: &str) {
        self.asked[session] = sql.to_owned();
        self.node.send(session, sql);
    }

    fn answers(&mut self, session: usize, may_wait: bool) -> Option<Vec<Answer>> {
        let answers = self.node.answers(session, may_wait)?;
        let told = (self.asked[session].clone(), sorted(answers.clone()));
        self.steps.entry(session).or_default().push(told);
        Some(answers)
    }

    fn notices(&mut self, session: usize) -> Vec<String> {
        self.node.notices(session)
    }

    fn notified(&mut self, session: usize) -> Vec<Notified> {
        self.node.notified(session)
    }
}

/// What each session was told in an order, and what the tables hold after it.
fn told(
    spec: &Spec,
    node: &mut Node,
    tables: &[String],
    order: Vec<Planned>,
) -> (BTreeMap<usize, Vec<Told>>, Vec<Told>) {
    let one = Spec { permutations: vec![order], ..spec.clone() };
    let mut noting = Noting {
        node,
        teardown: spec.teardown.as_deref().expect("a teardown"),
        tables,
        asked: vec![String::new(); spec.sessions.len()],
        steps: BTreeMap::new(),
        left: Vec::new(),
    };
    run(&one, &mut noting).unwrap_or_else(|e| panic!("{e}"));
    let told = (noting.steps, noting.left);
    // Some orders leave a transaction open or failed, and here others come after.
    for session in 0..spec.sessions.len() {
        node.run(Some(session), "ROLLBACK");
    }
    told
}

/// The orders of some sessions.
fn orders(sessions: &[usize]) -> Vec<Vec<usize>> {
    if sessions.is_empty() {
        return vec![Vec::new()];
    }
    let mut out = Vec::new();
    for first in sessions {
        let rest: Vec<usize> = sessions.iter().copied().filter(|s| s != first).collect();
        out.extend(orders(&rest).into_iter().map(|o| [vec![*first], o].concat()));
    }
    out
}

/// Whether a statement begins with one of some words.
fn begins(sql: &str, words: &[&str]) -> bool {
    let word = sql.trim_start().split(|c: char| !c.is_alphabetic()).next().unwrap_or("");
    words.iter().any(|w| word.eq_ignore_ascii_case(w))
}

/// Runs every order of a case, without some steps, and looks for the order of those that commit. Gives how many orders
/// there are and in how many of them all commit.
pub fn check(text: &str, without: &[&str]) -> (usize, usize) {
    let spec = Spec::parse(text).unwrap();
    let words: Vec<&str> =
        spec.setups[0].split(|c: char| !(c.is_alphanumeric() || c == '_')).collect();
    let made = words
        .windows(3)
        .filter(|w| w[0].eq_ignore_ascii_case("create") && w[1].eq_ignore_ascii_case("table"));
    let tables: Vec<String> = made.map(|w| w[2].to_lowercase()).collect();
    let mut node = Node::new(spec.sessions.len());
    // What the steps of some sessions answer one after another, by the steps.
    let mut serial: HashMap<Vec<(usize, usize)>, _> = HashMap::new();
    let (mut count, mut all) = (0, 0);
    for mut order in spec.orders() {
        order.retain(|p| !without.contains(&spec.step(p.step).name.as_str()));
        if count % RENEW == RENEW - 1 {
            node = Node::new(spec.sessions.len());
        }
        count += 1;
        let names: Vec<&str> = order.iter().map(|p| spec.step(p.step).name.as_str()).collect();
        let names = names.join(" ");
        let (steps, left) = told(&spec, &mut node, &tables, order.clone());
        let commits = |(session, told): &(&usize, &Vec<Told>)| {
            let failed = |a: &Answer| matches!(a, Answer::Failed(..));
            let ends = told.iter().any(|(sql, _)| begins(sql, &["commit"]));
            let undone = told.iter().any(|(sql, _)| begins(sql, &["abort", "rollback"]));
            let fails = told.iter().any(|(_, answers)| answers.iter().any(failed));
            (ends && !undone && !fails).then_some(**session)
        };
        let commit: Vec<usize> = steps.iter().filter_map(|s| commits(&s)).collect();
        all += usize::from(commit.len() == steps.len());
        assert!(!commit.is_empty(), "nobody commits: {names}\n{steps:#?}");
        let same = orders(&commit).into_iter().any(|sessions| {
            let of =
                |s: &usize| order.iter().filter(|p| p.step.0 == *s).cloned().collect::<Vec<_>>();
            let planned: Vec<Planned> = sessions
                .iter()
                .flat_map(of)
                .map(|p| Planned { blockers: Vec::new(), ..p })
                .collect();
            let key = planned.iter().map(|p| p.step).collect();
            let (alone, held) =
                serial.entry(key).or_insert_with(|| told(&spec, &mut node, &tables, planned));
            *held == left && commit.iter().all(|s| alone.get(s) == steps.get(s))
        });
        assert!(same, "in no order they do the same: {names}\n{steps:#?}\n{left:#?}");
    }
    (count, all)
}

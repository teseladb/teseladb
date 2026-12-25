//! The ranges and the zones of the tables on a node (039, D-265): what the administration port asks about them, and the work
//! that keeps the keys of each rule as the catalogs say, because the storage of a table changes when it is emptied and its
//! partitions come and go.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use teseladb_bson::{Document, Value};
use teseladb_io::engine::answer::channel;
use teseladb_io::engine::wait;
use teseladb_meta::command::{Group0Command, NodeState, SettingChange};
use teseladb_meta::group0::Group0Error;
use teseladb_meta::table_zones::{
    Ruled, ZoneSpan, flat, room, rule_change, rules, span_changes, spans, zone_of,
};
use teseladb_range::push::TxnView;
use teseladb_rel_core::{HashSet, Oid, Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_session::node::shared;
use teseladb_rel_session::places::{self, Covered, Place};
use teseladb_types::NodeId;

use super::cluster::leader_of;
use super::ranges::{DEADLINE, PAUSE};
use super::side::{Side, here};
use super::{now, outside};
use crate::admin::{AdminError, Answer, NodeAdmin};
use crate::admin_zones::TableOp;
use crate::catalog_ops::{CatalogAnswer, CatalogReq};
use crate::log::{Level, Pending, defer_at, json_string};
use crate::logic::{Group0View, NodeMsg};

/// How often the node looks at whether the keys of the rules changed, in microseconds.
const LOOK: i64 = 2_000_000;
/// How many times a change goes again when another one was first.
const TRIES: usize = 16;

type Settings = BTreeMap<Vec<u8>, Vec<u8>>;

/// The keys of the rules of a database, by the version of the catalogs they were read in.
type Seen = BTreeMap<u32, u64>;

/// Who keeps the keys of the rules, in one of the nodes.
#[derive(Default)]
pub(super) struct Watch {
    /// When it looks again, in microseconds.
    at: Cell<i64>,
    looking: Cell<bool>,
    /// The rules, the keys and the versions of the last time; empty when it has to look at everything.
    last: RefCell<(Settings, Seen)>,
}

impl Watch {
    /// Looks at whether the keys of the rules changed when it is time to, in the first of the nodes that are there.
    pub(super) fn look_if_due(&self, side: &Rc<Side>) {
        if self.looking.get() || now() < self.at.get() || !has_zones(side) {
            return;
        }
        self.looking.set(true);
        let side = side.clone();
        crate::engine_jobs::spawn(move || {
            if let Err(e) = side.zones.look(&side)
                && !side.node.is_stopping()
            {
                outside::log(&e);
            }
            side.zones.at.set(now() + LOOK);
            side.zones.looking.set(false);
        });
    }

    fn look(&self, side: &Rc<Side>) -> SqlResult<()> {
        let node = side.node.handle.node.0;
        if shared::first_there(&side.cluster(), &side.node.root, now())? != Some(node) {
            self.last.take();
            return Ok(());
        }
        let settings = of_zones(&settings(side)?);
        let seen = versions(side, &settings)?;
        if *self.last.borrow() == (settings.clone(), seen.clone()) {
            return Ok(());
        }
        // What it writes is read again the next time, which finds nothing to change.
        change(side, None)?;
        *self.last.borrow_mut() = (settings, seen);
        Ok(())
    }
}

/// The settings of the zones of the tables.
fn of_zones(settings: &Settings) -> Settings {
    use teseladb_meta::table_zones::{RULE_PREFIX, SPAN_PREFIX};
    let ours = |key: &[u8]| key.starts_with(RULE_PREFIX) || key.starts_with(SPAN_PREFIX);
    settings.iter().filter(|(k, _)| ours(k)).map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// Whether there is a rule or keys of one, as far as this node knows.
fn has_zones(side: &Side) -> bool {
    let settings = side.node.handle.routes.settings();
    settings.is_some_and(|s| !rules(&s).is_empty() || !spans(&s).is_empty())
}

/// The version of the catalogs of each database with a rule. One that is not there any more has none.
fn versions(side: &Rc<Side>, settings: &Settings) -> SqlResult<Seen> {
    let mut seen = Seen::new();
    let ruled: BTreeSet<u32> = rules(settings).keys().map(|of| of.database).collect();
    if ruled.is_empty() {
        return Ok(seen);
    }
    for database in places::databases(&mut || session(side))? {
        if ruled.contains(&database.0) {
            let mut s = places::inside(&mut || session(side), database)?;
            seen.insert(database.0, places::version(&mut s)?);
        }
    }
    Ok(seen)
}

fn session(side: &Rc<Side>) -> SqlResult<Session> {
    side.session().map(|(_, s)| s)
}

/// Asks core 0 of the node.
fn ask<T: Send + 'static>(
    side: &Side,
    message: impl FnOnce(teseladb_io::engine::answer::Sender<T>) -> NodeMsg,
) -> SqlResult<T> {
    let (tx, rx) = channel();
    side.ranges.tell(0, message(tx));
    let answer = side.ranges.answer(&rx, Instant::now() + DEADLINE, &|| Ok(()))?;
    answer.ok_or_else(no_answer)
}

fn no_answer() -> SqlError {
    SqlError::new(states::CANNOT_CONNECT_NOW, "the cluster did not answer: try again")
}

fn settings(side: &Side) -> SqlResult<Settings> {
    match ask(side, |tx| NodeMsg::Catalog(CatalogReq::Settings, tx))? {
        CatalogAnswer::Settings(settings) => Ok(settings),
        _ => Err(no_answer()),
    }
}

/// Changes settings together; `false` when one of them was no longer as it was read.
fn write(side: &Side, changes: Vec<SettingChange>) -> SqlResult<bool> {
    match ask(side, |tx| NodeMsg::Catalog(CatalogReq::SetSettings(changes), tx))? {
        CatalogAnswer::Done(_) => Ok(true),
        CatalogAnswer::Refused(Group0Error::SettingConflict) => Ok(false),
        CatalogAnswer::Refused(e) => {
            Err(SqlError::internal(format!("the zones could not be changed: {e:?}")))
        }
        _ => Err(no_answer()),
    }
}

/// The keys of the rules as the catalogs say now, each with the relation of its rule.
struct Found {
    keys: Vec<(Ruled, Covered)>,
    /// The rules of relations that are not there any more.
    gone: Vec<Ruled>,
}

fn found(side: &Rc<Side>, rules: &BTreeMap<Ruled, String>) -> SqlResult<Found> {
    let mut found = Found { keys: Vec::new(), gone: Vec::new() };
    if rules.is_empty() {
        return Ok(found);
    }
    let there: HashSet<Oid> = places::databases(&mut || session(side))?.into_iter().collect();
    let mut by_database: BTreeMap<u32, Vec<Oid>> = BTreeMap::new();
    for of in rules.keys() {
        by_database.entry(of.database).or_default().push(Oid(of.relation));
    }
    for (database, relations) in by_database {
        let of = |relation: Oid| Ruled { database, relation: relation.0 };
        if !there.contains(&Oid(database)) {
            found.gone.extend(relations.into_iter().map(of));
            continue;
        }
        let mut s = places::inside(&mut || session(side), Oid(database))?;
        let (keys, gone) = places::covered(&mut s, &relations)?;
        found.keys.extend(keys.into_iter().map(|covered| (of(covered.rule), covered)));
        found.gone.extend(gone.into_iter().map(of));
    }
    Ok(found)
}

impl Found {
    /// The keys without two that share one, each with what `name` says of its rule.
    fn flat(&self, name: impl Fn(Ruled) -> String) -> Vec<ZoneSpan> {
        let (mut tables, mut indexes) = (Vec::new(), Vec::new());
        for (rule, Covered { start, end, is_index, .. }) in &self.keys {
            let to = if *is_index { &mut indexes } else { &mut tables };
            to.push(ZoneSpan { start: start.clone(), end: end.clone(), zone: name(*rule) });
        }
        flat(tables, indexes)
    }
}

/// Gives a rule to a relation or takes it from it, when it is asked for, and leaves the keys of all the rules as the
/// catalogs say. A rule of a relation that is not there any more goes.
fn change(side: &Rc<Side>, asked: Option<(Ruled, Option<&str>)>) -> SqlResult<()> {
    for _ in 0..TRIES {
        let settings = settings(side)?;
        let mut wanted = rules(&settings);
        let mut changes = Vec::new();
        if let Some((of, zone)) = asked {
            changes.extend(rule_change(&settings, of, zone));
            match zone {
                Some(zone) => wanted.insert(of, zone.to_owned()),
                None => wanted.remove(&of),
            };
        }
        let found = found(side, &wanted)?;
        let gone = found.gone.iter().filter(|of| asked.is_none_or(|(asked, _)| asked != **of));
        changes.extend(gone.filter_map(|of| rule_change(&settings, *of, None)));
        let zone = |of: Ruled| wanted.get(&of).cloned().unwrap_or_default();
        changes.extend(span_changes(&settings, &found.flat(zone)));
        if changes.is_empty() || write(side, changes)? {
            return Ok(());
        }
        wait::sleep(PAUSE);
    }
    Err(SqlError::new(states::OBJECT_IN_USE, "the zones change all the time: try again"))
}

/// Answers what the administration port asks about a table, for the role `caller` (`None`: a node of the cluster, or a port
/// without TLS).
pub(crate) fn run(node: &NodeAdmin, op: &TableOp, caller: Option<&str>) -> Answer {
    let side = here()
        .ok_or_else(|| AdminError::unavailable("this node does not have the port of SQL open"))?;
    if !side.node.ready.load(Ordering::Acquire) {
        return Err(AdminError::unavailable("the database system is starting up"));
    }
    let done = match op {
        TableOp::Ranges(table) => ranges_of(&side, table),
        TableOp::Split { table, at } => match cut(&side, table, at) {
            Ok((command, done)) => return node.group0(command).map(|()| done),
            Err(e) => Err(e),
        },
        TableOp::Set { table, zone } => set(&side, table, zone),
        TableOp::Unset(table) => unset(&side, table),
        TableOp::List => list(&side),
    };
    let done = done.map_err(|e| said(&e));
    if let TableOp::Set { table, .. } | TableOp::Unset(table) = op {
        defer_at(Level::Info, audit_line(table, op, caller, &done));
    }
    done
}

/// How the port says an error of SQL.
fn said(e: &SqlError) -> AdminError {
    let missing: [SqlState; 3] =
        [states::UNDEFINED_DATABASE, states::UNDEFINED_SCHEMA, states::UNDEFINED_TABLE];
    let later: [SqlState; 4] = [
        states::CANNOT_CONNECT_NOW,
        states::ADMIN_SHUTDOWN,
        states::INTERNAL_ERROR,
        states::OBJECT_IN_USE,
    ];
    let status = match e.code {
        code if missing.contains(&code) => 404,
        code if later.contains(&code) => 503,
        _ => 400,
    };
    AdminError { status, message: e.message.clone() }
}

/// The line of the log for who changed the zone of a table and how it went.
fn audit_line(table: &str, op: &TableOp, caller: Option<&str>, done: &Answer) -> Pending {
    let zone = match op {
        TableOp::Set { zone, .. } => Some(zone.as_str()),
        _ => None,
    };
    let result = done.as_ref().map_or_else(|e| e.message.as_str(), |_| "ok");
    let mut attr = String::from("{");
    for (name, value) in
        [("user", caller), ("table", Some(table)), ("zone", zone), ("result", Some(result))]
    {
        if attr.len() > 1 {
            attr.push(',');
        }
        json_string(&mut attr, name);
        attr.push(':');
        match value {
            Some(value) => json_string(&mut attr, value),
            None => attr.push_str("null"),
        }
    }
    attr.push('}');
    Pending { id: 0, msg: "The zone of a table is changed".to_owned(), attr }
}

fn number(n: u64) -> Value {
    Value::Int64(i64::try_from(n).unwrap_or(i64::MAX))
}

fn find(side: &Rc<Side>, table: &str) -> SqlResult<(Session, Place)> {
    places::find(&mut || session(side), table)
}

fn text(value: Option<String>) -> Value {
    value.map_or(Value::Null, Value::String)
}

/// The later of two first keys.
fn later<'a>(a: &'a [u8], b: &'a [u8]) -> &'a [u8] {
    a.max(b)
}

/// The earlier of the end of a range, which may have none, and that of some rows.
fn earlier<'a>(range: &'a [u8], rows: &'a [u8]) -> &'a [u8] {
    if range.is_empty() { rows } else { range.min(rows) }
}

/// The ranges with rows of a table or entries of an index, or of its partitions.
fn ranges_of(side: &Rc<Side>, table: &str) -> SqlResult<Document> {
    let (mut s, place) = find(side, table)?;
    let entries = side.node.handle.routes.entries();
    let cluster = side.cluster();
    let mut found = Vec::new();
    for shape in places::shapes(&mut s, &place)? {
        for range in &entries {
            let start = later(&range.start, &shape.start);
            let end = earlier(&range.end, &shape.end);
            if start >= end {
                continue;
            }
            let held = cluster.held((start, end), &TxnView::default())?;
            let voters = range.voters.iter().map(|n| number(n.0)).collect();
            let mut line = Document::new()
                .with("_id", number(range.group.0))
                .with("table", shape.name.as_str())
                .with("start", text(places::bound(&mut s, &shape, &range.start)?));
            // An empty end is after every key.
            let last = if range.end.is_empty() { &shape.end } else { &range.end };
            line.push("end", text(places::bound(&mut s, &shape, last)?));
            line.push("bytes", number(held.bytes));
            line.push("voters", Value::Array(voters));
            line.push("leaderHint", leader_of(range).map_or(Value::Null, number));
            found.push(Value::Document(line));
        }
    }
    Ok(Document::new().with("ranges", Value::Array(found)))
}

fn invalid(message: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

/// The split of the range of a table that has the row of some values.
fn cut(side: &Rc<Side>, table: &str, at: &str) -> SqlResult<(Group0Command, Document)> {
    let (mut s, place) = find(side, table)?;
    if place.is_partitioned() {
        let name = &place.name;
        return Err(invalid(format!("{name} has its rows in its partitions: name one of them")));
    }
    let shapes = places::shapes(&mut s, &place)?;
    let shape = shapes.first().ok_or_else(|| invalid(format!("{} has no rows", place.name)))?;
    let key = places::key_of(&mut s, shape, at)?;
    let range = side.node.handle.routes.lookup(&key).ok_or_else(no_answer)?;
    let shown = places::bound(&mut s, shape, &key)?.unwrap_or_default();
    if range.start == key {
        return Err(invalid(format!("a range begins at {shown} already")));
    }
    let done = Document::new().with("range", number(range.group.0)).with("at", shown);
    Ok((Group0Command::SplitRange { group: range.group, at: key }, done))
}

fn ruled(place: &Place) -> Ruled {
    Ruled { database: place.database.0, relation: place.relation.0 }
}

fn set(side: &Rc<Side>, table: &str, zone: &str) -> SqlResult<Document> {
    let (mut s, place) = find(side, table)?;
    places::check_zone(&mut s, &place)?;
    drop(s);
    let view: Group0View = ask(side, NodeMsg::View)?;
    let all = side.node.handle.routes.tags();
    let tags = in_use(&view).map(|n| all.get(&n).map(Vec::as_slice).unwrap_or_default());
    let room = room(&settings(side)?, tags, zone);
    if !room.is_enough() {
        let (has, wants) = (room.has, room.wants);
        let nodes = if has == 1 { "node" } else { "nodes" };
        return Err(invalid(format!(
            "zone \"{zone}\" has {has} {nodes} and each range has {wants} replicas"
        )));
    }
    change(side, Some((ruled(&place), Some(zone))))?;
    Ok(Document::new().with("ok", 1.0).with("table", place.name).with("zone", zone))
}

/// The nodes that take replicas and vote.
fn in_use(view: &Group0View) -> impl Iterator<Item = NodeId> + '_ {
    let active = view.node_states.iter().filter(|(_, state)| *state == NodeState::Active);
    active.map(|(node, _)| *node).filter(|node| !view.non_voting.contains(node))
}

fn unset(side: &Rc<Side>, table: &str) -> SqlResult<Document> {
    let (_, place) = find(side, table)?;
    let of = ruled(&place);
    if !rules(&settings(side)?).contains_key(&of) {
        return Err(invalid(format!("{} has no zone of its own", place.name)));
    }
    change(side, Some((of, None)))?;
    Ok(Document::new().with("ok", 1.0).with("table", place.name))
}

/// The rules, and whether the replicas of every range with keys of each one are in its zone.
fn list(side: &Rc<Side>) -> SqlResult<Document> {
    let rules = rules(&settings(side)?);
    // The keys that each rule stands for, once those of the indexes with their own are out.
    let order: Vec<Ruled> = rules.keys().copied().collect();
    let place = |of: Ruled| order.binary_search(&of).unwrap_or_default().to_string();
    let keys = found(side, &rules)?.flat(place);
    let routes = &side.node.handle.routes;
    let (tags, entries) = (routes.tags(), routes.entries());
    let mut lines = Vec::new();
    for (at, (of, zone)) in rules.iter().enumerate() {
        let mut s = places::inside(&mut || session(side), Oid(of.database))?;
        // One that went a moment ago is still among the rules.
        let Some(name) = places::name_of(&mut s, Oid(of.relation))? else { continue };
        let at = at.to_string();
        let in_zone =
            |node: &NodeId| tags.get(node).is_some_and(|tags| zone_of(tags) == Some(zone.as_str()));
        let met = keys.iter().filter(|span| span.zone == at).all(|span| {
            let theirs = entries
                .iter()
                .filter(|range| later(&range.start, &span.start) < earlier(&range.end, &span.end));
            theirs
                .into_iter()
                .all(|range| range.voters.iter().chain(&routes.learners(range.group)).all(in_zone))
        });
        let line = Document::new().with("table", name).with("zone", zone.as_str());
        lines.push(Value::Document(line.with("met", met)));
    }
    Ok(Document::new().with("zones", Value::Array(lines)))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn an_error_says_whether_to_ask_again() {
        for (code, status) in [
            (states::UNDEFINED_TABLE, 404),
            (states::UNDEFINED_DATABASE, 404),
            (states::CANNOT_CONNECT_NOW, 503),
            (states::SYNTAX_ERROR, 400),
            (states::INVALID_PARAMETER_VALUE, 400),
        ] {
            let e = said(&SqlError::new(code, "why"));
            assert_eq!((e.status, e.message.as_str()), (status, "why"));
        }
    }

    #[test]
    fn the_log_says_who_changed_what() {
        let op = TableOp::Set { table: "a.b.c".into(), zone: "eu".into() };
        let done = Ok(Document::new());
        assert_eq!(
            audit_line("a.b.c", &op, Some("ann"), &done).attr,
            r#"{"user":"ann","table":"a.b.c","zone":"eu","result":"ok"}"#
        );
        let failed = Err(AdminError::bad("no"));
        let op = TableOp::Unset("a.b.c".into());
        assert_eq!(
            audit_line("a.b.c", &op, None, &failed).attr,
            r#"{"user":null,"table":"a.b.c","zone":null,"result":"no"}"#
        );
    }

    #[test]
    fn an_index_with_a_rule_is_out_of_the_keys_of_its_table() {
        let table = Ruled { database: 1, relation: 2 };
        let index = Ruled { database: 1, relation: 3 };
        let covered = |rule: Ruled, is_index, start: u8, end: u8| {
            let (start, end) = (vec![start], vec![end]);
            (rule, Covered { rule: Oid(rule.relation), is_index, start, end })
        };
        let keys = vec![covered(table, false, 1, 9), covered(index, true, 4, 5)];
        let flat = Found { keys, gone: vec![] }.flat(|of| of.relation.to_string());
        let shown: Vec<_> = flat.iter().map(|s| (s.start[0], s.end[0], s.zone.as_str())).collect();
        assert_eq!(shown, [(1, 4, "2"), (4, 5, "3"), (5, 9, "2")]);
    }
}

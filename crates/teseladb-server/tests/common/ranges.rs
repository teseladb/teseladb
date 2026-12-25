//! What `teseladb admin` says and does with the ranges of a cluster and of its tables. A file declares it with
//! `#[path = "common/ranges.rs"] mod ranges;`.

// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use std::thread::sleep;
use std::time::{Duration, Instant};

use teseladb_bson::{Document, Value, extjson};
use teseladb_keys::space;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_router::table::RouteEntry;

/// What a range may take to be cut or to change its core.
const SETTLED: Duration = Duration::from_secs(30);

/// Runs `teseladb admin --node <at> <args>`: exit code, standard output and error.
pub fn admin(at: &str, args: &[&str]) -> (i32, String, String) {
    let argv: Vec<String> =
        ["admin", "--node", at].iter().chain(args).map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// A range as Group 0 has it, and how many cores of the node that says it run a replica.
#[derive(Clone, Debug)]
pub struct Range {
    pub id: u64,
    pub start: String,
    pub core: u16,
    pub voters: Vec<u64>,
    pub replicas_here: usize,
}

/// The ranges that a `teseladb admin` command lists, or its error.
fn listed(at: &str, args: &[&str]) -> Result<Vec<Document>, String> {
    let (code, out, err) = admin(at, &[&["--format", "json"][..], args].concat());
    if code != 0 {
        return Err(err);
    }
    let doc = extjson::parse(out.trim()).map_err(|e| format!("{e:?}: {out}"))?;
    let Some(Value::Array(all)) = doc.get("ranges") else { return Err(out) };
    let each = |v: &Value| match v {
        Value::Document(d) => Ok(d.clone()),
        other => Err(format!("{other:?}")),
    };
    all.iter().map(each).collect()
}

fn number(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Int64(n)) => u64::try_from(*n).unwrap(),
        Some(Value::Int32(n)) => u64::try_from(*n).unwrap(),
        other => panic!("{other:?}"),
    }
}

fn items(value: Option<&Value>) -> &[Value] {
    match value {
        Some(Value::Array(all)) => all,
        other => panic!("{other:?}"),
    }
}

/// The ranges of the cluster as the node at `at` has them.
pub fn all(at: &str) -> Result<Vec<Range>, String> {
    let range = |d: &Document| Range {
        id: number(d.get("_id")),
        start: d.get("start").map_or_else(String::new, |s| match s {
            Value::String(text) => text.clone(),
            other => panic!("{other:?}"),
        }),
        core: u16::try_from(number(d.get("core"))).unwrap(),
        voters: items(d.get("voters")).iter().map(|v| number(Some(v))).collect(),
        replicas_here: items(d.get("replicas")).len(),
    };
    Ok(listed(at, &["ranges"])?.iter().map(range).collect())
}

/// The core of a range.
pub fn core_of(at: &str, id: u64) -> Option<u16> {
    all(at).ok()?.iter().find(|r| r.id == id).map(|r| r.core)
}

/// A table as `teseladb admin` names it.
pub fn whole(table: &str) -> String {
    format!("{PRODUCT_LOWER}.public.{table}")
}

/// The ranges that hold rows of a table, in the order of its key.
pub fn of_table(at: &str, table: &str) -> Result<Vec<u64>, String> {
    let found = listed(at, &["ranges", "--table", &whole(table)])?;
    Ok(found.iter().map(|d| number(d.get("_id"))).collect())
}

/// Where each range of a table begins and ends, by the values of its key: none before its first row and after its last.
pub fn bounds_of_table(at: &str, table: &str) -> Result<Vec<[Option<String>; 2]>, String> {
    let bound = |d: &Document, field: &str| match d.get(field) {
        Some(Value::String(at)) => Some(at.clone()),
        _ => None,
    };
    let found = listed(at, &["ranges", "--table", &whole(table)])?;
    Ok(found.iter().map(|d| ["start", "end"].map(|f| bound(d, f))).collect())
}

/// Asks to move a range to another core of its nodes; what the command answered.
pub fn relocate(at: &str, id: u64, core: u16) -> (i32, String, String) {
    admin(at, &["range", "relocate", &id.to_string(), "--core", &core.to_string()])
}

/// Cuts a table at some values of its key, one after the other.
pub fn cut(at: &str, table: &str, keys: &[&str]) {
    for key in keys {
        // A range that is still splitting answers that it is busy, which a client tries again.
        let mut last = String::new();
        let end = Instant::now() + SETTLED;
        while !matches!(bounds_of_table(at, table), Ok(all) if all.iter().any(|b| b[0].as_deref() == Some(key)))
        {
            assert!(Instant::now() < end, "{table} was not cut at {key}: {last}");
            last = admin(at, &["range", "split", "--table", &whole(table), "--at", key]).2;
            sleep(Duration::from_millis(50));
        }
    }
}

/// Puts the ranges of a table on the cores 0, 1, 2… of the node at `at`, up to `cores`, as many as it can.
pub fn spread(at: &str, table: &str, cores: u16) {
    for (i, id) in of_table(at, table).unwrap().into_iter().enumerate() {
        let core = u16::try_from(i).unwrap() % cores;
        let mut last = String::new();
        let end = Instant::now() + SETTLED;
        while core_of(at, id) != Some(core) {
            assert!(Instant::now() < end, "the range {id} did not go to {core}: {last}");
            last = relocate(at, id, core).2;
            sleep(Duration::from_millis(50));
        }
    }
}

/// Those of `ranges` that hold SQL.
pub fn relational(ranges: Vec<RouteEntry>) -> Vec<RouteEntry> {
    ranges.into_iter().filter(|r| r.start.first() == Some(&space::RELATIONAL)).collect()
}

/// Whether `ranges` cover all the space of SQL, one after the other.
pub fn cover_sql(ranges: &[RouteEntry]) -> bool {
    let chained = ranges.windows(2).all(|w| w[0].end == w[1].start);
    let first = ranges.first().is_some_and(|r| r.start == teseladb_meta::bootstrap::SQL_START);
    let last = ranges.last().is_some_and(|r| r.end == teseladb_meta::bootstrap::SQL_END);
    chained && first && last
}

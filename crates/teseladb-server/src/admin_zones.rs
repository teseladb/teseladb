//! `teseladb admin` for the ranges and the zone of a table (039, D-265, contract `backup-admin.md`): the routes of the
//! administration port, which [`crate::rel::zones`] answers, and the part of the command line.

use std::fmt::Write as _;

use teseladb_bson::{Document, Value};

use crate::admin::{AdminError, Answer, RANGES, component, json};
use crate::admin_http::{HttpRequest, HttpResponse, Method};

/// `GET`: the rules. `POST /admin/zones/set?table=&zone=` and `POST /admin/zones/unset?table=` change one.
pub const ZONES: &str = "/admin/zones";
const SET: &str = "/admin/zones/set";
const UNSET: &str = "/admin/zones/unset";
/// `POST ?table=`, with the values of the key in the body.
const SPLIT: &str = "/admin/ranges/split";

/// What is asked about a table, written `database.schema.name`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableOp {
    /// `ranges --table <table>`.
    Ranges(String),
    /// `range split --table <table> --at '(<values>)'`.
    Split {
        /// The table.
        table: String,
        /// The values of the key, as a row of SQL.
        at: String,
    },
    /// `zone set --table <table> --zone <zone>`.
    Set {
        /// The table.
        table: String,
        /// The zone.
        zone: String,
    },
    /// `zone unset --table <table>`.
    Unset(String),
    /// `zone list`.
    List,
}

/// Whether the words and the options of `teseladb admin` ask about a table.
pub fn is_one(words: &[&str], opts: &[(String, String)]) -> bool {
    let has_table = opts.iter().any(|(name, _)| name == "table");
    matches!(words, ["zone", ..] | ["range", "split"]) || (has_table && *words == ["ranges"])
}

/// The words and options of one of them.
///
/// # Errors
///
/// They are not of one, or something is missing.
pub fn parse(words: &[&str], opts: &[(String, String)]) -> Result<TableOp, String> {
    let line = words.join(" ");
    let allowed: &[&str] = match words {
        ["ranges"] | ["zone", "unset"] => &["table"],
        ["range", "split"] => &["table", "at"],
        ["zone", "set"] => &["table", "zone"],
        ["zone", "list"] => &[],
        _ => return Err(format!("not a subcommand: {line} (zone set, zone unset or zone list)")),
    };
    if let Some((name, _)) = opts.iter().find(|(name, _)| !allowed.contains(&name.as_str())) {
        return Err(format!("--{name} does not go with this subcommand"));
    }
    let need = |name: &str| {
        let found = opts.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        found.ok_or_else(|| format!("{line} needs --{name}"))
    };
    Ok(match words {
        ["ranges"] => TableOp::Ranges(need("table")?),
        ["range", "split"] => TableOp::Split { table: need("table")?, at: need("at")? },
        ["zone", "set"] => TableOp::Set { table: need("table")?, zone: need("zone")? },
        ["zone", "unset"] => TableOp::Unset(need("table")?),
        _ => TableOp::List,
    })
}

/// The request that `teseladb admin` sends: method, target and body.
pub fn request(op: &TableOp) -> (Method, String, String) {
    let on = |path: &str, table: &str| format!("{path}?table={}", component(table));
    match op {
        TableOp::Ranges(table) => (Method::Get, on(RANGES, table), String::new()),
        TableOp::Split { table, at } => (Method::Post, on(SPLIT, table), at.clone()),
        TableOp::Set { table, zone } => {
            let target = format!("{}&zone={}", on(SET, table), component(zone));
            (Method::Post, target, String::new())
        }
        TableOp::Unset(table) => (Method::Post, on(UNSET, table), String::new()),
        TableOp::List => (Method::Get, ZONES.to_owned(), String::new()),
    }
}

/// The answer of the port when the request is one of these.
pub fn route(req: &HttpRequest, run: impl FnOnce(TableOp) -> Answer) -> Option<HttpResponse> {
    let path = req.path.as_str();
    let is_get = match path {
        // Without a table it is the list of all.
        RANGES if req.param("table").is_some() => true,
        ZONES => true,
        SPLIT | SET | UNSET => false,
        _ => return None,
    };
    if is_get != (req.method == Method::Get) {
        return Some(HttpResponse::text(405, ""));
    }
    let need = |name: &str| {
        let value = req.param(name).filter(|v| !v.is_empty()).map(str::to_owned);
        value.ok_or_else(|| AdminError::bad(format!("{name} is missing")))
    };
    let op = || {
        Ok(match path {
            ZONES => TableOp::List,
            SPLIT => {
                let at = String::from_utf8(req.body.clone())
                    .map_err(|_| AdminError::bad("the values are not UTF-8"))?;
                TableOp::Split { table: need("table")?, at }
            }
            SET => TableOp::Set { table: need("table")?, zone: need("zone")? },
            UNSET => TableOp::Unset(need("table")?),
            _ => TableOp::Ranges(need("table")?),
        })
    };
    Some(json(op().and_then(run)))
}

/// The answer as text: a line for each range or each rule, or what changed.
pub fn text(op: &TableOp, doc: Option<&Document>) -> String {
    let show = |d: &Document, field: &str| match d.get(field) {
        Some(Value::String(text)) => text.clone(),
        other => other.map_or_else(String::new, crate::admin_fields::show),
    };
    let list = |field: &str| match doc.and_then(|d| d.get(field)) {
        Some(Value::Array(all)) => all.as_slice(),
        _ => &[],
    };
    let documents = |field: &str| {
        list(field).iter().filter_map(|v| match v {
            Value::Document(d) => Some(d.clone()),
            _ => None,
        })
    };
    let mut out = String::new();
    match op {
        TableOp::Ranges(_) => {
            for r in documents("ranges") {
                let bound = |field: &str, none: &str| match r.get(field) {
                    Some(Value::String(at)) => at.clone(),
                    _ => none.to_owned(),
                };
                let _ = writeln!(
                    out,
                    "{}\t{}\t[{}, {})\t{} bytes\tvoters {}\tleader {}",
                    show(&r, "_id"),
                    show(&r, "table"),
                    bound("start", "first"),
                    bound("end", "last"),
                    show(&r, "bytes"),
                    show(&r, "voters"),
                    show(&r, "leaderHint"),
                );
            }
        }
        TableOp::Split { .. } => {
            let said = |field: &str| doc.map_or_else(String::new, |d| show(d, field));
            let _ = writeln!(out, "range {} splits at {}", said("range"), said("at"));
        }
        TableOp::Set { table, zone } => {
            let _ = writeln!(out, "the replicas of {table} go to zone {zone}");
        }
        TableOp::Unset(table) => {
            let _ = writeln!(out, "{table} has no zone");
        }
        TableOp::List => {
            for rule in documents("zones") {
                let is_met = rule.get("met") == Some(&Value::Boolean(true));
                let state = if is_met { "met" } else { "moving" };
                let _ = writeln!(out, "{}\t{}\t{state}", show(&rule, "table"), show(&rule, "zone"));
            }
        }
    }
    out
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn opts(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    /// What the port understands of a target and a body.
    fn asked(method: Method, target: &str, body: &str) -> Result<TableOp, u16> {
        let name = if method == Method::Get { "GET" } else { "POST" };
        let text = format!(
            "{name} {target} HTTP/1.1\r\nHost: node\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let read = crate::admin_http::parse_request(text.as_bytes()).unwrap().unwrap();
        let mut found = None;
        let answer = route(&read, |op| {
            found = Some(op);
            Ok(Document::new())
        });
        found.ok_or(answer.map_or(0, |a| a.status))
    }

    #[test]
    fn each_order_reaches_the_node_as_it_was_written() {
        let table = "app.\"My Schema\".\"a&b=ñ\"";
        for (words, options, op) in [
            (&["ranges"][..], vec![("table", table)], TableOp::Ranges(table.into())),
            (
                &["range", "split"],
                vec![("table", table), ("at", "(5, 'é')")],
                TableOp::Split { table: table.into(), at: "(5, 'é')".into() },
            ),
            (
                &["zone", "set"],
                vec![("table", table), ("zone", "eu west&1")],
                TableOp::Set { table: table.into(), zone: "eu west&1".into() },
            ),
            (&["zone", "unset"], vec![("table", table)], TableOp::Unset(table.into())),
            (&["zone", "list"], vec![], TableOp::List),
        ] {
            let options = opts(&options);
            assert!(is_one(words, &options), "{words:?}");
            assert_eq!(parse(words, &options), Ok(op.clone()));
            let (method, target, body) = request(&op);
            assert_eq!(asked(method, &target, &body), Ok(op));
        }
        assert!(!is_one(&["ranges"], &[]) && !is_one(&["range", "split", "7"], &[]));
    }

    #[test]
    fn what_is_missing_or_does_not_go_is_said() {
        for (words, options, said) in [
            (&["zone"][..], vec![], "not a subcommand: zone (zone set, zone unset or zone list)"),
            (&["zone", "set"], vec![("table", "a.b.c")], "zone set needs --zone"),
            (&["zone", "unset"], vec![], "zone unset needs --table"),
            (&["zone", "list"], vec![("table", "x")], "--table does not go with this subcommand"),
            (&["range", "split"], vec![("table", "a.b.c")], "range split needs --at"),
            (
                &["ranges"],
                vec![("table", "a.b.c"), ("collection", "a.b")],
                "--collection does not go with this subcommand",
            ),
        ] {
            assert_eq!(parse(words, &opts(&options)), Err(said.to_owned()));
        }
        for (method, target, status) in [
            (Method::Get, "/admin/zones/set?table=a&zone=b", 405),
            (Method::Get, "/admin/ranges/split?table=a", 405),
            (Method::Post, ZONES, 405),
            (Method::Post, "/admin/zones/set?table=a", 400),
            (Method::Post, "/admin/zones/unset", 400),
            (Method::Get, "/admin/ranges?table=", 400),
            // Those of the whole cluster.
            (Method::Get, RANGES, 0),
            (Method::Post, "/admin/ranges/7/split", 0),
        ] {
            assert_eq!(asked(method, target, ""), Err(status), "{target}");
        }
    }

    #[test]
    fn the_answers_have_a_line_for_each_thing() {
        let range = Document::new()
            .with("_id", Value::Int64(7))
            .with("table", "app.public.t")
            .with("start", Value::Null)
            .with("end", "(5, 'a')")
            .with("bytes", Value::Int64(1200))
            .with("voters", Value::Array(vec![Value::Int64(1), Value::Int64(2)]))
            .with("leaderHint", Value::Int64(2));
        let ranges = Document::new().with("ranges", Value::Array(vec![Value::Document(range)]));
        let said = text(&TableOp::Ranges("app.public.t".into()), Some(&ranges));
        let start = "7\tapp.public.t\t[first, (5, 'a'))\t1200 bytes\tvoters ";
        assert!(said.starts_with(start) && said.ends_with("\tleader 2\n"), "{said}");
        let rule = |met: bool| {
            let rule = Document::new().with("table", "app.public.t").with("zone", "eu");
            Value::Document(rule.with("met", met))
        };
        let rules = Document::new().with("zones", Value::Array(vec![rule(true), rule(false)]));
        let lines = "app.public.t\teu\tmet\napp.public.t\teu\tmoving\n";
        assert_eq!(text(&TableOp::List, Some(&rules)), lines);
        let split = Document::new().with("range", Value::Int64(7)).with("at", "(5)");
        let op = TableOp::Split { table: "a.b.c".into(), at: "(5)".into() };
        assert_eq!(text(&op, Some(&split)), "range 7 splits at (5)\n");
        let set = TableOp::Set { table: "a.b.c".into(), zone: "eu".into() };
        assert_eq!(text(&set, None), "the replicas of a.b.c go to zone eu\n");
        assert_eq!(text(&TableOp::Unset("a.b.c".into()), None), "a.b.c has no zone\n");
    }
}

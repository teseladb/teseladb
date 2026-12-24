//! The identifiers of commands (028 FR-009). `data/query_ids.sql` has commands of the battery after the identifier the
//! reference gave each of them in `pg_stat_activity`.

use teseladb_rel_nodes::{CmdType, Query};
use teseladb_rel_parse::jumble::jumble_query;
use teseladb_rel_parse::{RawParseMode, parse, raw_parse};
use teseladb_rel_testkit::Kit;

const CASES: &str = include_str!("data/query_ids.sql");

#[test]
fn a_command_has_the_identifier_of_the_reference() {
    let mut kit = Kit::new(&[]);
    let mut count = 0;
    let mut wrong = Vec::new();
    for case in CASES.split("\n== ").map(|c| c.strip_prefix("== ").unwrap_or(c)) {
        let (expected, text) = case.split_once('\n').unwrap();
        assert_eq!(raw_parse(&kit.session, text, RawParseMode::Default).unwrap().len(), 1);
        let raw = parse(&mut kit.session, text).unwrap().remove(0);
        let command_type = CmdType::CmdUtility;
        let mut query = Query { command_type, utility_stmt: raw.stmt, ..Query::default() };
        jumble_query(&kit.session, &mut query).unwrap();
        if query.query_id.to_string() != expected {
            wrong.push(format!("{} {expected} {text}", query.query_id));
        }
        count += 1;
    }
    assert!(wrong.is_empty(), "{} of {count}\n{}", wrong.len(), wrong.join("\n"));
    assert!(count > 200, "{count}");
}

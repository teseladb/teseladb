//! The end of the analysis. The trees themselves are compared with those of the reference in `tests/analysed_trees.rs`.

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_nodes::pipeline::ParamTypes;
use teseladb_rel_nodes::{CmdType, Query};

use super::{analyze, sub_analyze, transform};
use crate::analyze::state::ParseState;
use crate::analyze::testing::kit;
use crate::jumble::{JumbleState, QueryIds};
use crate::parse;

/// What was told of each query: its text, its place in it and its identifier.
#[derive(Default)]
struct Told(Vec<(String, i32, i32, i64)>);

fn tell(s: &mut Session, query: &mut Query, text: &str, _: Option<&JumbleState>) -> SqlResult<()> {
    let told = (text.to_owned(), query.stmt_location, query.stmt_len, query.query_id);
    s.slot::<Told>().0.push(told);
    Ok(())
}

fn analyze_all(s: &mut Session, text: &str) -> Vec<Query> {
    let all = parse(s, text).unwrap();
    all.iter().map(|raw| analyze(s, raw, text, &mut ParamTypes::default()).unwrap()).collect()
}

#[test]
fn whoever_wants_the_queries_is_told_of_each_with_its_place_in_the_whole_text() {
    let mut kit = kit();
    let s = &mut kit.session;
    *s.slot::<QueryIds>() = QueryIds { wanted: true, after: Some(tell) };
    let text = "select 1; select 1, 2;";
    let made = analyze_all(s, text);
    let (first, second) = (made[0].query_id, made[1].query_id);
    assert!(first != 0 && second != 0 && first != second);
    // The places are those the reference writes for this text.
    let expected = [(text.to_owned(), 0, 8, first), (text.to_owned(), 10, 11, second)];
    assert_eq!(s.slot::<Told>().0, expected);
}

#[test]
fn a_query_has_no_identifier_if_nobody_wants_it() {
    let mut kit = kit();
    let s = &mut kit.session;
    assert_eq!(analyze_all(s, "select 1")[0].query_id, 0);
    s.guc.set("compute_query_id", "on");
    assert_ne!(analyze_all(s, "select 1")[0].query_id, 0);
}

#[test]
fn only_a_statement_of_its_own_changes_data_in_its_with() {
    let mut kit = kit();
    let s = &mut kit.session;
    // The body of a function can have it, and what is inside another statement cannot.
    let text = "with u as (delete from pg_am returning oid) select oid from u";
    let raw = parse(s, text).unwrap().remove(0).stmt.unwrap();
    let state = || ParseState { text: Some(text), ..ParseState::default() };
    let query = transform(s, &mut state(), raw.clone()).unwrap();
    assert!(query.command_type == CmdType::CmdSelect && query.has_modifying_cte);
    let error = sub_analyze(s, &mut state(), raw, None, false, true).unwrap_err();
    let message = "WITH clause containing a data-modifying statement must be at the top level";
    assert_eq!(error.message, message);
}

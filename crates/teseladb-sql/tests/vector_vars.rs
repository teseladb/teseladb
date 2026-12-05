//! The variables of a session that steer the search of a vector index (026 FR-053, contracts/sql-vector.md):
//! `vector_index_scan`, `vector_candidates` and `vector_read_at`, with their defaults, the values they take, and the
//! options of the planner they give a statement.

use teseladb_sql::catalog::StatementCatalog;
use teseladb_sql::session::{Answer, Session};
use teseladb_sql::vars::{VECTOR_CANDIDATES, VECTOR_INDEX_SCAN, VECTOR_READ_AT, Vars};
use teseladb_sqlplan::common::config::ConfigOptions;

fn run(session: &mut Session, sql: &str) -> Result<Answer, String> {
    let statement = session.analyse(sql).map_err(|e| e.to_string())?.remove(0);
    session.run(&statement, &StatementCatalog::new("shop"), &[]).map_err(|e| e.to_string())
}

fn options(vars: &Vars) -> ConfigOptions {
    let mut options = ConfigOptions::default();
    vars.planner_options(&mut options).expect("the options");
    options
}

#[test]
fn the_defaults_search_the_index_with_ten_candidates_per_row_at_the_latest_mark() {
    let vars = Vars::default();
    assert_eq!(vars.get(VECTOR_INDEX_SCAN), Some("on"));
    assert_eq!(vars.get(VECTOR_CANDIDATES), Some("0"));
    assert_eq!(vars.get(VECTOR_READ_AT), Some("latest"));
    let options = options(&vars);
    assert!(options.optimizer.vector_index_scan);
    assert_eq!(options.optimizer.vector_candidates, 0);
}

#[test]
fn set_turns_the_search_off_and_sets_the_candidates() {
    let mut session = Session::new(Vars::default());
    run(&mut session, "SET vector_index_scan = off").expect("set");
    run(&mut session, "SET vector_candidates = 150").expect("set");
    run(&mut session, "SET vector_read_at = 'indexed'").expect("set");
    let options = options(session.vars());
    assert!(!options.optimizer.vector_index_scan);
    assert_eq!(options.optimizer.vector_candidates, 150);
    assert_eq!(session.vars().get(VECTOR_READ_AT), Some("indexed"));
    run(&mut session, "SET vector_index_scan = 'ON'").expect("set");
    assert!(options_of(&session).optimizer.vector_index_scan);
    run(&mut session, "RESET vector_index_scan").expect("reset");
    assert!(options_of(&session).optimizer.vector_index_scan);
}

fn options_of(session: &Session) -> ConfigOptions {
    options(session.vars())
}

#[test]
fn a_value_a_variable_does_not_take_is_refused_and_changes_nothing() {
    let mut vars = Vars::default();
    for (name, value) in [
        (VECTOR_INDEX_SCAN, "maybe"),
        (VECTOR_CANDIDATES, "many"),
        (VECTOR_CANDIDATES, "-3"),
        (VECTOR_READ_AT, "yesterday"),
    ] {
        let refused = vars.set(name, value).expect_err(value).to_string();
        assert!(refused.contains(&format!("invalid value for parameter \"{name}\"")), "{refused}");
    }
    assert_eq!(vars.get(VECTOR_INDEX_SCAN), Some("on"));
}

#[test]
fn the_planner_s_names_of_the_options_are_the_same_variables() {
    let mut vars = Vars::default();
    vars.set("teseladb.optimizer.vector_index_scan", "false").expect("set");
    assert_eq!(vars.get(VECTOR_INDEX_SCAN), Some("false"));
    assert!(!options(&vars).optimizer.vector_index_scan);
    vars.set("teseladb.optimizer.vector_candidates", "7").expect("set");
    assert_eq!(options(&vars).optimizer.vector_candidates, 7);
}

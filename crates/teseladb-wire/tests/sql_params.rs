//! The parameters of the native SQL (025 FR-094, contracts/options-metrics.md): their defaults, their change at
//! runtime with `setParameter`, their values at startup with `--setParameter`, and the values each refuses.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};
use teseladb_wire::commands::server_params::{self, Startup};

fn cmd(text: &str) -> Document {
    extjson::parse(text).expect("a command")
}

fn get(m: &mut Mem, name: &str) -> Value {
    let r = m.run("admin", doc(&[("getParameter", Value::Int32(1)), (name, Value::Int32(1))]));
    field(&r, name).clone()
}

#[test]
fn every_sql_parameter_has_its_default() {
    let mut m = Mem::new();
    assert_eq!(get(&mut m, "sqlEnabled"), Value::Boolean(true));
    assert_eq!(
        get(&mut m, "sqlStatementMemoryLimitBytes"),
        Value::Int64(0),
        "0: by the node's memory"
    );
    assert_eq!(get(&mut m, "sqlBatchRows"), Value::Int32(0), "0: 8,192");
    assert_eq!(get(&mut m, "sqlExchangeCreditBytes"), Value::Int64(4_194_304));
    assert_eq!(get(&mut m, "sqlStepBudgetMicros"), Value::Int32(200));
    assert_eq!(get(&mut m, "sqlShares"), Value::Int32(100));
    assert_eq!(get(&mut m, "sqlSchemaSampleSize"), Value::Int32(1_000));
    assert_eq!(get(&mut m, "sqlMaxConcurrentStatements"), Value::Int32(0), "0: one for each core");
}

#[test]
fn every_sql_parameter_changes_at_runtime() {
    let mut m = Mem::new();
    for (name, value, read) in [
        ("sqlEnabled", "false", Value::Boolean(false)),
        ("sqlStatementMemoryLimitBytes", "1048576", Value::Int64(1_048_576)),
        ("sqlBatchRows", "4096", Value::Int32(4_096)),
        ("sqlExchangeCreditBytes", "2097152", Value::Int64(2_097_152)),
        ("sqlStepBudgetMicros", "500", Value::Int32(500)),
        ("sqlShares", "50", Value::Int32(50)),
        ("sqlSchemaSampleSize", "20", Value::Int32(20)),
        ("sqlMaxConcurrentStatements", "3", Value::Int32(3)),
    ] {
        let r = m.run("admin", cmd(&format!(r#"{{"setParameter":1,"{name}":{value}}}"#)));
        assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{name}: {r:?}");
        assert_eq!(get(&mut m, name), read, "{name}");
    }
}

/// FR-028, FR-084: a change of `sqlShares` reaches the node, which gives it to the groups of the SQL it made; a change
/// of another parameter does not.
#[test]
fn a_change_of_sql_shares_reaches_the_node() {
    let mut m = Mem::new();
    let r = m.run("admin", cmd(r#"{"setParameter":1,"sqlStepBudgetMicros":300}"#));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    assert!(m.sql_shares.is_empty(), "another parameter");
    let r = m.run("admin", cmd(r#"{"setParameter":1,"sqlShares":250}"#));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    assert_eq!(m.sql_shares, vec![250]);
    let refused = m.run("admin", cmd(r#"{"setParameter":1,"sqlShares":0}"#));
    assert_ne!(field(&refused, "ok"), &Value::Double(1.0));
    assert_eq!(m.sql_shares, vec![250], "a refused value reaches nothing");
}

#[test]
fn a_sql_parameter_refuses_a_value_out_of_its_range() {
    let mut m = Mem::new();
    for (name, value) in [
        ("sqlStatementMemoryLimitBytes", "-1"),
        ("sqlBatchRows", "-1"),
        ("sqlBatchRows", "1000000"),
        ("sqlExchangeCreditBytes", "1000"),
        ("sqlStepBudgetMicros", "0"),
        ("sqlShares", "0"),
        ("sqlSchemaSampleSize", "0"),
        ("sqlMaxConcurrentStatements", "-1"),
    ] {
        let r = m.run("admin", cmd(&format!(r#"{{"setParameter":1,"{name}":{value}}}"#)));
        assert_eq!(field(&r, "ok"), &Value::Double(0.0), "{name}={value}: {r:?}");
        assert_eq!(field(&r, "codeName"), &Value::from("BadValue"), "{name}={value}");
    }
}

/// With `sqlStatementMemoryLimitBytes` at 0, its default, an operator may hold a quarter of the part of its shard's
/// memory for the SQL, so that four hold their whole limit before the part is full, and never under 100 MiB. A
/// fixed 100 MiB made a node with gigabytes to spare write the groups of a `DISTINCT` of ten million rows to disk.
#[test]
fn an_operator_may_hold_a_quarter_of_its_shards_part_by_default() {
    use teseladb_columns::account::{MemoryAccount, SqlShare};
    use teseladb_wire::commands::server_params::SqlParams;
    let params = SqlParams::default();
    let in_part = |ceiling: usize| MemoryAccount::in_share(usize::MAX, SqlShare::new(ceiling));
    assert_eq!(params.operator_memory_limit(&in_part(8 << 30)), 2 << 30);
    assert_eq!(params.operator_memory_limit(&in_part(256 << 20)), 100 << 20, "a small part");
    // An account outside any part, and a part without a ceiling: the node does not know its memory.
    assert_eq!(params.operator_memory_limit(&MemoryAccount::new(usize::MAX)), 100 << 20);
    assert_eq!(params.operator_memory_limit(&in_part(usize::MAX)), 100 << 20);
    // A value the operator gave is the limit, whatever the part.
    let given = SqlParams { statement_memory_bytes: 4_096, ..SqlParams::default() };
    assert_eq!(given.operator_memory_limit(&in_part(8 << 30)), 4_096);
    let mut m = Mem::new();
    let r = m.run("admin", cmd(r#"{"setParameter":1,"sqlStatementMemoryLimitBytes":0}"#));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "0 is a value: {r:?}");
}

#[test]
fn the_sql_parameters_are_given_at_startup() {
    let _: Startup = server_params::startup("sqlBatchRows", "2048").expect("a value it takes");
    let _: Startup = server_params::startup("sqlEnabled", "false").expect("a boolean");
    assert!(server_params::startup("sqlEnabled", "maybe").is_err());
    assert!(server_params::startup("sqlShares", "0").is_err());
    let names: Vec<&str> = server_params::runtime_names().collect();
    for name in [
        "sqlEnabled",
        "sqlMaxConcurrentStatements",
        "sqlStatementMemoryLimitBytes",
        "sqlBatchRows",
        "sqlExchangeCreditBytes",
        "sqlStepBudgetMicros",
        "sqlShares",
        "sqlSchemaSampleSize",
    ] {
        assert!(names.contains(&name), "{name} is settable at runtime");
    }
}

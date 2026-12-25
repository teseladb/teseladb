//! Broken bodies of `POST /v1/sql` (036 FR-013): an error, never a panic.

use teseladb_bson::extjson;
use teseladb_rel_testkit::fuzz;
use teseladb_rest::sql::statement;

#[test]
fn the_bodies_of_a_statement() {
    let corpus = [
        r#"{"sql": "select $1", "parameters": [1, "a", null, true, 1.5, {"$numberLong": "7"}], "batchSize": 3, "maxTimeMS": 10}"#,
        r#"{"sql": "select 1", "parameters": [{"$date": "2026-12-25T00:00:00Z"}, [1, [2, null]], {"a": {"b": 1}}]}"#,
        r#"{"sql": "select 1", "database": "app", "batchSize": {"$numberLong": "77"}}"#,
    ];
    for good in corpus {
        assert!(statement(&extjson::parse(good).unwrap()).is_ok(), "{good}");
    }
    fuzz::run(&corpus, 2_000, |bytes| {
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        if let Ok(body) = extjson::parse(text) {
            let _ = statement(&body);
        }
    });
}

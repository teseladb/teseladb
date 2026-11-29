//! Tests of the statements the node does not run: a statement of writing or of definition is known by its first
//! keyword and refused with the error that says so, without being analysed; what is not a statement at all is an
//! error of syntax.

use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::{Parser, ParserError};

fn analyse(sql: &str) -> Result<usize, ParserError> {
    Parser::parse_sql(&Dialect, sql).map(|statements| statements.len())
}

#[test]
fn a_statement_of_writing_or_of_definition_is_refused_by_its_first_keyword() {
    for (sql, keyword) in [
        ("CREATE TABLE t (a INT)", "CREATE"),
        ("create index i on t (a)", "CREATE"),
        ("ALTER TABLE t ADD COLUMN b INT", "ALTER"),
        ("DROP TABLE t", "DROP"),
        ("INSERT INTO t VALUES (1)", "INSERT"),
        ("UPDATE t SET a = 1", "UPDATE"),
        ("DELETE FROM t", "DELETE"),
        ("MERGE INTO t USING u ON t.a = u.a WHEN MATCHED THEN DELETE", "MERGE"),
        ("TRUNCATE TABLE t", "TRUNCATE"),
        ("GRANT SELECT ON t TO somebody", "GRANT"),
        ("REVOKE SELECT ON t FROM somebody", "REVOKE"),
        ("COPY t FROM 'file'", "COPY"),
        ("PREPARE p AS SELECT 1", "PREPARE"),
        ("EXECUTE p", "EXECUTE"),
        ("CALL f()", "CALL"),
        ("DESCRIBE t", "DESCRIBE"),
        ("USE db", "USE"),
        ("SAVEPOINT s", "SAVEPOINT"),
        ("VACUUM", "VACUUM"),
        ("ANALYZE t", "ANALYZE"),
        ("COMMENT ON TABLE t IS 'x'", "COMMENT"),
        ("LOCK TABLE t", "LOCK"),
    ] {
        assert_eq!(analyse(sql), Err(ParserError::NotSupported(keyword.to_string())), "{sql}");
    }
}

#[test]
fn the_text_after_the_keyword_is_not_analysed() {
    // Nothing after the keyword has to be a statement: the answer is the same.
    assert_eq!(
        analyse("CREATE ((( nothing that parses"),
        Err(ParserError::NotSupported("CREATE".to_string()))
    );
    assert_eq!(analyse("INSERT"), Err(ParserError::NotSupported("INSERT".to_string())));
}

#[test]
fn a_refused_statement_after_one_that_runs_is_refused_too() {
    assert_eq!(
        analyse("SELECT 1; DROP TABLE t"),
        Err(ParserError::NotSupported("DROP".to_string()))
    );
    assert_eq!(
        analyse("EXPLAIN INSERT INTO t VALUES (1)"),
        Err(ParserError::NotSupported("INSERT".to_string()))
    );
}

#[test]
fn the_error_says_which_statement() {
    let error = analyse("ALTER TABLE t RENAME TO u").unwrap_err();
    assert_eq!(error.to_string(), "sql statement not supported: ALTER");
}

#[test]
fn what_is_no_statement_is_an_error_of_syntax() {
    assert_eq!(
        analyse("SELEC 1"),
        Err(ParserError::ParserError(
            "Expected: an SQL statement, found: SELEC at Line: 1, Column: 1".to_string()
        ))
    );
    assert!(matches!(
        analyse("WITH x AS (INSERT INTO t VALUES (1)) SELECT * FROM x"),
        Err(ParserError::ParserError(_))
    ));
}

#[test]
fn the_statements_the_node_runs_are_analysed() {
    for sql in [
        "SELECT 1",
        "WITH x AS (SELECT 1) SELECT * FROM x",
        "VALUES (1), (2)",
        "(SELECT 1)",
        "EXPLAIN SELECT 1",
        "EXPLAIN ANALYZE SELECT 1",
        "SHOW TABLES",
        "SHOW COLUMNS FROM t",
        "SHOW FUNCTIONS",
        "SHOW transaction_isolation",
        "SHOW ALL",
        "SET search_path = public",
        "BEGIN",
        "START TRANSACTION READ ONLY",
        "COMMIT",
        "ROLLBACK",
        "DISCARD ALL",
        "DEALLOCATE p",
        "RESET ALL",
    ] {
        assert_eq!(analyse(sql), Ok(1), "{sql}");
    }
}

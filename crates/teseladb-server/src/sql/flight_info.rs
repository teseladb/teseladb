//! What the port of Flight SQL says of itself by `CommandGetSqlInfo` (025 FR-076): the server, and what its SQL
//! takes, by the identifiers of `SqlInfo` of Flight SQL's definition.

use teseladb_sqlwire::flight::service::{InfoValue, PATTERN_ESCAPE};

const INFO_SERVER_NAME: u32 = 0;
const INFO_SERVER_VERSION: u32 = 1;
const INFO_FORMAT_VERSION: u32 = 2;
const INFO_READ_ONLY: u32 = 3;
const INFO_SQL: u32 = 4;
const INFO_SUBSTRAIT: u32 = 5;
const INFO_TRANSACTION: u32 = 8;
const INFO_CANCEL: u32 = 9;
const INFO_BULK_INGESTION: u32 = 10;
const INFO_INGEST_TRANSACTIONS: u32 = 11;
const INFO_DDL_CATALOG: u32 = 500;
const INFO_DDL_SCHEMA: u32 = 501;
const INFO_DDL_TABLE: u32 = 502;
const INFO_IDENTIFIER_QUOTE: u32 = 504;
const INFO_ALL_TABLES_SELECTABLE: u32 = 506;
const INFO_SEARCH_STRING_ESCAPE: u32 = 513;
const INFO_EXTRA_NAME_CHARACTERS: u32 = 514;
const INFO_COLUMN_ALIASING: u32 = 515;
const INFO_NULL_PLUS_NULL_IS_NULL: u32 = 516;
const INFO_TABLE_CORRELATION_NAMES: u32 = 518;
const INFO_DIFFERENT_TABLE_CORRELATION_NAMES: u32 = 519;
const INFO_EXPRESSIONS_IN_ORDER_BY: u32 = 520;
const INFO_ORDER_BY_UNRELATED: u32 = 521;
const INFO_SCHEMA_TERM: u32 = 529;
const INFO_CATALOG_TERM: u32 = 531;
const INFO_CATALOG_AT_START: u32 = 532;
const INFO_SELECT_FOR_UPDATE: u32 = 536;
const INFO_STORED_PROCEDURES: u32 = 537;
const INFO_CORRELATED_SUBQUERIES: u32 = 539;
const INFO_DEFAULT_ISOLATION: u32 = 562;
const INFO_TRANSACTIONS_SUPPORTED: u32 = 563;
const INFO_DDL_COMMITS_TRANSACTION: u32 = 565;
const INFO_DDL_IN_TRANSACTION_IGNORED: u32 = 566;
const INFO_BATCH_UPDATES: u32 = 572;
const INFO_SAVEPOINTS: u32 = 573;
const INFO_NAMED_PARAMETERS: u32 = 574;
const INFO_STORED_FUNCTIONS_CALL_SYNTAX: u32 = 576;
/// `SQL_SUPPORTED_TRANSACTION_NONE` and `SQL_TRANSACTION_NONE`: the SQL of the node reads outside transactions.
const NO_TRANSACTIONS: i32 = 0;
/// The version of the columnar format's library the node's columns crate was brought from (FR-002), which clients
/// show as the server's version of the format.
const FORMAT_VERSION: &str = "60.1.0";

/// What the port says of itself by `CommandGetSqlInfo`: the server, and what its SQL takes. The drivers of the BI
/// tools read these to answer their own questions of metadata (a quoting character, whether there are
/// transactions), and some take a value that is missing as an error, so each one the node can answer truly is here:
/// read only, no transactions and no DDL, `CancelFlightInfo` served, identifiers quoted with `"`, `\` to escape a
/// wildcard of a catalog pattern. What the node cannot state truly (the case of identifiers, the order of nulls, the
/// lists of keywords and functions, the limits) is left out.
#[must_use]
pub fn server_info() -> Vec<(u32, InfoValue)> {
    let text = |s: &str| InfoValue::Text(s.to_owned());
    vec![
        (INFO_SERVER_NAME, text("TeselaDB")),
        (INFO_SERVER_VERSION, text(crate::VERSION)),
        (INFO_FORMAT_VERSION, text(FORMAT_VERSION)),
        (INFO_READ_ONLY, InfoValue::Bool(true)),
        (INFO_SQL, InfoValue::Bool(true)),
        (INFO_SUBSTRAIT, InfoValue::Bool(false)),
        (INFO_TRANSACTION, InfoValue::Int32(NO_TRANSACTIONS)),
        (INFO_CANCEL, InfoValue::Bool(true)),
        (INFO_BULK_INGESTION, InfoValue::Bool(false)),
        (INFO_INGEST_TRANSACTIONS, InfoValue::Bool(false)),
        (INFO_DDL_CATALOG, InfoValue::Bool(false)),
        (INFO_DDL_SCHEMA, InfoValue::Bool(false)),
        (INFO_DDL_TABLE, InfoValue::Bool(false)),
        (INFO_IDENTIFIER_QUOTE, text("\"")),
        (INFO_ALL_TABLES_SELECTABLE, InfoValue::Bool(true)),
        (INFO_SEARCH_STRING_ESCAPE, text(&PATTERN_ESCAPE.to_string())),
        (INFO_EXTRA_NAME_CHARACTERS, text("")),
        (INFO_COLUMN_ALIASING, InfoValue::Bool(true)),
        (INFO_NULL_PLUS_NULL_IS_NULL, InfoValue::Bool(true)),
        (INFO_TABLE_CORRELATION_NAMES, InfoValue::Bool(true)),
        (INFO_DIFFERENT_TABLE_CORRELATION_NAMES, InfoValue::Bool(false)),
        (INFO_EXPRESSIONS_IN_ORDER_BY, InfoValue::Bool(true)),
        (INFO_ORDER_BY_UNRELATED, InfoValue::Bool(true)),
        (INFO_SCHEMA_TERM, text("database")),
        (INFO_CATALOG_TERM, text("catalog")),
        (INFO_CATALOG_AT_START, InfoValue::Bool(true)),
        (INFO_SELECT_FOR_UPDATE, InfoValue::Bool(false)),
        (INFO_STORED_PROCEDURES, InfoValue::Bool(false)),
        (INFO_CORRELATED_SUBQUERIES, InfoValue::Bool(true)),
        (INFO_DEFAULT_ISOLATION, InfoValue::Int32(NO_TRANSACTIONS)),
        (INFO_TRANSACTIONS_SUPPORTED, InfoValue::Bool(false)),
        (INFO_DDL_COMMITS_TRANSACTION, InfoValue::Bool(false)),
        (INFO_DDL_IN_TRANSACTION_IGNORED, InfoValue::Bool(false)),
        (INFO_BATCH_UPDATES, InfoValue::Bool(false)),
        (INFO_SAVEPOINTS, InfoValue::Bool(false)),
        (INFO_NAMED_PARAMETERS, InfoValue::Bool(false)),
        (INFO_STORED_FUNCTIONS_CALL_SYNTAX, InfoValue::Bool(false)),
    ]
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// What drivers read of `CommandGetSqlInfo` is there, once each: the server, the format's version, read only,
    /// no transactions (an enumeration as a 32-bit integer), cancellation served and the quoting character.
    #[test]
    fn the_port_says_what_its_sql_takes_once_per_identifier() {
        let info = server_info();
        let ids: BTreeSet<u32> = info.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), info.len(), "no identifier twice");
        let value = |id: u32| info.iter().find(|(i, _)| *i == id).map(|(_, v)| v.clone());
        assert_eq!(value(INFO_SERVER_NAME), Some(InfoValue::Text("TeselaDB".to_owned())));
        assert_eq!(value(INFO_FORMAT_VERSION), Some(InfoValue::Text(FORMAT_VERSION.to_owned())));
        assert_eq!(value(INFO_READ_ONLY), Some(InfoValue::Bool(true)));
        assert_eq!(value(INFO_TRANSACTION), Some(InfoValue::Int32(0)));
        assert_eq!(value(INFO_CANCEL), Some(InfoValue::Bool(true)));
        assert_eq!(value(INFO_TRANSACTIONS_SUPPORTED), Some(InfoValue::Bool(false)));
        assert_eq!(value(INFO_IDENTIFIER_QUOTE), Some(InfoValue::Text("\"".to_owned())));
        assert_eq!(value(INFO_DDL_TABLE), Some(InfoValue::Bool(false)));
        assert_eq!(value(INFO_SEARCH_STRING_ESCAPE), Some(InfoValue::Text("\\".to_owned())));
    }
}

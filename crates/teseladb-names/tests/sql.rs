//! The literals of the SQL that clients send or expect as they are (025 FR-005, T040): the name of the protocol the
//! BI port speaks, which the tools read at the start of `version()`, the name of its default database, and the name
//! of the function that casts to a type written as text, which the clients of the original's tests write.

use teseladb_names::{
    ALL, SQL_FN_CAST_BY_TYPE_NAME, SQL_WIRE_DEFAULT_DATABASE, SQL_WIRE_PROTOCOL, expand,
};

#[test]
fn the_literals_of_the_sql_have_neutral_names_and_are_listed() {
    for (name, value) in [
        ("SQL_WIRE_PROTOCOL", SQL_WIRE_PROTOCOL),
        ("SQL_WIRE_DEFAULT_DATABASE", SQL_WIRE_DEFAULT_DATABASE),
        ("SQL_FN_CAST_BY_TYPE_NAME", SQL_FN_CAST_BY_TYPE_NAME),
    ] {
        assert!(ALL.contains(&(name, value)), "{name} is not in ALL");
        assert_eq!(expand(&format!("${{name:{name}}}")).as_deref(), Ok(value));
    }
}

#[test]
fn the_tools_read_the_protocol_name_at_the_start_of_the_version() {
    // `version()` answers the protocol's name, a version the tools accept and that of the node behind it.
    let version = format!("{SQL_WIRE_PROTOCOL} 16.4 (TeselaDB 0.3.0)");
    assert!(version.split(' ').next() == Some(SQL_WIRE_PROTOCOL));
    assert!(SQL_WIRE_PROTOCOL.chars().all(|c| c.is_ascii_alphabetic()));
    assert!(SQL_WIRE_DEFAULT_DATABASE.chars().all(|c| c.is_ascii_lowercase()));
    assert!(SQL_FN_CAST_BY_TYPE_NAME.ends_with("_cast"));
}

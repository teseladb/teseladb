use teseladb_rel_core::SqlError;
use teseladb_rel_core::ids::pg_type as t;

use crate::support::call::{Io, IoKind};
use crate::testing::xml::check_exact;
use crate::testing::{Test, describe};

#[test]
fn documents_are_read_as_the_reference_does() {
    check_exact(&mut Test::new(), include_str!("cases/documents.txt"));
}

#[test]
fn values_are_made_and_written() {
    check_exact(&mut Test::new(), include_str!("cases/values.txt"));
}

#[test]
fn paths_find_their_nodes() {
    check_exact(&mut Test::new(), include_str!("cases/paths.txt"));
}

#[test]
fn paths_go_through_the_steps_that_leave_nodes_out() {
    check_exact(&mut Test::new(), include_str!("cases/steps.txt"));
    check_exact(&mut Test::new(), include_str!("cases/nested.txt"));
}

#[test]
fn paths_start_in_the_row_of_a_table() {
    check_exact(&mut Test::new(), include_str!("cases/rows.txt"));
}

/// The message of a value that is received says its encoding in its declaration.
#[test]
fn values_are_received_in_the_encoding_they_say() {
    let test = &mut Test::new();
    let mut receive = |bytes: &[u8]| {
        let mut io = Io::new(test.s(), t::XMLOID, IoKind::Receive).unwrap();
        match io.read(test.s(), Some(bytes), -1).map_err(SqlError::from) {
            Ok(value) => value.unwrap().as_str().unwrap().to_owned(),
            Err(e) => describe(e),
        }
    };
    let latin = b"<?xml version=\"1.0\" encoding=\"latin1\"?><a>\xe9</a>";
    assert_eq!(receive(latin), "<?xml version=\"1.0\" encoding=\"latin1\"?><a>é</a>");
    assert_eq!(receive("é".as_bytes()), "é");
    assert_eq!(receive(b"\xe9"), "invalid byte sequence for encoding \"UTF8\": 0xe9");
    let unknown = b"<?xml version=\"1.0\" encoding=\"none\"?><a/>";
    assert_eq!(receive(unknown), "invalid encoding name \"none\"");
}

/// The library under the reference says the same error twice for an entity inside of an attribute, loses the groups after
/// the second particle of a model when it copies the declarations, writes nothing in the encoding a declaration names, and
/// takes the blanks before an identifier as part of it. Here each of them is as XML and XPath say.
#[test]
fn defects_of_the_library_of_the_reference_are_not_here() {
    check_exact(&mut Test::new(), include_str!("cases/own.txt"));
}

//! Every message of the BI protocol is read as it is written (025 FR-069), the start of a connection is bounded and
//! only UTF8 is spoken.

use teseladb_sqlwire::messages::{
    Backend, FieldDescription, Frontend, Initial, MAX_MESSAGE, Target, TxStatus,
    UNAUTHENTICATED_MAX_MESSAGE, WireError, read_backend, read_frontend, read_initial,
};

fn frontend_round_trip(message: Frontend) {
    let mut bytes = Vec::new();
    message.write(&mut bytes);
    let (read, used) =
        read_frontend(&bytes, MAX_MESSAGE).expect("a written message reads").expect("whole");
    assert_eq!(read, message);
    assert_eq!(used, bytes.len());
    for cut in 0..bytes.len() {
        assert_eq!(
            read_frontend(&bytes[..cut], MAX_MESSAGE),
            Ok(None),
            "{cut} bytes are not a message yet"
        );
    }
}

fn backend_round_trip(message: Backend) {
    let mut bytes = Vec::new();
    message.write(&mut bytes);
    let (read, used) = read_backend(&bytes).expect("a written message reads").expect("whole");
    assert_eq!(read, message);
    assert_eq!(used, bytes.len());
    for cut in 0..bytes.len() {
        assert_eq!(read_backend(&bytes[..cut]), Ok(None), "{cut} bytes are not a message yet");
    }
}

fn initial_round_trip(message: Initial) {
    let mut bytes = Vec::new();
    message.write(&mut bytes);
    let (read, used) = read_initial(&bytes).expect("a written start reads").expect("whole");
    assert_eq!(read, message);
    assert_eq!(used, bytes.len());
}

#[test]
fn every_message_the_client_sends_is_read_as_it_is_written() {
    frontend_round_trip(Frontend::Query("SELECT 1; SELECT 'ñ'".into()));
    frontend_round_trip(Frontend::Parse {
        name: "s1".into(),
        query: "SELECT $1".into(),
        param_types: vec![20, 0],
    });
    frontend_round_trip(Frontend::Bind {
        portal: "p".into(),
        statement: "s1".into(),
        param_formats: vec![0, 1],
        params: vec![Some(b"42".to_vec()), None, Some(Vec::new())],
        result_formats: vec![1],
    });
    frontend_round_trip(Frontend::Describe { target: Target::Statement, name: "s1".into() });
    frontend_round_trip(Frontend::Describe { target: Target::Portal, name: String::new() });
    frontend_round_trip(Frontend::Execute { portal: "p".into(), max_rows: 100 });
    frontend_round_trip(Frontend::Close { target: Target::Portal, name: "p".into() });
    frontend_round_trip(Frontend::Sync);
    frontend_round_trip(Frontend::Flush);
    frontend_round_trip(Frontend::Terminate);
    frontend_round_trip(Frontend::Password(b"n,,n=u,r=abc".to_vec()));
    frontend_round_trip(Frontend::CopyData(vec![1, 2, 3]));
    frontend_round_trip(Frontend::CopyDone);
    frontend_round_trip(Frontend::CopyFail("stopped".into()));
    frontend_round_trip(Frontend::FunctionCall(vec![0, 0, 0, 1]));
}

/// A string of the protocol ends at its NUL: one the node would write with a NUL inside is written up to it, so
/// that the message stays whole and the client reads the rest of it as written.
#[test]
fn a_string_with_a_nul_character_is_written_up_to_it_and_the_message_stays_whole() {
    let mut bytes = Vec::new();
    Backend::ParameterStatus { name: "application_name".into(), value: "a\0b".into() }
        .write(&mut bytes);
    Backend::ErrorResponse(vec![(b'S', "ERROR".into()), (b'M', "x\0y\0z".into())])
        .write(&mut bytes);
    let (first, used) = read_backend(&bytes).expect("reads").expect("whole");
    assert_eq!(
        first,
        Backend::ParameterStatus { name: "application_name".into(), value: "a".into() }
    );
    let (second, rest) = read_backend(&bytes[used..]).expect("reads").expect("whole");
    assert_eq!(second, Backend::ErrorResponse(vec![(b'S', "ERROR".into()), (b'M', "x".into())]));
    assert_eq!(used + rest, bytes.len());
}

#[test]
fn every_message_the_node_sends_is_read_as_it_is_written() {
    backend_round_trip(Backend::AuthenticationOk);
    backend_round_trip(Backend::AuthenticationSasl(vec![
        "SCRAM-SHA-256-PLUS".into(),
        "SCRAM-SHA-256".into(),
    ]));
    backend_round_trip(Backend::AuthenticationSaslContinue(b"r=abc,s=c2FsdA==,i=4096".to_vec()));
    backend_round_trip(Backend::AuthenticationSaslFinal(b"v=xyz".to_vec()));
    backend_round_trip(Backend::BackendKeyData { process_id: 7, secret_key: -9 });
    backend_round_trip(Backend::BindComplete);
    backend_round_trip(Backend::CloseComplete);
    backend_round_trip(Backend::CommandComplete("SELECT 3".into()));
    backend_round_trip(Backend::DataRow(vec![Some(b"1".to_vec()), None, Some(Vec::new())]));
    backend_round_trip(Backend::EmptyQueryResponse);
    backend_round_trip(Backend::ErrorResponse(vec![
        (b'S', "ERROR".into()),
        (b'C', "42601".into()),
        (b'M', "x".into()),
    ]));
    backend_round_trip(Backend::NoticeResponse(vec![(b'S', "NOTICE".into())]));
    backend_round_trip(Backend::NoData);
    backend_round_trip(Backend::ParameterDescription(vec![20, 25]));
    backend_round_trip(Backend::ParameterStatus { name: "TimeZone".into(), value: "UTC".into() });
    backend_round_trip(Backend::ParseComplete);
    backend_round_trip(Backend::PortalSuspended);
    backend_round_trip(Backend::ReadyForQuery(TxStatus::Idle));
    backend_round_trip(Backend::ReadyForQuery(TxStatus::InTransaction));
    backend_round_trip(Backend::ReadyForQuery(TxStatus::Failed));
    backend_round_trip(Backend::RowDescription(vec![FieldDescription {
        name: "n".into(),
        table_oid: 0,
        column: 0,
        type_oid: 20,
        type_size: 8,
        type_modifier: -1,
        format: 0,
    }]));
}

#[test]
fn every_start_of_a_connection_is_read_as_it_is_written() {
    initial_round_trip(Initial::SslRequest);
    initial_round_trip(Initial::GssEncRequest);
    initial_round_trip(Initial::Cancel { process_id: 3, secret_key: 11 });
    initial_round_trip(Initial::Startup {
        params: vec![("user".into(), "ana".into()), ("database".into(), "shop".into())],
    });
}

#[test]
fn a_start_of_a_later_minor_version_and_its_negotiation_are_read_as_written() {
    initial_round_trip(Initial::StartupNewer {
        minor: 2,
        params: vec![("user".into(), "ana".into()), ("_pq_.option".into(), "x".into())],
    });
    backend_round_trip(Backend::NegotiateProtocolVersion {
        newest_minor: 0,
        unrecognized: vec!["_pq_.option".into()],
    });
    // 3.0 stays the plain start.
    let mut bytes = Vec::new();
    Initial::Startup { params: vec![("user".into(), "ana".into())] }.write(&mut bytes);
    assert!(matches!(read_initial(&bytes), Ok(Some((Initial::Startup { .. }, _)))));
}

#[test]
fn a_start_of_another_version_of_the_protocol_is_refused() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&8i32.to_be_bytes());
    bytes.extend_from_slice(&(2i32 << 16).to_be_bytes());
    assert_eq!(read_initial(&bytes), Err(WireError::Unsupported("protocol version")));
}

#[test]
fn a_client_encoding_other_than_utf8_is_refused() {
    let start = Initial::Startup {
        params: vec![("user".into(), "ana".into()), ("client_encoding".into(), "LATIN1".into())],
    };
    let mut bytes = Vec::new();
    start.write(&mut bytes);
    assert_eq!(read_initial(&bytes), Err(WireError::Unsupported("client_encoding")));
    for accepted in ["UTF8", "utf8", "UTF-8", "unicode"] {
        let start = Initial::Startup { params: vec![("client_encoding".into(), accepted.into())] };
        let mut bytes = Vec::new();
        start.write(&mut bytes);
        assert!(read_initial(&bytes).is_ok(), "{accepted} is UTF8");
    }
}

#[test]
fn a_message_over_ten_thousand_bytes_before_authentication_ends_the_connection() {
    assert_eq!(UNAUTHENTICATED_MAX_MESSAGE, 10_000);
    let big = Frontend::Password(vec![b'a'; UNAUTHENTICATED_MAX_MESSAGE]);
    let mut bytes = Vec::new();
    big.write(&mut bytes);
    // Its header alone is enough to refuse it: the node does not wait for the rest.
    assert!(matches!(
        read_frontend(&bytes[..5], UNAUTHENTICATED_MAX_MESSAGE),
        Err(WireError::TooLarge { .. })
    ));
    // The type byte and the length count: 5 bytes of header.
    let fits = Frontend::Password(vec![b'a'; UNAUTHENTICATED_MAX_MESSAGE - 5]);
    let mut bytes = Vec::new();
    fits.write(&mut bytes);
    assert!(read_frontend(&bytes, UNAUTHENTICATED_MAX_MESSAGE).unwrap().is_some());
    let mut start = Vec::new();
    start.extend_from_slice(&10_001i32.to_be_bytes());
    assert!(matches!(read_initial(&start), Err(WireError::TooLarge { .. })));
}

#[test]
fn text_that_is_not_utf8_is_refused() {
    let mut bytes = vec![b'Q'];
    bytes.extend_from_slice(&7i32.to_be_bytes());
    bytes.extend_from_slice(&[0xff, 0xfe, 0]);
    assert_eq!(read_frontend(&bytes, MAX_MESSAGE), Err(WireError::Malformed("text is not UTF-8")));
}

#[test]
fn a_message_whose_length_is_under_its_header_is_refused() {
    let mut bytes = vec![b'Q'];
    bytes.extend_from_slice(&3i32.to_be_bytes());
    assert_eq!(read_frontend(&bytes, MAX_MESSAGE), Err(WireError::Malformed("length")));
}

#[test]
fn a_message_of_unknown_type_is_refused() {
    let mut bytes = vec![b'?'];
    bytes.extend_from_slice(&4i32.to_be_bytes());
    assert_eq!(read_frontend(&bytes, MAX_MESSAGE), Err(WireError::Malformed("message type")));
}

#[test]
fn several_messages_in_one_read_are_taken_one_by_one() {
    let mut bytes = Vec::new();
    Frontend::Sync.write(&mut bytes);
    Frontend::Query("SELECT 1".into()).write(&mut bytes);
    let (first, used) = read_frontend(&bytes, MAX_MESSAGE).unwrap().unwrap();
    assert_eq!(first, Frontend::Sync);
    let (second, _) = read_frontend(&bytes[used..], MAX_MESSAGE).unwrap().unwrap();
    assert_eq!(second, Frontend::Query("SELECT 1".into()));
}

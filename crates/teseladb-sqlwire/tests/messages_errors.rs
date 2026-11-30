//! Each way the bytes of a message can break its grammar gives its own error, and every error says what it is
//! (025 FR-069, FR-092).

use teseladb_sqlwire::messages::{
    Backend, CANCEL_REQUEST, MAX_MESSAGE, PROTOCOL_V3, WireError, read_backend, read_frontend,
    read_initial,
};

/// A tagged message with this body, its length written as the protocol counts it.
fn tagged(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend_from_slice(&i32::try_from(body.len() + 4).unwrap().to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// An untagged start message with this body.
fn untagged(body: &[u8]) -> Vec<u8> {
    let mut out = i32::try_from(body.len() + 4).unwrap().to_be_bytes().to_vec();
    out.extend_from_slice(body);
    out
}

fn frontend(tag: u8, body: &[u8]) -> Result<(), WireError> {
    read_frontend(&tagged(tag, body), MAX_MESSAGE).map(|_| ())
}

fn backend(tag: u8, body: &[u8]) -> Result<(), WireError> {
    read_backend(&tagged(tag, body)).map(|_| ())
}

#[test]
fn every_wire_error_says_what_it_is() {
    assert_eq!(WireError::Malformed("length").to_string(), "invalid message: length");
    assert_eq!(
        WireError::TooLarge { len: 20, limit: 10 }.to_string(),
        "a message of 20 bytes is over the limit of 10"
    );
    assert_eq!(
        WireError::Unsupported("protocol version").to_string(),
        "unsupported protocol version"
    );
    let as_error: &dyn std::error::Error = &WireError::Malformed("x");
    assert!(as_error.source().is_none());
}

#[test]
fn a_start_is_read_only_when_whole_and_with_a_length_that_holds_its_code() {
    assert_eq!(read_initial(&[0, 0, 0]), Ok(None), "three bytes are not a length yet");
    assert_eq!(read_initial(&[0, 0, 0, 4]), Err(WireError::Malformed("length")));
    assert_eq!(read_initial(&[0xff, 0xff, 0xff, 0xff]), Err(WireError::Malformed("length")));
    let start = untagged(&PROTOCOL_V3.to_be_bytes());
    assert_eq!(read_initial(&start[..6]), Ok(None), "the declared length has not arrived");
}

#[test]
fn a_cancellation_without_its_key_is_refused() {
    let mut body = CANCEL_REQUEST.to_be_bytes().to_vec();
    body.extend_from_slice(&7i32.to_be_bytes());
    assert_eq!(read_initial(&untagged(&body)), Err(WireError::Malformed("the message ends early")));
}

#[test]
fn a_start_whose_parameters_do_not_end_or_have_bytes_after_them_is_refused() {
    let mut open = PROTOCOL_V3.to_be_bytes().to_vec();
    open.extend_from_slice(b"user\0ana\0");
    assert_eq!(read_initial(&untagged(&open)), Err(WireError::Malformed("text without its end")));
    let mut after = PROTOCOL_V3.to_be_bytes().to_vec();
    after.extend_from_slice(b"user\0ana\0\0x");
    assert_eq!(
        read_initial(&untagged(&after)),
        Err(WireError::Malformed("bytes after the message"))
    );
    let mut ssl_after = 80_877_103i32.to_be_bytes().to_vec();
    ssl_after.push(1);
    assert_eq!(
        read_initial(&untagged(&ssl_after)),
        Err(WireError::Malformed("bytes after the message"))
    );
}

#[test]
fn a_describe_or_close_of_an_unknown_target_is_refused() {
    let bad = Err(WireError::Malformed("target of Describe or Close"));
    assert_eq!(frontend(b'D', b"Xname\0"), bad);
    assert_eq!(frontend(b'C', b"Xname\0"), bad);
}

#[test]
fn counts_and_lengths_that_do_not_fit_the_bytes_are_refused() {
    let mut negative = b"s\0q\0".to_vec();
    negative.extend_from_slice(&(-1i16).to_be_bytes());
    assert_eq!(frontend(b'P', &negative), Err(WireError::Malformed("negative count")));
    let mut many = b"\0s\0".to_vec();
    many.extend_from_slice(&1000i16.to_be_bytes());
    assert_eq!(frontend(b'B', &many), Err(WireError::Malformed("more items than bytes")));
    let mut value = b"\0s\0".to_vec();
    value.extend_from_slice(&0i16.to_be_bytes());
    value.extend_from_slice(&1i16.to_be_bytes());
    value.extend_from_slice(&(-2i32).to_be_bytes());
    value.extend_from_slice(&0i16.to_be_bytes());
    assert_eq!(frontend(b'B', &value), Err(WireError::Malformed("negative length of a value")));
    let mut short = b"\0s\0".to_vec();
    short.extend_from_slice(&0i16.to_be_bytes());
    short.extend_from_slice(&1i16.to_be_bytes());
    short.extend_from_slice(&8i32.to_be_bytes());
    short.extend_from_slice(&[1, 2, 3, 4]);
    assert_eq!(frontend(b'B', &short), Err(WireError::Malformed("the message ends early")));
}

#[test]
fn a_text_without_its_end_or_bytes_after_a_message_are_refused() {
    assert_eq!(frontend(b'Q', b"SELECT 1"), Err(WireError::Malformed("text without its end")));
    assert_eq!(frontend(b'S', b"x"), Err(WireError::Malformed("bytes after the message")));
    assert_eq!(frontend(b'E', b"p\0\0"), Err(WireError::Malformed("the message ends early")));
    assert_eq!(read_frontend(&[b'Q', 0, 0], MAX_MESSAGE), Ok(None));
}

#[test]
fn the_node_side_reader_refuses_what_the_node_never_writes() {
    assert_eq!(
        backend(b'R', &5i32.to_be_bytes()),
        Err(WireError::Unsupported("authentication request"))
    );
    assert_eq!(backend(b'Z', b"X"), Err(WireError::Malformed("transaction status")));
    assert_eq!(backend(b'?', b""), Err(WireError::Malformed("message type")));
    assert_eq!(backend(b'2', b"x"), Err(WireError::Malformed("bytes after the message")));
    let mut open_list = 10i32.to_be_bytes().to_vec();
    open_list.extend_from_slice(b"SCRAM-SHA-256\0");
    assert_eq!(backend(b'R', &open_list), Err(WireError::Malformed("the message ends early")));
    let mut fields = vec![b'S'];
    fields.extend_from_slice(b"ERROR\0");
    assert_eq!(backend(b'E', &fields), Err(WireError::Malformed("the message ends early")));
    let mut row = 1i16.to_be_bytes().to_vec();
    row.extend_from_slice(&[0, 0, 0]);
    assert_eq!(backend(b'D', &row), Err(WireError::Malformed("more items than bytes")));
}

#[test]
fn an_offer_of_no_mechanisms_reads_as_written() {
    let mut bytes = Vec::new();
    Backend::AuthenticationSasl(Vec::new()).write(&mut bytes);
    assert_eq!(
        read_backend(&bytes),
        Ok(Some((Backend::AuthenticationSasl(Vec::new()), bytes.len())))
    );
}

#[test]
fn a_message_over_the_limit_of_the_node_side_reader_is_refused_by_its_header() {
    let mut header = vec![b'D'];
    header.extend_from_slice(&i32::MAX.to_be_bytes());
    assert!(matches!(read_backend(&header), Err(WireError::TooLarge { .. })));
}

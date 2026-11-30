//! gRPC over HTTP/2 (025 FR-076): the call a request names, the prefix of its messages, its time limit, the limit
//! of an incoming message, and the status of an answer in its trailers.

use teseladb_http::grpc::{
    Call, Code, DEFAULT_MAX_INCOMING, Status, call_of, percent_encode, read_messages, timeout_ms,
    write_message,
};
use teseladb_http::http1::Request;

const SERVICE: &str = "arrow.flight.protocol.FlightService";

fn call(target: &str, body: Vec<u8>) -> Request {
    Request::new("POST", target)
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .body(body)
}

fn framed(messages: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for m in messages {
        write_message(m, &mut out);
    }
    out
}

/// The call of a request the test expects to be taken.
fn taken(request: &Request, max: usize) -> Call {
    call_of(request, max).expect("a valid call is taken")
}

/// The code of a request the test expects to be refused.
fn refused(request: &Request, max: usize) -> Code {
    call_of(request, max).expect_err("the call is refused").code
}

/// The code with which bytes the test expects to be refused are refused.
fn refused_body(body: &[u8], max: usize) -> Code {
    read_messages(body, max).expect_err("the body is refused").code
}

#[test]
fn a_call_names_its_service_and_method_and_carries_its_messages() {
    let c =
        taken(&call(&format!("/{SERVICE}/DoGet"), framed(&[b"ticket", b""])), DEFAULT_MAX_INCOMING);
    assert_eq!((c.service.as_str(), c.method.as_str()), (SERVICE, "DoGet"));
    assert_eq!(c.messages, [b"ticket".to_vec(), Vec::new()]);
    assert_eq!(c.timeout_ms, None);
}

#[test]
fn a_message_has_a_prefix_of_five_bytes() {
    let mut out = Vec::new();
    write_message(b"abc", &mut out);
    assert_eq!(out, [0, 0, 0, 0, 3, b'a', b'b', b'c']);
    assert_eq!(read_messages(&out, 3), Ok(vec![b"abc".to_vec()]));
    assert_eq!(read_messages(&[], 3), Ok(Vec::new()));
}

#[test]
fn an_incoming_message_over_the_limit_is_refused_by_its_prefix() {
    // Only the prefix arrived: the limit is checked before the bytes are waited for.
    assert_eq!(refused_body(&[0, 0, 0, 0, 11], 10), Code::ResourceExhausted);
    let big = call(&format!("/{SERVICE}/DoAction"), framed(&[&[1u8; 11]]));
    assert_eq!(refused(&big, 10), Code::ResourceExhausted);
}

#[test]
fn cut_and_compressed_messages_are_refused() {
    assert_eq!(refused_body(&[0, 0, 0], 10), Code::Internal);
    assert_eq!(refused_body(&[0, 0, 0, 0, 4, 1], 10), Code::Internal);
    assert_eq!(refused_body(&[1, 0, 0, 0, 1, 7], 10), Code::Unimplemented);
    assert_eq!(refused_body(&[2, 0, 0, 0, 0], 10), Code::Internal);
    let gzip = call(&format!("/{SERVICE}/DoGet"), framed(&[b"x"])).header("grpc-encoding", "gzip");
    assert_eq!(refused(&gzip, 10), Code::Unimplemented);
}

#[test]
fn the_time_limit_reads_every_unit_and_rounds_up() {
    assert_eq!(timeout_ms("1H"), Some(3_600_000));
    assert_eq!(timeout_ms("2M"), Some(120_000));
    assert_eq!(timeout_ms("3S"), Some(3000));
    assert_eq!(timeout_ms("40m"), Some(40));
    assert_eq!(timeout_ms("1500u"), Some(2));
    assert_eq!(timeout_ms("1n"), Some(1));
    for bad in ["", "S", "123456789S", "10s", "1.5S", "-1S"] {
        assert_eq!(timeout_ms(bad), None, "{bad}");
    }
    let timed = call(&format!("/{SERVICE}/DoGet"), Vec::new()).header("grpc-timeout", "250m");
    assert_eq!(taken(&timed, 10).timeout_ms, Some(250));
    let bad = call(&format!("/{SERVICE}/DoGet"), Vec::new()).header("grpc-timeout", "soon");
    assert_eq!(refused(&bad, 10), Code::InvalidArgument);
}

#[test]
fn a_request_that_is_not_a_call_is_refused() {
    let get = Request::new("GET", &format!("/{SERVICE}/DoGet"))
        .header("content-type", "application/grpc");
    assert_eq!(refused(&get, 10), Code::Unimplemented);
    let json = Request::new("POST", &format!("/{SERVICE}/DoGet"))
        .header("content-type", "application/json");
    assert_eq!(refused(&json, 10), Code::Unknown);
    for target in ["/", "/only", "//M", "/S/", "/a/b/c"] {
        assert_eq!(refused(&call(target, Vec::new()), 10), Code::Unimplemented, "{target}");
    }
    let proto = Request::new("POST", &format!("/{SERVICE}/DoGet"))
        .header("content-type", "application/grpc+proto");
    assert_eq!(taken(&proto, 10).method, "DoGet");
}

#[test]
fn the_status_goes_in_the_trailers_with_its_message_percent_encoded() {
    assert_eq!(Status::ok().trailers(), [("grpc-status".to_owned(), "0".to_owned())]);
    let s = Status::new(Code::InvalidArgument, "año 100%\n");
    assert_eq!(
        s.trailers(),
        [
            ("grpc-status".to_owned(), "3".to_owned()),
            ("grpc-message".to_owned(), "a%C3%B1o 100%25%0A".to_owned())
        ]
    );
    let only = Status::new(Code::Unimplemented, "no").trailers_only();
    assert_eq!(only[0], ("content-type".to_owned(), "application/grpc".to_owned()));
    assert!(only.contains(&("grpc-status".to_owned(), "12".to_owned())));
    assert_eq!(percent_encode("plain text"), "plain text");
}

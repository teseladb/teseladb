//! The client of the object store (025 FR-063): the archive URL, requests signed with
//! Signature Version 4 (the vectors of the store's own documentation), the replies of each
//! operation, the calls that retry with a wait of 100 ms to 30 s and stop at an error of
//! configuration, and uploads whole or in parts.

use teseladb_http::http1::Response;
use teseladb_objstore::client::{
    Credentials, ObjError, Op, Reply, amz_date, reply, request, signed,
};
use teseladb_objstore::multipart::{MIN_PART_BYTES, Upload};
use teseladb_objstore::retry::{Backoff, Call, Step, Transport};
use teseladb_objstore::url::{ArchiveUrl, S3Location, parse_archive_url};

/// The credentials of the examples of the store's documentation.
fn example_credentials() -> Credentials {
    Credentials::new("AKIAIOSFODNN7EXAMPLE", b"wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", None)
}

/// The bucket of the examples, reached by its virtual host.
fn example_bucket() -> S3Location {
    let url =
        "s3://examplebucket/?region=us-east-1&endpoint=https://s3.amazonaws.com&style=virtual";
    match parse_archive_url(url, false).unwrap() {
        ArchiveUrl::S3(loc) => loc,
        other => panic!("{other:?}"),
    }
}

/// 24 May 2013, 00:00:00 UTC, the date of the examples.
const EXAMPLE_TIME: i64 = 1_369_353_600;
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn signature(r: &teseladb_http::http1::Request) -> String {
    let auth = r.headers.iter().find(|(n, _)| n == "Authorization").unwrap().1.clone();
    auth.rsplit_once("Signature=").unwrap().1.to_owned()
}

fn header<'a>(r: &'a teseladb_http::http1::Request, name: &str) -> Option<&'a str> {
    r.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

#[test]
fn the_date_of_a_signature_is_the_basic_form_of_utc() {
    assert_eq!(amz_date(EXAMPLE_TIME), "20130524T000000Z");
    assert_eq!(amz_date(0), "19700101T000000Z");
    assert_eq!(amz_date(951_782_400 + 86_399), "20000229T235959Z");
}

#[test]
fn a_ranged_read_is_signed_as_the_documentation_signs_it() {
    let date = amz_date(EXAMPLE_TIME);
    let op = Op::Get { key: "test.txt".into(), range: Some((0, 10)) };
    let r = request(&example_bucket(), &example_credentials(), &op, &date);
    assert_eq!(r.method, "GET");
    assert_eq!(r.target, "/test.txt");
    assert_eq!(header(&r, "Host"), Some("examplebucket.s3.amazonaws.com"));
    assert_eq!(header(&r, "Range"), Some("bytes=0-9"));
    assert_eq!(header(&r, "x-amz-content-sha256"), Some(EMPTY_SHA256));
    assert_eq!(signature(&r), "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41");
}

#[test]
fn the_other_examples_of_the_documentation_are_signed_alike() {
    let loc = example_bucket();
    let creds = example_credentials();
    let date = amz_date(EXAMPLE_TIME);
    let put = signed(
        &loc,
        &creds,
        &date,
        "PUT",
        "/test$file.text",
        "",
        &[("Date", "Fri, 24 May 2013 00:00:00 GMT"), ("x-amz-storage-class", "REDUCED_REDUNDANCY")],
        b"Welcome to Amazon S3.".to_vec(),
    );
    assert_eq!(put.target, "/test%24file.text");
    assert_eq!(signature(&put), "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd");
    let lifecycle = signed(&loc, &creds, &date, "GET", "/", "lifecycle", &[], Vec::new());
    assert_eq!(lifecycle.target, "/?lifecycle");
    assert_eq!(
        signature(&lifecycle),
        "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"
    );
    let list = signed(&loc, &creds, &date, "GET", "/", "max-keys=2&prefix=J", &[], Vec::new());
    assert_eq!(
        signature(&list),
        "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
    );
}

#[test]
fn a_session_token_is_sent_and_signed() {
    let creds = Credentials::new("AKID", b"secret", Some("token+/="));
    let r = request(&example_bucket(), &creds, &Op::Head { key: "k".into() }, "20130524T000000Z");
    assert_eq!(header(&r, "x-amz-security-token"), Some("token+/="));
    let auth = header(&r, "Authorization").unwrap();
    assert!(auth.contains("x-amz-security-token"), "{auth}");
}

#[test]
fn the_credentials_never_show_their_secret_or_token() {
    let creds = Credentials::new("AKID", b"top-secret-key", Some("session-token-value"));
    let shown = format!("{creds:?}");
    assert!(!shown.contains("top-secret-key") && !shown.contains("session-token-value"), "{shown}");
    assert!(shown.contains("AKID"));
}

fn path_style() -> S3Location {
    match parse_archive_url(
        "s3://bkt/archive/?region=eu-west-1&endpoint=https://store.test:9000",
        false,
    )
    .unwrap()
    {
        ArchiveUrl::S3(loc) => loc,
        other => panic!("{other:?}"),
    }
}

#[test]
fn each_operation_is_the_request_of_its_api() {
    let loc = path_style();
    let creds = Credentials::new("AKID", b"secret", None);
    let date = "20260101T000000Z";
    let r = |op: Op| request(&loc, &creds, &op, date);
    let put = r(Op::Put { key: "c/1.parquet".into(), body: b"abc".to_vec() });
    assert_eq!((put.method.as_str(), put.target.as_str()), ("PUT", "/bkt/archive/c/1.parquet"));
    assert_eq!(header(&put, "Host"), Some("store.test:9000"));
    assert_eq!(put.body, b"abc");
    let head = r(Op::Head { key: "c/1.parquet".into() });
    assert_eq!(head.method, "HEAD");
    let list = r(Op::List { prefix: "c/".into(), after: Some("tok en".into()) });
    assert_eq!(list.target, "/bkt?continuation-token=tok%20en&list-type=2&prefix=archive%2Fc%2F");
    let delete = r(Op::Delete { key: "c/1.parquet".into() });
    assert_eq!(delete.method, "DELETE");
    let create = r(Op::CreateUpload { key: "k".into() });
    assert_eq!(
        (create.method.as_str(), create.target.as_str()),
        ("POST", "/bkt/archive/k?uploads")
    );
    let part =
        r(Op::UploadPart { key: "k".into(), upload_id: "U1".into(), part: 2, body: vec![7; 3] });
    assert_eq!(part.target, "/bkt/archive/k?partNumber=2&uploadId=U1");
    let complete = r(Op::CompleteUpload {
        key: "k".into(),
        upload_id: "U1".into(),
        parts: vec![(1, "\"e1\"".into()), (2, "\"e2\"".into())],
    });
    let body = String::from_utf8(complete.body.clone()).unwrap();
    assert!(body.contains("<PartNumber>2</PartNumber><ETag>&quot;e2&quot;</ETag>"), "{body}");
    let abort = r(Op::AbortUpload { key: "k".into(), upload_id: "U1".into() });
    assert_eq!(
        (abort.method.as_str(), abort.target.as_str()),
        ("DELETE", "/bkt/archive/k?uploadId=U1")
    );
}

fn response(status: u16, headers: &[(&str, &str)], body: &str) -> Response {
    Response {
        status,
        reason: String::new(),
        headers: headers.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect(),
        body: body.as_bytes().to_vec(),
    }
}

#[test]
fn the_replies_of_each_operation_are_read() {
    let get = Op::Get { key: "k".into(), range: Some((5, 8)) };
    assert_eq!(reply(&get, &response(206, &[], "abc")), Ok(Reply::Bytes(b"abc".to_vec())));
    let missing = "<Error><Code>NoSuchKey</Code><Message>gone</Message></Error>";
    assert_eq!(reply(&get, &response(404, &[], missing)), Ok(Reply::Missing));
    let head = Op::Head { key: "k".into() };
    let found = response(200, &[("Content-Length", "1234"), ("ETag", "\"abc\"")], "");
    assert_eq!(reply(&head, &found), Ok(Reply::Head { size: 1234, etag: "\"abc\"".into() }));
    assert_eq!(reply(&head, &response(404, &[], "")), Ok(Reply::Missing));
    let put = Op::Put { key: "k".into(), body: Vec::new() };
    assert_eq!(
        reply(&put, &response(200, &[("ETag", "\"e\"")], "")),
        Ok(Reply::Stored { etag: "\"e\"".into() })
    );
    let delete = Op::Delete { key: "k".into() };
    assert_eq!(reply(&delete, &response(204, &[], "")), Ok(Reply::Deleted));
    assert_eq!(reply(&delete, &response(404, &[], missing)), Ok(Reply::Deleted), "already gone");
    let list = Op::List { prefix: String::new(), after: None };
    let xml = "<?xml version=\"1.0\"?><ListBucketResult><IsTruncated>true</IsTruncated>\
        <Contents><Key>archive/a&amp;b.parquet</Key><Size>10</Size></Contents>\
        <Contents><Key>archive/c.parquet</Key><Size>20</Size></Contents>\
        <NextContinuationToken>T2</NextContinuationToken></ListBucketResult>";
    assert_eq!(
        reply(&list, &response(200, &[], xml)),
        Ok(Reply::Listing {
            objects: vec![("archive/a&b.parquet".into(), 10), ("archive/c.parquet".into(), 20)],
            next: Some("T2".into()),
        })
    );
    let create = Op::CreateUpload { key: "k".into() };
    let started =
        "<InitiateMultipartUploadResult><UploadId>U-9</UploadId></InitiateMultipartUploadResult>";
    assert_eq!(
        reply(&create, &response(200, &[], started)),
        Ok(Reply::Upload { upload_id: "U-9".into() })
    );
}

/// contracts/archive.md, «Almacén de objetos»: a ranged read gives the range's bytes or an error
/// worth a retry; a short answer (a connection cut inside the body that the store still closed
/// cleanly, a range past the object's end) is never handed on as the range. A store that ignores
/// `Range` and answers the whole object is cut to the range.
#[test]
fn a_ranged_read_gives_exactly_its_bytes_or_an_error_worth_a_retry() {
    let get = Op::Get { key: "k".into(), range: Some((2, 5)) };
    assert_eq!(reply(&get, &response(206, &[], "cde")), Ok(Reply::Bytes(b"cde".to_vec())));
    assert_eq!(reply(&get, &response(200, &[], "abcdefg")), Ok(Reply::Bytes(b"cde".to_vec())));
    for (status, body) in [(206, "cd"), (206, "cdef"), (200, "abc"), (206, "")] {
        let got = reply(&get, &response(status, &[], body));
        assert!(matches!(got, Err(ObjError::Transient(_))), "{status} {body:?}: {got:?}");
    }
}

#[test]
fn errors_of_configuration_are_told_from_those_worth_a_retry() {
    let get = Op::Get { key: "k".into(), range: None };
    let error = |code: &str| format!("<Error><Code>{code}</Code><Message>m</Message></Error>");
    for (status, code) in [
        (403, "AccessDenied"),
        (403, "SignatureDoesNotMatch"),
        (404, "NoSuchBucket"),
        (400, "InvalidAccessKeyId"),
        (301, "PermanentRedirect"),
    ] {
        let got = reply(&get, &response(status, &[], &error(code)));
        assert!(matches!(&got, Err(ObjError::Config { code: c, .. }) if c == code), "{got:?}");
    }
    for (status, code) in
        [(500, "InternalError"), (503, "SlowDown"), (400, "RequestTimeout"), (429, "x")]
    {
        let got = reply(&get, &response(status, &[], &error(code)));
        assert!(matches!(got, Err(ObjError::Transient(_))), "{status} {code}: {got:?}");
    }
    // A complete of an upload may fail with a 200 whose body is an error.
    let complete = Op::CompleteUpload { key: "k".into(), upload_id: "U".into(), parts: Vec::new() };
    let got = reply(&complete, &response(200, &[], &error("InternalError")));
    assert!(matches!(got, Err(ObjError::Transient(_))), "{got:?}");
}

#[test]
fn the_archive_url_names_a_bucket_or_a_folder() {
    let loc = path_style();
    assert_eq!((loc.bucket.as_str(), loc.prefix.as_str()), ("bkt", "archive/"));
    assert_eq!(loc.region, "eu-west-1");
    let aws = parse_archive_url("s3://bucket?region=eu-west-1", false).unwrap();
    let ArchiveUrl::S3(aws) = aws else { panic!() };
    assert_eq!(aws.host(), "bucket.s3.eu-west-1.amazonaws.com");
    assert_eq!(aws.prefix, "");
    assert_eq!(
        parse_archive_url("file:///var/lib/teseladb/archive", false).unwrap(),
        ArchiveUrl::File { root: "/var/lib/teseladb/archive".into() }
    );
    for bad in [
        "s3://bkt/p",
        "s3:///p?region=r",
        "s3://b/p?region=r",
        "s3://Bkt/p?region=r",
        "s3://bkt/p?region=r&endpoint=ftp://x",
        "s3://bkt/p?region=r&endpoint=https://x/path",
        "s3://bkt/p?region=r&color=red",
        "s3://bkt/p?region=r&region=s",
        "s3://bkt/p?region=r&style=sideways",
        "file://relative/path",
        "file:///a/../b",
        "gs://b/p",
        "",
    ] {
        assert!(parse_archive_url(bad, false).is_err(), "{bad}");
    }
}

#[test]
fn an_endpoint_without_tls_is_refused_unless_insecure() {
    let url = "s3://bkt/p?region=r&endpoint=http://127.0.0.1:9000";
    let err = parse_archive_url(url, false).unwrap_err();
    assert!(err.to_string().contains("--insecure"), "{err}");
    let ArchiveUrl::S3(loc) = parse_archive_url(url, true).unwrap() else { panic!() };
    assert!(!loc.tls());
}

fn creds() -> Credentials {
    Credentials::new("AKID", b"secret", None)
}

/// Runs `call` against `answers`, one for each request, recording the waits; the step it ends
/// with.
fn run(call: &mut Call, answers: Vec<Result<Response, Transport>>) -> (Step, Vec<u64>) {
    let loc = path_style();
    let mut now = 1_000;
    let mut waits = Vec::new();
    let mut answers = answers.into_iter();
    loop {
        match call.next(&loc, &creds(), now, EXAMPLE_TIME, 0) {
            Step::Send(_) => {
                let answer = answers.next().expect("an answer for each request");
                call.answered(answer, now);
            }
            Step::Wait { until } => {
                waits.push(until - now);
                now = until;
            }
            done => return (done, waits),
        }
    }
}

#[test]
fn a_call_retries_with_a_growing_wait_until_the_store_answers() {
    let mut call = Call::new(Op::Head { key: "k".into() }, Backoff::default(), None);
    let mut answers: Vec<Result<Response, Transport>> =
        (0..10).map(|_| Ok(response(503, &[], "<Error><Code>SlowDown</Code></Error>"))).collect();
    answers.insert(3, Err(Transport::Closed));
    answers.push(Ok(response(200, &[("Content-Length", "1"), ("ETag", "e")], "")));
    let (end, waits) = run(&mut call, answers);
    assert_eq!(end, Step::Done(Reply::Head { size: 1, etag: "e".into() }));
    assert_eq!(
        waits,
        [100, 200, 400, 800, 1_600, 3_200, 6_400, 12_800, 25_600, 30_000, 30_000],
        "from 100 ms to 30 s"
    );
    assert_eq!(call.attempts(), 12);
}

#[test]
fn a_call_with_a_deadline_gives_up_with_an_error_worth_a_retry() {
    let mut call = Call::new(Op::Head { key: "k".into() }, Backoff::default(), Some(1_000 + 500));
    let answers = (0..10).map(|_| Err(Transport::Closed)).collect();
    let (end, waits) = run(&mut call, answers);
    assert!(matches!(end, Step::Failed(ObjError::Transient(_))), "{end:?}");
    assert_eq!(waits, [100, 200], "a third wait would pass the deadline");
}

#[test]
fn an_error_of_configuration_ends_the_call_at_once() {
    let mut call = Call::new(Op::Head { key: "k".into() }, Backoff::default(), None);
    let denied =
        response(403, &[], "<Error><Code>AccessDenied</Code><Message>no</Message></Error>");
    let (end, waits) = run(&mut call, vec![Ok(denied)]);
    assert!(matches!(end, Step::Failed(ObjError::Config { status: 403, .. })), "{end:?}");
    assert!(waits.is_empty());
}

#[test]
fn the_wait_with_jitter_stays_within_its_bounds() {
    let b = Backoff::default();
    for attempt in 0..20 {
        for jitter in [0, 1, 7, 12_345, u64::MAX] {
            let w = b.wait(attempt, jitter);
            assert!((100..=30_000).contains(&w), "{attempt} {jitter}: {w}");
        }
    }
    assert_eq!(b.wait(0, u64::MAX), 100);
}

/// Drives `upload` with a store that answers every operation, collecting the operations.
fn drive(upload: &mut Upload) -> Vec<Op> {
    let mut ops = Vec::new();
    while let Some(op) = upload.next_op() {
        let answer = match &op {
            Op::CreateUpload { .. } => Reply::Upload { upload_id: "U".into() },
            Op::UploadPart { part, .. } => Reply::Part { etag: format!("\"p{part}\"") },
            Op::Put { .. } | Op::CompleteUpload { .. } => Reply::Stored { etag: "\"all\"".into() },
            other => panic!("{other:?}"),
        };
        ops.push(op);
        upload.done(answer).unwrap();
    }
    ops
}

#[test]
fn an_object_smaller_than_a_part_goes_whole() {
    let mut up = Upload::new("k".into(), MIN_PART_BYTES).unwrap();
    up.push(&[1; 100]);
    up.close();
    let ops = drive(&mut up);
    assert!(matches!(&ops[..], [Op::Put { body, .. }] if body.len() == 100), "{ops:?}");
    assert_eq!(up.stored(), Some("\"all\""));
}

#[test]
fn a_larger_object_goes_in_parts_of_the_size_asked_for() {
    let mut up = Upload::new("k".into(), MIN_PART_BYTES).unwrap();
    up.push(&vec![1; MIN_PART_BYTES + 10]);
    // A part is ready before the object is closed.
    let mut ops = drive(&mut up);
    up.push(&vec![2; MIN_PART_BYTES]);
    up.close();
    ops.extend(drive(&mut up));
    let sizes: Vec<usize> = ops
        .iter()
        .filter_map(|o| match o {
            Op::UploadPart { body, .. } => Some(body.len()),
            _ => None,
        })
        .collect();
    assert_eq!(sizes, [MIN_PART_BYTES, MIN_PART_BYTES, 10]);
    assert!(matches!(ops.first(), Some(Op::CreateUpload { .. })));
    let Some(Op::CompleteUpload { parts, upload_id, .. }) = ops.last() else { panic!("{ops:?}") };
    assert_eq!(upload_id, "U");
    assert_eq!(parts, &[(1, "\"p1\"".into()), (2, "\"p2\"".into()), (3, "\"p3\"".into())]);
    assert_eq!(up.stored(), Some("\"all\""));
}

#[test]
fn an_upload_that_fails_after_it_started_is_aborted() {
    let mut up = Upload::new("k".into(), MIN_PART_BYTES).unwrap();
    up.push(&vec![1; MIN_PART_BYTES * 2]);
    let create = up.next_op().unwrap();
    assert!(matches!(create, Op::CreateUpload { .. }));
    up.done(Reply::Upload { upload_id: "U".into() }).unwrap();
    let part = up.next_op().unwrap();
    assert!(matches!(part, Op::UploadPart { part: 1, .. }));
    assert_eq!(up.abort(), Some(Op::AbortUpload { key: "k".into(), upload_id: "U".into() }));
    assert_eq!(up.next_op(), None, "nothing after an abort");
    // Nothing to abort before the upload started, and a part below the store's least is refused.
    let mut fresh = Upload::new("k".into(), MIN_PART_BYTES).unwrap();
    assert_eq!(fresh.abort(), None);
    assert!(Upload::new("k".into(), MIN_PART_BYTES - 1).is_err());
    // A reply that does not answer the operation is an error.
    let mut wrong = Upload::new("k".into(), MIN_PART_BYTES).unwrap();
    wrong.push(&vec![1; MIN_PART_BYTES * 2]);
    wrong.next_op().unwrap();
    assert!(wrong.done(Reply::Deleted).is_err());
}

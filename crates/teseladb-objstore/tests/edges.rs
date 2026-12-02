//! The object store's client in the cases the archive job rarely meets (025 FR-063): archive URLs at the edges of
//! their grammar, replies without what they must carry, calls asked out of their order, uploads that wait for
//! bytes, and the folder store's refusals.

use teseladb_http::http1::Response;
use teseladb_objstore::client::{Credentials, ObjError, Op, Reply, amz_date, reply, request};
use teseladb_objstore::local::{FileAction, FileResult, LocalStore, WORK};
use teseladb_objstore::multipart::{MIN_PART_BYTES, Upload, UploadError};
use teseladb_objstore::retry::{Backoff, Call, Step, Transport};
use teseladb_objstore::url::{ArchiveUrl, S3Location, UrlError, parse_archive_url};

fn s3(url: &str) -> S3Location {
    match parse_archive_url(url, false) {
        Ok(ArchiveUrl::S3(loc)) => loc,
        other => panic!("{url}: {other:?}"),
    }
}

fn response(status: u16, headers: &[(&str, &str)], body: &str) -> Response {
    Response {
        status,
        reason: String::new(),
        headers: headers.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect(),
        body: body.as_bytes().to_vec(),
    }
}

fn error_body(code: &str) -> String {
    format!("<Error><Code>{code}</Code><Message>m</Message></Error>")
}

fn creds() -> Credentials {
    Credentials::new("AKID", b"secret", None)
}

fn header<'a>(r: &'a teseladb_http::http1::Request, name: &str) -> Option<&'a str> {
    r.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

#[test]
fn a_bucket_by_virtual_host_has_its_root_at_slash_and_a_prefix_ends_in_a_slash() {
    let loc = s3("s3://bkt/a/b?region=eu-west-1");
    assert_eq!(loc.prefix, "a/b/");
    assert_eq!(loc.root(), "/");
    assert!(loc.tls());
    assert!(!loc.path_style);
    let by_path = s3("s3://bkt/?region=r&style=path");
    assert!(by_path.path_style, "style=path without an endpoint");
    assert_eq!(by_path.root(), "/bkt");
    assert_eq!(by_path.host(), "s3.r.amazonaws.com");
    assert_eq!(
        parse_archive_url("file:///srv/archive/", false),
        Ok(ArchiveUrl::File { root: "/srv/archive".into() })
    );
}

#[test]
fn every_part_of_an_archive_url_out_of_its_grammar_is_refused() {
    let long = format!("s3://{}/p?region=r", "b".repeat(64));
    for bad in [
        "s3://ab/p?region=r",
        long.as_str(),
        "s3://b_k/p?region=r",
        "s3://bkt/p?region",
        "s3://bkt/p?region=",
        "s3://bkt/p?region=r&endpoint=not a url",
        "s3://bkt/p?region=r&style=path&style=path",
        // A region that makes no host of the store's endpoint.
        "s3://bkt/p?region=a b",
    ] {
        let err = parse_archive_url(bad, true).expect_err(bad);
        assert!(err.to_string().starts_with("--archive-url: "), "{err}");
    }
    let as_error: &dyn std::error::Error = &UrlError("x".into());
    assert!(as_error.source().is_none());
    assert!(parse_archive_url(&format!("s3://{}/p?region=r", "b".repeat(63)), false).is_ok());
}

#[test]
fn the_errors_of_the_store_say_whether_a_retry_may_help() {
    let config =
        ObjError::Config { status: 403, code: "AccessDenied".into(), message: "no".into() };
    assert_eq!(config.to_string(), "object store configuration: 403 AccessDenied: no");
    let transient = ObjError::Transient("503 SlowDown".into());
    assert_eq!(transient.to_string(), "object store unavailable: 503 SlowDown");
    let as_error: &dyn std::error::Error = &transient;
    assert!(as_error.source().is_none());
    let creds = creds();
    assert_eq!(creds.key_id(), "AKID");
    assert!(format!("{creds:?}").contains("token: None"));
}

#[test]
fn the_date_of_a_signature_before_1970_is_still_utc() {
    assert_eq!(amz_date(-1), "19691231T235959Z");
}

#[test]
fn a_whole_read_has_no_range_and_an_empty_post_says_its_length() {
    let loc = s3("s3://bkt/p?region=r");
    let get =
        request(&loc, &creds(), &Op::Get { key: "año b".into(), range: None }, "20260101T000000Z");
    assert_eq!(header(&get, "Range"), None);
    assert_eq!(get.target, "/p/a%C3%B1o%20b");
    let create = request(&loc, &creds(), &Op::CreateUpload { key: "k".into() }, "20260101T000000Z");
    assert_eq!(header(&create, "Content-Length"), Some("0"));
    assert_eq!(header(&get, "Content-Length"), None, "a GET carries no length");
}

#[test]
fn a_success_without_what_it_must_carry_is_worth_a_retry() {
    let transient = |op: &Op, r: Response| matches!(reply(op, &r), Err(ObjError::Transient(_)));
    assert!(transient(&Op::Head { key: "k".into() }, response(200, &[], "")));
    assert!(transient(
        &Op::Head { key: "k".into() },
        response(200, &[("Content-Length", "x")], "")
    ));
    assert!(transient(
        &Op::List { prefix: String::new(), after: None },
        response(200, &[], "<Other/>")
    ));
    assert!(transient(&Op::CreateUpload { key: "k".into() }, response(200, &[], "<Nothing/>")));
    let complete = Op::CompleteUpload { key: "k".into(), upload_id: "U".into(), parts: vec![] };
    assert!(transient(&complete, response(200, &[], "<CompleteMultipartUploadResult/>")));
}

#[test]
fn the_replies_of_parts_and_their_end_carry_their_tags() {
    let part = Op::UploadPart { key: "k".into(), upload_id: "U".into(), part: 1, body: vec![] };
    assert_eq!(
        reply(&part, &response(200, &[("ETag", "\"p1\"")], "")),
        Ok(Reply::Part { etag: "\"p1\"".into() })
    );
    let complete = Op::CompleteUpload { key: "k".into(), upload_id: "U".into(), parts: vec![] };
    let done = "<CompleteMultipartUploadResult><ETag>&quot;all&quot;</ETag></CompleteMultipartUploadResult>";
    assert_eq!(
        reply(&complete, &response(200, &[], done)),
        Ok(Reply::Stored { etag: "\"all\"".into() })
    );
    let put = Op::Put { key: "k".into(), body: vec![] };
    assert_eq!(reply(&put, &response(200, &[], "")), Ok(Reply::Stored { etag: String::new() }));
}

#[test]
fn a_missing_upload_is_aborted_already_but_a_missing_bucket_is_an_error_of_configuration() {
    let abort = Op::AbortUpload { key: "k".into(), upload_id: "U".into() };
    assert_eq!(reply(&abort, &response(204, &[], "")), Ok(Reply::Deleted));
    assert_eq!(reply(&abort, &response(404, &[], &error_body("NoSuchUpload"))), Ok(Reply::Deleted));
    assert_eq!(reply(&abort, &response(404, &[], "")), Ok(Reply::Deleted));
    let config = |op: &Op| {
        matches!(
            reply(op, &response(404, &[], &error_body("NoSuchBucket"))),
            Err(ObjError::Config { status: 404, .. })
        )
    };
    assert!(config(&abort));
    assert!(config(&Op::Delete { key: "k".into() }));
    assert!(config(&Op::Get { key: "k".into(), range: None }));
    assert!(config(&Op::Put { key: "k".into(), body: vec![] }));
    let timeout = reply(&Op::Head { key: "k".into() }, &response(408, &[], ""));
    assert!(matches!(timeout, Err(ObjError::Transient(_))), "{timeout:?}");
}

#[test]
fn a_call_asked_out_of_its_order_answers_without_sending_again() {
    let loc = s3("s3://bkt/p?region=r");
    let mut call = Call::new(Op::Head { key: "k".into() }, Backoff::default(), None);
    assert_eq!(call.op(), &Op::Head { key: "k".into() });
    // An answer before any request is ignored.
    call.answered(Err(Transport::Timeout), 0);
    assert!(matches!(call.next(&loc, &creds(), 0, 0, 0), Step::Send(_)));
    assert!(
        matches!(call.next(&loc, &creds(), 0, 0, 0), Step::Failed(ObjError::Transient(_))),
        "asked for its next step before its answer"
    );
    call.answered(Err(Transport::Refused), 10);
    assert_eq!(call.next(&loc, &creds(), 50, 0, 0), Step::Wait { until: 110 });
    assert!(matches!(call.next(&loc, &creds(), 110, 0, 0), Step::Send(_)));
    call.answered(Err(Transport::Tls("handshake".into())), 120);
    assert!(matches!(call.next(&loc, &creds(), 400, 0, 0), Step::Send(_)));
    call.answered(Ok(response(200, &[("Content-Length", "3")], "")), 400);
    let done = Step::Done(Reply::Head { size: 3, etag: String::new() });
    assert_eq!(call.next(&loc, &creds(), 500, 0, 0), done);
    assert_eq!(call.next(&loc, &creds(), 600, 0, 0), done, "an ended call gives its end again");
    assert_eq!(call.attempts(), 3);
}

#[test]
fn the_wait_of_a_late_attempt_is_the_longest() {
    let b = Backoff { first_ms: 100, max_ms: 30_000 };
    assert_eq!(b.wait(40, 0), 30_000);
    assert_eq!(b.wait(70, 0), 30_000, "a shift past the word");
    let small = Backoff { first_ms: 1, max_ms: 1 << 50 };
    assert_eq!(small.wait(45, 0), 1 << 50, "attempts from 40 take the longest wait");
}

#[test]
fn an_upload_waits_for_its_bytes_and_for_the_answer_in_flight() {
    let mut up = Upload::new("k".into(), MIN_PART_BYTES).expect("an upload");
    up.push(&[1; 10]);
    assert_eq!(up.buffered(), 10);
    assert_eq!(up.next_op(), None, "a small object that is not closed waits");
    assert_eq!(up.done(Reply::Deleted), Err(UploadError("no operation in flight".into())));
    up.push(&vec![2; MIN_PART_BYTES]);
    assert!(matches!(up.next_op(), Some(Op::CreateUpload { .. })));
    assert_eq!(up.next_op(), None, "one operation at a time");
    up.done(Reply::Upload { upload_id: "U".into() }).expect("started");
    assert!(matches!(up.next_op(), Some(Op::UploadPart { part: 1, .. })));
    up.done(Reply::Part { etag: "e1".into() }).expect("a part");
    assert_eq!(up.next_op(), None, "the rest is less than a part and the object is open");
    up.close();
    assert!(
        matches!(up.next_op(), Some(Op::UploadPart { part: 2, ref body, .. }) if body.len() == 10)
    );
    up.done(Reply::Part { etag: "e2".into() }).expect("a part");
    assert!(matches!(up.next_op(), Some(Op::CompleteUpload { .. })));
    up.done(Reply::Stored { etag: "all".into() }).expect("stored");
    assert_eq!(up.next_op(), None, "nothing after the object is stored");
    assert_eq!(up.stored(), Some("all"));
}

#[test]
fn an_upload_without_its_identifier_yet_waits_and_an_empty_object_goes_whole() {
    let mut up = Upload::new("k".into(), MIN_PART_BYTES).expect("an upload");
    up.push(&vec![1; MIN_PART_BYTES + 1]);
    assert!(matches!(up.next_op(), Some(Op::CreateUpload { .. })));
    // The creation failed and was aborted by its caller without an identifier.
    assert_eq!(up.abort(), None);
    let mut started = Upload::new("k".into(), MIN_PART_BYTES).expect("an upload");
    started.push(&vec![1; MIN_PART_BYTES + 1]);
    started.next_op();
    let err = started.done(Reply::Deleted).expect_err("not an answer");
    assert!(err.to_string().contains("does not answer"), "{err}");
    let as_error: &dyn std::error::Error = &err;
    assert!(as_error.source().is_none());
    let mut empty = Upload::new("k".into(), MIN_PART_BYTES).expect("an upload");
    empty.close();
    assert_eq!(empty.next_op(), Some(Op::Put { key: "k".into(), body: Vec::new() }));
}

#[test]
fn the_folder_store_refuses_its_work_folder_and_uploads_it_did_not_start() {
    let mut store = LocalStore::new("/archive/");
    let get = Op::Get { key: format!("{WORK}/1/1"), range: None };
    assert!(matches!(store.action(&get), Err(ObjError::Config { .. })));
    for upload_id in ["", "abc", "1/../2"] {
        let abort = Op::AbortUpload { key: "k".into(), upload_id: upload_id.into() };
        assert!(matches!(store.action(&abort), Err(ObjError::Config { .. })), "{upload_id:?}");
    }
    let create = Op::CreateUpload { key: "../k".into() };
    assert!(matches!(store.action(&create), Err(ObjError::Config { .. })));
}

#[test]
fn each_operation_of_the_folder_store_is_its_file_action() {
    let mut store = LocalStore::new("/archive/");
    assert_eq!(
        store.action(&Op::CreateUpload { key: "k".into() }),
        Ok(FileAction::Answer(Reply::Upload { upload_id: "1".into() }))
    );
    assert_eq!(
        store.action(&Op::Head { key: "k".into() }),
        Ok(FileAction::Stat { path: "/archive/k".into() })
    );
    assert_eq!(
        store.action(&Op::List { prefix: "c/".into(), after: Some("t".into()) }),
        Ok(FileAction::List { root: "/archive".into(), prefix: "c/".into() })
    );
    assert_eq!(
        store.action(&Op::UploadPart {
            key: "k".into(),
            upload_id: "1".into(),
            part: 3,
            body: vec![9]
        }),
        Ok(FileAction::Write {
            path: "/archive/.uploads/1/3".into(),
            temp: "/archive/.uploads/tmp-2".into(),
            bytes: vec![9],
        })
    );
    assert_eq!(
        store.action(&Op::CompleteUpload {
            key: "k".into(),
            upload_id: "1".into(),
            parts: vec![(1, "a".into()), (2, "b".into())],
        }),
        Ok(FileAction::Concat {
            parts: vec!["/archive/.uploads/1/1".into(), "/archive/.uploads/1/2".into()],
            path: "/archive/k".into(),
            temp: "/archive/.uploads/tmp-3".into(),
            upload: "/archive/.uploads/1".into(),
        })
    );
    assert_eq!(
        store.action(&Op::AbortUpload { key: "k".into(), upload_id: "1".into() }),
        Ok(FileAction::RemoveAll { path: "/archive/.uploads/1".into() })
    );
    assert_eq!(
        store.action(&Op::Delete { key: "k".into() }),
        Ok(FileAction::Remove { path: "/archive/k".into() })
    );
}

/// Drivers' battery, 1-12-2026: three nodes wrote to one shared folder, each counting its
/// temporary files from 1, so two of them wrote `tmp-1` at once and one renamed the other's bytes
/// into its object (a checksum of the other node's file) while the other's rename found nothing.
#[test]
fn writers_of_one_folder_never_share_a_temporary_file_or_an_upload() {
    let put = Op::Put { key: "k".into(), body: vec![1] };
    let create = Op::CreateUpload { key: "k".into() };
    let temp_of = |store: &mut LocalStore| match store.action(&put) {
        Ok(FileAction::Write { temp, .. }) => temp,
        other => panic!("{other:?}"),
    };
    let upload_of = |store: &mut LocalStore| match store.action(&create) {
        Ok(FileAction::Answer(Reply::Upload { upload_id })) => upload_id,
        other => panic!("{other:?}"),
    };
    let (mut a, mut b) =
        (LocalStore::for_writer("/archive", 1), LocalStore::for_writer("/archive", 2));
    assert_ne!(temp_of(&mut a), temp_of(&mut b));
    let (ua, ub) = (upload_of(&mut a), upload_of(&mut b));
    assert_ne!(ua, ub);
    // An upload's identifier stays digits, which the store asks of the uploads it started.
    for id in [&ua, &ub] {
        assert!(id.bytes().all(|c| c.is_ascii_digit()), "{id}");
        let abort = Op::AbortUpload { key: "k".into(), upload_id: id.clone() };
        assert!(matches!(a.action(&abort), Ok(FileAction::RemoveAll { .. })), "{id}");
    }
    // Writer 1's second name is not writer 11's first: the writer's number has a fixed width.
    let mut eleven = LocalStore::for_writer("/archive", 11);
    let mut one = LocalStore::for_writer("/archive", 1);
    let _ = temp_of(&mut one);
    assert_ne!(temp_of(&mut one), temp_of(&mut eleven));
}

#[test]
fn the_folder_store_reads_each_result_and_refuses_one_that_does_not_answer() {
    let store = LocalStore::new("/archive");
    let put = Op::Put { key: "k".into(), body: b"abc".to_vec() };
    let Ok(Reply::Stored { etag }) = store.reply(&put, FileResult::Done) else { panic!("stored") };
    assert!(etag.starts_with('"') && etag.ends_with("-3\""), "{etag}");
    let complete = Op::CompleteUpload {
        key: "k".into(),
        upload_id: "1".into(),
        parts: vec![(1, "a".into()), (2, "b".into())],
    };
    assert!(matches!(store.reply(&complete, FileResult::Done), Ok(Reply::Stored { .. })));
    let part = Op::UploadPart { key: "k".into(), upload_id: "1".into(), part: 1, body: vec![] };
    assert!(matches!(store.reply(&part, FileResult::Done), Ok(Reply::Part { .. })));
    let head = Op::Head { key: "k".into() };
    assert_eq!(
        store.reply(&head, FileResult::Size(7)),
        Ok(Reply::Head { size: 7, etag: String::new() })
    );
    let abort = Op::AbortUpload { key: "k".into(), upload_id: "1".into() };
    assert_eq!(store.reply(&abort, FileResult::NotFound), Ok(Reply::Deleted));
    assert_eq!(store.reply(&abort, FileResult::Done), Ok(Reply::Deleted));
    let list = Op::List { prefix: String::new(), after: None };
    assert_eq!(
        store.reply(
            &list,
            FileResult::Entries(vec![
                ("b".into(), 2),
                (format!("{WORK}/tmp-1"), 9),
                ("a".into(), 1),
            ])
        ),
        Ok(Reply::Listing { objects: vec![("a".into(), 1), ("b".into(), 2)], next: None })
    );
    for (op, result) in [
        (head.clone(), FileResult::Bytes(vec![])),
        (put, FileResult::NotFound),
        (list, FileResult::Done),
        (Op::Get { key: "k".into(), range: None }, FileResult::Size(1)),
    ] {
        assert!(matches!(store.reply(&op, result), Err(ObjError::Transient(_))), "{op:?}");
    }
}

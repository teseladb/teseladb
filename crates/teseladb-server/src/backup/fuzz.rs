//! The routes of a backup and of a restore against random and damaged requests (039 FR-006): nothing panics; a request
//! of another path is not theirs; and a well-formed request reads as the operation it names.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::time::Instant;

use teseladb_bson::{Document, Value};
use teseladb_hlc::{Hlc, from_timestamp};
use teseladb_meta::command::RestoredModels;
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;
use teseladb_types::{GroupId, NodeId};

use super::{BACKUP, COLUMNS, Op, RESTORE, hex, mark_text, models_text, parse};
use crate::admin_http::{HttpRequest, Method};

const CASES: u64 = 20_000;

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

fn json(d: &Document) -> Vec<u8> {
    teseladb_rest::media::encode(d, teseladb_rest::media::Format::Relaxed)
        .expect("a document writes")
}

fn binary(bytes: Vec<u8>) -> Value {
    Value::Binary { subtype: 0, bytes }
}

fn request(
    method: Method,
    path: String,
    query: Vec<(String, String)>,
    body: Vec<u8>,
) -> HttpRequest {
    HttpRequest { method, path, query, body }
}

fn mark(rng: &mut StdRng) -> Hlc {
    from_timestamp((rng.random(), rng.random()))
}

/// A well-formed request of one of the routes and the operation it names.
fn well_formed(rng: &mut StdRng) -> (HttpRequest, Op) {
    let range = rng.random_range(0..1_000u64);
    let node = rng.random_range(0..10u64);
    let file: u32 = rng.random_range(0..64);
    let offset: u64 = rng.random();
    let at = mark(rng);
    let text = |name: &str, value: String| (name.to_owned(), value);
    let get = |path: String, query| request(Method::Get, path, query, Vec::new());
    let post = |path: String, query, d: &Document| request(Method::Post, path, query, json(d));
    let (group, replica) = (GroupId(range), NodeId(node));
    match rng.random_range(0..8u8) {
        0 => {
            let query = vec![text("at", mark_text(at))];
            (request(Method::Post, BACKUP.to_owned(), query, Vec::new()), Op::Start(Some(at)))
        }
        1 => {
            let interval = (fuzz::random_bytes(rng, 32), fuzz::random_bytes(rng, 32));
            let query = vec![
                text("at", mark_text(at)),
                text("start", hex(&interval.0)),
                text("end", hex(&interval.1)),
                text("offset", offset.to_string()),
            ];
            let op = Op::Fetch { range: group, at, interval, file, offset };
            (get(format!("{BACKUP}/{range}/{file}"), query), op)
        }
        2 => {
            let query = vec![text("at", mark_text(at))];
            (request(Method::Post, format!("{BACKUP}/end"), query, Vec::new()), Op::End(at))
        }
        3 => {
            let (backup, columns): ([u8; 32], u8) =
                (std::array::from_fn(|_| rng.random()), rng.random());
            let body =
                Document::new().with("backup", hex(&backup)).with(COLUMNS, i32::from(columns));
            (post(format!("{RESTORE}/prepare"), Vec::new(), &body), Op::Prepare { backup, columns })
        }
        4 => (get(format!("{RESTORE}/{range}/{node}"), Vec::new()), Op::Held(group, replica)),
        5 => {
            let data = fuzz::random_bytes(rng, 256);
            let body = Document::new().with("data", binary(data.clone()));
            let query = vec![text("offset", offset.to_string())];
            let op = Op::Piece { range: group, node: replica, file, offset, data };
            (post(format!("{RESTORE}/{range}/{node}/{file}"), query, &body), op)
        }
        6 => {
            let body = Document::new().with("files", i64::from(file)).with("taken", mark_text(at));
            let op = Op::Ingest { range: group, node: replica, files: file, taken: at };
            (post(format!("{RESTORE}/{range}/{node}/ingest"), Vec::new(), &body), op)
        }
        _ => {
            let body = Document::new().with("models", models_text(&RestoredModels::default()));
            (post(format!("{RESTORE}/finish"), Vec::new(), &body), Op::Finish(Box::default()))
        }
    }
}

/// Gives `req` to the routes.
fn route(req: &HttpRequest) {
    let routes = req.path.starts_with(BACKUP) || req.path.starts_with(RESTORE);
    let parsed = parse(req);
    assert!(routes || parsed.is_none(), "{:?} is not the routes'", req.path);
}

#[test]
fn a_well_formed_request_reads_as_the_operation_it_names() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4241_434b,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let (req, op) = well_formed(rng);
            assert_eq!(parse(&req), Some(Ok(op)), "{req:?}");
        },
    );
}

#[test]
fn damaged_requests_of_the_backup_and_the_restore_give_an_operation_an_error_or_nothing() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4241_434c,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let (req, _) = well_formed(rng);
            let (other, _) = well_formed(rng);
            let mut damaged = req.clone();
            match rng.random_range(0..4u8) {
                0 => {
                    let path = fuzz::damage(rng, req.path.as_bytes(), 3, other.path.as_bytes());
                    damaged.path = String::from_utf8_lossy(&path).into_owned();
                }
                1 => {
                    let at = rng.random_range(0..=damaged.query.len());
                    let name = *fuzz::pick(rng, &["at", "start", "end", "offset", "x", ""]);
                    let value = *fuzz::pick(
                        rng,
                        &["now", "1.2", "1,2", "-1", "", "18446744073709551616", "a.b"],
                    );
                    damaged.query.insert(at, (name.to_owned(), value.to_owned()));
                }
                2 => damaged.body = fuzz::damage(rng, &req.body, 4, &other.body),
                _ => damaged.method = *fuzz::pick(rng, &[Method::Get, Method::Post]),
            }
            route(&damaged);
        },
    );
}

//! The routes of a backup and of a restore against random and damaged requests (007 FR-021, FR-037, 025 FR-056,
//! FR-068, FR-092): `POST /admin/backup`, the fetches of its files, and the restore's `prepare` (with the column
//! pieces of the backup's manifest), pieces, `ingest` and `finish` (with the backup's catalog, which becomes the
//! `RestoreCatalog` entry), with paths, parameters and Extended JSON bodies drawn at random and then damaged.
//! Nothing panics; a request of another path is not the routes'; a well-formed request reads as the operation it
//! names; and the catalog of a `finish` becomes an entry or a refusal.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::time::Instant;

use teseladb_bson::{Document, Value};
use teseladb_hlc::{Hlc, from_timestamp};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;
use teseladb_types::{GroupId, NodeId};

use super::{BACKUP, COLUMNS, Op, RESTORE, mark_text, parse, restore_catalog};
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
    match rng.random_range(0..6u8) {
        0 => {
            let at = mark(rng);
            let query = vec![("at".to_owned(), mark_text(at))];
            (request(Method::Post, BACKUP.to_owned(), query, Vec::new()), Op::Start(Some(at)))
        }
        1 => {
            let at = mark(rng);
            let query =
                vec![("at".to_owned(), mark_text(at)), ("offset".to_owned(), offset.to_string())];
            let path = format!("{BACKUP}/{range}/{file}");
            let op = Op::Fetch { range: GroupId(range), at, file, offset };
            (request(Method::Get, path, query, Vec::new()), op)
        }
        2 => {
            let columns: u8 = rng.random();
            let body = json(&Document::new().with(COLUMNS, i32::from(columns)));
            let path = format!("{RESTORE}/prepare");
            (request(Method::Post, path, Vec::new(), body), Op::Prepare { columns })
        }
        3 => {
            let data = fuzz::random_bytes(rng, 256);
            let body = json(&Document::new().with("data", binary(data.clone())));
            let path = format!("{RESTORE}/{range}/{node}/{file}");
            let query = vec![("offset".to_owned(), offset.to_string())];
            let op = Op::Piece { range: GroupId(range), node: NodeId(node), file, offset, data };
            (request(Method::Post, path, query, body), op)
        }
        4 => {
            let at = mark(rng);
            let (time, increment) = teseladb_hlc::to_timestamp(at);
            let body = json(
                &Document::new()
                    .with("files", i64::from(file))
                    .with("at", Value::Timestamp { time, increment }),
            );
            let path = format!("{RESTORE}/{range}/{node}/ingest");
            let op = Op::Ingest { range: GroupId(range), node: NodeId(node), files: file, at };
            (request(Method::Post, path, Vec::new(), body), op)
        }
        _ => {
            let catalog = fuzz::random_bytes(rng, 256);
            let body = json(&Document::new().with("catalog", binary(catalog.clone())));
            let path = format!("{RESTORE}/finish");
            (
                request(Method::Post, path, Vec::new(), body),
                Op::Finish { catalog, security_parameters: false },
            )
        }
    }
}

/// Gives `req` to the routes, and the catalog of a `finish` to the restore.
fn route(req: &HttpRequest) {
    let routes = req.path.starts_with(BACKUP) || req.path.starts_with(RESTORE);
    let parsed = parse(req);
    assert!(routes || parsed.is_none(), "{:?} is not the routes'", req.path);
    if let Some(Ok(Op::Finish { catalog, .. })) = parsed {
        let _ = restore_catalog(&catalog);
    }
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
                    let name = *fuzz::pick(rng, &["at", "offset", "x", ""]);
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

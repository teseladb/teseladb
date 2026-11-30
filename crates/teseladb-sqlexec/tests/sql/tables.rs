//! The four tables of the operator queries (`events`, `users`, `sessions`, `segments`) at a small scale, made from a
//! fixed seed as the corpus's generator makes them, and the same rows as structs for the oracles.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema};

/// The rows of `events`.
pub const EVENTS: u64 = 3000;
/// The rows of `users`.
pub const USERS: u64 = 300;
/// The rows of `sessions`.
pub const SESSIONS: u64 = 800;
/// The rows of `segments`.
pub const SEGMENTS: u64 = 10;
/// The countries: few, so the filters of the corpus keep some rows.
pub const COUNTRIES: [&str; 8] = ["DE", "ES", "FR", "IT", "NL", "PT", "SE", "US"];
/// The devices.
pub const DEVICES: [&str; 5] = ["desktop", "mobile", "tablet", "tv", "watch"];
/// The segments of the users.
pub const USER_SEGMENTS: [&str; 8] = ["a", "b", "c", "d", "e", "f", "g", "h"];
const ROWS_PER_BATCH: u64 = 700;

fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn bits(tag: u64, n: u64) -> (u64, u64, u64) {
    let a = mix((20_261_129u64 << 32) ^ (tag << 40) ^ n);
    let b = mix(a);
    (a, b, mix(b))
}

/// A row of `events`.
#[derive(Debug, Clone)]
pub struct Event {
    pub id: i64,
    pub user_id: i64,
    pub session_id: i64,
    pub ts: i64,
    pub country: &'static str,
    pub device: &'static str,
    pub amount: f64,
    pub qty: i64,
}

/// A row of `users`.
#[derive(Debug, Clone)]
pub struct User {
    pub id: i64,
    pub segment: &'static str,
    pub score: f64,
    pub country: &'static str,
}

/// A row of `sessions`.
#[derive(Debug, Clone)]
pub struct Session {
    pub id: i64,
    pub user_id: i64,
    pub pages: i64,
}

/// A row of `segments`.
#[derive(Debug, Clone)]
pub struct Segment {
    pub name: String,
    pub lo: f64,
    pub hi: f64,
}

/// The rows of `events`.
pub fn events() -> Vec<Event> {
    (0..EVENTS)
        .map(|n| {
            let (a, b, c) = bits(0x4556_4E54, n);
            Event {
                id: n as i64 + 1,
                // Some events name a user that does not exist, and some users have no events.
                user_id: 21 + (a % USERS) as i64,
                session_id: 1 + (b % (SESSIONS + 40)) as i64,
                ts: (c % 31_536_000) as i64,
                country: COUNTRIES[((a >> 40) % COUNTRIES.len() as u64) as usize],
                device: DEVICES[((b >> 40) % DEVICES.len() as u64) as usize],
                amount: ((c >> 32) % 100_000) as f64 / 100.0,
                qty: 1 + ((c >> 56) % 9) as i64,
            }
        })
        .collect()
}

/// The rows of `users`.
pub fn users() -> Vec<User> {
    (0..USERS)
        .map(|n| {
            let (a, b, _) = bits(0x5553_4552, n);
            User {
                id: n as i64 + 1,
                segment: USER_SEGMENTS[(a % USER_SEGMENTS.len() as u64) as usize],
                score: (b % 100_000) as f64 / 100.0,
                country: COUNTRIES[((a >> 40) % COUNTRIES.len() as u64) as usize],
            }
        })
        .collect()
}

/// The rows of `sessions`.
pub fn sessions() -> Vec<Session> {
    (0..SESSIONS)
        .map(|n| {
            let (a, b, _) = bits(0x5345_5353, n);
            Session {
                id: n as i64 + 1,
                user_id: 1 + (a % USERS) as i64,
                pages: 1 + (b % 50) as i64,
            }
        })
        .collect()
}

/// The rows of `segments`.
pub fn segments() -> Vec<Segment> {
    (0..SEGMENTS)
        .map(|n| Segment {
            name: format!("s{n}"),
            lo: n as f64 * 100.0,
            hi: (n + 1) as f64 * 100.0,
        })
        .collect()
}

fn ints(values: impl Iterator<Item = i64>) -> ArrayRef {
    Rc::new(Int64Array::from_iter_values(values))
}

fn floats(values: impl Iterator<Item = f64>) -> ArrayRef {
    Rc::new(Float64Array::from_iter_values(values))
}

fn texts<'a>(values: impl Iterator<Item = &'a str>) -> ArrayRef {
    Rc::new(StringArray::from_iter_values(values))
}

fn batches<T>(
    rows: &[T],
    schema: Schema,
    columns: impl Fn(&[T]) -> Vec<ArrayRef>,
) -> Vec<RecordBatch> {
    let schema = Rc::new(schema);
    rows.chunks(ROWS_PER_BATCH as usize)
        .map(|chunk| RecordBatch::try_new(Rc::clone(&schema), columns(chunk)).expect("a batch"))
        .collect()
}

/// The four tables as batches.
pub fn all() -> Vec<(&'static str, Vec<RecordBatch>)> {
    let int = |name: &str| Field::new(name, DataType::Int64, false);
    let float = |name: &str| Field::new(name, DataType::Float64, false);
    let utf8 = |name: &str| Field::new(name, DataType::Utf8, false);
    vec![
        (
            "events",
            batches(
                &events(),
                Schema::new(vec![
                    int("_id"),
                    int("user_id"),
                    int("session_id"),
                    int("ts"),
                    utf8("country"),
                    utf8("device"),
                    float("amount"),
                    int("qty"),
                ]),
                |rows| {
                    vec![
                        ints(rows.iter().map(|r| r.id)),
                        ints(rows.iter().map(|r| r.user_id)),
                        ints(rows.iter().map(|r| r.session_id)),
                        ints(rows.iter().map(|r| r.ts)),
                        texts(rows.iter().map(|r| r.country)),
                        texts(rows.iter().map(|r| r.device)),
                        floats(rows.iter().map(|r| r.amount)),
                        ints(rows.iter().map(|r| r.qty)),
                    ]
                },
            ),
        ),
        (
            "users",
            batches(
                &users(),
                Schema::new(vec![int("_id"), utf8("segment"), float("score"), utf8("country")]),
                |rows| {
                    vec![
                        ints(rows.iter().map(|r| r.id)),
                        texts(rows.iter().map(|r| r.segment)),
                        floats(rows.iter().map(|r| r.score)),
                        texts(rows.iter().map(|r| r.country)),
                    ]
                },
            ),
        ),
        (
            "sessions",
            batches(
                &sessions(),
                Schema::new(vec![int("_id"), int("user_id"), int("pages")]),
                |rows| {
                    vec![
                        ints(rows.iter().map(|r| r.id)),
                        ints(rows.iter().map(|r| r.user_id)),
                        ints(rows.iter().map(|r| r.pages)),
                    ]
                },
            ),
        ),
        (
            "segments",
            batches(
                &segments(),
                Schema::new(vec![utf8("name"), float("lo"), float("hi")]),
                |rows| {
                    vec![
                        texts(rows.iter().map(|r| r.name.as_str())),
                        floats(rows.iter().map(|r| r.lo)),
                        floats(rows.iter().map(|r| r.hi)),
                    ]
                },
            ),
        ),
    ]
}

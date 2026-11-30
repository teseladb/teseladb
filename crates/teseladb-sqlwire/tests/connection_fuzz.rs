//! Messages in any order and with any contents, after the authentication, give answers or errors and never a
//! panic of the connection (025 FR-092): portals that do not exist, binds with wrong counts and formats, executes
//! after cancellations, statements of every kind.

mod support;

use support::{FakeEngine, Harness, USER};
use teseladb_sqltest::rand::StdRng;
use teseladb_sqlwire::messages::{Frontend, Target};

const CASES: usize = if cfg!(miri) { 20 } else { 2_000 };
const STEPS: usize = 40;

const QUERIES: [&str; 9] = [
    "SELECT n FROM t",
    "SELECT $1",
    "BEGIN",
    "COMMIT",
    "DISCARD ALL",
    "DEALLOCATE ALL",
    "INSERT INTO t VALUES (1)",
    "SELECT nonsense",
    "",
];

fn pick<'a>(rng: &mut StdRng, items: &[&'a str]) -> &'a str {
    items[rng.random_range(0..items.len())]
}

fn name(rng: &mut StdRng) -> String {
    pick(rng, &["", "s", "p", "s2"]).to_owned()
}

fn message(rng: &mut StdRng) -> Frontend {
    match rng.random_range(0..9u32) {
        0 => Frontend::Query(pick(rng, &QUERIES).to_owned()),
        1 => Frontend::Parse {
            name: name(rng),
            query: pick(rng, &QUERIES).to_owned(),
            param_types: (0..rng.random_range(0..3usize))
                .map(|_| rng.random_range(0..30u32))
                .collect(),
        },
        2 => Frontend::Bind {
            portal: name(rng),
            statement: name(rng),
            param_formats: (0..rng.random_range(0..3usize))
                .map(|_| rng.random_range(0..3i16))
                .collect(),
            params: (0..rng.random_range(0..3usize))
                .map(|_| {
                    if rng.random_bool(0.2) {
                        None
                    } else {
                        let mut v = vec![0u8; rng.random_range(0..10usize)];
                        rng.fill_bytes(&mut v);
                        Some(v)
                    }
                })
                .collect(),
            result_formats: (0..rng.random_range(0..3usize))
                .map(|_| rng.random_range(0..2i16))
                .collect(),
        },
        3 => Frontend::Execute { portal: name(rng), max_rows: rng.random_range(-1..4i32) },
        4 => Frontend::Describe {
            target: if rng.random_bool(0.5) { Target::Statement } else { Target::Portal },
            name: name(rng),
        },
        5 => Frontend::Close {
            target: if rng.random_bool(0.5) { Target::Statement } else { Target::Portal },
            name: name(rng),
        },
        6 => Frontend::Flush,
        7 => Frontend::CopyData(vec![1, 2]),
        _ => Frontend::Sync,
    }
}

#[test]
fn messages_in_any_order_give_answers_or_errors() {
    let mut rng = StdRng::seed_from_u64(0x434f_4e4e);
    for _ in 0..CASES {
        let mut h = Harness::ready(FakeEngine::with_user(USER, "admin"));
        for _ in 0..STEPS {
            if rng.random_bool(0.05) {
                h.conn.cancel();
            }
            let m = message(&mut rng);
            h.send(&[m]);
        }
        h.send(&[Frontend::Sync]);
        assert!(h.conn.is_ready());
    }
}

//! What a connection asks of the ranges from its start to its first statements: work counted, not time.

use teseladb_keys::rel::split;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_rel_core::ids::pg_class::RELATION_RELATION_ID;
use teseladb_rel_core::ids::pg_database::DATABASE_RELATION_ID;
use teseladb_rel_session::dispatch;
use teseladb_rel_session::start::{self, Login, Progress};
use teseladb_sqlwire::rel::cancel::{BackendId, CancelKey};
use teseladb_sqlwire::rel::start::{Replication, Startup};

use crate::asking::Ruled;
use crate::statements::Client;

const RULES: &str = "local all all trust";

/// The first number of the tables of the users.
const FIRST_OF_USERS: u32 = 16_384;

/// The start of a connection of a role to the database of the product.
fn login(c: &Client, role: &str) -> Login {
    let startup = Startup {
        protocol: 3,
        user: role.into(),
        database: PRODUCT_LOWER.into(),
        options: None,
        settings: vec![("application_name".into(), "a client".into())],
        replication: Replication::No,
    };
    let key = CancelKey { backend: BackendId(c.backend()), secret: vec![7; 32] };
    Login::new(startup, key)
}

/// Starts it, and it comes in.
fn enter(c: &mut Client, role: &str) {
    let went = login(c, role).begin(&mut c.session, &Ruled(RULES), start::Client::default());
    assert_eq!(went.expect("it comes in"), Progress::Ready);
    c.sent();
}

/// The same, and the error of one that does not come in.
fn refused(c: &Client, role: &str) -> String {
    let mut n = c.arriving();
    let went = login(&n, role).begin(&mut n.session, &Ruled(RULES), start::Client::default());
    went.expect_err("it does not come in").message
}

fn run(c: &mut Client, text: &str) -> String {
    let said = c.send(text);
    assert!(!said.contains("ERROR"), "{text}: {said}");
    said
}

fn ready() -> Client {
    let mut c = Client::new();
    for text in [
        "create table accounts (id bigint primary key, balance bigint not null, filler text not null)",
        "create table other (id bigint primary key, v int)",
        "insert into accounts select g, 0, '' from generate_series(1, 1000) g",
        "insert into other select g, 0 from generate_series(1, 1000) g",
        "analyze accounts, other",
        "create role ana login",
        "grant all on accounts, other to ana",
    ] {
        run(&mut c, text);
    }
    c
}

/// The first statements of a session, one of each kind.
const FIRST: [&str; 7] = [
    "select balance from accounts where id = 7",
    "select count(*), sum(balance) from accounts where id between 10 and 109",
    "select a.id from accounts a join other o on o.id = a.id where a.id < 10 order by a.balance",
    "insert into other values (5000, 1)",
    "update accounts set balance = balance + 1 where id = 9",
    "delete from other where id = 5000",
    "select relname from pg_class where relname = 'accounts'",
];

/// The catalogs asked for since the last time, one for each request.
fn catalogs(c: &Client) -> Vec<u32> {
    let table = |key: &Vec<u8>| split(key).map(|(space, _, _)| space.table);
    c.cluster.take_requests().iter().filter_map(table).filter(|t| *t < FIRST_OF_USERS).collect()
}

#[test]
fn a_connection_to_a_core_that_served_the_database_asks_only_for_the_row_of_the_database() {
    let near = ready();
    for core in [&near, &near.elsewhere()] {
        for role in [PRODUCT_LOWER, "ana"] {
            let mut first = core.arriving();
            enter(&mut first, role);
            for text in FIRST {
                run(&mut first, text);
            }
            dispatch::end(&mut first.session).expect("it ends");
            let mut next = core.arriving();
            core.cluster.take_requests();
            enter(&mut next, role);
            // Its name is looked for before and after it is locked, by an index and by its row, and its row once more.
            let asked = catalogs(core);
            assert!(asked.iter().all(|t| *t == DATABASE_RELATION_ID.0), "{role}: {asked:?}");
            assert!(asked.len() <= 5, "{role}: {asked:?}");
            for text in &FIRST[..6] {
                run(&mut next, text);
                assert_eq!(catalogs(core), [0; 0], "{role}: {text}");
            }
            // The rows of the catalog it reads and, in a node without a replica of it, how much it takes now.
            run(&mut next, FIRST[6]);
            let asked = catalogs(core);
            assert!(asked.iter().all(|t| *t == RELATION_RELATION_ID.0), "{role}: {asked:?}");
            assert!(asked.len() <= 12, "{role}: {asked:?}");
            dispatch::end(&mut next.session).expect("it ends");
            assert_eq!(catalogs(core), [0; 0], "{role}: the end");
        }
    }
}

#[test]
fn a_connection_sees_what_another_session_changed_of_its_role_and_its_database() {
    let c = ready();
    let mut owner = c.another();
    let database = PRODUCT_LOWER;
    for core in [&c, &c.elsewhere()] {
        let enters = |shows: &str| {
            let mut n = core.arriving();
            enter(&mut n, "ana");
            let said = run(&mut n, "show work_mem");
            assert!(said.contains(shows), "{shows}: {said}");
        };
        enters("4MB");
        for (change, shows) in [
            ("alter role all set work_mem = '5MB'".to_owned(), "5MB"),
            (format!("alter database {database} set work_mem = '6MB'"), "6MB"),
            ("alter role ana set work_mem = '7MB'".to_owned(), "7MB"),
            (format!("alter role ana in database {database} set work_mem = '8MB'"), "8MB"),
            (format!("alter role ana in database {database} reset all"), "7MB"),
            ("alter role ana reset all".to_owned(), "6MB"),
            (format!("alter database {database} reset all"), "5MB"),
            ("alter role all reset all".to_owned(), "4MB"),
        ] {
            run(&mut owner, &change);
            enters(shows);
        }
        for (change, undo, says) in [
            ("alter role ana nologin", "alter role ana login", "is not permitted to log in"),
            (
                &*format!("revoke connect on database {database} from public"),
                &*format!("grant connect on database {database} to public"),
                "permission denied for database",
            ),
            (
                "alter role ana connection limit 0",
                "alter role ana connection limit -1",
                "too many connections for role",
            ),
        ] {
            run(&mut owner, change);
            let said = refused(core, "ana");
            assert!(said.contains(says), "{change}: {said}");
            run(&mut owner, undo);
            enters("4MB");
        }
    }
}

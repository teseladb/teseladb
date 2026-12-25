//! The cases of `transactions` and `errors` of the battery that need no SQL: the texts are those of its outputs.

use super::*;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::services::ScanSpec;
use teseladb_rel_core::{Datum, Oid};
use teseladb_rel_testkit::Kit;

struct Client {
    kit: Kit,
    table: Oid,
}

type Statement = fn(&mut Session) -> SqlResult<()>;

impl Client {
    fn new() -> Client {
        let mut kit = Kit::new(&[]);
        let table = kit.table("t", &[("a", pg_type::INT4OID)], &["a"]);
        Client { kit, table }
    }

    /// Runs a statement as the main loop does.
    fn run(&mut self, f: impl FnOnce(&mut Session) -> SqlResult<()>) -> Result<(), String> {
        let s = &mut self.kit.session;
        let result = start_transaction_command(s)
            .and_then(|()| f(s))
            .and_then(|()| commit_transaction_command(s));
        result.map_err(|e| {
            abort_current_transaction(s).unwrap();
            e.message
        })
    }

    fn all(&mut self, statements: &[Statement]) {
        for f in statements {
            self.run(f).unwrap();
        }
    }

    fn insert(&mut self, a: i32) -> Result<(), String> {
        let table = self.table;
        self.run(|s| {
            let rel = s.relation(table)?;
            let row = teseladb_rel_core::Row(vec![Some(Datum::Int4(a))]);
            s.store().insert(s, &rel, &row, None).map(drop)
        })
    }

    fn fail(&mut self) {
        let e = self.run(|_| Err(SqlError::new(states::DIVISION_BY_ZERO, "division by zero")));
        assert_eq!(e, Err("division by zero".into()));
    }

    fn rows(&mut self) -> Vec<i32> {
        let s = &mut self.kit.session;
        let rel = s.relation(self.table).unwrap();
        let mut scan = s.store().scan(s, &rel, ScanSpec::default()).unwrap();
        let mut rows = Vec::new();
        while let Some(r) = scan.next(s, Default::default()).unwrap() {
            rows.push(r.row.get(1).unwrap().as_i32().unwrap());
        }
        rows
    }

    fn code(&mut self) -> char {
        transaction_block_status_code(&mut self.kit.session)
    }

    fn last_notice(&self) -> String {
        self.kit.notices.borrow().last().map(|n| n.message.clone()).unwrap_or_default()
    }
}

fn commit_block(s: &mut Session) -> SqlResult<()> {
    end_transaction_block(s, false).map(drop)
}

fn rollback_block(s: &mut Session) -> SqlResult<()> {
    user_abort_transaction_block(s, false)
}

#[test]
fn a_statement_alone_commits_or_is_undone() {
    let mut c = Client::new();
    c.insert(1).unwrap();
    c.fail();
    assert_eq!((c.rows(), c.code()), (vec![1], 'I'));
}

#[test]
fn a_block_commits_and_rolls_back() {
    let mut c = Client::new();
    c.all(&[begin_transaction_block]);
    c.insert(1).unwrap();
    assert_eq!(c.code(), 'T');
    c.all(&[commit_block, begin_transaction_block]);
    c.insert(2).unwrap();
    c.all(&[rollback_block]);
    assert_eq!((c.rows(), c.code()), (vec![1], 'I'));
}

#[test]
fn a_failed_block_waits_for_its_end_and_its_commit_undoes_it() {
    let mut c = Client::new();
    c.all(&[begin_transaction_block]);
    c.insert(1).unwrap();
    c.fail();
    assert_eq!(c.code(), 'E');
    assert!(is_aborted_transaction_block_state(&mut c.kit.session));
    c.run(|s| end_transaction_block(s, false).map(|committed| assert!(!committed))).unwrap();
    assert_eq!((c.rows(), c.code()), (vec![], 'I'));
}

#[test]
fn savepoints_undo_what_came_after_them() {
    let mut c = Client::new();
    c.all(&[begin_transaction_block]);
    c.insert(18).unwrap();
    c.all(&[|s| define_savepoint(s, "one")]);
    c.insert(19).unwrap();
    c.all(&[|s| define_savepoint(s, "two")]);
    c.insert(20).unwrap();
    c.all(&[|s| rollback_to_savepoint(s, "one")]);
    c.insert(21).unwrap();
    c.all(&[|s| rollback_to_savepoint(s, "one")]);
    c.insert(22).unwrap();
    c.all(&[commit_block]);
    assert_eq!(c.rows(), [18, 22]);
}

#[test]
fn a_savepoint_revives_a_failed_block() {
    let mut c = Client::new();
    c.all(&[begin_transaction_block, |s| define_savepoint(s, "one")]);
    c.insert(1).unwrap();
    c.all(&[|s| define_savepoint(s, "two")]);
    c.fail();
    assert_eq!(c.code(), 'E');
    c.all(&[|s| rollback_to_savepoint(s, "one")]);
    assert_eq!(c.code(), 'T');
    c.insert(2).unwrap();
    c.all(&[|s| release_savepoint(s, "one"), commit_block]);
    assert_eq!(c.rows(), [2]);
}

#[test]
fn a_rollback_undoes_open_savepoints() {
    let mut c = Client::new();
    c.all(&[begin_transaction_block, |s| define_savepoint(s, "one")]);
    c.insert(1).unwrap();
    c.all(&[|s| define_savepoint(s, "two")]);
    c.fail();
    c.all(&[rollback_block]);
    assert_eq!((c.rows(), c.code()), (vec![], 'I'));
}

#[test]
fn savepoints_that_are_not_there() {
    let mut c = Client::new();
    c.all(&[begin_transaction_block]);
    let e = c.run(|s| rollback_to_savepoint(s, "x")).unwrap_err();
    assert_eq!(e, "savepoint \"x\" does not exist");
    c.all(&[rollback_block, begin_transaction_block, |s| define_savepoint(s, "y")]);
    let e = c.run(|s| release_savepoint(s, "x")).unwrap_err();
    assert_eq!(e, "savepoint \"x\" does not exist");
    assert_eq!(c.code(), 'E');
}

/// One that failed was undone before its block ends.
#[test]
fn chains_after_an_error_keep_the_modes() {
    let of = |c: &mut Client| {
        let s = &mut c.kit.session;
        let txn = s.txn();
        (txn.isolation(s), txn.read_only(s), txn.deferrable(s))
    };
    let ends: [Statement; 2] =
        [|s| end_transaction_block(s, true).map(drop), |s| user_abort_transaction_block(s, true)];
    for end in ends {
        let mut c = Client::new();
        c.all(&[begin_transaction_block, |s| {
            let isolation = Some(Isolation::Serializable);
            let (read_only, deferrable) = (Some(true), Some(true));
            s.txn().set_modes(s, TxnModes { isolation, read_only, deferrable })
        }]);
        for _ in 0..2 {
            c.fail();
            c.run(end).unwrap();
            assert_eq!((c.code(), of(&mut c)), ('T', (Isolation::Serializable, true, true)));
        }
        c.fail();
        c.all(&[rollback_block, begin_transaction_block]);
        assert_eq!(of(&mut c), (Isolation::ReadCommitted, false, false));
    }
}

#[test]
fn chains_keep_the_modes() {
    let mut c = Client::new();
    c.kit.session.guc.set("default_transaction_isolation", "repeatable read");
    c.all(&[begin_transaction_block]);
    c.kit.session.guc.set("default_transaction_isolation", "read committed");
    c.insert(1).unwrap();
    c.all(&[|s| end_transaction_block(s, true).map(drop)]);
    let s = &mut c.kit.session;
    assert_eq!(s.txn().isolation(s), Isolation::RepeatableRead);
    assert_eq!(c.code(), 'T');
    c.fail();
    c.all(&[|s| user_abort_transaction_block(s, true)]);
    let s = &mut c.kit.session;
    assert_eq!((s.txn().isolation(s), s.txn().depth(s)), (Isolation::RepeatableRead, 1));
}

#[test]
fn outside_a_block() {
    let mut c = Client::new();
    c.all(&[commit_block]);
    assert_eq!(c.last_notice(), "there is no transaction in progress");
    for (statement, chain) in [("COMMIT", true), ("ROLLBACK", true)] {
        let e = c.run(|s| match statement {
            "COMMIT" => end_transaction_block(s, chain).map(drop),
            _ => user_abort_transaction_block(s, chain),
        });
        let text = format!("{statement} AND CHAIN can only be used in transaction blocks");
        assert_eq!(e, Err(text));
    }
    c.all(&[begin_transaction_block, begin_transaction_block]);
    assert_eq!(c.last_notice(), "there is already a transaction in progress");
}

#[test]
fn an_implicit_block_takes_no_savepoints() {
    let cases: [(&str, Statement); 3] = [
        ("SAVEPOINT", |s| define_savepoint(s, "sp")),
        ("RELEASE SAVEPOINT", |s| release_savepoint(s, "sp")),
        ("ROLLBACK TO SAVEPOINT", |s| rollback_to_savepoint(s, "sp")),
    ];
    for (name, statement) in cases {
        let mut c = Client::new();
        let e = c.run(|s| {
            begin_implicit_transaction_block(s);
            statement(s)
        });
        assert_eq!(e, Err(format!("{name} can only be used in transaction blocks")));
        assert_eq!(c.code(), 'I');
    }
}

#[test]
fn functions_catch_errors_inside_a_statement() {
    let mut c = Client::new();
    let table = c.table;
    c.run(|s| {
        begin_internal_sub_transaction(s, None)?;
        let rel = s.relation(table)?;
        s.store().truncate(s, &rel)?;
        rollback_and_release_current_sub_transaction(s)?;
        begin_internal_sub_transaction(s, None)?;
        release_current_sub_transaction(s)
    })
    .unwrap();
    assert_eq!(c.kit.session.txn().depth(&mut c.kit.session), 0);
}

#[test]
fn statements_that_cannot_be_undone() {
    let mut c = Client::new();
    c.run(|s| prevent_in_transaction_block(s, true, "VACUUM")).unwrap();
    let e = c.run(|s| prevent_in_transaction_block(s, false, "VACUUM")).unwrap_err();
    assert_eq!(e, "VACUUM cannot be executed from a function or procedure");
    let e = c.run(|s| require_transaction_block(s, true, "LOCK TABLE")).unwrap_err();
    assert_eq!(e, "LOCK TABLE can only be used in transaction blocks");
    c.all(&[begin_transaction_block]);
    let e = c.run(|s| prevent_in_transaction_block(s, true, "VACUUM")).unwrap_err();
    assert_eq!(e, "VACUUM cannot run inside a transaction block");
    abort_out_of_any_transaction(&mut c.kit.session).unwrap();
    assert_eq!(c.code(), 'I');
}

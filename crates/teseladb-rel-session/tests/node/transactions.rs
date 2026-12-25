//! The blocks of transactions as a client sees them. The answers are those of the reference.

use crate::statements::Client;

/// The modes of the transaction, a line with the three of them.
fn modes(c: &mut Client) -> String {
    let isolation = "current_setting('transaction_isolation')";
    let read_only = "current_setting('transaction_read_only')";
    let deferrable = "current_setting('transaction_deferrable')";
    let answer = c.send(&format!("select {isolation}, {read_only}, {deferrable}"));
    answer.lines().nth(1).unwrap_or_default().to_owned()
}

#[test]
fn a_chain_after_an_error_goes_on_with_the_modes_of_the_one_that_failed() {
    let mut c = Client::new();
    let ends = ["rollback and chain", "commit and chain"];
    c.send("start transaction isolation level repeatable read, read only, deferrable");
    for end in ends {
        c.send("select 1/0");
        assert_eq!(c.send(end), "[ROLLBACK]\n");
        assert_eq!(modes(&mut c), "repeatable read|on|on");
    }
    c.send("rollback");
    for end in ends {
        c.send("start transaction isolation level serializable");
        c.send("savepoint a");
        // Of the savepoint: it goes with it.
        c.send("set transaction read only");
        c.send("select 1/0");
        assert_eq!(c.send(end), "[ROLLBACK]\n");
        assert_eq!(modes(&mut c), "serializable|off|off");
        c.send("set transaction read only");
        c.send("select 1/0");
        assert_eq!(c.send(end), "[ROLLBACK]\n");
        assert_eq!(modes(&mut c), "serializable|on|off");
        c.send("rollback");
        assert_eq!(modes(&mut c), "read committed|off|off");
    }
}

/// The number of the command that wrote each row, in a table of everybody and in one of the session.
#[test]
fn a_transaction_sees_which_of_its_commands_wrote_each_row() {
    let mut c = Client::new();
    c.send("create table cm (a int); create temp table own (a int)");
    for table in ["cm", "own"] {
        let rows = |c: &mut Client| {
            let answer = c.send(&format!("select cmin, cmax, a from {table} order by a"));
            let rows = answer.lines().filter(|l| l.contains('|')).skip(1);
            rows.map(str::to_owned).collect::<Vec<_>>()
        };
        c.send("begin");
        c.send(&format!("insert into {table} values (1)"));
        c.send(&format!("insert into {table} values (2)"));
        assert_eq!(rows(&mut c), ["0|0|1", "1|1|2"]);
        c.send("rollback");

        c.send(&format!("insert into {table} values (1), (2)"));
        c.send("begin");
        // One that writes nothing has its number, and one that only reads has none.
        c.send(&format!("insert into {table} select 1 limit 0"));
        c.send("select 1");
        c.send(&format!("select a from {table} for update"));
        let update = format!("update {table} set a = a + 100 where a >= 2");
        let answer = c.send(&format!("{update} returning cmin, cmax, a"));
        assert!(answer.contains("2|2|102"), "{answer}");
        assert_eq!(rows(&mut c), ["0|0|1", "2|2|102"]);
        c.send("savepoint s");
        c.send(&update);
        assert_eq!(rows(&mut c), ["0|0|1", "3|3|202"]);
        c.send("rollback to s");
        // The number does not go back.
        c.send(&format!("insert into {table} values (300)"));
        assert_eq!(rows(&mut c)[2], "4|4|300");
        c.send("commit");
        assert_eq!(rows(&mut c), ["0|0|1", "0|0|102", "0|0|300"]);
    }
}

#[test]
fn every_transaction_of_a_procedure_has_its_time_and_the_statement_the_one_it_began_with() {
    let mut c = Client::new();
    c.send(
        "create procedure times() language plpgsql as $$ declare s timestamptz := statement_timestamp(); \
         t timestamptz := transaction_timestamp(); begin assert s = t; perform pg_sleep(0.001); commit; \
         assert statement_timestamp() = s and transaction_timestamp() > t; t := transaction_timestamp(); \
         perform pg_sleep(0.001); rollback; \
         assert statement_timestamp() = s and transaction_timestamp() > t; end $$",
    );
    assert_eq!(c.send("call times()"), "[CALL]\n");
}

/// Who a session is and what it may do, statement by statement.
#[test]
fn a_session_does_what_the_role_it_takes_may_do() {
    let mut c = Client::new();
    let texts = include_str!("roles.txt").trim_start_matches("> ");
    for case in texts.split("\n> ") {
        let (text, answer) = case.split_once('\n').unwrap();
        assert_eq!(c.send(text).trim_end(), answer.trim_end(), "{text}");
    }
}

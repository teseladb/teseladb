//! What the client reads of the statements that a rule adds, or puts in place of its own. The answers are those of the
//! reference.

use crate::sender::check;
use crate::statements::Client;

#[test]
fn the_rows_of_the_statements_of_a_rule_are_read() {
    let mut c = Client::new();
    check(
        &mut c,
        &[
            ("create table t (a int, b text); insert into t values (1, 'x'), (2, 'y')", "*"),
            (
                "create rule r as on delete to t do instead update t set b = b || '!' where a = old.a returning a, b",
                "[CREATE RULE]",
            ),
            ("delete from t where a = 1", "[DELETE 0]"),
            ("delete from t where a = 1 returning *", "a|b\n1|x!!\n[DELETE 0]"),
            ("prepare p as delete from t where a = 2 returning b, a", "[PREPARE]"),
            ("execute p", "b|a\ny!|2\n[DELETE 0]"),
            (
                "create rule n as on insert to t do also select a, b, new.a as added from t order by a",
                "[CREATE RULE]",
            ),
            ("insert into t values (3, 'z')", "a|b|added\n1|x!!|3\n2|y!|3\n3|z|3\n[INSERT 0 1]"),
        ],
    );
}

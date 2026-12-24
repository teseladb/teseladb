//! What is said of the objects, and the rules, against what the reference says.

use teseladb_rel_core::{SqlError, states};

use crate::sec_label::LabelProviders;
use crate::testing::{fails, kit, rows, run, script::check};

#[test]
fn the_comments_and_the_rules_are_those_of_the_reference() {
    check(&mut kit(), include_str!("../testing/data/said.out"));
}

#[test]
fn a_label_is_that_of_its_provider() {
    let mut kit = kit();
    let s = &mut kit.session;
    run(s, "create table t (a int)").unwrap();
    s.slot::<LabelProviders>().0.push(("dummy".to_owned(), |_, _, label| match label {
        Some("wrong") => {
            let text = "'wrong' is not a valid security label";
            Err(SqlError::new(states::INVALID_NAME, text))
        }
        _ => Ok(()),
    }));
    let labels = "select objsubid, provider, label from pg_seclabel order by 1, 2";
    run(s, "security label on table t is 'secret'; security label on column t.a is 'open'")
        .unwrap();
    assert_eq!(rows(s, labels).unwrap(), "0|dummy|secret\n1|dummy|open\n");
    run(s, "security label for dummy on table t is 'classified'").unwrap();
    assert_eq!(rows(s, labels).unwrap(), "0|dummy|classified\n1|dummy|open\n");
    run(s, "security label on table t is null").unwrap();
    assert_eq!(rows(s, labels).unwrap(), "1|dummy|open\n");
    let wrong = "'wrong' is not a valid security label";
    assert_eq!(fails(s, "security label on table t is 'wrong'"), wrong);
    let kind = "security labels are not supported for this type of object";
    assert_eq!(fails(s, "security label on extension plpgsql is 'secret'"), kind);
    s.slot::<LabelProviders>().0.push(("other".to_owned(), |_, _, _| Ok(())));
    let many = "must specify provider when multiple security label providers have been loaded";
    assert_eq!(fails(s, "security label on table t is 'secret'"), many);
    run(s, "security label for other on database template1 is 'shared'").unwrap();
    let shared = "select provider, label from pg_shseclabel";
    assert_eq!(rows(s, shared).unwrap(), "other|shared\n");
}

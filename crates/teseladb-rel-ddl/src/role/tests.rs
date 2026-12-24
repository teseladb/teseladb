//! The roles, as the reference has them.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, Session, SqlResult};
use teseladb_rel_nodes::hooks::Settings;
use teseladb_rel_nodes::{Node, VariableSetKind};
use teseladb_sqlwire::rel::password::{PasswordType, build_secret, password_type, verify_password};

use crate::testing::{fails, kit, rows, run, script};

#[test]
fn the_roles_are_those_of_the_reference() {
    script::check(&mut kit(), include_str!("../testing/data/roles.out"));
}

fn read(array: Option<&Datum>) -> SqlResult<Vec<String>> {
    let Some(array) = array else { return Ok(Vec::new()) };
    let array = Array::from_datum(array, ElementLayout::builtin(TEXTOID).expect("a layout"))?;
    array.values.iter().flatten().map(|v| Ok(v.as_str()?.to_owned())).collect()
}

fn write(values: Vec<String>) -> SqlResult<Option<Datum>> {
    if values.is_empty() {
        return Ok(None);
    }
    let values = values.iter().map(|v| Some(Datum::text(v))).collect();
    Array::vector(TEXTOID, values)
        .to_datum(ElementLayout::builtin(TEXTOID).expect("a layout"))
        .map(Some)
}

fn without(array: Option<&Datum>, name: &str) -> SqlResult<Vec<String>> {
    let is = |v: &String| v.split_once('=').is_some_and(|(n, _)| n == name);
    Ok(read(array)?.into_iter().filter(|v| !is(v)).collect())
}

/// Those of a session where every variable exists and everyone can set all of them.
pub(crate) fn settings(s: &mut Session) {
    let levels = *s.slot::<Settings>();
    *s.slot::<Settings>() = Settings {
        value: |_, set| {
            let first = match set.args.first() {
                Some(Node::A_Const(value)) => value.val.as_string().map(str::to_owned),
                _ => None,
            };
            Ok(first.filter(|_| set.kind == VariableSetKind::VarSetValue))
        },
        add: |_, old, name, value| {
            let mut values = without(old, name)?;
            values.push(format!("{name}={value}"));
            Ok(write(values)?.expect("a value"))
        },
        remove: |_, old, name| write(without(old, name)?),
        reset: |_, _| Ok(None),
        ..levels
    };
}

#[test]
fn the_variables_of_a_role_are_kept_for_a_database_or_for_all() {
    const KEPT: &str = "select setdatabase = 0, setrole = 0, setconfig from pg_db_role_setting \
                        order by 1, 2, 3";
    let mut kit = kit();
    let s = &mut kit.session;
    settings(s);
    run(s, "create role r; create role other createrole").unwrap();
    run(s, "alter role r set work_mem = 'a'; alter role r set enable_sort = 'b'").unwrap();
    run(s, "alter role r set work_mem = 'c'; alter role all set sort_mem = 'd'").unwrap();
    assert_eq!(rows(s, KEPT).unwrap(), "t|f|{enable_sort=b,work_mem=c}\nt|t|{sort_mem=d}\n");
    run(s, "alter role r reset work_mem; alter role r reset nothing").unwrap();
    run(s, "alter role all reset all; alter role other reset all").unwrap();
    assert_eq!(rows(s, KEPT).unwrap(), "t|f|{enable_sort=b}\n");
    let error = fails(s, "alter role r in database nowhere set work_mem = 'a'");
    assert_eq!(error, "database \"nowhere\" does not exist");
    script::become_role(s, "other").unwrap();
    let error = fails(s, "alter role r set work_mem = 'a'");
    assert!(error.starts_with("permission denied to alter role\n"), "{error}");
    let error = fails(s, "alter role all set work_mem = 'a'");
    assert!(error.starts_with("permission denied to alter setting\n"), "{error}");
    run(s, "alter role other set work_mem = 'mine'").unwrap();
    script::become_role(s, "").unwrap();
    run(s, "drop role r").unwrap();
    assert_eq!(rows(s, KEPT).unwrap(), "t|f|{work_mem=mine}\n");
}

#[test]
fn a_role_keeps_a_secret_and_not_its_password() {
    const KEPT: &str = "select rolpassword from pg_authid where rolname like 'p\\_%' order by 1";
    let mut kit = kit();
    let s = &mut kit.session;
    run(s, "create role p_a password 'x'; create role p_b password ''").unwrap();
    let told: Vec<_> = kit.notices.borrow_mut().drain(..).map(|n| n.message.to_string()).collect();
    assert_eq!(told, ["empty string is not a valid password, clearing password"]);
    let s = &mut kit.session;
    let secret = rows(s, KEPT).unwrap().trim_end().to_owned();
    assert_eq!(password_type(&secret), PasswordType::ScramSha256);
    assert!(verify_password("p_a", &secret, "x"));
    // A secret stays as it comes, also to give the same to another role.
    run(s, &format!("alter role p_b password '{secret}'; alter role p_a password null")).unwrap();
    run(s, "alter role p_b rename to p_c").unwrap();
    assert_eq!(rows(s, KEPT).unwrap(), format!("{secret}\n\n"));
    // The old kind has the name of the role in it.
    s.guc.set("password_encryption", "md5");
    run(s, "alter role p_a password 'x'; alter role p_c password null").unwrap();
    let secret = rows(s, KEPT).unwrap().trim_end().to_owned();
    assert_eq!(password_type(&secret), PasswordType::Md5);
    run(s, "alter role p_a rename to p_d").unwrap();
    assert_eq!(rows(s, KEPT).unwrap(), "\n\n");
    // The secret of an empty password is as an empty one.
    let empty = build_secret("", b"some salt", 4096);
    run(s, &format!("alter role p_c password '{empty}'")).unwrap();
    assert_eq!(rows(s, KEPT).unwrap(), "\n\n");
}

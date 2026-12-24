use std::cell::RefCell;

use teseladb_rel_nodes::pipeline::UtilityResult;
use teseladb_rel_nodes::{Node, Query, RawStmt};

use super::*;
use crate::acl::{Acl, PUBLIC};
use crate::bootstrap::BOOTSTRAP_SUPERUSER;
use crate::testing::kit;

thread_local! {
    /// The statements that ran, with the path of the schemas they ran in.
    static RAN: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

/// Stages that take each statement as a command and write it down.
fn stages(s: &mut Session) {
    let stages = s.slot::<Pipeline>();
    stages.parse = |_, text| {
        let of = |stmt: &str| RawStmt { stmt: Some(Node::string(stmt)), ..RawStmt::default() };
        Ok(text.split(";\n").filter(|t| !t.trim().is_empty()).map(of).collect())
    };
    stages.analyze = |_, raw, _, _| {
        let command_type = CmdType::CmdUtility;
        Ok(Query { command_type, utility_stmt: raw.stmt.clone(), ..Query::default() })
    };
    stages.utility = |s, plan, _, _, _| {
        let text = plan.utility_stmt.as_ref().and_then(Node::as_string).unwrap_or_default();
        let path = s.guc.get("search_path").unwrap_or_default().to_owned();
        RAN.with_borrow_mut(|ran| ran.push((text.trim().to_owned(), path)));
        Ok(UtilityResult::default())
    };
}

#[test]
fn a_new_cluster_runs_every_statement_in_its_order_and_in_the_schema_of_the_system() {
    let mut kit = kit();
    let s = &mut kit.session;
    stages(s);
    let path = s.guc.get("search_path").unwrap_or_default().to_owned();
    let mut asked = Oid::INVALID;
    install(
        s,
        |s| {
            let catalog = s.catalog();
            asked = catalog.new_oid(s, PgClass::CATALOG)?;
            run(s, "in the middle")
        },
        |s| run(s, "the last"),
    )
    .unwrap();
    assert!(asked >= FIRST_UNPINNED && asked < Oid::FIRST_NORMAL);
    assert_eq!(s.guc.get("search_path").unwrap_or_default().to_owned(), path);
    let catalog = s.catalog();
    assert!(catalog.new_oid(s, PgClass::CATALOG).unwrap() >= Oid::FIRST_NORMAL);
    let ran = RAN.take();
    assert!(ran.iter().all(|(_, path)| path == "pg_catalog"));
    let at = |start: &str| ran.iter().position(|(text, _)| text.starts_with(start)).expect(start);
    let order = [
        at("CREATE OR REPLACE FUNCTION lpad"),
        at("CREATE VIEW pg_roles"),
        at("in the middle"),
        at("CREATE SCHEMA information_schema"),
        at("UPDATE information_schema.sql_implementation_info SET character_value = '19.00.0000'"),
        at("INSERT INTO information_schema.sql_features"),
        at("the last"),
    ];
    assert!(order.is_sorted(), "{order:?}");
}

#[test]
fn everyone_reads_the_new_relations_and_their_privileges_are_remembered() {
    let mut kit = kit();
    let s = &mut kit.session;
    let catalog = s.catalog();
    let own = Acl(Vec::new()).to_datum().unwrap();
    for (oid, relkind, relacl) in
        [(Oid(12500), b'v', None), (Oid(12501), b'v', Some(own.clone())), (Oid(12502), b'i', None)]
    {
        let form = PgClass {
            oid,
            relname: format!("r{oid}"),
            relkind,
            relacl,
            relowner: BOOTSTRAP_SUPERUSER,
            ..PgClass::default()
        };
        catalog.insert(s, PgClass::CATALOG, form.row()).unwrap();
    }
    let count = |s: &mut Session| s.catalog().scan(s, PgInitPrivs::CATALOG, &[]).unwrap().len();
    let before = count(s);
    privileges(s).unwrap();
    assert_eq!(count(s), before + 2);
    let mut acl = |oid: u32| {
        let rows = catalog.scan(s, PgClass::CATALOG, &[(1, Oid(oid).into())]).unwrap();
        PgClass::of(&rows[0]).unwrap().relacl
    };
    let open = Acl::from_datum(&acl(12500).unwrap()).unwrap();
    assert!(open.0.iter().any(|i| i.grantee == PUBLIC && i.bits == ACL_SELECT));
    assert_eq!((acl(12501), acl(12502)), (Some(own), None));
}

#[test]
fn a_version_is_written_as_the_standard_says() {
    assert_eq!(standard_version("19.0"), "19.00.0000");
    assert_eq!(standard_version("19beta1"), "19.00.0000");
    assert_eq!(standard_version("9.6.24"), "09.06.0024");
}

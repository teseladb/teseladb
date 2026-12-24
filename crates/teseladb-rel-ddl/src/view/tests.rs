use teseladb_rel_catalog::system_views;
use teseladb_rel_nodes::{Node, RawStmt};

use crate::testing::{kit, script};

#[test]
fn create_view_says_and_leaves_what_the_reference_does() {
    script::check(&mut kit(), include_str!("../testing/data/view.out"));
}

#[test]
fn the_statements_of_a_new_cluster_can_be_read() {
    let mut kit = kit();
    let mut read = |text: &str| {
        let statements = teseladb_rel_parse::parse(&mut kit.session, text).unwrap();
        let is_view = |raw: &&RawStmt| matches!(raw.stmt, Some(Node::ViewStmt(_)));
        (statements.len(), statements.iter().filter(is_view).count())
    };
    assert_eq!(read(system_views::FUNCTIONS), (45, 0));
    assert_eq!(read(system_views::VIEWS).1 + read(system_views::INFORMATION_SCHEMA).1, 151);
    let mut kit = crate::testing::kit();
    let features = teseladb_rel_parse::parse(&mut kit.session, system_views::FEATURES).unwrap();
    let Some(Node::InsertStmt(insert)) = &features[0].stmt else { panic!("no INSERT") };
    let Some(Node::SelectStmt(rows)) = &insert.select_stmt else { panic!("no rows") };
    assert_eq!(rows.values_lists.len(), 755);
}

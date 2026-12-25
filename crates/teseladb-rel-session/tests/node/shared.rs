//! The settings of the cluster and the nodes that are there.

use std::rc::Rc;

use teseladb_rel_session::node::shared::{
    alter_settings, appear, first_there, settings, there_until, zone,
};
use teseladb_rel_txn::port::Cluster;

use crate::ROOT;
use crate::cluster::TestCluster;

#[test]
fn a_setting_written_again_goes_to_the_end_and_all_go_at_once() {
    let cluster: Rc<dyn Cluster> = TestCluster::new();
    let alter = |name, value| alter_settings(&cluster, ROOT, name, value).unwrap();
    let now = || {
        let all = settings(&cluster, ROOT).unwrap();
        all.into_iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>()
    };
    assert!(now().is_empty());
    alter(Some("work_mem"), Some("8MB"));
    alter(Some("TimeZone"), Some("UTC"));
    alter(Some("Work_Mem"), Some("16MB"));
    assert_eq!(now(), ["TimeZone=UTC", "Work_Mem=16MB"]);
    alter(Some("timezone"), None);
    assert_eq!(now(), ["Work_Mem=16MB"]);
    alter(None, None);
    assert!(now().is_empty());
}

#[test]
fn the_time_zone_is_that_of_the_first_node_for_all() {
    let cluster: Rc<dyn Cluster> = TestCluster::new();
    let zone = |own| zone(&cluster, ROOT, own).unwrap();
    assert_eq!(zone("Europe/Madrid"), "Europe/Madrid");
    assert_eq!(zone("Asia/Tokyo"), "Europe/Madrid");
    // It is not one of the settings that somebody wrote, and does not go with them.
    assert!(settings(&cluster, ROOT).unwrap().is_empty());
    alter_settings(&cluster, ROOT, Some("work_mem"), Some("8MB")).unwrap();
    assert_eq!(settings(&cluster, ROOT).unwrap().len(), 1);
    alter_settings(&cluster, ROOT, None, None).unwrap();
    assert_eq!(zone("Asia/Tokyo"), "Europe/Madrid");
}

#[test]
fn a_node_is_there_until_it_says_or_goes() {
    let cluster: Rc<dyn Cluster> = TestCluster::new();
    let until = |node| there_until(&cluster, ROOT, node).unwrap();
    appear(&cluster, ROOT, 1, Some(5)).unwrap();
    appear(&cluster, ROOT, 2, Some(-7)).unwrap();
    appear(&cluster, ROOT, 1, Some(9)).unwrap();
    assert_eq!((until(1), until(2), until(3)), (Some(9), Some(-7), None));
    // The first is of those whose time is not over.
    let first = |now| first_there(&cluster, ROOT, now).unwrap();
    assert_eq!((first(-8), first(8), first(9)), (Some(1), Some(1), None));
    appear(&cluster, ROOT, 1, None).unwrap();
    assert_eq!((until(1), until(2)), (None, Some(-7)));
    assert_eq!((first(-8), first(-7)), (Some(2), None));
}

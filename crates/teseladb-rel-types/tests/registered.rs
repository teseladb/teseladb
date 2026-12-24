//! Every function of the files of the reference that this crate translates is registered, or is of another specification
//! for the reason given here. `scripts/gen-rel-scalar-functions.py` writes the list.

use teseladb_rel_core::FnTable;

/// The functions that another specification has: why, and their names.
const ELSEWHERE: &[(&str, &[&str])] = &[
    (
        "034: they tell the planner about a call",
        &[
            "generate_series_int4_support",
            "generate_series_int8_support",
            "generate_series_numeric_support",
            "generate_series_timestamp_support",
            "int8inc_support",
            "interval_support",
            "network_subset_support",
            "numeric_support",
            "time_support",
            "timestamp_support",
            "varbit_support",
            "varchar_support",
        ],
    ),
    (
        "030: they write a value as its array, its range or its enumeration does",
        &[
            "anyarray_out",
            "anyarray_send",
            "anycompatiblearray_out",
            "anycompatiblearray_send",
            "anycompatiblemultirange_out",
            "anycompatiblerange_out",
            "anyenum_out",
            "anymultirange_out",
            "anyrange_out",
        ],
    ),
    (
        "031: they answer from the catalogs",
        &[
            "current_schema",
            "current_schemas",
            "pg_basetype",
            "pg_column_is_updatable",
            "pg_get_catalog_foreign_keys",
            "pg_get_replica_identity_index",
            "pg_relation_is_updatable",
            "pg_tablespace_databases",
            "pg_tablespace_location",
        ],
    ),
    (
        "032: they measure or find what the store keeps",
        &[
            "pg_database_size_name",
            "pg_database_size_oid",
            "pg_filenode_relation",
            "pg_indexes_size",
            "pg_relation_filenode",
            "pg_relation_filepath",
            "pg_relation_size",
            "pg_table_size",
            "pg_tablespace_size_name",
            "pg_tablespace_size_oid",
            "pg_total_relation_size",
        ],
    ),
    (
        "036: they tell of the server or of the session",
        &[
            "current_database",
            "current_query",
            "pg_conf_load_time",
            "pg_current_logfile",
            "pg_current_logfile_1arg",
            "pg_postmaster_start_time",
            "pg_sleep",
        ],
    ),
];

#[test]
fn every_function_of_the_scalar_types_is_registered() {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    let elsewhere = |name: &str| ELSEWHERE.iter().any(|(_, names)| names.contains(&name));
    let mut count = 0;
    let mut wrong = Vec::new();
    for line in include_str!("functions.txt").lines() {
        let (file, names) = line.split_once(' ').unwrap();
        for name in names.split(' ') {
            count += 1;
            if table.get(name).is_some() == elsewhere(name) {
                wrong.push(format!("{file} {name}"));
            }
        }
    }
    assert!(count > 1500, "{count}");
    assert!(wrong.is_empty(), "{}: {wrong:#?}", wrong.len());
}

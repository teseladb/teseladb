use teseladb_rel_core::Datum;

use crate::testing::{ask, kit};

#[test]
fn what_is_not_in_use_has_no_rows() {
    let (mut kit, _) = kit();
    let s = &mut kit.session;
    for source in [
        "pg_available_wal_summaries",
        "pg_get_shmem_allocations",
        "pg_get_backend_memory_contexts",
        "pg_get_aios",
        "pg_get_dsm_registry_allocations",
    ] {
        assert_eq!(ask(s, source, &[]), "", "{source}");
    }
    assert_eq!(ask(s, "pg_numa_available", &[]), "f");
    assert_eq!(ask(s, "pg_jit_available", &[]), "f");
    assert_eq!(ask(s, "pg_get_wal_summarizer_state", &[]), "0|0/00000000|0/00000000|");
    assert_eq!(
        ask(s, "pg_stat_get_recovery_prefetch", &[]),
        "2025-12-31 00:00:00+00|0|0|0|0|0|0|0|0|0"
    );
    assert_eq!(
        ask(s, "pg_get_shmem_allocations_numa", &[]),
        "XX000: libnuma initialization failed or NUMA is not supported on this platform"
    );
}

#[test]
fn a_summary_is_not_there() {
    let (mut kit, _) = kit();
    let s = &mut kit.session;
    let summary = |s: &mut _, timeline| {
        let args = [Datum::Int8(timeline), Datum::Int8(1), Datum::Int8(2)];
        ask(s, "pg_wal_summary_contents", &args)
    };
    assert_eq!(summary(s, 0), "22023: invalid timeline 0");
    assert_eq!(summary(s, 1 << 31), "22023: invalid timeline 2147483648");
    let file = "pg_wal/summaries/0000000100000000000000010000000000000002.summary";
    let missing = format!("58P01: could not open file \"{file}\": No such file or directory");
    assert_eq!(summary(s, 1), missing);
}

#[test]
fn a_session_that_is_not_there_is_only_a_warning() {
    let (mut kit, _) = kit();
    let s = &mut kit.session;
    let log = |s: &mut _, pid| ask(s, "pg_log_backend_memory_contexts", &[Datum::Int4(pid)]);
    assert_eq!(log(s, 42), "t");
    assert_eq!(log(s, 1), "f");
    let notices = kit.notices.borrow();
    let product = teseladb_names::rel::PRODUCT;
    let texts = notices.iter().map(|n| n.message.as_str()).collect::<Vec<_>>();
    assert_eq!(texts, [format!("PID 1 is not a {product} server process")]);
}

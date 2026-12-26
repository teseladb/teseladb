use teseladb_keys::rel::{ROWS, TableSpace};
use teseladb_rel_catalog::acl::{Acl, AclItem, PUBLIC};
use teseladb_rel_core::collate::{SortKey, SortKeys};
use teseladb_rel_core::ids::{pg_am, pg_authid, pg_namespace, pg_type as t};
use teseladb_rel_core::{Datum, Row};
use teseladb_rel_nodes::hooks::OutsideBlocks;
use teseladb_rel_nodes::{ACL_USAGE, PartitionBoundSpec};
use teseladb_rel_parse::{RawParseMode, raw_parse};

use super::*;
use crate::kv::memory::MemoryKv;
use crate::maintenance::{Report, Work};
use crate::testing::{Db, by, condition};

const INT: Oid = t::INT4OID;
const TEXT: Oid = t::TEXTOID;
/// A role that owns nothing.
const STRANGER: Oid = Oid(16_999);

/// A session whose database has a name, outside any block.
fn db() -> Db {
    let mut db = Db::new(&MemoryKv::new());
    db.name_database();
    let s = &mut db.kit.session;
    let mut role = Row(vec![None; pg_authid::NATTS_PG_AUTHID as usize]);
    for (column, value) in [
        (pg_authid::OID, STRANGER.into()),
        (pg_authid::ROLNAME, "stranger".into()),
        (pg_authid::ROLSUPER, false.into()),
        (pg_authid::ROLINHERIT, true.into()),
    ] {
        role = role.with(column, Some(value));
    }
    s.catalog().insert(s, pg_authid::AUTH_ID_RELATION_ID, role).unwrap();
    let everyone = AclItem { grantee: PUBLIC, grantor: Oid(10), bits: ACL_USAGE };
    let public = [(pg_namespace::NSPACL, Acl(vec![everyone]).to_datum().unwrap())];
    db.change(pg_namespace::NAMESPACE_RELATION_ID, Oid(2200), &public);
    let s = &mut db.kit.session;
    *s.slot::<OutsideBlocks>() = OutsideBlocks(|_, _, _| Ok(()));
    db
}

impl Db {
    /// Runs a command as the session does, in a transaction it can end.
    fn command(&mut self, text: &str) -> SqlResult<()> {
        self.begin();
        self.ranges.snapshots.set(Some(1));
        let s = &mut self.kit.session;
        let list = raw_parse(s, text, RawParseMode::Default)?;
        let Some(Node::RawStmt(raw)) = list.first() else { panic!("{text}") };
        let done = run(s, raw.stmt.as_ref().unwrap(), text, true);
        let open = s.txn().depth(s) > 0;
        self.ranges.snapshots.set(None);
        assert!(open, "a command leaves a transaction open: {text}");
        if done.is_ok() {
            self.commit();
        } else {
            self.rollback();
        }
        done.map(|mine| assert!(mine, "{text}"))
    }

    /// The error of a command, with its details.
    fn refused(&mut self, text: &str) -> String {
        let error = self.command(text).expect_err(text);
        let fields = [&error.fields.detail, &error.fields.hint];
        let more = fields.into_iter().flatten().map(|f| format!("|{f}"));
        more.fold(error.message.to_string(), |all, more| all + &more)
    }

    /// What the client was told since the last time.
    fn told(&mut self) -> Vec<String> {
        self.kit.notices.take().into_iter().map(|n| n.message.to_string()).collect()
    }

    fn counted(&mut self, of: Oid) -> (f32, i32) {
        let row = self.rel(of).row.clone();
        let rows = row.need(pg_class::RELTUPLES).unwrap().as_f32().unwrap();
        (rows, row.need(pg_class::RELPAGES).unwrap().as_i32().unwrap())
    }

    fn clustered(&mut self, index: Oid) -> bool {
        let rel = self.rel(index);
        let row = &rel.index.as_ref().unwrap().row;
        row.need(pg_index::INDISCLUSTERED).unwrap().as_bool().unwrap()
    }
}

/// A table of twenty rows with a key and an index.
fn table(db: &mut Db) -> (Oid, Oid) {
    let t = db.table(&[("id", INT), ("note", TEXT)], &["id"]);
    let index = db.index(t, "t_note", &[2], false);
    db.rows(t, (0..20).map(|i| vec![Some(i.into()), Some("a note".into())]).collect());
    db.kit.notices.take();
    (t, index)
}

#[test]
fn the_options_of_a_vacuum_are_checked() {
    let mut db = db();
    table(&mut db);
    // From `vacuum.out` and from the server of the reference.
    let buffers = "BUFFER_USAGE_LIMIT option must be 0 or between 128 kB and 16777216 kB";
    let range = format!("{buffers}|Value exceeds integer range.");
    let units = format!(
        "{buffers}|Valid units for this parameter are \"B\", \"kB\", \"MB\", \"GB\", and \"TB\"."
    );
    for (text, error) in [
        ("vacuum (parallel -1) t", "PARALLEL option must be between 0 and 1024"),
        ("vacuum (parallel 2, full true) t", "VACUUM FULL cannot be performed in parallel"),
        ("vacuum (parallel) t", "parallel requires an integer value"),
        ("vacuum (nope) t", "unrecognized VACUUM option \"nope\""),
        ("analyze (nope) t", "unrecognized ANALYZE option \"nope\""),
        ("vacuum t (id)", "ANALYZE option must be specified when a column list is provided"),
        ("vacuum (process_toast false, full) t", "PROCESS_TOAST required with VACUUM FULL"),
        (
            "vacuum (disable_page_skipping, full) t",
            "VACUUM option DISABLE_PAGE_SKIPPING cannot be used with FULL",
        ),
        ("vacuum (buffer_usage_limit 120) t", buffers),
        ("vacuum (buffer_usage_limit 16777220) t", buffers),
        ("vacuum (buffer_usage_limit 10000000000) t", &range),
        ("vacuum (buffer_usage_limit '1 xx') t", &units),
        (
            "vacuum (buffer_usage_limit '512 kB', full) t",
            "BUFFER_USAGE_LIMIT cannot be specified for VACUUM FULL",
        ),
        (
            "vacuum (only_database_stats) t",
            "ONLY_DATABASE_STATS cannot be specified with a list of tables",
        ),
        (
            "vacuum (only_database_stats, analyze)",
            "ONLY_DATABASE_STATS cannot be specified with other VACUUM options",
        ),
        ("vacuum (index_cleanup 'maybe') t", "index_cleanup requires a Boolean value"),
        ("vacuum does_not_exist", "relation \"does_not_exist\" does not exist"),
        ("vacuum (analyze) t (x)", "column \"x\" of relation \"t\" does not exist"),
        ("analyze t (id, id)", "column \"id\" of relation \"t\" appears more than once"),
    ] {
        assert_eq!(db.refused(text), error, "{text}");
    }
    for text in [
        "vacuum (buffer_usage_limit '512 kB', analyze) t",
        "vacuum (buffer_usage_limit 0, index_cleanup auto, truncate off, parallel 0) t",
        "vacuum (only_database_stats)",
        "vacuum (skip_database_stats, freeze, disable_page_skipping, skip_locked) t",
        "vacuum (process_main false, process_toast false) t",
        "analyze (skip_locked, buffer_usage_limit '1.5MB') t (id)",
    ] {
        db.command(text).unwrap();
    }
}

#[test]
fn a_vacuum_leaves_how_much_there_is() {
    let mut db = db();
    let (t, index) = table(&mut db);
    assert!(db.counted(t).0 <= 0.0);
    db.command("vacuum (verbose, parallel 2) t").unwrap();
    assert_eq!(db.told(), ["vacuuming \"db.public.t\""]);
    assert_eq!((db.counted(t).0, db.counted(index).0), (20.0, 20.0));
    assert!(db.counted(t).1 > 0);
    db.begin();
    let first = db.all(t)[0].id.clone();
    db.delete(t, &first);
    db.commit();
    db.command("vacuum full t").unwrap();
    assert_eq!((db.counted(t).0, db.counted(index).0), (19.0, 19.0));
    let key = condition(2, 3, TEXT, Some("a note".into()));
    let spec = by(index, vec![teseladb_rel_core::services::ScanKey { column: 1, ..key }]);
    assert_eq!(db.firsts(t, spec).len(), 19);
}

#[test]
fn an_index_that_could_not_be_made_stays_so() {
    let mut db = db();
    let (t, _) = table(&mut db);
    // Every row has the same note.
    let index = db.kit.index(t, "t_once", &[2], true);
    db.change(pg_index::INDEX_RELATION_ID, index, &[(pg_index::INDISVALID, false.into())]);
    db.command("vacuum full t").unwrap();
    let rel = db.rel(index);
    assert!(!rel.index.as_ref().unwrap().row.bool(pg_index::INDISVALID).unwrap());
}

/// What was told of the work on the tables.
#[derive(Default)]
struct Done(Vec<(Oid, Work)>);

#[test]
fn who_keeps_the_statistics_of_use_is_told() {
    let mut db = db();
    let (t, _) = table(&mut db);
    *db.kit.session.slot::<Report>() =
        Report(Some(|s, table, work| s.slot::<Done>().0.push((table, work))));
    db.command("vacuum t").unwrap();
    db.command("vacuum full t").unwrap();
    db.command("analyze t").unwrap();
    db.command("vacuum (analyze) t").unwrap();
    let analyze = Work::Analyze { auto: false };
    let all = [Work::Vacuum, analyze, Work::Vacuum, analyze].map(|work| (t, work));
    assert_eq!(std::mem::take(&mut db.kit.session.slot::<Done>().0), all);
}

/// The rows a table was said to have when who keeps the statistics was told.
#[derive(Default)]
struct Rows(Vec<f32>);

#[test]
fn they_are_told_once_the_rows_that_were_counted_can_be_read() {
    let mut db = db();
    let (t, _) = table(&mut db);
    *db.kit.session.slot::<Report>() = Report(Some(|s, table, _| {
        let rel = s.relation(table).unwrap();
        let rows = rel.row.need(pg_class::RELTUPLES).unwrap().as_f32().unwrap();
        s.slot::<Rows>().0.push(rows);
    }));
    for command in ["vacuum t", "analyze t"] {
        db.change(pg_class::RELATION_RELATION_ID, t, &[(pg_class::RELTUPLES, 0_f32.into())]);
        db.command(command).unwrap();
        let counted = db.rel(t).row.need(pg_class::RELTUPLES).unwrap().as_f32().unwrap();
        assert!(counted > 0.0, "{command}");
        assert_eq!(std::mem::take(&mut db.kit.session.slot::<Rows>().0), [counted], "{command}");
    }
}

#[test]
fn a_command_inside_another_is_refused() {
    let mut db = db();
    table(&mut db);
    *db.kit.session.slot::<Report>() = Report(Some(|s, _, _| {
        let list = raw_parse(s, "analyze t", RawParseMode::Default).unwrap();
        let Some(Node::RawStmt(raw)) = list.first() else { panic!("a statement") };
        let error = run(s, raw.stmt.as_ref().unwrap(), "analyze t", false).unwrap_err();
        s.notice(error);
    }));
    db.command("vacuum t").unwrap();
    assert_eq!(db.told(), ["ANALYZE cannot be executed from VACUUM or ANALYZE"]);
    *db.kit.session.slot::<Report>() = Report::default();
    // One that failed does not leave the next ones out.
    db.command("analyze t (x)").unwrap_err();
    db.command("analyze t").unwrap();
}

#[test]
fn who_cannot_maintain_a_table_skips_it() {
    let mut db = db();
    table(&mut db);
    db.kit.session.user = STRANGER;
    for (text, what) in [
        ("vacuum t", "permission denied to vacuum \"t\", skipping it"),
        ("analyze t", "permission denied to analyze \"t\", skipping it"),
        ("vacuum (analyze) t", "permission denied to vacuum \"t\", skipping it"),
        ("vacuum full t", "permission denied to vacuum \"t\", skipping it"),
    ] {
        db.command(text).unwrap();
        assert_eq!(db.told(), [what]);
    }
    assert_eq!(db.refused("cluster t using t_note"), "permission denied for table t");
    assert_eq!(db.refused("repack t"), "permission denied for table t");
    db.command("repack").unwrap();
    let told = db.told();
    assert!(told.contains(&"permission denied to execute REPACK on \"t\", skipping it".into()));
}

#[test]
fn a_partitioned_table_has_nothing_to_vacuum() {
    let mut db = db();
    let columns = [("a", INT), ("b", TEXT)];
    let parent = db.kit.partitioned("p", &columns, b'l', &[1]);
    let rest = PartitionBoundSpec { strategy: b'l', is_default: true, ..Default::default() };
    let part = db.kit.partition(parent, "p1", &columns, rest);
    let class = pg_class::RELATION_RELATION_ID;
    db.change(class, parent, &[(pg_class::RELHASSUBCLASS, true.into())]);
    db.command("vacuum only p").unwrap();
    assert_eq!(db.told(), ["VACUUM ONLY of partitioned table \"p\" has no effect"]);
    db.command("vacuum p").unwrap();
    assert_eq!(db.told(), [""; 0]);
    assert!(db.counted(part).0 >= 0.0);
    // Each one is told of by itself, first the one that was named.
    db.kit.session.user = STRANGER;
    db.command("analyze p").unwrap();
    let skipped = |name: &str| format!("permission denied to analyze \"{name}\", skipping it");
    assert_eq!(db.told(), [skipped("p"), skipped("p1")]);
    db.kit.session.user = Oid(10);
    for (text, error) in [
        (
            "repack p using index",
            "cannot execute REPACK on partitioned table \"p\" USING INDEX with no index name",
        ),
        ("cluster p", "there is no previously clustered index for table \"p\""),
        (
            "repack (concurrently) p",
            "REPACK (CONCURRENTLY) is not supported for partitioned tables|Consider running the command on individual partitions.",
        ),
        ("repack (analyze) p", "cannot execute REPACK (ANALYZE) on multiple tables"),
    ] {
        assert_eq!(db.refused(text), error, "{text}");
    }
    db.command("repack p").unwrap();
}

#[test]
fn a_table_is_clustered_by_one_index() {
    let mut db = db();
    let (t, index) = table(&mut db);
    let pk = db.rel(t).indexes[0];
    let text = "there is no previously clustered index for table \"t\"";
    assert_eq!(db.refused("cluster t"), text);
    db.command("cluster t using t_note").unwrap();
    assert_eq!((db.clustered(pk), db.clustered(index)), (false, true));
    assert_eq!(db.counted(t).0, 20.0);
    db.command("cluster t").unwrap();
    db.command("repack t using index t_pkey").unwrap();
    assert_eq!((db.clustered(pk), db.clustered(index)), (true, false));
    db.command("cluster").unwrap();
    db.command("repack (verbose) t").unwrap();
    assert_eq!(db.told(), ["repacking \"public.t\" in physical order"]);
    db.command("repack (analyze) t (note)").unwrap();
    db.command("repack (concurrently) t").unwrap();
    assert_eq!(db.all(t).len(), 20);
}

#[test]
fn an_index_that_cannot_order_its_table_is_refused() {
    let mut db = db();
    let (t, index) = table(&mut db);
    let other = db.kit.table("u", &[("a", INT)], &["a"]);
    assert!(other.is_valid());
    let hash = db.kit.index(t, "t_hash", &[1], false);
    let partial = db.kit.index(t, "t_part", &[1], false);
    let method = [(pg_class::RELAM, pg_am::HASH_AM_OID.into())];
    db.change(pg_class::RELATION_RELATION_ID, hash, &method);
    let predicate = [(pg_index::INDPRED, Datum::text("({CONST})"))];
    db.change(pg_index::INDEX_RELATION_ID, partial, &predicate);
    let invalid = [(pg_index::INDISVALID, false.into())];
    for (text, error) in [
        ("cluster t using u_pkey", "\"u_pkey\" is not an index for table \"t\""),
        ("cluster t using nope", "index \"nope\" for table \"t\" does not exist"),
        (
            "cluster t using t_hash",
            "cannot cluster on index \"t_hash\" because access method does not support clustering",
        ),
        ("cluster t using t_part", "cannot cluster on partial index \"t_part\""),
        ("cluster t_note using t_note", "\"t_note\" is not a table or materialized view"),
        ("cluster (analyze) t", "ANALYZE option not supported for CLUSTER"),
        ("cluster (concurrently) t", "CONCURRENTLY option not supported for CLUSTER"),
        ("cluster (nope) t", "unrecognized CLUSTER option \"nope\""),
        ("repack (nope) t", "unrecognized REPACK option \"nope\""),
        ("repack t (id)", "ANALYZE option must be specified when a column list is provided"),
        ("repack (concurrently)", "REPACK (CONCURRENTLY) requires an explicit table name"),
        (
            "repack pg_class using index pg_class_oid_index",
            "permission denied: \"pg_class\" is a system catalog|System catalogs can only be clustered by the index they're already clustered on, if any, unless \"allow_system_table_mods\" is enabled.",
        ),
    ] {
        assert_eq!(db.refused(text), error, "{text}");
    }
    db.change(pg_index::INDEX_RELATION_ID, index, &invalid);
    assert_eq!(db.refused("cluster t using t_note"), "cannot cluster on invalid index \"t_note\"");
    assert_eq!(
        db.refused("repack t"),
        "cannot execute REPACK on relation \"t\"|An invalid index cannot be processed correctly: \"t_note\".|Use DROP INDEX or REINDEX."
    );
}

#[test]
fn a_repack_that_lets_others_write_needs_to_know_the_rows() {
    let mut db = db();
    let (t, _) = table(&mut db);
    let bare = db.kit.table("bare", &[("a", INT)], &[]);
    let cannot = |name: &str, why: &str| {
        format!("cannot execute REPACK (CONCURRENTLY) on relation \"{name}\"|{why}")
    };
    assert_eq!(
        db.refused("repack (concurrently) bare"),
        cannot("bare", "Relation \"bare\" has no identity index.")
    );
    assert_eq!(
        db.refused("repack (concurrently) pg_class"),
        cannot("pg_class", "This operation is not supported for system catalogs.")
    );
    let class = pg_class::RELATION_RELATION_ID;
    db.change(class, bare, &[(pg_class::RELREPLIDENT, b'f'.into())]);
    assert_eq!(
        db.refused("repack (concurrently) bare"),
        cannot("bare", "This operation does not support tables with REPLICA IDENTITY FULL.")
    );
    db.change(class, bare, &[(pg_class::RELPERSISTENCE, b'u'.into())]);
    assert_eq!(
        db.refused("repack (concurrently) bare"),
        cannot("bare", "This operation is only supported for permanent relations.")
    );
    let pk = db.rel(t).indexes[0];
    db.change(pg_index::INDEX_RELATION_ID, pk, &[(pg_index::INDIMMEDIATE, false.into())]);
    let hint = "Use ALTER TABLE ... REPLICA IDENTITY USING INDEX to designate another index as replica identity.";
    let why = format!("This operation does not support deferrable primary keys.|{hint}");
    assert_eq!(db.refused("repack (concurrently) t"), cannot("t", &why));
}

#[test]
fn an_index_in_the_order_of_other_tables_is_made_again() {
    let mut db = db();
    *db.kit.session.slot::<SortKeys>() =
        SortKeys(|_, _, text| Ok(SortKey::Key(text.to_lowercase().into_bytes())));
    let (t, index) = table(&mut db);
    let rel = db.rel(t);
    let space = crate::table::space_of(&mut db.kit.session, &rel).unwrap();
    assert_ne!(space, TableSpace { database: 0, table: ROWS });
    let part = db.rel(index).oid.0;
    let kv = crate::kv::KvSource::kv(&*db.ranges, &mut db.kit.session).unwrap();
    db.begin();
    let at = crate::kv::KvSource::at(&*db.ranges, &mut db.kit.session).unwrap();
    let mut old = crate::kv::WriteBatch { at, ..Default::default() };
    old.put(crate::table::version::record(space, part), crate::table::version::write("old"));
    kv.borrow_mut().write(old).unwrap();
    db.commit();
    crate::table::forget(&mut db.kit.session);
    db.begin();
    let error = db.try_scan(t, by(index, vec![])).unwrap_err();
    assert_eq!(error.code, states::INDEX_CORRUPTED);
    assert_eq!(error.fields.hint.as_deref(), Some("Build it again with REINDEX."));
    // What `REINDEX` does with each index.
    db.build(t, index).unwrap();
    db.commit();
    crate::table::forget(&mut db.kit.session);
    db.begin();
    assert_eq!(db.scan(t, by(index, vec![])).len(), 20);
    db.commit();
}

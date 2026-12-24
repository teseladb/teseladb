use teseladb_rel_core::{Datum, Session};

use super::canonical;
use crate::testing::{Double, ask, become_plain, kit};

fn put(node: &Double, path: &str, bytes: Option<&[u8]>) {
    node.files.borrow_mut().insert(path.to_owned(), bytes.map(<[u8]>::to_vec));
}

fn part(s: &mut Session, path: &str, from: i64, most: i64) -> String {
    ask(s, "pg_read_file_off_len", &[path.into(), Datum::Int8(from), Datum::Int8(most)])
}

#[test]
fn a_path_loses_what_it_does_not_need() {
    for (path, clean) in [
        ("", ""),
        ("a//b/", "a/b"),
        ("./a/./b", "a/b"),
        ("a/../b", "b"),
        ("a/..", "."),
        ("../a/../../b", "../../b"),
        ("/../a", "/a"),
        ("/", "/"),
        ("//a/b/..", "/a"),
    ] {
        assert_eq!(canonical(path), clean, "{path}");
    }
}

#[test]
fn a_file_is_read_whole_or_in_part() {
    let (mut kit, node) = kit();
    let s = &mut kit.session;
    put(&node, "PG_VERSION", Some(b"19\n"));
    put(&node, "global", None);
    put(&node, "bad", Some(b"a\xff"));
    let missing = "58P01: could not open file \"nope\" for reading: No such file or directory";
    assert_eq!(ask(s, "pg_read_file_all", &["nope".into()]), missing);
    assert_eq!(ask(s, "pg_read_file_all_missing", &["nope".into(), true.into()]), "");
    assert_eq!(ask(s, "pg_read_file_all_missing", &["nope".into(), false.into()]), missing);
    assert_eq!(part(s, "nope", 0, -1), "22023: requested length cannot be negative");
    assert_eq!(part(s, "nope", 0, 2_147_483_647), "22023: requested length too large");
    let folder = ask(s, "pg_read_file_all", &["global".into()]);
    assert_eq!(folder, "42809: could not read file \"global\": Is a directory");
    assert_eq!(part(s, "PG_VERSION", 1, 2), "9\n");
    assert_eq!(part(s, "PG_VERSION", -2, 5), "9\n");
    assert_eq!(part(s, "./base/../PG_VERSION", 0, 1), "1");
    assert_eq!(part(s, "PG_VERSION", 100, 2), "");
    let before = "XX000: could not seek in file \"PG_VERSION\": Invalid argument";
    assert_eq!(part(s, "PG_VERSION", -100, 2), before);
    assert_eq!(ask(s, "pg_read_binary_file_all", &["PG_VERSION".into()]), "\\x31390a");
    assert_eq!(ask(s, "pg_read_binary_file_all", &["bad".into()]), "\\x61ff");
    assert_eq!(
        ask(s, "pg_read_file_all", &["bad".into()]),
        "22021: invalid byte sequence for encoding \"UTF8\": 0xff"
    );
}

#[test]
fn a_file_and_a_folder_are_told_apart() {
    let (mut kit, node) = kit();
    let s = &mut kit.session;
    put(&node, "global", None);
    put(&node, "PG_VERSION", Some(b"19\n"));
    let stat = |s: &mut _, path: &str| ask(s, "pg_stat_file_1arg", &[path.into()]);
    let time = "2025-12-31 00:00:00+00";
    assert_eq!(stat(s, "PG_VERSION"), format!("3|{time}|{time}|{time}||f"));
    assert_eq!(stat(s, "global"), format!("0|{time}|{time}|{time}||t"));
    let missing = "58P01: could not stat file \"nope\": No such file or directory";
    assert_eq!(stat(s, "nope"), missing);
    assert_eq!(ask(s, "pg_stat_file", &["nope".into(), true.into()]), "");
}

#[test]
fn a_folder_is_listed() {
    let (mut kit, node) = kit();
    let s = &mut kit.session;
    put(&node, "PG_VERSION", Some(b"19\n"));
    put(&node, "pg_wal", None);
    put(&node, "pg_wal/.hidden", Some(b""));
    put(&node, "pg_wal/archive_status", None);
    put(&node, "pg_wal/one", Some(b"1234"));
    let time = "2025-12-31 00:00:00+00";
    let list = |s: &mut _, path: &str, missing: bool, dots: bool| {
        ask(s, "pg_ls_dir", &[path.into(), missing.into(), dots.into()])
    };
    assert_eq!(list(s, "pg_wal", false, true), ".\n..\n.hidden\narchive_status\none");
    assert_eq!(ask(s, "pg_ls_dir_1arg", &["pg_wal".into()]), ".hidden\narchive_status\none");
    assert_eq!(list(s, "nope", true, false), "");
    let missing = "58P01: could not open directory \"nope\": No such file or directory";
    assert_eq!(list(s, "nope", false, false), missing);
    let file = "42809: could not open directory \"PG_VERSION\": Not a directory";
    assert_eq!(list(s, "PG_VERSION", false, false), file);
    assert_eq!(ask(s, "pg_ls_waldir", &[]), format!("one|4|{time}"));
    assert_eq!(ask(s, "pg_ls_archive_statusdir", &[]), "");
    assert_eq!(ask(s, "pg_ls_summariesdir", &[]), "");
    assert_eq!(
        ask(s, "pg_ls_logdir", &[]),
        "58P01: could not open directory \"log\": No such file or directory"
    );
}

#[test]
fn the_folders_of_the_tablespaces_and_of_the_slots_have_their_names() {
    let (mut kit, node) = kit();
    let s = &mut kit.session;
    put(&node, "base/pgsql_tmp", None);
    put(&node, "base/pgsql_tmp/t1", Some(b"x"));
    put(&node, "pg_replslot/slot", None);
    put(&node, "pg_replslot/slot/state", Some(b"xy"));
    let time = "2025-12-31 00:00:00+00";
    assert_eq!(ask(s, "pg_ls_tmpdir_noargs", &[]), format!("t1|1|{time}"));
    let of = |s: &mut _, oid| ask(s, "pg_ls_tmpdir_1arg", &[teseladb_rel_core::Oid(oid).into()]);
    assert_eq!(of(s, 1664), format!("t1|1|{time}"));
    assert_eq!(of(s, 1), "42704: tablespace with OID 1 does not exist");
    let slot = |s: &mut _, name: &str| ask(s, "pg_ls_replslotdir", &[name.into()]);
    assert_eq!(slot(s, "slot"), format!("state|2|{time}"));
    assert_eq!(slot(s, "nope"), "42704: replication slot \"nope\" does not exist");
}

#[test]
fn who_may_not_read_the_server_reads_the_node() {
    let (mut kit, node) = kit();
    let s = &mut kit.session;
    s.guc.set("log_directory", "/logs");
    for path in ["in", "/data/in", "/logs/in", "/database/in"] {
        put(&node, path, Some(b"yes"));
    }
    let read = |s: &mut _, path: &str| ask(s, "pg_read_file_all", &[path.into()]);
    assert_eq!(read(s, "/database/in"), "yes");
    become_plain(s);
    for path in ["in", "/data/in", "/logs/in", "/data/x/../in"] {
        assert_eq!(read(s, path), "yes", "{path}");
    }
    let absolute = "42501: absolute path not allowed";
    for path in ["/database/in", "/data/../etc/in", "/etc/in"] {
        assert_eq!(read(s, path), absolute, "{path}");
    }
    let below = "42501: path must be in or below the data directory";
    assert_eq!(read(s, "x/../../in"), below);
    assert_eq!(read(s, ".."), below);
}

//! The variables of the extensions, those kept in the catalogs and those of the cluster. The values and the messages are
//! those a server of the reference gives.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::extension::SettingChecks;
use teseladb_rel_core::ids::{pg_db_role_setting, pg_type};
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{
    Datum, Extension, FnTable, Oid, Row, Session, Setting, SettingKind, SqlResult,
};
use teseladb_rel_nodes::hooks::Settings;
use teseladb_rel_nodes::{A_Const, AlterSystemStmt, Node, VariableSetKind, VariableSetStmt};

use super::tests::{granted, shown, told, yes};
use super::*;
use crate::testing::{Client, client_with};

const PRODUCT: &str = teseladb_names::rel::PRODUCT_LOWER;

static TRGM: Extension = Extension {
    name: "pg_trgm",
    control: "",
    scripts: &[],
    library: "pg_trgm",
    functions: &[],
    settings: &[Setting {
        name: "pg_trgm.similarity_threshold",
        short: "Sets the threshold used by the % operator.",
        long: Some("Valid range is 0.0 .. 1.0."),
        kind: SettingKind::Real { default: 0.3, min: 0.0, max: 1.0 },
        context: "user",
    }],
};

const THRESHOLD: &str = "pg_trgm.similarity_threshold";
const FILE: &str = "$libdir/pg_trgm";

fn with_extension() -> Client {
    let mut table = FnTable::default();
    table.add(&[("pg_has_role_id_id", yes), ("has_parameter_privilege_id_name", yes)]);
    table.add_extension(&TRGM);
    let mut c = client_with(table);
    start(&mut c.kit.session, PRODUCT, &[]).expect("the start");
    c.port.sent.take();
    c
}

fn put(s: &mut Session, name: &str, value: &str) -> SqlResult<()> {
    set_from_client(s, name, Some(value), false)
}

/// What the client was told, as text.
fn sent(c: &mut Client) -> String {
    let s = &mut c.kit.session;
    crate::channel::of(s).unwrap().flush(s).unwrap();
    String::from_utf8_lossy(&c.port.sent.take()).replace('\0', "|")
}

#[test]
fn a_library_brings_its_variables_and_keeps_their_prefix() {
    let mut c = with_extension();
    let s = &mut c.kit.session;
    let missing = told(load(s, "nothing"));
    let message = "could not access file \"nothing\": No such file or directory".to_owned();
    assert_eq!(missing, ("58P01".to_owned(), message, None));
    let message = "invalid macro name in path: $other/x".to_owned();
    assert_eq!(told(load(s, "$other/x")), ("42602".to_owned(), message, None));
    for file in ["$other", "dir/x", "$libdir/nothing"] {
        let message = format!("could not access file \"{file}\": No such file or directory");
        assert_eq!(told(load(s, file)), ("58P01".to_owned(), message, None));
    }
    load(s, FILE).unwrap();
    assert_eq!(shown(s, THRESHOLD), "0.3");
    assert_eq!(
        told(put(s, "pg_trgm.nothing", "1")),
        (
            "42602".to_owned(),
            "invalid configuration parameter name \"pg_trgm.nothing\"".to_owned(),
            Some("\"pg_trgm\" is a reserved prefix.".to_owned())
        )
    );
    assert_eq!(
        told(put(s, THRESHOLD, "2")).1,
        format!("2 is outside the valid range for parameter \"{THRESHOLD}\" (0 .. 1)")
    );
    let listed = state::shown_in_lists(s);
    let v = listed.iter().find(|v| v.name == THRESHOLD).unwrap();
    assert_eq!(
        (v.group, v.context, v.kind.name()),
        ("Customized Options", Context::Userset, "real")
    );
}

#[test]
fn a_value_given_before_the_library_is_used_if_it_can_be() {
    let mut c = with_extension();
    let s = &mut c.kit.session;
    put(s, "pg_trgm.nothing", "1").unwrap();
    put(s, THRESHOLD, "0.5").unwrap();
    load(s, FILE).unwrap();
    assert_eq!(shown(s, THRESHOLD), "0.5");
    let gone = "unrecognized configuration parameter \"pg_trgm.nothing\"";
    assert_eq!(shown(s, "pg_trgm.nothing"), gone);
    let sent = sent(&mut c);
    let warning = "WARNING|C42602|Minvalid configuration parameter name \"pg_trgm.nothing\", \
                   removing it|D\"pg_trgm\" is now a reserved prefix.";
    assert!(sent.contains(warning), "{sent}");

    let mut c = with_extension();
    let s = &mut c.kit.session;
    put(s, THRESHOLD, "7").unwrap();
    load(s, FILE).unwrap();
    assert_eq!(shown(s, THRESHOLD), "0.3");
    let warning = "WARNING|C22023|M7 is outside the valid range for parameter";
    assert!(self::sent(&mut c).contains(warning));
}

#[test]
fn a_library_loaded_in_a_transaction_keeps_what_the_transaction_goes_back_to() {
    let mut c = with_extension();
    let s = &mut c.kit.session;
    put(s, THRESHOLD, "0.4").unwrap();
    s.txn().begin(s, Isolation::default(), false, false).unwrap();
    put(s, THRESHOLD, "0.5").unwrap();
    set_from_client(s, THRESHOLD, Some("0.6"), true).unwrap();
    s.txn().sub_begin(s).unwrap();
    put(s, THRESHOLD, "0.7").unwrap();
    load(s, FILE).unwrap();
    assert_eq!(shown(s, THRESHOLD), "0.7");
    s.txn().sub_abort(s).unwrap();
    assert_eq!(shown(s, THRESHOLD), "0.6");
    s.txn().commit(s).unwrap();
    assert_eq!(shown(s, THRESHOLD), "0.5");
    set_from_client(s, THRESHOLD, None, false).unwrap();
    assert_eq!(shown(s, THRESHOLD), "0.3");
}

fn texts(s: &mut Session, array: &Datum) -> Vec<String> {
    let layout = s.type_info(pg_type::TEXTOID).unwrap().layout;
    let values = Array::from_datum(array, layout).unwrap().values;
    values.iter().flatten().map(|v| v.as_str().unwrap().to_owned()).collect()
}

#[test]
fn the_variables_of_a_role_are_checked_and_kept_once() {
    let mut c = with_extension();
    let s = &mut c.kit.session;
    let settings = *s.slot::<Settings>();
    let kept = (settings.add)(s, None, "work_mem", "3MB").unwrap();
    let kept = (settings.add)(s, Some(&kept), "search_path", "a, \"B c\"").unwrap();
    let cases = [
        ("datestyle", "22023", "invalid value for parameter \"DateStyle\": \"1\""),
        ("nothing", "42704", "unrecognized configuration parameter \"nothing\""),
        (
            "shared_buffers",
            "55P02",
            "parameter \"shared_buffers\" cannot be changed without restarting the server",
        ),
    ];
    for (name, code, message) in cases {
        let refused = told((settings.add)(s, Some(&kept), name, "1").map(|_| ()));
        assert_eq!((&*refused.0, &*refused.1), (code, message));
    }
    let kept = (settings.add)(s, Some(&kept), "my.own", "x").unwrap();
    let kept = (settings.add)(s, Some(&kept), "WORK_MEM", "5MB").unwrap();
    assert_eq!(texts(s, &kept), ["work_mem=5MB", "search_path=a, \"B c\"", "my.own=x"]);
    let kept = (settings.remove)(s, Some(&kept), "work_mem").unwrap().unwrap();
    assert_eq!(told((settings.remove)(s, Some(&kept), "nothing").map(|_| ())).0, "42704");
    let kept = (settings.remove)(s, Some(&kept), "other.name").unwrap().unwrap();
    assert_eq!(texts(s, &kept), ["search_path=a, \"B c\"", "my.own=x"]);
    assert!((settings.reset)(s, Some(&kept)).unwrap().is_none());
    // The variables of a function last as long as it runs.
    s.txn().begin(s, Isolation::default(), false, false).unwrap();
    let nest = (settings.enter)(s, &kept).unwrap();
    assert_eq!(shown(s, "search_path"), "a, \"B c\"");
    (settings.leave)(s, nest).unwrap();
    assert_eq!(shown(s, "search_path"), "\"$user\", public");
}

fn keep(s: &mut Session, database: Oid, role: Oid, items: &[&str]) {
    let layout = s.type_info(pg_type::TEXTOID).unwrap().layout;
    let values = items.iter().map(|i| Some(Datum::text(*i))).collect();
    let array = Array::vector(pg_type::TEXTOID, values).to_datum(layout).unwrap();
    let row = Row(vec![Some(database.into()), Some(role.into()), Some(array)]);
    let table = pg_db_role_setting::DB_ROLE_SETTING_RELATION_ID;
    s.catalog().insert(s, table, row).unwrap();
}

#[test]
fn a_session_starts_with_the_closest_value() {
    let mut c = granted();
    c.port.written.borrow_mut().extend(
        [("work_mem", "1MB"), ("enable_sort", "off"), ("port", "1"), ("nothing", "1")]
            .map(|(n, v)| (n.to_owned(), v.to_owned())),
    );
    c.port.reload();
    let s = &mut c.kit.session;
    let (database, role, any) = (s.database, s.user, Oid::INVALID);
    keep(s, any, any, &["work_mem=2MB", "enable_hashjoin=off", "nothing=1"]);
    keep(s, database, any, &["work_mem=3MB", "geqo=off"]);
    keep(s, any, role, &["work_mem=4MB", "statement-timeout=5s"]);
    keep(s, database, role, &["work_mem=5MB", "application_name=kept"]);
    let client = [("application_name", "given"), ("log_connections", "all")]
        .map(|(n, v)| (n.to_owned(), v.to_owned()));
    start(s, PRODUCT, &client).unwrap();
    let expected = [
        ("work_mem", "5MB"),
        ("enable_sort", "off"),
        ("enable_hashjoin", "off"),
        ("geqo", "off"),
        ("statement_timeout", "5s"),
        ("application_name", "given"),
        ("log_connections", "all"),
    ];
    for (name, value) in expected {
        assert_eq!(shown(s, name), value, "{name}");
    }
    // It is what they go back to.
    put(s, "work_mem", "9MB").unwrap();
    reset_all(s).unwrap();
    assert_eq!(shown(s, "work_mem"), "5MB");
    let port = state::known("port").unwrap();
    assert!(state::waits_for_restart(s, port));
    assert!(sent(&mut c).contains("WARNING|C42704|Munrecognized configuration parameter"));
}

#[test]
fn a_client_cannot_start_with_what_it_cannot_set() {
    let mut c = granted();
    let client = [("port".to_owned(), "1".to_owned())];
    let refused = told(start(&mut c.kit.session, PRODUCT, &client));
    let message = "parameter \"port\" cannot be changed without restarting the server".to_owned();
    assert_eq!(refused, ("55P02".to_owned(), message, None));
}

fn alter_system(s: &mut Session, name: &str, value: Option<&str>) -> SqlResult<()> {
    let text = |t: &str| A_Const { val: Node::String(t.to_owned()), ..A_Const::default() }.into();
    let kind = match (name, value) {
        ("all", _) => VariableSetKind::VarResetAll,
        (_, None) => VariableSetKind::VarReset,
        _ => VariableSetKind::VarSetValue,
    };
    let args = value.map(text).into_iter().collect();
    let setstmt = VariableSetStmt { kind, name: Some(name.to_owned()), args, ..Default::default() };
    alter(s, &AlterSystemStmt { setstmt: Some(Box::new(setstmt)) })
}

#[test]
fn the_settings_of_the_cluster_are_used_when_they_are_read_again() {
    let mut c = with_extension();
    let s = &mut c.kit.session;
    alter_system(s, "work_mem", Some("7MB")).unwrap();
    alter_system(s, "port", Some("6000")).unwrap();
    reload(s).unwrap();
    assert_eq!(shown(s, "work_mem"), "4MB");
    c.port.reload();
    reload(s).unwrap();
    assert_eq!((shown(s, "work_mem"), shown(s, "port")), ("7MB".to_owned(), "5432".to_owned()));
    let port = state::known("port").unwrap();
    assert!(state::waits_for_restart(s, port));
    assert_eq!(system::why_not(s, "port", "6000"), Some("setting could not be applied"));
    assert_eq!(system::why_not(s, "work_mem", "7MB"), None);
    put(s, "enable_sort", "off").unwrap();
    alter_system(s, "all", None).unwrap();
    c.port.reload();
    reload(s).unwrap();
    assert_eq!(
        (shown(s, "work_mem"), shown(s, "enable_sort")),
        ("4MB".to_owned(), "off".to_owned())
    );
    assert!(!state::waits_for_restart(s, port));
}

#[test]
fn a_setting_of_the_cluster_is_refused_as_in_the_reference() {
    let mut c = with_extension();
    let s = &mut c.kit.session;
    let cases = [
        ("block_size", "1", "55P02", "parameter \"block_size\" cannot be changed"),
        ("config_file", "x", "55P02", "parameter \"config_file\" cannot be changed"),
        ("work_mem", "x", "22023", "invalid value for parameter \"work_mem\": \"x\""),
        ("nothing", "x", "42704", "unrecognized configuration parameter \"nothing\""),
        ("a.b", "a\nb", "22023", "parameter value for ALTER SYSTEM must not contain a newline"),
    ];
    for (name, value, code, message) in cases {
        let refused = told(alter_system(s, name, Some(value)));
        assert_eq!((&*refused.0, &*refused.1), (code, message));
    }
    assert!(c.port.written.borrow().is_empty());
}

static FOLLOWER: Extension = Extension {
    name: "follower",
    control: "",
    scripts: &[],
    library: "follower",
    functions: &[],
    settings: &[Setting {
        name: "follower.max",
        short: "Sets the number of rows.",
        long: None,
        kind: SettingKind::Int { default: 5000, min: 100, max: 10_000 },
        context: "postmaster",
    }],
};

fn started(settings: &[(&str, &str)]) -> (Client, SqlResult<()>) {
    started_with(settings, None)
}

fn started_with(settings: &[(&str, &str)], used: Option<usize>) -> (Client, SqlResult<()>) {
    let mut table = FnTable::default();
    table.add(&[("pg_has_role_id_id", yes), ("has_parameter_privilege_id_name", yes)]);
    table.add_extension(&TRGM);
    table.add_extension(&FOLLOWER);
    let mut c = client_with(table);
    let of = |(name, value): &(&str, &str)| ((*name).to_owned(), (*value).to_owned());
    let settings: Vec<_> = settings.iter().map(of).collect();
    c.port.used.set(used);
    c.port.started.replace(settings.clone());
    c.port.reloaded.replace(settings);
    let result = start(&mut c.kit.session, PRODUCT, &[]);
    (c, result)
}

/// Where the value of a variable comes from, and whether it is the one it goes back to.
fn origin(s: &mut Session, name: &str) -> (&'static str, bool) {
    let v = state::find(s, name).expect("a variable");
    let (now, reset) = (state::current(s, &v), state::reset_value(s, &v));
    (now.source.name(), now.value == reset.value)
}

#[test]
fn the_banks_of_the_other_crates_have_the_starting_values() {
    let mut all: Vec<_> =
        super::boot_values().iter().map(|(name, value)| format!("{name}={value}\n")).collect();
    all.sort();
    let all = all.concat();
    assert!(all == teseladb_rel_testkit::starting(), "starting.txt has to be:\n{all}");
}

#[test]
fn a_cluster_starts_with_what_was_written_when_it_was_created() {
    let mut c = client_with(FnTable::default());
    let s = &mut c.kit.session;
    c.port.zone.replace(Some("Europe/Madrid".to_owned()));
    c.port.most.set(Some(900));
    let written = vec![
        ("max_connections".to_owned(), "50".to_owned()),
        ("lc_time".to_owned(), "C".to_owned()),
    ];
    c.port.started.replace(written.clone());
    c.port.reloaded.replace(written);
    start_cluster(s).expect("the start");
    // What a server of the reference shows after `initdb`.
    for (name, value) in [
        ("DateStyle", "ISO, MDY"),
        ("TimeZone", "Europe/Madrid"),
        ("default_text_search_config", "pg_catalog.english"),
        ("lc_messages", "C.UTF-8"),
        ("lc_monetary", "C.UTF-8"),
        ("lc_numeric", "C.UTF-8"),
        ("log_timezone", "Europe/Madrid"),
        // Somebody wrote it later.
        ("lc_time", "C"),
    ] {
        assert_eq!(shown(s, name), value, "{name}");
        assert_eq!(origin(s, name), ("configuration file", true), "{name}");
    }
    // The limit is of each node.
    assert_eq!(shown(s, "max_connections"), "900");
    assert_eq!(origin(s, "max_connections"), ("command line", true));
    assert_eq!(shown(s, "max_wal_size"), "1GB");
    assert_eq!(origin(s, "max_wal_size"), ("default", true));
}

#[test]
fn an_extension_checks_its_variables() {
    let (mut c, result) = started(&[("session_preload_libraries", "pg_trgm")]);
    result.expect("the start");
    let s = &mut c.kit.session;
    let not_one = |value: &str| match value {
        "1" => Err(String::new()),
        "0.5" => Err("It is a half.".to_owned()),
        _ => Ok(()),
    };
    s.slot::<SettingChecks>().0.push((THRESHOLD, not_one));
    let add = s.slot::<Settings>().add;
    let mut set = |value: &str| told(add(s, None, THRESHOLD, value).map(drop));
    let message = |value: &str| format!("invalid value for parameter \"{THRESHOLD}\": {value}");
    assert_eq!(set("1"), ("22023".to_owned(), message("1"), None));
    let half = Some("It is a half.".to_owned());
    assert_eq!(set("0.5"), ("22023".to_owned(), message("0.5"), half));
}

#[test]
fn the_libraries_of_the_node_and_of_the_session_are_there_from_the_start() {
    let shared = ("shared_preload_libraries", "follower, \"$libdir/pg_trgm\"");
    let (mut c, result) = started(&[shared, ("follower.max", "200")]);
    result.expect("the start");
    assert_eq!(shown(&mut c.kit.session, "follower.max"), "200");
    assert_eq!(shown(&mut c.kit.session, THRESHOLD), "0.3");
    for name in ["session_preload_libraries", "local_preload_libraries"] {
        let (mut c, result) = started(&[(name, "pg_trgm")]);
        result.expect("the start");
        assert_eq!(shown(&mut c.kit.session, THRESHOLD), "0.3", "{name}");
    }
    // One that is only of the node does nothing in a session.
    let (mut c, result) = started(&[("session_preload_libraries", "follower")]);
    result.expect("the start");
    let unknown = "unrecognized configuration parameter \"follower.max\"";
    assert_eq!(shown(&mut c.kit.session, "follower.max"), unknown);

    let (_, result) = started(&[("shared_preload_libraries", "nothing")]);
    let message = "could not access file \"nothing\": No such file or directory".to_owned();
    assert_eq!(told(result), ("58P01".to_owned(), message, None));
    let (c, result) = started(&[("shared_preload_libraries", "a,,b")]);
    result.expect("the start");
    let logged = c.port.logged.borrow();
    let wrong = "invalid list syntax in parameter \"shared_preload_libraries\"";
    assert!(logged.iter().any(|e| e.message == wrong), "{logged:?}");
}

#[test]
fn a_statement_uses_the_stack_that_max_stack_depth_says() {
    let (mut c, result) = started_with(&[], Some(0));
    result.expect("the start");
    let s = &mut c.kit.session;
    // The stack of the test is 1 MB, less what is kept for the last call.
    assert_eq!(shown(s, "max_stack_depth"), "992kB");
    let add = s.slot::<Settings>().add;
    let message = "invalid value for parameter \"max_stack_depth\": 993".to_owned();
    let detail = "\"max_stack_depth\" must not exceed 992kB.".to_owned();
    let refused = add(s, None, "max_stack_depth", "993kB").map(drop);
    assert_eq!(told(refused), ("22023".to_owned(), message, Some(detail)));
    let mut is_within = |setting: &str, used: usize| {
        s.guc.set("max_stack_depth", setting);
        c.port.used.set(Some(used));
        s.check_stack().is_ok()
    };
    assert!(is_within("100", 100 << 10) && !is_within("100", (100 << 10) + 1));
    assert!(is_within("992", 992 << 10) && !is_within("992", (992 << 10) + 1));
    // What is not known limits nothing but the end of the stack.
    c.port.used.set(None);
    s.guc.set("max_stack_depth", "100");
    assert!(s.check_stack().is_ok());
}

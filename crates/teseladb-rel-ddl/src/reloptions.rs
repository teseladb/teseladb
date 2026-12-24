//! Translated from access/common/reloptions.c of the reference (see NOTICE): the options of the relations, of their columns and
//! of the tablespaces, which the catalogs keep as `name=value`.

use teseladb_rel_catalog::forms::{Form, PgOpclass};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{
    get_function, get_namespace_name, get_opclass_opfamily_and_input_type, get_opfamily_proc,
    quote_qualified_identifier,
};
use teseladb_rel_catalog::namespace::is_visible;
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::index_method::{MethodOption, extension_method};
use teseladb_rel_core::index_support::{OpclassOptions, PLACEHOLDER, call};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::WrittenNumbers;
use teseladb_rel_nodes::{DefElem, Node};
use teseladb_rel_types::ids::parse_bool;

use crate::define;
use crate::rows::cached;

/// The namespace of the options of the table where a table keeps its long values.
pub const TOAST_NAMESPACE: &str = "toast";

const HEAP: u16 = 1 << 0;
const TOAST: u16 = 1 << 1;
const BTREE: u16 = 1 << 2;
const HASH: u16 = 1 << 3;
const GIN: u16 = 1 << 4;
const GIST: u16 = 1 << 5;
const ATTRIBUTE: u16 = 1 << 6;
const TABLESPACE: u16 = 1 << 7;
const SPGIST: u16 = 1 << 8;
const VIEW: u16 = 1 << 9;
const BRIN: u16 = 1 << 10;

/// What the value of an option can be.
#[derive(Clone, Copy)]
enum Value {
    Bool,
    Int(i32, i32),
    Real(f64, f64),
    /// One of some words, and what to say of any other.
    Word(&'static [&'static str], &'static str),
    /// Any text: its method checks it.
    Text,
}

const INDEX_CLEANUP: [&str; 9] = ["auto", "on", "off", "true", "false", "yes", "no", "1", "0"];
const BUFFERING: [&str; 3] = ["auto", "on", "off"];
const ON_OFF_AUTO: &str = "Valid values are \"on\", \"off\", and \"auto\".";

/// The options, with what each is for.
const OPTIONS: &[(&str, u16, Value)] = &[
    ("autosummarize", BRIN, Value::Bool),
    ("autovacuum_enabled", HEAP | TOAST, Value::Bool),
    ("user_catalog_table", HEAP, Value::Bool),
    ("fastupdate", GIN, Value::Bool),
    ("security_barrier", VIEW, Value::Bool),
    ("security_invoker", VIEW, Value::Bool),
    ("deduplicate_items", BTREE, Value::Bool),
    ("vacuum_truncate", HEAP | TOAST, Value::Bool),
    ("fillfactor", HEAP, Value::Int(10, 100)),
    ("fillfactor", BTREE, Value::Int(10, 100)),
    ("fillfactor", HASH, Value::Int(10, 100)),
    ("fillfactor", GIST, Value::Int(10, 100)),
    ("fillfactor", SPGIST, Value::Int(10, 100)),
    ("autovacuum_parallel_workers", HEAP, Value::Int(-1, 1024)),
    ("autovacuum_vacuum_threshold", HEAP | TOAST, Value::Int(0, i32::MAX)),
    ("autovacuum_vacuum_max_threshold", HEAP | TOAST, Value::Int(-1, i32::MAX)),
    ("autovacuum_vacuum_insert_threshold", HEAP | TOAST, Value::Int(-1, i32::MAX)),
    ("autovacuum_analyze_threshold", HEAP, Value::Int(0, i32::MAX)),
    ("autovacuum_vacuum_cost_limit", HEAP | TOAST, Value::Int(1, 10000)),
    ("autovacuum_freeze_min_age", HEAP | TOAST, Value::Int(0, 1_000_000_000)),
    ("autovacuum_multixact_freeze_min_age", HEAP | TOAST, Value::Int(0, 1_000_000_000)),
    ("autovacuum_freeze_max_age", HEAP | TOAST, Value::Int(100_000, 2_000_000_000)),
    ("autovacuum_multixact_freeze_max_age", HEAP | TOAST, Value::Int(10_000, 2_000_000_000)),
    ("autovacuum_freeze_table_age", HEAP | TOAST, Value::Int(0, 2_000_000_000)),
    ("autovacuum_multixact_freeze_table_age", HEAP | TOAST, Value::Int(0, 2_000_000_000)),
    ("log_autovacuum_min_duration", HEAP | TOAST, Value::Int(-1, i32::MAX)),
    ("log_autoanalyze_min_duration", HEAP, Value::Int(-1, i32::MAX)),
    ("toast_tuple_target", HEAP, Value::Int(128, 8160)),
    ("pages_per_range", BRIN, Value::Int(1, 131072)),
    ("gin_pending_list_limit", GIN, Value::Int(64, i32::MAX)),
    ("effective_io_concurrency", TABLESPACE, Value::Int(0, 1000)),
    ("maintenance_io_concurrency", TABLESPACE, Value::Int(0, 1000)),
    ("parallel_workers", HEAP, Value::Int(0, 1024)),
    ("autovacuum_vacuum_cost_delay", HEAP | TOAST, Value::Real(0.0, 100.0)),
    ("autovacuum_vacuum_scale_factor", HEAP | TOAST, Value::Real(0.0, 100.0)),
    ("autovacuum_vacuum_insert_scale_factor", HEAP | TOAST, Value::Real(0.0, 100.0)),
    ("autovacuum_analyze_scale_factor", HEAP, Value::Real(0.0, 100.0)),
    ("vacuum_max_eager_freeze_failure_rate", HEAP | TOAST, Value::Real(0.0, 1.0)),
    ("seq_page_cost", TABLESPACE, Value::Real(0.0, f64::MAX)),
    ("random_page_cost", TABLESPACE, Value::Real(0.0, f64::MAX)),
    ("n_distinct", ATTRIBUTE, Value::Real(-1.0, f64::MAX)),
    ("n_distinct_inherited", ATTRIBUTE, Value::Real(-1.0, f64::MAX)),
    ("vacuum_cleanup_index_scale_factor", BTREE, Value::Real(0.0, 1e10)),
    ("vacuum_index_cleanup", HEAP | TOAST, Value::Word(&INDEX_CLEANUP, ON_OFF_AUTO)),
    ("buffering", GIST, Value::Word(&BUFFERING, ON_OFF_AUTO)),
    (
        "check_option",
        VIEW,
        Value::Word(&["local", "cascaded"], "Valid values are \"local\" and \"cascaded\"."),
    ),
];

fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

/// The options there are with the changes of a list: those it names go, and unless it is a `RESET` come back with their new
/// values. It only looks at those of a namespace; the others have to be of one that `namespaces` allows. With `no_oids` it
/// takes `oids = false`, which says nothing.
pub fn changed(
    s: &mut Session,
    old: Vec<String>,
    list: &[Node],
    namespace: Option<&str>,
    namespaces: &[&str],
    no_oids: bool,
    reset: bool,
) -> SqlResult<Vec<String>> {
    let list = define::options(list)?;
    let ours = |option: &&&DefElem| option.defnamespace.as_deref() == namespace;
    let named = |text: &String| {
        let is = |o: &DefElem| text.split_once('=').is_some_and(|(n, _)| n == define::name(o));
        list.iter().filter(ours).any(|o| is(o))
    };
    let mut out: Vec<String> = old.into_iter().filter(|text| !named(text)).collect();
    for option in &list {
        if reset {
            if option.arg.is_some() {
                let text = "RESET must not include values for parameters";
                return Err(SqlError::new(states::SYNTAX_ERROR, text));
            }
            continue;
        }
        if let Some(given) = option.defnamespace.as_deref()
            && !namespaces.contains(&given)
        {
            return Err(invalid(format!("unrecognized parameter namespace \"{given}\"")));
        }
        if !ours(&option) {
            continue;
        }
        let name = define::name(option);
        let value =
            if option.arg.is_some() { define::string(s, option)? } else { "true".to_owned() };
        if name.contains('=') {
            let text = format!("invalid option name \"{name}\": must not contain \"=\"");
            return Err(invalid(text));
        }
        if no_oids && option.defnamespace.is_none() && name == "oids" {
            if define::boolean(s, option)? {
                return Err(SqlError::unsupported("tables declared WITH OIDS are not supported"));
            }
            continue;
        }
        out.push(format!("{name}={value}"));
    }
    Ok(out)
}

/// The options as a command writes them: `untransformRelOptions`.
pub fn written(options: &[String]) -> Vec<DefElem> {
    let write = |text: &String| {
        let (name, value) = match text.split_once('=') {
            Some((name, value)) => (name, Some(Node::string(value.to_owned()))),
            None => (text.as_str(), None),
        };
        DefElem { defname: Some(name.to_owned()), arg: value, location: -1, ..DefElem::default() }
    };
    options.iter().map(write).collect()
}

/// The value an option has.
pub fn value<'a>(options: &'a [String], name: &str) -> Option<&'a str> {
    options.iter().find_map(|o| o.split_once('=').filter(|(n, _)| *n == name)).map(|(_, v)| v)
}

/// Whether an option that is true or false has been set to true.
pub fn is_on(options: &[String], name: &str) -> bool {
    value(options, name).and_then(parse_bool).unwrap_or(false)
}

/// Fails if some option is not one of its kind, comes twice or has a value it cannot have.
fn check(s: &mut Session, options: &[String], kind: u16) -> SqlResult<()> {
    check_all(s, options, |name| {
        let known = OPTIONS.iter().find(|(n, kinds, _)| *n == name && kinds & kind != 0);
        known.map(|(name, _, allowed)| (*name, *allowed))
    })
}

/// The same with the options that a function knows.
fn check_all(
    s: &mut Session,
    options: &[String],
    known: impl Fn(&str) -> Option<(&'static str, Value)>,
) -> SqlResult<()> {
    let mut seen: Vec<&str> = Vec::new();
    for text in options {
        let (name, value) = text.split_once('=').unwrap_or((text, ""));
        let Some((name, allowed)) = known(name).filter(|_| text.contains('=')) else {
            return Err(invalid(format!("unrecognized parameter \"{name}\"")));
        };
        if seen.contains(&name) {
            return Err(invalid(format!("parameter \"{name}\" specified more than once")));
        }
        check_value(s, name, value, &allowed)?;
        seen.push(name);
    }
    Ok(())
}

fn check_value(s: &mut Session, name: &str, value: &str, allowed: &Value) -> SqlResult<()> {
    let bad = |what: &str| invalid(format!("invalid value for {what} option \"{name}\": {value}"));
    let out = || invalid(format!("value {value} out of bounds for option \"{name}\""));
    let numbers = *s.slot::<WrittenNumbers>();
    match allowed {
        Value::Bool => parse_bool(value).map(|_| ()).ok_or_else(|| bad("boolean")),
        Value::Int(min, max) => {
            let number = (numbers.int)(value)?.ok_or_else(|| bad("integer"))?;
            if (min..=max).contains(&&number) {
                return Ok(());
            }
            Err(out().detail(format!("Valid values are between \"{min}\" and \"{max}\".")))
        }
        Value::Real(min, max) => {
            let number = (numbers.real)(value)?.ok_or_else(|| bad("floating point"))?;
            if number < *min || number > *max {
                let detail = format!("Valid values are between \"{min:.6}\" and \"{max:.6}\".");
                return Err(out().detail(detail));
            }
            Ok(())
        }
        Value::Word(words, detail) => {
            if words.iter().any(|word| word.eq_ignore_ascii_case(value)) {
                return Ok(());
            }
            Err(bad("enum").detail(*detail))
        }
        Value::Text => Ok(()),
    }
}

/// Checks the options of a table or of a materialized view, or of the table of the long values of one.
pub fn check_table(s: &mut Session, kind: u8, options: &[String]) -> SqlResult<()> {
    match kind {
        RELKIND_TOASTVALUE => check(s, options, TOAST),
        RELKIND_RELATION | RELKIND_MATVIEW => check(s, options, HEAP),
        _ => Ok(()),
    }
}

/// Checks the options a command gives to the table of the long values. Nothing keeps them: the long values of a table are in
/// its own rows.
pub fn check_toast(s: &mut Session, list: &[Node]) -> SqlResult<()> {
    let names = [TOAST_NAMESPACE];
    let options = changed(s, Vec::new(), list, Some(TOAST_NAMESPACE), &names, true, false)?;
    check_table(s, RELKIND_TOASTVALUE, &options)
}

/// Checks the options of a partitioned table, which has none.
pub fn check_partitioned(options: &[String]) -> SqlResult<()> {
    if options.is_empty() {
        return Ok(());
    }
    let text = "cannot specify storage parameters for a partitioned table";
    Err(SqlError::new(states::WRONG_OBJECT_TYPE, text)
        .hint("Specify storage parameters for its leaf partitions instead."))
}

/// Checks the options of a view.
pub fn check_view(s: &mut Session, options: &[String]) -> SqlResult<()> {
    check(s, options, VIEW)
}

/// Checks the options of a column.
pub fn check_column(s: &mut Session, options: &[String]) -> SqlResult<()> {
    let of_users = |text: &&String| {
        !text.split_once('=').is_some_and(|(n, _)| n == crate::table::COLUMN_VERSION)
    };
    let options: Vec<String> = options.iter().filter(of_users).cloned().collect();
    check(s, &options, ATTRIBUTE)
}

/// Checks the options of a tablespace.
pub fn check_tablespace(s: &mut Session, options: &[String]) -> SqlResult<()> {
    check(s, options, TABLESPACE)
}

/// Checks the options of an index of an access method, from the function that makes the method (`pg_am.amhandler`).
pub fn check_index(s: &mut Session, handler: Oid, options: &[String]) -> SqlResult<()> {
    if options.is_empty() {
        return Ok(());
    }
    let source = get_function(s, handler)?.prosrc;
    let kind = match source.as_str() {
        "bthandler" => BTREE,
        "hashhandler" => HASH,
        "ginhandler" => GIN,
        "gisthandler" => GIST,
        "spghandler" => SPGIST,
        "brinhandler" => BRIN,
        _ => {
            let method = extension_method(s, handler)?;
            return check_all(s, options, |name| {
                Some(match method.option(name)? {
                    MethodOption::Int(o) => (o.name, Value::Int(o.range.0, o.range.1)),
                    MethodOption::Text(name) => (name, Value::Text),
                })
            });
        }
    };
    check(s, options, kind)
}

/// Checks the options of a class of operators of an index, with the function its access method reads them with (its number
/// among those of a class; 0 for none).
pub fn check_class(
    s: &mut Session,
    class: Oid,
    function: i16,
    options: &[String],
) -> SqlResult<()> {
    let (family, input) = get_opclass_opfamily_and_input_type(s, class)?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for opclass {class}")))?;
    let reader = match function {
        0 => Oid::INVALID,
        function => get_opfamily_proc(s, family, input, input, function)?,
    };
    if !reader.is_valid() {
        let form: PgOpclass =
            cached(s, CacheId::Claoid, &[class.into()], &format!("opclass {class}"))?;
        let visible = is_visible(s, PgOpclass::CATALOG, class)?;
        let schema = if visible { None } else { get_namespace_name(s, form.opcnamespace)? };
        let name = quote_qualified_identifier(s, schema.as_deref(), &form.opcname);
        return Err(invalid(format!("operator class {name} has no options")));
    }
    let mut given = Vec::with_capacity(options.len());
    for text in options {
        let (name, value) = text.split_once('=').unwrap_or((text, ""));
        given.push((name.to_owned(), value.to_owned()));
    }
    let data = OpclassOptions { given, made: None };
    call(s, reader, Oid::INVALID, &[Some(PLACEHOLDER)], &None, data).map(|_| ())
}

/// The options that change how a relation is read or written, which nobody can be using then. The rest are only for the
/// commands that maintain the relation.
const EXCLUSIVE: [&str; 8] = [
    "autosummarize",
    "user_catalog_table",
    "fastupdate",
    "security_barrier",
    "security_invoker",
    "pages_per_range",
    "gin_pending_list_limit",
    "buffering",
];

/// The lock it takes to change some options: `AlterTableGetRelOptionsLockLevel`. One that does not exist takes none, and
/// is an error later.
pub fn lock_level(options: &[Node]) -> SqlResult<i32> {
    if options.is_empty() {
        return Ok(lock::ACCESS_EXCLUSIVE);
    }
    let mut level = 0;
    for option in define::options(options)? {
        let name = define::name(option);
        let of = if EXCLUSIVE.contains(&name) || name == "check_option" {
            lock::ACCESS_EXCLUSIVE
        } else if OPTIONS.iter().any(|(known, ..)| *known == name) {
            lock::SHARE_UPDATE_EXCLUSIVE
        } else {
            0
        };
        level = level.max(of);
    }
    Ok(level)
}

#[cfg(test)]
mod tests {
    use teseladb_rel_parse::parse;

    use super::*;
    use crate::testing::kit;

    /// The options of a `CREATE TABLE`, checked as it does.
    fn table(s: &mut Session, text: &str) -> Result<Vec<String>, String> {
        let written = parse(s, &format!("CREATE TABLE t (a int) WITH ({text})")).unwrap();
        let Some(Node::CreateStmt(stmt)) = &written[0].stmt else { panic!("{text}") };
        let made = changed(s, Vec::new(), &stmt.options, None, &[TOAST_NAMESPACE], true, false)
            .and_then(|options| check_table(s, RELKIND_RELATION, &options).map(|()| options));
        made.map_err(|e| match &e.fields.detail {
            Some(detail) => format!("{}|{detail}", e.message),
            None => e.message.clone(),
        })
    }

    #[test]
    fn the_values_have_to_be_of_their_kind() {
        let mut kit = kit();
        let s = &mut kit.session;
        const BOUNDS: &str = "Valid values are between";
        for (options, expected) in [
            (
                "toast_tuple_target=1",
                format!(
                    "value 1 out of bounds for option \"toast_tuple_target\"|{BOUNDS} \"128\" and \"8160\"."
                ),
            ),
            (
                "fillfactor=2",
                format!(
                    "value 2 out of bounds for option \"fillfactor\"|{BOUNDS} \"10\" and \"100\"."
                ),
            ),
            ("fillfactor=x", "invalid value for integer option \"fillfactor\": x".into()),
            (
                "autovacuum_enabled=x",
                "invalid value for boolean option \"autovacuum_enabled\": x".into(),
            ),
            ("vacuum_truncate=x", "invalid value for boolean option \"vacuum_truncate\": x".into()),
            (
                "autovacuum_vacuum_cost_delay=101",
                format!(
                    "value 101 out of bounds for option \"autovacuum_vacuum_cost_delay\"|{BOUNDS} \"0.000000\" and \"100.000000\"."
                ),
            ),
            (
                "autovacuum_vacuum_cost_delay=x",
                "invalid value for floating point option \"autovacuum_vacuum_cost_delay\": x"
                    .into(),
            ),
            (
                "vacuum_index_cleanup=x",
                format!("invalid value for enum option \"vacuum_index_cleanup\": x|{ON_OFF_AUTO}"),
            ),
            (
                "fillfactor=30, fillfactor=40",
                "parameter \"fillfactor\" specified more than once".into(),
            ),
            ("nada", "unrecognized parameter \"nada\"".into()),
            ("security_barrier", "unrecognized parameter \"security_barrier\"".into()),
            ("no.a=1", "unrecognized parameter namespace \"no\"".into()),
            ("\"a=b\"=1", "invalid option name \"a=b\": must not contain \"=\"".into()),
            ("oids", "tables declared WITH OIDS are not supported".into()),
        ] {
            assert_eq!(table(s, options), Err(expected), "{options}");
        }
        let good = "oids=false, Fillfactor=30.5, autovacuum_enabled, toast.vacuum_truncate=off";
        assert_eq!(
            table(s, good).unwrap(),
            ["fillfactor=30.5".to_owned(), "autovacuum_enabled=true".to_owned()]
        );
    }

    #[test]
    fn a_change_replaces_what_it_names() {
        let mut kit = kit();
        let s = &mut kit.session;
        let old = || vec!["fillfactor=50".to_owned(), "fill=1".to_owned()];
        let option = |name: &str, arg: Option<Node>| {
            Node::from(DefElem { defname: Some(name.to_owned()), arg, ..DefElem::default() })
        };
        let set = [option("fillfactor", Some(Node::Integer(20)))];
        let new = changed(s, old(), &set, None, &[], false, false).unwrap();
        assert_eq!(new, ["fill=1", "fillfactor=20"]);
        assert_eq!(value(&new, "fillfactor"), Some("20"));
        assert_eq!(written(&new)[1].arg, Some(Node::string("20".to_owned())));
        let error = changed(s, old(), &set, None, &[], false, true).unwrap_err();
        assert_eq!(error.message, "RESET must not include values for parameters");
        let reset = [option("fillfactor", None)];
        assert_eq!(changed(s, old(), &reset, None, &[], false, true).unwrap(), ["fill=1"]);
    }

    #[test]
    fn each_kind_of_object_has_its_options() {
        let mut kit = kit();
        let s = &mut kit.session;
        let list = |text: &str| vec![text.to_owned()];
        check_view(s, &list("check_option=LOCAL")).unwrap();
        check_view(s, &list("security_barrier=true")).unwrap();
        assert!(is_on(&list("security_barrier=on"), "security_barrier"));
        assert!(!is_on(&[], "security_barrier"));
        assert!(check_view(s, &list("fillfactor=10")).is_err());
        check_column(s, &["pg_attver=3".to_owned(), "n_distinct=-0.5".to_owned()]).unwrap();
        assert!(check_column(s, &list("n_distinct=-2")).is_err());
        check_tablespace(s, &list("random_page_cost=2")).unwrap();
        // `bthandler`, `ginhandler`.
        check_index(s, Oid(330), &list("deduplicate_items=off")).unwrap();
        assert!(check_index(s, Oid(333), &list("deduplicate_items=off")).is_err());
        assert_eq!(
            check_partitioned(&list("fillfactor=20")).unwrap_err().message,
            "cannot specify storage parameters for a partitioned table"
        );
    }
}

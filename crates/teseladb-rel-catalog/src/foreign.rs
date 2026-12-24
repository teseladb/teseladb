//! The wrappers of the data of other places, their servers, their users and their tables. Translated from foreign/foreign.c
//! of the reference (see NOTICE).

use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};

use crate::acl::role_name;
use crate::forms::{
    Form, PgAttribute, PgForeignDataWrapper, PgForeignServer, PgForeignTable, PgUserMapping,
};
use crate::lsyscache::{get_function, get_oid};

/// The setting with the kinds of relations of the users that cannot be read.
const RESTRICTED: &str = "restrict_nonsystem_relation_kind";

/// The options of an object: each name and its value (`untransformRelOptions`).
pub type Options = Vec<(String, String)>;

fn options(written: Option<Vec<String>>) -> Options {
    let of = |text: String| match text.split_once('=') {
        Some((name, value)) => (name.to_owned(), value.to_owned()),
        None => (text, String::new()),
    };
    written.unwrap_or_default().into_iter().map(of).collect()
}

/// A wrapper: how the data of a kind of place is read.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub struct Wrapper {
    pub oid: Oid,
    pub owner: Oid,
    pub name: String,
    pub handler: Oid,
    pub validator: Oid,
    pub connection: Oid,
    pub options: Options,
}

/// A server of a wrapper.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub struct Server {
    pub oid: Oid,
    pub wrapper: Oid,
    pub owner: Oid,
    pub name: String,
    pub kind: Option<String>,
    pub version: Option<String>,
    pub options: Options,
}

/// Who a role is in a server.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub struct Mapping {
    pub oid: Oid,
    pub user: Oid,
    pub server: Oid,
    pub options: Options,
}

/// A table of a server.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)]
pub struct Table {
    pub relation: Oid,
    pub server: Oid,
    pub options: Options,
}

fn need<F: Form>(s: &mut Session, cache: CacheId, oid: Oid, what: &str) -> SqlResult<F> {
    let row = s.lookup(cache, &[oid.into()])?;
    let missing = || SqlError::internal(format!("cache lookup failed for {what} {oid}"));
    F::of(&*row.ok_or_else(missing)?)
}

/// `GetForeignDataWrapper`
pub fn wrapper(s: &mut Session, oid: Oid) -> SqlResult<Wrapper> {
    let cache = CacheId::Foreigndatawrapperoid;
    let form: PgForeignDataWrapper = need(s, cache, oid, "foreign-data wrapper")?;
    Ok(Wrapper {
        oid,
        owner: form.fdwowner,
        name: form.fdwname,
        handler: form.fdwhandler,
        validator: form.fdwvalidator,
        connection: form.fdwconnection,
        options: options(form.fdwoptions),
    })
}

/// `get_foreign_data_wrapper_oid`
pub fn wrapper_oid(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    let oid = get_oid(s, CacheId::Foreigndatawrappername, &[name.into()])?;
    found(oid, missing_ok, || format!("foreign-data wrapper \"{name}\" does not exist"))
}

/// `GetForeignServer`
pub fn server(s: &mut Session, oid: Oid) -> SqlResult<Server> {
    let form: PgForeignServer = need(s, CacheId::Foreignserveroid, oid, "foreign server")?;
    Ok(Server {
        oid,
        wrapper: form.srvfdw,
        owner: form.srvowner,
        name: form.srvname,
        kind: form.srvtype,
        version: form.srvversion,
        options: options(form.srvoptions),
    })
}

/// `get_foreign_server_oid`
pub fn server_oid(s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<Oid> {
    let oid = get_oid(s, CacheId::Foreignservername, &[name.into()])?;
    found(oid, missing_ok, || format!("server \"{name}\" does not exist"))
}

fn found(oid: Oid, missing_ok: bool, message: impl FnOnce() -> String) -> SqlResult<Oid> {
    if oid.is_valid() || missing_ok {
        return Ok(oid);
    }
    Err(SqlError::new(states::UNDEFINED_OBJECT, message()))
}

/// `GetUserMapping`: that of the role, or that of everyone.
pub fn mapping(s: &mut Session, user: Oid, of: Oid) -> SqlResult<Mapping> {
    let cache = CacheId::Usermappinguserserver;
    let mut row = s.lookup(cache, &[user.into(), of.into()])?;
    if row.is_none() {
        row = s.lookup(cache, &[Oid::INVALID.into(), of.into()])?;
    }
    let Some(row) = row else {
        let server = server(s, of)?.name;
        let user = if user.is_valid() { role_name(s, user)? } else { "public".to_owned() };
        let message = format!("user mapping not found for user \"{user}\", server \"{server}\"");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, message));
    };
    let form = PgUserMapping::of(&row)?;
    Ok(Mapping { oid: form.oid, user, server: of, options: options(form.umoptions) })
}

/// `GetForeignTable`
pub fn table(s: &mut Session, relation: Oid) -> SqlResult<Table> {
    let form: PgForeignTable = need(s, CacheId::Foreigntablerel, relation, "foreign table")?;
    Ok(Table { relation, server: form.ftserver, options: options(form.ftoptions) })
}

/// `GetForeignColumnOptions`
pub fn column_options(s: &mut Session, relation: Oid, column: i16) -> SqlResult<Options> {
    let row = s.lookup(CacheId::Attnum, &[relation.into(), column.into()])?.ok_or_else(|| {
        let what = format!("attribute {column} of relation {relation}");
        SqlError::internal(format!("cache lookup failed for {what}"))
    })?;
    Ok(options(PgAttribute::of(&row)?.attfdwoptions))
}

/// The name in the code of the function that handles the tables of a server: `GetFdwRoutineByServerId`, whose routine is
/// of the planner and of the executor.
pub fn handler_of_server(s: &mut Session, oid: Oid) -> SqlResult<String> {
    let of = server(s, oid)?.wrapper;
    let wrapper = wrapper(s, of)?;
    if !wrapper.handler.is_valid() {
        let message = format!("foreign-data wrapper \"{}\" has no handler", wrapper.name);
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message));
    }
    let kinds = s.guc.get(RESTRICTED).unwrap_or_default().to_owned();
    if kinds.split(',').any(|kind| kind.trim().eq_ignore_ascii_case("foreign-table")) {
        let message = "access to non-system foreign table is restricted";
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message));
    }
    Ok(get_function(s, wrapper.handler)?.prosrc)
}

/// The same for a table: `GetFdwRoutineByRelId`.
pub fn handler_of_table(s: &mut Session, relation: Oid) -> SqlResult<String> {
    let server = table(s, relation)?.server;
    handler_of_server(s, server)
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::ids::pg_type::INT4OID;

    use super::*;
    use crate::bootstrap::BOOTSTRAP_SUPERUSER;
    use crate::testing::{kit, relation, role};

    const WRAPPER: Oid = Oid(70_001);
    const SERVER: Oid = Oid(70_002);
    const READER: Oid = Oid(70_003);

    fn insert<F: Form>(s: &mut Session, form: &F) {
        s.catalog().insert(s, F::CATALOG, form.row()).unwrap();
        crate::increment(s).unwrap();
    }

    fn given(list: &[&str]) -> Option<Vec<String>> {
        Some(list.iter().map(|o| (*o).to_owned()).collect())
    }

    #[test]
    fn a_table_says_its_server_and_its_options() {
        let mut kit = kit();
        let s = &mut kit.session;
        // Any function of the catalogs does for a handler.
        let handler = Oid(1242);
        let mut one = PgForeignDataWrapper {
            oid: WRAPPER,
            fdwname: "files".into(),
            fdwowner: BOOTSTRAP_SUPERUSER,
            fdwhandler: handler,
            ..Default::default()
        };
        insert(s, &one);
        insert(
            s,
            &PgForeignServer {
                oid: SERVER,
                srvname: "here".into(),
                srvowner: BOOTSTRAP_SUPERUSER,
                srvfdw: WRAPPER,
                srvversion: Some("2".into()),
                srvoptions: given(&["host=a=b", "bare"]),
                ..Default::default()
            },
        );
        let rel = relation(s, "remote", b'f', &[("x", INT4OID)]);
        let row = PgForeignTable { ftrelid: rel, ftserver: SERVER, ftoptions: None };
        insert(s, &row);

        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        let of = table(s, rel).unwrap();
        assert_eq!((of.server, of.options), (SERVER, vec![]));
        let of = server(s, SERVER).unwrap();
        assert_eq!(of.options, [pair("host", "a=b"), pair("bare", "")]);
        assert_eq!((of.kind, of.version.as_deref()), (None, Some("2")));
        assert_eq!(server_oid(s, "here", false), Ok(SERVER));
        assert_eq!(wrapper_oid(s, "files", false), Ok(WRAPPER));
        assert_eq!(server_oid(s, "there", true), Ok(Oid::INVALID));
        let error = server_oid(s, "there", false).unwrap_err();
        assert_eq!(error.message, "server \"there\" does not exist");
        let error = wrapper_oid(s, "there", false).unwrap_err();
        assert_eq!(error.message, "foreign-data wrapper \"there\" does not exist");
        assert_eq!(column_options(s, rel, 1), Ok(vec![]));
        let error = column_options(s, rel, 9).unwrap_err();
        assert!(error.message.starts_with("cache lookup failed for attribute 9 of relation"));

        assert_eq!(handler_of_table(s, rel), Ok("boolin".to_owned()));
        s.guc.set(RESTRICTED, "view, foreign-table");
        let error = handler_of_table(s, rel).unwrap_err();
        assert_eq!(error.message, "access to non-system foreign table is restricted");
        s.guc.clear(RESTRICTED);

        (one.oid, one.fdwname, one.fdwhandler) = (Oid(70_004), "bare".into(), Oid::INVALID);
        insert(s, &one);
        let bare = PgForeignServer {
            oid: Oid(70_005),
            srvname: "empty".into(),
            srvfdw: one.oid,
            ..Default::default()
        };
        insert(s, &bare);
        let error = handler_of_server(s, bare.oid).unwrap_err();
        assert_eq!(error.message, "foreign-data wrapper \"bare\" has no handler");
    }

    #[test]
    fn a_user_without_a_mapping_has_that_of_everyone() {
        let mut kit = kit();
        let s = &mut kit.session;
        role(s, READER, "reader", false);
        insert(s, &PgForeignServer { oid: SERVER, srvname: "here".into(), ..Default::default() });
        let error = mapping(s, READER, SERVER).unwrap_err();
        assert_eq!(error.message, "user mapping not found for user \"reader\", server \"here\"");
        let mut row = PgUserMapping {
            oid: Oid(70_006),
            umserver: SERVER,
            umoptions: given(&["user=all"]),
            ..Default::default()
        };
        insert(s, &row);
        let of = mapping(s, READER, SERVER).unwrap();
        assert_eq!((of.oid, of.user), (Oid(70_006), READER));
        (row.oid, row.umuser, row.umoptions) = (Oid(70_007), READER, given(&["user=one"]));
        insert(s, &row);
        assert_eq!(mapping(s, READER, SERVER).unwrap().options[0].1, "one");
    }
}

//! Translated from replication/libpqwalreceiver/libpqwalreceiver.c, and from what subscriptioncmds.c asks of the other
//! server, of the reference (see NOTICE): the connection of a subscription to its publisher.

use teseladb_names::rel::{OLD_PUBLISHER, PRODUCT_LOWER};
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_rel_name, get_rel_namespace};
use teseladb_rel_core::ids::pg_class::RELKIND_SEQUENCE;
use teseladb_rel_core::quote::quote_literal;
use teseladb_rel_core::remote::{Answer, Network, OPTIONS, Remote, Request};
use teseladb_rel_core::{Oid, Session, Severity, SqlError, SqlResult, SqlState, states};
use teseladb_rel_types::ids::parse_lsn;
use teseladb_sqlwire::rel::client::conninfo::{self, Given};
use teseladb_sqlwire::rel::client::error_text;

use super::options::ORIGIN_NONE;
use super::{literals, not_now, shown};
use crate::logical::Lsn;

/// The versions from which a publisher has something.
const LISTS_OF_COLUMNS: i32 = 150_000;
const OPTIONS_IN_PARENTHESES: i32 = 150_000;
const SEVERAL_PUBLICATIONS: i32 = 160_000;
const SEQUENCES: i32 = 190_000;

/// Has no name of a relation or of a function mean another one than it says.
const SECURE_PATH: &str = "SELECT pg_catalog.set_config('search_path', '', false);";
/// Has the values come as they are read here.
const SETTINGS: &str = " -c datestyle=ISO -c extra_float_digits=3 -c intervalstyle=";
const DATABASE_ENCODING: &str = "UTF8";

/// The options that could write files of this server or tell its secrets.
const UNSAFE: [&str; 6] = [
    "oauth_issuer",
    "oauth_client_id",
    "oauth_client_secret",
    "oauth_scope",
    "oauth_ca_file",
    "sslkeylogfile",
];

/// What becomes of the snapshot of a slot that is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotSnapshot {
    /// Nobody uses it.
    Nothing,
    /// The transaction in course there reads with it.
    Use,
}

/// What a statement gave there.
#[derive(Debug)]
pub(crate) enum Gave {
    Rows(Vec<Vec<Option<String>>>),
    Done,
    /// The data of a copy come.
    CopyOut,
    /// Data go both ways.
    CopyBoth,
    /// It failed, with the code and the text of why.
    Failed(Option<SqlState>, String),
}

impl Gave {
    /// The rows, or an error that says what could not be received.
    pub fn rows(self, code: SqlState, what: &str) -> SqlResult<Vec<Vec<Option<String>>>> {
        match self {
            Gave::Rows(rows) => Ok(rows),
            Gave::Failed(_, why) => Err(SqlError::new(code, format!("{what}: {why}"))),
            _ => Err(SqlError::new(code, format!("{what}: "))),
        }
    }
}

/// A connection to a publisher.
pub(crate) struct Publisher {
    pub link: Box<dyn Remote>,
    /// Whether it ended the copy or the stream that it was giving.
    pub ended: bool,
}

fn prohibited(detail: &str) -> SqlError {
    let code = states::S_R_E_PROHIBITED_SQL_STATEMENT_ATTEMPTED;
    SqlError::new(code, "password is required").detail(detail)
}

/// Fails if the text of a connection cannot be read, or if it has no password and needs one: `walrcv_check_conninfo`.
pub(crate) fn check(text: &str, needs_password: bool) -> SqlResult<Given> {
    let given = conninfo::parse(text).map_err(|e| {
        let text = format!("invalid connection string syntax: {e}\n");
        SqlError::new(states::SYNTAX_ERROR, text)
    })?;
    if needs_password && !given.iter().any(|(name, value)| name == "password" && !value.is_empty())
    {
        let detail = "Non-superusers must provide a password in the connection string.";
        return Err(prohibited(detail));
    }
    Ok(given)
}

/// An identifier between quotes, as the grammar of replication reads it.
pub(crate) fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl Publisher {
    /// Opens a connection of replication. The inner `Err` is why it was not opened: `walrcv_connect`.
    pub fn connect(
        s: &mut Session,
        text: &str,
        needs_password: bool,
        application: &str,
    ) -> SqlResult<Result<Publisher, String>> {
        let mut options = check(text, needs_password)?;
        for option in OPTIONS.iter().filter(|o| UNSAFE.contains(&o.name)) {
            if options.iter().any(|(name, _)| name == option.name) {
                let text =
                    format!("permission denied to set connection option \"{}\"", option.name);
                return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
            }
        }
        let theirs = options.iter().find(|(name, _)| name == "options").map(|(_, v)| v.as_str());
        let settings = format!("{}{SETTINGS}{PRODUCT_LOWER}", theirs.unwrap_or_default());
        for (name, value) in [
            ("replication", "database"),
            ("client_encoding", DATABASE_ENCODING),
            ("options", settings.as_str()),
            ("fallback_application_name", application),
        ] {
            options.push((name.to_owned(), value.to_owned()));
        }
        let network = Network::of(s)?;
        let link = match network.connect(s, &options)? {
            Ok(link) => link,
            Err(why) => return Ok(Err(why.trim_end_matches('\n').to_owned())),
        };
        if needs_password && !link.password_used() {
            let detail = "Non-superuser cannot connect if the server does not request a password.";
            return Err(prohibited(detail).hint(
                "Target server's authentication method must be changed, or set password_required=false in the subscription parameters.",
            ));
        }
        let mut publisher = Publisher { link, ended: false };
        match publisher.run(s, SECURE_PATH)? {
            Gave::Rows(_) => Ok(Ok(publisher)),
            Gave::Failed(_, why) => Ok(Err(format!("could not clear search path: {why}"))),
            _ => Ok(Err("could not clear search path: ".to_owned())),
        }
    }

    /// The same, where not to connect is an error of the command.
    pub fn need(
        s: &mut Session,
        text: &str,
        needs_password: bool,
        subscription: &str,
    ) -> SqlResult<Publisher> {
        Publisher::connect(s, text, needs_password, subscription)?.map_err(|why| {
            let text = format!(
                "subscription \"{subscription}\" could not connect to the publisher: {why}"
            );
            SqlError::new(states::CONNECTION_FAILURE, text)
        })
    }

    /// Leaves in the log what the other server says.
    pub fn log_notices(&mut self, s: &mut Session) {
        for notice in self.link.notices() {
            let text = format!("received message via replication: {}", error_text(&notice));
            s.notice(SqlError::message(Severity::Log, states::SUCCESSFUL_COMPLETION, text));
        }
    }

    /// Runs a statement: `walrcv_exec`. After several, it is what the last one gave.
    pub fn run(&mut self, s: &mut Session, text: &str) -> SqlResult<Gave> {
        self.ended = false;
        self.link.send(s, Request::Query(text))?;
        self.answer(s)
    }

    /// What the statement in course gives.
    pub fn answer(&mut self, s: &mut Session) -> SqlResult<Gave> {
        let mut gave = Gave::Failed(None, "empty query".to_owned());
        while let Some(answer) = self.link.next(s)? {
            gave = match answer {
                Answer::Tuples(tuples) => {
                    let text = |v: Vec<u8>| String::from_utf8_lossy(&v).into_owned();
                    let row =
                        |r: Vec<Option<Vec<u8>>>| r.into_iter().map(|v| v.map(text)).collect();
                    Gave::Rows(tuples.rows.into_iter().map(row).collect())
                }
                Answer::Command(_) => Gave::Done,
                Answer::Empty => Gave::Failed(None, "empty query".to_owned()),
                Answer::Error(e) => Gave::Failed(Some(e.code), error_text(&e)),
                Answer::CopyIn(_) => {
                    self.link.end_copy(s, Some("unexpected COPY FROM STDIN"))?;
                    continue;
                }
                Answer::CopyOut(_) => return Ok(Gave::CopyOut),
                Answer::CopyBoth(_) => return Ok(Gave::CopyBoth),
            };
        }
        self.log_notices(s);
        Ok(gave)
    }

    /// Makes a slot and gives where it starts: `walrcv_create_slot`.
    pub fn create_slot(
        &mut self,
        s: &mut Session,
        name: &str,
        two_phase: bool,
        failover: bool,
        snapshot: SlotSnapshot,
    ) -> SqlResult<Lsn> {
        let modern = self.link.version() >= OPTIONS_IN_PARENTHESES;
        let mut options = Vec::new();
        options.extend(two_phase.then_some("TWO_PHASE"));
        options.extend(failover.then_some("FAILOVER"));
        options.push(match (snapshot, modern) {
            (SlotSnapshot::Nothing, true) => "SNAPSHOT 'nothing'",
            (SlotSnapshot::Nothing, false) => "NOEXPORT_SNAPSHOT",
            (SlotSnapshot::Use, true) => "SNAPSHOT 'use'",
            (SlotSnapshot::Use, false) => "USE_SNAPSHOT",
        });
        let options = if modern { format!("({})", options.join(", ")) } else { options.join(" ") };
        let command =
            format!("CREATE_REPLICATION_SLOT {} LOGICAL pgoutput {options}", quoted(name));
        let failed = format!("could not create replication slot \"{name}\"");
        let rows = self.run(s, &command)?.rows(states::PROTOCOL_VIOLATION, &failed)?;
        let fields = rows.first().map_or(0, Vec::len);
        if rows.len() != 1 || fields != 4 {
            let text = "invalid response from primary server";
            return Err(SqlError::new(states::PROTOCOL_VIOLATION, text).detail(format!(
                "Could not create replication slot \"{name}\": got {} rows and {fields} fields, expected 1 rows and 4 fields.",
                rows.len()
            )));
        }
        parse_lsn(rows[0][1].as_deref().unwrap_or_default())
    }

    /// Changes a slot: `walrcv_alter_slot`.
    pub fn alter_slot(
        &mut self,
        s: &mut Session,
        name: &str,
        failover: Option<bool>,
        two_phase: Option<bool>,
    ) -> SqlResult<()> {
        let mut options = Vec::new();
        options.extend(failover.map(|on| format!("FAILOVER {on}")));
        options.extend(two_phase.map(|on| format!("TWO_PHASE {on}")));
        let command =
            format!("ALTER_REPLICATION_SLOT {} ( {} );", quoted(name), options.join(", "));
        let failed = |why: String| {
            let text = format!("could not alter replication slot \"{name}\": {why}");
            Err(SqlError::new(states::PROTOCOL_VIOLATION, text))
        };
        match self.run(s, &command)? {
            Gave::Done => Ok(()),
            Gave::Failed(_, why) => failed(why),
            _ => failed(String::new()),
        }
    }

    /// Drops a slot. With `missing_ok` it is no error that it is not there: `ReplicationSlotDropAtPubNode`.
    pub fn drop_slot(&mut self, s: &mut Session, name: &str, missing_ok: bool) -> SqlResult<()> {
        let failed = format!("could not drop replication slot \"{name}\" on publisher: ");
        let failed = match self.run(s, &format!("DROP_REPLICATION_SLOT {} WAIT", quoted(name)))? {
            Gave::Done => {
                let text = format!("dropped replication slot \"{name}\" on publisher");
                s.notice(SqlError::notice(text));
                return Ok(());
            }
            Gave::Failed(Some(states::UNDEFINED_OBJECT), why) if missing_ok => {
                let text = failed + &why;
                s.notice(SqlError::message(Severity::Log, states::SUCCESSFUL_COMPLETION, text));
                return Ok(());
            }
            Gave::Failed(_, why) => failed + &why,
            _ => failed,
        };
        Err(SqlError::new(states::CONNECTION_FAILURE, failed))
    }

    /// Warns of the publications that are not there: `check_publications`.
    pub fn check_publications(&mut self, s: &mut Session, names: &[String]) -> SqlResult<()> {
        let query = format!(
            "SELECT t.pubname FROM\n pg_catalog.pg_publication t WHERE\n t.pubname IN ({})",
            literals(names)
        );
        let failed = "could not receive list of publications from the publisher";
        let rows = self.run(s, &query)?.rows(states::INTERNAL_ERROR, failed)?;
        let mut missing = names.to_vec();
        missing.retain(|name| !rows.iter().any(|row| row[0].as_ref() == Some(name)));
        if missing.is_empty() {
            return Ok(());
        }
        let what = if missing.len() == 1 {
            format!("publication {} does not exist", shown(&missing))
        } else {
            format!("publications {} do not exist", shown(&missing))
        };
        let (level, code) = (Severity::Warning, states::UNDEFINED_OBJECT);
        s.notice(SqlError::message(level, code, format!("{what} on the publisher")));
        Ok(())
    }

    /// Fails unless the other server has the sequences of a publication.
    pub fn needs_sequences(&self) -> SqlResult<()> {
        if self.link.version() >= SEQUENCES {
            return Ok(());
        }
        Err(not_now(format!("cannot synchronize sequences {OLD_PUBLISHER}")))
    }

    /// Warns when what is copied may have come there from another server: `check_publications_origin_tables` and
    /// `check_publications_origin_sequences`. Those in `known` are not copied.
    pub fn check_origins(
        &mut self,
        s: &mut Session,
        wanted: &Origins<'_>,
        sequences: bool,
        known: &[Oid],
    ) -> SqlResult<()> {
        let from_there = wanted.origin.eq_ignore_ascii_case(ORIGIN_NONE);
        if !wanted.copies || !from_there || (sequences && self.link.version() < SEQUENCES) {
            return Ok(());
        }
        let mut query = "SELECT DISTINCT P.pubname AS pubname\nFROM pg_publication P,\n".to_owned();
        query += if sequences {
            "     LATERAL pg_get_publication_sequences(P.pubname) GPS\n     \
             JOIN pg_subscription_rel PS ON (GPS.relid = PS.srrelid),\n     \
             pg_class C JOIN pg_namespace N ON (N.oid = C.relnamespace)\n\
             WHERE C.oid = GPS.relid AND P.pubname IN ("
        } else {
            "     LATERAL pg_get_publication_tables(P.pubname) GPT\n     \
             JOIN pg_subscription_rel PS ON (GPT.relid = PS.srrelid OR     \
             GPT.relid IN (SELECT relid FROM pg_partition_ancestors(PS.srrelid) UNION                   \
             SELECT relid FROM pg_partition_tree(PS.srrelid))),\n     \
             pg_class C JOIN pg_namespace N ON (N.oid = C.relnamespace)\n\
             WHERE C.oid = GPT.relid AND P.pubname IN ("
        };
        query += &literals(wanted.publications);
        query += ")\n";
        for relation in known {
            let Some(name) = get_rel_name(s, *relation)? else { continue };
            let schema = get_rel_namespace(s, *relation)?;
            let Some(schema) = get_namespace_name(s, schema)? else { continue };
            query += &format!(
                "AND NOT (N.nspname = {} AND C.relname = {})\n",
                quote_literal(&schema),
                quote_literal(&name)
            );
        }
        let what = if sequences { "sequences" } else { "tables" };
        let failed = format!("could not receive list of replicated {what} from the publisher");
        let rows = self.run(s, &query)?.rows(states::CONNECTION_FAILURE, &failed)?;
        let mut found: Vec<String> = Vec::new();
        for name in rows.into_iter().filter_map(|mut row| row.swap_remove(0)) {
            if !found.contains(&name) {
                found.push(name);
            }
        }
        if !found.is_empty() {
            s.notice(from_others(wanted.subscription, &found, sequences));
        }
        Ok(())
    }

    /// The relations of some publications, with their kind: `fetch_relation_list`.
    pub fn relations(&mut self, s: &mut Session, names: &[String]) -> SqlResult<Vec<Published>> {
        let (version, names) = (self.link.version(), literals(names));
        let has_lists = version >= LISTS_OF_COLUMNS;
        let mut query;
        if version >= SEVERAL_PUBLICATIONS {
            query = format!(
                "SELECT DISTINCT n.nspname, c.relname, c.relkind, gpt.attrs\n   FROM pg_class c\n         \
                 JOIN pg_namespace n ON n.oid = c.relnamespace\n         \
                 JOIN ( SELECT (pg_get_publication_tables(VARIADIC array_agg(pubname::text))).*\n                \
                 FROM pg_publication\n                WHERE pubname IN ( {names} )) AS gpt\n             \
                 ON gpt.relid = c.oid\n"
            );
            if version >= SEQUENCES {
                query += &format!(
                    "UNION ALL\n  SELECT DISTINCT s.schemaname, s.sequencename, '{}'::\"char\" AS relkind, \
                     NULL::int2vector AS attrs\n  FROM pg_catalog.pg_publication_sequences s\n  \
                     WHERE s.pubname IN ( {names} )",
                    char::from(RELKIND_SEQUENCE)
                );
            }
        } else {
            let lists = if has_lists { ", t.attnames\n" } else { "" };
            query = format!(
                "SELECT DISTINCT t.schemaname, t.tablename, 'r'::\"char\" AS relkind \n{lists}\
                 FROM pg_catalog.pg_publication_tables t\n WHERE t.pubname IN ( {names} )"
            );
        }
        let failed = "could not receive list of replicated tables from the publisher";
        let rows = self.run(s, &query)?.rows(states::CONNECTION_FAILURE, failed)?;
        let mut out: Vec<Published> = Vec::with_capacity(rows.len());
        for row in rows {
            let [Some(schema), Some(name), Some(kind), ..] = &row[..] else {
                return Err(SqlError::new(states::PROTOCOL_VIOLATION, "invalid query response"));
            };
            let kind = kind.bytes().next().unwrap_or_default();
            let twice = out.iter().any(|o| o.schema == *schema && o.name == *name);
            if kind != RELKIND_SEQUENCE && has_lists && twice {
                return Err(SqlError::unsupported(format!(
                    "cannot use different column lists for table \"{schema}.{name}\" in different publications"
                )));
            }
            out.push(Published { schema: schema.clone(), name: name.clone(), kind });
        }
        Ok(out)
    }
}

/// A relation of a publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Published {
    pub schema: String,
    pub name: String,
    pub kind: u8,
}

/// What a subscription is about to copy.
pub(crate) struct Origins<'a> {
    pub subscription: &'a str,
    pub publications: &'a [String],
    pub origin: &'a str,
    pub copies: bool,
}

fn from_others(subscription: &str, publications: &[String], sequences: bool) -> SqlError {
    let text = if sequences {
        "requested origin = NONE but might synchronize sequence values that had a different origin"
    } else {
        "requested copy_data with origin = NONE but might copy data that had a different origin"
    };
    let names = shown(publications);
    let one = publications.len() == 1;
    let (which, contain) = if one {
        (format!("a publication ({names})"), "contains")
    } else {
        (format!("publications ({names})"), "contain")
    };
    let (what, hint) = if sequences {
        (
            "sequences that are synchronized from other subscriptions",
            "Verify that the initial values copied from the publisher sequences did not come from other origins.",
        )
    } else {
        (
            "tables that are written to by other subscriptions",
            "Verify that initial data copied from the publisher tables did not come from other origins.",
        )
    };
    let text = format!("subscription \"{subscription}\" {text}");
    let code = states::OBJECT_NOT_IN_PREREQUISITE_STATE;
    SqlError::message(Severity::Warning, code, text)
        .detail(format!("The subscription subscribes to {which} that {contain} {what}."))
        .hint(hint)
}

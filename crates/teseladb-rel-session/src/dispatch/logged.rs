//! Translated from `check_log_statement`, `check_log_duration` and `errdetail_execute` and from
//! `GetCommandLogLevel` of tcop/utility.c of the reference (see NOTICE): the statements that go to the log of the node.

use teseladb_rel_core::{Env, Session, Severity, SqlError, states};
use teseladb_rel_ddl::define;
use teseladb_rel_nodes::pipeline::Params;
use teseladb_rel_nodes::{CmdType, Node, RawStmt};
use teseladb_sqlwire::rel::frame::Message;
use teseladb_sqlwire::rel::message::Body;
use teseladb_sqlwire::rel::tag as message;

use super::params;
use crate::portal::{self, Portal};
use crate::{channel, prepare};

/// What `log_statement` asks for: each one has those before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Level {
    #[default]
    None,
    Ddl,
    Mod,
    All,
}

/// What the variables ask for, worked out again when one of them changes.
#[derive(Clone, Copy, Debug, Default)]
struct Wanted {
    version: u64,
    level: Level,
    duration: bool,
    /// In milliseconds; -1 for none.
    longest: i64,
    longest_sampled: i64,
    rate: f64,
    transaction_rate: f64,
}

/// The slot of what goes to the log.
#[derive(Clone, Copy, Debug, Default)]
struct Logging {
    wanted: Option<Wanted>,
    /// Whether all the statements of the transaction go.
    samples: bool,
}

fn wanted(s: &mut Session) -> Wanted {
    let version = s.guc.version();
    if let Some(known) = s.slot::<Logging>().wanted.filter(|w| w.version == version) {
        return known;
    }
    let guc = &s.guc;
    let level = match guc.get("log_statement") {
        Some("ddl") => Level::Ddl,
        Some("mod") => Level::Mod,
        Some("all") => Level::All,
        _ => Level::None,
    };
    let wanted = Wanted {
        version,
        level,
        duration: guc.on("log_duration", false),
        longest: guc.int("log_min_duration_statement", -1),
        longest_sampled: guc.int("log_min_duration_sample", -1),
        rate: guc.real("log_statement_sample_rate", 1.0),
        transaction_rate: guc.real("log_transaction_sample_rate", 0.0),
    };
    s.slot::<Logging>().wanted = Some(wanted);
    wanted
}

/// Whether one of so many falls in a rate.
fn falls_in(s: &mut Session, rate: f64) -> bool {
    const WHOLE: f64 = u64::MAX as f64;
    rate >= 1.0
        || rate > 0.0 && channel::of(s).is_ok_and(|c| c.port().random() as f64 / WHOLE <= rate)
}

/// A transaction starts: whether all its statements go to the log.
pub(super) fn begin(s: &mut Session) {
    let rate = wanted(s).transaction_rate;
    let samples = falls_in(s, rate);
    s.slot::<Logging>().samples = samples;
}

/// The level of a command. Those that change what is defined are the ones that no other level names.
fn level(s: &mut Session, node: &Node) -> Level {
    match node {
        Node::RawStmt(n) => n.stmt.as_ref().map_or(Level::All, |stmt| level(s, stmt)),
        Node::InsertStmt(_)
        | Node::DeleteStmt(_)
        | Node::UpdateStmt(_)
        | Node::MergeStmt(_)
        | Node::TruncateStmt(_) => Level::Mod,
        Node::CopyStmt(n) if n.is_from => Level::Mod,
        Node::SelectStmt(n) if n.into_clause.is_some() => Level::Ddl,
        Node::PrepareStmt(n) => n.query.as_ref().map_or(Level::All, |query| level(s, query)),
        Node::ExecuteStmt(n) => {
            let found = prepare::find(s, n.name.as_deref().unwrap_or_default());
            let raw = found.as_ref().and_then(|p| p.source.raw.as_ref()?.stmt.as_ref());
            raw.map_or(Level::All, |stmt| level(s, stmt))
        }
        Node::ExplainStmt(n) => {
            let mut runs = false;
            for option in &n.options {
                if let Node::DefElem(option) = option
                    && option.defname.as_deref() == Some("analyze")
                {
                    // One that is wrong is an error of the statement, which tells of it.
                    runs = define::boolean(s, option).unwrap_or(false);
                }
            }
            match &n.query {
                Some(query) if runs => level(s, query),
                _ => Level::All,
            }
        }
        Node::Query(n) => of_command(s, n.command_type, n.utility_stmt.as_ref()),
        Node::SelectStmt(_)
        | Node::CopyStmt(_)
        | Node::PLAssignStmt(_)
        | Node::TransactionStmt(_)
        | Node::DeclareCursorStmt(_)
        | Node::ClosePortalStmt(_)
        | Node::FetchStmt(_)
        | Node::DeallocateStmt(_)
        | Node::DoStmt(_)
        | Node::NotifyStmt(_)
        | Node::ListenStmt(_)
        | Node::UnlistenStmt(_)
        | Node::LoadStmt(_)
        | Node::CallStmt(_)
        | Node::VacuumStmt(_)
        | Node::VariableSetStmt(_)
        | Node::VariableShowStmt(_)
        | Node::DiscardStmt(_)
        | Node::LockStmt(_)
        | Node::ConstraintsSetStmt(_)
        | Node::CheckPointStmt(_)
        | Node::ReindexStmt(_)
        | Node::WaitStmt(_) => Level::All,
        _ => Level::Ddl,
    }
}

fn of_command(s: &mut Session, command: CmdType, utility: Option<&Node>) -> Level {
    match (command, utility) {
        (CmdType::CmdUpdate | CmdType::CmdInsert | CmdType::CmdDelete | CmdType::CmdMerge, _) => {
            Level::Mod
        }
        (CmdType::CmdUtility, Some(utility)) => level(s, utility),
        _ => Level::All,
    }
}

/// Whether some statements go to the log before they run.
fn goes<T>(s: &mut Session, all: &[T], level: impl Fn(&mut Session, &T) -> Level) -> bool {
    match wanted(s).level {
        Level::None => false,
        Level::All => true,
        some => all.iter().any(|one| level(s, one) <= some),
    }
}

fn say(s: &mut Session, text: String, detail: Option<String>) {
    let said = SqlError::message(Severity::Log, states::SUCCESSFUL_COMPLETION, text);
    s.notice(match detail {
        Some(detail) => said.detail(detail),
        None => said,
    });
}

/// How long a message took, for the log.
enum Took {
    /// Nobody asked.
    Unsaid,
    /// Only the time.
    Time(String),
    /// The time with what ran.
    Whole(String),
}

fn took(s: &mut Session, was_logged: bool) -> Took {
    let w = wanted(s);
    let samples = s.slot::<Logging>().samples;
    if !(w.duration || w.longest >= 0 || w.longest_sampled >= 0 || samples) {
        return Took::Unsaid;
    }
    let Ok(channel) = channel::of(s) else { return Took::Unsaid };
    let micros = channel.port().now().saturating_sub(channel.statement_start()).max(0);
    let passes = |limit: i64| limit >= 0 && micros / 1000 >= limit;
    let whole = passes(w.longest) || samples || passes(w.longest_sampled) && falls_in(s, w.rate);
    if !whole && !w.duration {
        return Took::Unsaid;
    }
    let time = format!("{}.{:03}", micros / 1000, micros % 1000);
    if whole && !was_logged { Took::Whole(time) } else { Took::Time(time) }
}

/// A message ended: tells how long it took and, unless it is in the log already, what it ran.
pub(super) fn ended(
    s: &mut Session,
    was_logged: bool,
    what: impl FnOnce(&mut Session) -> (String, Option<String>),
) {
    match took(s, was_logged) {
        Took::Unsaid => {}
        Took::Time(time) => say(s, format!("duration: {time} ms"), None),
        Took::Whole(time) => {
            let (what, detail) = what(s);
            say(s, format!("duration: {time} ms  {what}"), detail);
        }
    }
}

/// The text of a simple query, before it runs; whether it went to the log.
pub(super) fn query(s: &mut Session, text: &str, statements: &[RawStmt]) -> bool {
    let of = |s: &mut Session, raw: &RawStmt| {
        raw.stmt.as_ref().map_or(Level::All, |stmt| level(s, stmt))
    };
    if !goes(s, statements, of) {
        return false;
    }
    let detail = prepared_by(s, statements);
    say(s, format!("statement: {text}"), detail);
    true
}

/// The text of a simple query that ended.
pub(super) fn query_ended(s: &mut Session, was_logged: bool, text: &str, statements: &[RawStmt]) {
    ended(s, was_logged, |s| (format!("statement: {text}"), prepared_by(s, statements)));
}

/// What the first `EXECUTE` of some statements runs.
fn prepared_by(s: &mut Session, statements: &[RawStmt]) -> Option<String> {
    let name = statements.iter().find_map(|raw| match &raw.stmt {
        Some(Node::ExecuteStmt(n)) => Some(n.name.clone().unwrap_or_default()),
        _ => None,
    });
    let found = prepare::find(s, &name?)?;
    Some(format!("prepare: {}", found.source.text))
}

/// The parameters of a portal, for the log.
fn parameters(s: &mut Session, values: &Params) -> Option<String> {
    let limit = s.guc.int("log_parameter_max_length", -1);
    params::shown(s, values, limit).map(|text| format!("Parameters: {text}"))
}

/// The name of a statement, and what it has when it has none.
fn name_of(name: Option<&str>) -> &str {
    name.filter(|name| !name.is_empty()).unwrap_or("<unnamed>")
}

/// A `Parse` ended.
pub(super) fn parse_ended(s: &mut Session, name: &str, text: &str) {
    ended(s, false, |_| (format!("parse {}: {text}", name_of(Some(name))), None));
}

/// What a message does with a portal, for the log.
fn on_portal(what: &str, name: &str, portal: &Portal) -> String {
    let (statement, text) = (name_of(portal.prepared.as_deref()), &portal.text);
    let bar = if name.is_empty() { "" } else { "/" };
    format!("{what} {statement}{bar}{name}: {text}")
}

/// A `Bind` ended.
pub(super) fn bind_ended(s: &mut Session, name: &str, portal: &Portal) {
    ended(s, false, |s| (on_portal("bind", name, portal), parameters(s, &portal.params)));
}

fn execute(is_fetch: bool) -> &'static str {
    if is_fetch { "execute fetch from" } else { "execute" }
}

/// An `Execute`, before it runs; whether it went to the log.
pub(super) fn portal(s: &mut Session, name: &str, portal: &Portal, is_fetch: bool) -> bool {
    let of = |s: &mut Session, plan: &std::rc::Rc<teseladb_rel_nodes::PlannedStmt>| {
        of_command(s, plan.command_type, plan.utility_stmt.as_ref())
    };
    if !goes(s, &portal.statements, of) {
        return false;
    }
    let detail = parameters(s, &portal.params);
    say(s, on_portal(execute(is_fetch), name, portal), detail);
    true
}

/// An `Execute` ended. Its parameters are gone if its transaction ended with it.
pub(super) fn portal_ended(
    s: &mut Session,
    was_logged: bool,
    name: &str,
    portal: &Portal,
    (is_fetch, committed): (bool, bool),
) {
    ended(s, was_logged, |s| {
        let detail = if committed { None } else { parameters(s, &portal.params) };
        (on_portal(execute(is_fetch), name, portal), detail)
    });
}

/// A call of a function by its message, before it runs; whether it went to the log.
pub(super) fn call(s: &mut Session, what: &str) -> bool {
    let goes = wanted(s).level == Level::All;
    if goes {
        say(s, what.to_owned(), None);
    }
    goes
}

/// The text of the statement of a message, for whoever tells of it from outside: `debug_query_string`.
fn statement_of(s: &mut Session, m: &Message) -> Option<String> {
    let mut body = Body::new(&m.body);
    let mut next = || body.string().ok().map(|text| String::from_utf8_lossy(text).into_owned());
    let first = next()?;
    match m.tag {
        message::QUERY => Some(first),
        message::PARSE => next(),
        message::BIND => {
            let name = next()?;
            let source = match prepare::find(s, &name) {
                Some(prepared) => prepared.source.clone(),
                None => prepare::unnamed(s).filter(|_| name.is_empty())?,
            };
            Some(source.text.to_string())
        }
        message::EXECUTE => Some(portal::get(s, &first)?.text.to_string()),
        _ => None,
    }
}

/// The text of the statement that failed, when the log wants it with the error.
pub(super) fn failed(s: &mut Session, m: &Message, e: &SqlError) -> Option<String> {
    let least = s.guc.get("log_min_error_statement").unwrap_or("error");
    let wants = least != "panic" && e.severity >= crate::guc::severity(least);
    if wants { statement_of(s, m) } else { None }
}

/// The text of the statement of a message for the audit of the node, if it has one and the message runs it or can fail
/// before.
pub(super) fn audited(s: &mut Session, m: &Message) -> Option<String> {
    let is_one =
        matches!(m.tag, message::QUERY | message::PARSE | message::BIND | message::EXECUTE);
    if !is_one || !channel::of(s).is_ok_and(|c| c.port().audits()) {
        return None;
    }
    if m.tag == message::EXECUTE {
        // The rows that a client asks for later are of the same statement.
        let name = Body::new(&m.body).string().ok().map(String::from_utf8_lossy)?;
        portal::get(s, &name).filter(|portal| portal.is_at_start())?;
    }
    statement_of(s, m)
}

/// Whether a message that went well ran its statement.
pub(super) fn runs(tag: u8) -> bool {
    matches!(tag, message::QUERY | message::EXECUTE)
}

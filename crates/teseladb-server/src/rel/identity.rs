//! Who sends a request that runs statements (036 FR-002, FR-013): the role that its password, its certificate or its token
//! says, if the rules of the port of SQL take that credential from where it comes.

use teseladb_auth::bearer::{self, Bearer};
use teseladb_http::http1::Request;
use teseladb_io::engine::wait;
use teseladb_json::Value;
use teseladb_rel_core::{Severity, SqlError, states};
use teseladb_rel_session::ask;
use teseladb_rest::api::header;
use teseladb_rest::cursors;
use teseladb_rest::error::CommandError;
use teseladb_rest::sql::DEFAULT_DATABASE;
use teseladb_sqlwire::rel::auth::Given;

use teseladb::engine::core::coroutine::make_coroutine;

use super::conn::Conn;
use super::outside;
use super::requests::{Who, asker, at, database_of, error};
use super::side::here;
use super::site::NodeSite;
use crate::basic_auth::basic_credentials;
use crate::sql_thread;

/// Who a request comes from.
#[derive(Debug)]
pub enum Sender {
    /// A role that the rules let in, and the method of its credential.
    Role(Box<Who>, &'static str),
    /// Somebody else: the role it says it is, if it says one, and the method.
    Refused(Option<String>, &'static str),
    /// Nobody: there is no credential.
    Nobody,
    /// Only the node of its cursor knows: this one does not know the database of the cursor, and the rules may differ from
    /// one to another.
    Elsewhere,
}

/// What a request has to do with statements.
#[derive(Debug, Default, PartialEq, Eq)]
struct Asked {
    /// The database of its statement, if it says one.
    database: Option<String>,
    /// The node of its cursor, if it goes on with a statement.
    node: Option<u64>,
}

/// The `sql` tool in a call of MCP: its database.
fn of_tool(call: &Value) -> Option<Option<String>> {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
    let params = call.get("params")?;
    let is_sql = text(call.get("method"))? == "tools/call" && text(params.get("name"))? == "sql";
    is_sql.then(|| text(params.get("arguments").and_then(|a| a.get("database"))))
}

impl Asked {
    fn of(request: &Request) -> Asked {
        let path = request.target.split('?').next().unwrap_or_default();
        if path == crate::http_service::MCP {
            let body = teseladb_json::parse(&request.body).unwrap_or(Value::Null);
            let calls = match &body {
                Value::Array(calls) => calls.as_slice(),
                one => std::slice::from_ref(one),
            };
            return Asked { database: calls.iter().find_map(of_tool).flatten(), node: None };
        }
        let path = path.strip_prefix(teseladb_rest::routes::BASE).unwrap_or_default();
        if let Some(id) = path.strip_prefix("/cursors/") {
            let Ok((node, id)) = cursors::parse_id(id) else { return Asked::default() };
            return Asked { database: database_of(id), node: Some(node) };
        }
        if path != "/sql" {
            return Asked::default();
        }
        // The rule of the database where the statement runs is looked at again when its session starts, whatever is read
        // here.
        let body = std::str::from_utf8(&request.body).ok();
        let body = body.and_then(|text| teseladb_bson::extjson::parse(text).ok());
        let database = body.map(|body| match body.get("database") {
            Some(teseladb_bson::Value::String(name)) => name.clone(),
            _ => DEFAULT_DATABASE.to_owned(),
        });
        Asked { database, node: None }
    }
}

/// The credential of a request: the role that it names, if it is one that names it, and what it gives. `Err` for one that is
/// not a password, a certificate or a token.
fn credential(request: &Request, who: &Who) -> Option<Result<(Option<String>, Given), ()>> {
    if let Some(given) = basic_credentials(request) {
        let given = given.map(|(role, password)| (Some(role), Given::Password(password)));
        return Some(given.map_err(drop));
    }
    if let Some(value) = header(request, "Authorization") {
        return Some(match bearer::parse(value) {
            Ok(Bearer::Jwt(token)) => Ok((None, Given::Token(token.to_owned()))),
            _ => Err(()),
        });
    }
    let names = who.certificate.as_ref()?;
    Some(names.common.clone().map(|role| (Some(role), Given::Certificate)).ok_or(()))
}

/// Who sends a request to node `here` that comes from where `who` says. A token has to be for `resource` or, without one, for
/// the port of SQL.
///
/// # Errors
///
/// The node takes no session now.
pub fn sender(
    request: &Request,
    who: Who,
    resource: Option<&str>,
    here: u64,
) -> Result<Sender, CommandError> {
    let (role, given) = match credential(request, &who) {
        None => return Ok(Sender::Nobody),
        Some(Err(())) => return Ok(Sender::Refused(None, "unknown")),
        Some(Ok(given)) => given,
    };
    let asked = Asked::of(request);
    let method = match given {
        Given::Password(_) => "password",
        Given::Certificate => "cert",
        Given::Token(_) => "oauth",
    };
    match proves(who, role.clone(), given, asked.database, resource.map(str::to_owned))? {
        Some(who) => Ok(Sender::Role(Box::new(who), method)),
        None if asked.node.is_some_and(|node| node != here) => Ok(Sender::Elsewhere),
        None => Ok(Sender::Refused(role, method)),
    }
}

/// The same with its role and its proof, if the rules of the node let it in with its credential. Nobody comes in in a node
/// without a port of SQL.
fn proves(
    who: Who,
    role: Option<String>,
    given: Given,
    database: Option<String>,
    resource: Option<String>,
) -> Result<Option<Who>, CommandError> {
    if here().is_none() {
        return Ok(None);
    }
    let shard = wait::this_shard().unwrap_or_default();
    at(shard, move |side| {
        make_coroutine(async move {
            if let Some(e) = side.node.refusal() {
                return Ok(Err(error(&e)));
            }
            let run = move || {
                let (_, mut s) = side.session()?;
                let site = NodeSite { conn: Conn::asker(&side), side, resource };
                let refused = |why: SqlError| {
                    outside::log(&SqlError { severity: Severity::Log, ..why });
                    Ok(None)
                };
                let role = match (role, &given) {
                    (Some(role), _) => role,
                    (None, Given::Token(token)) => match site.named(token) {
                        Ok(name) => name,
                        Err(why) => {
                            let code = states::INVALID_AUTHORIZATION_SPECIFICATION;
                            let why = format!("OAuth bearer authentication failed: {why}");
                            return refused(SqlError::new(code, why));
                        }
                    },
                    (None, _) => return Ok(None),
                };
                let asks = asker(&who, &role, database.unwrap_or_default());
                match ask::proves(&mut s, &site, &asks, &given, DEFAULT_DATABASE)? {
                    Ok(proof) => Ok(Some(Who { role: Some(role), proof: Some(proof), ..who })),
                    Err(why) => refused(why),
                }
            };
            let proved = sql_thread::run(crate::sql_group::known(), run).await?;
            Ok(proved.map_err(|e: SqlError| {
                outside::log(&e);
                error(&e)
            }))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(target: &str, body: &str) -> Asked {
        Asked::of(&Request::new("POST", target).body(body.as_bytes().to_vec()))
    }

    fn of(database: Option<&str>) -> Asked {
        Asked { database: database.map(str::to_owned), node: None }
    }

    #[test]
    fn a_statement_says_its_database_or_has_the_first_one() {
        assert_eq!(asked("/v1/sql?x=1", r#"{"sql":"s","database":"app"}"#), of(Some("app")));
        assert_eq!(asked("/v1/sql", r#"{"sql":"s"}"#), of(Some(DEFAULT_DATABASE)));
        assert_eq!(asked("/v1/sql", "no json"), of(None));
        assert_eq!(asked("/v1/sqls", "{}"), of(None));
        assert_eq!(asked("/v1/openapi.json", ""), of(None));
        assert_eq!(asked("/v1/cursors/1.x", ""), of(None));
    }

    #[test]
    fn the_tool_of_statements_says_the_database_of_a_call() {
        let call = |name: &str, database: &str| {
            format!(
                r#"{{"method":"tools/call","params":{{"name":"{name}","arguments":{{"database":"{database}"}}}}}}"#
            )
        };
        assert_eq!(asked("/mcp", &call("sql", "app")), of(Some("app")));
        assert_eq!(asked("/mcp", &call("other", "app")), of(None));
        let all = format!("[{},{},{}]", call("other", "a"), call("sql", "b"), call("sql", "c"));
        assert_eq!(asked("/mcp", &all), of(Some("b")));
        assert_eq!(asked("/mcp", r#"{"method":"tools/list"}"#), of(None));
        assert_eq!(asked("/mcp", ""), of(None));
    }
}

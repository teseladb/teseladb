//! What the node says to a connection that starts (036 FR-002, FR-011): its rules, the directories and issuers they name,
//! and how many connections there are.

use std::net::IpAddr;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use crate::ldap_client::LdapLogin;
use teseladb_auth::oidc::Token;
use teseladb_rel_core::{Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::explain::MemoryUse;
use teseladb_rel_session::node::{Answer, Ask, Peers};
use teseladb_rel_session::start::{Of, Site};
use teseladb_rel_session::stat::server::Facts;
use teseladb_sqlwire::rel::hba::Rule;

use super::conn::Conn;
use super::peers::NodePeers;
use super::side::Side;
use super::{network, outside};
use crate::cli::Password;
use crate::ldap_client::{LdapOpts, LdapServer};
use crate::log::json_string;
use crate::sql_thread;

/// The memory of the core: a session runs in one, and the plans are made without giving it to others. It is counted by pages, so
/// what is in use and what was taken are the same.
pub(super) fn memory_use(_: &mut Session) -> SqlResult<MemoryUse> {
    let bytes = teseladb::engine::core::memory::stats().allocated_memory() as u64;
    Ok(MemoryUse { used: bytes, allocated: bytes })
}

/// The node, for a connection.
pub(super) struct NodeSite {
    pub(super) side: Rc<Side>,
    pub(super) conn: Rc<Conn>,
    /// What a token has to be for, when it is not for the port of SQL.
    pub(super) resource: Option<String>,
}

/// What the node says of itself to the functions of SQL.
pub(super) struct NodeFacts(pub(super) Rc<Side>);

impl Facts for NodeFacts {
    fn started(&self) -> i64 {
        self.0.node.started_at
    }

    fn loaded(&self) -> i64 {
        self.0.node.loaded_at.load(Ordering::Acquire)
    }

    fn rules(&self) -> SqlResult<(String, String)> {
        self.0.node.access.written().map_err(|(name, e)| {
            let code = match e.kind() {
                std::io::ErrorKind::NotFound => states::UNDEFINED_FILE,
                std::io::ErrorKind::PermissionDenied => states::INSUFFICIENT_PRIVILEGE,
                _ => states::IO_ERROR,
            };
            SqlError::new(code, format!("could not open file \"{name}\": {e}"))
        })
    }
}

/// Tells the log why somebody does not come in; the client only learns that.
fn tell(message: impl Into<String>) {
    outside::log(&SqlError::message(Severity::Log, states::SUCCESSFUL_COMPLETION, message));
}

/// A directory of a rule: how to reach it, and the name to log in with.
#[derive(Debug)]
struct Directory {
    opts: LdapOpts,
    /// Whether the password is that of the entry the search finds. Without a search the name is the whole one.
    name: String,
}

/// The parts of `ldapurl`: the scheme, the hosts, the base, the attribute, the scope and the filter.
fn url_parts(url: &str) -> Option<[String; 6]> {
    let (scheme, rest) = url.split_once("://")?;
    let (host, rest) = rest.split_once('/').unwrap_or((rest, ""));
    let mut parts = rest.split('?');
    let mut next = || decode(parts.next().unwrap_or_default());
    let (base, attributes, scope, filter) = (next()?, next()?, next()?, next()?);
    let attribute = attributes.split(',').next().unwrap_or_default().to_owned();
    Some([scheme.to_ascii_lowercase(), decode(host)?, base, attribute, scope, filter])
}

/// A text without its `%xx`.
fn decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let digit = |b: Option<u8>| char::from(b?).to_digit(16);
        let (high, low) = (digit(bytes.next())?, digit(bytes.next())?);
        out.push(u8::try_from(high * 16 + low).ok()?);
    }
    String::from_utf8(out).ok()
}

/// A part of a search, whose separators are written `%xx`.
fn encoded(text: &str) -> String {
    text.replace('%', "%25").replace('?', "%3F")
}

/// What the options of a rule say of a directory, for a user.
fn directory(rule: &Rule, user: &str) -> Result<Directory, String> {
    let option = |name: &str| rule.option(name).filter(|v| !v.is_empty()).map(str::to_owned);
    if rule.option("ldaptls") == Some("1") {
        return Err("could not start LDAP TLS session: use the scheme ldaps".into());
    }
    let url = match option("ldapurl") {
        Some(url) => Some(url_parts(&url).ok_or("could not parse LDAP URL")?),
        None => None,
    };
    let part = |n: usize| url.as_ref().map(|u| u[n].clone()).filter(|v| !v.is_empty());
    let secure = option("ldapscheme").or_else(|| part(0)).as_deref() == Some("ldaps");
    let port = option("ldapport").map(|p| format!(":{p}")).unwrap_or_default();
    let servers = match (option("ldapserver"), part(1)) {
        (Some(hosts), _) => {
            hosts.split_whitespace().map(|h| format!("{h}{port}")).collect::<Vec<_>>().join(",")
        }
        (None, Some(host)) => host,
        (None, None) => return Err("LDAP server not specified".into()),
    };
    let mut opts = LdapOpts {
        servers: Some(servers),
        transport: Some(if secure { "tls" } else { "none" }.into()),
        ..LdapOpts::default()
    };
    let Some(base) = option("ldapbasedn").or_else(|| part(2)) else {
        let prefix = option("ldapprefix").unwrap_or_default();
        let suffix = option("ldapsuffix").unwrap_or_default();
        return Ok(Directory { opts, name: format!("{prefix}{user}{suffix}") });
    };
    if user.contains(['*', '(', ')', '\\', '/']) {
        return Err("invalid character in user name for LDAP authentication".into());
    }
    if let Some(name) = option("ldapbinddn") {
        opts.query_user = Some(name);
        opts.query_password = Some(Password(option("ldapbindpasswd").unwrap_or_default()));
    }
    let filter = match option("ldapsearchfilter").or_else(|| part(5)) {
        Some(filter) => filter.replace("$username", user),
        None => {
            let attribute = option("ldapsearchattribute").or_else(|| part(3));
            format!("({}={user})", attribute.as_deref().unwrap_or("uid"))
        }
    };
    let scope = if url.is_some() { part(4).unwrap_or_else(|| "base".into()) } else { "sub".into() };
    // No attribute of the entry is asked for (RFC 4511, 4.5.1.8).
    let query = format!("{}?1.1?{scope}?{}", encoded(&base), encoded(&filter));
    let mut mapping = String::from("[{\"match\":\"[\\\\s\\\\S]*\",\"ldapQuery\":");
    json_string(&mut mapping, &query);
    mapping.push_str("}]");
    opts.mapping = Some(mapping);
    Ok(Directory { opts, name: user.to_owned() })
}

impl NodeSite {
    /// The name in a token of an issuer that the node knows.
    pub(super) fn named(&self, jwt: &str) -> Result<String, String> {
        let oidc = self.side.node.oidc.as_ref().ok_or("the node knows no issuer of tokens")?;
        let token = Token::parse(jwt).map_err(|e| e.0)?;
        let provider = oidc.providers.by_issuer(&token.issuer).ok_or("an unknown issuer")?;
        let now = i64::try_from(crate::clock::wall_ms() / 1_000).unwrap_or(i64::MAX);
        let keys = |refresh| {
            sql_thread::wait(oidc.keys_on_shard(&token.issuer, refresh)).map_err(|e| e.message)
        };
        let known = keys(false)?;
        // The issuer may have changed its keys since they were read.
        let known =
            if known.0.iter().any(|(kid, _)| *kid == token.kid) { known } else { keys(true)? };
        let resource = self.resource.as_deref();
        let identity = token.verify_for(&oidc.providers, &known, now, resource).map_err(|e| e.0)?;
        let name = identity.user.user;
        Ok(name.strip_prefix(&format!("{}/", provider.prefix)).unwrap_or(&name).to_owned())
    }

    /// Whether the issuer of a rule gave a token to a user.
    fn takes_token(&self, rule: &Rule, user: &str, jwt: &str) -> Result<bool, String> {
        let token = Token::parse(jwt).map_err(|e| e.0)?;
        let of_rule = rule.option("issuer").unwrap_or_default();
        let of_rule = of_rule.split("/.well-known/").next().unwrap_or_default();
        if token.issuer != of_rule {
            return Err("the token is of another issuer".into());
        }
        let name = self.named(jwt)?;
        if rule.has_map() || name != user {
            let who = format!("provided user name ({user}) and authenticated user name ({name})");
            return Err(format!("{who} do not match"));
        }
        Ok(true)
    }
}

impl Site for NodeSite {
    fn rules(&self) -> Vec<Rule> {
        self.side.node.rules.get().to_vec()
    }

    fn connections(&self, of: Of) -> SqlResult<i64> {
        let peers = NodePeers::of(&self.conn);
        let counts = peers.ask(&Ask::Count(of))?.into_iter();
        Ok(counts.map(|a| if let Answer::Count(n) = a { n } else { 0 }).sum())
    }

    fn count(&self, role: Oid, database: Oid) -> SqlResult<()> {
        self.side.node.sessions().note(self.conn.backend(), |a| {
            (a.user, a.database) = (role, database);
        });
        Ok(())
    }

    fn places(&self) -> i64 {
        let left = self.side.node.max.saturating_sub(self.side.node.open.load(Ordering::Acquire));
        i64::try_from(left).unwrap_or(i64::MAX)
    }

    fn is_at(&self, address: IpAddr, name: &str) -> bool {
        network::is_at(address, name)
    }

    fn interfaces(&self) -> Vec<(IpAddr, u8)> {
        network::interfaces()
    }

    fn check_directory(&self, rule: &Rule, user: &str, password: &str) -> SqlResult<bool> {
        let directory = match directory(rule, user) {
            Ok(directory) => directory,
            Err(why) => {
                tell(why);
                return Ok(false);
            }
        };
        let server = match LdapServer::from_opts(&directory.opts) {
            Ok(Some(server)) => server,
            Ok(None) => return Ok(false),
            Err(e) => {
                tell(format!("could not initialize LDAP: {e}"));
                return Ok(false);
            }
        };
        let hosts = directory.opts.servers.unwrap_or_default();
        let name = directory.name;
        match sql_thread::wait(server.login_on_shard(&name, password.as_bytes())) {
            Ok(LdapLogin::LoggedIn | LdapLogin::Authorized(_)) => Ok(true),
            Ok(LdapLogin::Refused) => {
                tell(format!("LDAP login failed for user \"{name}\" on server \"{hosts}\""));
                Ok(false)
            }
            Err(e) => {
                let what = format!("LDAP login failed for user \"{name}\" on server \"{hosts}\"");
                tell(format!("{what}: {}", e.message));
                Ok(false)
            }
        }
    }

    fn asks_nobody(&self) -> bool {
        self.side.node.access.asks_nobody()
    }

    fn check_token(&self, rule: &Rule, user: &str, token: &str) -> SqlResult<bool> {
        self.takes_token(rule, user, token).or_else(|why| {
            tell(format!("OAuth bearer authentication failed for user \"{user}\": {why}"));
            Ok(false)
        })
    }
}

#[cfg(test)]
mod tests {
    use teseladb_sqlwire::rel::hba::parse;

    use super::*;

    fn read(options: &str, user: &str) -> Result<Directory, String> {
        let rules = parse(&format!("host all all all ldap {options}"), "f").unwrap();
        directory(&rules[0], user)
    }

    #[test]
    fn the_name_goes_between_a_prefix_and_a_suffix() {
        let options = "ldapserver=\"a b\" ldapport=1389 ldapprefix=\"cn=\" ldapsuffix=\",dc=x\"";
        let d = read(options, "ana").unwrap();
        assert_eq!(d.name, "cn=ana,dc=x");
        assert_eq!(d.opts.servers.as_deref(), Some("a:1389,b:1389"));
        assert_eq!((d.opts.transport.as_deref(), d.opts.mapping), (Some("none"), None));
        assert!(LdapServer::from_opts(&read(options, "ana").unwrap().opts).is_ok());
    }

    #[test]
    fn a_search_is_made_with_the_filter_or_the_attribute() {
        let options = "ldapserver=a ldapscheme=ldaps ldapbasedn=\"dc=x\"";
        let d = read(&format!("{options} ldapsearchattribute=mail"), "ana").unwrap();
        assert_eq!((d.name.as_str(), d.opts.transport.as_deref()), ("ana", Some("tls")));
        assert!(d.opts.mapping.unwrap().contains("dc=x?1.1?sub?(mail=ana)"));
        let d =
            read(&format!("{options} ldapsearchfilter=\"(|(uid=$username)(m=$username))\""), "bo");
        assert!(d.unwrap().opts.mapping.unwrap().contains("?(|(uid=bo)(m=bo))"));
        let url = read("ldapurl=\"ldap://h:99/dc=x%20y?sn?one\"", "ana").unwrap();
        assert_eq!(url.opts.servers.as_deref(), Some("h:99"));
        assert!(url.opts.mapping.as_ref().unwrap().contains("dc=x y?1.1?one?(sn=ana)"));
        assert!(LdapServer::from_opts(&url.opts).is_ok(), "{:?}", url.opts);
    }

    #[test]
    fn a_name_cannot_change_the_search() {
        let bad = read("ldapserver=a ldapbasedn=\"dc=x\"", "a*)(b");
        assert_eq!(bad.unwrap_err(), "invalid character in user name for LDAP authentication");
        assert!(read("ldapserver=a ldapbasedn=\"dc=x\" ldaptls=1", "ana").is_err());
    }

    #[test]
    fn a_text_loses_what_an_address_escapes() {
        assert_eq!(decode("a%20b%3F").as_deref(), Some("a b?"));
        assert_eq!((decode("%2"), decode("%zz"), decode("%ff")), (None, None, None));
    }
}

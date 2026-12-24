//! Translated from the options of fe-connect.c of the client library of the reference (see the NOTICE of
//! teseladb-rel-session): what a connection is asked for, checked before anything is sent.

use std::time::Duration;

use teseladb_rel_core::remote::OPTIONS;

use super::super::{PROTOCOL_3_0, PROTOCOL_3_2};
use super::channel::Files;
use super::scram::KEY;

/// The port of a server that does not say another.
pub const DEFAULT_PORT: &str = "5432";

/// How much a client asks of the encryption.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SslMode {
    /// None.
    Disable,
    /// Without it, and with it if the server wants it.
    Allow,
    /// With it, and without it if the server has none.
    Prefer,
    /// With it, from whoever it is.
    Require,
    /// With a certificate of an authority that is trusted.
    VerifyCa,
    /// And with the name of the host in it.
    VerifyFull,
}

/// Whether the proof of the password is bound to the channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binding {
    /// No.
    Disable,
    /// If it can be.
    Prefer,
    /// Always.
    Require,
}

/// The servers a client takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    /// Any.
    Any,
    /// One whose sessions write.
    ReadWrite,
    /// One whose sessions do not.
    ReadOnly,
    /// One that is not following another.
    Primary,
    /// One that is.
    Standby,
    /// One that is, or any if there is none.
    PreferStandby,
}

/// A way to prove who one is, as `require_auth` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
    Nothing,
    Password,
    Md5,
    Gss,
    Sspi,
    Scram,
    OAuth,
}

const WAYS: [(&str, Way); 7] = [
    ("none", Way::Nothing),
    ("password", Way::Password),
    ("md5", Way::Md5),
    ("gss", Way::Gss),
    ("sspi", Way::Sspi),
    ("scram-sha-256", Way::Scram),
    ("oauth", Way::OAuth),
];

/// The ways that are allowed.
#[derive(Clone, Debug)]
pub(super) struct Ways {
    /// The option as it was given.
    pub(super) text: String,
    allowed: Vec<Way>,
}

impl Ways {
    pub(super) fn has(&self, way: Way) -> bool {
        self.allowed.contains(&way)
    }

    fn parse(text: &str) -> Result<Ways, String> {
        let mut allowed = Vec::new();
        let mut negated = None;
        for part in text.split(',') {
            let (method, no) = part.strip_prefix('!').map_or((part, false), |m| (m, true));
            match negated {
                None if no => allowed = WAYS.iter().map(|(_, way)| *way).collect(),
                Some(false) if no => {
                    return Err(format!(
                        "negative require_auth method \"{part}\" cannot be mixed with non-negative methods"
                    ));
                }
                Some(true) if !no => {
                    return Err(format!(
                        "require_auth method \"{method}\" cannot be mixed with negative methods"
                    ));
                }
                _ => {}
            }
            negated = Some(no);
            let way = WAYS.iter().find(|(name, _)| *name == method);
            let (_, way) = way.ok_or_else(|| invalid("require_auth", method))?;
            if allowed.contains(way) != no {
                return Err(format!("require_auth method \"{part}\" is specified more than once"));
            }
            if no {
                allowed.retain(|w| w != way);
            } else {
                allowed.push(*way);
            }
        }
        Ok(Ways { text: text.to_owned(), allowed })
    }
}

/// Where a server may be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// Its name, or the directory of its socket.
    pub host: String,
    /// Its address, when it was given.
    pub address: Option<String>,
    /// Its port, as it was given.
    pub port: String,
}

impl Place {
    /// What to connect to.
    pub fn target(&self) -> &str {
        self.address.as_deref().unwrap_or(&self.host)
    }

    /// Whether it is a socket of this machine.
    pub fn is_local(&self) -> bool {
        self.address.is_none() && self.host.starts_with(['/', '@'])
    }

    /// The number of the port.
    pub fn number(&self) -> Result<u16, String> {
        let number = integer(&self.port, "port")?;
        u16::try_from(number)
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("invalid port number: \"{}\"", self.port))
    }

    /// What goes before the reason a connection to it was not opened.
    pub fn failed(&self, address: Option<&str>) -> String {
        let port = &self.port;
        if self.is_local() {
            return format!(
                "connection to server on socket \"{}/.s.PGSQL.{port}\" failed: ",
                self.host
            );
        }
        match address {
            Some(address) if self.address.is_none() && address != self.host => {
                format!(
                    "connection to server at \"{}\" ({address}), port {port} failed: ",
                    self.host
                )
            }
            _ => format!("connection to server at \"{}\", port {port} failed: ", self.target()),
        }
    }
}

/// How a connection where nothing comes is probed. A 0 is what the system does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keepalive {
    /// Whether it is.
    pub on: bool,
    /// The seconds before the first probe.
    pub idle: i32,
    /// The seconds between two.
    pub interval: i32,
    /// How many can be lost.
    pub count: i32,
}

/// The keys that come from a password, for whoever has them and not the password.
pub(super) type Keys = Box<([u8; KEY], [u8; KEY])>;

/// What a connection is asked for.
#[derive(Clone)]
pub struct Options {
    /// The servers, in the order they are tried.
    pub places: Vec<Place>,
    /// How long opening it can take with each.
    pub timeout: Option<Duration>,
    /// The encryption.
    pub ssl: SslMode,
    /// The binding.
    pub binding: Binding,
    /// Whether the encryption starts with the first byte.
    pub direct: bool,
    /// Whether the name of the host goes in the clear when the encryption starts.
    pub names_host: bool,
    /// The file of the authorities that are trusted, or `system`.
    pub root: Option<String>,
    /// The file of the authorities' lists of certificates that no longer hold.
    pub revoked: Option<String>,
    /// The files of the certificate of the client and of its key.
    pub certificate: Option<(String, String)>,
    /// The password of that key.
    pub key_password: Option<String>,
    /// The versions of TLS, the lowest and the highest: 2 is 1.2 and 3 is 1.3.
    pub versions: (u8, u8),
    /// The servers that are taken.
    pub wanted: Wanted,
    /// Whether the servers are tried in any order.
    pub shuffled: bool,
    /// How a connection where nothing comes is probed.
    pub keepalive: Keepalive,
    /// The role of the system the server has to run with, on this machine.
    pub peer: Option<String>,
    /// The file with passwords.
    pub password_file: Option<String>,
    pub(super) user: String,
    pub(super) database: String,
    pub(super) password: Option<String>,
    pub(super) keys: Option<Keys>,
    pub(super) ways: Option<Ways>,
    pub(super) params: Vec<(String, String)>,
    pub(super) protocols: (u32, u32),
}

fn invalid(name: &str, value: &str) -> String {
    format!("invalid {name} value: \"{value}\"")
}

/// An integer as an option gives it.
fn integer(text: &str, name: &str) -> Result<i32, String> {
    text.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b')
        .parse()
        .map_err(|_| format!("invalid integer value \"{text}\" for connection option \"{name}\""))
}

fn protocol(value: Option<&str>, name: &str, default: u32) -> Result<u32, String> {
    match value {
        None => Ok(default),
        Some("latest" | "3.2") => Ok(PROTOCOL_3_2),
        Some("3.0") => Ok(PROTOCOL_3_0),
        Some(other) => Err(invalid(name, other)),
    }
}

fn tls_version(value: Option<&str>, name: &str, default: u8) -> Result<u8, String> {
    // What this side speaks starts at 1.2: an older lowest version is that one.
    match value {
        None => Ok(default),
        Some(v) if v.eq_ignore_ascii_case("TLSv1.3") => Ok(3),
        Some(v) if v.eq_ignore_ascii_case("TLSv1.2") => Ok(2),
        Some(v) if ["TLSv1", "TLSv1.1"].iter().any(|o| v.eq_ignore_ascii_case(o)) => {
            if default == 2 { Ok(2) } else { Err("invalid SSL protocol version range".into()) }
        }
        Some(other) => Err(format!("invalid \"{name}\" value: \"{other}\"")),
    }
}

fn scram_key(text: Option<&str>, which: &str) -> Result<Option<[u8; KEY]>, String> {
    let Some(text) = text else { return Ok(None) };
    let key = teseladb_x509::pem::base64_decode_strict(text.as_bytes())
        .map_err(|_| format!("invalid SCRAM {which} key"))?;
    let length = key.len();
    let key = key.try_into().map_err(|_| format!("invalid SCRAM {which} key length: {length}"))?;
    Ok(Some(key))
}

/// The places a list of hosts, of addresses and of ports says.
fn places(
    host: Option<&str>,
    address: Option<&str>,
    port: Option<&str>,
) -> Result<Vec<Place>, String> {
    let names: Option<Vec<&str>> = host.map(|h| h.split(',').collect());
    let addresses: Option<Vec<&str>> = address.map(|a| a.split(',').collect());
    let count = addresses.as_ref().or(names.as_ref()).map_or(1, Vec::len);
    if let Some(names) = names.as_ref().filter(|n| n.len() != count) {
        return Err(format!(
            "could not match {} host names to {count} hostaddr values",
            names.len()
        ));
    }
    let ports: Vec<&str> = port.map_or_else(Vec::new, |p| p.split(',').collect());
    if ports.len() > 1 && ports.len() != count {
        return Err(format!("could not match {} port numbers to {count} hosts", ports.len()));
    }
    let at = |i: usize| {
        let address = addresses.as_ref().map(|a| a[i]).filter(|a| !a.is_empty());
        let host = names.as_ref().map(|n| n[i]).filter(|h| !h.is_empty());
        let port = ports.get(i).or(ports.first()).filter(|p| !p.is_empty());
        Place {
            host: host.or(address).unwrap_or("localhost").to_owned(),
            address: address.map(str::to_owned),
            port: (*port.unwrap_or(&DEFAULT_PORT)).to_owned(),
        }
    };
    Ok((0..count).map(at).collect())
}

impl Options {
    /// The options of a connection. When one is twice, the last one holds; an empty one is as if it were not there.
    /// `system_user` is the role of a connection that names none.
    pub fn parse(given: &[(String, String)], system_user: &str) -> Result<Options, String> {
        if let Some((name, _)) = given.iter().find(|(n, _)| !OPTIONS.iter().any(|o| o.name == n)) {
            return Err(format!("invalid connection option \"{name}\""));
        }
        let get = |name: &str| {
            let last = given.iter().rev().find(|(n, _)| n == name);
            last.map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
        };
        if let Some(service) = get("service") {
            return Err(format!("definition of service \"{service}\" not found"));
        }
        let places = places(get("host"), get("hostaddr"), get("port"))?;
        let user = get("user").unwrap_or(system_user).to_owned();
        let ways = get("require_auth").map(Ways::parse).transpose()?;
        let binding = match get("channel_binding") {
            None | Some("prefer") => Binding::Prefer,
            Some("disable") => Binding::Disable,
            Some("require") => Binding::Require,
            Some(other) => return Err(invalid("channel_binding", other)),
        };
        let root = get("sslrootcert").map(str::to_owned);
        let system = root.as_deref() == Some("system");
        let ssl_name = get("sslmode").unwrap_or(if system { "verify-full" } else { "prefer" });
        let ssl = match ssl_name {
            "disable" => SslMode::Disable,
            "allow" => SslMode::Allow,
            "prefer" => SslMode::Prefer,
            "require" => SslMode::Require,
            "verify-ca" => SslMode::VerifyCa,
            "verify-full" => SslMode::VerifyFull,
            other => return Err(invalid("sslmode", other)),
        };
        let direct = match get("sslnegotiation") {
            None => false,
            Some("direct") => true,
            Some(name) if name == teseladb_names::rel::PRODUCT_LOWER => false,
            Some(other) => return Err(invalid("sslnegotiation", other)),
        };
        if direct && ssl < SslMode::Require {
            return Err(format!(
                "weak sslmode \"{ssl_name}\" may not be used with sslnegotiation=direct (use \"require\", \"verify-ca\", or \"verify-full\")"
            ));
        }
        if system && ssl != SslMode::VerifyFull {
            return Err(format!(
                "weak sslmode \"{ssl_name}\" may not be used with sslrootcert=system (use \"verify-full\")"
            ));
        }
        let versions = (
            tls_version(get("ssl_min_protocol_version"), "ssl_min_protocol_version", 2)?,
            tls_version(get("ssl_max_protocol_version"), "ssl_max_protocol_version", 3)?,
        );
        if versions.0 > versions.1 {
            return Err("invalid SSL protocol version range".into());
        }
        let certificate = match get("sslcertmode") {
            None | Some("allow" | "require") => {
                get("sslcert").map(|c| (c.to_owned(), get("sslkey").unwrap_or_default().to_owned()))
            }
            Some("disable") => None,
            Some(other) => return Err(invalid("sslcertmode", other)),
        };
        match get("gssencmode") {
            None | Some("disable" | "prefer") => {}
            Some(mode @ "require") => {
                return Err(format!(
                    "gssencmode value \"{mode}\" invalid when GSSAPI support is not compiled in"
                ));
            }
            Some(other) => return Err(invalid("gssencmode", other)),
        }
        let wanted = match get("target_session_attrs") {
            None | Some("any") => Wanted::Any,
            Some("read-write") => Wanted::ReadWrite,
            Some("read-only") => Wanted::ReadOnly,
            Some("primary") => Wanted::Primary,
            Some("standby") => Wanted::Standby,
            Some("prefer-standby") => Wanted::PreferStandby,
            Some(other) => return Err(invalid("target_session_attrs", other)),
        };
        let client = scram_key(get("scram_client_key"), "client")?;
        let server = scram_key(get("scram_server_key"), "server")?;
        let shuffled = match get("load_balance_hosts") {
            None | Some("disable") => false,
            Some("random") => true,
            Some(other) => return Err(invalid("load_balance_hosts", other)),
        };
        let number = |name| get(name).map_or(Ok(0), |v| integer(v, name));
        let keepalive = Keepalive {
            on: get("keepalives").map_or(Ok(1), |v| integer(v, "keepalives"))? != 0,
            idle: number("keepalives_idle")?,
            interval: number("keepalives_interval")?,
            count: number("keepalives_count")?,
        };
        let least = protocol(get("min_protocol_version"), "min_protocol_version", PROTOCOL_3_0)?;
        let most = if least > PROTOCOL_3_0 { PROTOCOL_3_2 } else { PROTOCOL_3_0 };
        let most = protocol(get("max_protocol_version"), "max_protocol_version", most)?;
        if least > most {
            return Err("\"min_protocol_version\" is greater than \"max_protocol_version\"".into());
        }
        let timeout = get("connect_timeout").map(|t| integer(t, "connect_timeout")).transpose()?;
        let timeout = timeout.and_then(|t| u64::try_from(t).ok()).filter(|t| *t > 0);
        let database = get("dbname").unwrap_or(&user).to_owned();
        let application = get("application_name").or(get("fallback_application_name"));
        let params = [
            ("user", Some(user.as_str())),
            ("database", Some(database.as_str())),
            ("replication", get("replication")),
            ("options", get("options")),
            ("application_name", application),
            ("client_encoding", get("client_encoding")),
        ];
        let params = params
            .into_iter()
            .filter_map(|(name, value)| Some((name.to_owned(), value?.to_owned())))
            .collect();
        Ok(Options {
            places,
            timeout: timeout.map(Duration::from_secs),
            ssl,
            binding,
            direct,
            names_host: get("sslsni") != Some("0"),
            root,
            revoked: get("sslcrl").map(str::to_owned),
            certificate,
            key_password: get("sslpassword").map(str::to_owned),
            versions,
            wanted,
            shuffled,
            keepalive,
            peer: get("requirepeer").map(str::to_owned),
            password_file: get("passfile").map(str::to_owned),
            database,
            password: get("password").map(str::to_owned),
            keys: client.zip(server).map(Box::new),
            ways,
            params,
            protocols: (least, most),
            user,
        })
    }
}

/// The next field of a line of the file of passwords if it is `*` or a value, and what follows it.
fn field<'a>(line: &'a str, value: &str) -> Option<&'a str> {
    if let Some(rest) = line.strip_prefix("*:") {
        return Some(rest);
    }
    let (mut line, mut value) = (line.chars(), value.chars());
    loop {
        let c = match line.next()? {
            ':' => return value.next().is_none().then_some(line.as_str()),
            '\\' => line.next()?,
            c => c,
        };
        if value.next() != Some(c) {
            return None;
        }
    }
}

impl Options {
    /// The password for a server: the one that was given, or that of the file of passwords.
    pub fn password(&self, place: &Place, files: &dyn Files) -> Option<String> {
        if self.password.is_some() {
            return self.password.clone();
        }
        let path = self.password_file.as_deref()?;
        // One that others can read is ignored, like one that cannot be read.
        let text = files.read(path).filter(|_| !files.is_shared(path))?.ok()?;
        let of = [&place.host, &place.port, &self.database, &self.user];
        let found = text.lines().filter(|l| !l.starts_with('#')).find_map(|line| {
            of.iter().try_fold(line.trim_end_matches('\r'), |line, value| field(line, value))
        })?;
        let (mut out, mut rest) = (String::new(), found.chars());
        while let Some(c) = rest.next().filter(|c| *c != ':') {
            out.push(if c == '\\' { rest.next().unwrap_or(c) } else { c });
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(given: &[(&str, &str)]) -> Result<Options, String> {
        let given: Vec<_> = given.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
        Options::parse(&given, "me")
    }

    fn fail(given: &[(&str, &str)]) -> String {
        parse(given).err().expect("an error")
    }

    #[test]
    fn what_is_missing_has_its_default() {
        let o = parse(&[("host", ""), ("dbname", "a"), ("dbname", "b")]).unwrap();
        assert_eq!(
            o.places,
            [Place { host: "localhost".into(), address: None, port: "5432".into() }]
        );
        let all: Vec<_> = o.params.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        assert_eq!(all, [("user", "me"), ("database", "b")]);
        assert_eq!((o.ssl, o.binding, o.timeout), (SslMode::Prefer, Binding::Prefer, None));
        assert_eq!(o.protocols, (PROTOCOL_3_0, PROTOCOL_3_0));
        assert_eq!(parse(&[("sslrootcert", "system")]).unwrap().ssl, SslMode::VerifyFull);
    }

    #[test]
    fn several_hosts_have_a_port_each_or_the_same_one() {
        let o = parse(&[("host", "a,b"), ("port", "1,2")]).unwrap();
        assert_eq!(o.places[1].number(), Ok(2));
        let o = parse(&[("host", "a,b"), ("port", "7")]).unwrap();
        assert_eq!(o.places[1].number(), Ok(7));
        assert_eq!(
            fail(&[("host", "a,b"), ("port", "1,2,3")]),
            "could not match 3 port numbers to 2 hosts"
        );
        assert_eq!(
            fail(&[("host", "a,b"), ("hostaddr", "1.1.1.1")]),
            "could not match 2 host names to 1 hostaddr values"
        );
        let port = |p: &str| parse(&[("port", p)]).unwrap().places[0].number().unwrap_err();
        assert_eq!(port("0"), "invalid port number: \"0\"");
        assert_eq!(port("x"), "invalid integer value \"x\" for connection option \"port\"");
    }

    // The texts are those of the client of the reference.
    #[test]
    fn a_value_that_cannot_be_is_told() {
        let cases: [(&[(&str, &str)], &str); 9] = [
            (&[("nope", "1")], "invalid connection option \"nope\""),
            (&[("sslmode", "x")], "invalid sslmode value: \"x\""),
            (&[("channel_binding", "x")], "invalid channel_binding value: \"x\""),
            (
                &[("sslrootcert", "system"), ("sslmode", "require")],
                "weak sslmode \"require\" may not be used with sslrootcert=system (use \"verify-full\")",
            ),
            (&[("require_auth", "md5,x")], "invalid require_auth value: \"x\""),
            (
                &[("require_auth", "md5,md5")],
                "require_auth method \"md5\" is specified more than once",
            ),
            (
                &[("require_auth", "!md5,password")],
                "require_auth method \"password\" cannot be mixed with negative methods",
            ),
            (
                &[("require_auth", "md5,!password")],
                "negative require_auth method \"!password\" cannot be mixed with non-negative methods",
            ),
            (
                &[("min_protocol_version", "3.2"), ("max_protocol_version", "3.0")],
                "\"min_protocol_version\" is greater than \"max_protocol_version\"",
            ),
        ];
        for (given, text) in cases {
            assert_eq!(fail(given), text);
        }
    }

    #[test]
    fn the_ways_to_prove_who_one_is_are_added_or_taken_away() {
        let ways = Ways::parse("scram-sha-256,none").unwrap();
        assert!(ways.has(Way::Scram) && ways.has(Way::Nothing) && !ways.has(Way::Password));
        let ways = Ways::parse("!password,!none").unwrap();
        assert!(ways.has(Way::Scram) && !ways.has(Way::Nothing) && !ways.has(Way::Password));
    }

    struct One(&'static str);

    impl Files for One {
        fn read(&self, path: &str) -> Option<Result<String, String>> {
            (path == "f").then(|| Ok(self.0.to_owned()))
        }

        fn is_shared(&self, _: &str) -> bool {
            false
        }

        fn system_roots(&self) -> Result<Vec<teseladb_x509::Certificate>, String> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn the_password_of_a_server_is_in_a_file() {
        let o = parse(&[("host", "a"), ("passfile", "f"), ("dbname", "d:1")]).unwrap();
        let of = |text| o.password(&o.places[0], &One(text));
        let file = "# a:*:*:*:no\nb:*:*:*:other\na:5432:d\\:1:me:one\\:two\na:*:*:*:late\n";
        assert_eq!(of(file).as_deref(), Some("one:two"));
        assert_eq!(of("a:1:*:*:x\n"), None);
    }

    #[test]
    fn a_failure_says_where_it_was() {
        let place = |given: &[(&str, &str)]| parse(given).unwrap().places.remove(0);
        assert_eq!(
            place(&[("host", "db"), ("port", "1")]).failed(Some("10.0.0.1")),
            "connection to server at \"db\" (10.0.0.1), port 1 failed: "
        );
        assert_eq!(
            place(&[("host", "db"), ("hostaddr", "10.0.0.1")]).failed(Some("10.0.0.1")),
            "connection to server at \"10.0.0.1\", port 5432 failed: "
        );
    }
}

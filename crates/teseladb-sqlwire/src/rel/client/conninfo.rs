//! Translated from fe-connect.c of the client library of the reference (see the NOTICE of teseladb-rel-session): the text
//! of a connection, as `host=here user=me` or as a URI, read into its options.

use teseladb_names::rel::URI_PREFIXES;
use teseladb_rel_core::remote::OPTIONS;

/// The options that a text gives, each one once and in the order they came.
pub type Given = Vec<(String, String)>;

/// Reads the text of a connection. The error is what the client library says, without the end of its line.
pub fn parse(text: &str) -> Result<Given, String> {
    match URI_PREFIXES.iter().find_map(|p| text.strip_prefix(p)) {
        Some(rest) => uri(text, rest),
        None => pairs(text),
    }
}

/// Keeps a value, in the place of the one there was. False when there is no such option.
fn store(given: &mut Given, name: &str, value: String) -> bool {
    let (name, value) = match name {
        "requiressl" if value.starts_with('1') => ("sslmode", String::from("require")),
        "requiressl" => ("sslmode", String::from("prefer")),
        _ => (name, value),
    };
    if !OPTIONS.iter().any(|o| o.name == name) {
        return false;
    }
    match given.iter_mut().find(|(n, _)| n == name) {
        Some(there) => there.1 = value,
        None => given.push((name.to_owned(), value)),
    }
    true
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// Reads `name = value`, where a value can be in quotes and have characters after a backslash.
fn pairs(text: &str) -> Result<Given, String> {
    let mut given = Given::new();
    let mut rest = text.trim_start_matches(is_space);
    while !rest.is_empty() {
        let end = rest.find(|c| c == '=' || is_space(c)).unwrap_or(rest.len());
        let (name, after) = rest.split_at(end);
        let Some(after) = after.trim_start_matches(is_space).strip_prefix('=') else {
            return Err(format!("missing \"=\" after \"{name}\" in connection info string"));
        };
        let (value, after) = value(after.trim_start_matches(is_space))?;
        if !store(&mut given, name, value) {
            return Err(format!("invalid connection option \"{name}\""));
        }
        rest = after.trim_start_matches(is_space);
    }
    Ok(given)
}

/// A value, and what comes after it.
fn value(text: &str) -> Result<(String, &str), String> {
    let quoted = text.strip_prefix('\'');
    let mut chars = quoted.unwrap_or(text).chars();
    let mut value = String::new();
    loop {
        match chars.next() {
            None if quoted.is_some() => {
                let message = "unterminated quoted string in connection info string";
                return Err(message.to_owned());
            }
            None => break,
            Some('\\') => value.extend(chars.next()),
            Some('\'') if quoted.is_some() => break,
            Some(c) if quoted.is_none() && is_space(c) => break,
            Some(c) => value.push(c),
        }
    }
    Ok((value, chars.as_str()))
}

/// Cuts a text before the first of some characters.
fn cut<'a>(text: &'a str, at: &[char]) -> (&'a str, &'a str) {
    text.split_at(text.find(at).unwrap_or(text.len()))
}

/// Keeps a part of a URI, unless it is empty.
fn store_part(given: &mut Given, name: &str, part: &str) -> Result<(), String> {
    if !part.is_empty() {
        store(given, name, decode(part)?);
    }
    Ok(())
}

/// Reads what goes after the prefix of a URI: `user:password@host:port,host:port/database?name=value&name=value`.
fn uri(whole: &str, text: &str) -> Result<Given, String> {
    let mut given = Given::new();
    let (credentials, after) = cut(text, &['@', '/']);
    let mut rest = text;
    if let Some(after) = after.strip_prefix('@') {
        let (user, password) = credentials.split_once(':').unwrap_or((credentials, ""));
        store_part(&mut given, "user", user)?;
        store_part(&mut given, "password", password)?;
        rest = after;
    }
    let (mut hosts, mut ports) = (String::new(), String::new());
    loop {
        let (host, after) = host(whole, rest)?;
        hosts.push_str(host);
        rest = after;
        if let Some(after) = rest.strip_prefix(':') {
            let (port, after) = cut(after, &['/', '?', ',']);
            ports.push_str(port);
            rest = after;
        }
        let Some(after) = rest.strip_prefix(',') else { break };
        hosts.push(',');
        ports.push(',');
        rest = after;
    }
    store_part(&mut given, "host", &hosts)?;
    store_part(&mut given, "port", &ports)?;
    if let Some(after) = rest.strip_prefix('/') {
        let (database, after) = cut(after, &['?']);
        store_part(&mut given, "dbname", database)?;
        rest = after;
    }
    if let Some(query) = rest.strip_prefix('?') {
        parameters(&mut given, query)?;
    }
    Ok(given)
}

/// The next host of a URI, and what comes after it. An address of six goes in brackets.
fn host<'a>(whole: &str, text: &'a str) -> Result<(&'a str, &'a str), String> {
    let Some(inside) = text.strip_prefix('[') else {
        return Ok(cut(text, &[':', '/', '?', ',']));
    };
    let Some((host, after)) = inside.split_once(']') else {
        return Err(format!(
            "end of string reached when looking for matching \"]\" in IPv6 host address in URI: \"{whole}\""
        ));
    };
    if host.is_empty() {
        return Err(format!("IPv6 host address may not be empty in URI: \"{whole}\""));
    }
    match after.chars().next() {
        Some(c) if !matches!(c, ':' | '/' | '?' | ',') => {
            let place = whole.len() - after.len() + 1;
            Err(format!(
                "unexpected character \"{c}\" at position {place} in URI (expected \":\" or \"/\"): \"{whole}\""
            ))
        }
        _ => Ok((host, after)),
    }
}

fn parameters(given: &mut Given, query: &str) -> Result<(), String> {
    let mut rest = query;
    while !rest.is_empty() {
        let (one, after) = rest.split_once('&').unwrap_or((rest, ""));
        rest = after;
        let Some((name, value)) = one.split_once('=') else {
            return Err(format!(
                "missing key/value separator \"=\" in URI query parameter: \"{one}\""
            ));
        };
        if value.contains('=') {
            return Err(format!(
                "extra key/value separator \"=\" in URI query parameter: \"{name}\""
            ));
        }
        let (name, value) = (decode(name)?, decode(value)?);
        let known = if name == "ssl" && value == "true" {
            store(given, "sslmode", String::from("require"))
        } else {
            store(given, &name, value)
        };
        if !known {
            return Err(format!("invalid URI query parameter: \"{name}\""));
        }
    }
    Ok(())
}

/// The text with `%41` for each character that was written so, and without the spaces around it.
fn decode(text: &str) -> Result<String, String> {
    let wrong = || format!("invalid percent-encoded token: \"{text}\"");
    let trimmed = text.trim_start_matches(' ');
    let (word, after) = cut(trimmed, &[' ']);
    let mut out = Vec::with_capacity(word.len());
    let mut bytes = word.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            out.push(byte);
            continue;
        }
        let mut digit = || bytes.next().and_then(|b| char::from(b).to_digit(16)).ok_or_else(wrong);
        let value = digit()? * 16 + digit()?;
        if value == 0 {
            return Err(format!("forbidden value %00 in percent-encoded value: \"{text}\""));
        }
        out.extend(u8::try_from(value));
    }
    if !after.trim_start_matches(' ').is_empty() {
        return Err(format!(
            "unexpected spaces found in \"{text}\", use percent-encoded spaces (%20) instead"
        ));
    }
    // The other side reads the start of a connection in UTF-8, so bytes that are not cannot be a value.
    String::from_utf8(out).map_err(|_| wrong())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// What a text gives, or its error.
    fn read(text: &str) -> String {
        match parse(text) {
            Ok(given) => {
                let one = |(n, v): &(String, String)| format!("{n}='{v}'");
                given.iter().map(one).collect::<Vec<_>>().join(" ")
            }
            Err(e) => e,
        }
    }

    /// The cases of the tests of the reference, without the prefix.
    #[test]
    fn a_uri_gives_the_options_of_its_parts() {
        let long = URI_PREFIXES[0];
        for (text, wanted) in [
            (
                "uri-user:secret@host:12345/db",
                "user='uri-user' password='secret' host='host' port='12345' dbname='db'",
            ),
            ("uri-user@host/db", "user='uri-user' host='host' dbname='db'"),
            ("host:12345", "host='host' port='12345'"),
            ("host/", "host='host'"),
            ("", ""),
            ("?hostaddr=127.0.0.1", "hostaddr='127.0.0.1'"),
            ("%68ost/", "host='host'"),
            (
                "host/db?u%73er=someotheruser&port=12345",
                "host='host' dbname='db' user='someotheruser' port='12345'",
            ),
            ("host?  user = uri-user & port  = 12345 ", "host='host' user='uri-user' port='12345'"),
            ("host?", "host='host'"),
            ("[::1]:12345/db", "host='::1' port='12345' dbname='db'"),
            ("[2001:db8::1234]/", "host='2001:db8::1234'"),
            ("/db", "dbname='db'"),
            ("@host", "host='host'"),
            ("host:/", "host='host'"),
            (":12345/", "port='12345'"),
            (
                "otheruser@:12345/db?host=/path/to/socket",
                "user='otheruser' port='12345' dbname='db' host='/path/to/socket'",
            ),
            ("%2Fvar%2Flib%2Fsockets/dbname", "host='/var/lib/sockets' dbname='dbname'"),
            ("a:1,b,[::1]:3/", "host='a,b,::1' port='1,,3'"),
            ("host?ssl=true", "host='host' sslmode='require'"),
        ] {
            assert_eq!(read(&format!("{long}{text}")), wanted, "{text}");
        }
    }

    #[test]
    fn a_wrong_uri_says_why() {
        for (text, wanted) in [
            ("host/db?u%7aer=x&port=1", "invalid URI query parameter: \"uzer\""),
            (
                "host?  user user  =  uri  & port = 12345 12 ",
                "unexpected spaces found in \"  user user  \", use percent-encoded spaces (%20) instead",
            ),
            (
                "host?  user  =  uri-user  & port = 12345 12 ",
                "unexpected spaces found in \" 12345 12 \", use percent-encoded spaces (%20) instead",
            ),
            ("host?zzz", "missing key/value separator \"=\" in URI query parameter: \"zzz\""),
            (
                "host?value1&value2",
                "missing key/value separator \"=\" in URI query parameter: \"value1\"",
            ),
            (
                "host?key=key=value",
                "extra key/value separator \"=\" in URI query parameter: \"key\"",
            ),
            ("host?dbname=%XXfoo", "invalid percent-encoded token: \"%XXfoo\""),
            ("a%00b", "forbidden value %00 in percent-encoded value: \"a%00b\""),
            ("%zz", "invalid percent-encoded token: \"%zz\""),
            ("%1", "invalid percent-encoded token: \"%1\""),
            ("%", "invalid percent-encoded token: \"%\""),
        ] {
            assert_eq!(read(&format!("{}{text}", URI_PREFIXES[0])), wanted, "{text}");
        }
        let short = URI_PREFIXES[1];
        for (text, wanted) in [
            (
                "[::1",
                "end of string reached when looking for matching \"]\" in IPv6 host address in URI",
            ),
            ("[]", "IPv6 host address may not be empty in URI"),
            (
                "[::1]z",
                "unexpected character \"z\" at position 17 in URI (expected \":\" or \"/\")",
            ),
        ] {
            assert_eq!(read(&format!("{short}{text}")), format!("{wanted}: \"{short}{text}\""));
        }
    }

    #[test]
    fn a_list_of_pairs_gives_its_options() {
        for (text, wanted) in [
            ("", ""),
            ("dbname=doesnotexist", "dbname='doesnotexist'"),
            (" host = here  port=1 host=there ", "host='there' port='1'"),
            ("password='a \\' \\\\b' user=a\\ b", "password='a ' \\b' user='a b'"),
            ("user= dbname=x", "user='dbname=x'"),
            ("user=''", "user=''"),
            ("requiressl=1", "sslmode='require'"),
            ("testconn", "missing \"=\" after \"testconn\" in connection info string"),
            ("foo bar=1", "missing \"=\" after \"foo\" in connection info string"),
            ("i_dont_exist=param", "invalid connection option \"i_dont_exist\""),
            ("user='a", "unterminated quoted string in connection info string"),
        ] {
            assert_eq!(read(text), wanted, "{text}");
        }
    }
}

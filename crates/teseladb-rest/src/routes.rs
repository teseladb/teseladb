//! The route table of the HTTP port (019 FR-005, FR-014): the method, the path and what each route does. The server matches
//! the requests against it and the OpenAPI document ([`crate::openapi`]) is made from it, so the two cannot drift apart.

/// The prefix of every route.
pub const BASE: &str = "/v1";

/// What a route does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    /// Runs a statement.
    Sql,
    /// Reads the next rows of a statement.
    NextRows,
    /// Leaves the rows of a statement that are left.
    CloseCursor,
    /// Gives the OpenAPI document.
    OpenApi,
}

/// A route of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    /// Method.
    pub method: &'static str,
    /// Path under [`BASE`], where `{id}` is a parameter.
    pub path: &'static str,
    /// What it does.
    pub op: Op,
    /// What it does, for the OpenAPI document.
    pub summary: &'static str,
    /// Whether it takes a body.
    pub body: bool,
}

const fn route(method: &'static str, path: &'static str, op: Op, summary: &'static str) -> Route {
    Route { method, path, op, summary, body: matches!(op, Op::Sql) }
}

/// Every route, those of a path next to each other.
pub const ROUTES: &[Route] = &[
    route("POST", "/sql", Op::Sql, "Run a statement"),
    route("GET", "/cursors/{id}", Op::NextRows, "Read the next rows of a statement"),
    route("DELETE", "/cursors/{id}", Op::CloseCursor, "Close a cursor"),
    route("GET", "/openapi.json", Op::OpenApi, "This document"),
];

/// Why no route takes a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    /// No route has the path: `404`.
    NotFound,
    /// Routes have the path but not the method: `405` with `Allow`.
    Method(&'static [Route]),
}

/// Percent-decodes `s` (RFC 3986, section 2.1); `None` when an escape is malformed or the result
/// is not UTF-8.
#[must_use]
pub fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = b.get(i + 1..i + 3).filter(|h| h.iter().all(u8::is_ascii_hexdigit))?;
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Matches `path` against the one of a route: its parameter, or an empty text if it has none.
fn bind(template: &str, path: &str) -> Option<String> {
    let Some(prefix) = template.strip_suffix("{id}") else {
        return (template == path).then(String::new);
    };
    let id = path.strip_prefix(prefix).filter(|id| !id.is_empty() && !id.contains('/'))?;
    percent_decode(id)
}

/// The route of a method and a path without its query, and the `{id}` of the path.
///
/// # Errors
///
/// No route takes it.
pub fn find(method: &str, path: &str) -> Result<(&'static Route, String), Miss> {
    let rest = path.strip_prefix(BASE).ok_or(Miss::NotFound)?;
    let method = if method == "HEAD" { "GET" } else { method };
    let of_path = |r: &Route| bind(r.path, rest).is_some();
    let start = ROUTES.iter().position(of_path).ok_or(Miss::NotFound)?;
    let end = start + ROUTES[start..].iter().take_while(|r| of_path(r)).count();
    let routes = &ROUTES[start..end];
    let route = routes.iter().find(|r| r.method == method).ok_or(Miss::Method(routes))?;
    Ok((route, bind(route.path, rest).unwrap_or_default()))
}

/// The parameters of a query (the part after `?`), with `+` as a space.
///
/// # Errors
///
/// The text of the one that does not read.
pub fn query_params(query: &str) -> Result<Vec<(String, String)>, String> {
    let read = |pair: &str| {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let text = |t: &str| percent_decode(&t.replace('+', " "));
        text(name).zip(text(value)).ok_or_else(|| pair.to_owned())
    };
    query.split('&').filter(|pair| !pair.is_empty()).map(read).collect()
}

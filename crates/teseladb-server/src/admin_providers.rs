//! `teseladb admin embedding provider set|show|clear` (026 FR-063, FR-101; 007 `contracts/admin-cli.md`): the routes of
//! the administration port under [`PROVIDERS`], which run `setEmbeddingProvider` and `getEmbeddingProvider`
//! ([`teseladb_wire::commands::embedding_providers`]), and the command line's part.
//!
//! Without `--tenant` the three act on the default tenant; with it, the body of `set` and of `clear` carries `$tenant`
//! and `show` passes it as `tenant`, as a client of the default tenant does. The keys never go on the command line:
//! `--indexing-key-file` and `--query-key-file` name a file, or `-` for the standard input, whose first line is then
//! the indexing key and whose second line the query key when both read it.

use std::io::Write;

use teseladb_bson::{Document, Value};
use teseladb_wire::commands::embedding_providers::{
    GET_EMBEDDING_PROVIDER, SET_EMBEDDING_PROVIDER,
};
use teseladb_wire::commands::tenants::TENANT_ARGUMENT;

use crate::admin::{AdminBackend, AdminError, AdminOpts, body_doc, component, json};
use crate::admin_http::{HttpRequest, HttpResponse, Method};

/// `GET`: the providers, or the one of the next part; `POST /admin/embedding/providers/<name>` sets one, and
/// `POST /admin/embedding/providers/<name>/clear` clears it.
pub const PROVIDERS: &str = "/admin/embedding/providers";
/// Last part of the path that clears a provider.
pub const CLEAR: &str = "clear";
/// What names the standard input in place of a key file.
pub const STDIN: &str = "-";
/// The options of `embedding provider set`.
pub const SET_OPTIONS: [&str; 8] = [
    "tenant",
    "name",
    "api",
    "endpoint",
    "model",
    "rerank-model",
    "indexing-key-file",
    "query-key-file",
];

/// The body of a `set`, equal to another when their BSON bytes are.
#[derive(Clone, Debug)]
pub struct Body(pub Document);

impl PartialEq for Body {
    fn eq(&self, other: &Body) -> bool {
        self.0.to_bytes().ok() == other.0.to_bytes().ok()
    }
}

impl Eq for Body {}

/// What `teseladb admin embedding provider` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderAction {
    /// `set`: the body of `setEmbeddingProvider` without its keys, which [`read_keys`] adds, and where they come from.
    Set {
        /// The tenant's name; `None`: the default tenant.
        tenant: Option<String>,
        /// The provider's name.
        name: String,
        /// The body without the keys.
        body: Body,
        /// The file of `indexingKey` (`-`: the standard input).
        indexing_key_file: Option<String>,
        /// The file of `queryKey` (`-`: the standard input).
        query_key_file: Option<String>,
    },
    /// `show`.
    Show {
        /// The tenant's name; `None`: the default tenant.
        tenant: Option<String>,
        /// One provider; `None`: all of them.
        name: Option<String>,
    },
    /// `clear`.
    Clear {
        /// The tenant's name; `None`: the default tenant.
        tenant: Option<String>,
        /// The provider's name.
        name: String,
    },
}

/// `--model <name>:<dimensions>[:<Matryoshka dimensions separated by commas>]` as a model of the body.
fn model_of(text: &str) -> Result<Value, String> {
    let mut parts = text.split(':');
    let (Some(name), Some(dims)) = (parts.next(), parts.next()) else {
        return Err(format!("--model {text}: <name>:<dimensions>[:<d1,d2,…>]"));
    };
    let number = |s: &str| {
        s.trim().parse::<i64>().map_err(|_| format!("--model {text}: {s} is not a number"))
    };
    let matryoshka = match parts.next() {
        None | Some("") => Vec::new(),
        Some(list) => {
            list.split(',').map(|d| number(d).map(Value::Int64)).collect::<Result<_, _>>()?
        }
    };
    if parts.next().is_some() || name.is_empty() {
        return Err(format!("--model {text}: <name>:<dimensions>[:<d1,d2,…>]"));
    }
    Ok(Value::Document(
        Document::new()
            .with("name", name)
            .with("dimensions", number(dims)?)
            .with("matryoshkaDimensions", Value::Array(matryoshka)),
    ))
}

/// The words and options of `teseladb admin` that name an `embedding provider` subcommand.
pub fn parse(words: &[&str], opts: &[(String, String)]) -> Option<Result<ProviderAction, String>> {
    let one = |n: &str| opts.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
    let every =
        |n: &str| opts.iter().filter(|(k, _)| k == n).map(|(_, v)| v.clone()).collect::<Vec<_>>();
    let allow = |allowed: &[&str]| match opts.iter().find(|(k, _)| !allowed.contains(&k.as_str())) {
        Some((k, _)) => Err(format!("--{k} does not go with this subcommand")),
        None => Ok(()),
    };
    let named =
        |what: &str| one("name").ok_or_else(|| format!("embedding provider {what} needs --name"));
    Some(match words {
        ["embedding", "provider", "show"] => allow(&["tenant", "name"])
            .map(|()| ProviderAction::Show { tenant: one("tenant"), name: one("name") }),
        ["embedding", "provider", "clear"] => allow(&["tenant", "name"]).and_then(|()| {
            Ok(ProviderAction::Clear { tenant: one("tenant"), name: named("clear")? })
        }),
        ["embedding", "provider", "set"] => allow(&SET_OPTIONS).and_then(|()| {
            let name = named("set")?;
            let api = one("api").ok_or("embedding provider set needs --api")?;
            let endpoint = one("endpoint").ok_or("embedding provider set needs --endpoint")?;
            let models =
                every("model").iter().map(|m| model_of(m)).collect::<Result<Vec<_>, _>>()?;
            let rerank = every("rerank-model").into_iter().map(Value::from).collect();
            let body = Document::new()
                .with("api", api)
                .with("endpoint", endpoint)
                .with("models", Value::Array(models))
                .with("rerankModels", Value::Array(rerank));
            Ok(ProviderAction::Set {
                tenant: one("tenant"),
                name,
                body: Body(body),
                indexing_key_file: one("indexing-key-file"),
                query_key_file: one("query-key-file"),
            })
        }),
        ["embedding", "provider", ..] => Err("embedding provider: set, show or clear".to_owned()),
        _ => return None,
    })
}

/// The key of `file` (`-`: the next line of `stdin`), without its line end; never echoed.
fn key_from(
    file: &str,
    stdin: &mut dyn FnMut() -> Result<String, String>,
) -> Result<String, String> {
    let text = if file == STDIN {
        stdin()?
    } else {
        std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?
    };
    let key = text.trim_end_matches(['\r', '\n']).to_owned();
    if key.is_empty() {
        return Err(format!("{file}: the key is empty"));
    }
    Ok(key)
}

/// The body of `set` with its keys read from their files or from `stdin`, one line each.
///
/// # Errors
///
/// A file that does not read, or an empty key.
pub fn read_keys(
    body: &Document,
    indexing: Option<&str>,
    query: Option<&str>,
    stdin: &mut dyn FnMut() -> Result<String, String>,
) -> Result<Document, String> {
    let mut out = body.clone();
    if let Some(f) = indexing {
        out.push("indexingKey", key_from(f, stdin)?);
    }
    if let Some(f) = query {
        out.push("queryKey", key_from(f, stdin)?);
    }
    Ok(out)
}

/// A line of the standard input.
fn stdin_line() -> Result<String, String> {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|e| format!("the standard input: {e}"))?;
    Ok(line)
}

/// `%XX` of a path component back to its text.
fn decode_component(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The tenant a body names with `$tenant`, and the body without it.
fn tenant_of(body: Document) -> Result<(Option<String>, Document), AdminError> {
    match body.get(TENANT_ARGUMENT) {
        None => Ok((None, body)),
        Some(Value::String(t)) => {
            let t = t.clone();
            let mut rest = body;
            rest.remove(TENANT_ARGUMENT);
            Ok((Some(t), rest))
        }
        Some(_) => Err(AdminError::bad(format!("{TENANT_ARGUMENT} must be a string"))),
    }
}

/// The route of the port for `path`, if it is one of the providers', run for `caller`.
pub fn route(
    path: &str,
    req: &HttpRequest,
    b: &dyn AdminBackend,
    caller: Option<&teseladb_auth::users::UserName>,
) -> Option<HttpResponse> {
    let tenant = req.param("tenant");
    if path == PROVIDERS {
        return Some(match req.method {
            Method::Get => {
                let cmd = Document::new().with(GET_EMBEDDING_PROVIDER, 1);
                json(b.embedding_providers(&cmd, tenant, caller))
            }
            Method::Post => HttpResponse::text(405, ""),
        });
    }
    let rest = path.strip_prefix(PROVIDERS)?.strip_prefix('/')?;
    let (name, clear) = match rest.rsplit_once('/') {
        Some((name, CLEAR)) => (name, true),
        Some(_) => return Some(HttpResponse::text(404, "")),
        None => (rest, false),
    };
    let Some(name) = decode_component(name) else {
        return Some(json(Err(AdminError::bad(format!("not a provider name: {name}")))));
    };
    Some(match (req.method, clear) {
        (Method::Get, false) => {
            let cmd = Document::new().with(GET_EMBEDDING_PROVIDER, 1).with("name", name);
            json(b.embedding_providers(&cmd, tenant, caller))
        }
        (Method::Post, _) => json(body_doc(req).and_then(|body| {
            let (named, body) = tenant_of(body.unwrap_or_default())?;
            let mut cmd = Document::new().with(SET_EMBEDDING_PROVIDER, name.as_str());
            if clear {
                cmd.push("clear", true);
            } else {
                for (k, v) in body.iter() {
                    cmd.push(k, v.clone());
                }
            }
            b.embedding_providers(&cmd, named.as_deref(), caller)
        })),
        (Method::Get, true) => HttpResponse::text(405, ""),
    })
}

/// Runs `p` against the node of `o`: the exit code of `teseladb admin`.
pub fn run(o: &AdminOpts, p: &ProviderAction, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    run_with(o, p, out, err, &mut stdin_line)
}

/// [`run`] with the standard input's lines from `stdin`.
pub fn run_with(
    o: &AdminOpts,
    p: &ProviderAction,
    out: &mut dyn Write,
    err: &mut dyn Write,
    stdin: &mut dyn FnMut() -> Result<String, String>,
) -> i32 {
    let fail = |err: &mut dyn Write, msg: &str| {
        let _ = writeln!(err, "teseladb admin: {msg}");
        1
    };
    let tls = match o.tls.client() {
        Ok(t) => t,
        Err(e) => return fail(err, &e),
    };
    let send = |method: Method, target: &str, body: &[u8]| -> Result<Document, String> {
        let (status, answer) =
            crate::admin_http::request_with(&o.node, tls.clone(), method, target, body)
                .map_err(|e| format!("cannot reach {}: {e}", o.node))?;
        let doc = teseladb_rest::media::decode(&answer, teseladb_rest::media::Format::Relaxed)
            .map_err(|e| format!("the answer is not Extended JSON: {e:?}"))?;
        if status != 200 {
            return Err(match doc.get("error") {
                Some(Value::String(m)) => m.clone(),
                _ => format!("HTTP {status}"),
            });
        }
        Ok(doc)
    };
    let encode = |d: &Document| {
        teseladb_rest::media::encode(d, teseladb_rest::media::Format::Relaxed)
            .map_err(|e| format!("{e:?}"))
    };
    let with_tenant = |mut d: Document, tenant: &Option<String>| {
        if let Some(t) = tenant {
            d.push(TENANT_ARGUMENT, t.as_str());
        }
        d
    };
    let done = match p {
        ProviderAction::Show { tenant, name } => {
            let mut target = match name {
                Some(n) => format!("{PROVIDERS}/{}", component(n)),
                None => PROVIDERS.to_owned(),
            };
            if let Some(t) = tenant {
                target.push_str(&format!("?tenant={}", component(t)));
            }
            send(Method::Get, &target, b"")
        }
        ProviderAction::Clear { tenant, name } => {
            let body = encode(&with_tenant(Document::new(), tenant));
            body.and_then(|b| {
                send(Method::Post, &format!("{PROVIDERS}/{}/{CLEAR}", component(name)), &b)
            })
        }
        ProviderAction::Set { tenant, name, body, indexing_key_file, query_key_file } => {
            read_keys(&body.0, indexing_key_file.as_deref(), query_key_file.as_deref(), stdin)
                .and_then(|b| encode(&with_tenant(b, tenant)))
                .and_then(|b| send(Method::Post, &format!("{PROVIDERS}/{}", component(name)), &b))
        }
    };
    match done {
        Ok(doc) if o.json => {
            let _ = out.write_all(&encode(&doc).unwrap_or_default());
            let _ = writeln!(out);
            0
        }
        Ok(doc) => {
            let _ = out.write_all(text(p, &doc).as_bytes());
            0
        }
        Err(e) => fail(err, &e),
    }
}

/// The answer to `p` as text: a line per provider, never a key, or what changed.
#[must_use]
pub fn text(p: &ProviderAction, doc: &Document) -> String {
    let show =
        |d: &Document, f: &str| d.get(f).map_or_else(String::new, teseladb_wire::commands::display);
    let field = |d: &Document, f: &str| match d.get(f) {
        Some(Value::String(s)) => s.clone(),
        _ => show(d, f),
    };
    match p {
        ProviderAction::Show { .. } => {
            let Some(Value::Array(list)) = doc.get("providers") else { return String::new() };
            let mut out = String::new();
            for d in list.iter().filter_map(|v| match v {
                Value::Document(d) => Some(d),
                _ => None,
            }) {
                let models = match d.get("models") {
                    Some(Value::Array(m)) => m
                        .iter()
                        .filter_map(|m| match m {
                            Value::Document(m) => Some(field(m, "name")),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(","),
                    _ => String::new(),
                };
                out.push_str(&format!(
                    "{}\t{}\t{}\tmodels={}\tversion={}\tindexingKeySet={}\tqueryKeySet={}\n",
                    field(d, "name"),
                    field(d, "api"),
                    field(d, "endpoint"),
                    models,
                    show(d, "version"),
                    show(d, "indexingKeySet"),
                    show(d, "queryKeySet"),
                ));
            }
            out
        }
        ProviderAction::Set { name, .. } => format!("embedding provider {name} set\n"),
        ProviderAction::Clear { name, .. } => format!("embedding provider {name} cleared\n"),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn opts(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    fn the_subcommands_parse_and_refuse_what_does_not_go() {
        let set = parse(
            &["embedding", "provider", "set"],
            &opts(&[
                ("name", "remote"),
                ("api", "plain-api"),
                ("endpoint", "https://e.example.net"),
                ("model", "m1:1024:256,512"),
                ("model", "m2:8"),
                ("rerank-model", "r1"),
                ("indexing-key-file", "/k1"),
                ("tenant", "acme"),
            ]),
        );
        let Some(Ok(ProviderAction::Set { tenant, name, body, indexing_key_file, query_key_file })) =
            set
        else {
            panic!("{set:?}")
        };
        assert_eq!((tenant.as_deref(), name.as_str()), (Some("acme"), "remote"));
        assert_eq!((indexing_key_file.as_deref(), query_key_file), (Some("/k1"), None));
        let body = body.0;
        let Some(Value::Array(models)) = body.get("models") else { panic!("{body:?}") };
        assert_eq!(models.len(), 2);
        let Value::Document(first) = &models[0] else { panic!() };
        assert_eq!(
            first.get("matryoshkaDimensions"),
            Some(&Value::Array(vec![Value::Int64(256), Value::Int64(512)]))
        );
        assert!(body.get("indexingKey").is_none(), "no key from the command line");
        assert!(
            parse(&["embedding", "provider", "set"], &opts(&[("name", "r")])).unwrap().is_err()
        );
        let bad_model = opts(&[("name", "r"), ("api", "a"), ("endpoint", "e"), ("model", "m")]);
        assert!(parse(&["embedding", "provider", "set"], &bad_model).unwrap().is_err());
        // A key itself is no option.
        let key = opts(&[("name", "r"), ("api", "a"), ("endpoint", "e"), ("indexing-key", "x")]);
        assert!(parse(&["embedding", "provider", "set"], &key).unwrap().is_err());
        assert_eq!(
            parse(&["embedding", "provider", "show"], &[]),
            Some(Ok(ProviderAction::Show { tenant: None, name: None }))
        );
        assert_eq!(
            parse(&["embedding", "provider", "clear"], &opts(&[("name", "r")])),
            Some(Ok(ProviderAction::Clear { tenant: None, name: "r".into() }))
        );
        assert!(parse(&["embedding", "provider", "clear"], &[]).unwrap().is_err());
        assert!(parse(&["embedding", "provider", "rename"], &[]).unwrap().is_err());
        assert_eq!(parse(&["model", "list"], &[]), None);
    }

    #[test]
    fn the_keys_come_from_files_or_the_standard_input_line_by_line() {
        let dir =
            std::env::temp_dir().join(format!("teseladb-provider-keys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("indexing");
        let made: String = (0..32u8).map(|i| char::from(b'a' + i % 26)).collect();
        std::fs::write(&file, format!("{made}\n")).unwrap();
        let mut lines = vec!["second-line\n".to_owned(), "first-line\n".to_owned()];
        let mut stdin = || lines.pop().ok_or_else(|| "no more lines".to_owned());
        let body = Document::new().with("api", "a");
        let f = file.to_str().unwrap();
        let b = read_keys(&body, Some(f), Some(STDIN), &mut stdin).unwrap();
        assert_eq!(b.get("indexingKey"), Some(&Value::from(made.as_str())));
        assert_eq!(b.get("queryKey"), Some(&Value::from("first-line")));
        let mut lines = vec!["q\n".to_owned(), "i\n".to_owned()];
        let mut stdin = || lines.pop().ok_or_else(|| "no more lines".to_owned());
        let b = read_keys(&body, Some(STDIN), Some(STDIN), &mut stdin).unwrap();
        assert_eq!(
            (b.get("indexingKey"), b.get("queryKey")),
            (Some(&Value::from("i")), Some(&Value::from("q")))
        );
        let empty = dir.join("empty");
        std::fs::write(&empty, "\n").unwrap();
        let mut none = || Err("no input".to_owned());
        assert!(read_keys(&body, Some(empty.to_str().unwrap()), None, &mut none).is_err());
        assert!(read_keys(&body, Some("/no/such/file"), None, &mut none).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_list_shows_a_line_per_provider_without_keys() {
        let p = Document::new()
            .with("name", "remote")
            .with("api", "a")
            .with("endpoint", "https://e.example.net")
            .with("models", Value::Array(vec![Value::Document(Document::new().with("name", "m1"))]))
            .with("version", 3_i64)
            .with("indexingKeySet", true)
            .with("queryKeySet", false);
        let d = Document::new().with("providers", Value::Array(vec![Value::Document(p)]));
        let t = text(&ProviderAction::Show { tenant: None, name: None }, &d);
        assert_eq!(
            t,
            "remote\ta\thttps://e.example.net\tmodels=m1\tversion=3\tindexingKeySet=true\tqueryKeySet=false\n"
        );
        let clear = ProviderAction::Clear { tenant: None, name: "remote".into() };
        assert_eq!(text(&clear, &Document::new()), "embedding provider remote cleared\n");
        assert_eq!(decode_component("a%2Fb"), Some("a/b".into()));
    }
}

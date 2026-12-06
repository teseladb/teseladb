//! `teseladb admin model list|load|drop` (026 FR-014, FR-101; 007 `contracts/admin-cli.md`): the routes of the
//! administration port under [`MODELS`], which run the commands of
//! [`teseladb_wire::commands::embedding_models`], and the command line's part.
//!
//! `load <file>` sends a model file by portions of [`PORTION`] bytes, whose request stays under the port's 1 MiB body
//! cap once its data is Extended JSON base64; it starts at offset 0 and follows the `nextOffset` of each answer, so a
//! load an earlier run left half done goes on where it stopped. `load <name> --from <dir>` first converts the
//! originals of a model of the closed list in the folder, on this machine, and sends the result only if its SHA-256 is
//! the one of the list the binary carries ([`crate::admin_model_import::convert_listed`]). `load --from-onnx` imports
//! a model of the user's own on this machine and sends the model file that results; `import` writes it to `--out` and
//! says its SHA-256 and its declared memory. Nothing is downloaded.

use std::io::Write;

use teseladb_bson::{Document, Value};
use teseladb_wire::commands::embedding_models::{
    DROP_EMBEDDING_MODEL, LIST_EMBEDDING_MODELS, LOAD_EMBEDDING_MODEL,
};

use crate::admin::{AdminBackend, AdminError, AdminOpts, body_doc, component, json};
use crate::admin_http::{HttpRequest, HttpResponse, Method};
use crate::admin_model_import::{
    FROM_ONNX, FROM_SAFETENSORS, ImportRequest, NORMALIZE, VALUE_OPTIONS, import, request,
};

/// `GET`: the catalog; `POST /admin/models/load` with a portion, and `POST /admin/models/<name>/drop`.
pub const MODELS: &str = "/admin/models";
/// Path of a portion.
pub const LOAD: &str = "load";
/// Last part of the path that drops a model.
pub const DROP: &str = "drop";
/// Bytes of a portion: 512 KiB, 683 KiB of base64, under the 1 MiB of the port's body.
pub const PORTION: usize = 512 * 1024;
// The portion's base64 and the fields around it fit in a request of the port.
const _: () = assert!(PORTION.div_ceil(3) * 4 + 1024 < crate::admin_http::MAX_BODY);

/// What `teseladb admin model` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelAction {
    /// `model list`.
    List,
    /// `model load <file>`.
    Load(String),
    /// `model load <name> --from <dir>`: a model of the closed list from its originals.
    Convert {
        /// The model's name.
        name: String,
        /// The folder of its originals.
        from: String,
    },
    /// `model load --from-onnx <file>` with the options of the import: imports, then sends.
    LoadImport(Box<ImportRequest>),
    /// `model import … --out <file>`: imports and writes the model file.
    Import {
        /// What is imported, with its options.
        request: Box<ImportRequest>,
        /// The model file written.
        out: String,
    },
    /// `model drop <name>`.
    Drop(String),
}

/// The options of an import, `--name` and the source of `model load` or, with `out`, of `model import`.
fn import_options(out: bool) -> Vec<&'static str> {
    let mut all: Vec<&str> = VALUE_OPTIONS.to_vec();
    all.extend([NORMALIZE, "name"]);
    if out {
        all.push("out");
    } else {
        all.retain(|o| *o != FROM_SAFETENSORS);
    }
    all
}

/// The words and options of `teseladb admin` that name a `model` subcommand.
pub fn parse(words: &[&str], opts: &[(String, String)]) -> Option<Result<ModelAction, String>> {
    let one = |n: &str| opts.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
    let allow = |allowed: &[&str]| match opts.iter().find(|(k, _)| !allowed.contains(&k.as_str())) {
        Some((k, _)) => Err(format!("--{k} does not go with this subcommand")),
        None => Ok(()),
    };
    Some(match words {
        ["model", "list"] => allow(&[]).map(|()| ModelAction::List),
        ["model", "drop", name] => allow(&[]).map(|()| ModelAction::Drop((*name).to_owned())),
        ["model", "load"] => allow(&import_options(false)).and_then(|()| match one(FROM_ONNX) {
            Some(_) => request(opts).map(|r| ModelAction::LoadImport(Box::new(r))),
            None => {
                Err("model load takes a model file, a name of the list with --from, or --from-onnx"
                    .to_owned())
            }
        }),
        ["model", "import"] => allow(&import_options(true)).and_then(|()| {
            let out = one("out").ok_or("model import needs --out <file>")?;
            Ok(ModelAction::Import { request: Box::new(request(opts)?), out })
        }),
        ["model", "load", what] => allow(&["from"]).map(|()| match one("from") {
            Some(from) => ModelAction::Convert { name: (*what).to_owned(), from },
            None => ModelAction::Load((*what).to_owned()),
        }),
        _ => return None,
    })
}

/// `%XX` of a path component back to its bytes.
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

/// The route of the port for `path`, if it is one of the models', run for `caller`.
pub fn route(
    path: &str,
    req: &HttpRequest,
    b: &dyn AdminBackend,
    caller: Option<&teseladb_auth::users::UserName>,
) -> Option<HttpResponse> {
    if path == MODELS {
        return Some(match req.method {
            Method::Get => {
                json(b.embedding_models(&Document::new().with(LIST_EMBEDDING_MODELS, 1), caller))
            }
            Method::Post => HttpResponse::text(405, ""),
        });
    }
    let rest = path.strip_prefix(MODELS)?.strip_prefix('/')?;
    Some(match (req.method, rest.rsplit_once('/')) {
        (Method::Post, None) if rest == LOAD => {
            json(load_command(req).and_then(|cmd| b.embedding_models(&cmd, caller)))
        }
        (Method::Post, Some((name, DROP))) => match decode_component(name) {
            Some(name) => {
                json(b.embedding_models(&Document::new().with(DROP_EMBEDDING_MODEL, name), caller))
            }
            None => json(Err(AdminError::bad(format!("not a model name: {name}")))),
        },
        (Method::Get, _) => HttpResponse::text(405, ""),
        (Method::Post, _) => HttpResponse::text(404, ""),
    })
}

/// `loadEmbeddingModel` from the body `{name, offset, totalBytes, sha256, memoryBytes, data}`.
fn load_command(req: &HttpRequest) -> Result<Document, AdminError> {
    let body = body_doc(req)?.ok_or_else(|| AdminError::bad("the portion is missing"))?;
    let Some(Value::String(name)) = body.get("name") else {
        return Err(AdminError::bad("name must be a string"));
    };
    let mut cmd = Document::new().with(LOAD_EMBEDDING_MODEL, name.as_str());
    for (k, v) in body.iter().filter(|(k, _)| *k != "name") {
        cmd.push(k, v.clone());
    }
    Ok(cmd)
}

/// The memory a model file declares (the file's length with `static`, its descriptor's bound with `graph`), its
/// name and its SHA-256, read outside the node.
fn file_facts(file: &[u8]) -> Result<(String, u64, [u8; 32]), String> {
    let entry =
        crate::embed_models::entry_of(file).map_err(|e| format!("not a model file: {e}"))?;
    Ok((entry.name, entry.memory_bytes, entry.sha256))
}

/// The body of the portion of `file` at `offset`.
fn portion_body(
    name: &str,
    file: &[u8],
    sha: &[u8; 32],
    memory: u64,
    offset: usize,
) -> Result<Vec<u8>, String> {
    let end = (offset + PORTION).min(file.len());
    let long = |n: usize| Value::Int64(i64::try_from(n).unwrap_or(i64::MAX));
    let d = Document::new()
        .with("name", name)
        .with("offset", long(offset))
        .with("totalBytes", long(file.len()))
        .with("sha256", Value::Binary { subtype: 0, bytes: sha.to_vec() })
        .with("memoryBytes", Value::Int64(i64::try_from(memory).unwrap_or(i64::MAX)))
        .with("data", Value::Binary { subtype: 0, bytes: file[offset..end].to_vec() });
    teseladb_rest::media::encode(&d, teseladb_rest::media::Format::Relaxed)
        .map_err(|e| format!("{e:?}"))
}

/// Runs `m` against the node of `o`: the exit code of `teseladb admin`.
pub fn run(o: &AdminOpts, m: &ModelAction, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let fail = |err: &mut dyn Write, msg: &str| {
        let _ = writeln!(err, "teseladb admin: {msg}");
        1
    };
    // An import alone runs on this machine and asks nothing of the node.
    if let ModelAction::Import { request, out: path } = m {
        return match import_to(request, path) {
            Ok(doc) => answer(o, m, &doc, out, err),
            Err(e) => fail(err, &e),
        };
    }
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
    let done = match m {
        ModelAction::List => send(Method::Get, MODELS, b""),
        ModelAction::Drop(name) => {
            send(Method::Post, &format!("{MODELS}/{}/{DROP}", component(name)), b"")
        }
        ModelAction::Load(path) => {
            std::fs::read(path).map_err(|e| format!("{path}: {e}")).and_then(|f| load(&f, &send))
        }
        ModelAction::Convert { name, from } => crate::admin_model_import::convert_listed(
            name,
            std::path::Path::new(from),
            crate::admin_model_import::CLOSED_LIST,
        )
        .and_then(|imported| load(&imported.file, &send)),
        ModelAction::LoadImport(request) => import(request).and_then(|imported| {
            warn(err, &imported.warnings);
            load(&imported.file, &send)
        }),
        // Answered above, without the node.
        ModelAction::Import { .. } => Err("an import asks nothing of the node".to_owned()),
    };
    match done {
        Ok(doc) => answer(o, m, &doc, out, err),
        Err(e) => fail(err, &e),
    }
}

/// Writes the answer `doc` to `m` as Extended JSON or as text; the exit code.
fn answer(
    o: &AdminOpts,
    m: &ModelAction,
    doc: &Document,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let written = if o.json {
        let encoded = teseladb_rest::media::encode(doc, teseladb_rest::media::Format::Relaxed)
            .unwrap_or_default();
        out.write_all(&encoded).and_then(|()| writeln!(out))
    } else {
        out.write_all(text(m, Some(doc)).as_bytes())
    };
    match written {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "teseladb admin: {e}");
            1
        }
    }
}

/// What the importer changed that whoever imports should know, on the error output.
fn warn(err: &mut dyn Write, warnings: &[String]) {
    for w in warnings {
        let _ = writeln!(err, "teseladb admin: warning: {w}");
    }
}

/// Imports `request` and writes the model file to `path`: its SHA-256, the memory it declares and the file.
fn import_to(request: &ImportRequest, path: &str) -> Result<Document, String> {
    let imported = import(request)?;
    std::fs::write(path, &imported.file).map_err(|e| format!("{path}: {e}"))?;
    let warnings = imported.warnings.iter().map(|w| Value::String(w.clone())).collect();
    Ok(Document::new()
        .with("sha256", teseladb_wire::commands::embedding_models::hex(&imported.sha256))
        .with("memoryBytes", Value::Int64(i64::try_from(imported.memory_bytes).unwrap_or(i64::MAX)))
        .with("out", path)
        .with("warnings", Value::Array(warnings)))
}

/// Sends the model file `file` by portions, from offset 0 and then where each answer says.
fn load(
    file: &[u8],
    send: &dyn Fn(Method, &str, &[u8]) -> Result<Document, String>,
) -> Result<Document, String> {
    let (name, memory, sha) = file_facts(file)?;
    let target = format!("{MODELS}/{LOAD}");
    let mut at = 0usize;
    loop {
        let doc = send(Method::Post, &target, &portion_body(&name, file, &sha, memory, at)?)?;
        let next = match doc.get("nextOffset") {
            Some(Value::Int64(n)) => usize::try_from(*n).unwrap_or(usize::MAX),
            Some(Value::Int32(n)) => usize::try_from(*n).unwrap_or(usize::MAX),
            _ => return Err("the answer has no nextOffset".to_owned()),
        };
        if next >= file.len() {
            return Ok(doc);
        }
        at = next;
    }
}

/// The answer to `m` as text: a line per model and per load in progress, or what changed.
pub fn text(m: &ModelAction, doc: Option<&Document>) -> String {
    let show =
        |d: &Document, f: &str| d.get(f).map_or_else(String::new, teseladb_wire::commands::display);
    let field = |d: &Document, f: &str| match d.get(f) {
        Some(Value::String(s)) => s.clone(),
        _ => show(d, f),
    };
    let docs = |f: &str| match doc.and_then(|d| d.get(f)) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::Document(d) => Some(d.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    match m {
        ModelAction::List => {
            let mut out = String::new();
            for d in docs("models") {
                out.push_str(&format!(
                    "{}\t{}\t{}\t{}\tmemoryBytes={}\tmissingOn={}\n",
                    field(&d, "name"),
                    show(&d, "version"),
                    field(&d, "state"),
                    field(&d, "source"),
                    show(&d, "memoryBytes"),
                    show(&d, "missingOn"),
                ));
            }
            for d in docs("loads") {
                out.push_str(&format!(
                    "load\t{}\t{}/{}\n",
                    field(&d, "name"),
                    show(&d, "receivedBytes"),
                    show(&d, "totalBytes")
                ));
            }
            out
        }
        ModelAction::Import { .. } => doc.map_or_else(String::new, |d| {
            let mut out = format!(
                "sha256\t{}\nmemoryBytes\t{}\n",
                field(d, "sha256"),
                show(d, "memoryBytes")
            );
            if let Some(Value::Array(warnings)) = d.get("warnings") {
                for w in warnings.iter().filter_map(|w| match w {
                    Value::String(s) => Some(s),
                    _ => None,
                }) {
                    out.push_str(&format!("warning\t{w}\n"));
                }
            }
            out
        }),
        ModelAction::Load(_) | ModelAction::Convert { .. } | ModelAction::LoadImport(_) => doc
            .map_or_else(String::new, |d| {
                format!("model {} {}\n", field(d, "name"), field(d, "state"))
            }),
        ModelAction::Drop(name) => format!("model {name} dropped\n"),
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
        assert_eq!(parse(&["model", "list"], &[]), Some(Ok(ModelAction::List)));
        assert_eq!(
            parse(&["model", "load", "m.tmodel"], &[]),
            Some(Ok(ModelAction::Load("m.tmodel".into())))
        );
        let from = parse(&["model", "load", "teseladb/static-en-1"], &opts(&[("from", "/o")]));
        assert_eq!(
            from,
            Some(Ok(ModelAction::Convert {
                name: "teseladb/static-en-1".into(),
                from: "/o".into()
            }))
        );
        let own = [("from-onnx", "m.onnx"), ("name", "acme/m"), ("license", "MIT")];
        let Some(Ok(ModelAction::LoadImport(r))) = parse(&["model", "load"], &opts(&own)) else {
            panic!("load --from-onnx")
        };
        assert_eq!((r.options.name.as_str(), r.options.license.as_str()), ("acme/m", "MIT"));
        let Some(Ok(ModelAction::Import { out, .. })) =
            parse(&["model", "import"], &opts(&[&own[..], &[("out", "m.tmodel")]].concat()))
        else {
            panic!("import --out")
        };
        assert_eq!(out, "m.tmodel");
        assert!(parse(&["model", "import"], &opts(&own)).unwrap().is_err(), "--out is needed");
        let safetensors = [("from-safetensors", "d"), ("name", "acme/m"), ("license", "MIT")];
        assert!(parse(&["model", "load"], &opts(&safetensors)).unwrap().is_err());
        assert_eq!(
            parse(&["model", "drop", "acme/m"], &[]),
            Some(Ok(ModelAction::Drop("acme/m".into())))
        );
        assert!(parse(&["model", "load"], &[]).unwrap().is_err());
        assert!(parse(&["model", "list"], &opts(&[("from", "x")])).unwrap().is_err());
        assert_eq!(parse(&["model", "rename"], &[]), None);
        assert_eq!(decode_component("acme%2Fm"), Some("acme/m".into()));
        assert_eq!(decode_component("bad%G1"), None);
    }

    #[test]
    fn a_portion_fits_in_the_body_of_the_port() {
        let file = vec![0xA5u8; PORTION + 10];
        let body = portion_body("acme/m", &file, &[1; 32], 7, 0).unwrap();
        assert!(body.len() < crate::admin_http::MAX_BODY, "{}", body.len());
        let d = teseladb_rest::media::decode(&body, teseladb_rest::media::Format::Relaxed).unwrap();
        let Some(Value::Binary { bytes, .. }) = d.get("data") else { panic!("{d:?}") };
        assert_eq!(bytes.len(), PORTION);
        let last = portion_body("acme/m", &file, &[1; 32], 7, PORTION).unwrap();
        let d = teseladb_rest::media::decode(&last, teseladb_rest::media::Format::Relaxed).unwrap();
        let Some(Value::Binary { bytes, .. }) = d.get("data") else { panic!("{d:?}") };
        assert_eq!(bytes.len(), 10);
    }

    #[test]
    fn the_list_shows_a_line_per_model_and_per_load() {
        let model = Document::new()
            .with("name", "acme/m")
            .with("version", 1_i64)
            .with("state", "READY")
            .with("source", "custom")
            .with("memoryBytes", 100_i64)
            .with("missingOn", Value::Array(vec![]));
        let load = Document::new()
            .with("name", "acme/n")
            .with("receivedBytes", 5_i64)
            .with("totalBytes", 9_i64);
        let d = Document::new()
            .with("models", Value::Array(vec![Value::Document(model)]))
            .with("loads", Value::Array(vec![Value::Document(load)]));
        let t = text(&ModelAction::List, Some(&d));
        assert!(t.starts_with("acme/m\t1\tREADY\tcustom\tmemoryBytes=100\t"), "{t}");
        assert!(t.ends_with("load\tacme/n\t5/9\n"), "{t}");
        assert_eq!(text(&ModelAction::Drop("acme/m".into()), None), "model acme/m dropped\n");
    }
}

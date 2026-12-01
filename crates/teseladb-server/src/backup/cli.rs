//! `teseladb admin backup` and `restore`: the command line's side of a backup and a restore, which asks the admin
//! port and writes or reads the backup's directory, and what it shows of each.

use std::fmt::Write as _;

use super::*;

/// The CLI's side: `backup` writes the backup of the node's cluster into `out`.
pub struct Cli<'a> {
    /// What to call the node with.
    pub call: &'a dyn Fn(Method, &str, &[u8]) -> Result<Document, String>,
    /// How long it waits for an export or an ingestion ([`WAIT`]).
    pub wait: Duration,
}

pub(super) fn sizes_of(d: &Document) -> Vec<u64> {
    match d.get("sizes") {
        Some(Value::Array(a)) => {
            a.iter().filter_map(|v| int(Some(v))).filter_map(|n| u64::try_from(n).ok()).collect()
        }
        _ => Vec::new(),
    }
}

impl Cli<'_> {
    fn post(&self, target: &str, body: &Document) -> Result<Document, String> {
        let body = teseladb_rest::media::encode(body, teseladb_rest::media::Format::Relaxed)
            .map_err(debug_text)?;
        (self.call)(Method::Post, target, &body)
    }

    /// Writes the backup at `at` (`None`: now) into `out`; the manifest's document.
    pub fn backup(&self, at: Option<&str>, out: &Path) -> Result<Document, String> {
        let target = match at {
            None | Some("now") => BACKUP.to_owned(),
            Some(t) => format!("{BACKUP}?at={}", mark_text(parse_mark(t)?)),
        };
        let mut manifest = (self.call)(Method::Post, &target, b"")?;
        let at = timestamp(manifest.get("at")).ok_or("the node's answer has no mark")?;
        let Some(Value::Array(ranges)) = manifest.get("ranges").cloned() else {
            return Err("the node's answer has no ranges".to_owned());
        };
        let mut with_files = Vec::new();
        for r in ranges {
            let Value::Document(mut r) = r else { continue };
            let range = int(r.get("range")).ok_or("a range without its number")?;
            let files = self.fetch_range(range, at, out)?;
            r.insert("files", Value::Array(files));
            with_files.push(Value::Document(r));
        }
        manifest.insert("ranges", Value::Array(with_files));
        let bytes = manifest.to_bytes().map_err(debug_text)?;
        std::fs::write(out.join(MANIFEST), bytes).map_err(|e| format!("{MANIFEST}: {e}"))?;
        Ok(manifest)
    }

    /// Fetches every file of range `range` at `at` into `out/ranges/<range>/`.
    fn fetch_range(&self, range: i64, at: Hlc, out: &Path) -> Result<Vec<Value>, String> {
        let dir = PathBuf::from("ranges").join(range.to_string());
        std::fs::create_dir_all(out.join(&dir)).map_err(|e| format!("{}: {e}", dir.display()))?;
        let piece = |file: usize, offset: u64| {
            let t = format!("{BACKUP}/{range}/{file}?at={}&offset={offset}", mark_text(at));
            (self.call)(Method::Get, &t, b"")
        };
        // The first piece waits for the export.
        let until = Instant::now() + self.wait;
        let first = loop {
            let d = piece(0, 0)?;
            if d.get("ready") == Some(&Value::Boolean(true)) {
                break d;
            }
            if Instant::now() >= until {
                return Err(format!("range {range} did not export its data in time"));
            }
            std::thread::sleep(PAUSE);
        };
        let sizes = sizes_of(&first);
        let mut files = Vec::new();
        let mut next = Some(first);
        for (n, size) in sizes.iter().enumerate() {
            let name = dir.join(format!("{n:06}.sst"));
            let mut bytes = Vec::new();
            while (bytes.len() as u64) < *size {
                let d = match next.take() {
                    Some(d) => d,
                    None => piece(n, bytes.len() as u64)?,
                };
                let data = binary(d.get("data")).ok_or("a piece without data")?;
                if data.is_empty() {
                    return Err(format!("range {range} sent an empty piece"));
                }
                bytes.extend_from_slice(&data);
            }
            std::fs::write(out.join(&name), &bytes)
                .map_err(|e| format!("{}: {e}", name.display()))?;
            files.push(Value::Document(
                Document::new()
                    .with("name", name.to_string_lossy().into_owned())
                    .with("size", Value::Int64(i64::try_from(bytes.len()).unwrap_or(i64::MAX)))
                    .with("sha256", hex(&teseladb_hash::sha256(&bytes))),
            ));
        }
        Ok(files)
    }

    /// Restores the backup in `from` into the node's cluster, which must be empty, keeping the
    /// cluster's own audit, HTTP and MCP parameters.
    pub fn restore(&self, from: &Path) -> Result<(), String> {
        self.restore_with(from, false).map(|_| ())
    }

    /// Restores the backup in `from` into the node's cluster, which must be empty, with its
    /// audit, HTTP and MCP parameters too when `security_parameters` (025 lane R47); the names
    /// of those the cluster kept its own of.
    pub fn restore_with(
        &self,
        from: &Path,
        security_parameters: bool,
    ) -> Result<Vec<String>, String> {
        let bytes = std::fs::read(from.join(MANIFEST)).map_err(|e| format!("{MANIFEST}: {e}"))?;
        let raw =
            RawDoc::from_bytes(&bytes).map_err(|e| format!("{MANIFEST} does not read: {e:?}"))?;
        let manifest = Document::from(raw);
        if int(manifest.get("format")) != Some(i64::from(FORMAT)) {
            return Err(format!("{MANIFEST}: not a backup of format {FORMAT}"));
        }
        let at = manifest.get("at").cloned().ok_or("the manifest has no mark")?;
        let catalog = binary(manifest.get("catalog")).ok_or("the manifest has no catalog")?;
        // Every file is checked before anything changes.
        let mut files = Vec::new();
        let Some(Value::Array(ranges)) = manifest.get("ranges") else {
            return Err("the manifest has no ranges".to_owned());
        };
        for r in ranges {
            let Value::Document(r) = r else { continue };
            let Some(Value::Array(list)) = r.get("files") else { continue };
            for f in list {
                let Value::Document(f) = f else { continue };
                let Some(Value::String(name)) = f.get("name") else {
                    return Err("a file of the manifest has no name".to_owned());
                };
                let data = std::fs::read(from.join(name)).map_err(|e| format!("{name}: {e}"))?;
                let sum = hex(&teseladb_hash::sha256(&data));
                if f.get("sha256") != Some(&Value::String(sum)) {
                    return Err(format!("{name}: its SHA-256 is not the manifest's"));
                }
                files.push(data);
            }
        }
        // The column pieces the files may carry, which every node of the cluster must read.
        let mut prepare = Document::new();
        if let Some(columns) = manifest.get(COLUMNS) {
            prepare.push(COLUMNS, columns.clone());
        }
        let prepared = self.post(&format!("{RESTORE}/prepare"), &prepare)?;
        let range = int(prepared.get("range")).ok_or("the node named no range")?;
        let nodes: Vec<i64> = match prepared.get("nodes") {
            Some(Value::Array(a)) => a.iter().filter_map(|v| int(Some(v))).collect(),
            _ => Vec::new(),
        };
        // A backup of no data leaves nothing to ingest.
        if !files.is_empty() {
            for node in &nodes {
                self.load((range, *node), &files, &at)?;
            }
        }
        let finish = Document::new()
            .with("catalog", Value::Binary { subtype: 0, bytes: catalog })
            .with(SECURITY_PARAMETERS_FIELD, security_parameters);
        let done = self.post(&format!("{RESTORE}/finish"), &finish)?;
        Ok(match done.get(KEPT_PARAMETERS) {
            Some(Value::Array(names)) => names
                .iter()
                .filter_map(|n| match n {
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        })
    }

    /// Sends the files to the replica of `range` on `node` and has them ingested, from the first
    /// piece again while [`Cli::wait`] lasts if a step fails: a replica just added may not have
    /// opened the range yet, and one whose core started again lost the pieces it had.
    fn load(&self, (range, node): (i64, i64), files: &[Vec<u8>], at: &Value) -> Result<(), String> {
        let until = Instant::now() + self.wait;
        loop {
            match self.load_once((range, node), files, at, until) {
                Err(_) if Instant::now() < until => std::thread::sleep(PAUSE),
                done => return done,
            }
        }
    }

    fn load_once(
        &self,
        (range, node): (i64, i64),
        files: &[Vec<u8>],
        at: &Value,
        until: Instant,
    ) -> Result<(), String> {
        for (n, data) in files.iter().enumerate() {
            let mut offset = 0;
            // An empty file still sends its one piece, so that the replica knows it.
            loop {
                let end = (offset + RESTORE_PIECE).min(data.len());
                let piece = Document::new()
                    .with("data", Value::Binary { subtype: 0, bytes: data[offset..end].to_vec() });
                self.post(&format!("{RESTORE}/{range}/{node}/{n}?offset={offset}"), &piece)?;
                offset = end;
                if offset >= data.len() {
                    break;
                }
            }
        }
        let count = i64::try_from(files.len()).unwrap_or(i64::MAX);
        let ingest = Document::new().with("files", Value::Int64(count)).with("at", at.clone());
        loop {
            let d = self.post(&format!("{RESTORE}/{range}/{node}/ingest"), &ingest)?;
            if d.get("done") == Some(&Value::Boolean(true)) {
                return Ok(());
            }
            if Instant::now() >= until {
                return Err(format!(
                    "the replica of range {range} on node {node} did not ingest the files in time"
                ));
            }
            std::thread::sleep(PAUSE);
        }
    }
}

/// What `backup` says when it ends: the line of the text form and the document of
/// `--format json`, `{at, out}`.
pub(super) fn backed_up(at: Option<&Value>, dir: &Path) -> (String, Document) {
    let text = format!(
        "backup at {} in {}",
        at.map_or_else(String::new, teseladb_wire::commands::display),
        dir.display()
    );
    let doc = Document::new()
        .with("at", at.cloned().unwrap_or(Value::Null))
        .with("out", dir.display().to_string());
    (text, doc)
}

/// What `restore` says when it ends, keeping the cluster's own `kept` parameters: the lines of
/// the text form and the document of `--format json`, `{from, keptParameters}`.
pub(super) fn restored(dir: &Path, kept: &[String]) -> (String, Document) {
    let mut text = format!("restored from {}", dir.display());
    if !kept.is_empty() {
        let _ = write!(
            text,
            "\nkept this cluster's {} (--security-parameters restore sets the backup's)",
            kept.join(", ")
        );
    }
    let names = kept.iter().map(|n| Value::String(n.clone())).collect();
    let doc = Document::new()
        .with("from", dir.display().to_string())
        .with(KEPT_PARAMETERS, Value::Array(names));
    (text, doc)
}

/// The text form, or with `json` the document as relaxed Extended JSON, as `--format json`
/// prints every other answer (contract `admin-cli.md`).
pub(super) fn shown(json: bool, text: String, doc: &Document) -> Result<String, String> {
    if !json {
        return Ok(text);
    }
    let bytes = teseladb_rest::media::encode(doc, teseladb_rest::media::Format::Relaxed)
        .map_err(debug_text)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Runs `backup` (`Ok(out)`) or `restore` (`Err(from)`) of `teseladb admin` against the node's
/// port, with the mark of `--at`; the exit code: 0 correct, 1 error.
pub fn run(
    o: &AdminOpts,
    what: Result<&Path, &Path>,
    (at, security_parameters): (Option<&str>, bool),
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let tls = match o.tls.client() {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "teseladb admin: {e}");
            return 1;
        }
    };
    let call = |method: Method, target: &str, body: &[u8]| -> Result<Document, String> {
        let (status, answer) =
            crate::admin_http::request_with(&o.node, tls.clone(), method, target, body)
                .map_err(|e| format!("cannot reach {}: {e}", o.node))?;
        let doc = teseladb_rest::media::decode(&answer, teseladb_rest::media::Format::Relaxed)
            .map_err(|e| format!("the node's answer does not read: {e:?}"))?;
        match (status, doc.get("error")) {
            (200, _) => Ok(doc),
            (_, Some(Value::String(m))) => Err(m.clone()),
            _ => Err(format!("HTTP {status}")),
        }
    };
    let cli = Cli { call: &call, wait: WAIT };
    let done = match what {
        Ok(dir) => std::fs::create_dir_all(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))
            .and_then(|()| cli.backup(at, dir))
            .map(|m| backed_up(m.get("at"), dir)),
        Err(dir) => cli.restore_with(dir, security_parameters).map(|kept| restored(dir, &kept)),
    };
    match done.and_then(|(text, doc)| shown(o.json, text, &doc)) {
        Ok(text) => {
            let _ = writeln!(out, "{text}");
            0
        }
        Err(e) => {
            let _ = writeln!(err, "teseladb admin: {e}");
            1
        }
    }
}

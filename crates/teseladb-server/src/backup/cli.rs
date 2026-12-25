//! `teseladb admin backup` and `restore`: the side of the command line, which asks the port of a node and writes or
//! reads the directory of the backup.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use teseladb_hash::Sha256;

use super::manifest::{BackupFile, BackupRange, Manifest, OLD_MANIFEST};
use super::*;
use crate::admin::AdminOpts;

/// What a backup copies, in the order it does: the records of the transactions before the rows, so that a record that
/// is not there any more had all of its rows resolved.
const COPIED: [(&[u8], &[u8]); 2] = [(&RECORDS, &WEIGHTS), (&ROWS.0, &ROWS.1)];

/// The command line's side of a backup and a restore.
pub struct Cli<'a> {
    /// What calls the node.
    pub call: &'a dyn Fn(Method, &str, &[u8]) -> Answer,
    /// How long it waits for something that does not advance ([`WAIT`]).
    pub wait: Duration,
}

/// A range as the node shows it.
struct Shown {
    range: u64,
    interval: Interval,
    nodes: Vec<u64>,
}

/// The replica of a range on a node, and the files it gets.
struct Target<'a> {
    range: u64,
    node: u64,
    files: &'a [(PathBuf, u64)],
}

fn odd(what: &str) -> String {
    format!("the answer of the node has no {what}")
}

fn sizes(d: &Document) -> Vec<u64> {
    match d.get("sizes") {
        Some(Value::Array(a)) => {
            a.iter().filter_map(|v| whole(Some(v))).filter_map(|n| u64::try_from(n).ok()).collect()
        }
        _ => Vec::new(),
    }
}

fn is(d: &Document, name: &str) -> bool {
    d.get(name) == Some(&Value::Boolean(true))
}

fn shown_ranges(d: &Document) -> Result<Vec<Shown>, String> {
    let Some(Value::Array(all)) = d.get("ranges") else { return Err(odd("ranges")) };
    let one = |v: &Value| {
        let Value::Document(d) = v else { return None };
        let nodes = match d.get("nodes") {
            Some(Value::Array(a)) => a.iter().filter_map(|n| whole(Some(n))).collect(),
            _ => Vec::new(),
        };
        Some(Shown {
            range: u64::try_from(whole(d.get("range"))?).ok()?,
            interval: (keys(d, "start")?, keys(d, "end")?),
            nodes: nodes.into_iter().filter_map(|n| u64::try_from(n).ok()).collect(),
        })
    };
    all.iter().map(one).collect::<Option<_>>().ok_or_else(|| odd("ranges that read"))
}

fn at_path<T>(path: &Path, done: std::io::Result<T>) -> Result<T, String> {
    done.map_err(|e| format!("{}: {e}", path.display()))
}

/// Whether something the node refused may go well later: it could not do it then, or the ranges changed.
fn passes(e: &AdminError) -> bool {
    e.status == 503 || [RANGE_CHANGED, EXPORT_GONE].contains(&e.message.as_str())
}

/// The size and the SHA-256 of a file, which is read piece by piece.
fn digest(path: &Path) -> Result<(u64, [u8; 32]), String> {
    let mut file = at_path(path, File::open(path))?;
    let (mut sum, mut size, mut piece) = (Sha256::new(), 0, vec![0; RESTORE_PIECE]);
    loop {
        let n = at_path(path, file.read(&mut piece))?;
        if n == 0 {
            return Ok((size, sum.finalize()));
        }
        sum.update(&piece[..n]);
        size += n as u64;
    }
}

/// Reads the manifest of the backup in `from`, and its SHA-256.
fn read_manifest(from: &Path) -> Result<(Manifest, [u8; 32]), String> {
    let path = from.join(MANIFEST);
    if !path.exists() {
        return Err(match from.join(OLD_MANIFEST).exists() {
            true => format!(
                "{} is a backup of a version before 1.0, which this one does not restore",
                from.display()
            ),
            false => format!("{}: no {MANIFEST}, so it is not a backup that ended", from.display()),
        });
    }
    let bytes = at_path(&path, std::fs::read(&path))?;
    Ok((Manifest::decode(&bytes)?, teseladb_hash::sha256(&bytes)))
}

impl Cli<'_> {
    fn post(&self, target: &str, body: &Document) -> Answer {
        let body = teseladb_rest::media::encode(body, teseladb_rest::media::Format::Relaxed)
            .map_err(|e| AdminError::bad(format!("{e:?}")))?;
        (self.call)(Method::Post, target, &body)
    }

    /// Writes the backup at the mark `at` (`None`: now) into `out`.
    ///
    /// # Errors
    ///
    /// What the node refuses or the disk does not take. The directory has no manifest then.
    pub fn backup(&self, at: Option<&str>, out: &Path) -> Result<Manifest, String> {
        at_path(out, std::fs::create_dir_all(out))?;
        if [MANIFEST, OLD_MANIFEST].iter().any(|m| out.join(m).exists()) {
            return Err(format!("{} already has a backup", out.display()));
        }
        let at = at.filter(|t| *t != NOW).map(parse_mark).transpose()?;
        let target =
            at.map_or_else(|| BACKUP.to_owned(), |at| format!("{BACKUP}?at={}", mark_text(at)));
        let begun = (self.call)(Method::Post, &target, b"").map_err(|e| e.message)?;
        let at = mark(&begun, "mark").ok_or_else(|| odd("mark"))?;
        let small = |name: &str| whole(begun.get(name)).ok_or_else(|| odd(name));
        let mut manifest = Manifest {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            cluster: keys(&begun, "cluster")
                .and_then(|c| c.try_into().ok())
                .ok_or_else(|| odd("cluster"))?,
            mark: at,
            taken: at,
            catalogs: u32::try_from(small("catalogs")?).map_err(|_| odd("catalogs"))?,
            columns: u8::try_from(small(COLUMNS)?).map_err(|_| odd(COLUMNS))?,
            models: models(&begun).ok_or_else(|| odd("models"))?,
            ranges: Vec::new(),
        };
        let mut ranges = shown_ranges(&begun)?;
        for (first, last) in COPIED {
            let mut from = first.to_vec();
            while from.as_slice() < last {
                let copied =
                    self.next_range(&mut ranges, (&from, last), at, (out, manifest.ranges.len()))?;
                from.clone_from(&copied.end);
                manifest.ranges.push(copied);
            }
        }
        let end = format!("{BACKUP}/end?at={}", mark_text(at));
        let ended = (self.call)(Method::Post, &end, b"").map_err(|e| e.message)?;
        manifest.taken = mark(&ended, "taken").ok_or_else(|| odd("mark"))?.max(at);
        // Under another name until all of it is there: a directory with a manifest is a whole backup.
        let (whole, partial) = (out.join(MANIFEST), out.join(format!("{MANIFEST}.partial")));
        let bytes = manifest.encode()?;
        let written = File::create(&partial).and_then(|mut f| {
            f.write_all(&bytes)?;
            f.sync_all()
        });
        at_path(&partial, written)?;
        at_path(&whole, std::fs::rename(&partial, &whole))?;
        at_path(out, File::open(out).and_then(|d| d.sync_all()))?;
        Ok(manifest)
    }

    /// Copies what the range of key `from` has up to `last`, as the `n`th of the backup. `ranges` is read again when a
    /// range is not as it says: it was split, merged or moved, or its leader changed.
    fn next_range(
        &self,
        ranges: &mut Vec<Shown>,
        (from, last): (&[u8], &[u8]),
        at: Hlc,
        (out, n): (&Path, usize),
    ) -> Result<BackupRange, String> {
        let until = Instant::now() + self.wait;
        loop {
            let of = ranges
                .iter()
                .find(|r| r.interval.0.as_slice() <= from && from < r.interval.1.as_slice());
            let failed = match of {
                None => format!("no range has the keys from {}", hex(from)),
                Some(r) => {
                    let end = r.interval.1.as_slice().min(last).to_vec();
                    let interval = (from.to_vec(), end);
                    match self.fetch(r.range, &interval, at, (out, n))? {
                        Ok(files) => {
                            return Ok(BackupRange { start: interval.0, end: interval.1, files });
                        }
                        Err(e) if !passes(&e) => return Err(e.message),
                        Err(e) => e.message,
                    }
                }
            };
            if Instant::now() >= until {
                return Err(failed);
            }
            std::thread::sleep(PAUSE);
            let again = format!("{BACKUP}?at={}", mark_text(at));
            match (self.call)(Method::Post, &again, b"") {
                Ok(d) => *ranges = shown_ranges(&d)?,
                Err(e) if passes(&e) => {}
                Err(e) => return Err(e.message),
            }
        }
    }

    /// Writes the files of an interval of a range under `out`, from the first piece. What the node refuses is the inner
    /// error, and what the disk does not take the outer one.
    fn fetch(
        &self,
        range: u64,
        (start, end): &Interval,
        at: Hlc,
        (out, n): (&Path, usize),
    ) -> Result<Result<Vec<BackupFile>, AdminError>, String> {
        let dir = PathBuf::from("ranges").join(format!("{n:06}"));
        let whole_dir = out.join(&dir);
        if whole_dir.exists() {
            // What another try left.
            at_path(&whole_dir, std::fs::remove_dir_all(&whole_dir))?;
        }
        at_path(&whole_dir, std::fs::create_dir_all(&whole_dir))?;
        let query = format!("at={}&start={}&end={}", mark_text(at), hex(start), hex(end));
        let piece = |file: usize, offset: u64| {
            let target = format!("{BACKUP}/{range}/{file}?{query}&offset={offset}");
            (self.call)(Method::Get, &target, b"")
        };
        // The first piece waits for the export.
        let until = Instant::now() + self.wait;
        let first = loop {
            match piece(0, 0) {
                Ok(d) if is(&d, "ready") => break d,
                Ok(_) if Instant::now() < until => std::thread::sleep(PAUSE),
                Ok(_) => return Err(format!("range {range} did not export its data in time")),
                Err(e) => return Ok(Err(e)),
            }
        };
        let (all, mut next, mut files) = (sizes(&first), Some(first), Vec::new());
        for (n, size) in all.iter().enumerate() {
            let name = dir.join(format!("{n:06}.sst"));
            let path = out.join(&name);
            let mut file = at_path(&path, File::create(&path))?;
            let (mut sum, mut written) = (Sha256::new(), 0);
            while written < *size {
                let d = match next.take().map_or_else(|| piece(n, written), Ok) {
                    Ok(d) => d,
                    Err(e) => return Ok(Err(e)),
                };
                if !is(&d, "ready") || sizes(&d) != all {
                    // Another export of the same: its files are not these.
                    return Ok(Err(AdminError::bad(EXPORT_GONE)));
                }
                let data =
                    binary(d.get("data")).filter(|d| !d.is_empty()).ok_or_else(|| odd("data"))?;
                at_path(&path, file.write_all(&data))?;
                sum.update(&data);
                written += data.len() as u64;
            }
            at_path(&path, file.sync_all())?;
            files.push(BackupFile {
                name: name.to_string_lossy().into_owned(),
                size: *size,
                sha256: sum.finalize(),
            });
        }
        Ok(Ok(files))
    }

    /// Restores the backup in `from` into the cluster of the node, which has to wait for one. With `resume`, the
    /// replicas keep what they have of a restore of the same backup that was cut.
    ///
    /// # Errors
    ///
    /// The backup is not whole, or what the node refuses.
    pub fn restore(&self, from: &Path, resume: bool) -> Result<Manifest, String> {
        let (manifest, sum) = read_manifest(from)?;
        if manifest.catalogs != teseladb_rel_catalog::CATALOG_VERSION {
            return Err(format!(
                "the backup is of TeselaDB {}, whose catalogs have the version {}; those of this one have the {}",
                manifest.version,
                manifest.catalogs,
                teseladb_rel_catalog::CATALOG_VERSION
            ));
        }
        // Every file before anything changes.
        for f in manifest.ranges.iter().flat_map(|r| &r.files) {
            if digest(&from.join(&f.name))? != (f.size, f.sha256) {
                return Err(format!("{}: its SHA-256 is not the one of the manifest", f.name));
            }
        }
        let prepare = Document::new()
            .with("backup", hex(&sum))
            .with(COLUMNS, number(u64::from(manifest.columns)));
        let mut loaded = std::collections::BTreeSet::new();
        // A replica that came meanwhile would keep its range empty: the ranges are asked for until none is new.
        loop {
            let ranges =
                self.post(&format!("{RESTORE}/prepare"), &prepare).map_err(|e| e.message)?;
            let ranges = shown_ranges(&ranges)?;
            let files = files_by_range(from, &manifest, &ranges)?;
            let mut new = false;
            for (r, files) in ranges.iter().zip(&files).filter(|(_, files)| !files.is_empty()) {
                for node in &r.nodes {
                    if loaded.insert((r.range, *node)) {
                        self.load(
                            &Target { range: r.range, node: *node, files },
                            manifest.taken,
                            resume,
                        )?;
                        new = true;
                    }
                }
            }
            if !new {
                break;
            }
        }
        let finish = Document::new().with("models", models_text(&manifest.models));
        self.post(&format!("{RESTORE}/finish"), &finish).map_err(|e| e.message)?;
        Ok(manifest)
    }

    /// Has a replica take its files, going on from what it has when a step fails, while it advances: one that was just
    /// added may not have opened its range yet, and one that started again lost what it had not ingested.
    fn load(&self, target: &Target<'_>, taken: Hlc, resume: bool) -> Result<(), String> {
        // What the replica has is of this backup: the node takes no other. But without `resume` it goes again.
        let (mut keeps, mut last) = (resume, Instant::now());
        loop {
            match self.load_once(target, taken, &mut keeps, &mut last) {
                Ok(()) => return Ok(()),
                Err(e) if e.disk || last.elapsed() >= self.wait => return Err(e.message),
                Err(_) => std::thread::sleep(PAUSE),
            }
        }
    }

    fn load_once(
        &self,
        target: &Target<'_>,
        taken: Hlc,
        keeps: &mut bool,
        last: &mut Instant,
    ) -> Result<(), Stopped> {
        let place = format!("{RESTORE}/{}/{}", target.range, target.node);
        let mut held = Vec::new();
        if *keeps {
            let d = (self.call)(Method::Get, &place, b"")?;
            if is(&d, "ready") {
                return Ok(());
            }
            held = sizes(&d);
        }
        for (n, (path, size)) in target.files.iter().enumerate() {
            let has = held.get(n).copied();
            // An empty file goes too, in one piece without bytes: the replica counts it.
            if has.is_some_and(|h| h >= *size) {
                continue;
            }
            let mut offset = has.unwrap_or(0);
            let mut file = Stopped::of(path, File::open(path))?;
            Stopped::of(path, file.seek(SeekFrom::Start(offset)))?;
            loop {
                let mut data = Vec::new();
                let read =
                    Read::by_ref(&mut file).take(RESTORE_PIECE as u64).read_to_end(&mut data);
                let read = Stopped::of(path, read)? as u64;
                let piece = Document::new().with("data", Value::Binary { subtype: 0, bytes: data });
                self.post(&format!("{place}/{n}?offset={offset}"), &piece)?;
                (*keeps, *last) = (true, Instant::now());
                offset += read;
                if offset >= *size {
                    break;
                }
            }
        }
        let ingest = Document::new()
            .with("files", number(target.files.len() as u64))
            .with("taken", mark_text(taken));
        loop {
            if is(&self.post(&format!("{place}/ingest"), &ingest)?, "done") {
                return Ok(());
            }
            if last.elapsed() >= self.wait {
                return Err(Stopped::from(AdminError::unavailable(format!(
                    "the replica of range {} on node {} did not ingest its files in time",
                    target.range, target.node
                ))));
            }
            std::thread::sleep(PAUSE);
        }
    }
}

/// Why a replica did not take its files.
struct Stopped {
    /// The file could not be read: trying again is of no use.
    disk: bool,
    message: String,
}

impl Stopped {
    fn of<T>(path: &Path, done: std::io::Result<T>) -> Result<T, Stopped> {
        at_path(path, done).map_err(|message| Stopped { disk: true, message })
    }
}

impl From<AdminError> for Stopped {
    fn from(e: AdminError) -> Stopped {
        Stopped { disk: false, message: e.message }
    }
}

/// The files of the backup that each of `ranges` takes, with their sizes.
fn files_by_range(
    from: &Path,
    manifest: &Manifest,
    ranges: &[Shown],
) -> Result<Vec<Vec<(PathBuf, u64)>>, String> {
    let mut all = vec![Vec::new(); ranges.len()];
    for b in &manifest.ranges {
        let holds = |r: &Shown| r.interval.0 <= b.start && b.end <= r.interval.1;
        let at = ranges.iter().position(holds).ok_or_else(|| {
            format!(
                "no range of the cluster takes the keys from {} to {}",
                hex(&b.start),
                hex(&b.end)
            )
        })?;
        all[at].extend(b.files.iter().map(|f| (from.join(&f.name), f.size)));
    }
    Ok(all)
}

/// What a backup or a restore says when it ends: a line, or with `json` a document.
pub(super) fn shown(json: bool, text: String, doc: &Document) -> Result<String, String> {
    if !json {
        return Ok(text);
    }
    let bytes = teseladb_rest::media::encode(doc, teseladb_rest::media::Format::Relaxed)
        .map_err(|e| format!("{e:?}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// What the command line does.
#[derive(Clone, Copy, Debug)]
pub enum Task<'a> {
    /// A backup at a mark (`None`: now) into a directory.
    Backup(Option<&'a str>, &'a Path),
    /// A restore from a directory, that goes on with one that was cut if it says so.
    Restore(&'a Path, bool),
}

/// Runs a backup or a restore of `teseladb admin` against the port of the node; the exit code: 0 correct, 1 error.
pub fn run(o: &AdminOpts, task: Task<'_>, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let tls = match o.tls.client() {
        Ok(t) => t,
        Err(e) => {
            let _ = writeln!(err, "teseladb admin: {e}");
            return 1;
        }
    };
    let call = |method: Method, target: &str, body: &[u8]| -> Answer {
        let (status, answer) =
            crate::admin_http::request_with(&o.node, tls.clone(), method, target, body)
                .map_err(|e| AdminError::unavailable(format!("cannot reach {}: {e}", o.node)))?;
        let doc = teseladb_rest::media::decode(&answer, teseladb_rest::media::Format::Relaxed)
            .map_err(|e| AdminError::bad(format!("the answer of the node does not read: {e:?}")))?;
        match status {
            200 => Ok(doc),
            _ => {
                let said = text(&doc, "error").map(str::to_owned);
                let message = said.unwrap_or_else(|| format!("HTTP {status}"));
                Err(AdminError { status, message })
            }
        }
    };
    let cli = Cli { call: &call, wait: WAIT };
    let done = match task {
        Task::Backup(at, dir) => cli.backup(at, dir).map(|m| {
            let (mark, dir) = (mark_text(m.mark), dir.display().to_string());
            let text = format!("backup at {mark} in {dir}");
            (text, Document::new().with("mark", mark).with("out", dir))
        }),
        Task::Restore(dir, resume) => cli.restore(dir, resume).map(|m| {
            let (mark, dir) = (mark_text(m.mark), dir.display().to_string());
            let text = format!("restored from {dir}, at {mark}");
            (text, Document::new().with("mark", mark).with("from", dir))
        }),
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

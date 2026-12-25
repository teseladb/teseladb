//! The manifest of a backup (039 FR-006, contract `backup-admin.md`): `manifest.json`, which is written last, so that a
//! directory without it is a backup that did not end. And the marks as the command line gives and shows them.

use std::path::{Component, Path};

use teseladb_bson::{Document, Value};
use teseladb_hlc::{Hlc, LOGICAL_BITS, from_timestamp, to_timestamp};
use teseladb_meta::command::RestoredModels;
use teseladb_rest::media::{self, Format};
use teseladb_types::{Decoder, Encoder};

use super::hex;

/// The manifest's file in a backup's directory.
pub const MANIFEST: &str = "manifest.json";
/// The manifest of a backup of version 0.x.
pub const OLD_MANIFEST: &str = "manifest.bson";
/// The manifest's format.
pub const FORMAT: i64 = 2;
/// The mark of now.
pub const NOW: &str = "now";

/// A file of a backup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupFile {
    /// Its path in the backup's directory.
    pub name: String,
    /// Its bytes.
    pub size: u64,
    /// Its SHA-256.
    pub sha256: [u8; 32],
}

/// What a backup has of a range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupRange {
    /// Its first key.
    pub start: Vec<u8>,
    /// The key past its last.
    pub end: Vec<u8>,
    /// Its files, in order.
    pub files: Vec<BackupFile>,
}

/// What a backup says of itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// The version of the server that made it.
    pub version: String,
    /// The cluster it is of.
    pub cluster: [u8; 16],
    /// The mark it is at.
    pub mark: Hlc,
    /// A mark not below that of anything it has: the records of the transactions may be a little past [`Manifest::mark`].
    pub taken: Hlc,
    /// The version of its catalogs.
    pub catalogs: u32,
    /// The column pieces its files may have, as `Pieces::bits`.
    pub columns: u8,
    /// The models and their providers.
    pub models: RestoredModels,
    /// Its ranges, in order of their keys.
    pub ranges: Vec<BackupRange>,
}

/// `mark` as `seconds.increment`.
pub fn mark_text(mark: Hlc) -> String {
    let (t, i) = to_timestamp(mark);
    format!("{t}.{i}")
}

/// The mark `text`: `seconds.increment`, or a date of ISO 8601 with its zone, whose mark is the last one of its
/// millisecond.
///
/// # Errors
///
/// It is neither.
pub fn parse_mark(text: &str) -> Result<Hlc, String> {
    let bad = || {
        format!(
            "not a mark: {text} (now, seconds.increment, or a date with its zone as 2026-12-25T10:30:00Z)"
        )
    };
    if text.contains('T') {
        let ms = teseladb_bson::extjson::from_iso(text).ok_or_else(bad)?;
        let physical = u64::try_from(ms).map_err(|_| bad())?;
        return Ok(Hlc { physical, logical: (1 << LOGICAL_BITS) - 1 });
    }
    let (t, i) = text.split_once('.').ok_or_else(bad)?;
    Ok(from_timestamp((t.parse().map_err(|_| bad())?, i.parse().map_err(|_| bad())?)))
}

/// The bytes that `text` writes in hexadecimal.
pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let digit = |b: u8| char::from(b).to_digit(16).and_then(|d| u8::try_from(d).ok());
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    bytes.as_chunks::<2>().0.iter().map(|[a, b]| Some(digit(*a)? << 4 | digit(*b)?)).collect()
}

/// Whether `name` is of a file inside the backup's directory.
fn inside(name: &str) -> bool {
    !name.is_empty() && Path::new(name).components().all(|c| matches!(c, Component::Normal(_)))
}

fn whole(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Int32(n) => Some(i64::from(*n)),
        Value::Int64(n) => Some(*n),
        _ => None,
    }
}

/// The fields of a document of the manifest, which name themselves when they do not read.
struct Fields<'a>(&'a Document);

impl<'a> Fields<'a> {
    fn read<T>(&self, name: &str, value: Option<T>) -> Result<T, String> {
        value.ok_or_else(|| format!("{MANIFEST}: {name} is missing or does not read"))
    }

    fn text(&self, name: &str) -> Result<&'a str, String> {
        let text = match self.0.get(name) {
            Some(Value::String(s)) => Some(s.as_str()),
            _ => None,
        };
        self.read(name, text)
    }

    fn bytes(&self, name: &str) -> Result<Vec<u8>, String> {
        self.read(name, unhex(self.text(name)?))
    }

    fn number<T: TryFrom<i64>>(&self, name: &str) -> Result<T, String> {
        self.read(name, whole(self.0.get(name)).and_then(|n| T::try_from(n).ok()))
    }

    fn list(&self, name: &str) -> Result<Vec<Fields<'a>>, String> {
        let Some(Value::Array(all)) = self.0.get(name) else { return self.read(name, None) };
        let one = |v: &'a Value| match v {
            Value::Document(d) => Some(Fields(d)),
            _ => None,
        };
        self.read(name, all.iter().map(one).collect())
    }
}

impl Manifest {
    /// Its bytes.
    ///
    /// # Errors
    ///
    /// It is too big for a document.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let mut models = Encoder::new();
        self.models.encode(&mut models);
        let file = |f: &BackupFile| {
            Value::Document(
                Document::new()
                    .with("name", f.name.clone())
                    .with("size", Value::Int64(i64::try_from(f.size).unwrap_or(i64::MAX)))
                    .with("sha256", hex(&f.sha256)),
            )
        };
        let range = |r: &BackupRange| {
            Value::Document(
                Document::new()
                    .with("start", hex(&r.start))
                    .with("end", hex(&r.end))
                    .with("files", Value::Array(r.files.iter().map(file).collect())),
            )
        };
        let doc = Document::new()
            .with("format", Value::Int64(FORMAT))
            .with("version", self.version.clone())
            .with("cluster", hex(&self.cluster))
            .with("mark", mark_text(self.mark))
            .with("taken", mark_text(self.taken))
            .with("catalogs", Value::Int64(i64::from(self.catalogs)))
            .with("columns", Value::Int64(i64::from(self.columns)))
            .with("models", hex(&models.finish()))
            .with("ranges", Value::Array(self.ranges.iter().map(range).collect()));
        media::encode(&doc, Format::Relaxed).map_err(|e| format!("{MANIFEST}: {e:?}"))
    }

    /// Reads what [`Manifest::encode`] wrote.
    ///
    /// # Errors
    ///
    /// The bytes are not of a manifest of this format, or it names a file outside the backup's directory.
    pub fn decode(bytes: &[u8]) -> Result<Manifest, String> {
        let doc = media::decode(bytes, Format::Relaxed)
            .map_err(|e| format!("{MANIFEST} does not read: {e:?}"))?;
        let f = Fields(&doc);
        if f.number::<i64>("format")? != FORMAT {
            return Err(format!("{MANIFEST}: not a backup of format {FORMAT}"));
        }
        let encoded = f.bytes("models")?;
        let mut d = Decoder::new(&encoded);
        let models = RestoredModels::decode(&mut d).ok().filter(|_| d.finish().is_ok());
        let file = |f: Fields<'_>| -> Result<BackupFile, String> {
            let name = f.text("name")?;
            if !inside(name) {
                return Err(format!("{MANIFEST}: {name} is not inside the backup"));
            }
            let sha256 = f.read("sha256", f.bytes("sha256")?.try_into().ok())?;
            Ok(BackupFile { name: name.to_owned(), size: f.number("size")?, sha256 })
        };
        let range = |r: Fields<'_>| -> Result<BackupRange, String> {
            let files = r.list("files")?.into_iter().map(file).collect::<Result<_, _>>()?;
            Ok(BackupRange { start: r.bytes("start")?, end: r.bytes("end")?, files })
        };
        Ok(Manifest {
            version: f.text("version")?.to_owned(),
            cluster: f.read("cluster", f.bytes("cluster")?.try_into().ok())?,
            mark: parse_mark(f.text("mark")?)?,
            taken: parse_mark(f.text("taken")?)?,
            catalogs: f.number("catalogs")?,
            columns: f.number("columns")?,
            models: f.read("models", models)?,
            ranges: f.list("ranges")?.into_iter().map(range).collect::<Result<_, _>>()?,
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        let file = |n: u8| BackupFile {
            name: format!("ranges/2/{n:06}.sst"),
            size: 5_000_000_000 + u64::from(n),
            sha256: [n; 32],
        };
        Manifest {
            version: "1.0.0".to_owned(),
            cluster: [0xab; 16],
            mark: Hlc { physical: 1_798_194_600_123, logical: 7 },
            taken: Hlc { physical: 1_798_194_600_456, logical: 0 },
            catalogs: 1,
            columns: 3,
            models: RestoredModels::default(),
            ranges: vec![
                BackupRange { start: vec![2], end: vec![3, 0], files: Vec::new() },
                BackupRange { start: vec![6], end: vec![7], files: vec![file(1), file(2)] },
            ],
        }
    }

    #[test]
    fn a_manifest_reads_as_it_was_written() {
        let m = manifest();
        let bytes = m.encode().unwrap();
        assert_eq!(Manifest::decode(&bytes), Ok(m));
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains(&"ab".repeat(16)) && !text.contains('$'), "plain values: {text}");
    }

    #[test]
    fn a_manifest_that_does_not_read_says_what_of_it() {
        let text = String::from_utf8(manifest().encode().unwrap()).unwrap();
        for (old, new, says) in [
            ("\"format\":2", "\"format\":1", "format 2"),
            ("\"catalogs\":1", "\"catalogs\":-1", "catalogs"),
            ("\"columns\":3", "\"columns\":300", "columns"),
            ("\"version\"", "\"other\"", "version"),
            ("\"ranges\":", "\"rows\":", "ranges"),
            ("\"start\":\"02\"", "\"start\":\"0\"", "start"),
            ("\"start\":\"02\"", "\"start\":\"zz\"", "start"),
            ("ranges/2/000001.sst", "../2/000001.sst", "not inside"),
            ("ranges/2/000001.sst", "/etc/000001.sst", "not inside"),
        ] {
            assert!(text.contains(old), "{old} in {text}");
            let read = Manifest::decode(text.replacen(old, new, 1).as_bytes());
            assert!(matches!(&read, Err(e) if e.contains(says)), "{new}: {read:?}");
        }
        assert!(Manifest::decode(b"no json").is_err());
        assert!(Manifest::decode(b"{}").is_err());
    }

    #[test]
    fn a_mark_is_a_timestamp_or_a_date_with_its_zone() {
        let mark = manifest().mark;
        assert_eq!(parse_mark(&mark_text(mark)), Ok(mark));
        // A date takes everything of its millisecond.
        let read = parse_mark("2026-12-25T10:30:00.123Z").unwrap();
        assert_eq!(read.physical, 1_798_194_600_123);
        assert!(read > mark);
        assert!(read < Hlc { physical: read.physical + 1, logical: 0 });
        assert_eq!(parse_mark(&mark_text(read)), Ok(read), "it goes and comes as a timestamp");
        assert_eq!(parse_mark("2026-12-25T12:30:00.123+02:00"), Ok(read));
        for bad in
            ["", "5", "a.b", "1.-1", "2026-12-25", "2026-12-25T10:30:00", "1960-01-01T00:00:00Z"]
        {
            assert!(parse_mark(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn hexadecimal_reads_back() {
        assert_eq!(unhex(&hex(&[0, 0x1f, 0xff])), Some(vec![0, 0x1f, 0xff]));
        assert_eq!(unhex("ABcd"), Some(vec![0xab, 0xcd]));
        assert_eq!(unhex(""), Some(Vec::new()));
        assert_eq!((unhex("a"), unhex("g0"), unhex("é")), (None, None, None));
    }
}

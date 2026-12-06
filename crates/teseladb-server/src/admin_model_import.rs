//! The model files `teseladb admin model` makes on the machine of whoever runs it, never on a node (026 FR-014,
//! FR-089, FR-090; `contracts/model-catalog.md`, «Carga», and `contracts/onnx-import.md`).
//!
//! - [`convert_listed`]: `model load <name> --from <dir>` converts the originals of a model of the closed list from a
//!   folder and checks that the SHA-256 of the result is the one of the list the binary carries ([`CLOSED_LIST`]).
//!   Nothing is downloaded.
//! - [`request`] and [`import`]: `model import` and `model load --from-onnx` import a model of the user's own with
//!   the options of the contract, from its file in the graph format or from its static table in safetensors. The files
//!   of external data are read only from the model's folder, each by the name the model gives, which the reader checks
//!   first (no path separator, no `..`).
//!
//! Every file is read with [`read_regular`]: a link, a folder or another file that is not regular is refused, and the
//! file opened is checked to be the one looked at, so a link put in its place between the two is refused too.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use teseladb_embed::convert::tokenizer::Cap;
use teseladb_embed::import::{
    ImportOptions, Imported, Quantize, ScoreActivation, StaticSources, TokenizerConfig,
    import_onnx, import_static,
};
use teseladb_embed::weights::descriptor::{Kind, Pooling};
use teseladb_infer::onnx::{self, ExternalFiles, ExternalRefusal, Limits};
use teseladb_names::{MODEL_DEFAULT, MODEL_PREFIX};
use teseladb_types::ModelKind;
use teseladb_wire::commands::embedding_models::hex;

/// The table of a static model in its folder.
pub const MODEL_SAFETENSORS: &str = "model.safetensors";
/// The tokenizer of a model in its folder.
pub const TOKENIZER_JSON: &str = "tokenizer.json";
/// The configuration of a static model in its folder, when it has one.
pub const CONFIG_JSON: &str = "config.json";
/// Most bytes of a file read: the length of a model file (`contracts/model-catalog.md`, «Límites»).
const MAX_FILE: u64 = teseladb_embed::weights::format::MAX_FILE_LEN;

/// A row of the closed list with what its conversion needs: the options its originals do not give and the SHA-256 of
/// the model file the conversion has to give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListedRow {
    /// Name, with the prefix `teseladb/`.
    pub name: &'static str,
    /// Version.
    pub version: u32,
    /// Licence read on the model's card.
    pub license: &'static str,
    /// Maximum length in tokens.
    pub max_tokens: u32,
    /// Whether the output is normalized, when the originals have no `config.json` that says.
    pub normalize: bool,
    /// Prefix of a query.
    pub query_prefix: &'static str,
    /// Prefix of a document.
    pub document_prefix: &'static str,
    /// Matryoshka dimensions.
    pub matryoshka_dimensions: &'static [u32],
    /// SHA-256 of the model file.
    pub sha256: [u8; 32],
}

impl ListedRow {
    /// The options of its conversion.
    #[must_use]
    pub fn options(&self) -> ImportOptions {
        ImportOptions {
            version: self.version,
            max_tokens: self.max_tokens,
            normalize: self.normalize,
            query_prefix: self.query_prefix.to_owned(),
            document_prefix: self.document_prefix.to_owned(),
            matryoshka_dimensions: self.matryoshka_dimensions.to_vec(),
            ..ImportOptions::new(self.name, self.license, Kind::Embedding)
        }
    }
}

/// The rows of the closed list the binary converts from their originals. Its static models come with their SHA-256
/// from `tools/teseladb-embedgen` (026 T060, `builtin_list.rs`), which fixes them from the measures of T038 and T040.
pub const CLOSED_LIST: &[ListedRow] = &[];

/// The bytes of the regular file at `path`, not followed if it is a link.
///
/// # Errors
///
/// The path and why it is not read: missing, a link, a folder or another file that is not regular, changed between
/// the look and the opening, or longer than a model file.
pub fn read_regular(path: &Path) -> Result<Vec<u8>, String> {
    let fail = |why: &str| format!("{}: {why}", path.display());
    let seen = std::fs::symlink_metadata(path).map_err(|e| fail(&e.to_string()))?;
    if !seen.file_type().is_file() {
        return Err(fail("not a regular file"));
    }
    let file = std::fs::File::open(path).map_err(|e| fail(&e.to_string()))?;
    let opened = file.metadata().map_err(|e| fail(&e.to_string()))?;
    if (opened.dev(), opened.ino()) != (seen.dev(), seen.ino()) || !opened.is_file() {
        return Err(fail("not a regular file: it changed while it was opened"));
    }
    if opened.len() > MAX_FILE {
        return Err(fail(&format!("longer than {MAX_FILE} bytes")));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(opened.len()).unwrap_or(0));
    file.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(|e| fail(&e.to_string()))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(fail(&format!("longer than {MAX_FILE} bytes")));
    }
    Ok(bytes)
}

/// [`read_regular`], with `None` for a file that is not there.
fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => read_regular(path).map(Some),
    }
}

/// Imports the static model of the folder `dir`: its table, its tokenizer (`tokenizer`, or the folder's) and its
/// `config.json` when it has one.
///
/// # Errors
///
/// A file that is not read, or the importer's refusal.
pub fn import_static_dir(
    dir: &Path,
    tokenizer: Option<&Path>,
    options: &ImportOptions,
) -> Result<Imported, String> {
    let weights = read_regular(&dir.join(MODEL_SAFETENSORS))?;
    let tokenizer =
        read_regular(&tokenizer.map_or_else(|| dir.join(TOKENIZER_JSON), Path::to_path_buf))?;
    let config = read_optional(&dir.join(CONFIG_JSON))?;
    let sources =
        StaticSources { weights: &weights, config: config.as_deref(), tokenizer: &tokenizer };
    import_static(&sources, options)
        .map_err(|e| format!("the import of {} is refused: {e}", dir.display()))
}

/// Converts the originals of the model `name` of `rows` in the folder `dir`.
///
/// # Errors
///
/// A name that is not a row, an original that is not read or not converted, and a result whose SHA-256 is not the
/// row's.
pub fn convert_listed(name: &str, dir: &Path, rows: &[ListedRow]) -> Result<Imported, String> {
    let row = rows.iter().find(|r| r.name == name).ok_or_else(|| {
        format!("{name} is not a model of the closed list this binary converts from its originals")
    })?;
    let imported = import_static_dir(dir, None, &row.options())?;
    if imported.sha256 != row.sha256 {
        return Err(format!(
            "the originals of {} give a model file of SHA-256 {}, and the closed list gives {name} {}: they are not \
             the pinned originals",
            dir.display(),
            hex(&imported.sha256),
            hex(&row.sha256)
        ));
    }
    Ok(imported)
}

/// The options of `model import` and `model load --from-onnx` that take a value (`contracts/onnx-import.md`,
/// «Entradas»), besides `--name` and `--out` of the other subcommands.
pub const VALUE_OPTIONS: [&str; 16] = [
    FROM_ONNX,
    FROM_SAFETENSORS,
    "tokenizer",
    "license",
    "kind",
    "pooling",
    "query-prefix",
    "document-prefix",
    "max-tokens",
    "matryoshka-dimensions",
    "input-ids",
    "attention-mask",
    "token-type-ids",
    "output",
    "score-activation",
    "quantize",
];
/// `--from-onnx <file>`.
pub const FROM_ONNX: &str = "from-onnx";
/// `--from-safetensors <dir>`.
pub const FROM_SAFETENSORS: &str = "from-safetensors";
/// `--normalize`, which takes no value: the output is normalized.
pub const NORMALIZE: &str = "normalize";

/// The names of `--pooling`.
pub const POOLINGS: [(&str, Pooling); 4] = [
    ("none", Pooling::None),
    ("mean", Pooling::Mean),
    ("first", Pooling::First),
    ("last", Pooling::Last),
];
/// The names of `--quantize`.
pub const QUANTIZATIONS: [(&str, Quantize); 2] =
    [("none", Quantize::None), ("dynamic", Quantize::Dynamic)];
/// The kinds of `--kind`, by the catalog's names.
const KINDS: [(ModelKind, Kind); 3] = [
    (ModelKind::Embedding, Kind::Embedding),
    (ModelKind::CrossEncoder, Kind::CrossEncoder),
    (ModelKind::Sparse, Kind::Sparse),
];
/// The activations of `--score-activation`.
const ACTIVATIONS: [ScoreActivation; 2] = [ScoreActivation::Identity, ScoreActivation::Sigmoid];

/// What a model is imported from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportSource {
    /// `--from-onnx <file>`: a model of level 2.
    Onnx(PathBuf),
    /// `--from-safetensors <dir>`: a static model.
    Safetensors(PathBuf),
}

/// An import with its options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportRequest {
    /// Its originals.
    pub source: ImportSource,
    /// `--tokenizer`: the `tokenizer.json`; by default the one of the model's folder.
    pub tokenizer: Option<PathBuf>,
    /// What the originals do not say.
    pub options: ImportOptions,
}

fn named<T: Copy>(option: &str, value: &str, table: &[(&str, T)]) -> Result<T, String> {
    table.iter().find(|(n, _)| *n == value).map(|(_, v)| *v).ok_or_else(|| {
        let names: Vec<&str> = table.iter().map(|(n, _)| *n).collect();
        format!("--{option}: {}, not {value}", names.join(", "))
    })
}

fn number(option: &str, value: &str) -> Result<u32, String> {
    value.parse().map_err(|_| format!("--{option}: not a whole number: {value}"))
}

/// The import the options `opts` of the command line ask for.
///
/// # Errors
///
/// A missing source, name or licence, a name with the prefix `teseladb/` or not `<organization>/<name>`, and a value
/// an option does not take.
pub fn request(opts: &[(String, String)]) -> Result<ImportRequest, String> {
    let one = |n: &str| opts.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
    let source = match (one(FROM_ONNX), one(FROM_SAFETENSORS)) {
        (Some(f), None) => ImportSource::Onnx(PathBuf::from(f)),
        (None, Some(d)) => ImportSource::Safetensors(PathBuf::from(d)),
        _ => {
            return Err(format!(
                "the import takes --{FROM_ONNX} <file> or --{FROM_SAFETENSORS} <dir>"
            ));
        }
    };
    let name = one("name").ok_or("the import needs --name <organization>/<name>")?;
    if name.starts_with(MODEL_PREFIX) || name == MODEL_DEFAULT {
        return Err(format!(
            "the prefix {MODEL_PREFIX} is the closed list's: name a model of your own otherwise"
        ));
    }
    let mut parts = name.split('/');
    if !matches!((parts.next(), parts.next(), parts.next()), (Some(o), Some(n), None) if !o.is_empty() && !n.is_empty())
    {
        return Err(format!("a model of your own is named <organization>/<name>, not {name}"));
    }
    let license =
        one("license").filter(|l| !l.is_empty()).ok_or("the import needs --license <licence>")?;
    let kinds: Vec<(&str, Kind)> = KINDS.iter().map(|(m, k)| (m.name(), *k)).collect();
    let kind = one("kind").map_or(Ok(Kind::Embedding), |k| named("kind", k, &kinds))?;
    let mut o = ImportOptions::new(name, license, kind);
    if let Some(p) = one("pooling") {
        o.pooling = named("pooling", p, &POOLINGS)?;
    }
    o.normalize = opts.iter().any(|(k, _)| k == NORMALIZE);
    o.query_prefix = one("query-prefix").unwrap_or_default().to_owned();
    o.document_prefix = one("document-prefix").unwrap_or_default().to_owned();
    if let Some(m) = one("max-tokens") {
        o.max_tokens = number("max-tokens", m)?;
    }
    if let Some(list) = one("matryoshka-dimensions") {
        o.matryoshka_dimensions = list
            .split(',')
            .map(|d| number("matryoshka-dimensions", d.trim()))
            .collect::<Result<_, _>>()?;
    }
    if let Some(v) = one("input-ids") {
        v.clone_into(&mut o.input_ids);
    }
    if let Some(v) = one("attention-mask") {
        v.clone_into(&mut o.attention_mask);
    }
    o.token_type_ids = one("token-type-ids").map(str::to_owned);
    o.output = one("output").map(str::to_owned);
    if let Some(a) = one("score-activation") {
        let names: Vec<(&str, ScoreActivation)> =
            ACTIVATIONS.iter().map(|a| (a.name(), *a)).collect();
        o.score_activation = named("score-activation", a, &names)?;
    }
    if let Some(q) = one("quantize") {
        o.quantize = named("quantize", q, &QUANTIZATIONS)?;
    }
    Ok(ImportRequest { source, tokenizer: one("tokenizer").map(PathBuf::from), options: o })
}

/// The files of external data of a model: read once each from its folder, by [`read_regular`].
struct Externals<'m> {
    files: &'m BTreeMap<String, Vec<u8>>,
    /// The first name asked that is not read yet.
    asked: RefCell<Option<String>>,
}

impl<'m> ExternalFiles<'m> for Externals<'m> {
    fn file(&self, name: &str) -> Result<&'m [u8], ExternalRefusal> {
        if let Some(bytes) = self.files.get(name) {
            return Ok(bytes);
        }
        self.asked.borrow_mut().get_or_insert_with(|| name.to_owned());
        Err(ExternalRefusal::Missing)
    }
}

/// The files of external data the model `bytes` names, read from the folder `dir`: the reader is run until it asks
/// for no file that is not read yet, one more file each time. The reader checks each name (no path separator, no
/// `..`) before it asks.
fn external_files(bytes: &[u8], dir: &Path) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut files = BTreeMap::new();
    loop {
        let asked = {
            let view = Externals { files: &files, asked: RefCell::new(None) };
            let read = onnx::read_model(bytes, &Limits::default(), &view);
            match (read, view.asked.into_inner()) {
                (Err(_), Some(name)) => name,
                _ => return Ok(files),
            }
        };
        let data = read_regular(&dir.join(&asked))
            .map_err(|e| format!("the file of external data {asked} is refused: {e}"))?;
        files.insert(asked, data);
    }
}

/// Imports the model of `req` on this machine.
///
/// # Errors
///
/// A file that is not read, or the importer's refusal with what it names.
pub fn import(req: &ImportRequest) -> Result<Imported, String> {
    let file = match &req.source {
        ImportSource::Safetensors(dir) => {
            return import_static_dir(dir, req.tokenizer.as_deref(), &req.options);
        }
        ImportSource::Onnx(file) => file,
    };
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let bytes = read_regular(file)?;
    let tokenizer_path = req.tokenizer.clone().unwrap_or_else(|| dir.join(TOKENIZER_JSON));
    let json = read_regular(&tokenizer_path)?;
    let tokenizer = TokenizerConfig::from_json(&json, Cap::None)
        .map_err(|e| format!("{}: {e}", tokenizer_path.display()))?;
    let files = external_files(&bytes, dir)?;
    let view = Externals { files: &files, asked: RefCell::new(None) };
    let registry = teseladb_infer_ops::cpu_kernels()
        .map_err(|e| format!("the kernels of the binary: {e:?}"))?;
    import_onnx(&bytes, &view, &tokenizer, &req.options, &registry)
        .map_err(|e| format!("the import of {} is refused: {e}", file.display()))
}

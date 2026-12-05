//! The Unicode tables of the embedding tokenizers (026 FR-019, T064): from the files of
//! `scripts/unicode-embed.sha256` it writes `crates/teseladb-embed/src/tokenizer/tables.rs`.
//!
//! Each table follows the Unicode version the reference tokenizer library follows for that piece (the list's header
//! says how it was found): the BERT normalizer's and pre-tokenizer's categories from the lines of the 8.0.0
//! `UnicodeData.txt`, NFD from 9.0.0, the classes of the BPE pre-tokenizer's pattern from 16.0.0, and the lowercase
//! mappings, White_Space and grapheme clusters from 17.0.0. The chunkers' sentences (026 T123) use Sentence_Break of
//! 17.0.0, the version of the grapheme clusters.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// The pinned list of the tables' data, under `scripts/`.
pub const EMBED_LIST: &str = "unicode-embed.sha256";
/// The generated tables, under the repository.
pub const EMBED_OUTPUT: &str = "crates/teseladb-embed/src/tokenizer/tables.rs";

/// One past the last code point.
const CODE_POINTS: usize = 0x11_0000;
/// The private use ranges the reference counts as `Co` whatever `UnicodeData.txt` lists.
const PRIVATE_USE: [(u32, u32); 3] =
    [(0xE000, 0xF8FF), (0xF_0000, 0xF_FFFD), (0x10_0000, 0x10_FFFD)];
/// The blocks the BERT normalizer surrounds with spaces, as the reference writes them (a block list, not a property).
const BERT_CJK: [(u32, u32); 8] = [
    (0x4E00, 0x9FFF),
    (0x3400, 0x4DBF),
    (0x2_0000, 0x2_A6DF),
    (0x2_A700, 0x2_B73F),
    (0x2_B740, 0x2_B81F),
    (0x2_B920, 0x2_CEAF),
    (0xF900, 0xFAFF),
    (0x2_F800, 0x2_FA1F),
];
/// The longest canonical decomposition the tables hold, in code points.
pub const MAX_DECOMPOSITION: usize = 4;

/// Flag of a character class: removed by the BERT normalizer's cleaning.
const BERT_CONTROL: u8 = 0x01;
/// Flag of a character class: White_Space.
const WHITE_SPACE: u8 = 0x02;
/// Flag of a character class: split off by the BERT pre-tokenizer.
const BERT_PUNCTUATION: u8 = 0x04;
/// Flag of a character class: general category Mn.
const NONSPACING_MARK: u8 = 0x08;
/// Flag of a character class: in the BERT normalizer's blocks.
const BERT_CJK_FLAG: u8 = 0x10;

/// Flags of the character classes, in the order they are written.
const CLASS_FLAGS: [(&str, u8, &str); 5] = [
    (
        "CLASS_BERT_CONTROL",
        BERT_CONTROL,
        "Removed by the BERT normalizer's cleaning: NUL, U+FFFD and Cc, Cf or Co but tab, line feed and carriage \
         return.",
    ),
    (
        "CLASS_WHITE_SPACE",
        WHITE_SPACE,
        "White_Space, what the Rust standard library's `char::is_whitespace` answers.",
    ),
    (
        "CLASS_BERT_PUNCTUATION",
        BERT_PUNCTUATION,
        "Split off by the BERT pre-tokenizer: ASCII punctuation or a general category P*.",
    ),
    (
        "CLASS_NONSPACING_MARK",
        NONSPACING_MARK,
        "General category Mn, what the BERT normalizer's accent stripping drops after NFD.",
    ),
    ("CLASS_BERT_CJK", BERT_CJK_FLAG, "In the blocks the BERT normalizer surrounds with spaces."),
];

/// The general categories, by their code in the tables (0 is unassigned, Cn).
const CATEGORIES: [&str; 30] = [
    "Cn", "Lu", "Ll", "Lt", "Lm", "Lo", "Mn", "Mc", "Me", "Nd", "Nl", "No", "Pc", "Pd", "Ps", "Pe",
    "Pi", "Pf", "Po", "Sm", "Sc", "Sk", "So", "Zs", "Zl", "Zp", "Cc", "Cf", "Cs", "Co",
];

/// The values of Sentence_Break, by their code in the tables (0 is Other).
const SENTENCE_BREAKS: [&str; 15] = [
    "Other",
    "CR",
    "LF",
    "Extend",
    "Sep",
    "Format",
    "Sp",
    "Lower",
    "Upper",
    "OLetter",
    "Numeric",
    "ATerm",
    "SContinue",
    "STerm",
    "Close",
];
/// The values of Grapheme_Cluster_Break, by their code in the tables (0 is Other).
const GRAPHEME_BREAKS: [&str; 14] = [
    "Other",
    "CR",
    "LF",
    "Control",
    "Extend",
    "ZWJ",
    "Regional_Indicator",
    "Prepend",
    "SpacingMark",
    "L",
    "V",
    "T",
    "LV",
    "LVT",
];
/// Bit of a grapheme record: Extended_Pictographic.
const GRAPHEME_PICTOGRAPHIC: u8 = 0x10;
/// Shift of the Indic_Conjunct_Break value in a grapheme record.
const INCB_SHIFT: u8 = 5;
/// The values of Indic_Conjunct_Break, by their code in the tables (0 is None).
const INCB_VALUES: [&str; 4] = ["None", "Linker", "Consonant", "Extend"];

fn hex(file: &str, line: usize, s: &str) -> Result<u32, String> {
    u32::from_str_radix(s.trim(), 16)
        .map_err(|_| format!("{file}:{line}: '{s}' is not a code point"))
}

/// The data lines of a file, without comments and blanks, with their numbers.
fn data_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines().enumerate().filter_map(|(i, l)| {
        let l = l.split('#').next().unwrap_or_default().trim();
        (!l.is_empty()).then_some((i + 1, l))
    })
}

/// `(first, last, fields after the range)` of each line of a property file.
fn property_lines<'a>(file: &str, text: &'a str) -> Result<Vec<(u32, u32, Vec<&'a str>)>, String> {
    data_lines(text)
        .map(|(n, l)| {
            let mut fields = l.split(';').map(str::trim);
            let range = fields.next().unwrap_or_default();
            let (a, b) = range.split_once("..").unwrap_or((range, range));
            Ok((hex(file, n, a)?, hex(file, n, b)?, fields.collect()))
        })
        .collect()
}

/// A line of `UnicodeData.txt`, or the range of a `<…, First>` and `<…, Last>` pair.
#[derive(Debug, Clone)]
struct Row {
    first: u32,
    last: u32,
    /// The pair's two lines are the only ones the reference's category reader sees of a range.
    is_range: bool,
    category: String,
    combining_class: u8,
    canonical: Option<Vec<u32>>,
    lowercase: Option<u32>,
}

fn unicode_data(file: &str, text: &str) -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    let mut open: Option<u32> = None;
    for (n, line) in text.lines().enumerate().map(|(i, l)| (i + 1, l)) {
        if line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split(';').collect();
        if f.len() != 15 {
            return Err(format!("{file}:{n}: {} fields, not 15", f.len()));
        }
        let cp = hex(file, n, f[0])?;
        let combining_class =
            f[3].parse().map_err(|_| format!("{file}:{n}: combining class '{}'", f[3]))?;
        let canonical = if f[5].is_empty() || f[5].starts_with('<') {
            None
        } else {
            Some(f[5].split_whitespace().map(|h| hex(file, n, h)).collect::<Result<_, _>>()?)
        };
        let lowercase = if f[13].is_empty() { None } else { Some(hex(file, n, f[13])?) };
        let row = |first, last, is_range| Row {
            first,
            last,
            is_range,
            category: f[2].to_owned(),
            combining_class,
            canonical: canonical.clone(),
            lowercase,
        };
        if f[1].ends_with(", First>") {
            open = Some(cp);
            continue;
        }
        if f[1].ends_with(", Last>") {
            let first = open
                .take()
                .ok_or_else(|| format!("{file}:{n}: a range's last line without its first"))?;
            rows.push(row(first, cp, true));
            continue;
        }
        rows.push(row(cp, cp, false));
    }
    Ok(rows)
}

/// The code points of `prop` in a property file whose lines are `range ; property`.
fn binary_property(file: &str, text: &str, prop: &str) -> Result<Vec<bool>, String> {
    let mut set = vec![false; CODE_POINTS];
    for (a, b, fields) in property_lines(file, text)? {
        if fields.first() == Some(&prop) {
            set[a as usize..=b as usize].fill(true);
        }
    }
    Ok(set)
}

/// The files of the list, read from its destination.
struct Files<'a> {
    dir: &'a Path,
}

impl Files<'_> {
    fn read(&self, name: &str) -> Result<String, String> {
        let path = self.dir.join(name);
        std::fs::read_to_string(&path).map_err(|e| {
            format!("{}: {e}; run scripts/fetch-pinned.sh scripts/{EMBED_LIST}", path.display())
        })
    }
}

/// Runs of equal non-zero values as `(first, last, value)`.
fn runs(values: &[u8]) -> Vec<(u32, u32, u8)> {
    let mut out: Vec<(u32, u32, u8)> = Vec::new();
    for (cp, &v) in values.iter().enumerate() {
        let cp = cp as u32;
        match out.last_mut() {
            Some(last) if last.2 == v && last.1 + 1 == cp => last.1 = cp,
            _ if v != 0 => out.push((cp, cp, v)),
            _ => {}
        }
    }
    out
}

/// The tables, ready to be written.
#[derive(Debug, PartialEq, Eq)]
pub struct EmbedTables {
    /// `(first, last, flags)` of the character classes.
    pub classes: Vec<(u32, u32, u8)>,
    /// `(first, last, class)` of the non-zero canonical combining classes (9.0.0).
    pub combining_classes: Vec<(u32, u32, u8)>,
    /// `(code point, full canonical decomposition)` (9.0.0), Hangul syllables left to their algorithm.
    pub decompositions: Vec<(u32, Vec<u32>)>,
    /// `(code point, lowercase)` where the lowercase is one other code point (17.0.0).
    pub lowercase: Vec<(u32, u32)>,
    /// `(code point, lowercase)` where the lowercase is longer than one code point (17.0.0).
    pub lowercase_expanded: Vec<(u32, Vec<u32>)>,
    /// `(first, last, category code)` of the assigned code points (16.0.0).
    pub categories: Vec<(u32, u32, u8)>,
    /// `(first, last, record)` of the grapheme properties (17.0.0).
    pub graphemes: Vec<(u32, u32, u8)>,
    /// `(first, last, code)` of Sentence_Break (17.0.0), for the chunkers' sentences.
    pub sentences: Vec<(u32, u32, u8)>,
}

fn classes(files: &Files<'_>) -> Result<Vec<(u32, u32, u8)>, String> {
    let rows = unicode_data("8.0.0 UnicodeData.txt", &files.read("8.0.0/ucd/UnicodeData.txt")?)?;
    let white = binary_property(
        "17.0.0 PropList.txt",
        &files.read("17.0.0/ucd/PropList.txt")?,
        "White_Space",
    )?;
    let mut flags = vec![0u8; CODE_POINTS];
    let mut other = vec![false; CODE_POINTS];
    for (a, b) in PRIVATE_USE {
        other[a as usize..=b as usize].fill(true);
    }
    for row in &rows {
        // The reference's category tables hold the lines of the file, so a range is only its first and last code
        // points.
        let points: &[u32] = if row.is_range { &[row.first, row.last] } else { &[row.first] };
        for &cp in points {
            let cp = cp as usize;
            match row.category.as_str() {
                "Cc" | "Cf" | "Co" => other[cp] = true,
                "Mn" => flags[cp] |= NONSPACING_MARK,
                c if c.starts_with('P') => flags[cp] |= BERT_PUNCTUATION,
                _ => {}
            }
        }
    }
    for (cp, f) in flags.iter_mut().enumerate() {
        let tab_or_newline = matches!(cp, 0x09 | 0x0A | 0x0D);
        if cp == 0 || cp == 0xFFFD || (other[cp] && !tab_or_newline) {
            *f |= BERT_CONTROL;
        }
        if white[cp] {
            *f |= WHITE_SPACE;
        }
        if cp < 0x80 && (cp as u8).is_ascii_punctuation() {
            *f |= BERT_PUNCTUATION;
        }
    }
    for (a, b) in BERT_CJK {
        flags[a as usize..=b as usize].iter_mut().for_each(|f| *f |= BERT_CJK_FLAG);
    }
    Ok(runs(&flags))
}

fn expand(canonical: &BTreeMap<u32, Vec<u32>>, cp: u32, out: &mut Vec<u32>) {
    match canonical.get(&cp) {
        Some(parts) => parts.iter().for_each(|&p| expand(canonical, p, out)),
        None => out.push(cp),
    }
}

/// The combining class ranges and the full canonical decompositions.
type Normalization = (Vec<(u32, u32, u8)>, Vec<(u32, Vec<u32>)>);

fn normalization(files: &Files<'_>) -> Result<Normalization, String> {
    let rows = unicode_data("9.0.0 UnicodeData.txt", &files.read("9.0.0/ucd/UnicodeData.txt")?)?;
    let mut ccc = vec![0u8; CODE_POINTS];
    let mut canonical = BTreeMap::new();
    for row in &rows {
        ccc[row.first as usize..=row.last as usize].fill(row.combining_class);
        if let Some(parts) = &row.canonical {
            canonical.insert(row.first, parts.clone());
        }
    }
    let mut decompositions = Vec::with_capacity(canonical.len());
    for &cp in canonical.keys() {
        let mut full = Vec::new();
        expand(&canonical, cp, &mut full);
        if full.len() > MAX_DECOMPOSITION {
            return Err(format!("U+{cp:04X} decomposes into {} code points", full.len()));
        }
        decompositions.push((cp, full));
    }
    Ok((runs(&ccc), decompositions))
}

type Lowercase = (Vec<(u32, u32)>, Vec<(u32, Vec<u32>)>);

fn lowercase(files: &Files<'_>) -> Result<Lowercase, String> {
    let rows = unicode_data("17.0.0 UnicodeData.txt", &files.read("17.0.0/ucd/UnicodeData.txt")?)?;
    let mut map: BTreeMap<u32, Vec<u32>> =
        rows.iter().filter_map(|r| r.lowercase.map(|l| (r.first, vec![l]))).collect();
    // The unconditional mappings of SpecialCasing.txt replace the simple ones, as in the standard library.
    let special = files.read("17.0.0/ucd/SpecialCasing.txt")?;
    for (n, line) in data_lines(&special) {
        let f: Vec<&str> = line.split(';').map(str::trim).collect();
        if f.len() < 4 {
            return Err(format!("17.0.0 SpecialCasing.txt:{n}: {} fields", f.len()));
        }
        if f.len() > 4 && !f[4].is_empty() {
            continue;
        }
        let cp = hex("17.0.0 SpecialCasing.txt", n, f[0])?;
        let lower = f[1]
            .split_whitespace()
            .map(|h| hex("17.0.0 SpecialCasing.txt", n, h))
            .collect::<Result<Vec<_>, _>>()?;
        map.insert(cp, lower);
    }
    let mut single = Vec::new();
    let mut expanded = Vec::new();
    for (cp, lower) in map {
        match lower[..] {
            [l] if l == cp => {}
            [l] => single.push((cp, l)),
            _ => expanded.push((cp, lower)),
        }
    }
    Ok((single, expanded))
}

fn categories(files: &Files<'_>) -> Result<Vec<(u32, u32, u8)>, String> {
    let rows = unicode_data("16.0.0 UnicodeData.txt", &files.read("16.0.0/ucd/UnicodeData.txt")?)?;
    let mut codes = vec![0u8; CODE_POINTS];
    for row in &rows {
        let code = CATEGORIES
            .iter()
            .position(|c| *c == row.category)
            .ok_or_else(|| format!("16.0.0 UnicodeData.txt: category '{}'", row.category))?;
        codes[row.first as usize..=row.last as usize].fill(code as u8);
    }
    // The pattern's `\s` is White_Space of 16.0.0; the tables keep one White_Space, that of 17.0.0, so both must be
    // the same.
    let white16 = binary_property(
        "16.0.0 PropList.txt",
        &files.read("16.0.0/ucd/PropList.txt")?,
        "White_Space",
    )?;
    let white17 = binary_property(
        "17.0.0 PropList.txt",
        &files.read("17.0.0/ucd/PropList.txt")?,
        "White_Space",
    )?;
    if white16 != white17 {
        return Err(
            "White_Space differs between 16.0.0 and 17.0.0: the tables need one of each".into()
        );
    }
    Ok(runs(&codes))
}

fn graphemes(files: &Files<'_>) -> Result<Vec<(u32, u32, u8)>, String> {
    let mut records = vec![0u8; CODE_POINTS];
    let breaks = files.read("17.0.0/ucd/auxiliary/GraphemeBreakProperty.txt")?;
    for (a, b, fields) in property_lines("GraphemeBreakProperty.txt", &breaks)? {
        let value = fields.first().copied().unwrap_or_default();
        let code = GRAPHEME_BREAKS
            .iter()
            .position(|v| *v == value)
            .ok_or_else(|| format!("GraphemeBreakProperty.txt: value '{value}'"))?;
        records[a as usize..=b as usize].iter_mut().for_each(|r| *r |= code as u8);
    }
    let emoji = files.read("17.0.0/ucd/emoji/emoji-data.txt")?;
    let pictographic = binary_property("emoji-data.txt", &emoji, "Extended_Pictographic")?;
    let derived = files.read("17.0.0/ucd/DerivedCoreProperties.txt")?;
    for (a, b, fields) in property_lines("DerivedCoreProperties.txt", &derived)? {
        if fields.first() != Some(&"InCB") {
            continue;
        }
        let value = fields.get(1).copied().unwrap_or_default();
        let code = INCB_VALUES
            .iter()
            .position(|v| *v == value)
            .ok_or_else(|| format!("DerivedCoreProperties.txt: InCB value '{value}'"))?;
        records[a as usize..=b as usize].iter_mut().for_each(|r| *r |= (code as u8) << INCB_SHIFT);
    }
    for (r, p) in records.iter_mut().zip(pictographic) {
        if p {
            *r |= GRAPHEME_PICTOGRAPHIC;
        }
    }
    Ok(runs(&records))
}

fn sentences(files: &Files<'_>) -> Result<Vec<(u32, u32, u8)>, String> {
    let mut codes = vec![0u8; CODE_POINTS];
    let breaks = files.read("17.0.0/ucd/auxiliary/SentenceBreakProperty.txt")?;
    for (a, b, fields) in property_lines("SentenceBreakProperty.txt", &breaks)? {
        let value = fields.first().copied().unwrap_or_default();
        let code = SENTENCE_BREAKS
            .iter()
            .position(|v| *v == value)
            .ok_or_else(|| format!("SentenceBreakProperty.txt: value '{value}'"))?;
        codes[a as usize..=b as usize].fill(code as u8);
    }
    Ok(runs(&codes))
}

/// The tables built from the files of the list under `root`.
pub fn build_embed(root: &Path) -> Result<EmbedTables, String> {
    let (dir, _) = crate::pinned(root, EMBED_LIST)?;
    let files = Files { dir: &dir };
    let (combining_classes, decompositions) = normalization(&files)?;
    let (lowercase, lowercase_expanded) = lowercase(&files)?;
    Ok(EmbedTables {
        classes: classes(&files)?,
        combining_classes,
        decompositions,
        lowercase,
        lowercase_expanded,
        categories: categories(&files)?,
        graphemes: graphemes(&files)?,
        sentences: sentences(&files)?,
    })
}

/// Entries per line of a written table.
const PER_LINE: usize = 4;

fn table<T>(
    out: &mut String,
    doc: &str,
    name: &str,
    ty: &str,
    items: &[T],
    item: impl Fn(&T) -> String,
) {
    let _ = writeln!(out, "\n/// {doc}");
    let _ = writeln!(out, "pub static {name}: &[{ty}] = &[");
    for chunk in items.chunks(PER_LINE) {
        let line: Vec<String> = chunk.iter().map(&item).collect();
        let _ = writeln!(out, "    {},", line.join(", "));
    }
    out.push_str("];\n");
}

fn codes(out: &mut String, prefix: &str, doc: &str, names: &[&str]) {
    for (code, name) in names.iter().enumerate() {
        let ident: String =
            name.chars().filter(|c| *c != '_').map(|c| c.to_ascii_uppercase()).collect();
        let _ = writeln!(out, "/// {doc} {name}.\npub const {prefix}_{ident}: u8 = {code};");
    }
}

fn range3((a, b, v): &(u32, u32, u8)) -> String {
    format!("(0x{a:04X}, 0x{b:04X}, 0x{v:02X})")
}

fn points(cps: &[u32]) -> String {
    let inner: Vec<String> = cps.iter().map(|c| format!("0x{c:04X}")).collect();
    format!("&[{}]", inner.join(", "))
}

impl EmbedTables {
    /// The Rust source of `tables.rs`.
    pub fn to_source(&self) -> String {
        let mut out = String::from(
            "//! The Unicode tables of the tokenizers (026 FR-019), generated by `cargo run -p teseladb-unicodegen -- \
             embed`\n//! from the files of `scripts/unicode-embed.sha256`; `scripts/ci.sh` checks they match. Do not \
             edit.\n//!\n//! Each table is in the Unicode version the reference tokenizer library follows for that \
             piece (the list's\n//! header says how it was found). Range tables are sorted, disjoint and leave out the \
             code points whose value is 0.\n\n",
        );
        for (name, bit, doc) in CLASS_FLAGS {
            let _ = writeln!(
                out,
                "/// Flag of [`CLASSES`]. {doc}\npub const {name}: u8 = 0x{bit:02X};"
            );
        }
        codes(
            &mut out,
            "GC",
            "Code in [`GENERAL_CATEGORIES`] of the general category",
            &CATEGORIES,
        );
        codes(
            &mut out,
            "GCB",
            "Code in the low four bits of [`GRAPHEME`] of Grapheme_Cluster_Break",
            &GRAPHEME_BREAKS,
        );
        let _ = writeln!(
            out,
            "/// Bit of [`GRAPHEME`]: Extended_Pictographic.\npub const GRAPHEME_PICTOGRAPHIC: u8 = 0x{GRAPHEME_PICTOGRAPHIC:02X};"
        );
        let _ = writeln!(
            out,
            "/// Shift of the Indic_Conjunct_Break code in [`GRAPHEME`].\npub const INCB_SHIFT: u8 = {INCB_SHIFT};"
        );
        codes(
            &mut out,
            "INCB",
            "Code in [`GRAPHEME`], after [`INCB_SHIFT`], of Indic_Conjunct_Break",
            &INCB_VALUES,
        );
        codes(&mut out, "SB", "Code in [`SENTENCE`] of Sentence_Break", &SENTENCE_BREAKS);
        let _ = writeln!(
            out,
            "/// The longest decomposition in [`DECOMPOSITIONS`], in code points.\npub const MAX_DECOMPOSITION: usize = {MAX_DECOMPOSITION};"
        );
        table(
            &mut out,
            "`(first, last, flags)` of the character classes the BERT normalizer and pre-tokenizer use: categories of \
             Unicode 8.0.0 read from the lines of `UnicodeData.txt` only, White_Space of 17.0.0.",
            "CLASSES",
            "(u32, u32, u8)",
            &self.classes,
            range3,
        );
        table(
            &mut out,
            "`(first, last, class)` of the non-zero canonical combining classes of Unicode 9.0.0.",
            "COMBINING_CLASSES",
            "(u32, u32, u8)",
            &self.combining_classes,
            range3,
        );
        table(
            &mut out,
            "`(code point, full canonical decomposition)` of Unicode 9.0.0, before canonical ordering; Hangul \
             syllables decompose by their algorithm.",
            "DECOMPOSITIONS",
            "(u32, &[u32])",
            &self.decompositions,
            |(c, d)| format!("(0x{c:04X}, {})", points(d)),
        );
        table(
            &mut out,
            "`(code point, lowercase)` of Unicode 17.0.0 where the lowercase is one other code point.",
            "LOWERCASE",
            "(u32, u32)",
            &self.lowercase,
            |(c, l)| format!("(0x{c:04X}, 0x{l:04X})"),
        );
        table(
            &mut out,
            "`(code point, lowercase)` of Unicode 17.0.0 where the lowercase has more than one code point.",
            "LOWERCASE_EXPANDED",
            "(u32, &[u32])",
            &self.lowercase_expanded,
            |(c, l)| format!("(0x{c:04X}, {})", points(l)),
        );
        table(
            &mut out,
            "`(first, last, code)` of the general categories of Unicode 16.0.0, those of the BPE pre-tokenizer's \
             pattern; a code point outside every range is unassigned.",
            "GENERAL_CATEGORIES",
            "(u32, u32, u8)",
            &self.categories,
            range3,
        );
        table(
            &mut out,
            "`(first, last, record)` of the grapheme properties of Unicode 17.0.0: Grapheme_Cluster_Break in the low \
             four bits, [`GRAPHEME_PICTOGRAPHIC`] and Indic_Conjunct_Break after [`INCB_SHIFT`].",
            "GRAPHEME",
            "(u32, u32, u8)",
            &self.graphemes,
            range3,
        );
        table(
            &mut out,
            "`(first, last, code)` of Sentence_Break of Unicode 17.0.0, the sentences of the chunkers.",
            "SENTENCE",
            "(u32, u32, u8)",
            &self.sentences,
            range3,
        );
        out
    }
}

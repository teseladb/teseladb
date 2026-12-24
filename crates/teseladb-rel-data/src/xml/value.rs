//! The type `xml`: how its values are read, checked and written, and the functions that make them.

use teseladb_rel_core::error::Severity;
use teseladb_rel_core::{
    Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, SqlState, states,
};
use teseladb_rel_nodes::XmlOptionType;
use teseladb_rel_types::encoding::{convert, names, of_client, server_to_client};

use super::decl::{self, Declaration};
use super::parser::{Options, Parser};
use super::report::Reports;
use super::save::{self, Style};
use super::tree::{Document, Kind, ROOT};
use super::values::{escape, text_of};
use crate::support::{Fail, Read, finish, soft};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("xml_in", |s, call| {
            let option = option(s);
            let value = call.arg(0)?.clone();
            let read = read(s, value.as_str()?, option, true);
            finish(call, read.map(|_| Some(value)))
        }),
        ("xml_out", |s, call| {
            written(s, call.arg_str(0)?, None).map(|text| Some(text.into_bytes().into()))
        }),
        ("xml_recv", receive),
        ("xml_send", |s, call| {
            let encoding = of_client(s);
            let text = written(s, call.arg_str(0)?, Some(encoding))?;
            server_to_client(s, &text.as_str().into()).map(Some)
        }),
        ("texttoxml", |s, call| {
            let option = option(s);
            let value = call.arg(0)?.clone();
            let read = read(s, value.as_str()?, option, true);
            finish(call, read.map(|_| Some(value)))
        }),
        ("xmltotext", |_, call| Ok(Some(call.arg(0)?.clone()))),
        ("xmlvalidate", |_, _| {
            Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, "xmlvalidate is not implemented"))
        }),
        ("xml_is_well_formed", |s, call| {
            let option = option(s);
            is_right(s, call.arg_str(0)?, option)
        }),
        ("xml_is_well_formed_document", |s, call| {
            is_right(s, call.arg_str(0)?, XmlOptionType::XmloptionDocument)
        }),
        ("xml_is_well_formed_content", |s, call| {
            is_right(s, call.arg_str(0)?, XmlOptionType::XmloptionContent)
        }),
        ("xmlcomment", comment),
        ("xmltext", |_, call| Ok(Some(save::special(call.arg_str(0)?).into_bytes().into()))),
        ("xmlconcat2", |_, call| match (call.arg_opt(0), call.arg_opt(1)) {
            (Some(a), Some(b)) => concat(&[a.as_str()?, b.as_str()?]),
            (one, other) => Ok(one.or(other).cloned()),
        }),
        // The analysis gives these no row of `pg_proc`: the executor finds them by their names.
        ("xmlconcat", |_, call| {
            let values = call.args.iter().skip(NAMED + 1).flatten();
            let values = values.map(Datum::as_str).collect::<SqlResult<Vec<_>>>()?;
            if values.is_empty() { Ok(None) } else { concat(&values) }
        }),
        ("xmlelement", element),
        ("xmlforest", forest),
        ("xmlparse", |s, call| {
            let (Some(text), Some(keeps_blanks)) = (value(call, 0), value(call, 1)) else {
                return Ok(None);
            };
            let read = read(s, text.as_str()?, call_option(call)?, keeps_blanks.as_bool()?);
            let text = text.clone();
            finish(call, read.map(|_| Some(text)))
        }),
        ("xmlpi", instruction),
        ("xmlroot", root),
        ("xmlserialize", |s, call| {
            let Some(text) = value(call, 0) else { return Ok(None) };
            let indents = call.arg_i32(INDENT)? != 0;
            serialize(s, text, call_option(call)?, indents).map(Some)
        }),
        ("xml_is_document", |s, call| match value(call, 0) {
            Some(text) => is_right(s, text.as_str()?, XmlOptionType::XmloptionDocument),
            None => Ok(None),
        }),
    ]);
}

/// The places of what those functions get before their arguments: the name, the names of the arguments, whether it is a
/// document, whether it is indented and how many arguments have a name.
const NAME: usize = 0;
const NAMES: usize = 1;
const OPTION: usize = 2;
const INDENT: usize = 3;
const NAMED: usize = 4;

/// The argument `n` of those after them.
fn value<'a>(call: &FnCall<'a>, n: usize) -> Option<&'a Datum> {
    call.args.get(NAMED + 1 + n)?.as_ref()
}

fn call_option(call: &FnCall<'_>) -> SqlResult<XmlOptionType> {
    Ok(match call.arg_i32(OPTION)? {
        0 => XmlOptionType::XmloptionDocument,
        _ => XmlOptionType::XmloptionContent,
    })
}

/// What the values that do not say it are.
fn option(s: &Session) -> XmlOptionType {
    match s.guc.get("xmloption") {
        Some(asked) if asked.eq_ignore_ascii_case("document") => XmlOptionType::XmloptionDocument,
        _ => XmlOptionType::XmloptionContent,
    }
}

/// An error with those of the analysis in its detail.
pub(super) fn error_of(state: SqlState, message: &str, detail: &str) -> SqlError {
    let error = SqlError::new(state, message);
    if detail.is_empty() { error } else { error.detail(detail) }
}

/// Sends the warnings of an analysis.
pub(super) fn warn(s: &Session, reports: &mut Reports) {
    for warning in std::mem::take(&mut reports.warnings) {
        s.notice(SqlError::message(Severity::Warning, states::WARNING, warning));
    }
}

/// Whether a content starts as a document with declarations, which has to be read as one.
fn has_doctype(text: &str) -> bool {
    let mut rest = text;
    loop {
        rest = rest.trim_start_matches([' ', '\t', '\r', '\n']);
        if let Some(after) = rest.strip_prefix("<!") {
            if after.starts_with("DOCTYPE") {
                return true;
            }
            let end = after.strip_prefix("--").and_then(|after| after.split_once("--"));
            match end.and_then(|(_, after)| after.strip_prefix('>')) {
                Some(after) => rest = after,
                None => return false,
            }
        } else if let Some((_, after)) = rest.strip_prefix("<?").and_then(|r| r.split_once("?>")) {
            rest = after;
        } else {
            return false;
        }
    }
}

/// A value that was read, and whether it was as a document.
struct Parsed {
    document: Document,
    is_document: bool,
}

/// Reads a value. What is wrong with its text is a soft error.
fn read(s: &Session, text: &str, option: XmlOptionType, keeps_blanks: bool) -> Read<Parsed> {
    let is_asked = option == XmlOptionType::XmloptionDocument;
    let mut content = text;
    if !is_asked {
        let declaration = decl::parse(text).map_err(|detail| {
            let message = "invalid XML content: invalid XML declaration";
            Fail::Soft(error_of(states::INVALID_XML_CONTENT, message, detail))
        })?;
        content = &text[declaration.length..];
    }
    let is_document = is_asked || has_doctype(content);
    let options = Options { replaces: is_document, defaults: is_document, keeps_blanks };
    let mut reports = Reports::new(false);
    let document = if is_document {
        let mut parser = Parser::new(text, options, &mut reports);
        if text.is_empty() {
            parser.error("switching encoding : no input");
        }
        parser.document()
    } else {
        Parser::new(content, options, &mut reports).content()
    };
    warn(s, &mut reports);
    if reports.failed {
        let (state, message) = if is_asked {
            (states::INVALID_XML_DOCUMENT, "invalid XML document")
        } else {
            (states::INVALID_XML_CONTENT, "invalid XML content")
        };
        return soft(error_of(state, message, &reports.errors));
    }
    Ok(Parsed { document, is_document })
}

fn is_right(s: &mut Session, text: &str, option: XmlOptionType) -> SqlResult<Option<Datum>> {
    match read(s, text, option, true) {
        Ok(_) => Ok(Some(true.into())),
        Err(Fail::Soft(_)) => Ok(Some(false.into())),
        Err(Fail::Hard(e)) => Err(e),
    }
}

/// The text of a value for a client. Its encoding is not said unless the client asks for the bytes of its own.
pub(super) fn written(s: &Session, text: &str, encoding: Option<i32>) -> SqlResult<String> {
    match decl::parse(text) {
        Ok(declaration) => {
            let Declaration { length, version, standalone, .. } = declaration;
            let mut out = decl::print(version.as_deref(), encoding, standalone);
            let mut rest = &text[length..];
            if out.is_empty() {
                // Without the declaration its line is not there either.
                rest = rest.strip_prefix('\n').unwrap_or(rest);
            }
            out.push_str(rest);
            Ok(out)
        }
        Err(detail) => {
            let message = "could not parse XML declaration in stored value";
            let warning = SqlError::message(Severity::Warning, states::DATA_CORRUPTED, message);
            s.notice(warning.detail(detail));
            Ok(text.to_owned())
        }
    }
}

fn receive(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let bytes = call.arg_bytes(0)?;
    // The declaration only has ASCII.
    let start = String::from_utf8_lossy(bytes);
    let encoding = match decl::parts(&start).encoding {
        None => names::UTF8,
        Some(name) => names::by_name(&name).ok_or_else(|| {
            let message = format!("invalid encoding name \"{name}\"");
            SqlError::new(states::INVALID_PARAMETER_VALUE, message)
        })?,
    };
    let text = if encoding == names::UTF8 {
        Datum::bytes(bytes)
    } else {
        Datum::bytes(convert(s, bytes, encoding, names::UTF8)?)
    };
    teseladb_rel_types::encoding::verify_text(names::UTF8, text.as_bytes()?)?;
    let option = option(s);
    read(s, text.as_str()?, option, true)?;
    Ok(Some(text))
}

fn comment(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let text = call.arg_str(0)?;
    if text.contains("--") || text.ends_with('-') {
        return Err(SqlError::new(states::INVALID_XML_COMMENT, "invalid XML comment"));
    }
    Ok(Some(format!("<!--{text}-->").into_bytes().into()))
}

/// Several values as one, with a declaration that is true for all of them.
fn concat(values: &[&str]) -> SqlResult<Option<Datum>> {
    let mut standalone = 1;
    let mut version: Option<String> = None;
    let mut is_same = true;
    let mut out = String::new();
    for text in values {
        let found = decl::parts(text);
        if found.standalone == 0 && standalone == 1 {
            standalone = 0;
        }
        if found.standalone < 0 {
            standalone = -1;
        }
        match (&version, found.version) {
            (_, None) => is_same = false,
            (None, found) => version = found,
            (Some(version), Some(found)) => is_same &= *version == found,
        }
        out.push_str(&text[found.length..]);
    }
    if is_same || standalone >= 0 {
        let version = version.filter(|_| is_same);
        out.insert_str(0, &decl::print(version.as_deref(), None, standalone));
    }
    Ok(Some(out.into_bytes().into()))
}

/// The arguments with a name that are not null, each with its text.
fn named(s: &mut Session, call: &FnCall<'_>, escapes: bool) -> SqlResult<Vec<(String, String)>> {
    let count = usize::try_from(call.arg_i32(NAMED)?).unwrap_or(0);
    let mut out = Vec::with_capacity(count);
    for (n, name) in call.arg_str(NAMES)?.split('\0').take(count).enumerate() {
        if let Some(value) = value(call, n) {
            let type_oid = type_of(call, n);
            out.push((name.to_owned(), text_of(s, value, type_oid, escapes)?));
        }
    }
    Ok(out)
}

fn type_of(call: &FnCall<'_>, n: usize) -> Oid {
    call.info.arg_types.get(NAMED + 1 + n).copied().unwrap_or(Oid::INVALID)
}

fn element(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let name = call.arg_str(NAME)?;
    let mut out = format!("<{name}");
    for (name, text) in named(s, call, false)? {
        out.push_str(&format!(" {name}=\""));
        save::attribute_text(&mut out, &text, true);
        out.push('"');
    }
    let first = usize::try_from(call.arg_i32(NAMED)?).unwrap_or(0);
    let mut has_content = false;
    for n in first..call.args.len().saturating_sub(NAMED + 1) {
        let Some(value) = value(call, n) else { continue };
        if !has_content {
            out.push('>');
            has_content = true;
        }
        out.push_str(&text_of(s, value, type_of(call, n), true)?);
    }
    out.push_str(&if has_content { format!("</{name}>") } else { "/>".to_owned() });
    Ok(Some(out.into_bytes().into()))
}

fn forest(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let named = named(s, call, true)?;
    if named.is_empty() {
        return Ok(None);
    }
    let out: String = named.iter().map(|(name, text)| format!("<{name}>{text}</{name}>")).collect();
    Ok(Some(out.into_bytes().into()))
}

fn instruction(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    const WRONG: &str = "invalid XML processing instruction";
    const STATE: SqlState = states::INVALID_XML_PROCESSING_INSTRUCTION;
    let name = call.arg_str(NAME)?;
    if name.eq_ignore_ascii_case("xml") {
        return Err(SqlError::new(STATE, WRONG)
            .detail(format!("XML processing instruction target name cannot be \"{name}\".")));
    }
    let mut out = format!("<?{name}");
    if call.args.len() > NAMED + 1 {
        let Some(text) = value(call, 0) else { return Ok(None) };
        let text = text.as_str()?;
        if text.contains("?>") {
            return Err(SqlError::new(STATE, WRONG)
                .detail("XML processing instruction cannot contain \"?>\"."));
        }
        out.push(' ');
        out.push_str(text.trim_start_matches(' '));
    }
    out.push_str("?>");
    Ok(Some(out.into_bytes().into()))
}

/// Changes the declaration of a value.
fn root(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    const YES: i32 = 0;
    const NO: i32 = 1;
    const NO_VALUE: i32 = 2;
    let Some(text) = value(call, 0) else { return Ok(None) };
    let text = text.as_str()?;
    let found = decl::parts(text);
    let version = value(call, 1).map(Datum::as_str).transpose()?;
    let asked = value(call, 2).map(Datum::as_i32).transpose()?;
    let standalone = match asked {
        Some(YES) => 1,
        Some(NO) => 0,
        Some(NO_VALUE) => -1,
        // It was left out.
        _ => found.standalone,
    };
    let mut out = decl::print(version, None, standalone);
    out.push_str(&text[found.length..]);
    Ok(Some(out.into_bytes().into()))
}

/// The text of a value, which can be checked to be a document and written with each element in its line.
fn serialize(
    s: &mut Session,
    value: &Datum,
    option: XmlOptionType,
    indents: bool,
) -> SqlResult<Datum> {
    let is_asked = option == XmlOptionType::XmloptionDocument;
    if !is_asked && !indents {
        return Ok(value.clone());
    }
    let text = value.as_str()?;
    let Parsed { document, is_document } = match read(s, text, option, !indents) {
        Ok(parsed) => parsed,
        Err(Fail::Soft(_)) => {
            return Err(SqlError::new(states::NOT_AN_XML_DOCUMENT, "not an XML document"));
        }
        Err(Fail::Hard(e)) => return Err(e),
    };
    if !indents {
        return Ok(value.clone());
    }
    let has_declaration = decl::parse(text).is_ok_and(|found| found.length > 0);
    let is_whole = is_document && has_declaration;
    let style = Style { indents: true, ascii_texts: !is_whole, ascii_attributes: false };
    let mut out = String::new();
    if is_document {
        if has_declaration {
            out.push_str(&save::declaration(&document));
        }
        out.push_str(&save::styled(&document, ROOT, style));
    } else {
        for (n, id) in document.nodes[ROOT].children.iter().enumerate() {
            if n > 0 && document.nodes[*id].kind != Kind::Text {
                out.push('\n');
            }
            out.push_str(&save::styled(&document, *id, style));
        }
    }
    if is_asked {
        out.truncate(out.trim_end_matches(['\n', '\r']).len());
    }
    Ok(out.into_bytes().into())
}

/// The text of a node a path found, as a value.
pub(super) fn of_item(document: &Document, item: super::xpath::Item) -> String {
    let kind = document.nodes[item.node].kind;
    if item.is_space() || matches!(kind, Kind::Attribute | Kind::Text) {
        return escape(&item.text(document));
    }
    save::node(document, item.node)
}

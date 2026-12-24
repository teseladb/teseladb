//! Translated from nodes/queryjumblefuncs.c of the reference (see NOTICE). The identifier of a query, the same for the
//! queries that only differ in their constants, and where those constants are in its text.

mod generated;
#[cfg(test)]
mod tests;

use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    A_Const, Alias, ArrayExpr, CoercionForm, Node, Param, ParamKind, Query, VariableSetStmt,
};
use teseladb_rel_types::hash::hash_bytes_extended;

use crate::lexer::{Scanner, is_space, keywords};
use generated as tag;

/// The bytes kept before they are replaced by their hash.
const BUFFER_SIZE: usize = 1024;
/// The first identifier the initial catalogs do not give by hand.
const FIRST_GENERATED_OID: u32 = 10_000;

/// Where a constant is in the text of a query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConstLocation {
    /// Its first byte.
    pub location: i32,
    /// Its bytes; `None` when it is not known or the constant is to be left as it is.
    pub length: Option<i32>,
    /// Whether it is a list of constants taken as one.
    pub squashed: bool,
    /// Whether it is a parameter of the client.
    pub extern_param: bool,
}

/// What the identifier of a query was made from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JumbleState {
    /// The constants, in the order they were found.
    pub locations: Vec<ConstLocation>,
    /// The highest number of a parameter of the client; 0 when there are lists taken as one, because then all of them take
    /// another number.
    pub highest_extern_param: i32,
    /// Whether there are such lists.
    pub has_squashed_lists: bool,
}

struct Jumble<'a> {
    s: &'a Session,
    state: JumbleState,
    buffer: Vec<u8>,
    /// The nulls since the last value, added as one number.
    nulls: u32,
}

impl Jumble<'_> {
    fn append(&mut self, bytes: &[u8]) {
        self.flush_nulls();
        self.write(bytes);
    }

    fn write(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.buffer.len() >= BUFFER_SIZE {
                let hash = hash_bytes_extended(&self.buffer, 0);
                self.buffer.clear();
                self.buffer.extend(hash.to_le_bytes());
            }
            let (now, later) = bytes.split_at(bytes.len().min(BUFFER_SIZE - self.buffer.len()));
            self.buffer.extend(now);
            bytes = later;
        }
    }

    fn null(&mut self) {
        self.nulls += 1;
    }

    fn flush_nulls(&mut self) {
        if self.nulls > 0 {
            let nulls = std::mem::take(&mut self.nulls);
            self.write(&nulls.to_le_bytes());
        }
    }

    fn string(&mut self, text: Option<&str>) {
        match text {
            Some(text) => {
                self.append(text.as_bytes());
                self.append(&[0]);
            }
            None => self.null(),
        }
    }

    fn tag(&mut self, tag: i32) -> SqlResult<()> {
        self.s.check_stack()?;
        self.append(&tag.to_le_bytes());
        Ok(())
    }

    fn location(&mut self, extern_param: bool, location: i32, length: Option<i32>) {
        if location >= 0 {
            let squashed = length.is_some();
            self.state.locations.push(ConstLocation { location, length, squashed, extern_param });
        }
    }

    fn optional(&mut self, node: Option<&Node>) -> SqlResult<()> {
        match node {
            Some(node) => self.node(node),
            None => {
                self.null();
                Ok(())
            }
        }
    }

    /// An empty list is a null.
    fn list(&mut self, list: &[Node]) -> SqlResult<()> {
        let tag = match list.first() {
            None => {
                self.null();
                return Ok(());
            }
            Some(Node::IntItem(_)) => tag::INT_LIST,
            Some(Node::OidItem(_)) => tag::OID_LIST,
            Some(Node::XidItem(_)) => tag::XID_LIST,
            Some(_) => tag::LIST,
        };
        self.tag(tag)?;
        list.iter().try_for_each(|n| self.node(n))
    }

    fn node(&mut self, node: &Node) -> SqlResult<()> {
        match node {
            Node::Null => self.null(),
            Node::IntItem(n) => self.append(&n.to_le_bytes()),
            Node::OidItem(n) => self.append(&n.0.to_le_bytes()),
            Node::XidItem(n) => self.append(&n.to_le_bytes()),
            Node::List(list) => self.list(list)?,
            Node::Integer(_)
            | Node::Float(_)
            | Node::Boolean(_)
            | Node::String(_)
            | Node::BitString(_) => self.value(node)?,
            node => {
                if !generated::node(self, node)? {
                    let message = format!("unrecognized node type: {}", node.tag());
                    let mut warning = SqlError::new(states::INTERNAL_ERROR, message);
                    warning.severity = Severity::Warning;
                    self.s.notice(warning);
                }
            }
        }
        Ok(())
    }

    fn value(&mut self, value: &Node) -> SqlResult<()> {
        match value {
            Node::Integer(n) => {
                self.tag(tag::INTEGER)?;
                self.append(&n.to_le_bytes());
            }
            Node::Boolean(b) => {
                self.tag(tag::BOOLEAN)?;
                self.append(&[u8::from(*b)]);
            }
            Node::Float(text) => {
                self.tag(tag::FLOAT)?;
                self.string(Some(text));
            }
            Node::String(text) => {
                self.tag(tag::STRING)?;
                self.string(Some(text));
            }
            Node::BitString(text) => {
                self.tag(tag::BIT_STRING)?;
                self.string(Some(text));
            }
            other => {
                let message = format!("unrecognized node type: {}", other.tag());
                return Err(SqlError::internal(message));
            }
        }
        Ok(())
    }
}

/// Whether an expression is a constant or a parameter of the client under conversions.
fn is_squashable(s: &Session, element: &Node) -> bool {
    let mut element = element;
    loop {
        element = match element {
            Node::RelabelType(n) => n.arg.as_ref().unwrap_or(&Node::Null),
            Node::CoerceViaIO(n) => n.arg.as_ref().unwrap_or(&Node::Null),
            Node::Const(_) => return true,
            Node::Param(n) => return n.paramkind == ParamKind::ParamExtern,
            Node::FuncExpr(f) => {
                let cast = matches!(
                    f.funcformat,
                    CoercionForm::CoerceImplicitCast | CoercionForm::CoerceExplicitCast
                );
                // The stack is looked at once for each level.
                return cast
                    && f.funcid.0 <= FIRST_GENERATED_OID
                    && f.args.iter().enumerate().all(|(i, arg)| {
                        matches!(arg, Node::Const(_))
                            || (i > 0 || s.check_stack().is_ok()) && is_squashable(s, arg)
                    });
            }
            _ => return false,
        };
    }
}

/// A list of two constants or more counts as one, however many it has.
fn elements(j: &mut Jumble<'_>, list: &[Node], array: &ArrayExpr) -> SqlResult<()> {
    let known = array.list_start > 0 && array.list_end > 0;
    if known && list.len() >= 2 && list.iter().all(|n| is_squashable(j.s, n)) {
        j.location(false, array.list_start + 1, Some(array.list_end - array.list_start - 1));
        j.state.has_squashed_lists = true;
        return Ok(());
    }
    j.list(list)
}

fn param(j: &mut Jumble<'_>, n: &Param) -> SqlResult<()> {
    j.tag(tag::PARAM)?;
    j.append(&(n.paramkind as i32).to_le_bytes());
    j.append(&n.paramid.to_le_bytes());
    j.append(&n.paramtype.0.to_le_bytes());
    if n.paramkind == ParamKind::ParamExtern {
        j.location(true, n.location, None);
        j.state.highest_extern_param = j.state.highest_extern_param.max(n.paramid);
    }
    Ok(())
}

fn a_const(j: &mut Jumble<'_>, n: &A_Const) -> SqlResult<()> {
    j.tag(tag::A_CONST)?;
    j.append(&[u8::from(n.isnull)]);
    if n.isnull { Ok(()) } else { j.value(&n.val) }
}

/// The arguments count only when the grammar says so.
fn variable_set_stmt(j: &mut Jumble<'_>, n: &VariableSetStmt) -> SqlResult<()> {
    j.tag(tag::VARIABLE_SET_STMT)?;
    j.append(&(n.kind as i32).to_le_bytes());
    j.string(n.name.as_deref());
    if n.jumble_args {
        j.list(&n.args)?;
    }
    j.append(&[u8::from(n.is_local)]);
    j.location(false, n.location, None);
    Ok(())
}

/// Of the alias of a table only its name counts, not those of its columns.
fn range_table_eref(j: &mut Jumble<'_>, eref: Option<&Alias>) {
    if let Some(alias) = eref {
        j.append(&tag::ALIAS.to_le_bytes());
        j.string(alias.aliasname.as_deref());
    }
}

/// Gives a query its identifier, which is never 0.
pub fn jumble_query(s: &Session, query: &mut Query) -> SqlResult<JumbleState> {
    let mut j = Jumble {
        s,
        state: JumbleState::default(),
        buffer: Vec::with_capacity(BUFFER_SIZE),
        nulls: 0,
    };
    generated::query(&mut j, query)?;
    j.flush_nulls();
    if j.state.has_squashed_lists {
        j.state.highest_extern_param = 0;
    }
    query.query_id = match hash_bytes_extended(&j.buffer, 0).cast_signed() {
        0 if query.utility_stmt.is_some() => 2,
        0 => 1,
        id => id,
    };
    Ok(j.state)
}

/// What is done with a query after its analysis, with its text and what its identifier was made from if it has one.
pub type AfterAnalysis = fn(&mut Session, &mut Query, &str, Option<&JumbleState>) -> SqlResult<()>;

/// What wants the identifiers of the queries, in a slot of the session.
#[derive(Clone, Copy, Debug, Default)]
pub struct QueryIds {
    /// Whether something needs them, so that they are made unless `compute_query_id` is off.
    pub wanted: bool,
    /// What is done after the analysis.
    pub after: Option<AfterAnalysis>,
}

/// Whether the queries have identifiers.
pub fn has_query_ids(s: &mut Session) -> bool {
    match s.guc.get("compute_query_id") {
        Some("off") => false,
        Some("on") => true,
        _ => s.slot::<QueryIds>().wanted,
    }
}

/// Ends the analysis of a statement: gives it its identifier, if they are made, and tells who wants to know. Whoever
/// analyses a statement of a client or of a function calls it, and also the commands that analyse the one they have inside.
pub fn identify(s: &mut Session, query: &mut Query, text: &str) -> SqlResult<()> {
    let state = if has_query_ids(s) { Some(jumble_query(s, query)?) } else { None };
    match s.slot::<QueryIds>().after {
        Some(after) => after(s, query, text, state.as_ref()),
        None => Ok(()),
    }
}

/// The part of a text that is one of its statements, without the spaces around it: its first byte and its length. The
/// location is -1 when it is not known, and the length is 0 up to the end.
pub fn clean_query_text(text: &str, location: i32, length: i32) -> (usize, usize) {
    let (start, end) = match usize::try_from(location) {
        Ok(start) => {
            let start = start.min(text.len());
            let end = usize::try_from(length).ok().filter(|n| *n > 0).map(|n| start + n);
            (start, end.unwrap_or(text.len()).min(text.len()))
        }
        Err(_) => (0, text.len()),
    };
    let part = &text.as_bytes()[start..end];
    let before = part.iter().take_while(|c| is_space(**c)).count();
    let after = part[before..].iter().rev().take_while(|c| is_space(**c)).count();
    (start + before, part.len() - before - after)
}

/// The constants of a query in the order of its text, each with its length. `query` starts `query_location` bytes after
/// the text the locations are of. A constant without a length is to be left as it is.
pub fn constant_lengths(
    s: &Session,
    state: &JumbleState,
    query: &str,
    query_location: i32,
) -> SqlResult<Vec<ConstLocation>> {
    let mut all = state.locations.clone();
    all.sort_by_key(|c| c.location);
    let mut scanner = Scanner::new(query, keywords());
    let mut before = None;
    for constant in &mut all {
        if before.replace(constant.location) == Some(constant.location) {
            constant.length = None;
            continue;
        }
        let Ok(start) = usize::try_from(constant.location - query_location) else { continue };
        if constant.squashed {
            continue;
        }
        let mut token = scanner.next(s)?;
        while token.kind != 0 && token.start < start {
            token = scanner.next(s)?;
        }
        // A minus sign before a constant is of the constant.
        if token.kind != 0 && query.as_bytes().get(start) == Some(&b'-') {
            token = scanner.next(s)?;
        }
        if token.kind == 0 {
            break;
        }
        constant.length = i32::try_from(token.end.saturating_sub(start)).ok();
    }
    Ok(all)
}

//! The trees of a statement in the log: `debug_print_raw_parse` and its family. Translated from nodes/print.c and from where
//! tcop of the reference prints them (see NOTICE).

use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::pipeline::{ParamTypes, Params, Pipeline};
use teseladb_rel_nodes::{CmdType, PlannedStmt, Query, RawStmt, Text, to_text_with_locations};

/// The columns of a line.
const LINE: usize = 78;
/// The columns that a level is moved to the right, and the most of all of them.
const INDENT: usize = 3;
const MOST_INDENT: usize = 60;

/// What the variables ask for, worked out again when one of them changes.
#[derive(Clone, Copy, Debug, Default)]
struct Wanted {
    version: Option<u64>,
    raw: bool,
    analyzed: bool,
    rewritten: bool,
    planned: bool,
    pretty: bool,
}

/// The stages of the session, which print nothing.
#[derive(Clone, Copy, Default)]
struct Silent(Pipeline);

fn wanted(s: &mut Session) -> Wanted {
    let version = Some(s.guc.version());
    let known = *s.slot::<Wanted>();
    if known.version == version {
        return known;
    }
    let on = |name| s.guc.on(name, false);
    let wanted = Wanted {
        version,
        raw: on("debug_print_raw_parse"),
        analyzed: on("debug_print_parse"),
        rewritten: on("debug_print_rewritten"),
        planned: on("debug_print_plan"),
        pretty: s.guc.on("debug_pretty_print", true),
    };
    *s.slot::<Wanted>() = wanted;
    wanted
}

/// The stages with those that say what they make.
pub(super) fn saying(s: &mut Session, stages: Pipeline) -> Pipeline {
    s.slot::<Silent>().0 = stages;
    Pipeline { analyze, rewrite, plan, ..stages }
}

/// The statements that a client sent.
pub(super) fn raw(s: &mut Session, statements: &[RawStmt]) {
    let wanted = wanted(s);
    if wanted.raw {
        say(s, "raw parse tree", &list(statements), wanted.pretty);
    }
}

fn analyze(s: &mut Session, raw: &RawStmt, text: &str, types: &mut ParamTypes) -> SqlResult<Query> {
    let make = s.slot::<Silent>().0.analyze;
    let query = make(s, raw, text, types)?;
    let wanted = wanted(s);
    if wanted.analyzed {
        say(s, "parse tree", &to_text_with_locations(&query), wanted.pretty);
    }
    if wanted.rewritten && query.command_type == CmdType::CmdUtility {
        // A command has no rules, and nobody asks for them.
        say(s, "rewritten parse tree", &list(std::slice::from_ref(&query)), wanted.pretty);
    }
    Ok(query)
}

fn rewrite(s: &mut Session, query: Query) -> SqlResult<Vec<Query>> {
    let make = s.slot::<Silent>().0.rewrite;
    let queries = make(s, query)?;
    let wanted = wanted(s);
    if wanted.rewritten {
        say(s, "rewritten parse tree", &list(&queries), wanted.pretty);
    }
    Ok(queries)
}

fn plan(
    s: &mut Session,
    query: Query,
    options: i32,
    params: Option<Params>,
) -> SqlResult<PlannedStmt> {
    let make = s.slot::<Silent>().0.plan;
    let plan = make(s, query, options, params)?;
    let wanted = wanted(s);
    if wanted.planned {
        say(s, "plan", &to_text_with_locations(&plan), wanted.pretty);
    }
    Ok(plan)
}

fn list(all: &[impl Text]) -> String {
    if all.is_empty() {
        return "<>".to_owned();
    }
    let all: Vec<String> = all.iter().map(to_text_with_locations).collect();
    format!("({})", all.join(" "))
}

/// `elog_node_display`.
fn say(s: &mut Session, title: &str, dump: &str, pretty: bool) {
    let shown = if pretty { indented(dump) } else { folded(dump) };
    let said = SqlError::message(Severity::Log, states::SUCCESSFUL_COMPLETION, format!("{title}:"));
    s.notice(said.detail(shown));
}

/// A tree in lines that end at a space (`format_node_dump`).
fn folded(dump: &str) -> String {
    let dump: Vec<char> = dump.chars().collect();
    let mut left = &dump[..];
    let mut out = String::new();
    while left.len() > LINE {
        let space = left[1..=LINE].iter().rposition(|c| *c == ' ').map(|at| at + 1);
        out.extend(&left[..space.unwrap_or(LINE)]);
        out.push('\n');
        left = &left[space.map_or(LINE, |at| at + 1)..];
    }
    if !left.is_empty() {
        out.extend(left);
        out.push('\n');
    }
    out
}

/// The lines of a tree as they are made.
#[derive(Default)]
struct Lines {
    out: String,
    line: String,
    /// The columns of the line.
    width: usize,
    level: usize,
}

impl Lines {
    fn margin(&self) -> usize {
        (self.level * INDENT).min(MOST_INDENT)
    }

    fn start(&mut self) {
        self.width = self.margin();
        self.line = " ".repeat(self.width);
    }

    fn push(&mut self, c: char) {
        self.line.push(c);
        self.width += 1;
    }

    fn end(&mut self) {
        self.out.push_str(&self.line);
        self.out.push('\n');
    }

    /// Ends the line if it has something.
    fn break_before(&mut self) {
        if self.width != self.margin() {
            self.end();
        }
    }
}

/// A tree with a line for each field, moved to the right by its level (`pretty_format_node_dump`).
fn indented(dump: &str) -> String {
    let mut lines = Lines::default();
    let mut rest = dump.chars().peekable();
    while let Some(c) = rest.next() {
        if lines.width >= LINE {
            lines.end();
            lines.start();
        }
        match c {
            '}' => {
                lines.break_before();
                lines.start();
                lines.push(c);
                lines.end();
                lines.level = lines.level.saturating_sub(1);
            }
            '{' => {
                lines.break_before();
                lines.level += 1;
                lines.start();
                lines.push(c);
                continue;
            }
            ':' => {
                lines.break_before();
                lines.start();
                lines.push(c);
                continue;
            }
            ')' if rest.peek() != Some(&')') => {
                lines.push(c);
                lines.end();
            }
            _ => {
                lines.push(c);
                continue;
            }
        }
        lines.start();
        while rest.next_if_eq(&' ').is_some() {}
    }
    if lines.width > 0 {
        lines.end();
    }
    lines.out
}

#[cfg(test)]
mod tests {
    use super::{folded, indented};

    #[test]
    fn a_line_ends_at_its_last_space_or_where_it_is_full() {
        assert_eq!(folded(""), "");
        assert_eq!(folded("{A :b 1}"), "{A :b 1}\n");
        let word = "x".repeat(78);
        assert_eq!(folded(&word), format!("{word}\n"));
        assert_eq!(folded(&format!("{word} y")), format!("{word}\ny\n"));
        assert_eq!(folded(&format!("{word}y")), format!("{word}\ny\n"));
        assert_eq!(folded(&format!("a {word}")), format!("a\n{word}\n"));
    }

    #[test]
    fn each_field_has_its_line() {
        let dump =
            "({RAWSTMT :stmt {VARIABLESHOWSTMT :name work_mem} :stmt_location 0 :stmt_len 13})";
        let shown = "(\n   {RAWSTMT \n   :stmt \n      {VARIABLESHOWSTMT \n      :name work_mem\n      }\n   \
                     :stmt_location 0 \n   :stmt_len 13\n   }\n)\n";
        assert_eq!(indented(dump), shown);
        let long = format!("{{A :b {}}}", "x".repeat(80));
        let shown = format!("   {{A \n   :b {}\n   {}\n   }}\n", "x".repeat(72), "x".repeat(8));
        assert_eq!(indented(&long), shown);
    }
}

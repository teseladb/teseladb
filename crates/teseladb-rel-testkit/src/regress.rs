//! Reads the files of the reference's battery and writes rows as its client does, so that a test can compare a piece of an
//! expected output (027 FR-017).

/// A statement of a file, or a command of the client, which starts with `\`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement<'a> {
    /// Its text, without what is around it.
    pub text: &'a str,
    /// Its line, from 1.
    pub line: usize,
}

/// Where a quoted text, a comment or a text between dollars that starts here ends.
fn skip(text: &str) -> Option<usize> {
    let until = |from: usize, mark: &str| {
        text.get(from..)?.find(mark).map(|i| from + i + mark.len()).or(Some(text.len()))
    };
    match text.as_bytes() {
        [b'-', b'-', ..] => until(2, "\n"),
        [b'/', b'*', ..] => {
            let (mut depth, mut at) = (0, 0);
            loop {
                let rest = text.get(at..)?;
                if rest.starts_with("/*") {
                    (depth, at) = (depth + 1, at + 2);
                } else if rest.starts_with("*/") {
                    (depth, at) = (depth - 1, at + 2);
                    if depth == 0 {
                        return Some(at);
                    }
                } else {
                    at += rest.chars().next()?.len_utf8();
                }
            }
        }
        [b'\'', ..] => until(1, "'"),
        [b'"', ..] => until(1, "\""),
        [b'E' | b'e', b'\'', ..] => {
            let mut escaped = false;
            let end = text.char_indices().skip(2).find(|(_, c)| {
                let end = *c == '\'' && !escaped;
                escaped = *c == '\\' && !escaped;
                end
            });
            Some(end.map_or(text.len(), |(i, _)| i + 1))
        }
        [b'$', ..] => {
            let tag = &text[..text[1..].find('$')? + 2];
            let word = &tag[1..tag.len() - 1];
            let named = word.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !word.starts_with(|c: char| c.is_ascii_digit());
            if named { until(tag.len(), tag) } else { None }
        }
        _ => None,
    }
}

/// The statements of a file, each one with its `;`.
pub fn statements(text: &str) -> Vec<Statement<'_>> {
    let (mut out, mut start, mut at, mut depth) = (Vec::new(), None, 0, 0i32);
    let mut previous = ' ';
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        let comment = rest.starts_with("--") || rest.starts_with("/*");
        let word = previous.is_alphanumeric() || previous == '_';
        if start.is_none() && c == '\\' {
            let end = rest.find('\n').unwrap_or(rest.len());
            out.push((at, at + end));
            at += end;
            continue;
        }
        if start.is_none() && !c.is_whitespace() && !comment {
            start = Some(at);
        }
        if let Some(end) = skip(rest).filter(|_| !(word && matches!(c, 'e' | 'E' | '$'))) {
            at += end;
            previous = ' ';
            continue;
        }
        previous = c;
        at += c.len_utf8();
        depth += i32::from(c == '(') - i32::from(c == ')');
        if c == ';' && depth <= 0 {
            out.extend(start.take().map(|s| (s, at)));
            depth = 0;
        }
    }
    out.extend(start.map(|s| (s, text.trim_end().len())));
    let line = |at: usize| text[..at].matches('\n').count() + 1;
    out.into_iter().map(|(s, e)| Statement { text: &text[s..e], line: line(s) }).collect()
}

/// Rows as the client writes them: titles in the middle, numbers to the right and how many there are.
pub fn table(columns: &[(&str, bool)], rows: &[Vec<Option<String>>]) -> String {
    let cell =
        |row: &Vec<Option<String>>, i: usize| row.get(i).cloned().flatten().unwrap_or_default();
    let width = |text: &str| text.lines().map(|l| l.chars().count()).max().unwrap_or(0);
    let widths: Vec<usize> = columns
        .iter()
        .enumerate()
        .map(|(i, (name, _))| {
            rows.iter().map(|r| width(&cell(r, i))).max().unwrap_or(0).max(width(name))
        })
        .collect();
    let mut out = String::new();
    let titles = columns.iter().zip(&widths).map(|((name, _), width)| format!(" {name:^width$} "));
    out += &titles.collect::<Vec<_>>().join("|");
    out += "\n";
    out += &widths.iter().map(|w| "-".repeat(w + 2)).collect::<Vec<_>>().join("+");
    out += "\n";
    for row in rows {
        let cells: Vec<Vec<String>> = (0..columns.len())
            .map(|i| cell(row, i).split('\n').map(str::to_owned).collect())
            .collect();
        let height = cells.iter().map(Vec::len).max().unwrap_or(1);
        for line in 0..height {
            for (i, ((_, right), width)) in columns.iter().zip(&widths).enumerate() {
                let text = cells[i].get(line).map_or("", String::as_str);
                let more = if line + 1 < cells[i].len() { '+' } else { ' ' };
                let last = i + 1 == columns.len();
                let padded = if *right {
                    format!(" {text:>width$}{more}")
                } else {
                    format!(" {text:<width$}{more}")
                };
                out += if last && more == ' ' { padded.trim_end_matches(' ') } else { &padded };
                out += if last { "\n" } else { "|" };
            }
        }
    }
    out + &format!("({} row{})\n", rows.len(), if rows.len() == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_cut_where_its_statements_end() {
        let text = "-- a; b\nselect 1;\n\\d t\ncreate function f() as $x$ a; b $x$;\nselect ';', E'\\';', a$b /* ; /* */ ; */ (1;2);\nend";
        let found = statements(text);
        let texts: Vec<_> = found.iter().map(|s| s.text).collect();
        let last = "select ';', E'\\';', a$b /* ; /* */ ; */ (1;2);";
        assert_eq!(
            texts,
            ["select 1;", "\\d t", "create function f() as $x$ a; b $x$;", last, "end"]
        );
        assert_eq!(found[1].line, 3);
    }

    #[test]
    fn rows_are_written_as_the_client_does() {
        let rows =
            vec![vec![Some("1".into()), Some("a\nbcd".into())], vec![None, Some("e".into())]];
        let expected = " id | name \n----+------\n  1 | a   +\n    | bcd\n    | e\n(2 rows)\n";
        assert_eq!(table(&[("id", true), ("name", false)], &rows), expected);
    }
}

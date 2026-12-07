//! The blocks of the `structure` strategy (026 T126, FR-022): Markdown or HTML, by `format`, read in steps without
//! building a tree.
//!
//! [`BlockReader::next`] gives the block that starts at a position and keeps between calls only what the next line
//! or tag needs: in Markdown, the kind of the block in progress, whether a blank line came, the fence of an open code
//! block and the indents of the open list items; in HTML, the stack of open block elements. Both stacks hold
//! [`MAX_NESTING`] levels: what nests deeper is read as text of the block of the last level. A block that goes on
//! past [`BLOCK_SCAN_BYTES`] is given in pieces, each marked as going on.
//!
//! Markdown blocks are ATX headings, paragraphs, list items (with their indented lines), quotes (a change of depth
//! starts a block) and fenced code blocks; blank lines belong to the block before them. HTML blocks start at the
//! opening tag of a block element and end after its closing tag; comments and the text of `script`, `style`,
//! `textarea` and `title` open nothing, and an element left open ends where an enclosing one closes. The blocks of a
//! text tile it from its first byte to its last.

use super::{Format, MAX_NESTING};

/// The most bytes of a block given at once; a longer block comes in pieces. Under Miri, which interprets the tests one
/// instruction at a time and takes milliseconds per character, 1 KiB, so that a test of a block past the scan reads a
/// kilobyte or two and not the 64 KiB of a build.
pub const BLOCK_SCAN_BYTES: usize = if cfg!(miri) { 1024 } else { 64 * 1024 };

/// A block of a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    /// First byte.
    pub start: usize,
    /// Byte after the last.
    pub end: usize,
    /// It is a heading: a passage starts at it.
    pub heading: bool,
    /// It is cut at [`BLOCK_SCAN_BYTES`] and the next piece goes on with it.
    pub continues: bool,
}

/// The kind of the Markdown block in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// No line with text yet.
    Empty,
    /// A paragraph at a quote depth.
    Paragraph(usize),
    /// A list item.
    Item,
    /// A fenced code block: the fence character and its length.
    Code(u8, usize),
    /// A heading or a closed code block: the next line with text starts a block.
    Closed,
}

/// The block elements of HTML; the index of a name is its code in the stack.
const BLOCK_ELEMENTS: [&str; 37] = [
    "address",
    "article",
    "aside",
    "blockquote",
    "body",
    "dd",
    "details",
    "dialog",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "td",
    "th",
    "tr",
];
/// Elements whose text is not markup.
const RAW_TEXT: [&str; 4] = ["script", "style", "textarea", "title"];

/// Reads the blocks of a text in steps.
#[derive(Debug)]
pub struct BlockReader {
    format: Format,
    /// The block in progress was cut and goes on.
    continuing: bool,
    has_content: bool,
    heading: bool,
    // Markdown.
    kind: Kind,
    after_blank: bool,
    indents: [usize; MAX_NESTING],
    depth: usize,
    // HTML.
    open: [u8; MAX_NESTING],
    open_len: usize,
    /// Elements open past the last level.
    overflow: usize,
    /// A block element closed: the next text or inline tag starts a block. Its closing tag is content of the block, so
    /// the block has content whenever this is set.
    closed: bool,
}

impl BlockReader {
    /// A reader of `format` at the start of a text.
    pub fn new(format: Format) -> Self {
        Self {
            format,
            continuing: false,
            has_content: false,
            heading: false,
            kind: Kind::Empty,
            after_blank: false,
            indents: [0; MAX_NESTING],
            depth: 0,
            open: [0; MAX_NESTING],
            open_len: 0,
            overflow: 0,
            closed: false,
        }
    }

    /// The block of `text` that starts at `from`, a position this reader gave as the end of the one before (0 first).
    pub fn next(&mut self, text: &str, from: usize) -> Block {
        if !self.continuing {
            self.has_content = false;
            self.heading = false;
            self.closed = false;
        }
        self.continuing = false;
        let end = match self.format {
            Format::Markdown => self.markdown(text, from),
            Format::Html => self.html(text, from),
        };
        Block { start: from, end, heading: self.heading, continues: self.continuing }
    }

    /// Whether the block has gone past its scan and must be cut at `at`.
    fn cut_at(&mut self, from: usize, at: usize) -> bool {
        if self.has_content && at - from >= BLOCK_SCAN_BYTES {
            self.continuing = true;
            return true;
        }
        false
    }

    fn markdown(&mut self, text: &str, from: usize) -> usize {
        let mut at = from;
        while at < text.len() {
            if self.cut_at(from, at) {
                return at;
            }
            let line_end = text[at..].find('\n').map_or(text.len(), |i| at + i + 1);
            let line = &text[at..line_end];
            if self.markdown_line(line) {
                return at;
            }
            at = line_end;
        }
        text.len()
    }

    /// Reads `line` into the block in progress; true when it starts a new block and is left for the next one.
    fn markdown_line(&mut self, line: &str) -> bool {
        let (quotes, rest) = strip_quotes(line);
        let quotes = quotes.min(MAX_NESTING);
        if let Kind::Code(fence, len) = self.kind {
            if is_fence(rest).is_some_and(|(f, l)| f == fence && l >= len) {
                self.kind = Kind::Closed;
            }
            return false;
        }
        if rest.trim().is_empty() {
            self.after_blank = true;
            return false;
        }
        let heading = heading_level(rest);
        // An item nested past the last level is text of the item of that level.
        let item = list_item(rest).filter(|i| self.item_depth(*i) <= MAX_NESTING);
        let (starts, kind) = if heading {
            (true, Kind::Closed)
        } else if let Some((fence, len)) = is_fence(rest) {
            (true, Kind::Code(fence, len))
        } else if item.is_some() {
            (true, Kind::Item)
        } else {
            let goes_on = !self.after_blank
                && match self.kind {
                    Kind::Paragraph(q) => q == quotes,
                    Kind::Item => true,
                    Kind::Empty | Kind::Code(..) | Kind::Closed => false,
                };
            if goes_on { (false, self.kind) } else { (true, Kind::Paragraph(quotes)) }
        };
        if starts && self.has_content {
            return true;
        }
        if starts {
            self.heading = heading;
            if let Some(indent) = item {
                self.push_item(indent);
            }
        }
        self.kind = kind;
        self.after_blank = false;
        self.has_content = true;
        false
    }

    /// The depth a list item of `indent` would have.
    fn item_depth(&self, indent: usize) -> usize {
        self.indents[..self.depth].iter().filter(|&&i| i < indent).count() + 1
    }

    /// Pushes an item of `indent`, which [`Self::item_depth`] puts at [`MAX_NESTING`] or less: the indents left
    /// after the pops are those under `indent`, one fewer than its depth, so there is room for it.
    fn push_item(&mut self, indent: usize) {
        while self.depth > 0 && self.indents[self.depth - 1] >= indent {
            self.depth -= 1;
        }
        self.indents[self.depth] = indent;
        self.depth += 1;
    }

    fn html(&mut self, text: &str, from: usize) -> usize {
        let bytes = text.as_bytes();
        let mut at = from;
        while at < text.len() {
            if self.cut_at(from, at) {
                return at;
            }
            if bytes[at] != b'<' {
                let next = text[at..].find('<').map_or(text.len(), |i| at + i);
                if !text[at..next].trim().is_empty() {
                    if self.closed {
                        return at;
                    }
                    self.closed = false;
                }
                self.has_content = true;
                at = next;
                continue;
            }
            if text[at..].starts_with("<!--") {
                at = text[at..].find("-->").map_or(text.len(), |i| at + i + 3);
                self.has_content = true;
                continue;
            }
            let Some(close) = text[at..].find('>').map(|i| at + i + 1) else {
                // A `<` that opens no tag is text.
                at = text.len();
                self.has_content = true;
                continue;
            };
            let tag = &text[at + 1..close - 1];
            let (closing, name) = match tag.strip_prefix('/') {
                Some(name) => (true, tag_name(name)),
                None => (false, tag_name(tag)),
            };
            let block = BLOCK_ELEMENTS.iter().position(|e| e.eq_ignore_ascii_case(name));
            match (closing, block) {
                (true, Some(code)) => self.close_element(code as u8),
                (false, Some(code)) => {
                    if self.overflow == 0 && self.open_len < MAX_NESTING {
                        if self.has_content {
                            return at;
                        }
                        self.heading = is_heading_element(name);
                        if !name.eq_ignore_ascii_case("hr") && !tag.ends_with('/') {
                            self.open[self.open_len] = code as u8;
                            self.open_len += 1;
                        }
                    } else if !name.eq_ignore_ascii_case("hr") {
                        self.overflow += 1;
                    }
                    self.closed = false;
                }
                (false, None) => {
                    if self.closed && !tag.starts_with('!') {
                        return at;
                    }
                    self.closed = false;
                    if RAW_TEXT.iter().any(|r| r.eq_ignore_ascii_case(name)) {
                        self.has_content = true;
                        at = raw_text_end(text, close, name);
                        continue;
                    }
                }
                (true, None) => {}
            }
            self.has_content = true;
            at = close;
        }
        text.len()
    }

    /// A closing tag of the block element `code`: the elements it encloses close with it.
    fn close_element(&mut self, code: u8) {
        if self.overflow > 0 {
            self.overflow -= 1;
            return;
        }
        if let Some(i) = self.open[..self.open_len].iter().rposition(|&c| c == code) {
            self.open_len = i;
            self.closed = true;
        }
    }
}

/// Where the text of the raw element `name` that starts at `from` ends: at its closing tag, or at the end.
fn raw_text_end(text: &str, from: usize, name: &str) -> usize {
    let mut at = from;
    while let Some(i) = text[at..].find("</") {
        let tag = at + i + 2;
        let candidate = text.as_bytes().get(tag..tag + name.len());
        if candidate.is_some_and(|c| c.eq_ignore_ascii_case(name.as_bytes())) {
            return at + i;
        }
        at = tag;
    }
    text.len()
}

/// `h1` to `h6`.
fn is_heading_element(name: &str) -> bool {
    matches!(name.as_bytes(), [b'h' | b'H', b'1'..=b'6'])
}

/// The name of a tag from the text after `<` or `</`.
fn tag_name(tag: &str) -> &str {
    let end = tag.find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(tag.len());
    &tag[..end]
}

/// The quote depth of a line and the line after its markers.
fn strip_quotes(line: &str) -> (usize, &str) {
    let mut rest = line;
    let mut depth = 0;
    loop {
        let trimmed = rest.trim_start_matches(' ');
        if rest.len() - trimmed.len() > 3 {
            break;
        }
        let Some(after) = trimmed.strip_prefix('>') else { break };
        depth += 1;
        rest = after.strip_prefix(' ').unwrap_or(after);
    }
    (depth, rest)
}

/// An ATX heading: up to three spaces, one to six `#` and a space or the end of the line.
fn heading_level(line: &str) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
    let after = &trimmed[hashes..];
    (1..=6).contains(&hashes) && (after.is_empty() || after.starts_with([' ', '\t', '\n', '\r']))
}

/// A fence of three or more backticks or tildes: its character and length.
fn is_fence(line: &str) -> Option<(u8, usize)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let fence = *trimmed.as_bytes().first()?;
    if fence != b'`' && fence != b'~' {
        return None;
    }
    let len = trimmed.bytes().take_while(|&b| b == fence).count();
    (len >= 3).then_some((fence, len))
}

/// A list item marker (`-`, `*`, `+` or a number with `.` or `)`, then a space or the end): its indent.
fn list_item(line: &str) -> Option<usize> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let indent = line.len() - trimmed.len();
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    // A line that starts with a sign has no digits before it.
    let marker = match trimmed.as_bytes().first()? {
        b'-' | b'*' | b'+' => 1,
        _ if (1..=9).contains(&digits)
            && matches!(trimmed.as_bytes().get(digits), Some(b'.' | b')')) =>
        {
            digits + 1
        }
        _ => return None,
    };
    let after = &trimmed[marker..];
    (after.is_empty() || after.starts_with([' ', '\t', '\n', '\r'])).then_some(indent)
}

/// The blocks of the whole of `text`.
pub fn blocks(text: &str, format: Format) -> Vec<Block> {
    let mut reader = BlockReader::new(format);
    let mut out = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let block = reader.next(text, at);
        at = block.end;
        out.push(block);
    }
    out
}

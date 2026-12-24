//! The errors and the warnings of the analysis of a document, with the line they are in and a mark under the place.

/// What an error is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum About {
    /// The document is not well formed.
    Form,
    /// Its prefixes and its namespaces, which only matter to who looks for its nodes.
    Spaces,
}

/// The errors found, together.
#[derive(Debug, Default)]
pub(super) struct Reports {
    /// Whether the namespaces also matter.
    pub strict: bool,
    /// The errors, one after another.
    pub errors: String,
    pub failed: bool,
    pub warnings: Vec<String>,
}

/// Where an error is: the text that was being read, the place in it and the line.
#[derive(Clone, Copy)]
pub(super) struct Place<'a> {
    pub text: &'a [u8],
    pub at: usize,
    pub line: u32,
}

/// The most bytes of a line that are shown.
const WIDTH: usize = 80;

impl Place<'_> {
    /// The line before the place, up to 80 bytes, and a mark under it.
    fn shown(self) -> String {
        let is_end = |b: u8| b == b'\n' || b == b'\r';
        // The end of the text has a zero, as in the reference.
        let byte = |at: usize| self.text.get(at).copied().unwrap_or(0);
        let mut start = self.at;
        while start > 0 && is_end(byte(start)) {
            start -= 1;
        }
        let mut width = 0;
        while width < WIDTH && start > 0 && !is_end(byte(start)) {
            start -= 1;
            width += 1;
        }
        if is_end(byte(start)) {
            start += 1;
        }
        let rest = self.text.get(start..).unwrap_or_default();
        let end = rest.iter().position(|b| is_end(*b)).unwrap_or(rest.len()).min(WIDTH);
        let line = &rest[..end];
        let before = self.at.saturating_sub(start).min(WIDTH - 1).min(line.len());
        let blank = line[..before].iter().map(|b| if *b == b'\t' { '\t' } else { ' ' });
        let blank: String = blank.collect();
        format!("{}\n{blank}^", String::from_utf8_lossy(line))
    }
}

impl Reports {
    pub fn new(strict: bool) -> Reports {
        Reports { strict, ..Reports::default() }
    }

    fn matters(&self, about: About) -> bool {
        self.strict || about == About::Form
    }

    pub fn error(&mut self, about: About, message: &str, place: Option<Place<'_>>) {
        if !self.matters(about) {
            return;
        }
        self.add(&text_of(message, place));
    }

    /// An error of an element, which matters as much as those of the namespaces.
    pub fn error_in(&mut self, element: &str, message: &str, place: Place<'_>) {
        if self.strict {
            let text =
                format!("line {}: element {element}: {message}\n{}", place.line, place.shown());
            self.add(&text);
        }
    }

    fn add(&mut self, text: &str) {
        if !self.errors.is_empty() {
            self.errors.push('\n');
        }
        self.errors.push_str(text);
        self.failed = true;
    }

    pub fn warn(&mut self, about: About, message: &str, place: Place<'_>) {
        if self.matters(about) {
            self.warnings.push(text_of(message, Some(place)));
        }
    }
}

fn text_of(message: &str, place: Option<Place<'_>>) -> String {
    let message = message.trim_end_matches('\n');
    match place {
        None => message.to_owned(),
        Some(place) => format!("line {}: {message}\n{}", place.line, place.shown()),
    }
}

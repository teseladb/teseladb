//! Translated from replication/repl_gram.y and replication/repl_scanner.l of the reference (see NOTICE): the commands of a
//! connection of replication.

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_parse::lexer::{downcase_truncate, truncate_identifier};

use super::super::Lsn;

/// The words. They are only read in upper case.
const WORDS: [&str; 24] = [
    "BASE_BACKUP",
    "IDENTIFY_SYSTEM",
    "READ_REPLICATION_SLOT",
    SHOW,
    "TIMELINE",
    "START_REPLICATION",
    "CREATE_REPLICATION_SLOT",
    "DROP_REPLICATION_SLOT",
    "ALTER_REPLICATION_SLOT",
    "TIMELINE_HISTORY",
    "PHYSICAL",
    "RESERVE_WAL",
    "LOGICAL",
    "SLOT",
    "TEMPORARY",
    "TWO_PHASE",
    "EXPORT_SNAPSHOT",
    "NOEXPORT_SNAPSHOT",
    "USE_SNAPSHOT",
    "WAIT",
    "UPLOAD_MANIFEST",
    "(",
    ")",
    ",",
];
const SHOW: &str = "SHOW";
/// The words that begin a command.
const FIRST: [&str; 10] = [
    "IDENTIFY_SYSTEM",
    "BASE_BACKUP",
    "START_REPLICATION",
    "CREATE_REPLICATION_SLOT",
    "DROP_REPLICATION_SLOT",
    "ALTER_REPLICATION_SLOT",
    "READ_REPLICATION_SLOT",
    "TIMELINE_HISTORY",
    "UPLOAD_MANIFEST",
    SHOW,
];

/// The value of an option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Arg {
    /// None was given.
    None,
    Text(String),
    Number(u32),
}

/// An option with its value.
pub(crate) type Opt = (String, Arg);

impl Arg {
    /// `defGetString`.
    pub(crate) fn text(&self, name: &str) -> SqlResult<String> {
        match self {
            Arg::None => Err(syntax(format!("{name} requires a parameter"))),
            Arg::Text(text) => Ok(text.clone()),
            Arg::Number(n) => Ok(n.to_string()),
        }
    }

    /// `defGetBoolean`.
    pub(crate) fn bool(&self, name: &str) -> SqlResult<bool> {
        let given = match self {
            Arg::None | Arg::Number(1) => Some(true),
            Arg::Number(0) => Some(false),
            Arg::Number(_) => None,
            Arg::Text(text) => match text.to_ascii_lowercase().as_str() {
                "true" | "on" => Some(true),
                "false" | "off" => Some(false),
                _ => None,
            },
        };
        given.ok_or_else(|| syntax(format!("{name} requires a Boolean value")))
    }
}

/// A command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    IdentifySystem,
    ReadSlot(String),
    BaseBackup,
    /// Of a plugin, if it is a logical one.
    CreateSlot {
        name: String,
        temporary: bool,
        plugin: Option<String>,
        options: Vec<Opt>,
    },
    DropSlot {
        name: String,
        wait: bool,
    },
    AlterSlot {
        name: String,
        options: Vec<Opt>,
    },
    StartPhysical,
    StartLogical {
        slot: String,
        from: Lsn,
        options: Vec<Opt>,
    },
    TimelineHistory(u32),
    Show(String),
    UploadManifest,
}

impl Command {
    /// Its tag.
    pub(crate) fn tag(&self) -> &'static str {
        match self {
            Command::IdentifySystem => "IDENTIFY_SYSTEM",
            Command::ReadSlot(_) => "READ_REPLICATION_SLOT",
            Command::BaseBackup => "BASE_BACKUP",
            Command::CreateSlot { .. } => "CREATE_REPLICATION_SLOT",
            Command::DropSlot { .. } => "DROP_REPLICATION_SLOT",
            Command::AlterSlot { .. } => "ALTER_REPLICATION_SLOT",
            Command::StartPhysical | Command::StartLogical { .. } => "START_REPLICATION",
            Command::TimelineHistory(_) => "TIMELINE_HISTORY",
            Command::Show(_) => SHOW,
            Command::UploadManifest => "UPLOAD_MANIFEST",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word(&'static str),
    Ident(String),
    Text(String),
    Number(u32),
    Position(Lsn),
    /// Something that no command has.
    Other,
    End,
}

fn syntax(text: impl Into<String>) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, text)
}

fn wrong() -> SqlError {
    syntax("syntax error")
}

struct Parser<'a> {
    s: &'a Session,
    left: &'a str,
    /// The token that was looked at and not taken.
    next: Option<Token>,
}

fn starts_name(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

/// What is in quotes, with the doubled ones as one, and what is left after them.
fn quoted(text: &str, quote: char) -> SqlResult<(String, &str)> {
    let mut out = String::new();
    let mut left = text;
    loop {
        let at = left.find(quote).ok_or_else(|| syntax("unterminated quoted string"))?;
        out.push_str(&left[..at]);
        left = &left[at + quote.len_utf8()..];
        let Some(more) = left.strip_prefix(quote) else { return Ok((out, left)) };
        out.push(quote);
        left = more;
    }
}

/// A position: two numbers in hexadecimal. Its length and its value.
fn position(text: &str) -> Option<(usize, Lsn)> {
    /// How many digits of the second number are read.
    const LOW: usize = 8;
    let digits = |t: &str| t.bytes().take_while(u8::is_ascii_hexdigit).count();
    let high = digits(text);
    let rest = text[high..].strip_prefix('/')?;
    let low = digits(rest);
    if high == 0 || low == 0 {
        return None;
    }
    let last = high - high.min(LOW);
    let number = |t: &str| Lsn::from_str_radix(t, 16).ok();
    let at = number(&text[last..high])? << 32 | number(&rest[..low.min(LOW)])?;
    Some((high + 1 + low, at))
}

impl<'a> Parser<'a> {
    fn new(s: &'a Session, text: &'a str) -> Parser<'a> {
        Parser { s, left: text, next: None }
    }

    fn token(&mut self) -> SqlResult<Token> {
        match self.next.take() {
            Some(token) => Ok(token),
            None => self.read(),
        }
    }

    fn read(&mut self) -> SqlResult<Token> {
        self.left = self.left.trim_start_matches([' ', '\t', '\n', '\r', '\x0c', '\x0b']);
        let text = self.left;
        let Some(first) = text.chars().next() else { return Ok(Token::End) };
        if let Some((length, at)) = position(text) {
            self.left = &text[length..];
            return Ok(Token::Position(at));
        }
        if first.is_ascii_digit() {
            let end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
            self.left = &text[end..];
            let number = text[..end].parse::<u64>().unwrap_or(u64::MAX);
            return Ok(Token::Number(number as u32));
        }
        if first == '\'' {
            let (value, left) = quoted(&text[1..], '\'')?;
            self.left = left;
            return Ok(Token::Text(value));
        }
        if first == '"' {
            let (name, left) = quoted(&text[1..], '"')?;
            self.left = left;
            return Ok(Token::Ident(truncate_identifier(self.s, name)));
        }
        if !starts_name(first) {
            self.left = &text[first.len_utf8()..];
            let mark = WORDS.iter().find(|w| w.starts_with(first));
            return Ok(match first {
                ';' if self.left.trim().is_empty() => Token::End,
                _ => mark.map_or(Token::Other, |w| Token::Word(w)),
            });
        }
        let is_more = |c: char| starts_name(c) || c.is_ascii_digit() || c == '$';
        let end = text.find(|c| !is_more(c)).unwrap_or(text.len());
        self.left = &text[end..];
        let word = WORDS.iter().find(|w| **w == &text[..end]);
        Ok(match word {
            Some(word) => Token::Word(word),
            None => Token::Ident(downcase_truncate(self.s, &text[..end])),
        })
    }

    /// Takes a word if it comes next.
    fn takes(&mut self, word: &str) -> SqlResult<bool> {
        let token = self.token()?;
        if token == Token::End || matches!(&token, Token::Word(w) if *w == word) {
            let is_it = token != Token::End;
            self.next = (!is_it).then_some(token);
            return Ok(is_it);
        }
        self.next = Some(token);
        Ok(false)
    }

    fn needs(&mut self, word: &str) -> SqlResult<()> {
        if self.takes(word)? { Ok(()) } else { Err(wrong()) }
    }

    fn name(&mut self) -> SqlResult<String> {
        match self.token()? {
            Token::Ident(name) => Ok(name),
            _ => Err(wrong()),
        }
    }

    /// A name with the ones it is in.
    fn long_name(&mut self) -> SqlResult<String> {
        let mut name = self.name()?;
        loop {
            self.left = self.left.trim_start();
            let Some(left) = self.left.strip_prefix('.') else { return Ok(name) };
            self.left = left;
            name = format!("{name}.{}", self.name()?);
        }
    }

    fn position(&mut self) -> SqlResult<Lsn> {
        match self.token()? {
            Token::Position(at) => Ok(at),
            _ => Err(wrong()),
        }
    }

    fn timeline(&mut self) -> SqlResult<u32> {
        match self.token()? {
            Token::Number(0) => Err(syntax("invalid timeline 0")),
            Token::Number(n) => Ok(n),
            _ => Err(wrong()),
        }
    }

    /// Options between parentheses, the first of which was read: `generic_option_list`.
    fn options(&mut self) -> SqlResult<Vec<Opt>> {
        let mut out = Vec::new();
        loop {
            let name = match self.token()? {
                Token::Ident(name) => name,
                Token::Word(word) if word.len() > 1 && word != "READ_REPLICATION_SLOT" => {
                    word.to_ascii_lowercase()
                }
                _ => return Err(wrong()),
            };
            let arg = match self.token()? {
                Token::Ident(text) | Token::Text(text) => Arg::Text(text),
                Token::Number(n) => Arg::Number(n),
                other => {
                    self.next = Some(other);
                    Arg::None
                }
            };
            out.push((name, arg));
            if !self.takes(",")? {
                self.needs(")")?;
                return Ok(out);
            }
        }
    }

    /// Those of what writes the changes: `plugin_options`.
    fn plugin_options(&mut self) -> SqlResult<Vec<Opt>> {
        let mut out = Vec::new();
        if !self.takes("(")? {
            return Ok(out);
        }
        loop {
            let name = self.name()?;
            let arg = match self.token()? {
                Token::Text(text) => Arg::Text(text),
                other => {
                    self.next = Some(other);
                    Arg::None
                }
            };
            out.push((name, arg));
            if !self.takes(",")? {
                self.needs(")")?;
                return Ok(out);
            }
        }
    }

    /// `create_slot_options`, with those of before.
    fn slot_options(&mut self) -> SqlResult<Vec<Opt>> {
        if self.takes("(")? {
            return self.options();
        }
        let mut out = Vec::new();
        loop {
            let token = self.token()?;
            let snapshot = |to: &str| ("snapshot".to_owned(), Arg::Text(to.to_owned()));
            out.push(match token {
                Token::Word("EXPORT_SNAPSHOT") => snapshot("export"),
                Token::Word("NOEXPORT_SNAPSHOT") => snapshot("nothing"),
                Token::Word("USE_SNAPSHOT") => snapshot("use"),
                Token::Word("RESERVE_WAL") => ("reserve_wal".to_owned(), Arg::None),
                Token::Word("TWO_PHASE") => ("two_phase".to_owned(), Arg::None),
                other => {
                    self.next = Some(other);
                    return Ok(out);
                }
            });
        }
    }

    fn create_slot(&mut self) -> SqlResult<Command> {
        let name = self.name()?;
        let temporary = self.takes("TEMPORARY")?;
        let plugin = if self.takes("PHYSICAL")? {
            None
        } else {
            self.needs("LOGICAL")?;
            Some(self.name()?)
        };
        Ok(Command::CreateSlot { name, temporary, plugin, options: self.slot_options()? })
    }

    fn start(&mut self) -> SqlResult<Command> {
        let slot = if self.takes("SLOT")? { Some(self.name()?) } else { None };
        if let Some(slot) = slot
            && self.takes("LOGICAL")?
        {
            let from = self.position()?;
            return Ok(Command::StartLogical { slot, from, options: self.plugin_options()? });
        }
        self.takes("PHYSICAL")?;
        self.position()?;
        if self.takes("TIMELINE")? {
            self.timeline()?;
        }
        Ok(Command::StartPhysical)
    }

    fn command(&mut self, first: &str) -> SqlResult<Command> {
        let command = match first {
            "IDENTIFY_SYSTEM" => Command::IdentifySystem,
            "UPLOAD_MANIFEST" => Command::UploadManifest,
            "READ_REPLICATION_SLOT" => Command::ReadSlot(self.long_name()?),
            SHOW => Command::Show(self.long_name()?),
            "BASE_BACKUP" => {
                if self.takes("(")? {
                    self.options()?;
                }
                Command::BaseBackup
            }
            "CREATE_REPLICATION_SLOT" => self.create_slot()?,
            "DROP_REPLICATION_SLOT" => {
                Command::DropSlot { name: self.name()?, wait: self.takes("WAIT")? }
            }
            "ALTER_REPLICATION_SLOT" => {
                let name = self.name()?;
                self.needs("(")?;
                Command::AlterSlot { name, options: self.options()? }
            }
            "TIMELINE_HISTORY" => Command::TimelineHistory(self.timeline()?),
            _ => self.start()?,
        };
        if self.token()? != Token::End {
            return Err(wrong());
        }
        Ok(command)
    }
}

/// Reads a command, or nothing if the text is not one of these.
pub(crate) fn parse(s: &Session, text: &str) -> SqlResult<Option<Command>> {
    let mut parser = Parser::new(s, text);
    match parser.token()? {
        Token::Word(first) if FIRST.contains(&first) => parser.command(first).map(Some),
        _ => Ok(None),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::testing;

    fn read(text: &str) -> Result<Option<Command>, String> {
        parse(&testing::client(&[]).kit.session, text).map_err(|e| e.message)
    }

    fn command(text: &str) -> Command {
        read(text).unwrap().unwrap()
    }

    #[test]
    fn a_command_is_told_from_a_statement_by_its_first_word() {
        assert_eq!(command("IDENTIFY_SYSTEM"), Command::IdentifySystem);
        assert_eq!(command(" IDENTIFY_SYSTEM ; "), Command::IdentifySystem);
        for text in ["identify_system", "select 1", "", "; SHOW x", "PHYSICAL", "'a'"] {
            assert_eq!(read(text), Ok(None), "{text}");
        }
        assert_eq!(read("IDENTIFY_SYSTEM 1"), Err("syntax error".to_owned()));
        assert_eq!(read("SHOW 'a"), Err("unterminated quoted string".to_owned()));
        assert_eq!(command("SHOW a.B"), Command::Show("a.b".to_owned()));
    }

    #[test]
    fn a_slot_is_made_with_the_options_of_now_and_of_before() {
        let make = |text| match command(text) {
            Command::CreateSlot { name, temporary, plugin, options } => {
                (name, temporary, plugin, options)
            }
            other => panic!("{other:?}"),
        };
        let own = |name: &str, arg: &str| (name.to_owned(), Arg::Text(arg.to_owned()));
        let some = |plugin: &str| Some(plugin.to_owned());
        assert_eq!(
            make("CREATE_REPLICATION_SLOT s TEMPORARY LOGICAL pgoutput USE_SNAPSHOT TWO_PHASE"),
            (
                "s".to_owned(),
                true,
                some("pgoutput"),
                vec![own("snapshot", "use"), ("two_phase".to_owned(), Arg::None)]
            )
        );
        assert_eq!(
            make("CREATE_REPLICATION_SLOT \"S\"\"\" LOGICAL p (SNAPSHOT 'nothing', FAILOVER 1)"),
            (
                "S\"".to_owned(),
                false,
                some("p"),
                vec![own("snapshot", "nothing"), ("failover".to_owned(), Arg::Number(1))]
            )
        );
        assert_eq!(
            make("CREATE_REPLICATION_SLOT s PHYSICAL RESERVE_WAL"),
            ("s".to_owned(), false, None, vec![("reserve_wal".to_owned(), Arg::None)])
        );
        assert_eq!(read("CREATE_REPLICATION_SLOT s LOGICAL"), Err("syntax error".to_owned()));
    }

    #[test]
    fn a_reader_says_from_where_and_with_what() {
        let text = "START_REPLICATION SLOT \"s\" LOGICAL 1A/2B (proto_version '4', \"a\", b '')";
        let own = |name: &str, arg: &str| (name.to_owned(), Arg::Text(arg.to_owned()));
        assert_eq!(
            command(text),
            Command::StartLogical {
                slot: "s".to_owned(),
                from: 0x1a_0000_002b,
                options: vec![own("proto_version", "4"), ("a".to_owned(), Arg::None), own("b", "")],
            }
        );
        assert_eq!(command("START_REPLICATION 0/0 TIMELINE 1"), Command::StartPhysical);
        assert_eq!(command("START_REPLICATION SLOT s PHYSICAL 0/1"), Command::StartPhysical);
        assert_eq!(command("START_REPLICATION SLOT s 0/1"), Command::StartPhysical);
        assert_eq!(read("START_REPLICATION 0/0 TIMELINE 0"), Err("invalid timeline 0".to_owned()));
        assert_eq!(read("START_REPLICATION SLOT s LOGICAL x"), Err("syntax error".to_owned()));
        assert_eq!(command("TIMELINE_HISTORY 3"), Command::TimelineHistory(3));
        assert_eq!(
            command("DROP_REPLICATION_SLOT s WAIT"),
            Command::DropSlot { name: "s".to_owned(), wait: true }
        );
        assert_eq!(command("BASE_BACKUP ( LABEL 'x', WAIT 0 )"), Command::BaseBackup);
    }

    #[test]
    fn the_value_of_an_option_is_what_it_has_to_be() {
        let text = |t: &str| Arg::Text(t.to_owned());
        assert_eq!(Arg::None.bool("a"), Ok(true));
        assert_eq!((text("OFF").bool("a"), Arg::Number(0).bool("a")), (Ok(false), Ok(false)));
        let wrong = text("2").bool("a").unwrap_err();
        assert_eq!(wrong.message, "a requires a Boolean value");
        assert_eq!(Arg::Number(7).text("a"), Ok("7".to_owned()));
        assert_eq!(Arg::None.text("a").unwrap_err().message, "a requires a parameter");
    }
}

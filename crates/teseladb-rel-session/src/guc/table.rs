//! What a configuration variable is: its kind, its limits, who can change it and from where. The variables are in
//! `generated.rs`.

use std::borrow::Cow;

use teseladb_names::rel as names;

/// Marks of a variable, as the reference has them.
pub mod flag {
    /// Its value is a list.
    pub const LIST_INPUT: u32 = 1;
    /// The elements of the list are written between quotes when they need them.
    pub const LIST_QUOTE: u32 = 1 << 1;
    /// `SHOW ALL` and the view do not have it.
    pub const NO_SHOW_ALL: u32 = 1 << 2;
    /// It cannot go back to its default.
    pub const NO_RESET: u32 = 1 << 3;
    /// `RESET ALL` leaves it as it is.
    pub const NO_RESET_ALL: u32 = 1 << 4;
    /// The client is told of its changes.
    pub const REPORT: u32 = 1 << 5;
    /// It is not in the sample of the configuration file.
    pub const NOT_IN_SAMPLE: u32 = 1 << 6;
    /// It cannot be in the configuration file.
    pub const DISALLOW_IN_FILE: u32 = 1 << 7;
    /// Only who reads all the settings sees its value.
    pub const SUPERUSER_ONLY: u32 = 1 << 8;
    /// Its value is a name, which is cut to the length of one.
    pub const IS_NAME: u32 = 1 << 9;
    /// It cannot change in a function of its definer.
    pub const NOT_WHILE_SEC_REST: u32 = 1 << 10;
    /// `ALTER SYSTEM` cannot set it.
    pub const DISALLOW_IN_AUTO_FILE: u32 = 1 << 11;
    /// `EXPLAIN (SETTINGS)` shows it.
    pub const EXPLAIN: u32 = 1 << 12;
    /// The server works it out when it starts.
    pub const RUNTIME_COMPUTED: u32 = 1 << 13;
    /// It can change in a parallel operation.
    pub const ALLOW_IN_PARALLEL: u32 = 1 << 14;
    /// It is not one of the table: a session made it by using its name.
    pub const CUSTOM: u32 = 1 << 15;
}

/// Who can change a variable, or from where.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Context {
    /// Nobody.
    Internal,
    /// The start of the server.
    Postmaster,
    /// The configuration file, at any time.
    Sighup,
    /// The start of a connection of a superuser.
    SuBackend,
    /// The start of a connection.
    Backend,
    /// A superuser.
    Suset,
    /// Anybody.
    Userset,
}

impl Context {
    /// All of them.
    pub(super) const ALL: [Context; 7] = [
        Context::Internal,
        Context::Postmaster,
        Context::Sighup,
        Context::SuBackend,
        Context::Backend,
        Context::Suset,
        Context::Userset,
    ];

    /// Its name in the view of the settings.
    pub fn name(self) -> &'static str {
        match self {
            Context::Internal => "internal",
            Context::Postmaster => "postmaster",
            Context::Sighup => "sighup",
            Context::SuBackend => "superuser-backend",
            Context::Backend => "backend",
            Context::Suset => "superuser",
            Context::Userset => "user",
        }
    }

    /// The context with a name.
    pub fn named(name: &str) -> Option<Context> {
        Context::ALL.into_iter().find(|c| c.name() == name)
    }
}

/// Where a value comes from. A later one wins over an earlier one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    /// The table itself.
    #[default]
    Default,
    /// A default worked out when the server starts.
    DynamicDefault,
    /// The environment of the server.
    EnvVar,
    /// The settings of the cluster.
    File,
    /// The command line of the server.
    Argv,
    /// `ALTER ROLE ALL SET`.
    Global,
    /// `ALTER DATABASE … SET`.
    Database,
    /// `ALTER ROLE … SET`.
    User,
    /// `ALTER ROLE … IN DATABASE … SET`.
    DatabaseUser,
    /// The start of the connection.
    Client,
    /// The server itself.
    Override,
    /// A statement of the client.
    Interactive,
    /// Only to check the value.
    Test,
    /// `SET`.
    Session,
}

impl Source {
    /// All of them.
    pub(super) const ALL: [Source; 14] = [
        Source::Default,
        Source::DynamicDefault,
        Source::EnvVar,
        Source::File,
        Source::Argv,
        Source::Global,
        Source::Database,
        Source::User,
        Source::DatabaseUser,
        Source::Client,
        Source::Override,
        Source::Interactive,
        Source::Test,
        Source::Session,
    ];

    /// Its name in the view of the settings.
    pub fn name(self) -> &'static str {
        match self {
            Source::Default | Source::DynamicDefault => "default",
            Source::EnvVar => "environment variable",
            Source::File => "configuration file",
            Source::Argv => "command line",
            Source::Global => "global",
            Source::Database => "database",
            Source::User => "user",
            Source::DatabaseUser => "database user",
            Source::Client => "client",
            Source::Override => "override",
            Source::Interactive => "interactive",
            Source::Test => "test",
            Source::Session => "session",
        }
    }
}

/// The unit of the number a variable keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Byte,
    Kb,
    Mb,
    /// Blocks of a table.
    Blocks,
    /// Blocks of the log.
    XBlocks,
    Ms,
    S,
    Min,
}

/// A value of a variable that has only some.
#[derive(Clone, Copy, Debug)]
pub struct Choice {
    pub name: &'static str,
    /// The position of the first choice that means the same.
    pub value: usize,
    /// It is accepted, but the errors do not name it.
    pub hidden: bool,
}

/// The kind of the value of a variable, with its default and its limits.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Bool(bool),
    Int(i32, i32, i32),
    Real(f64, f64, f64),
    Text(Option<&'static str>),
    Enum(usize, &'static [Choice]),
    /// The choices of a variable of an extension, by their names.
    Named(&'static str, &'static [&'static str]),
}

impl Kind {
    /// Its name in the view of the settings.
    pub fn name(&self) -> &'static str {
        match self {
            Kind::Bool(_) => "bool",
            Kind::Int(..) => "integer",
            Kind::Real(..) => "real",
            Kind::Text(_) => "string",
            Kind::Enum(..) | Kind::Named(..) => "enum",
        }
    }
}

/// A variable, of the table or of a client.
#[derive(Clone, Debug)]
pub struct Variable {
    pub name: Cow<'static, str>,
    pub context: Context,
    /// The group it is in.
    pub group: &'static str,
    pub short: &'static str,
    pub long: Option<&'static str>,
    pub flags: u32,
    pub unit: Option<Unit>,
    pub kind: Kind,
}

impl Variable {
    /// Whether it has a mark.
    pub fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }
}

/// A text of the table with the names of the product where they go.
pub fn text(text: &'static str) -> Cow<'static, str> {
    if !text.contains(['\u{1}', '\u{2}']) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(text.replace('\u{1}', names::PRODUCT).replace('\u{2}', names::PRODUCT_LOWER))
}

#[cfg(test)]
mod tests {
    use super::super::generated::VARIABLES;
    use super::*;

    #[test]
    fn the_variables_are_in_the_order_they_are_searched_in() {
        let names: Vec<String> = VARIABLES.iter().map(|v| v.name.to_ascii_lowercase()).collect();
        assert!(names.is_sorted_by(|a, b| a < b));
    }

    #[test]
    fn the_defaults_are_within_their_limits() {
        for v in &VARIABLES {
            match v.kind {
                Kind::Int(boot, min, max) => assert!(min <= boot && boot <= max, "{}", v.name),
                Kind::Real(boot, min, max) => assert!(min <= boot && boot <= max, "{}", v.name),
                Kind::Enum(boot, choices) => assert!(boot < choices.len(), "{}", v.name),
                Kind::Bool(_) | Kind::Text(_) | Kind::Named(..) => {}
            }
        }
    }

    #[test]
    fn a_text_has_the_name_of_the_product() {
        assert_eq!(text("no marks"), "no marks");
        assert_eq!(
            text("\u{1} and \u{2}"),
            format!("{} and {}", names::PRODUCT, names::PRODUCT_LOWER)
        );
    }
}

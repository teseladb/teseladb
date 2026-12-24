//! What an extension brings: its control file, its scripts and its functions. They are all inside the binary; the crates that
//! have them add them to the table of functions, where `CREATE EXTENSION` and the calls find them.

use crate::error::SqlResult;
use crate::fmgr::PgFn;
use crate::session::Session;

/// An extension.
#[derive(Debug)]
pub struct Extension {
    /// Its name, as in `CREATE EXTENSION`.
    pub name: &'static str,
    /// Its control file: a `key = value` in each line.
    pub control: &'static str,
    /// Its scripts: the version, or `from--to` for one that updates, and the text.
    pub scripts: &'static [(&'static str, &'static str)],
    /// The library its functions are in, as `probin` has it after `$libdir/`.
    pub library: &'static str,
    /// Its functions, by `prosrc`.
    pub functions: &'static [(&'static str, PgFn)],
    /// The configuration variables it declares. The names that start with what they have before the dot are its own: a
    /// variable that is not here is an error once the library is loaded.
    pub settings: &'static [Setting],
}

/// A configuration variable of an extension.
#[derive(Debug)]
pub struct Setting {
    /// Its name.
    pub name: &'static str,
    /// What it is for.
    pub short: &'static str,
    /// More about it.
    pub long: Option<&'static str>,
    /// Its values and the one it starts with.
    pub kind: SettingKind,
    /// Who can change it, as `pg_settings.context` says it.
    pub context: &'static str,
}

/// The values of a variable.
#[derive(Clone, Copy, Debug)]
#[allow(missing_docs)]
pub enum SettingKind {
    Bool(bool),
    Int { default: i32, min: i32, max: i32 },
    Real { default: f64, min: f64, max: f64 },
    Enum { default: &'static str, values: &'static [&'static str] },
    Text(&'static str),
}

/// Says why a value of a variable is wrong, for the detail of its error.
pub type SettingCheck = fn(&str) -> Result<(), String>;

/// The checks of the variables of extensions whose values are not any text, by their name in lower case. In a slot of the
/// session.
#[derive(Default)]
pub struct SettingChecks(pub Vec<(&'static str, SettingCheck)>);

/// The libraries a session has loaded, in its slot. Whoever keeps the configuration variables sets what is done with the
/// extension of each one the first time.
#[derive(Default)]
pub struct Libraries {
    /// Their names.
    pub loaded: Vec<&'static str>,
    /// Adds the variables of the extension.
    pub on_load: Option<fn(&mut Session, &'static Extension) -> SqlResult<()>>,
}

/// The name of a library without its folder and its suffix.
pub(crate) fn library_name(file: &str) -> &str {
    let name = file.rsplit('/').next().unwrap_or(file);
    [".so", ".dylib", ".dll"].iter().find_map(|s| name.strip_suffix(s)).unwrap_or(name)
}

//! Translated from the control files of commands/extension.c of the reference (see NOTICE). They come with the binary.

use teseladb_rel_catalog::namespace::split_identifiers;
use teseladb_rel_core::{Extension, Session, SqlError, SqlResult, states};
use teseladb_rel_types::ids::parse_bool;

/// What a control file says.
#[derive(Clone, Debug)]
pub(crate) struct Control {
    /// The extension.
    pub of: &'static Extension,
    pub default_version: Option<String>,
    /// What `MODULE_PATHNAME` stands for in the scripts.
    pub module: Option<String>,
    pub comment: Option<String>,
    /// The schema it has to be in.
    pub schema: Option<String>,
    pub relocatable: bool,
    /// Whether only a superuser can install it.
    pub superuser: bool,
    /// Whether who can create in the database can too.
    pub trusted: bool,
    pub requires: Vec<String>,
    pub no_relocate: Vec<String>,
}

/// Fails for a name of an extension or of a version that cannot be one of a file.
fn check_name(name: &str, what: &str, subject: &str) -> SqlResult<()> {
    let why = if name.is_empty() {
        "must not be empty."
    } else if name.contains("--") {
        "must not contain \"--\"."
    } else if name.starts_with('-') || name.ends_with('-') {
        "must not begin or end with \"-\"."
    } else if name.contains('/') {
        "must not contain directory separator characters."
    } else {
        return Ok(());
    };
    let text = format!("invalid {what}: \"{name}\"");
    let error = SqlError::new(states::INVALID_PARAMETER_VALUE, text);
    Err(error.detail(format!("{subject} {why}")))
}

pub(crate) fn check_extension_name(name: &str) -> SqlResult<()> {
    check_name(name, "extension name", "Extension names")
}

pub(crate) fn check_version_name(name: &str) -> SqlResult<()> {
    check_name(name, "extension version name", "Version names")
}

/// The value of a line of a file of settings: in quotes, with those inside twice or after a bar, or up to a comment.
fn value(text: &str) -> String {
    let text = text.trim();
    let Some(quoted) = text.strip_prefix('\'') else {
        return text.split('#').next().unwrap_or_default().trim().to_owned();
    };
    let mut out = String::new();
    let mut chars = quoted.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if chars.next_if_eq(&'\'').is_none() => break,
            '\\' => out.extend(chars.next()),
            c => out.push(c),
        }
    }
    out
}

fn boolean(name: &str, value: &str) -> SqlResult<bool> {
    parse_bool(value).ok_or_else(|| {
        let text = format!("parameter \"{name}\" requires a Boolean value");
        SqlError::new(states::INVALID_PARAMETER_VALUE, text)
    })
}

fn names(name: &str, value: &str) -> SqlResult<Vec<String>> {
    split_identifiers(value, ',').ok_or_else(|| {
        let text = format!("parameter \"{name}\" must be a list of extension names");
        SqlError::new(states::INVALID_PARAMETER_VALUE, text)
    })
}

impl Control {
    /// Reads the control file of an extension.
    pub(crate) fn read(of: &'static Extension) -> SqlResult<Control> {
        let mut out = Control {
            of,
            default_version: None,
            module: None,
            comment: None,
            schema: None,
            relocatable: false,
            superuser: true,
            trusted: false,
            requires: Vec::new(),
            no_relocate: Vec::new(),
        };
        for line in of.control.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let split = line.find(|c: char| c == '=' || c.is_whitespace()).unwrap_or(line.len());
            let (name, rest) = line.split_at(split);
            let rest = rest.trim_start();
            let value = value(rest.strip_prefix('=').unwrap_or(rest));
            match name {
                // The scripts are not in a directory, and all of them are in UTF-8.
                "directory" | "encoding" => {}
                "default_version" => out.default_version = Some(value),
                "module_pathname" => out.module = Some(value),
                "comment" => out.comment = Some(value),
                "schema" => out.schema = Some(value),
                "relocatable" => out.relocatable = boolean(name, &value)?,
                "superuser" => out.superuser = boolean(name, &value)?,
                "trusted" => out.trusted = boolean(name, &value)?,
                "requires" => out.requires = names(name, &value)?,
                "no_relocate" => out.no_relocate = names(name, &value)?,
                _ => {
                    let text = format!(
                        "unrecognized parameter \"{name}\" in file \"{}.control\"",
                        of.name
                    );
                    return Err(SqlError::new(states::SYNTAX_ERROR, text));
                }
            }
        }
        if out.relocatable && out.schema.is_some() {
            let text = "parameter \"schema\" cannot be specified when \"relocatable\" is true";
            return Err(SqlError::new(states::SYNTAX_ERROR, text));
        }
        Ok(out)
    }

    /// The control file of the extension of a name, which the server has to have.
    pub(crate) fn of(s: &Session, name: &str) -> SqlResult<Control> {
        match s.functions().extensions().iter().find(|e| e.name == name) {
            Some(of) => Control::read(of),
            None => {
                let text = format!("extension \"{name}\" is not available");
                // Nobody can add one to the program, so the reference's advice of installing it is of no use here.
                let mut known: Vec<_> = s.functions().extensions().iter().map(|e| e.name).collect();
                known.sort_unstable();
                let known = known.join(", ");
                Err(SqlError::unsupported(text)
                    .hint(format!("The extensions of this server are: {known}.")))
            }
        }
    }

    /// The version to go to when the command says none.
    pub(crate) fn default(&self) -> SqlResult<&str> {
        self.default_version.as_deref().ok_or_else(|| {
            SqlError::new(states::INVALID_PARAMETER_VALUE, "version to install must be specified")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(control: &'static str) -> SqlResult<Control> {
        let of = Extension {
            name: "one",
            control,
            scripts: &[],
            library: "one",
            functions: &[],
            settings: &[],
        };
        Control::read(Box::leak(Box::new(of)))
    }

    #[test]
    fn a_control_file_says_how_the_extension_is_installed() {
        let c = made(
            "# one\ncomment = 'it''s one' # yes\ndefault_version='1.2'\nrequires = 'cube, \"Two\"'\nrelocatable = true\n",
        )
        .unwrap();
        assert_eq!(c.comment.as_deref(), Some("it's one"));
        assert_eq!(c.default().unwrap(), "1.2");
        assert_eq!(c.requires, ["cube", "Two"]);
        assert!(c.relocatable && c.superuser && !c.trusted);
        assert_eq!(
            made("").unwrap().default().unwrap_err().message,
            "version to install must be specified"
        );
    }

    #[test]
    fn a_wrong_control_file_is_an_error() {
        let fails = |text| made(text).unwrap_err().message;
        assert_eq!(fails("trusted = maybe"), "parameter \"trusted\" requires a Boolean value");
        assert_eq!(
            fails("requires = 'a b'"),
            "parameter \"requires\" must be a list of extension names"
        );
        assert_eq!(
            fails("color = red"),
            "unrecognized parameter \"color\" in file \"one.control\""
        );
        assert_eq!(
            fails("schema = a\nrelocatable = on"),
            "parameter \"schema\" cannot be specified when \"relocatable\" is true"
        );
    }

    #[test]
    fn the_names_can_be_those_of_a_file() {
        let detail = |name| check_extension_name(name).unwrap_err().fields.detail.unwrap();
        assert_eq!(detail(""), "Extension names must not be empty.");
        assert_eq!(detail("a--b"), "Extension names must not contain \"--\".");
        assert_eq!(detail("-a"), "Extension names must not begin or end with \"-\".");
        assert_eq!(
            detail("a/b"),
            "Extension names must not contain directory separator characters."
        );
        assert_eq!(
            check_version_name("/").unwrap_err().message,
            "invalid extension version name: \"/\""
        );
        assert!(check_extension_name("uuid-ossp").is_ok());
    }
}

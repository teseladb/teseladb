//! The items of a path. Their order is that of the bytes of a value of type `jsonpath`.

use teseladb_rel_core::{SqlError, SqlResult};

macro_rules! kinds {
    ($($(#[$doc:meta])* $name:ident = $text:literal,)*) => {
        /// An item of a path.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u8)]
        pub enum Kind { $($(#[$doc])* $name,)* }

        const ALL: &[Kind] = &[$(Kind::$name),*];

        impl Kind {
            /// How the item is written, and how the errors name it.
            pub fn name(self) -> &'static str {
                match self { $(Kind::$name => $text),* }
            }
        }
    };
}

kinds! {
    /// `null`
    Null = "null",
    /// A string.
    String = "string",
    /// A number.
    Numeric = "numeric",
    /// `true` or `false`
    Bool = "bool",
    /// `predicate && predicate`
    And = "&&",
    /// `predicate || predicate`
    Or = "||",
    /// `! predicate`
    Not = "!",
    /// `(predicate) is unknown`
    IsUnknown = "is unknown",
    /// `expr == expr`
    Equal = "==",
    /// `expr != expr`
    NotEqual = "!=",
    /// `expr < expr`
    Less = "<",
    /// `expr > expr`
    Greater = ">",
    /// `expr <= expr`
    LessOrEqual = "<=",
    /// `expr >= expr`
    GreaterOrEqual = ">=",
    /// `expr + expr`
    Add = "+",
    /// `expr - expr`
    Sub = "-",
    /// `expr * expr`
    Mul = "*",
    /// `expr / expr`
    Div = "/",
    /// `expr % expr`
    Mod = "%",
    /// `+ expr`
    Plus = "+",
    /// `- expr`
    Minus = "-",
    /// `[*]`
    AnyArray = "[*]",
    /// `.*`
    AnyKey = "*",
    /// `[subscript, ...]`
    IndexArray = "[]",
    /// `.**`
    Any = "**",
    /// `.key`
    Key = "key",
    /// `@`
    Current = "@",
    /// `$`
    Root = "$",
    /// `$variable`
    Variable = "variable",
    /// `? (predicate)`
    Filter = "?",
    /// `exists (expr)`
    Exists = "exists",
    /// `.type()`
    Type = "type",
    /// `.size()`
    Size = "size",
    /// `.abs()`
    Abs = "abs",
    /// `.floor()`
    Floor = "floor",
    /// `.ceiling()`
    Ceiling = "ceiling",
    /// `.double()`
    Double = "double",
    /// `.datetime()`
    Datetime = "datetime",
    /// `.keyvalue()`
    KeyValue = "keyvalue",
    /// A subscript. It never goes in the value of a path.
    Subscript = "subscript",
    /// `last`
    Last = "last",
    /// `expr starts with string`
    StartsWith = "starts with",
    /// `expr like_regex string`
    LikeRegex = "like_regex",
    /// `.bigint()`
    Bigint = "bigint",
    /// `.boolean()`
    Boolean = "boolean",
    /// `.date()`
    Date = "date",
    /// `.decimal()`
    Decimal = "decimal",
    /// `.integer()`
    Integer = "integer",
    /// `.number()`
    Number = "number",
    /// `.string()`
    StringFunc = "string",
    /// `.time()`
    Time = "time",
    /// `.time_tz()`
    TimeTz = "time_tz",
    /// `.timestamp()`
    Timestamp = "timestamp",
    /// `.timestamp_tz()`
    TimestampTz = "timestamp_tz",
    /// `.replace()`
    Replace = "replace",
    /// `.lower()`
    Lower = "lower",
    /// `.upper()`
    Upper = "upper",
    /// `.ltrim()`
    Ltrim = "ltrim",
    /// `.rtrim()`
    Rtrim = "rtrim",
    /// `.btrim()`
    Btrim = "btrim",
    /// `.initcap()`
    Initcap = "initcap",
    /// `.split_part()`
    SplitPart = "split_part",
}

impl Kind {
    pub(super) fn from_byte(byte: u8) -> SqlResult<Kind> {
        ALL.get(usize::from(byte))
            .copied()
            .ok_or_else(|| SqlError::internal(format!("unrecognized jsonpath item type: {byte}")))
    }

    /// How tight an operator binds.
    pub(super) fn priority(self) -> u8 {
        match self {
            Kind::Or => 0,
            Kind::And => 1,
            Kind::Equal
            | Kind::NotEqual
            | Kind::Less
            | Kind::Greater
            | Kind::LessOrEqual
            | Kind::GreaterOrEqual
            | Kind::StartsWith => 2,
            Kind::Add | Kind::Sub => 3,
            Kind::Mul | Kind::Div | Kind::Mod => 4,
            Kind::Plus | Kind::Minus => 5,
            _ => 6,
        }
    }
}

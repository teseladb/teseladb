// Licensed to the Apache Software Foundation (ASF) under one
// or more contributor license agreements.  See the NOTICE file
// distributed with this work for additional information
// regarding copyright ownership.  The ASF licenses this file
// to you under the Apache License, Version 2.0 (the
// "License"); you may not use this file except in compliance
// with the License.  You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing,
// software distributed under the License is distributed on an
// "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
// KIND, either express or implied.  See the License for the
// specific language governing permissions and limitations
// under the License.

use core::fmt;
use teseladb_sqlparse_derive::{Visit, VisitMut};

use super::display_separated;

/// Unary operators
#[derive(Debug, Copy, Clone, PartialEq, PartialOrd, Eq, Ord, Hash, Visit, VisitMut)]
pub enum UnaryOperator {
    /// `@-@` Length or circumference
    AtDashAt,
    /// Unary logical not operator: e.g. `! false` (Hive-specific)
    BangNot,
    /// Bitwise Not, e.g. `~9`
    BitwiseNot,
    /// `@@` Center
    DoubleAt,
    /// `#` Number of points in path or polygon
    Hash,
    /// Plus, e.g. `+9`
    Plus,
    /// Minus, e.g. `-9`
    Minus,
    /// Not, e.g. `NOT(true)`
    Not,
    /// Absolute value, e.g. `@ -9`
    PGAbs,
    /// Cube root, e.g. `||/27`
    PGCubeRoot,
    /// Factorial, e.g. `9!`
    PGPostfixFactorial,
    /// Factorial, e.g. `!!9`
    PGPrefixFactorial,
    /// Square root, e.g. `|/9`
    PGSquareRoot,
    /// `?-` Is horizontal?
    QuestionDash,
    /// `?|` Is vertical?
    QuestionPipe,
}

impl fmt::Display for UnaryOperator {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            UnaryOperator::AtDashAt => "@-@",
            UnaryOperator::BangNot => "!",
            UnaryOperator::BitwiseNot => "~",
            UnaryOperator::DoubleAt => "@@",
            UnaryOperator::Hash => "#",
            UnaryOperator::Minus => "-",
            UnaryOperator::Not => "NOT",
            UnaryOperator::PGAbs => "@",
            UnaryOperator::PGCubeRoot => "||/",
            UnaryOperator::PGPostfixFactorial => "!",
            UnaryOperator::PGPrefixFactorial => "!!",
            UnaryOperator::PGSquareRoot => "|/",
            UnaryOperator::Plus => "+",
            UnaryOperator::QuestionDash => "?-",
            UnaryOperator::QuestionPipe => "?|",
        })
    }
}

/// Binary operators
#[derive(Debug, Clone, PartialEq, PartialOrd, Eq, Ord, Hash, Visit, VisitMut)]
pub enum BinaryOperator {
    /// Plus, e.g. `a + b`
    Plus,
    /// Minus, e.g. `a - b`
    Minus,
    /// Multiply, e.g. `a * b`
    Multiply,
    /// Divide, e.g. `a / b`
    Divide,
    /// Modulo, e.g. `a % b`
    Modulo,
    /// String/Array Concat operator, e.g. `a || b`
    StringConcat,
    /// Greater than, e.g. `a > b`
    Gt,
    /// Less than, e.g. `a < b`
    Lt,
    /// Greater equal, e.g. `a >= b`
    GtEq,
    /// Less equal, e.g. `a <= b`
    LtEq,
    /// Spaceship, e.g. `a <=> b`
    Spaceship,
    /// Equal, e.g. `a = b`
    Eq,
    /// Not equal, e.g. `a <> b`
    NotEq,
    /// And, e.g. `a AND b`
    And,
    /// Or, e.g. `a OR b`
    Or,
    /// XOR, e.g. `a XOR b`
    Xor,
    /// Bitwise or, e.g. `a | b`
    BitwiseOr,
    /// Bitwise and, e.g. `a & b`
    BitwiseAnd,
    /// Bitwise XOR, e.g. `a ^ b`
    BitwiseXor,
    /// Integer division operator `//`
    DuckIntegerDivide,
    /// `DIV` integer division
    MyIntegerDivide,
    /// MATCH operator, e.g. `a MATCH b`
    Match,
    /// REGEXP operator, e.g. `a REGEXP b`
    Regexp,
    /// GLOB operator, e.g. `a GLOB b`
    Glob,
    /// Support for custom operators
    Custom(String),
    /// Bitwise XOR, e.g. `a # b`
    PGBitwiseXor,
    /// Bitwise shift left, e.g. `a << b`
    PGBitwiseShiftLeft,
    /// Bitwise shift right, e.g. `a >> b`
    PGBitwiseShiftRight,
    /// Exponent, e.g. `a ^ b`
    PGExp,
    /// Overlap operator, e.g. `a && b`
    PGOverlap,
    /// String matches regular expression (case sensitively), e.g. `a ~ b`
    PGRegexMatch,
    /// String matches regular expression (case insensitively), e.g. `a ~* b`
    PGRegexIMatch,
    /// String does not match regular expression (case sensitively), e.g. `a !~ b`
    PGRegexNotMatch,
    /// String does not match regular expression (case insensitively), e.g. `a !~* b`
    PGRegexNotIMatch,
    /// String matches pattern (case sensitively), e.g. `a ~~ b`
    PGLikeMatch,
    /// String matches pattern (case insensitively), e.g. `a ~~* b`
    PGILikeMatch,
    /// String does not match pattern (case sensitively), e.g. `a !~~ b`
    PGNotLikeMatch,
    /// String does not match pattern (case insensitively), e.g. `a !~~* b`
    PGNotILikeMatch,
    /// String "starts with", eg: `a ^@ b`
    PGStartsWith,
    /// The `->` operator.
    ///
    /// This operator extracts a JSON object field or array element, for example `'{"a":"b"}'::json
    /// -> 'a'` or `[1, 2, 3]'::json -> 2`.
    Arrow,
    /// The `->>` operator.
    ///
    /// This operator extracts a JSON object field or JSON array element and converts it to text,
    /// for example `'{"a":"b"}'::json ->> 'a'` or `[1, 2, 3]'::json ->> 2`.
    LongArrow,
    /// The `#>` operator.
    ///
    /// This operator extracts a JSON sub-object at the specified path, for example:
    ///
    /// ```notrust
    ///'{"a": {"b": ["foo","bar"]}}'::json #> '{a,b,1}'
    /// ```
    HashArrow,
    /// The `#>>` operator.
    ///
    /// ```notrust
    ///'{"a": {"b": ["foo","bar"]}}'::json #>> '{a,b,1}'
    /// ```
    HashLongArrow,
    /// The `@@` operator.
    ///
    /// This is used for JSON and text searches.
    AtAt,
    /// The `@>` operator.
    ///
    /// This is used for JSON and text searches.
    AtArrow,
    /// The `<@` operator.
    ///
    /// This is used for JSON and text searches.
    ArrowAt,
    /// The `#-` operator.
    ///
    /// This operator is used to delete a field or array element at a specified path.
    HashMinus,
    /// The `@?` operator.
    ///
    /// This operator is used to check the given JSON path returns an item for the JSON value.
    AtQuestion,
    /// The `?` operator.
    ///
    /// This operator is used to check whether a string exists as a top-level key within the JSON
    /// value
    Question,
    /// The `?&` operator.
    ///
    /// This operator is used to check whether all of the the indicated array members exist as
    /// top-level keys.
    QuestionAnd,
    /// The `?|` operator.
    ///
    /// This operator is used to check whether any of the the indicated array members exist as
    /// top-level keys.
    QuestionPipe,
    /// Custom operator.
    ///
    /// for more information.
    PGCustomBinaryOperator(Vec<String>),
    /// The `OVERLAPS` operator
    ///
    /// Specifies a test for an overlap between two datetime periods:
    /// <https://jakewheat.github.io/sql-overview/sql-2016-foundation-grammar.html#overlaps-predicate>
    Overlaps,
    /// `##` Point of closest proximity
    DoubleHash,
    /// `<->` Distance between
    LtDashGt,
    /// `&<` Overlaps to left?
    AndLt,
    /// `&>` Overlaps to right?
    AndGt,
    /// `<<|` Is strictly below?
    LtLtPipe,
    /// `|>>` Is strictly above?
    PipeGtGt,
    /// `&<|` Does not extend above?
    AndLtPipe,
    /// `|&>` Does not extend below?
    PipeAndGt,
    /// `<^` Is below?
    LtCaret,
    /// `>^` Is above?
    GtCaret,
    /// `?#` Intersects?
    QuestionHash,
    /// `?-` Is horizontal?
    QuestionDash,
    /// `?-|` Is perpendicular?
    QuestionDashPipe,
    /// `?||` Are Parallel?
    QuestionDoublePipe,
    /// `@` Contained or on?
    At,
    /// `~=` Same as?
    TildeEq,
    /// ':=' Assignment Operator
    Assignment,
}

impl fmt::Display for BinaryOperator {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            BinaryOperator::Plus => f.write_str("+"),
            BinaryOperator::Minus => f.write_str("-"),
            BinaryOperator::Multiply => f.write_str("*"),
            BinaryOperator::Divide => f.write_str("/"),
            BinaryOperator::Modulo => f.write_str("%"),
            BinaryOperator::StringConcat => f.write_str("||"),
            BinaryOperator::Gt => f.write_str(">"),
            BinaryOperator::Lt => f.write_str("<"),
            BinaryOperator::GtEq => f.write_str(">="),
            BinaryOperator::LtEq => f.write_str("<="),
            BinaryOperator::Spaceship => f.write_str("<=>"),
            BinaryOperator::Eq => f.write_str("="),
            BinaryOperator::NotEq => f.write_str("<>"),
            BinaryOperator::And => f.write_str("AND"),
            BinaryOperator::Or => f.write_str("OR"),
            BinaryOperator::Xor => f.write_str("XOR"),
            BinaryOperator::BitwiseOr => f.write_str("|"),
            BinaryOperator::BitwiseAnd => f.write_str("&"),
            BinaryOperator::BitwiseXor => f.write_str("^"),
            BinaryOperator::DuckIntegerDivide => f.write_str("//"),
            BinaryOperator::MyIntegerDivide => f.write_str("DIV"),
            BinaryOperator::Match => f.write_str("MATCH"),
            BinaryOperator::Regexp => f.write_str("REGEXP"),
            BinaryOperator::Glob => f.write_str("GLOB"),
            BinaryOperator::Custom(s) => f.write_str(s),
            BinaryOperator::PGBitwiseXor => f.write_str("#"),
            BinaryOperator::PGBitwiseShiftLeft => f.write_str("<<"),
            BinaryOperator::PGBitwiseShiftRight => f.write_str(">>"),
            BinaryOperator::PGExp => f.write_str("^"),
            BinaryOperator::PGOverlap => f.write_str("&&"),
            BinaryOperator::PGRegexMatch => f.write_str("~"),
            BinaryOperator::PGRegexIMatch => f.write_str("~*"),
            BinaryOperator::PGRegexNotMatch => f.write_str("!~"),
            BinaryOperator::PGRegexNotIMatch => f.write_str("!~*"),
            BinaryOperator::PGLikeMatch => f.write_str("~~"),
            BinaryOperator::PGILikeMatch => f.write_str("~~*"),
            BinaryOperator::PGNotLikeMatch => f.write_str("!~~"),
            BinaryOperator::PGNotILikeMatch => f.write_str("!~~*"),
            BinaryOperator::PGStartsWith => f.write_str("^@"),
            BinaryOperator::Arrow => f.write_str("->"),
            BinaryOperator::LongArrow => f.write_str("->>"),
            BinaryOperator::HashArrow => f.write_str("#>"),
            BinaryOperator::HashLongArrow => f.write_str("#>>"),
            BinaryOperator::AtAt => f.write_str("@@"),
            BinaryOperator::AtArrow => f.write_str("@>"),
            BinaryOperator::ArrowAt => f.write_str("<@"),
            BinaryOperator::HashMinus => f.write_str("#-"),
            BinaryOperator::AtQuestion => f.write_str("@?"),
            BinaryOperator::Question => f.write_str("?"),
            BinaryOperator::QuestionAnd => f.write_str("?&"),
            BinaryOperator::QuestionPipe => f.write_str("?|"),
            BinaryOperator::PGCustomBinaryOperator(idents) => {
                write!(f, "OPERATOR({})", display_separated(idents, "."))
            }
            BinaryOperator::Overlaps => f.write_str("OVERLAPS"),
            BinaryOperator::DoubleHash => f.write_str("##"),
            BinaryOperator::LtDashGt => f.write_str("<->"),
            BinaryOperator::AndLt => f.write_str("&<"),
            BinaryOperator::AndGt => f.write_str("&>"),
            BinaryOperator::LtLtPipe => f.write_str("<<|"),
            BinaryOperator::PipeGtGt => f.write_str("|>>"),
            BinaryOperator::AndLtPipe => f.write_str("&<|"),
            BinaryOperator::PipeAndGt => f.write_str("|&>"),
            BinaryOperator::LtCaret => f.write_str("<^"),
            BinaryOperator::GtCaret => f.write_str(">^"),
            BinaryOperator::QuestionHash => f.write_str("?#"),
            BinaryOperator::QuestionDash => f.write_str("?-"),
            BinaryOperator::QuestionDashPipe => f.write_str("?-|"),
            BinaryOperator::QuestionDoublePipe => f.write_str("?||"),
            BinaryOperator::At => f.write_str("@"),
            BinaryOperator::TildeEq => f.write_str("~="),
            BinaryOperator::Assignment => f.write_str(":="),
        }
    }
}

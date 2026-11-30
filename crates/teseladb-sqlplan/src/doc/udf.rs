// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

// Scalar UDF doc sections for use in public documentation
/// The sections of the documentation of the scalar functions.
pub mod scalar_doc_sections {
    use crate::doc::DocSection;

    /// Every section of the scalar functions, in the order they are shown.
    pub fn doc_sections() -> Vec<DocSection> {
        vec![
            DOC_SECTION_MATH,
            DOC_SECTION_CONDITIONAL,
            DOC_SECTION_STRING,
            DOC_SECTION_BINARY_STRING,
            DOC_SECTION_REGEX,
            DOC_SECTION_DATETIME,
            DOC_SECTION_ARRAY,
            DOC_SECTION_STRUCT,
            DOC_SECTION_MAP,
            DOC_SECTION_HASHING,
            DOC_SECTION_UNION,
            DOC_SECTION_OTHER,
        ]
    }

    /// Every section of the scalar functions, as a constant.
    pub const fn doc_sections_const() -> &'static [DocSection] {
        &[
            DOC_SECTION_MATH,
            DOC_SECTION_CONDITIONAL,
            DOC_SECTION_STRING,
            DOC_SECTION_BINARY_STRING,
            DOC_SECTION_REGEX,
            DOC_SECTION_DATETIME,
            DOC_SECTION_ARRAY,
            DOC_SECTION_STRUCT,
            DOC_SECTION_MAP,
            DOC_SECTION_HASHING,
            DOC_SECTION_UNION,
            DOC_SECTION_OTHER,
        ]
    }

    /// The section of the math functions.
    pub const DOC_SECTION_MATH: DocSection =
        DocSection { include: true, label: "Math Functions", description: None };

    /// The section of the conditional functions.
    pub const DOC_SECTION_CONDITIONAL: DocSection =
        DocSection { include: true, label: "Conditional Functions", description: None };

    /// The section of the string functions.
    pub const DOC_SECTION_STRING: DocSection =
        DocSection { include: true, label: "String Functions", description: None };

    /// The section of the binary string functions.
    pub const DOC_SECTION_BINARY_STRING: DocSection =
        DocSection { include: true, label: "Binary String Functions", description: None };

    /// The section of the regex functions.
    pub const DOC_SECTION_REGEX: DocSection = DocSection {
        include: true,
        label: "Regular Expression Functions",
        description: Some(
            r#"Regular expressions follow a PCRE-like syntax
(minus support for several features including look-around and backreferences).

The following flags are optionally supported in functions:
  - **i**: case-insensitive: letters match both upper and lower case
  - **m**: multi-line mode: `^` and `$` match begin/end of line
  - **s**: allow `.` to match `\n`
  - **R**: enables CRLF mode: when multi-line mode is enabled, `\r\n` is used
  - **U**: swap the meaning of `x*` and `x*?`

The following regular expression functions are supported:"#,
        ),
    };

    /// The section of the datetime functions.
    pub const DOC_SECTION_DATETIME: DocSection =
        DocSection { include: true, label: "Time and Date Functions", description: None };

    /// The section of the array functions.
    pub const DOC_SECTION_ARRAY: DocSection =
        DocSection { include: true, label: "Array Functions", description: None };

    /// The section of the struct functions.
    pub const DOC_SECTION_STRUCT: DocSection =
        DocSection { include: true, label: "Struct Functions", description: None };

    /// The section of the map functions.
    pub const DOC_SECTION_MAP: DocSection =
        DocSection { include: true, label: "Map Functions", description: None };

    /// The section of the hashing functions.
    pub const DOC_SECTION_HASHING: DocSection =
        DocSection { include: true, label: "Hashing Functions", description: None };

    /// The section of the other functions.
    pub const DOC_SECTION_OTHER: DocSection =
        DocSection { include: true, label: "Other Functions", description: None };

    /// The section of the union functions.
    pub const DOC_SECTION_UNION: DocSection = DocSection {
        include: true,
        label: "Union Functions",
        description: Some(
            "Functions to work with the union data type, also know as tagged unions, variant types, enums or sum types. Note: Not related to the SQL UNION operator",
        ),
    };
}

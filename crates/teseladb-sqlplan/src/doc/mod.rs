// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

#![cfg_attr(test, allow(clippy::needless_pass_by_value))]

mod udaf;
mod udf;
mod udwf;

pub use udaf::aggregate_doc_sections;
pub use udf::scalar_doc_sections;
pub use udwf::window_doc_sections;

/// Documentation for use by `ScalarUDFImpl`, `AggregateUDFImpl` and `WindowUDFImpl` functions.
///
/// See the [`DocumentationBuilder`] to create a new [`Documentation`] struct.
///
/// The name of the udf will be pulled from the `ScalarUDFImpl::name`, `AggregateUDFImpl::name` or
/// `WindowUDFImpl::name` function as appropriate.
///
/// All strings in the documentation are required to be
/// in [markdown format](https://www.markdownguide.org/basic-syntax/).
///
/// Currently, documentation only supports a single language
/// thus all text should be in English.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Documentation {
    /// The section in the documentation where the UDF will be documented
    pub doc_section: DocSection,
    /// The description for the UDF
    pub description: String,
    /// A brief example of the syntax. For example "ascii(str)"
    pub syntax_example: String,
    /// A sql example for the UDF, usually in the form of a sql prompt
    /// query and output. It is strongly recommended to provide an
    /// example for anything but the most basic UDF's
    pub sql_example: Option<String>,
    /// Arguments for the UDF which will be displayed in array order.
    /// Left member of a pair is the argument name, right is a
    /// description for the argument
    pub arguments: Option<Vec<(String, String)>>,
    /// A list of alternative syntax examples for a function
    pub alternative_syntax: Option<Vec<String>>,
    /// Related functions if any. Values should match the related
    /// udf's name exactly. Related udf's must be of the same
    /// UDF type (scalar, aggregate or window) for proper linking to
    /// occur
    pub related_udfs: Option<Vec<String>>,
}

impl Documentation {
    /// Returns a new [`DocumentationBuilder`] with no options set.
    pub fn builder(
        doc_section: DocSection,
        description: impl Into<String>,
        syntax_example: impl Into<String>,
    ) -> DocumentationBuilder {
        DocumentationBuilder::new_with_details(doc_section, description, syntax_example)
    }
}

/// A section of the documentation, which gathers functions of one kind.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DocSection {
    /// True to include this doc section in the public
    /// documentation, false otherwise
    pub include: bool,
    /// A display label for the doc section. For example: "Math Expressions"
    pub label: &'static str,
    /// An optional description for the doc section
    pub description: Option<&'static str>,
}

impl Default for DocSection {
    /// Returns a "default" Doc section.
    ///
    /// This is suitable for user defined functions that do not appear documentation.
    fn default() -> Self {
        Self { include: true, label: "Default", description: None }
    }
}

/// A builder for [`Documentation`]'s.
///
/// Example:
///
/// ```rust
///
/// # fn main() {
///     use teseladb_sqlplan::doc::{DocSection, Documentation};
///     let doc_section = DocSection {
///         include: true,
///         label: "Display Label",
///         description: None,
///     };
///
///     let documentation = Documentation::builder(doc_section, "Add one to an int32".to_owned(), "add_one(2)".to_owned())
///           .with_argument("arg_1", "The int32 number to add one to")
///           .build();
/// # }
pub struct DocumentationBuilder {
    /// The section the function goes in.
    pub doc_section: DocSection,
    /// What the function does.
    pub description: String,
    /// How a call to the function is written.
    pub syntax_example: String,
    /// An example of a statement that uses it, with its result.
    pub sql_example: Option<String>,
    /// Each argument by its name, with what it is.
    pub arguments: Option<Vec<(String, String)>>,
    /// Other ways of writing a call to the function.
    pub alternative_syntax: Option<Vec<String>>,
    /// The functions a reader may want to look at too.
    pub related_udfs: Option<Vec<String>>,
}

impl DocumentationBuilder {
    /// Creates a new [`DocumentationBuilder`] with all required fields
    pub fn new_with_details(
        doc_section: DocSection,
        description: impl Into<String>,
        syntax_example: impl Into<String>,
    ) -> Self {
        Self {
            doc_section,
            description: description.into(),
            syntax_example: syntax_example.into(),
            sql_example: None,
            arguments: None,
            alternative_syntax: None,
            related_udfs: None,
        }
    }

    /// The same documentation with another description.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// The same documentation with an example.
    pub fn with_sql_example(mut self, sql_example: impl Into<String>) -> Self {
        self.sql_example = Some(sql_example.into());
        self
    }

    /// Adds documentation for a specific argument to the documentation.
    ///
    /// Arguments are displayed in the order they are added.
    pub fn with_argument(
        mut self,
        arg_name: impl Into<String>,
        arg_description: impl Into<String>,
    ) -> Self {
        let mut args = self.arguments.unwrap_or_default();
        args.push((arg_name.into(), arg_description.into()));
        self.arguments = Some(args);
        self
    }

    /// Add a standard "expression" argument to the documentation
    ///
    /// The argument is rendered like below if Some() is passed through:
    ///
    /// ```text
    /// <arg_name>:
    ///   <expression_type> expression to operate on. Can be a constant, column, or function, and any combination of operators.
    /// ```
    ///
    /// The argument is rendered like below if None is passed through:
    ///
    /// ```text
    /// <arg_name>:
    ///   The expression to operate on. Can be a constant, column, or function, and any combination of operators.
    /// ```
    pub fn with_standard_argument(
        self,
        arg_name: impl Into<String>,
        expression_type: Option<&str>,
    ) -> Self {
        let description = format!(
            "{} expression to operate on. Can be a constant, column, or function, and any combination of operators.",
            expression_type.unwrap_or("The")
        );
        self.with_argument(arg_name, description)
    }

    /// Adds another way of writing a call to the function.
    pub fn with_alternative_syntax(mut self, syntax_name: impl Into<String>) -> Self {
        let mut alternative_syntax_array = self.alternative_syntax.unwrap_or_default();
        alternative_syntax_array.push(syntax_name.into());
        self.alternative_syntax = Some(alternative_syntax_array);
        self
    }

    /// Adds a function a reader may want to look at too.
    pub fn with_related_udf(mut self, related_udf: impl Into<String>) -> Self {
        let mut related = self.related_udfs.unwrap_or_default();
        related.push(related_udf.into());
        self.related_udfs = Some(related);
        self
    }

    /// Build the documentation from provided components
    ///
    /// Panics if `doc_section`, `description` or `syntax_example` is not set
    pub fn build(self) -> Documentation {
        let Self {
            doc_section,
            description,
            syntax_example,
            sql_example,
            arguments,
            alternative_syntax,
            related_udfs,
        } = self;

        Documentation {
            doc_section,
            description,
            syntax_example,
            sql_example,
            arguments,
            alternative_syntax,
            related_udfs,
        }
    }
}

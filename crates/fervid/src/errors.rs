//! Error definitions for the glue code of `fervid`

use fervid_parser::ParseError as SfcParseError;
use fervid_transform::error::TransformError;
use swc_core::common::{Span, Spanned};

#[derive(Debug)]
pub enum CompileError {
    /// An error occurred during the parsing of an SFC.
    ///
    /// This can be due to:
    /// - bad HTML;
    /// - bad ES/TS in bindings;
    /// - duplicate root blocks (e.g. `<template>`);
    /// - invalid directive syntax;
    /// - unclosed dynamic arguments (`:[dynamic`);
    /// - etc. etc.
    SfcParse(SfcParseError),

    /// Parsing stopped before reaching the end of the source.
    SfcParseStopped {
        diagnostics: Vec<SfcParseError>,
        stopped_by: SfcParseError,
    },

    /// A block requires a loader or preprocessor before compilation.
    UnsupportedSfcBlock { span: Span, message: &'static str },

    /// An error during the transformation of an SFC.
    TransformError(TransformError),
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompileError::SfcParse(parse_error) => write!(f, "{parse_error}"),
            CompileError::SfcParseStopped {
                diagnostics,
                stopped_by,
            } => {
                for diagnostic in diagnostics {
                    writeln!(f, "{diagnostic}")?;
                }
                write!(f, "{stopped_by}")
            }
            CompileError::UnsupportedSfcBlock { message, .. } => f.write_str(message),
            CompileError::TransformError(transform_error) => write!(f, "{transform_error}"),
        }
    }
}

impl From<SfcParseError> for CompileError {
    fn from(value: SfcParseError) -> Self {
        Self::SfcParse(value)
    }
}

impl From<TransformError> for CompileError {
    fn from(value: TransformError) -> Self {
        Self::TransformError(value)
    }
}

impl Spanned for CompileError {
    fn span(&self) -> swc_core::common::Span {
        match self {
            CompileError::SfcParse(e) => e.span,
            CompileError::SfcParseStopped { stopped_by, .. } => stopped_by.span,
            CompileError::UnsupportedSfcBlock { span, .. } => *span,
            CompileError::TransformError(e) => e.span(),
        }
    }
}

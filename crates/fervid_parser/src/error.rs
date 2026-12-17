//! This module is only for error definitions.
//! The error emitting and bookkeeping is done elsewhere.

use fervid_core::FervidAtom;
use swc_core::common::{Span, Spanned};

use crate::structs::DirectiveKind;

pub struct ParseError {
    pub kind: ParseErrorKind,
    /// Primary error location,
    /// or a dummy span when no location can be used (e.g. for SourceTooLarge)
    pub span: Span,
    /// Where this error occurred
    pub context: Option<ParseContext>,
    /// Whole construct containing the error (e.g. an attribute or interpolation)
    pub outer_span: Option<Span>,
    /// Part of the construct being parsed (e.g. the directive value)
    pub inner_span: Option<Span>,
}

/// Part of the source being parsed when an error was found
#[derive(Debug, Clone, PartialEq)]
pub enum ParseContext {
    Attribute,
    Interpolation,
    DirectiveArgument(DirectiveKind),
    DirectiveValue(DirectiveKind),
    DirectiveModifier(DirectiveKind),
    Script,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParseErrorKind {
    /// Malformed directive (e.g. `:`, `@`)
    DirectiveSyntax,
    /// Malformed directive name (e.g. `v-.`)
    DirectiveSyntaxDirectiveName,
    /// Malformed directive argument (e.g. `v-bind:`)
    DirectiveSyntaxArgument,
    /// Malformed directive dynamic argument (e.g. `:[foo`)
    DirectiveSyntaxDynamicArgument,
    /// Malformed directive - expected modifiers, but got something else (e.g. `:[foo]v`)
    DirectiveSyntaxUnexpectedCharacterAfterDynamicArgument,
    /// Malformed directive modifier (e.g. `:smth.`)
    DirectiveSyntaxModifier,
    /// `v-bind` with same-name shorthand only allows static argument.
    DirectiveSyntaxInvalidSameNameArgument,
    /// {directive} is missing expression.
    DirectiveMissingValue,
    /// Directive does not support argument
    DirectiveUnsupportedArgument,
    /// Directive does not support modifiers
    DirectiveUnsupportedModifiers,
    /// Directive does not support a value
    DirectiveUnsupportedValue,
    /// More than one `<script>`
    DuplicateScriptOptions,
    /// More than one `<script setup>`
    DuplicateScriptSetup,
    /// More than one `<template>`
    DuplicateTemplate,
    /// More than one attribute with the same name on a root element
    DuplicateAttribute,
    /// Directive was encountered more than once (e.g. most built-in directives)
    DuplicateDirective,
    /// Argument name clash.
    DuplicateSlotParameter,
    /// Error while parsing EcmaScript/TypeScript
    EcmaSyntaxError(Box<swc_ecma_parser::error::SyntaxError>),
    /// Both `<template>` and `<script>` are missing
    MissingTemplateOrScript,
    /// Language not supported
    UnsupportedLang,
    /// EOF while a tag, attribute value or block was still open
    UnexpectedEof,
    /// Malformed markup (e.g. `<` not followed by a tag name, comment or end tag)
    MalformedMarkup,
    /// Attribute name cannot start with '='.
    MalformedAttribute,
    /// Parser-computed range is out of bounds or its endpoints are not UTF-8 character boundaries
    InvalidSourceRange,
    /// End tag did not match the innermost open element
    MismatchedEndTag {
        expected: FervidAtom,
        found: FervidAtom,
    },
    /// Invalid end tag.
    UnmatchedEndTag { found: FervidAtom },
    /// Element is missing end tag.
    MissingEndTag { name: FervidAtom },
    /// Illegal '/' in tags.
    MalformedEndTagSlash,
    /// `<template functional>` is no longer supported in Vue 3, since functional components
    /// no longer have significant performance difference from stateful ones. Just use a
    /// normal `<template>` instead.
    TemplateFunctional,
    /// `<script>` cannot use the "src" attribute when `<script setup>` is also present
    /// because they must be processed together.
    ConflictingScriptSrc,
    /// `<script setup>` cannot use the "src" attribute because its syntax will be
    /// ambiguous outside of the component.
    InvalidScriptSetupSrc,
    /// Non-whitespace text outside any root block
    StrayRootText,
    /// Template nesting reached `max_depth`; the element and subtree are scanned but not built
    DepthLimitExceeded { limit: u16 },
    /// The depth-suppressed scan ran out of records for tracking nested elements
    SuppressionBudgetExceeded { budget: u16 },
    /// CDATA section is allowed only in XML context.
    CdataInHtml,
    /// `<plaintext>` is unsupported SFC template syntax
    UnsupportedPlaintext,
    /// Interpolation end sign was not found.
    MissingInterpolationEnd,
    /// Interpolation contains no expression (e.g. `{{ }}`)
    EmptyInterpolation,
    /// More tokens followed an otherwise complete expression (e.g. `{{ a b }}`)
    UnexpectedTrailingTokens,
    /// `source_base + source.len()` would not fit a `u32` `BytePos`
    SourceTooLarge,
    /// Unknown modifier on `v-bind`
    VBindUnknownModifier,
    /// Modifier has no effect on `v-bind` without an argument
    VBindUnusedArgumentlessModifier,
    /// More than 3 aliases provided to `v-for` (e.g. `v-for="(value, key, index, extra) in list"`)
    VForTooManyAliasSlots,
    /// Value alias was empty (e.g. `v-for="() in list"`)
    VForMissingValueAlias,
    /// There was a comma after rest alias (e.g. `v-for="(value, ...rest,) in list"`)
    VForCommaAfterRestAlias,
    /// Edge case - there was a comma before `of` but no other delimiter
    /// (e.g. `v-for="value, of rows"`).
    /// Since `of` can be a valid identifier, Fervid considers it ambiguous input: it can be
    /// both `value of rows` or `value, of <missing delimiter - error> rows`.
    VForUnexpectedCommaBeforeOf,
    /// A closing parenthesis was missing (e.g. `v-for="(value in list"`)
    VForExpectedClosingAliasParenthesis,
    /// A delimiter was missing (e.g. `v-for="value list"`)
    VForExpectedDelimiter,
    /// No whitespace around delimiter (e.g. non-js-whitespace was used)
    VForDelimiterRequiresWhitespace,
    /// Arguments and modifiers have no effect on `v-pre`
    VPreUnusedSuffix,
    /// Optional mark `?` was used incorrectly (e.g. `v-for="value, key = foo? in list"`)
    InvalidOptionalAlias,
    /// Optional mark `?` was used incorrectly on rest alias (e.g. `v-for="value, ...rest? in list"`)
    RestAliasCannotBeOptional,
    /// TS annotation was used incorrectly (e.g. `v-for="value, { key = foo } as Bar in list"`)
    ExpectedBindingPattern,
    /// Default assignment was used incorrectly on rest alias (e.g. `v-for="value, ...rest = incorrect in list"`)
    RestAliasCannotHaveDefault,
    /// Default assignment was used incorrectly (e.g. `v-for="value? = incorrect in list"`)
    OptionalAliasCannotHaveDefault,
}

impl ParseError {
    pub fn new(kind: ParseErrorKind, span: Span) -> Self {
        Self {
            kind,
            span,
            context: None,
            outer_span: None,
            inner_span: None,
        }
    }
}

impl From<swc_ecma_parser::error::Error> for ParseError {
    fn from(value: swc_ecma_parser::error::Error) -> ParseError {
        let span = value.span();

        ParseError::new(
            ParseErrorKind::EcmaSyntaxError(Box::new(value.into_kind())),
            span,
        )
    }
}

impl std::fmt::Debug for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut error = f.debug_struct("ParseError");
        error.field("kind", &self.kind).field("span", &self.span);
        if let Some(context) = &self.context {
            error.field("context", context);
        }
        if let Some(outer_span) = self.outer_span {
            error.field("outer_span", &outer_span);
        }
        if let Some(inner_span) = self.inner_span {
            error.field("inner_span", &inner_span);
        }
        error.finish()
    }
}

impl std::fmt::Display for ParseErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

impl Spanned for ParseError {
    fn span(&self) -> Span {
        self.span
    }
}

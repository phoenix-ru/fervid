use swc_core::common::comments::SingleThreadedComments;

use crate::{INTERPOLATION_END_PAT_DEFAULT, INTERPOLATION_START_PAT_DEFAULT, ParseError};

/// Parser settings supported by the compiler's SFC entry point.
#[derive(Debug, Clone)]
pub struct SfcParserOptions {
    pub ignore_empty: bool,
    pub interpolation_delimiters: (String, String),
}

impl Default for SfcParserOptions {
    fn default() -> Self {
        Self {
            ignore_empty: true,
            interpolation_delimiters: (
                INTERPOLATION_START_PAT_DEFAULT.into(),
                INTERPOLATION_END_PAT_DEFAULT.into(),
            ),
        }
    }
}

#[derive(Debug)]
pub struct SwcHtmlSfcParser<'i, 'e, 'p> {
    pub(super) input: &'i str,
    pub(super) errors: &'e mut Vec<ParseError>,
    pub(super) comments: SingleThreadedComments,
    pub(super) is_pre: bool,
    pub(super) interpolation_start_pat: &'p str,
    pub(super) interpolation_end_pat: &'p str,
    pub ignore_empty: bool,
}

impl<'i, 'e, 'p> SwcHtmlSfcParser<'i, 'e, 'p> {
    pub fn new(input: &'i str, errors: &'e mut Vec<ParseError>) -> Self {
        // TODO When should it fail? What do we do with errors?..
        // I was thinking of 4 strategies:
        // `HARD_FAIL_ON_ERROR` (any error = fail (incl. recoverable), stop at the first error),
        // `SOFT_REPORT_ALL` (any error = fail (incl. recoverable), continue as far as possible and report after),
        // `SOFT_RECOVER_SAFE` (try to ignore recoverable, report the rest),
        // `SOFT_RECOVER_UNSAFE` (ignore as much as is possible, but still report).

        SwcHtmlSfcParser {
            input,
            errors,
            comments: SingleThreadedComments::default(),
            is_pre: false,
            interpolation_start_pat: INTERPOLATION_START_PAT_DEFAULT,
            interpolation_end_pat: INTERPOLATION_END_PAT_DEFAULT,
            ignore_empty: true,
        }
    }

    pub fn with_options(
        input: &'i str,
        errors: &'e mut Vec<ParseError>,
        options: &'p SfcParserOptions,
    ) -> Self {
        let mut parser = Self::new(input, errors);
        parser.ignore_empty = options.ignore_empty;
        let (start, end) = &options.interpolation_delimiters;
        if !start.is_empty() && !end.is_empty() {
            parser.interpolation_start_pat = start;
            parser.interpolation_end_pat = end;
        }
        parser
    }
}

use std::borrow::Cow;

use fervid_core::{
    AttributeOrBinding, FervidAtom, StaticStr, StrOrExpr, VBindDirective, VCustomDirective,
    VForDirective, VModelDirective, VOnDirective, VSlotDirective, VueDirectives,
};
use swc_core::common::{BytePos, Span};
use swc_ecma_parser::Syntax;
use swc_html_ast::Attribute;

use crate::{
    SfcParser,
    error::{ParseError, ParseErrorKind},
    v_for::parse_v_for,
};

impl SfcParser<'_, '_, '_> {
    /// Returns `true` when `v-pre` is discovered
    pub fn process_element_attributes(
        &mut self,
        raw_attributes: Vec<Attribute>,
        attrs_or_bindings: &mut Vec<AttributeOrBinding>,
        vue_directives: &mut Option<Box<VueDirectives>>,
    ) -> bool {
        // Skip any kind of processing for `v-pre` mode
        if self.is_pre {
            attrs_or_bindings.extend(raw_attributes.into_iter().map(create_regular_attribute));
            return false;
        }

        // Check existence of `v-pre` in attributes
        let has_v_pre = raw_attributes.iter().any(|attr| attr.name == "v-pre");
        if has_v_pre {
            attrs_or_bindings.extend(
                raw_attributes
                    .into_iter()
                    .filter(|attr| attr.name != "v-pre")
                    .map(create_regular_attribute),
            );
            return true;
        }

        for mut raw_attribute in raw_attributes.into_iter() {
            // Use raw names for attributes, otherwise SWC transforms them to lowercase
            // `-1` is needed because SWC spans start from 1
            let raw_idx_start = raw_attribute.span.lo.0 as usize - 1;
            let raw_idx_end = raw_idx_start
                + raw_attribute.name.len()
                + raw_attribute.prefix.as_ref().map_or(0, |v| v.len() + 1); // 1 for `:` in e.g. `xmlns:xlink`

            raw_attribute.name = FervidAtom::from(&self.input[raw_idx_start..raw_idx_end]);

            match self.try_parse_directive(raw_attribute, attrs_or_bindings, vue_directives) {
                Ok(()) => {
                    // do nothing, we are good already
                }

                // parse as a raw attribute
                Err(raw_attribute) => {
                    attrs_or_bindings.push(create_regular_attribute(raw_attribute))
                }
            }
        }

        // No `v-pre` found in attributes
        false
    }

    /// Locates the source span of an attribute value per HTML syntax: name, optional
    /// whitespace, `=`, optional whitespace, quoted or unquoted value.
    /// E.g. for `v-for="item in items"` the result should cover `item in items`.
    /// Returns `None` when the attribute text is not available in the parser input or the
    /// value cannot be located, callers must not treat the attribute span as the value span.
    fn get_attribute_value_span(&self, raw_attribute: &Attribute) -> Option<Span> {
        let attr_span = raw_attribute.span;
        // SWC spans are one-based, `self.input` indices are zero-based
        let attr_start = (attr_span.lo.0 as usize).checked_sub(1)?;
        let attr_end = (attr_span.hi.0 as usize).checked_sub(1)?;
        let attr_text = self.input.get(attr_start..attr_end)?;

        // Attribute names contain no `=`, so the first one separates the name from the value
        let eq_idx = attr_text.find('=')?;
        let after_eq = attr_text.get(eq_idx + 1..)?;
        let is_html_space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r');
        let space_len = after_eq
            .find(|c: char| !is_html_space(c))
            .unwrap_or(after_eq.len());
        let mut value_start = eq_idx + 1 + space_len;
        let value_end = match attr_text.as_bytes().get(value_start) {
            Some(quote @ (b'"' | b'\'')) => {
                value_start = value_start.checked_add(1)?;
                let closing_idx = attr_text.len().checked_sub(1)?;
                if attr_text.as_bytes().get(closing_idx) == Some(quote) {
                    closing_idx
                } else {
                    // Unterminated quoted value at EOF ends together with the attribute span
                    attr_text.len()
                }
            }
            _ => attr_text.len(),
        };

        Some(Span::new(
            BytePos(attr_start as u32 + value_start as u32 + 1),
            BytePos(attr_start as u32 + value_end as u32 + 1),
        ))
    }

    /// Locates the source span of an attribute value per HTML syntax: the name, optional HTML
    /// whitespace, `=`, optional HTML whitespace, then a quoted or unquoted value.
    /// E.g. for `v-for="item in items"` the result covers `item in items` only.
    /// Returns `None` when the attribute text is not available in the parser input or the
    /// value cannot be located; callers must not treat the attribute span as the value span.
    fn get_attribute_value_span(&self, raw_attribute: &Attribute) -> Option<Span> {
        let attr_span = raw_attribute.span;
        // SWC spans are one-based, `self.input` indices are zero-based
        let attr_start = (attr_span.lo.0 as usize).checked_sub(1)?;
        let attr_end = (attr_span.hi.0 as usize).checked_sub(1)?;
        let attr_text = self.input.get(attr_start..attr_end)?;

        // Attribute names contain no `=`, so the first one separates the name from the value
        let eq_idx = attr_text.find('=')?;
        let after_eq = attr_text.get(eq_idx + 1..)?;
        let is_html_space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r');
        let space_len = after_eq
            .find(|c: char| !is_html_space(c))
            .unwrap_or(after_eq.len());
        let mut value_start = eq_idx + 1 + space_len;
        let value_end = match attr_text.as_bytes().get(value_start) {
            Some(quote @ (b'"' | b'\'')) => {
                value_start = value_start.checked_add(1)?;
                let closing_idx = attr_text.len().checked_sub(1)?;
                if attr_text.as_bytes().get(closing_idx) == Some(quote) {
                    closing_idx
                } else {
                    // Unterminated quoted value at EOF ends together with the attribute span
                    attr_text.len()
                }
            }
            _ => attr_text.len(),
        };

        Some(Span::new(
            BytePos(attr_start as u32 + value_start as u32 + 1),
            BytePos(attr_start as u32 + value_end as u32 + 1),
        ))
    }

    /// Returns `true` if it was recognized as a directive (regardless if it was successfully parsed)
    pub fn try_parse_directive(
        &mut self,
        raw_attribute: Attribute,
        attrs_or_bindings: &mut Vec<AttributeOrBinding>,
        vue_directives: &mut Option<Box<VueDirectives>>,
    ) -> Result<(), Attribute> {
        macro_rules! bail {
            // Everything is okay, this is just not a directive
            () => {
                return Err(raw_attribute);
            };
            // Parsing directive failed
            ($err_kind: expr) => {
                self.errors.push(ParseError {
                    kind: $err_kind,
                    span: raw_attribute.span,
                });
                return Err(raw_attribute);
            };
            // Parsing expression failed
            (js, $parse_error: expr) => {
                self.errors.push($parse_error);
                return Err(raw_attribute);
            };
            ($err_kind: expr, $span: expr) => {
                self.errors.push(ParseError {
                    kind: $err_kind,
                    span: $span,
                });
                return Err(raw_attribute);
            };
        }

        macro_rules! ts {
            () => {
                Syntax::Typescript(Default::default())
            };
        }

        // TODO Should the span be narrower? (It can be narrowed with lo = lo + name.len() + 1 and hi = hi - 1)
        let span = raw_attribute.span;
        let raw_name: &str = &raw_attribute.name;
        let mut chars_iter = raw_name.chars().enumerate();

        enum ParsingMode {
            DirectivePrefix,
            DirectiveName,
            Argument,
            DynamicArgument,
            AfterDynamicArgument,
            Modifier,
        }

        // https://vuejs.org/api/built-in-directives.html#v-bind
        let mut current_start = 0;
        let mut directive_name = "";
        let mut argument_name = "";
        let mut is_argument_dynamic = false;
        let mut is_bind_prop = false;
        let mut current_bracket_level = 0; // for counting `[]` inside dynamic argument
        let mut dynamic_argument_start = 0;
        let mut dynamic_argument_end = 0;
        let mut modifiers = Vec::<FervidAtom>::new();
        let mut parsing_mode = ParsingMode::DirectivePrefix;

        while let Some((idx, c)) = chars_iter.next() {
            match (&parsing_mode, c) {
                // Every directive starts with a prefix: `@`, `:`, `.`, `#` or `v-`
                (ParsingMode::DirectivePrefix, '@') => {
                    directive_name = "on";
                    parsing_mode = ParsingMode::Argument;
                }
                (ParsingMode::DirectivePrefix, ':') => {
                    directive_name = "bind";
                    parsing_mode = ParsingMode::Argument;
                }
                (ParsingMode::DirectivePrefix, '.') => {
                    directive_name = "bind";
                    is_bind_prop = true;
                    parsing_mode = ParsingMode::Argument;
                }
                (ParsingMode::DirectivePrefix, '#') => {
                    directive_name = "slot";
                    parsing_mode = ParsingMode::Argument;
                }
                (ParsingMode::DirectivePrefix, 'v')
                    if matches!(chars_iter.next(), Some((_, '-'))) =>
                {
                    parsing_mode = ParsingMode::DirectiveName;
                }
                (ParsingMode::DirectivePrefix, _) => {
                    // Not a directive
                    bail!();
                }

                (ParsingMode::DirectiveName, c) => {
                    if c == '.' || c == ':' {
                        if current_start == 0 {
                            bail!(ParseErrorKind::DirectiveSyntaxDirectiveName);
                        }

                        directive_name = &raw_name[current_start..idx];
                        current_start = 0;

                        if c == '.' {
                            parsing_mode = ParsingMode::Modifier;
                        } else {
                            parsing_mode = ParsingMode::Argument;
                        }

                        continue;
                    }

                    if current_start == 0 {
                        current_start = idx;
                    }
                }

                (ParsingMode::Argument, '.') => {
                    if current_start == 0 {
                        bail!(ParseErrorKind::DirectiveSyntaxArgument);
                    }

                    argument_name = &raw_name[current_start..idx];
                    current_start = 0;
                    parsing_mode = ParsingMode::Modifier;
                }
                (ParsingMode::Argument, '[') => {
                    if current_start == 0 {
                        parsing_mode = ParsingMode::DynamicArgument;
                    }
                    // Ignore otherwise - argument will be treated as non-dynamic.
                    // For example, `:foo[bar]` is not dynamic, while `:[foo]` is
                }
                (ParsingMode::Argument, _) => {
                    if current_start == 0 {
                        current_start = idx;
                    }
                }

                (ParsingMode::DynamicArgument, '[') => {
                    current_bracket_level += 1;
                }
                (ParsingMode::DynamicArgument, ']') => {
                    if current_bracket_level == 0 {
                        if current_start == 0 {
                            bail!(ParseErrorKind::DirectiveSyntaxDynamicArgument);
                        }

                        argument_name = &raw_name[current_start..idx];
                        is_argument_dynamic = true;
                        dynamic_argument_end = idx;
                        current_start = 0;
                        parsing_mode = ParsingMode::AfterDynamicArgument;
                    } else {
                        current_bracket_level -= 1;
                    }
                }
                (ParsingMode::DynamicArgument, _) => {
                    if current_start == 0 {
                        current_start = idx;
                        dynamic_argument_start = idx;
                    }
                }

                (ParsingMode::AfterDynamicArgument, '.') => {
                    parsing_mode = ParsingMode::Modifier;
                }
                (ParsingMode::AfterDynamicArgument, _) => {
                    bail!(ParseErrorKind::DirectiveSyntaxUnexpectedCharacterAfterDynamicArgument);
                }

                (ParsingMode::Modifier, '.') => {
                    if current_start == 0 {
                        bail!(ParseErrorKind::DirectiveSyntaxModifier);
                    }

                    let modifier_name = &raw_name[current_start..idx];
                    modifiers.push(FervidAtom::from(modifier_name));
                    current_start = 0;
                }
                (ParsingMode::Modifier, _) => {
                    if current_start == 0 {
                        current_start = idx;
                    }
                }
            }
        }

        // Handle end of argument name
        match parsing_mode {
            ParsingMode::DirectivePrefix => {
                bail!();
            }
            ParsingMode::DirectiveName => {
                if current_start == 0 {
                    bail!(ParseErrorKind::DirectiveSyntaxDirectiveName);
                } else {
                    directive_name = &raw_name[current_start..]
                }
            }
            ParsingMode::Argument => {
                if current_start == 0 {
                    bail!(ParseErrorKind::DirectiveSyntaxArgument);
                } else {
                    argument_name = &raw_name[current_start..];
                }
            }
            ParsingMode::Modifier => {
                if current_start == 0 {
                    bail!(ParseErrorKind::DirectiveSyntaxModifier);
                } else {
                    let modifier = &raw_name[current_start..];
                    modifiers.push(FervidAtom::from(modifier));
                }
            }
            ParsingMode::DynamicArgument => {
                // Doesn't matter if it was started or not - it was not closed
                bail!(ParseErrorKind::DirectiveSyntaxDynamicArgument);
            }
            ParsingMode::AfterDynamicArgument => {
                // this mode means that we just parsed a dynamic argument
                // and expect either start of modifier or end of attribute name
            }
        }

        // Try parsing argument (it is optional and may be empty though)
        let argument = match (argument_name, is_argument_dynamic) {
            ("", _) => None,

            (static_name, false) => {
                let argument_start = static_name.as_ptr() as usize - raw_name.as_ptr() as usize;
                let span_lo = raw_attribute.span.lo.0 + argument_start as u32;
                let span = Span {
                    lo: BytePos(span_lo),
                    hi: BytePos(span_lo + static_name.len() as u32),
                };

                Some(StrOrExpr::Str(StaticStr {
                    span,
                    value: static_name.into(),
                }))
            }

            (dynamic_name, true) => {
                let attr_lo = raw_attribute.span.lo.0;
                let span_lo = attr_lo + dynamic_argument_start as u32;
                let span_hi = attr_lo + dynamic_argument_end as u32;
                let span = Span {
                    lo: BytePos(span_lo),
                    hi: BytePos(span_hi),
                };

                let parsed = match self.parse_expr(dynamic_name, ts!(), span) {
                    Ok(parsed) => parsed,
                    Err(expr_err) => {
                        bail!(js, expr_err);
                    }
                };

                Some(StrOrExpr::Expr(parsed))
            }
        };

        /// Unwrapping the value or failing
        macro_rules! expect_value {
            () => {
                if let Some(ref value) = raw_attribute.value {
                    value
                } else {
                    bail!(ParseErrorKind::DirectiveSyntax);
                }
            };
        }

        macro_rules! get_directives {
            () => {
                vue_directives.get_or_insert_with(|| Box::new(VueDirectives::default()))
            };
        }

        macro_rules! push_directive {
            ($key: ident, $value: expr) => {
                let directives = get_directives!();
                directives.$key = Some($value);
            };
        }

        macro_rules! push_directive_js {
            ($key: ident, $value: expr) => {
                match self.parse_expr($value, ts!(), span) {
                    Ok(parsed) => {
                        let directives = get_directives!();
                        directives.$key = Some(parsed);
                    }
                    Result::Err(expr_err) => self.report_error(expr_err),
                }
            };
        }

        // Construct the directives from parts
        match directive_name {
            // Directives arranged by estimated usage frequency
            "bind" => {
                // Get flags
                let mut is_camel = false;
                let mut is_prop = is_bind_prop;
                let mut is_attr = false;
                for modifier in modifiers.iter() {
                    match modifier.as_ref() {
                        "camel" => is_camel = true,
                        "prop" => is_prop = true,
                        "attr" => is_attr = true,
                        _ => {}
                    }
                }

                let value = match raw_attribute.value {
                    Some(ref value) => Cow::Borrowed(value.as_str()),
                    None => {
                        // v-bind without a value is a shorthand (e.g. just `:foo-bar` is `:foo-bar="fooBar"`).
                        // This only works for static arguments
                        if let Some(StrOrExpr::Str(ref s)) = argument {
                            let mut out = String::with_capacity(raw_name.len());
                            to_camel_case(&s.value, &mut out);
                            Cow::Owned(out)
                        } else {
                            bail!(ParseErrorKind::DirectiveSyntax);
                        }
                    }
                };

                let parsed_expr = match self.parse_expr(&value, ts!(), span) {
                    Ok(parsed) => parsed,
                    Err(expr_err) => {
                        bail!(js, expr_err);
                    }
                };

                attrs_or_bindings.push(AttributeOrBinding::VBind(VBindDirective {
                    argument,
                    value: parsed_expr,
                    is_camel,
                    is_prop,
                    is_attr,
                    span,
                    const_type: fervid_core::ConstantTypes::NotConstant,
                }));
            }

            "on" => {
                let handler = match raw_attribute.value {
                    Some(ref value) => match self.parse_expr(value, ts!(), span) {
                        Ok(parsed) => Some(parsed),
                        Err(expr_err) => {
                            bail!(js, expr_err);
                        }
                    },
                    None => None,
                };

                attrs_or_bindings.push(AttributeOrBinding::VOn(VOnDirective {
                    event: argument,
                    handler,
                    modifiers,
                    span,
                }));
            }

            "if" => {
                let value = expect_value!();
                push_directive_js!(v_if, &value);
            }

            "else-if" => {
                let value = expect_value!();
                push_directive_js!(v_else_if, &value);
            }

            "else" => {
                push_directive!(v_else, ());
            }

            "for" => {
                let value = expect_value!();

                // Inner expression spans must use the actual value start, not the attribute start
                let value_span = match self.get_attribute_value_span(&raw_attribute) {
                    Some(value_span) => value_span,
                    None => {
                        bail!(ParseErrorKind::DirectiveSyntax);
                    }
                };
                // Lex the raw source slice when it matches the SWC-decoded value modulo HTML
                // newline normalization (CR/CRLF -> LF): those bytes are JS line terminators,
                // so the token stream is identical and token spans index the real source
                // exactly. A raw `&` is not proof of decoding (a plain `&&` stays literal),
                // and NUL is replaced by U+FFFD, so only demonstrated character equality
                // selects the raw slice. Values with real character references keep the
                // decoded string so expression semantics stay correct, with inner spans
                // drifting like the upstream decoded-value model does.
                let expr_input: &str = self
                    .input
                    .get(value_span.lo.0 as usize - 1..value_span.hi.0 as usize - 1)
                    .filter(|raw_slice| newline_normalized_eq(raw_slice, value))
                    .unwrap_or(value.as_str());

                let for_parse_result = match parse_v_for(expr_input, value_span, &self.comments) {
                    Ok(result) => result,
                    Err(e) => {
                        // Not really a `js` error, but that macro is convenient here
                        bail!(js, e);
                    }
                };

                push_directive!(
                    v_for,
                    VForDirective {
                        parse_result: Box::new(for_parse_result),
                        patch_flags: Default::default(),
                        span,
                    }
                );
            }

            "model" => {
                let value = expect_value!();

                if let Ok(model_binding) = self.parse_expr(value, ts!(), span) {
                    let directives = get_directives!();
                    directives.v_model.push(VModelDirective {
                        argument,
                        value: model_binding,
                        update_handler: None,
                        modifiers,
                        span,
                    });
                }
            }

            "slot" => {
                let value =
                    raw_attribute
                        .value
                        .and_then(|v| match self.parse_pat(&v, ts!(), span) {
                            Ok(value) => Some(Box::new(value)),
                            Result::Err(_) => None,
                        });
                push_directive!(
                    v_slot,
                    VSlotDirective {
                        slot_name: argument,
                        value,
                    }
                );
            }

            "show" => {
                let value = expect_value!();
                push_directive_js!(v_show, &value);
            }

            "html" => {
                let value = expect_value!();
                push_directive_js!(v_html, &value);
            }

            "text" => {
                let value = expect_value!();
                push_directive_js!(v_text, &value);
            }

            "once" => {
                push_directive!(v_once, ());
            }

            "pre" => {
                push_directive!(v_pre, ());
            }

            "memo" => {
                let value = expect_value!();
                push_directive_js!(v_memo, &value);
            }

            "cloak" => {
                push_directive!(v_cloak, ());
            }

            // Custom
            _ => 'custom: {
                // If no value, include as is
                let Some(value) = raw_attribute.value else {
                    let directives = get_directives!();
                    directives.custom.push(VCustomDirective {
                        name: directive_name.into(),
                        argument,
                        modifiers,
                        value: None,
                        span: raw_attribute.span,
                    });
                    break 'custom;
                };

                // If there is a value, try parsing it and only include the successfully parsed values
                match self.parse_expr(&value, ts!(), span) {
                    Ok(parsed) => {
                        let directives = get_directives!();
                        directives.custom.push(VCustomDirective {
                            name: directive_name.into(),
                            argument,
                            modifiers,
                            value: Some(parsed),
                            span: raw_attribute.span,
                        });
                    }
                    Result::Err(expr_err) => self.report_error(expr_err),
                }
            }
        }

        Ok(())
    }
}

/// Creates `AttributeOrBinding::RegularAttribute`
#[inline]
pub fn create_regular_attribute(raw_attribute: Attribute) -> AttributeOrBinding {
    AttributeOrBinding::RegularAttribute {
        name: raw_attribute.name,
        value: raw_attribute.value,
        span: raw_attribute.span,
    }
}

/// `true` when `raw` equals `decoded` once HTML input-stream newline normalization
/// (CR/CRLF -> LF) is applied to `raw`. This proves the SWC-decoded attribute value lost
/// nothing but newlines (a decoded character reference or a NUL -> U+FFFD replacement
/// fails the scan), so the raw slice can be lexed directly with exact source spans.
/// Non-allocating: ordinary values use byte comparison; only CR values need a character scan
fn newline_normalized_eq(raw: &str, decoded: &str) -> bool {
    if !raw.contains('\r') {
        return raw == decoded;
    }

    let mut raw_chars = raw.chars().peekable();
    let mut decoded_chars = decoded.chars();
    while let Some(ch) = raw_chars.next() {
        let ch = if ch == '\r' {
            if raw_chars.peek() == Some(&'\n') {
                raw_chars.next();
            }
            '\n'
        } else {
            ch
        };
        if decoded_chars.next() != Some(ch) {
            return false;
        }
    }
    decoded_chars.next().is_none()
}

/// `foo-bar-baz` -> `fooBarBaz`
#[inline]
fn to_camel_case(raw: &str, out: &mut String) {
    for (idx, word) in raw.split('-').enumerate() {
        if idx == 0 {
            out.push_str(word);
            continue;
        }

        let first_char = word.chars().next();
        if let Some(ch) = first_char {
            // Uppercase the first char and append to buf
            for ch_component in ch.to_uppercase() {
                out.push(ch_component);
            }

            // Push the rest of the word
            out.push_str(&word[ch.len_utf8()..]);
        }
    }
}

#[cfg(test)]
mod tests {
    use fervid_core::fervid_atom;
    use swc_core::{common::Spanned, ecma::ast::Pat};

    use super::*;

    #[test]
    fn it_parses_regular_attr() {
        test_parse_into_attr("disabled", "true");
        test_parse_into_attr("foo.bar", "true");
        test_parse_into_attr("foo:bar", "true");
        test_parse_into_attr("foo@bar", "true");
        test_parse_into_attr("foo#bar", "true");
        test_parse_into_attr("v.", "true");
    }

    #[test]
    fn it_parses_v_on() {
        assert!(matches!(
            test_parse_into_attr_or_binding("v-on", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: None,
                handler: Some(_),
                modifiers,
                ..
            })) if modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("v-on:click", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Str(s)),
                handler: Some(_),
                modifiers,
                ..
            })) if s.value == "click" && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@click", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Str(s)),
                handler: Some(_),
                modifiers,
                ..
            })) if s.value == "click" && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@click.mod1.mod2", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Str(s)),
                handler: Some(_),
                modifiers,
                ..
            })) if s.value == "click" && modifiers.len() == 2
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@[click]", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Expr(expr)),
                handler: Some(_),
                modifiers,
                ..
            })) if expr.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@[click.click]", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Expr(expr)),
                handler: Some(_),
                modifiers,
                ..
            })) if expr.is_member() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@[click[click]]", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Expr(expr)),
                handler: Some(_),
                modifiers,
                ..
            })) if expr.is_member() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("@[click].mod1", "handle"),
            Some(AttributeOrBinding::VOn(VOnDirective {
                event: Some(StrOrExpr::Expr(expr)),
                handler: Some(_),
                modifiers,
                ..
            })) if expr.is_ident() && modifiers.len() == 1
        ));
    }

    #[test]
    fn it_parses_v_bind() {
        assert!(matches!(
            test_parse_into_attr_or_binding("v-bind", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: None,
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding("v-bind:arg-name", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg-name"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg-name", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg-name"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.mod1", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.camel", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: true,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.prop", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: true,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.attr", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: true,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg.camel.attr.prop.mod", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: true,
                is_prop: true,
                is_attr: true,
                ..
            })) if value.is_ident() && arg.value == "arg"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(".foo", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: true,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "foo"
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_ident()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg.name]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_member()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg[name]]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_member()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":[arg].mod", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Expr(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.is_ident()
        ));
        assert!(matches!(
            test_parse_into_attr_or_binding(":arg[name]", "value"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if value.is_ident() && arg.value == "arg[name]"
        ));
    }

    #[test]
    fn it_supports_shorthand_v_bind() {
        fn test_parse_into_bind(name: &str) -> Option<AttributeOrBinding> {
            let mut errors = Vec::new();
            let mut parser = SfcParser::new("", &mut errors);

            let mut attrs_or_bindings = Vec::new();
            let mut vue_directives = None;
            let result = parser.try_parse_directive(
                Attribute {
                    span: Span {
                        lo: BytePos(1),
                        hi: BytePos(name.len() as u32),
                    },
                    namespace: None,
                    prefix: None,
                    name: FervidAtom::from(name),
                    raw_name: None,
                    value: None,
                    raw_value: None,
                },
                &mut attrs_or_bindings,
                &mut vue_directives,
            );
            assert!(result.is_ok());
            assert!(attrs_or_bindings.len() <= 1);
            assert!(vue_directives.is_none());
            assert!(errors.is_empty());

            attrs_or_bindings.pop()
        }

        assert!(matches!(
            test_parse_into_bind(":msg"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if arg.value == "msg" && value.as_ident().is_some_and(|v| v.sym == "msg")
        ));
        assert!(matches!(
            test_parse_into_bind(":foo-bar"),
            Some(AttributeOrBinding::VBind(VBindDirective {
                argument: Some(StrOrExpr::Str(arg)),
                value,
                is_camel: false,
                is_prop: false,
                is_attr: false,
                ..
            })) if arg.value == "foo-bar" && value.as_ident().is_some_and(|v| v.sym == "fooBar")
        ));
    }

    #[test]
    fn it_tracks_static_argument_span() {
        const SOURCE: &str = r#"<div v-bind:argument="value"></div>"#;

        let mut errors = Vec::new();
        let mut parser = SfcParser::new(SOURCE, &mut errors);
        let mut attrs_or_bindings = Vec::new();
        let mut vue_directives = None;

        let result = parser.try_parse_directive(
            Attribute {
                span: Span {
                    lo: BytePos(6),
                    hi: BytePos(29),
                },
                namespace: None,
                prefix: None,
                name: fervid_atom!("v-bind:argument"),
                raw_name: None,
                value: Some(fervid_atom!("value")),
                raw_value: None,
            },
            &mut attrs_or_bindings,
            &mut vue_directives,
        );

        assert!(result.is_ok());
        let Some(AttributeOrBinding::VBind(VBindDirective {
            argument: Some(StrOrExpr::Str(argument)),
            ..
        })) = attrs_or_bindings.pop()
        else {
            panic!("Expected v-bind with a static argument")
        };

        assert_eq!(
            argument.span,
            Span {
                lo: BytePos(13),
                hi: BytePos(21),
            }
        );
        assert_eq!(
            &SOURCE[argument.span.lo.0 as usize - 1..argument.span.hi.0 as usize - 1],
            "argument"
        );
    }

    #[test]
    fn it_parses_v_slot() {
        fn test_parse_into_slot(name: &str, value: &str) -> VSlotDirective {
            let directives = test_parse_into_vue_directive(name, value);
            directives.v_slot.expect("Slot directive should exist")
        }

        assert!(matches!(
            test_parse_into_slot("v-slot", ""),
            VSlotDirective {
                slot_name: None,
                value: None
            }
        ));
        assert!(matches!(
            test_parse_into_slot("v-slot", "value"),
            VSlotDirective {
                slot_name: None,
                value: Some(value)
            } if value.is_ident()
        ));
        assert!(matches!(
            test_parse_into_slot("v-slot:default", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Str(name)),
                value: Some(value)
            } if value.is_ident() && name.value == "default"
        ));
        assert!(matches!(
            test_parse_into_slot("v-slot:[slot]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value: Some(value)
            } if value.is_ident() && name.is_ident()
        ));
        assert!(matches!(
            test_parse_into_slot("v-slot:[slot.name]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value: Some(value)
            } if value.is_ident() && name.is_member()
        ));
        assert!(matches!(
            test_parse_into_slot("v-slot:[slot[name]]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value: Some(value)
            } if value.is_ident() && name.is_member()
        ));
        assert!(matches!(
            test_parse_into_slot("#default", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Str(name)),
                value: Some(value)
            } if value.is_ident() && name.value == "default"
        ));
        assert!(matches!(
            test_parse_into_slot("#[slot]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value: Some(value)
            } if value.is_ident() && name.is_ident()
        ));
        assert!(matches!(
            test_parse_into_slot("#[slot.name]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value: Some(value)
            } if value.is_ident() && name.is_member()
        ));
        assert!(matches!(
            test_parse_into_slot("#[slot[name]]", "value"),
            VSlotDirective {
                slot_name: Some(StrOrExpr::Expr(name)),
                value: Some(value)
            } if value.is_ident() && name.is_member()
        ));
    }

    #[test]
    fn it_parses_v_for() {
        let directives = test_parse_into_vue_directive("v-for", "(value, key, index) in source");
        let result = directives
            .v_for
            .expect("v-for directive should exist")
            .parse_result;

        assert!(result.source.as_ident().is_some_and(|v| v.sym == "source"));
        assert!(result.value.as_ident().is_some_and(|v| v.sym == "value"));
        assert!(
            result
                .key
                .as_deref()
                .and_then(Pat::as_ident)
                .is_some_and(|v| v.sym == "key")
        );
        assert!(
            result
                .index
                .as_deref()
                .and_then(Pat::as_ident)
                .is_some_and(|v| v.sym == "index")
        );
        assert!(!result.finalized);

        let directives = test_parse_into_vue_directive("v-for", "([a, b], i) of items");
        let result = directives
            .v_for
            .expect("v-for directive should exist")
            .parse_result;
        assert!(result.value.is_array());
        assert!(result.key.as_deref().is_some_and(Pat::is_ident));
        assert!(result.index.is_none());
    }

    // Named subset: all five source location cases, parsed through full SFC attributes
    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-core/__tests__/transforms/vFor.spec.ts#L328-L474
    // Adaptation: native patterns/expressions and one-based byte spans replace Vue loc
    // SFC wrapper shifts upstream offsets by 10; inputs inside wrapper stay unchanged
    mod v_for_source_location {
        use super::*;

        #[test]
        fn value_and_source() {
            check_v_for_template_locations("<span v-for=\"item in items\" />", "item", None, None);
        }

        #[test]
        fn bracketed_value() {
            check_v_for_template_locations(
                "<span v-for=\"( item ) in items\" />",
                "item",
                None,
                None,
            );
        }

        #[test]
        fn de_structured_value() {
            check_v_for_template_locations(
                "<span v-for=\"(  { id, key }) in items\" />",
                "{ id, key }",
                None,
                None,
            );
        }

        #[test]
        fn bracketed_value_key_index() {
            check_v_for_template_locations(
                "<span v-for=\"( item, key, index ) in items\" />",
                "item",
                Some("key"),
                Some("index"),
            );
        }

        #[test]
        fn skipped_key() {
            check_v_for_template_locations(
                "<span v-for=\"( item,, index ) in items\" />",
                "item",
                None,
                Some("index"),
            );
        }

        // Single quotes and a preceding attribute shift the value start
        #[test]
        fn single_quoted_value_after_other_attribute() {
            check_v_for_template_locations(
                "<span id=\"a\" v-for='( item ) in items' />",
                "item",
                None,
                None,
            );
        }

        // HTML whitespace and newlines around `=` must not shift value spans
        #[test]
        fn whitespace_around_equals_double_quoted() {
            check_v_for_template_locations(
                "<span v-for\n=\t\"item in items\"\n />",
                "item",
                None,
                None,
            );
        }

        #[test]
        fn whitespace_around_equals_single_quoted() {
            check_v_for_template_locations("<span v-for = 'item in items' />", "item", None, None);
        }

        // CRLF inside the value is HTML newline-normalized by the
        // HTML parser, but the raw slice keeps the real offset; the helper locates
        // `item`/`items` by their true source position
        #[test]
        fn crlf_inside_value_keeps_exact_spans() {
            check_v_for_template_locations(
                "<span v-for=\"item\r\n in items\" />",
                "item",
                None,
                None,
            );
        }

        // A raw `&&` is not a character reference, so the raw slice
        // is lexed and every span after the CRLF keeps its real source offset
        #[test]
        fn raw_logical_and_after_crlf_keeps_exact_spans() {
            let source = String::from(
                "<template><span v-for=\"item\r\n in rows.filter(x => x.ok && ready)\" /></template>",
            );
            let result = parse_v_for_result(&source);
            let call = result.source.as_call().expect("call source expression");
            for (span, expected) in [
                (result.value.span(), "item"),
                (call.span(), "rows.filter(x => x.ok && ready)"),
            ] {
                let offset = source.find(expected).expect("expected source text");
                assert_eq!(
                    span,
                    Span::new(
                        BytePos(offset as u32 + 1),
                        BytePos((offset + expected.len()) as u32 + 1)
                    ),
                    "{expected}"
                );
                assert_eq!(
                    &source[span.lo.0 as usize - 1..span.hi.0 as usize - 1],
                    expected
                );
            }
        }

        // A real character reference combined with CRLF must keep
        // the DECODED expression (`&&` binary), so this stays on the decoded path.
        // Limitation, like the upstream decoded-value model: inner spans of a decoded
        // value drift by the character-reference length, so no span assertion here
        #[test]
        fn crlf_with_decoded_entity_keeps_logical_and_expression() {
            let source =
                String::from("<template><span v-for=\"item\r\n in a &amp;&amp; b\" /></template>");
            let result = parse_v_for_result(&source);
            let bin = result
                .source
                .as_bin()
                .expect("decoded && binary expression");
            assert!(matches!(bin.op, swc_core::ecma::ast::BinaryOp::LogicalAnd));
            assert!(result.value.as_ident().is_some_and(|id| id.sym == "item"));
        }

        fn parse_v_for_result(source: &str) -> Box<fervid_core::ForParseResult> {
            let mut errors = Vec::new();
            let parsed = SfcParser::new(source, &mut errors)
                .parse_sfc()
                .expect("SFC should parse");
            assert!(errors.is_empty(), "{errors:#?}");
            let template = parsed.template.expect("SFC should contain template");
            let [fervid_core::Node::Element(element)] = template.roots.as_slice() else {
                panic!("Expected one element root")
            };
            element
                .starting_tag
                .directives
                .as_ref()
                .expect("Expected directives")
                .v_for
                .as_ref()
                .expect("Expected v-for")
                .parse_result
                .to_owned()
        }
    }

    #[test]
    fn it_parses_custom_directive() {
        fn test_parse_into_custom(name: &str, value: &str) -> VCustomDirective {
            let mut directives = test_parse_into_vue_directive(name, value);
            directives
                .custom
                .pop()
                .expect("Custom directive should exist")
        }

        assert!(matches!(
            test_parse_into_custom("v-custom-dir", "value"),
            VCustomDirective {
                name,
                argument: None,
                modifiers,
                value: Some(v),
                span: Span { lo: BytePos(1), hi: BytePos(20) },
            } if name == "custom-dir" && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:arg-name", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Str(arg)),
                modifiers,
                value: Some(v),
                span: Span { lo: BytePos(1), hi: BytePos(25) },
            } if name == "custom" && arg.value == "arg-name" && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:[arg-name]", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Expr(arg)),
                modifiers,
                value: Some(v),
                span: Span { lo: BytePos(1), hi: BytePos(27) },
            } if name == "custom" && arg.is_bin() && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:[arg.name]", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Expr(arg)),
                modifiers,
                value: Some(v),
                span: Span { lo: BytePos(1), hi: BytePos(27) },
            } if name == "custom" && arg.is_member() && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:[arg[name]]", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Expr(arg)),
                modifiers,
                value: Some(v),
                span: Span { lo: BytePos(1), hi: BytePos(28) },
            } if name == "custom" && arg.is_member() && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:arg[name]", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Str(arg)),
                modifiers,
                value: Some(v),
                span: Span { lo: BytePos(1), hi: BytePos(26) },
            } if name == "custom" && arg.value == "arg[name]" && v.is_ident() && modifiers.is_empty()
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom.mod1.mod2", "value"),
            VCustomDirective {
                name,
                argument: None,
                modifiers,
                value: Some(v),
                span: Span { lo: BytePos(1), hi: BytePos(26) },
            } if name == "custom" && v.is_ident() && modifiers.len() == 2
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom.[mod1.mod2]", "value"),
            VCustomDirective {
                name,
                argument: None,
                modifiers,
                value: Some(v),
                span: Span { lo: BytePos(1), hi: BytePos(28) },
            } if name == "custom" && v.is_ident() && modifiers.len() == 2
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:arg.mod1", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Str(arg)),
                modifiers,
                value: Some(v),
                span: Span { lo: BytePos(1), hi: BytePos(25) },
            } if name == "custom" && arg.value == "arg" && v.is_ident() && modifiers.len() == 1
        ));
        assert!(matches!(
            test_parse_into_custom("v-custom:[arg].mod1", "value"),
            VCustomDirective {
                name,
                argument: Some(StrOrExpr::Expr(arg)),
                modifiers,
                value: Some(v),
                span: Span { lo: BytePos(1), hi: BytePos(27) },
            } if name == "custom" && arg.is_ident() && v.is_ident() && modifiers.len() == 1
        ));
    }

    fn check_v_for_template_locations(
        input: &str,
        value: &str,
        key: Option<&str>,
        index: Option<&str>,
    ) {
        let source = format!("<template>{input}</template>");
        let mut errors = Vec::new();
        let parsed = SfcParser::new(&source, &mut errors)
            .parse_sfc()
            .expect("SFC should parse");
        assert!(errors.is_empty(), "{errors:#?}");
        let template = parsed.template.expect("SFC should contain template");
        let [fervid_core::Node::Element(element)] = template.roots.as_slice() else {
            panic!("Expected one span element")
        };
        let result = &element
            .starting_tag
            .directives
            .as_ref()
            .expect("Expected directives")
            .v_for
            .as_ref()
            .expect("Expected v-for")
            .parse_result;
        assert!(
            result
                .source
                .as_ident()
                .is_some_and(|ident| ident.sym == "items")
        );
        if value == "{ id, key }" {
            let Pat::Object(pattern) = result.value.as_ref() else {
                panic!("Expected object pattern")
            };
            let [
                swc_core::ecma::ast::ObjectPatProp::Assign(id),
                swc_core::ecma::ast::ObjectPatProp::Assign(key),
            ] = pattern.props.as_slice()
            else {
                panic!("Expected id and key properties")
            };
            assert_eq!(id.key.sym, "id");
            assert_eq!(key.key.sym, "key");
        } else {
            assert!(
                result
                    .value
                    .as_ident()
                    .is_some_and(|ident| ident.sym == value)
            );
        }
        for (alias, expected) in [
            (result.key.as_deref(), key),
            (result.index.as_deref(), index),
        ] {
            assert_eq!(alias.is_some(), expected.is_some());
            if let (Some(alias), Some(expected)) = (alias, expected) {
                assert!(alias.as_ident().is_some_and(|ident| ident.sym == expected));
            }
        }
        let mut spans = vec![
            (result.value.span(), value),
            (result.source.span(), "items"),
        ];
        if let (Some(alias), Some(expected)) = (result.key.as_deref(), key) {
            spans.push((alias.span(), expected));
        }
        if let (Some(alias), Some(expected)) = (result.index.as_deref(), index) {
            spans.push((alias.span(), expected));
        }
        for (span, expected) in spans {
            let offset = source.find(expected).expect("Expected source slice");
            assert_eq!(
                span,
                Span::new(
                    BytePos(offset as u32 + 1),
                    BytePos((offset + expected.len()) as u32 + 1)
                ),
                "{input}: {expected}"
            );
            assert_eq!(
                &source[span.lo.0 as usize - 1..span.hi.0 as usize - 1],
                expected
            );
        }
    }

    fn test_parse_into_attr(name: &str, value: &str) {
        let mut errors = Vec::new();
        // Backing input matches the constructed `name="value"` attribute span
        let source = format!("{name}=\"{value}\"");
        let mut parser = SfcParser::new(&source, &mut errors);

        let mut attrs_or_bindings = Vec::new();
        let mut vue_directives = None;
        let result = parser.try_parse_directive(
            Attribute {
                span: Span {
                    lo: BytePos(1),
                    hi: BytePos((name.len() + value.len() + 3) as u32),
                },
                namespace: None,
                prefix: None,
                name: FervidAtom::from(name),
                raw_name: None,
                value: Some(FervidAtom::from(value)),
                raw_value: None,
            },
            &mut attrs_or_bindings,
            &mut vue_directives,
        );
        assert!(result.is_err());
    }

    fn test_parse_into_attr_or_binding(name: &str, value: &str) -> Option<AttributeOrBinding> {
        let mut errors = Vec::new();
        // Backing input matches the constructed `name="value"` attribute span
        let source = format!("{name}=\"{value}\"");
        let mut parser = SfcParser::new(&source, &mut errors);

        let mut attrs_or_bindings = Vec::new();
        let mut vue_directives = None;
        let result = parser.try_parse_directive(
            Attribute {
                span: Span {
                    lo: BytePos(1),
                    hi: BytePos((name.len() + value.len() + 3) as u32),
                },
                namespace: None,
                prefix: None,
                name: FervidAtom::from(name),
                raw_name: None,
                value: Some(FervidAtom::from(value)),
                raw_value: None,
            },
            &mut attrs_or_bindings,
            &mut vue_directives,
        );
        assert!(result.is_ok());
        assert!(attrs_or_bindings.len() <= 1);
        assert!(vue_directives.is_none());
        assert!(errors.is_empty());

        attrs_or_bindings.pop()
    }

    fn test_parse_into_vue_directive(name: &str, value: &str) -> Box<VueDirectives> {
        let mut errors = Vec::new();
        // Backing input matches the constructed `name="value"` attribute span
        let source = format!("{name}=\"{value}\"");
        let mut parser = SfcParser::new(&source, &mut errors);

        let mut attrs_or_bindings = Vec::new();
        let mut vue_directives = None;
        let result = parser.try_parse_directive(
            Attribute {
                span: Span {
                    lo: BytePos(1),
                    hi: BytePos((name.len() + value.len() + 3) as u32),
                },
                namespace: None,
                prefix: None,
                name: FervidAtom::from(name),
                raw_name: None,
                value: Some(FervidAtom::from(value)),
                raw_value: None,
            },
            &mut attrs_or_bindings,
            &mut vue_directives,
        );
        assert!(result.is_ok());
        assert!(attrs_or_bindings.is_empty());
        assert!(errors.is_empty());

        vue_directives.expect("Directives should exist")
    }
}

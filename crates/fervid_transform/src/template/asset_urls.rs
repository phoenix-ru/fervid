use std::{borrow::Cow, fmt::Write, ops::Range, path::PathBuf, sync::LazyLock};

use fervid_core::{
    AttributeOrBinding, ConstantTypes, ElementNode, FervidAtom, StaticStr, StrOrExpr,
    VBindDirective, fervid_atom, is_js_space,
};
use swc_core::{
    common::{DUMMY_SP, Span},
    ecma::ast::{
        BinExpr, BinaryOp, Expr, Ident, ImportDecl, ImportDefaultSpecifier, ImportSpecifier, Lit,
        Str,
    },
};
use url::Url;

use crate::{
    TransformAssetUrlsConfig, TransformAssetUrlsConfigOptions, TransformSfcContext,
    error::{TemplateError, TemplateErrorKind, TransformError},
};

pub static DEFAULT_OPTIONS: LazyLock<TransformAssetUrlsConfigOptions> =
    LazyLock::new(TransformAssetUrlsConfigOptions::default);

// Adapted from https://github.com/kardeiz/pathetic/blob/3991836305b264aa7579de6ea81aed930cff172b/src/lib.rs#L66-L71
pub static BASE_URL: LazyLock<Result<Url, url::ParseError>> = LazyLock::new(|| "http://_".parse());

pub fn transform_asset_urls(element_node: &mut ElementNode, ctx: &mut TransformSfcContext) {
    match &ctx.transform_asset_urls {
        TransformAssetUrlsConfig::Disabled => (),
        TransformAssetUrlsConfig::EnabledDefault => {
            transform_element_asset_urls(
                element_node,
                &DEFAULT_OPTIONS,
                &mut ctx.errors,
                &mut ctx.bindings_helper.imports,
            );
            transform_element_srcset(
                element_node,
                &DEFAULT_OPTIONS,
                &mut ctx.bindings_helper.imports,
            );
        }
        TransformAssetUrlsConfig::EnabledOptions(opts) => {
            transform_element_asset_urls(
                element_node,
                opts,
                &mut ctx.errors,
                &mut ctx.bindings_helper.imports,
            );
            transform_element_srcset(element_node, opts, &mut ctx.bindings_helper.imports);
        }
    }
}

// Adapted from https://github.com/vuejs/core/blob/3f27c58ffbd4309df369bc89493fdc284dc540bb/packages/compiler-sfc/src/template/transformAssetUrl.ts#L72-L148
fn transform_element_asset_urls(
    element: &mut ElementNode,
    options: &TransformAssetUrlsConfigOptions,
    errors: &mut Vec<TransformError>,
    imports: &mut Vec<ImportDecl>,
) {
    let tags = &options.tags;

    let empty = vec![];
    let attrs = tags.get(&element.starting_tag.tag_name).unwrap_or(&empty);
    let wild_card_attrs = tags.get(&fervid_atom!("*")).unwrap_or(&empty);

    if attrs.is_empty() && wild_card_attrs.is_empty() {
        return;
    }

    for attr in element.starting_tag.attributes.iter_mut() {
        let AttributeOrBinding::RegularAttribute { name, value, span } = attr else {
            continue;
        };

        if !attrs.contains(name) && !wild_card_attrs.contains(name) {
            continue;
        }

        let Some(value) = value else {
            continue;
        };

        // Hash-only values on `use`/`image` (and custom tags) are in-document fragment
        // references; only built-in resource tag attrs can be subpath imports
        let is_hash_only_value = value.starts_with('#');
        if value.trim().is_empty()
            || is_external_url(value)
            || is_data_url(value)
            // a bare `#` is never a valid import specifier
            || value == "#"
            || (is_hash_only_value
                && !can_transform_hash_import(&element.starting_tag.tag_name, name))
            || (!options.include_absolute && !is_relative_url(value))
        {
            continue;
        }

        macro_rules! bail {
            ($err_kind: ident) => {{
                errors.push(TransformError::TemplateError(TemplateError {
                    kind: TemplateErrorKind::$err_kind,
                    span: *span,
                }));
                continue;
            }};
        }

        if let (Some(base_str), Some('.')) = (options.base.as_ref(), value.chars().next()) {
            // explicit base - directly rewrite relative urls into absolute url
            // to avoid generating extra imports
            // Allow for full hostnames provided in options.base
            let Ok(base) = parse_url(base_str) else {
                bail!(TransformAssetUrlsBaseUrlParseFailed)
            };

            // Match the behavior of the official compiler as close as possible
            let mut final_result = String::new();

            // Because `url::Url` parses with a dummy base of `http://_`, we need to check if the result is user-provided or a dummy
            let base_starts_with_double_slash = base_str.starts_with("//");
            let is_dummy = base.scheme() == "http"
                && !base_str.starts_with("http")
                && !base_starts_with_double_slash;

            // Add protocol and host
            if !is_dummy {
                final_result.reserve(base_str.len());

                let protocol = base.scheme();
                if let Some(host_str) = base.host_str() {
                    if base_starts_with_double_slash {
                        // Special handling of `//` user strings, e.g. `//example.com`
                        final_result.push_str("//");
                    } else {
                        final_result.push_str(protocol);
                        final_result.push_str("://");
                    }
                    final_result.push_str(host_str);
                    if let Some(port) = base.port() {
                        let _ = write!(final_result, ":{}", port);
                    }
                }
            }

            // Join the path using `PathBuf` instead of `Url` to mimic the official compiler
            let path_buf: PathBuf = [base.path(), strip_prefix(value)].iter().collect();

            for path_cmp in path_buf.components() {
                match path_cmp {
                    std::path::Component::Prefix(prefix_component) => {
                        let Some(s) = prefix_component.as_os_str().to_str() else {
                            bail!(TransformAssetUrlsUrlParseFailed)
                        };
                        final_result.push_str(s);
                    }
                    std::path::Component::RootDir => {}
                    // `PathBuf::components` normalizes `.` away - if it was left, it is likely at the beginning
                    std::path::Component::CurDir => final_result.push('.'),
                    // Push the parent directory because
                    std::path::Component::ParentDir => final_result.push_str(".."),
                    std::path::Component::Normal(os_str) => {
                        let Some(s) = os_str.to_str() else {
                            bail!(TransformAssetUrlsUrlParseFailed)
                        };
                        final_result.push('/');
                        final_result.push_str(s);
                    }
                }
            }

            // let Some(path_buf_str) = path_buf.to_str() else {
            //     bail!(TransformAssetUrlsUrlParseFailed)
            // };

            // final_result.push_str(path_buf_str);

            *value = FervidAtom::from(final_result);
            continue;
        }

        // There is no good solution for parsing `value` while preserving the original directory signifiers.
        // Parsing using `url::Url` will actively remove any prefix `.` symbols or similar.
        // Unfortunately, reproducing `Node.js`s non-standard `url.parse` in Rust is not possible/feasible,
        // thus we assume that passed string is a valid path already.
        let mut path = strip_prefix(value);
        let mut hash = None;
        if let Some(hash_pos) = path.find('#') {
            hash = Some(&path[hash_pos..]);
            path = &path[..hash_pos];
        }

        let import_expr = get_import_expression(path, hash, *span, imports);

        *attr = AttributeOrBinding::VBind(VBindDirective {
            argument: Some(StrOrExpr::Str(StaticStr {
                span: *span,
                value: name.to_owned(),
            })),
            value: import_expr,
            is_camel: false,
            is_prop: false,
            is_attr: false,
            span: *span,
            const_type: ConstantTypes::CanStringify,
        });
    }
}

/// Normalizes an import source similar to vuejs-core `normalizeDecodedImportPath`:
/// the source is percent-decoded once, before lookup and registration.
///
/// A failed decode keeps the ENTIRE original spelling.
/// `decodeURIComponent` is strict, an invalid escape (e.g. `./a%20%.png`)
/// or decoded bytes which are not valid UTF-8 (e.g. `./%FF.png`)
/// fail the whole decode instead of partially decoding the valid parts.
///
/// `percent_encoding` is deliberately not used here: its decoder is too permissive (an
/// invalid escape stays a literal `%`), so strictness would need a second hand-written
/// scan anyway, turning one pass with one reused buffer into two passes.
///
/// We keep close to vuejs-core - any error decoding will return the original source.
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/templateUtils.ts#L24-L30
fn normalize_decoded_import_path(source: &str) -> Cow<'_, str> {
    // No escape to decode, keep the source borrowed
    if !source.contains('%') {
        return Cow::Borrowed(source);
    }

    let mut decoded: Vec<u8> = Vec::with_capacity(source.len());
    // The hex value of an escape digit, `None` for anything else
    let hex_value = |hex: u8| -> Option<u8> {
        match hex {
            b'0'..=b'9' => Some(hex - b'0'),
            b'a'..=b'f' => Some(hex - b'a' + 10),
            b'A'..=b'F' => Some(hex - b'A' + 10),
            _ => None,
        }
    };

    let mut bytes = source.as_bytes().iter();
    while let Some(&byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }

        // A `%` escape requires two ASCII hex digits, otherwise the whole decode fails
        let (Some(hex_high), Some(hex_low)) = (bytes.next(), bytes.next()) else {
            return Cow::Borrowed(source);
        };
        let (Some(high), Some(low)) = (hex_value(*hex_high), hex_value(*hex_low)) else {
            return Cow::Borrowed(source);
        };
        decoded.push((high << 4) | low);
    }

    // The decoded bytes must form valid UTF-8 as a whole, like `decodeURIComponent`
    match String::from_utf8(decoded) {
        Ok(decoded) => Cow::Owned(decoded),
        Err(_) => Cow::Borrowed(source),
    }
}

/// Registers or reuses the import for a normalized source.
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformAssetUrl.ts#L179-L214
fn get_import_expression(
    path: &str,
    hash: Option<&str>,
    span: Span,
    imports: &mut Vec<ImportDecl>,
) -> Box<Expr> {
    // `path ? path : hash`: empty path falls back to the hash as the import source,
    // e.g. the subpath import `#src/assets/vue.svg`.
    // https://github.com/vuejs/core/issues/9919
    let source = if path.is_empty() {
        hash.unwrap_or("")
    } else {
        path
    };
    if source.is_empty() {
        return Box::new(Expr::Lit(Lit::Str(Str {
            span,
            value: fervid_atom!("").into(),
            raw: None,
        })));
    }

    // Normalize once before lookup and registration, so `./a%20b.png` and `./a b.png`
    // resolve to the same import
    let source = normalize_decoded_import_path(source);

    // TODO: perf - add a cache for this lookup
    let existing_index = imports
        .iter()
        .position(|it| it.src.value == source.as_ref());

    let name_ident = if let Some(existing_index) = existing_index {
        Ident {
            sym: FervidAtom::from(format!("_imports_{existing_index}")),
            ..Default::default()
        }
    } else {
        let name_ident = Ident {
            sym: FervidAtom::from(format!("_imports_{}", imports.len())),
            ..Default::default()
        };

        let specifier = ImportSpecifier::Default(ImportDefaultSpecifier {
            span: DUMMY_SP,
            local: name_ident.to_owned(),
        });

        imports.push(ImportDecl {
            span: DUMMY_SP,
            specifiers: vec![specifier],
            src: Box::new(Str {
                span,
                value: FervidAtom::from(source).into(),
                raw: None,
            }),
            type_only: false,
            with: None,
            phase: Default::default(),
        });

        name_ident
    };

    let name_expr = Box::new(Expr::Ident(name_ident));

    // The hash is only concatenated when there is also a path.
    // Hash-only source when `path.is_empty()` is the import itself
    let Some(hash) = hash.filter(|_| !path.is_empty()) else {
        return name_expr;
    };

    let hash_exp = Box::new(Expr::Bin(BinExpr {
        span,
        op: BinaryOp::Add,
        left: name_expr,
        right: Box::new(Expr::Lit(Lit::Str(Str {
            span,
            value: FervidAtom::from(hash).into(),
            raw: None,
        }))),
    }));

    // TODO Hoisting
    hash_exp
}

/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformSrcset.ts#L23
static SRCSET_TAGS: phf::Set<&'static str> = phf::phf_set! { "img", "source" };

/// A parsed `srcset` image candidate, e.g. `./logo.png 2x`.
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformSrcset.ts#L25-L28
#[derive(Debug, PartialEq, Eq)]
struct ImageCandidate {
    url: String,
    descriptor: Option<String>,
}

// Adapted from https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformSrcset.ts#L40-L184
// Adaptation: Fervid builds the compound value as a JavaScript string concatenation
// (`BinExpr`) instead of a compound expression AST; hoisting is left to codegen via
// `ConstantTypes::CanStringify`, same as the asset URL transform.
fn transform_element_srcset(
    element: &mut ElementNode,
    options: &TransformAssetUrlsConfigOptions,
    imports: &mut Vec<ImportDecl>,
) {
    if !SRCSET_TAGS.contains(element.starting_tag.tag_name.as_str()) {
        return;
    }

    for attr in element.starting_tag.attributes.iter_mut() {
        let AttributeOrBinding::RegularAttribute { name, value, span } = attr else {
            continue;
        };

        if name != "srcset" {
            continue;
        }

        let Some(value) = value else {
            continue;
        };

        if value.is_empty() {
            continue;
        }

        let Some(mut image_candidates) = parse_image_candidates(value) else {
            // An unprovable candidate range: leave the attribute untouched rather
            // than fabricate normalized output (see `collapse_escaped_spaces`)
            continue;
        };
        merge_data_url_candidates(&mut image_candidates);

        let should_process_url = |url: &str| {
            !url.is_empty()
                && !is_external_url_str(url)
                && !is_data_url_str(url)
                && (options.include_absolute || is_relative_url_str(url))
        };

        // When srcset does not contain any qualified URLs, skip transforming
        if !image_candidates
            .iter()
            .any(|candidate| should_process_url(&candidate.url))
        {
            continue;
        }

        // Upstream treats an empty base as falsy, so it must not suppress import transforms
        if let Some(base) = options.base.as_deref().filter(|base| !base.is_empty()) {
            // Decide up front whether imports stay necessary, so the plain-value
            // assembly is not built and then thrown away when they are
            let need_import_transform = image_candidates.iter().any(|candidate| {
                !candidate.url.starts_with('.') && should_process_url(&candidate.url)
            });

            if need_import_transform {
                for candidate in image_candidates.iter_mut() {
                    if candidate.url.starts_with('.') {
                        // Explicit base - directly rewrite relative urls into absolute urls
                        candidate.url = posix_join(base, &candidate.url);
                    }
                }
            } else {
                // No imports: rewrite relative candidates and assemble the final
                // attribute value into one buffer
                let mut assembled = String::new();
                for (index, candidate) in image_candidates.iter_mut().enumerate() {
                    if candidate.url.starts_with('.') {
                        candidate.url = posix_join(base, &candidate.url);
                    }
                    // Positional `set.join(', ')`, like upstream: a leading empty
                    // candidate keeps its entry, e.g. ", ./a.png" -> ", /foo/a.png"
                    if index > 0 {
                        assembled.push_str(", ");
                    }
                    assembled.push_str(&candidate.url);
                    if let Some(descriptor) = &candidate.descriptor {
                        assembled.push(' ');
                        assembled.push_str(descriptor);
                    }
                }
                *value = FervidAtom::from(assembled);
                continue;
            }
        }

        // Build the compound value: imports for qualified urls, string literals for the rest,
        // joined by separators which also carry the descriptors.
        let mut parts: Vec<Box<Expr>> = Vec::new();

        for (index, candidate) in image_candidates.iter().enumerate() {
            if should_process_url(&candidate.url) {
                let mut path = strip_prefix(&candidate.url);
                let mut hash = None;
                if let Some(hash_pos) = path.find('#') {
                    hash = Some(&path[hash_pos..]);
                    path = &path[..hash_pos];
                }

                // `parseUrl` keeps the hash only when there is a path, otherwise the
                // hash is the import source itself (`path ? path : hash`)
                let source = if path.is_empty() {
                    hash.unwrap_or("")
                } else {
                    path
                };
                if source.is_empty() {
                    continue;
                }

                let import_hash = if !path.is_empty() { hash } else { None };
                parts.push(get_import_expression(source, import_hash, *span, imports));
            } else {
                parts.push(Box::new(Expr::Lit(Lit::Str(Str {
                    span: *span,
                    value: FervidAtom::from(candidate.url.as_str()).into(),
                    raw: None,
                }))));
            }

            let is_not_last = image_candidates.len() - 1 > index;
            let separator = match (&candidate.descriptor, is_not_last) {
                (Some(descriptor), true) => Some(format!(" {descriptor}, ")),
                (Some(descriptor), false) => Some(format!(" {descriptor}")),
                (None, true) => Some(String::from(", ")),
                (None, false) => None,
            };
            if let Some(separator) = separator {
                parts.push(Box::new(Expr::Lit(Lit::Str(Str {
                    span: *span,
                    value: FervidAtom::from(separator.as_str()).into(),
                    raw: None,
                }))));
            }
        }

        if parts.is_empty() {
            continue;
        }

        // Left-associative string concatenation of all parts
        let Some(value_expr) = parts.into_iter().reduce(|left, right| {
            Box::new(Expr::Bin(BinExpr {
                span: *span,
                op: BinaryOp::Add,
                left,
                right,
            }))
        }) else {
            continue;
        };

        *attr = AttributeOrBinding::VBind(VBindDirective {
            argument: Some(StrOrExpr::Str(StaticStr {
                span: *span,
                value: name.to_owned(),
            })),
            value: value_expr,
            is_camel: false,
            is_prop: false,
            is_attr: false,
            span: *span,
            const_type: ConstantTypes::CanStringify,
        });
    }
}

/// Split a `srcset` value into image candidates.
/// `None` means that caller must then leave the attribute untouched.
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformSrcset.ts#L52-L60
fn parse_image_candidates(value: &str) -> Option<Vec<ImageCandidate>> {
    let mut candidates = Vec::new();
    for candidate in value.split(',') {
        // Adaptation of vuejs-core `/( |\t|\n|\f|\r)+/g` collapse followed by
        // `.trim()` and `split(' ', 2)`.
        // vuejs-core receives escaped whitespace,
        // Fervid's parser keeps attribute values raw, so only literal escape
        // sequences (e.g. `\t`) and normal spaces separate url and
        // descriptor.
        // Real tab/newline bytes stay inside the url, which matches the
        // official compiler on the same parsed attribute value. Upstream `.trim()`
        // runs after the collapse, so it also removes real tabs, newlines, the BOM
        // and other ECMAScript whitespace which the collapse exposes at the edges.
        let collapsed = collapse_escaped_spaces(candidate)?;

        // vuejs-core `split(' ', 2)`: the descriptor takes only the second token and
        // any further tokens are dropped. With no space the url is the whole
        // normalized value, so consume its buffer directly instead of copying
        let (url, descriptor) = match collapsed.split_once(' ') {
            Some((url_part, rest)) => (
                url_part.to_owned(),
                // `splitn` always yields a first token; the rest is dropped
                Some(rest.splitn(2, ' ').next().unwrap_or_default().to_owned()),
            ),
            None => (collapsed.into_owned(), None),
        };
        candidates.push(ImageCandidate { url, descriptor });
    }
    Some(candidates)
}

/// Collapses runs of spaces and literal `\t`, `\n`, `\f`, `\r` escape sequences
/// into a single space, trimming the result.
///
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformSrcset.ts#L30-L31
fn collapse_escaped_spaces(input: &str) -> Option<Cow<'_, str>> {
    // Buffer is created once at the first separator to rewrite
    let mut normalized: Option<String> = None;

    // A separator run is open; one space is emitted before the next kept character
    let mut pending_space = false;

    // Index of a single space which may still turn out to be a canonical separator,
    // i.e. not leading, trailing or part of a run
    let mut unproven_space: Option<usize> = None;

    // Byte range of the kept (non-trimmable) content, `None` until the first kept char
    let mut kept_range: Option<(usize, usize)> = None;

    // Buffer length after the last kept character, for the trailing edge trim
    let mut kept_buffer_len = 0;

    let mut chars = input.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        let is_escape = ch == '\\'
            // Only the literal `\t`, `\n`, `\f`, `\r` escape sequences act as
            // separators, scanned left to right without overlap, like JS `replace`
            && matches!(chars.peek(), Some((_, 't' | 'n' | 'f' | 'r')));
        if is_escape {
            chars.next();
        }

        if ch == ' ' || is_escape {
            // Leading separators belong to the trimmed edge region
            let Some((kept_start, kept_end)) = kept_range else {
                continue;
            };

            if normalized.is_some() {
                pending_space = true;
            } else if is_escape || unproven_space.is_some() {
                let run_start = unproven_space.unwrap_or(index);
                let slice = input.get(kept_start..run_start)?;
                let mut buffer = String::with_capacity(input.len());
                buffer.push_str(slice);
                normalized = Some(buffer);

                // The seed may end with trimmable characters, so only the content up
                // to the last kept character counts against the trailing edge trim
                kept_buffer_len = kept_end.saturating_sub(kept_start);
                pending_space = true;
                unproven_space = None;
            } else {
                unproven_space = Some(index);
            }
        } else if is_js_space(ch) {
            // Deliberately not `char::is_whitespace`: JS `.trim()` keeps U+0085 and
            // U+001C..U+001F, while removing the BOM
            // Interior ECMAScript whitespace is kept, but it is still trimmable, so a
            // trailing run of it is dropped by the `kept_buffer_len` truncation below.
            // Upstream `replace` emits the collapsed space at the separator position,
            // so a pending collapsed run precedes this real whitespace char; flushing
            // it here keeps the separator order, e.g. `a\t<real tab>b` -> `a <tab>b`.
            // Neither the pending space nor this char counts toward `kept_buffer_len`,
            // so a trailing `run + real whitespace` edge is still trimmed.
            if let Some(normalized) = normalized.as_mut() {
                if pending_space {
                    normalized.push(' ');
                    pending_space = false;
                }
                normalized.push(ch);
            }
            // A space followed by this character is a canonical single separator
            unproven_space = None;
        } else {
            // The kept content range guides the seed and the borrowed fast path
            if let Some((_, kept_end)) = kept_range.as_mut() {
                *kept_end = index + ch.len_utf8();
            } else {
                kept_range = Some((index, index + ch.len_utf8()));
            }

            if let Some(normalized) = normalized.as_mut() {
                // A pending run collapses to one space, except at the leading edge
                if pending_space && kept_buffer_len > 0 {
                    normalized.push(' ');
                }
                normalized.push(ch);
                pending_space = false;
                kept_buffer_len = normalized.len();
            }
            // The unproven space sits before this kept character, so it is canonical
            unproven_space = None;
        }
    }

    match normalized {
        Some(mut normalized) => {
            // Drop the trailing edge region of separators and trimmable whitespace
            normalized.truncate(kept_buffer_len);
            Some(Cow::Owned(normalized))
        }
        None => match kept_range {
            // No kept content, e.g. a candidate of only trimmable characters
            None => Some(Cow::Borrowed("")),
            Some((kept_start, kept_end)) => {
                if kept_start == 0 && kept_end == input.len() {
                    // Nothing was rewritten, so the candidate is already canonical
                    return Some(Cow::Borrowed(input));
                }
                // Trim-only edges: borrow the kept subslice instead of copying it.
                // A bad range propagates as `None`; there is no untrimmed fallback
                input.get(kept_start..kept_end).map(Cow::Borrowed)
            }
        },
    }
}

/// The single normalization buffer, seeded with the already canonical content range.
/// `None` if the seed range is not a valid subslice, propagating the
/// `collapse_escaped_spaces` fallible contract instead of losing the seed content.
fn normalized_buffer(input: &str, seed_range: Range<usize>) -> Option<String> {
    // The output is never longer than the input, so this never grows
    let mut buffer = String::with_capacity(input.len());
    buffer.push_str(input.get(seed_range)?);
    Some(buffer)
}

/// Data urls contain commas after the encoding, so the split parts must be re-merged.
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformSrcset.ts#L62-L71
/// Adaptation: a trailing data url without a following part is kept as-is, instead of
/// the official compiler's out-of-bounds access. A srcset without data urls (the
/// common case) returns after a single scan and keeps its vector; only a srcset with
/// data urls rebuilds it, which reallocates as it refills.
fn merge_data_url_candidates(candidates: &mut Vec<ImageCandidate>) {
    if !candidates
        .iter()
        .any(|candidate| is_data_url_str(&candidate.url))
    {
        return;
    }

    let split_parts = std::mem::take(candidates);
    let mut parts = split_parts.into_iter();
    while let Some(part) = parts.next() {
        if is_data_url_str(&part.url) {
            if let Some(mut next) = parts.next() {
                let mut combined = part.url;
                combined.push(',');
                combined.push_str(&next.url);
                next.url = combined;
                candidates.push(next);
                continue;
            }
        }
        candidates.push(part);
    }
}

/// A minimal `path.posix.join` for the srcset explicit-base path: resolves `.` and `..`,
/// keeps unmatched leading `..` segments for relative bases, and preserves a meaningful
/// trailing separator, like Node's `path.posix.join`.
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformSrcset.ts#L91-L102
fn posix_join(base: &str, url: &str) -> String {
    let joined_path = format!("{base}/{url}");
    let is_absolute = joined_path.starts_with('/');
    let has_trailing_separator = joined_path.ends_with('/');

    let mut segments: Vec<&str> = Vec::new();
    for segment in joined_path.split('/') {
        match segment {
            // Empty and `.` segments collapse, including duplicate slashes
            "" | "." => {}
            ".." => match segments.last().copied() {
                Some("..") => segments.push(".."),
                Some(_) => {
                    segments.pop();
                }
                // Relative paths keep unmatched leading parent directories
                None => {
                    if !is_absolute {
                        segments.push("..");
                    }
                }
            },
            segment => segments.push(segment),
        }
    }

    if segments.is_empty() {
        return if is_absolute {
            String::from("/")
        } else if has_trailing_separator {
            // Node's `normalize` renders an empty relative result as `./` when the
            // joined path ended with a separator, e.g. `join("assets", "../")` -> `./`
            String::from("./")
        } else {
            String::from(".")
        };
    }

    let mut joined = segments.join("/");
    if is_absolute {
        joined.insert(0, '/');
    }
    if has_trailing_separator && !joined.ends_with('/') {
        joined.push('/');
    }

    joined
}

/// Built-in attrs that always represent resource URLs. `use` and `image` are
/// intentionally omitted because their hash-only values are fragment references to
/// in-document elements (e.g. `<image href="#myClip" />`), not module specifiers.
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformAssetUrl.ts#L38-L46
fn can_transform_hash_import(tag: &str, attr_name: &str) -> bool {
    match tag {
        "video" => matches!(attr_name, "src" | "poster"),
        "source" | "img" => attr_name == "src",
        _ => false,
    }
}

fn parse_url(url: &str) -> Result<Url, url::ParseError> {
    BASE_URL
        .as_ref()
        .map_err(Clone::clone)?
        .join(strip_prefix(url))
}

fn strip_prefix(url: &str) -> &str {
    let mut url = url;
    if let Some(stripped_one) = url.strip_prefix('~') {
        if let Some(stripped_two) = stripped_one.strip_prefix('/') {
            url = stripped_two;
        } else {
            url = stripped_one;
        }
    }
    url
}

fn is_relative_url(url: &FervidAtom) -> bool {
    is_relative_url_str(url)
}

/// A leading `#` is relative upstream too, so a subpath import specifier
/// (e.g. `#src/assets/vue.svg`) is processed (Vue #9919).
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/templateUtils.ts#L4-L11
fn is_relative_url_str(url: &str) -> bool {
    let first_char = url.chars().next();
    matches!(first_char, Some('.' | '~' | '@' | '#'))
}

/// https://github.com/vuejs/core/blob/3f27c58ffbd4309df369bc89493fdc284dc540bb/packages/compiler-sfc/src/template/templateUtils.ts#L9-L12
fn is_external_url(url: &FervidAtom) -> bool {
    is_external_url_str(url)
}

fn is_external_url_str(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("//")
}

/// https://github.com/vuejs/core/blob/3f27c58ffbd4309df369bc89493fdc284dc540bb/packages/compiler-sfc/src/template/templateUtils.ts#L14-L17
fn is_data_url(url: &FervidAtom) -> bool {
    is_data_url_str(url)
}

/// JS `/^\s*data:/i`: leading ECMAScript whitespace is allowed and the scheme is
/// case-insensitive, so `DATA:` stays a data url even under `includeAbsolute`.
/// Similar to other functions, this has to use is_js_space and not Rust trim whitespace helpers.
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/templateUtils.ts#L20-L22
fn is_data_url_str(url: &str) -> bool {
    url.trim_start_matches(is_js_space)
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use fervid_core::AttributeOrBinding;
    use swc_core::common::DUMMY_SP;

    use crate::test_utils::{element_from_tag, to_str};

    use super::{
        DEFAULT_OPTIONS, ImageCandidate, TransformAssetUrlsConfigOptions, collapse_escaped_spaces,
        merge_data_url_candidates, normalize_decoded_import_path, parse_image_candidates,
        transform_element_asset_urls, transform_element_srcset,
    };
    use super::{is_data_url, is_external_url, is_relative_url};

    fn srcset_element(value: &str) -> fervid_core::ElementNode {
        let mut element = element_from_tag("img");
        element
            .starting_tag
            .attributes
            .push(AttributeOrBinding::RegularAttribute {
                name: "srcset".into(),
                value: Some(value.into()),
                span: DUMMY_SP,
            });
        element
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateUtils.spec.ts#L8-L12
    #[test]
    fn should_return_true_when_the_first_character_of_the_string_path_is_dot() {
        assert!(is_relative_url(&"./**.vue".into()));
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateUtils.spec.ts#L14-L18
    #[test]
    fn should_return_true_when_the_first_character_of_the_string_path_is_tilde() {
        assert!(is_relative_url(&"~/xx.vue".into()));
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateUtils.spec.ts#L20-L24
    #[test]
    fn should_return_true_when_the_first_character_of_the_string_path_is_at() {
        assert!(is_relative_url(&"@/xx.vue".into()));
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateUtils.spec.ts#L28-L32
    #[test]
    fn should_return_true_when_string_starts_with_http() {
        assert!(is_external_url(&"http://vuejs.org/".into()));
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateUtils.spec.ts#L34-L38
    #[test]
    fn should_return_true_when_string_starts_with_https() {
        assert!(is_external_url(&"https://vuejs.org/".into()));
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateUtils.spec.ts#L40-L44
    #[test]
    fn should_return_true_when_string_starts_with_double_slash() {
        assert!(is_external_url(&"//vuejs.org/".into()));
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateUtils.spec.ts#L48-L50
    #[test]
    fn should_return_true_with_has_not_media_type_and_encode() {
        assert!(is_data_url(&"data:,i".into()));
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateUtils.spec.ts#L52-L54
    #[test]
    fn should_return_true_with_media_type_and_encode() {
        assert!(is_data_url(&"data:image/png;base64,i".into()));
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateUtils.spec.ts#L56-L58
    #[test]
    fn should_return_true_with_media_type_and_has_not_encode() {
        assert!(is_data_url(&"data:image/png,i".into()));
    }

    // Upstream `isDataUrl` is `/^\s*data:/i`, so a `DATA:` url
    // stays a data url. The whitespace bound is JS `\s`, not Rust's Unicode whitespace,
    // which would also trim U+0085
    #[test]
    fn is_data_url_is_case_insensitive_and_js_whitespace_bounded() {
        assert!(is_data_url(&"DATA:image/png;base64,i".into()));
        // cspell:disable-next-line
        assert!(is_data_url(&"\u{feff} \tDATA:image/png,i".into()));
        assert!(!is_data_url(&"\u{85}data:image/png,i".into()));
        assert!(!is_data_url(&"da:ta:image/png,i".into()));
    }

    // A leading `#` became relative in Vue #9919, so subpath
    // import specifiers are processed
    #[test]
    fn should_return_true_when_the_first_character_of_the_string_path_is_hash() {
        assert!(is_relative_url(&"#src/assets/vue.svg".into()));
    }

    fn regular_attr_element(tag: &str, name: &str, value: &str) -> fervid_core::ElementNode {
        let mut element = element_from_tag(tag);
        element
            .starting_tag
            .attributes
            .push(AttributeOrBinding::RegularAttribute {
                name: name.into(),
                value: Some(value.into()),
                span: DUMMY_SP,
            });
        element
    }

    // Adapted from https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateTransformAssetUrl.spec.ts (`transform subpath import paths`, Vue #9919):
    // a hash-only `src` on a built-in resource tag registers the hash as the import
    #[test]
    fn transform_hash_subpath_src_into_import() {
        let mut element = regular_attr_element("img", "src", "#src/assets/vue.svg");
        let mut errors = vec![];
        let mut imports = vec![];
        transform_element_asset_urls(&mut element, &DEFAULT_OPTIONS, &mut errors, &mut imports);

        assert!(errors.is_empty());
        assert_eq!(imports.len(), 1);
        assert_eq!(&*imports[0].src.value, "#src/assets/vue.svg");
        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind src attribute")
        };
        assert_eq!(to_str(v_bind.value.as_ref()), "_imports_0");
    }

    // A bare `#` is never a valid import specifier, and `use`/`image` hash-only values
    // stay in-document fragment references even with `includeAbsolute`
    #[test]
    fn hash_fragment_refs_stay_untouched() {
        let mut options = TransformAssetUrlsConfigOptions::default();
        options.include_absolute = true;

        for (tag, name, value) in [
            ("img", "src", "#"),
            ("use", "href", "#icon"),
            ("image", "xlink:href", "#myClip"),
        ] {
            let mut element = regular_attr_element(tag, name, value);
            let mut errors = vec![];
            let mut imports = vec![];
            transform_element_asset_urls(&mut element, &options, &mut errors, &mut imports);

            assert!(errors.is_empty(), "{tag} {name}={value:?}");
            assert!(imports.is_empty(), "{tag} {name}={value:?}");
            assert!(
                matches!(
                    element.starting_tag.attributes[0],
                    AttributeOrBinding::RegularAttribute { .. }
                ),
                "{tag} {name}={value:?} must stay a plain attribute"
            );
        }
    }

    // `./icons.svg#heart` keeps the import plus the fragment suffix
    #[test]
    fn transform_relative_hash_keeps_import_plus_fragment_suffix() {
        let mut element = regular_attr_element("img", "src", "./icons.svg#heart");
        let mut errors = vec![];
        let mut imports = vec![];
        transform_element_asset_urls(&mut element, &DEFAULT_OPTIONS, &mut errors, &mut imports);

        assert!(errors.is_empty());
        assert_eq!(imports.len(), 1);
        assert_eq!(&*imports[0].src.value, "./icons.svg");
        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind src attribute")
        };
        assert_eq!(to_str(v_bind.value.as_ref()), r##"_imports_0+"#heart""##);
    }

    // Uppercase `DATA:` stays a data url with `includeAbsolute`, in a single-URL
    // attribute and next to a real relative import candidate in the same srcset
    #[test]
    fn uppercase_data_url_is_not_imported() {
        let mut options = TransformAssetUrlsConfigOptions::default();
        options.include_absolute = true;

        let mut element = regular_attr_element("img", "src", "DATA:image/png;base64,i");
        let mut errors = vec![];
        let mut imports = vec![];
        transform_element_asset_urls(&mut element, &options, &mut errors, &mut imports);
        assert!(errors.is_empty() && imports.is_empty());
        assert!(matches!(
            element.starting_tag.attributes[0],
            AttributeOrBinding::RegularAttribute { .. }
        ));

        let mut element = srcset_element("./a.png, DATA:image/png;base64,i 2x");
        transform_element_srcset(&mut element, &options, &mut imports);
        assert_eq!(imports.len(), 1);
        assert_eq!(&*imports[0].src.value, "./a.png");
        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind srcset attribute")
        };
        assert_eq!(
            to_str(v_bind.value.as_ref()),
            r#"_imports_0+", "+"DATA:image/png;base64,i"+" 2x""#
        );
    }

    // Hash-only srcset candidates become subpath imports, while a relative url with a
    // fragment keeps the import plus the suffix (Vue #9919)
    #[test]
    fn srcset_hash_candidates_import_and_keep_suffix() {
        let mut element = srcset_element("#src/assets/vue.svg, ./icons.svg#heart");
        let mut imports = vec![];
        transform_element_srcset(&mut element, &DEFAULT_OPTIONS, &mut imports);

        assert_eq!(imports.len(), 2);
        assert_eq!(&*imports[0].src.value, "#src/assets/vue.svg");
        assert_eq!(&*imports[1].src.value, "./icons.svg");
        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind srcset attribute")
        };
        assert_eq!(
            to_str(v_bind.value.as_ref()),
            r##"_imports_0+", "+_imports_1+"#heart""##
        );
    }

    // Adapted from https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateTransformSrcset.spec.ts
    // Intrinsic source->IR checks: `srcset` value string -> candidate IR and value expression
    #[test]
    fn transform_srcset_relative_candidates_into_import_concat() {
        // <img srcset="./logo.png 2x, ./logo.png"/>
        let mut element = srcset_element("./logo.png 2x, ./logo.png");
        let mut imports = vec![];
        transform_element_srcset(&mut element, &DEFAULT_OPTIONS, &mut imports);

        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind srcset attribute")
        };
        // Both candidates dedupe onto the same import
        assert_eq!(
            to_str(v_bind.value.as_ref()),
            r#"_imports_0+" 2x, "+_imports_0"#
        );
        assert_eq!(imports.len(), 1);
        assert_eq!(&*imports[0].src.value, "./logo.png");
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateTransformSrcset.spec.ts (`transform srcset w/ base`)
    #[test]
    fn transform_srcset_w_base_rewrites_relative_urls_without_imports() {
        // <img srcset="/logo.png, ./logo.png 2x"/>
        let mut element = srcset_element("/logo.png, ./logo.png 2x");
        let mut options = TransformAssetUrlsConfigOptions::default();
        options.base = Some("/foo".into());

        let mut imports = vec![];
        transform_element_srcset(&mut element, &options, &mut imports);

        assert!(imports.is_empty());
        let AttributeOrBinding::RegularAttribute { value, .. } =
            &element.starting_tag.attributes[0]
        else {
            panic!("Expected a plain srcset attribute")
        };
        assert_eq!(value.as_deref(), Some("/logo.png, /foo/logo.png 2x"));
    }

    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/__tests__/templateTransformSrcset.spec.ts (`transform srcset w/ includeAbsolute: true`)
    #[test]
    fn transform_srcset_w_include_absolute_processes_absolute_urls() {
        // <img srcset="/logo.png, ./logo.png 2x"/>
        let mut element = srcset_element("/logo.png, ./logo.png 2x");
        let mut options = TransformAssetUrlsConfigOptions::default();
        options.include_absolute = true;

        let mut imports = vec![];
        transform_element_srcset(&mut element, &options, &mut imports);

        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind srcset attribute")
        };
        assert_eq!(
            to_str(v_bind.value.as_ref()),
            r#"_imports_0+", "+_imports_1+" 2x""#
        );
        assert_eq!(imports.len(), 2);
        assert_eq!(&*imports[0].src.value, "/logo.png");
        assert_eq!(&*imports[1].src.value, "./logo.png");
    }

    // External, data and empty candidates alone must not trigger the transform
    #[test]
    fn srcset_without_qualified_urls_is_left_unchanged() {
        let mut element =
            srcset_element("https://example.com/logo.png, https://example.com/logo.png 2x");
        let mut imports = vec![];
        transform_element_srcset(&mut element, &DEFAULT_OPTIONS, &mut imports);
        assert!(imports.is_empty());
        assert!(matches!(
            element.starting_tag.attributes[0],
            AttributeOrBinding::RegularAttribute { .. }
        ));

        // `srcset=" "` - the only candidate URL is empty
        let mut element = srcset_element(" ");
        transform_element_srcset(&mut element, &DEFAULT_OPTIONS, &mut imports);
        assert!(matches!(
            element.starting_tag.attributes[0],
            AttributeOrBinding::RegularAttribute { .. }
        ));
    }

    // Data urls contain commas, so the split parts must be re-merged
    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformSrcset.ts#L62-L71
    #[test]
    fn srcset_data_url_candidates_are_re_merged() {
        let mut candidates =
            parse_image_candidates("data:image/png;base64,i 1x, data:image/png;base64,i 2x")
                .expect("candidates must normalize");
        merge_data_url_candidates(&mut candidates);
        assert_eq!(
            candidates,
            vec![
                ImageCandidate {
                    url: "data:image/png;base64,i".into(),
                    descriptor: Some("1x".into()),
                },
                ImageCandidate {
                    url: "data:image/png;base64,i".into(),
                    descriptor: Some("2x".into()),
                },
            ]
        );

        // A trailing data url without a following part is kept as-is, unlike the
        // official compiler's out-of-bounds crash
        let mut candidates =
            parse_image_candidates("data:image/png;base64").expect("candidates must normalize");
        merge_data_url_candidates(&mut candidates);
        assert_eq!(
            candidates,
            vec![ImageCandidate {
                url: "data:image/png;base64".into(),
                descriptor: None,
            }]
        );
    }

    // Relative bases keep unmatched leading parent segments, like Node's `path.posix.join`
    #[test]
    fn srcset_w_relative_base_keeps_parent_segments() {
        let mut element = srcset_element("./logo.png");
        let mut options = TransformAssetUrlsConfigOptions::default();
        options.base = Some("../assets".into());

        let mut imports = vec![];
        transform_element_srcset(&mut element, &options, &mut imports);

        assert!(imports.is_empty());
        let AttributeOrBinding::RegularAttribute { value, .. } =
            &element.starting_tag.attributes[0]
        else {
            panic!("Expected a plain srcset attribute")
        };
        assert_eq!(value.as_deref(), Some("../assets/logo.png"));
    }

    // An empty relative join result keeps its trailing separator,
    // like Node's `join("assets", "../")` -> `./` (plain `join("assets", "..")` stays
    // `.`), while a normal parent traversal through the same base is unchanged
    #[test]
    fn srcset_w_base_empty_relative_result_keeps_trailing_slash() {
        let mut element = srcset_element("../logo.png 2x, ../");
        let mut options = TransformAssetUrlsConfigOptions::default();
        options.base = Some("assets".into());

        let mut imports = vec![];
        transform_element_srcset(&mut element, &options, &mut imports);

        assert!(imports.is_empty());
        let AttributeOrBinding::RegularAttribute { value, .. } =
            &element.starting_tag.attributes[0]
        else {
            panic!("Expected a plain srcset attribute")
        };
        // Node: `join("assets", "../logo.png")` -> `logo.png`, `join("assets", "../")` -> `./`
        assert_eq!(value.as_deref(), Some("logo.png 2x, ./"));
    }

    // A meaningful trailing separator is preserved
    #[test]
    fn srcset_w_base_preserves_trailing_separator() {
        let mut element = srcset_element("./sub/");
        let mut options = TransformAssetUrlsConfigOptions::default();
        options.base = Some("/foo/".into());

        let mut imports = vec![];
        transform_element_srcset(&mut element, &options, &mut imports);

        assert!(imports.is_empty());
        let AttributeOrBinding::RegularAttribute { value, .. } =
            &element.starting_tag.attributes[0]
        else {
            panic!("Expected a plain srcset attribute")
        };
        assert_eq!(value.as_deref(), Some("/foo/sub/"));
    }

    // A base with both a relative candidate and an import-qualified candidate: the
    // relative url is still rewritten to the base, the qualified one becomes an import
    #[test]
    fn srcset_w_base_and_import_candidate_mixes_literal_and_import() {
        let mut element = srcset_element("./a.png 2x, @/b.png");
        let mut options = TransformAssetUrlsConfigOptions::default();
        options.base = Some("/foo".into());

        let mut imports = vec![];
        transform_element_srcset(&mut element, &options, &mut imports);

        assert_eq!(imports.len(), 1);
        assert_eq!(&*imports[0].src.value, "@/b.png");
        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind srcset attribute")
        };
        assert_eq!(
            to_str(v_bind.value.as_ref()),
            r#""/foo/a.png"+" 2x, "+_imports_0"#
        );
    }

    // Upstream's `set.join(', ')` is positional, so an empty candidate keeps its
    // entry: ", ./a.png" with base "/foo" must produce ", /foo/a.png", not lose
    // the leading empty candidate
    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformSrcset.ts#L88-L105
    #[test]
    fn srcset_w_base_keeps_leading_empty_candidate() {
        let mut element = srcset_element(", ./a.png");
        let mut options = TransformAssetUrlsConfigOptions::default();
        options.base = Some("/foo".into());

        let mut imports = vec![];
        transform_element_srcset(&mut element, &options, &mut imports);

        assert!(imports.is_empty());
        let AttributeOrBinding::RegularAttribute { value, .. } =
            &element.starting_tag.attributes[0]
        else {
            panic!("Expected a plain srcset attribute")
        };
        assert_eq!(value.as_deref(), Some(", /foo/a.png"));

        // Combined: empty candidate + re-merged data url + relative candidate
        let mut element = srcset_element(", data:image/png;base64,i 1x, ./a.png");
        let mut imports = vec![];
        transform_element_srcset(&mut element, &options, &mut imports);

        assert!(imports.is_empty());
        let AttributeOrBinding::RegularAttribute { value, .. } =
            &element.starting_tag.attributes[0]
        else {
            panic!("Expected a plain srcset attribute")
        };
        assert_eq!(
            value.as_deref(),
            Some(", data:image/png;base64,i 1x, /foo/a.png")
        );
    }

    // The same positional behavior survives an import-qualified candidate: the
    // empty candidate stays a leading empty literal in the compound value
    #[test]
    fn srcset_w_base_empty_candidate_mixes_with_import() {
        let mut element = srcset_element(", ./a.png, @/b.png");
        let mut options = TransformAssetUrlsConfigOptions::default();
        options.base = Some("/foo".into());

        let mut imports = vec![];
        transform_element_srcset(&mut element, &options, &mut imports);

        assert_eq!(imports.len(), 1);
        assert_eq!(&*imports[0].src.value, "@/b.png");
        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind srcset attribute")
        };
        assert_eq!(
            to_str(v_bind.value.as_ref()),
            r#"""+", "+"/foo/a.png"+", "+_imports_0"#
        );
    }

    // Upstream treats an empty base as falsy - it must not suppress import transforms
    #[test]
    fn srcset_w_empty_base_option_still_transforms_imports() {
        let mut element = srcset_element("./logo.png 2x");
        let mut options = TransformAssetUrlsConfigOptions::default();
        options.base = Some(String::new());

        let mut imports = vec![];
        transform_element_srcset(&mut element, &options, &mut imports);

        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind srcset attribute")
        };
        assert_eq!(to_str(v_bind.value.as_ref()), r#"_imports_0+" 2x""#);
        assert_eq!(imports.len(), 1);
    }

    /// Parse a template with the native parser and split its `srcset` attribute into
    /// candidates, to pin the actual attribute value representation.
    fn srcset_candidates_from_template(source: &str) -> Vec<ImageCandidate> {
        let mut parse_errors = vec![];
        let sfc = fervid_parser::SfcParser::new(
            &format!("<template>{source}</template>"),
            &mut parse_errors,
        )
        .parse_sfc()
        .expect("template must parse");
        assert!(parse_errors.is_empty(), "{parse_errors:?}");

        let template = sfc.template.expect("template must exist");
        let element = template
            .roots
            .iter()
            .find_map(|node| match node {
                fervid_core::Node::Element(element) => Some(element),
                _ => None,
            })
            .expect("template must contain an element");
        let AttributeOrBinding::RegularAttribute { value, .. } =
            &element.starting_tag.attributes[0]
        else {
            panic!("Expected a plain srcset attribute")
        };
        parse_image_candidates(value.as_deref().unwrap_or_default())
            .expect("candidates must normalize")
    }

    // Native parser check: the Fervid attribute value keeps whitespace raw, unlike the
    // upstream comment about escaped sequences. Only spaces and literal `\t`-style
    // escape sequences separate the descriptor; real tabs/newlines stay in the url and
    // other backslashes are preserved.
    #[test]
    fn srcset_candidates_use_parser_attribute_value_whitespace() {
        // A real tab does not separate the descriptor
        assert_eq!(
            srcset_candidates_from_template(r#"<img srcset="./real-tab.png	2x" />"#),
            vec![ImageCandidate {
                url: "./real-tab.png\t2x".into(),
                descriptor: None,
            }]
        );

        // A real newline does not separate the descriptor either
        assert_eq!(
            srcset_candidates_from_template("<img srcset=\"./real-newline.png\n2x\" />"),
            vec![ImageCandidate {
                url: "./real-newline.png\n2x".into(),
                descriptor: None,
            }]
        );

        // A literal `\t` escape sequence does
        assert_eq!(
            srcset_candidates_from_template(r#"<img srcset="./escaped-tab.png\t2x" />"#),
            vec![ImageCandidate {
                url: "./escaped-tab.png".into(),
                descriptor: Some("2x".into()),
            }]
        );

        // Other backslashes stay inside the url
        assert_eq!(
            srcset_candidates_from_template(r#"<img srcset="./back\slash.png 2x" />"#),
            vec![ImageCandidate {
                url: r"./back\slash.png".into(),
                descriptor: Some("2x".into()),
            }]
        );
    }

    // Normalization contract: canonical candidates borrow the input, trim-only edges
    // borrow the kept subslice, and only interior rewrites allocate one owned buffer
    #[test]
    fn collapse_escaped_spaces_borrows_or_allocates_once() {
        // Canonical: no space runs, no leading/trailing space, no literal escapes
        for canonical in [
            "",
            "./a.png",
            "./a.png 1x",
            r"./back\slash.png 2x",
            r"./a.png\",
            "./real\ttab.png 1x",
        ] {
            assert_eq!(
                collapse_escaped_spaces(canonical),
                Some(Cow::Borrowed(canonical)),
                "{canonical:?} must be borrowed unchanged"
            );
        }

        // Trim-only edges borrow the kept subslice without allocating
        for (trim_only, expected) in [
            (" ./a.png", "./a.png"),
            ("./a.png ", "./a.png"),
            ("  ./a.png", "./a.png"),
            // A trailing backslash stays literal, but a trailing space trims
            (r"./a.png\ ", "./a.png\\"),
        ] {
            let normalized =
                collapse_escaped_spaces(trim_only).expect("trim-only edge must normalize");
            assert_eq!(normalized, expected, "{trim_only:?}");
            assert!(
                matches!(normalized, Cow::Borrowed(_)),
                "{trim_only:?} must borrow the trimmed subslice"
            );
        }

        let cases = [
            // Literal escape sequences separate url and descriptor
            (r"./a.png\t2x", "./a.png 2x"),
            (r"./a.png\n2x", "./a.png 2x"),
            (r"./a.png\f2x", "./a.png 2x"),
            (r"./a.png\r2x", "./a.png 2x"),
            // An escape continues an open space run
            (r"./a.png \t2x", "./a.png 2x"),
            (r"./a.png\t 2x", "./a.png 2x"),
            // Runs of spaces and leading/trailing whitespace collapse and trim
            ("  ./a.png   2x  ", "./a.png 2x"),
            // A single backslash before an escape letter is not an escape itself
            (r"a\\tb", r"a\ b"),
            // A real tab stays inside the url
            ("./a.png\tb  2x", "./a.png\tb 2x"),
            // A collapsed run is emitted at the escape position, before the real tab,
            // like upstream `replace`, so `a\t<tab>b` normalizes to `a <tab>b`
            ("a\\t\tb", "a \tb"),
            // A repeated space collapses before a following real tab
            ("a  \tb", "a \tb"),
        ];
        for (input, expected) in cases {
            let normalized =
                collapse_escaped_spaces(input).expect("interior rewrite must normalize");
            assert_eq!(normalized, expected, "{input:?}");
            assert!(
                matches!(normalized, Cow::Owned(_)),
                "{input:?} must allocate the normalized output"
            );
        }
    }

    // Upstream `.trim()` removes real tabs/newlines and other ECMAScript whitespace
    // (including the BOM) at the candidate edges, and `split(' ', 2)` keeps only the
    // first descriptor token
    #[test]
    fn srcset_candidate_edge_whitespace_and_descriptor_tokens() {
        // Multiline srcset candidates keep their descriptor after the edge trim
        assert_eq!(
            parse_image_candidates("./a.png 2x,\n  ./b.png 1x").expect("candidates must normalize"),
            vec![
                ImageCandidate {
                    url: "./a.png".into(),
                    descriptor: Some("2x".into()),
                },
                ImageCandidate {
                    url: "./b.png".into(),
                    descriptor: Some("1x".into()),
                },
            ]
        );

        // The BOM is trimmed, but U+0085 is not an ECMAScript whitespace character
        assert_eq!(
            parse_image_candidates("\u{feff}./bom.png 1x").expect("candidates must normalize"),
            vec![ImageCandidate {
                url: "./bom.png".into(),
                descriptor: Some("1x".into()),
            }]
        );
        assert_eq!(
            parse_image_candidates("\u{85}./nel.png 1x").expect("candidates must normalize"),
            vec![ImageCandidate {
                url: "\u{85}./nel.png".into(),
                descriptor: Some("1x".into()),
            }]
        );

        // Tokens after the first descriptor token are dropped, like `split(' ', 2)`
        assert_eq!(
            parse_image_candidates("./a.png 1x 2x").expect("candidates must normalize"),
            vec![ImageCandidate {
                url: "./a.png".into(),
                descriptor: Some("1x".into()),
            }]
        );

        // An interior real tab between two spaces stays in the descriptor token
        assert_eq!(
            parse_image_candidates("./a.png \t 2x").expect("candidates must normalize"),
            vec![ImageCandidate {
                url: "./a.png".into(),
                descriptor: Some("\t".into()),
            }]
        );
    }

    // A collapsed escape run precedes a following real tab, so the import source keeps
    // the clean url and the real tab starts the descriptor token, matching upstream
    // `replace(escapedSpaceCharacters, ' ')`. Before the fix the real tab ended inside
    // the imported filename
    #[test]
    fn transform_srcset_collapsed_run_precedes_real_tab_in_import() {
        // <img srcset="./a.png\t<real tab>2x"/> - literal `\t` escape, then a real tab
        let mut element = srcset_element("./a.png\\t\t2x");
        let mut imports = vec![];
        transform_element_srcset(&mut element, &DEFAULT_OPTIONS, &mut imports);

        assert_eq!(imports.len(), 1);
        assert_eq!(&*imports[0].src.value, "./a.png");
        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind srcset attribute")
        };
        assert_eq!(to_str(v_bind.value.as_ref()), "_imports_0+\" \t2x\"");
    }

    // `normalizeDecodedImportPath` keeps the ENTIRE original spelling when
    // `decodeURIComponent` fails (surrogates are not valid UTF-8), so the invalid
    // UTF-8 candidate registers a plain import instead of rejecting the whole
    // `srcset` value, like upstream
    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/templateUtils.ts#L24-L30
    #[test]
    fn srcset_invalid_utf8_candidate_keeps_original_import_spelling() {
        // The second path decodes to invalid UTF-8
        let mut element = srcset_element("./ok.png, .%ED%A0%80.png");
        let mut imports = vec![];
        transform_element_srcset(&mut element, &DEFAULT_OPTIONS, &mut imports);

        assert_eq!(imports.len(), 2);
        assert_eq!(&*imports[0].src.value, "./ok.png");
        assert_eq!(&*imports[1].src.value, ".%ED%A0%80.png");
        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind srcset attribute")
        };
        assert_eq!(
            to_str(v_bind.value.as_ref()),
            r#"_imports_0+", "+_imports_1"#
        );
    }

    // `resolveOrRegisterImport` normalizes once before lookup and registration, so
    // candidates which decode to the same source share one import
    // https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-sfc/src/template/transformSrcset.ts#L116-L135
    #[test]
    fn transform_srcset_decoded_duplicates_share_one_import() {
        // <img srcset="./a%20b.png 1x, ./a%20b.png 2x"/>
        let mut element = srcset_element("./a%20b.png 1x, ./a%20b.png 2x");
        let mut imports = vec![];
        transform_element_srcset(&mut element, &DEFAULT_OPTIONS, &mut imports);

        assert_eq!(imports.len(), 1);
        assert_eq!(&*imports[0].src.value, "./a b.png");
        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind srcset attribute")
        };
        assert_eq!(
            to_str(v_bind.value.as_ref()),
            r#"_imports_0+" 1x, "+_imports_0+" 2x""#
        );

        // Combined with a hash, the decoded path keeps the hash concatenation and the
        // second candidate still resolves to the same import
        let mut element = srcset_element("./a%20b.png#frag 1x, ./a%20b.png 2x");
        let mut imports = vec![];
        transform_element_srcset(&mut element, &DEFAULT_OPTIONS, &mut imports);

        assert_eq!(imports.len(), 1);
        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[0] else {
            panic!("Expected a v-bind srcset attribute")
        };
        assert_eq!(
            to_str(v_bind.value.as_ref()),
            r##"_imports_0+"#frag"+" 1x, "+_imports_0+" 2x""##
        );
    }

    // A failed decode must not partially decode the valid escapes: `%.` is not a valid
    // escape and `%FF` is not valid UTF-8, so each candidate keeps its ENTIRE
    // original spelling (a permissive percent decode would wrongly produce `./a %.png`)
    #[test]
    fn transform_srcset_failed_decode_keeps_original_spelling() {
        let mut element = srcset_element("./a%20%.png 2x, ./%FF.png 1x");
        let mut imports = vec![];
        transform_element_srcset(&mut element, &DEFAULT_OPTIONS, &mut imports);

        assert_eq!(imports.len(), 2);
        assert_eq!(&*imports[0].src.value, "./a%20%.png");
        assert_eq!(&*imports[1].src.value, "./%FF.png");
    }

    // Valid sources deduplicate across `src` and `srcset` through the shared import list
    #[test]
    fn src_and_srcset_dedup_normalized_imports() {
        let mut element = element_from_tag("img");
        for (name, value) in [("src", "./a b.png"), ("srcset", "./a%20b.png 2x")] {
            element
                .starting_tag
                .attributes
                .push(AttributeOrBinding::RegularAttribute {
                    name: name.into(),
                    value: Some(value.into()),
                    span: DUMMY_SP,
                });
        }

        let mut errors = vec![];
        let mut imports = vec![];
        transform_element_asset_urls(&mut element, &DEFAULT_OPTIONS, &mut errors, &mut imports);
        transform_element_srcset(&mut element, &DEFAULT_OPTIONS, &mut imports);

        assert!(errors.is_empty());
        assert_eq!(imports.len(), 1);
        assert_eq!(&*imports[0].src.value, "./a b.png");
        let AttributeOrBinding::VBind(v_bind) = &element.starting_tag.attributes[1] else {
            panic!("Expected a v-bind srcset attribute")
        };
        assert_eq!(to_str(v_bind.value.as_ref()), r#"_imports_0+" 2x""#);
    }

    // Contract: a no-percent source stays borrowed, a decoded source allocates
    #[test]
    fn normalize_decoded_import_path_borrows_and_owns() {
        assert!(matches!(
            normalize_decoded_import_path("./a b.png"),
            Cow::Borrowed(_)
        ));
        assert_eq!(normalize_decoded_import_path("./a%20b.png"), "./a b.png");
        // Lowercase hex and multi-byte UTF-8 decode like `decodeURIComponent`
        assert_eq!(
            normalize_decoded_import_path("./a%20%c3%A9.png"),
            "./a é.png"
        );
    }
}

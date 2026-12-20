//! The main public crate of the `fervid` project.
//!
//! Here's how you can use `fervid` to generate a module from an SFC:
//! <p style="background:rgba(255,181,77,0.16);padding:0.75em;">
//! <strong>Warning:</strong> This example is very likely to change in the future.
//! Please note that fervid is still unstable.
//! </p>
//!
//! ```
//! use swc_core::{common::FileName, ecma::ast::Expr};
//!
//! let input = r#"
//!   <template><div>hello world</div></template>
//! "#;
//!
//! // Parse
//! let sfc = fervid_parser::parse_sfc(input).unwrap().descriptor;
//!
//! // Do the necessary transformations
//! let mut transform_errors = Vec::new();
//! let transform_options = fervid_transform::TransformSfcOptions {
//!   is_prod: true,
//!   is_ce: false,
//!   inline_template: sfc.script_setup.is_some(),
//!   props_destructure: fervid_transform::PropsDestructureConfig::default(),
//!   scope_id: "filehash",
//!   filename: "input.vue",
//!   transform_asset_urls: fervid_transform::TransformAssetUrlsConfig::default(),
//!   directive_transforms: Default::default(),
//!   node_transforms: Default::default(),
//! };
//! let transform_result = fervid_transform::transform_sfc(sfc, transform_options, &mut transform_errors);
//!
//! // Create the context and generate the template block
//! let mut ctx = fervid_codegen::CodegenContext::with_bindings_helper(transform_result.bindings_helper);
//!
//! let template_expr: Option<Expr> = transform_result.template_block.and_then(|template_block| {
//!     ctx.generate_sfc_template(&template_block)
//! });
//!
//! // Generate the module code
//! let sfc_module = ctx.generate_module(
//!     template_expr,
//!     *transform_result.module,
//!     transform_result.exported_obj,
//!     transform_result.setup_fn,
//!     None,
//! );
//!
//! // (Optional) Stringify the code
//! let compiled_code = fervid_codegen::CodegenContext::stringify(input, &sfc_module, FileName::Custom("input.vue".into()), false, false);
//! ```

pub mod errors;

use errors::CompileError;
use fervid_codegen::CodegenContext;
pub use fervid_core::*;
pub use fervid_parser::SfcParseOptions;
use fervid_parser::{ParseError, ParseErrorKind};
use fervid_parser::{ParsedSfc, SfcParseFailure, parse_sfc_with_options};
pub use fervid_transform::{
    PropsDestructureConfig, SetupBinding, TransformSfcOptions, style::should_transform_style_block,
    transform_sfc,
};
use fervid_transform::{TransformAssetUrlsConfig, transform_sfc_with_script_comments};
use std::borrow::Cow;
use swc_core::{
    common::{DUMMY_SP, FileName, SourceMap, sync::Lrc},
    ecma::ast::Expr,
};

// TODO Add severity to errors
// TODO Better structs

#[derive(Debug, Clone)]
pub struct CompileOptions<'o> {
    // ast?: RootNode;
    pub filename: Cow<'o, str>,
    /// Scope ID to use instead of hashing the source.
    pub id: Option<Cow<'o, str>>,
    /// Parser settings. The compiler's source map assigns the source base.
    pub parser_options: Option<&'o SfcParseOptions>,
    // pub scoped: Option<bool>,
    // pub slotted: Option<bool>,
    pub is_prod: Option<bool>,
    pub is_custom_element: Option<bool>,
    pub inline_template: Option<bool>,
    pub ssr: Option<bool>,
    pub props_destructure: Option<PropsDestructureConfig>,
    // pub ssrCssVars?: string[],
    // pub inMap?: RawSourceMap,
    // pub compiler?: TemplateCompiler,
    // pub compilerOptions?: CompilerOptions,
    // pub preprocessLang?: string,
    // pub preprocessOptions?: any,
    // In some cases, compiler-sfc may not be inside the project root (e.g. when
    // linked or globally installed). In such cases a custom `require` can be
    // passed to correctly resolve the preprocessors.
    // preprocessCustomRequire?: (id: string) => any;

    // Configure what tags/attributes to transform into asset url imports,
    // or disable the transform altogether with `false`.
    pub transform_asset_urls: Option<TransformAssetUrlsConfig>,

    // script
    pub gen_default_as: Option<Cow<'o, str>>,

    // fervid-specific
    pub source_map: Option<bool>,
}

pub struct CompileResult {
    pub code: String,
    pub file_hash: String,
    pub errors: Vec<CompileError>,
    pub styles: Vec<CompileEmittedStyle>,
    pub other_assets: Vec<CompileEmittedAsset>,
    pub source_map: Option<String>,
    pub setup_bindings: Vec<SetupBinding>,
}

pub struct CompileEmittedStyle {
    pub code: String,
    pub is_compiled: bool,
    pub lang: String,
    pub is_scoped: bool,
}

pub struct CompileEmittedAsset {
    pub lo: u32,
    pub hi: u32,
    pub tag_name: String,
    pub content: String,
}

/// A more general-purpose SFC compilation function.
/// Not production-ready yet.
pub fn compile(source: &str, options: CompileOptions) -> Result<CompileResult, CompileError> {
    let mut all_errors = Vec::<CompileError>::new();

    // Options
    let is_prod = options.is_prod.unwrap_or_default();
    let is_custom_element = options.is_custom_element.unwrap_or_default();

    let parsed = parse_with_source_map(
        source,
        FileName::Custom(options.filename.to_string()),
        options.parser_options,
    );

    // For scopes
    // TODO Research if it's better to compute that on the caller site or here
    let file_hash = options
        .id
        .map_or_else(|| compute_scope_id(source), Cow::into_owned);

    let (swc_source_map, parsed) = match parsed {
        Ok(parsed) => parsed,
        Err(failure) => {
            if let Some(stopped_by) = failure.stopped_by {
                return Err(CompileError::SfcParseStopped {
                    diagnostics: failure.diagnostics,
                    stopped_by,
                });
            }

            return Ok(CompileResult {
                code: String::new(),
                file_hash,
                errors: failure
                    .diagnostics
                    .into_iter()
                    .map(CompileError::from)
                    .collect(),
                styles: Vec::new(),
                other_assets: Vec::new(),
                source_map: None,
                setup_bindings: Vec::new(),
            });
        }
    };
    let sfc = parsed.descriptor;
    check_sfc_for_compile(&sfc)?;

    // Get the correct transforms
    // TODO
    let directive_transforms = Default::default();
    let node_transforms = Default::default();

    // Transform
    let mut transform_errors = Vec::new();
    let transform_options = TransformSfcOptions {
        is_prod,
        is_ce: is_custom_element,
        inline_template: options
            .inline_template
            .unwrap_or_else(|| is_prod && sfc.script_setup.is_some()),
        props_destructure: options.props_destructure.unwrap_or_default(),
        scope_id: file_hash.strip_prefix("data-v-").unwrap_or(&file_hash),
        filename: &options.filename,
        transform_asset_urls: options.transform_asset_urls.unwrap_or_default(),
        directive_transforms,
        node_transforms,
    };
    let transform_result = transform_sfc_with_script_comments(
        sfc,
        transform_options,
        parsed
            .script_comments
            .into_iter()
            .map(|block| block.comments)
            .collect(),
        &mut transform_errors,
    );
    all_errors.extend(transform_errors.into_iter().map(From::from));

    // Codegen
    let mut ctx = CodegenContext::with_bindings_helper(transform_result.bindings_helper);

    let template_expr: Option<Expr> = transform_result
        .template_block
        .and_then(|template_block| ctx.generate_sfc_template(&template_block));

    let sfc_module = ctx.generate_module(
        template_expr,
        *transform_result.module,
        transform_result.exported_obj,
        transform_result.setup_fn,
        options.gen_default_as.as_deref(),
    );

    // Convert AST to string
    let (code, source_map) = CodegenContext::stringify_with_source_map(
        &sfc_module,
        swc_source_map,
        options.source_map.unwrap_or(false),
        false,
    );

    let styles = transform_result
        .style_blocks
        .into_iter()
        .filter_map(|style_block| {
            let content = style_block.content.as_inline()?;
            Some(CompileEmittedStyle {
                code: content.value.to_string(),
                is_compiled: should_transform_style_block(&style_block),
                lang: style_block.lang.to_string(),
                is_scoped: style_block.is_scoped,
            })
        })
        .collect();

    let other_assets = transform_result
        .custom_blocks
        .into_iter()
        .map(|block| {
            CompileEmittedAsset {
                lo: 0, // todo
                hi: 0, // todo
                tag_name: block.name.to_string(),
                content: block.content.value.to_string(),
            }
        })
        .collect();

    Ok(CompileResult {
        code,
        file_hash,
        errors: all_errors,
        styles,
        other_assets,
        source_map,
        setup_bindings: ctx.bindings_helper.setup_bindings,
    })
}

/// Naive implementation of the SFC compilation, meaning that:
/// - it handles the standard flow without plugins;
/// - it compiles to `String` instead of SWC module;
/// - it does not report errors.
///
/// This implementation is mostly meant for the WASM and NAPI beta.
/// Later on, it will be replaced with a stable API.
pub fn compile_sync_naive(source: &str, is_prod: bool) -> Result<String, String> {
    // Parse
    let (source_map, parsed) =
        parse_with_source_map(source, FileName::Anon, None).map_err(|failure| {
            failure
                .diagnostics
                .iter()
                .chain(failure.stopped_by.iter())
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        })?;
    let sfc = parsed.descriptor;
    check_sfc_for_compile(&sfc).map_err(|error| error.to_string())?;

    // For scopes
    let file_hash = compute_scope_id(source);

    // Transform
    let mut transform_errors = Vec::new();
    let transform_options = TransformSfcOptions {
        is_prod,
        is_ce: false,
        inline_template: is_prod,
        props_destructure: PropsDestructureConfig::default(),
        scope_id: &file_hash,
        filename: "anonymous.vue",
        transform_asset_urls: TransformAssetUrlsConfig::default(),
        directive_transforms: Default::default(),
        node_transforms: Default::default(),
    };
    let transform_result = transform_sfc_with_script_comments(
        sfc,
        transform_options,
        parsed
            .script_comments
            .into_iter()
            .map(|block| block.comments)
            .collect(),
        &mut transform_errors,
    );

    // Codegen
    let mut ctx = CodegenContext::with_bindings_helper(transform_result.bindings_helper);

    let template_expr: Option<Expr> = transform_result
        .template_block
        .and_then(|template_block| ctx.generate_sfc_template(&template_block));

    let sfc_module = ctx.generate_module(
        template_expr,
        *transform_result.module,
        transform_result.exported_obj,
        transform_result.setup_fn,
        None,
    );

    let (compiled_code, _map) =
        CodegenContext::stringify_with_source_map(&sfc_module, source_map, false, false);

    Ok(compiled_code)
}

/// Temporary check for if parsed SFC is fit for compilation.
/// Currently if a src="./something" usage is detected, an error is produced instead.
// TODO: Emit external asset instead, also for preprocessors
fn check_sfc_for_compile(sfc: &SfcDescriptor) -> Result<(), CompileError> {
    if let Some(error) = sfc
        .template
        .as_ref()
        .and_then(|template| match &template.content {
            SfcTemplateContent::Raw(content) => Some(CompileError::UnsupportedSfcBlock {
                span: content.span,
                message: "Template requires a preprocessor",
            }),
            SfcTemplateContent::External(src) => Some(CompileError::UnsupportedSfcBlock {
                span: src.span,
                message: "External template requires a loader",
            }),
            SfcTemplateContent::Inline(_) => None,
        })
    {
        return Err(error);
    }

    for script in sfc.script_options.iter().chain(&sfc.script_setup) {
        if let SfcScriptContent::External(src) = &script.content {
            return Err(CompileError::UnsupportedSfcBlock {
                span: src.span,
                message: "External script requires a loader",
            });
        }
    }

    for style in &sfc.styles {
        if let SfcStyleContent::External(src) = &style.content {
            return Err(CompileError::UnsupportedSfcBlock {
                span: src.span,
                message: "External style requires a loader",
            });
        }
    }

    Ok(())
}

fn parse_with_source_map(
    source: &str,
    filename: FileName,
    options: Option<&SfcParseOptions>,
) -> Result<(Lrc<SourceMap>, ParsedSfc), SfcParseFailure> {
    // The first file starts at byte position 1, and its end must fit in a BytePos
    if source.len() >= u32::MAX as usize {
        return Err(SfcParseFailure {
            partial: Box::default(),
            diagnostics: Vec::new(),
            stopped_by: Some(ParseError::new(ParseErrorKind::SourceTooLarge, DUMMY_SP)),
        });
    }

    let source_map: Lrc<SourceMap> = Default::default();
    let file = source_map.new_source_file(Lrc::new(filename), source.to_owned());
    let mut options = match options {
        Some(options) => Cow::Borrowed(options),
        None => Cow::Owned(SfcParseOptions::default()),
    };
    if options.source_base != file.start_pos.0 {
        options.to_mut().source_base = file.start_pos.0;
    }

    let (open, close) = &options.interpolation_delimiters;
    if open.is_empty() || close.is_empty() {
        options.to_mut().interpolation_delimiters =
            SfcParseOptions::default().interpolation_delimiters;
    }

    let parsed = parse_sfc_with_options(source, &options)?;
    Ok((source_map, parsed))
}

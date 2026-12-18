#![deny(clippy::all)]

// #[cfg(not(all(target_os = "linux", target_env = "musl", target_arch = "aarch64")))]
// #[global_allocator]
// static ALLOC: mimalloc_rust::GlobalMiMalloc = mimalloc_rust::GlobalMiMalloc;

use std::{borrow::Cow, marker::PhantomData, sync::Arc};

use napi::bindgen_prelude::*;
use napi_derive::napi;

use fervid::{CompileOptions, compile, errors::CompileError};
use structs::{
    BindingTypes, CompileResult, CompilerSettings, FervidCompileOptions, FervidJsCompiler,
    FervidJsCompilerOptions, FervidJsCompilerOutputOptions,
};
use swc_core::common::{BytePos, SourceMap, sync::Lrc};

use crate::structs::SerializedError;

mod structs;

#[napi]
impl FervidJsCompiler {
    #[napi(constructor)]
    pub fn new(options: Option<FervidJsCompilerOptions>) -> Result<Self> {
        Ok(Self {
            settings: Arc::new(CompilerSettings::new(options.unwrap_or_default())?),
        })
    }

    #[napi(getter)]
    pub fn options(&self) -> FervidJsCompilerOptions {
        self.settings.options.clone()
    }

    #[napi(setter)]
    pub fn set_options(&mut self, options: FervidJsCompilerOptions) -> Result<()> {
        self.settings = Arc::new(CompilerSettings::new(options)?);
        Ok(())
    }

    #[napi]
    pub fn compile_sync(
        &self,
        env: Env,
        source: String,
        options: FervidCompileOptions,
    ) -> Result<CompileResult<'_>> {
        let compiled = compile_impl(self, &source, &options)?;
        Ok(convert(
            env,
            compiled,
            &options,
            self.settings.options.output_options.as_ref(),
            &source,
        ))
    }

    #[napi]
    pub fn compile_async(
        &self,
        source: String,
        options: FervidCompileOptions,
        signal: Option<AbortSignal>,
    ) -> AsyncTask<CompileTask<'_>> {
        let task = CompileTask {
            compiler: self.to_owned(),
            input: source,
            options,
            env: PhantomData,
        };
        AsyncTask::with_optional_signal(task, signal)
    }
}

fn compile_impl(
    compiler: &FervidJsCompiler,
    source: &str,
    options: &FervidCompileOptions,
) -> Result<fervid::CompileResult> {
    let settings = &compiler.settings;
    let compile_options = CompileOptions {
        filename: Cow::Borrowed(&options.filename),
        id: options.id.as_deref().map(Cow::Borrowed),
        parser_options: Some(&settings.parser_options),
        is_prod: settings.options.is_production,
        is_custom_element: options.is_custom_element,
        inline_template: options.inline_template,
        props_destructure: settings.props_destructure,
        ssr: settings.options.ssr,
        gen_default_as: options
            .gen_default_as
            .as_ref()
            .map(|v| Cow::Borrowed(v.as_str())),
        source_map: settings.options.source_map,
        transform_asset_urls: Some(settings.transform_asset_urls.clone()),
    };

    compile(source, compile_options).map_err(|e| Error::from_reason(e.to_string()))
}

fn convert<'env>(
    env: Env,
    mut result: fervid::CompileResult,
    options: &FervidCompileOptions,
    output_options: Option<&FervidJsCompilerOutputOptions>,
    source: &str,
) -> CompileResult<'env> {
    // Serialize bindings if requested
    let setup_bindings = if matches!(options.output_setup_bindings, Some(true)) {
        Object::new(&env)
            .map(|mut obj| {
                for binding in result.setup_bindings.drain(..) {
                    let _ = obj.set(
                        binding.sym.as_str(),
                        BindingTypes::from(binding.binding_type),
                    );
                }
                obj
            })
            .ok()
    } else {
        None
    };

    CompileResult {
        code: result.code,
        source_map: result.source_map,
        custom_blocks: result
            .other_assets
            .into_iter()
            .map(|asset| asset.into())
            .collect(),
        errors: convert_errors(result.errors, output_options, source),
        styles: result
            .styles
            .into_iter()
            .map(|style| style.into())
            .collect(),
        setup_bindings,
    }
}

fn convert_errors(
    compile_errors: Vec<CompileError>,
    output_options: Option<&FervidJsCompilerOutputOptions>,
    source: &str,
) -> Vec<SerializedError> {
    let mut errors: Vec<SerializedError> = compile_errors.into_iter().map(Into::into).collect();

    if !errors.is_empty()
        && output_options.is_some_and(|options| options.error_lines_columns == Some(true))
    {
        let cm: Lrc<SourceMap> = Default::default();
        cm.new_source_file(
            Lrc::new(swc_core::common::FileName::Anon),
            source.to_owned(),
        );

        for error in errors.iter_mut() {
            let start = cm.lookup_char_pos(BytePos(error.lo));
            let end = cm.lookup_char_pos(BytePos(error.hi));
            error.start_line_number = start.line as u32;
            error.end_line_number = end.line as u32;
            error.start_column = start.col.0 as u32;
            error.end_column = end.col.0 as u32;
        }
    }

    errors
}

pub struct CompileTask<'env> {
    compiler: FervidJsCompiler,
    input: String,
    options: FervidCompileOptions,
    env: PhantomData<&'env ()>,
}

#[napi]
impl<'env> Task for CompileTask<'env> {
    type JsValue = CompileResult<'env>;
    type Output = fervid::CompileResult;

    fn compute(&mut self) -> napi::Result<Self::Output> {
        compile_impl(&self.compiler, &self.input, &self.options)
    }

    fn resolve(&mut self, env: Env, result: Self::Output) -> napi::Result<Self::JsValue> {
        Ok(convert(
            env,
            result,
            &self.options,
            self.compiler.settings.options.output_options.as_ref(),
            &self.input,
        ))
    }
}

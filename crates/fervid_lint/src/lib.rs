use std::path::PathBuf;

use fervid_parser::{SfcParseOptions, parse_sfc_with_options};
use swc_core::{
    common::{
        FilePathMapping, GLOBALS, Globals, Mark, SourceMap, SyntaxContext, errors::HANDLER,
        sync::Lrc,
    },
    ecma::{
        ast::{EsVersion, Program},
        visit::VisitMutWith,
    },
};
use swc_ecma_lints::{self, rule::Rule, rules::LintParams};
use swc_ecma_transforms_base::resolver;
use swc_error_reporters::handler::{HandlerOpts, try_with_handler};

pub fn lint(input: &str) {
    let cm = Lrc::new(SourceMap::new(FilePathMapping::empty()));
    let file = cm.new_source_file(
        Lrc::new(swc_core::common::FileName::Real(PathBuf::from("input.vue"))),
        input.to_owned(),
    );
    let options = SfcParseOptions {
        source_base: file.start_pos.0,
        ..Default::default()
    };

    let Ok(parsed) = parse_sfc_with_options(input, &options) else {
        println!("No descriptor");
        return;
    };

    let Some(script_setup) = parsed.descriptor.script_setup else {
        println!("No setup");
        return;
    };
    let Ok(module) = script_setup.content.into_inline() else {
        return;
    };

    let handler_opts = HandlerOpts::default();
    let result = GLOBALS.set(&Globals::new(), || {
        try_with_handler(cm.clone(), handler_opts, |handler| {
            HANDLER.set(handler, || {
                let mut program = Program::Module(*module);

                let unresolved_mark = Mark::new();
                let top_level_mark = Mark::new();
                let unresolved_ctxt = SyntaxContext::empty().apply_mark(unresolved_mark);
                let top_level_ctxt = SyntaxContext::empty().apply_mark(top_level_mark);

                program.visit_mut_with(&mut resolver(unresolved_mark, top_level_mark, false));

                let mut rules = swc_ecma_lints::rules::all(LintParams {
                    program: &program,
                    lint_config: &Default::default(),
                    unresolved_ctxt,
                    top_level_ctxt,
                    es_version: EsVersion::latest(),
                    source_map: cm.clone(),
                });

                let module = program.expect_module();
                rules.lint_module(&module);
                Ok(())
            })
        })
    });

    // eprintln!("{}", result.unwrap_err());

    assert!(result.is_ok());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_works() {
        lint(include_str!("../../fervid/benches/fixtures/input.vue"));
    }
}

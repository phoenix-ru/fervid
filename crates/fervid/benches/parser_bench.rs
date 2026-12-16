use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use fervid_parser::parse_sfc;

mod fixtures;
use fixtures::FIXTURES;

fn parser_benchmark(c: &mut Criterion) {
    let static_source = static_template_400();
    let expression_source = expression_template_100();
    let js_source = script_exports_300(false);
    let ts_source = script_exports_300(true);

    let inputs = FIXTURES.into_iter().chain([
        (
            "tiny-static",
            r#"<template><div id="x">hello</div></template>"#,
        ),
        ("static-template-400-rows", static_source.as_str()),
        ("expressions-100-rows", expression_source.as_str()),
        ("script-js-300-exports", js_source.as_str()),
        ("script-ts-300-exports", ts_source.as_str()),
    ]);

    for (name, source) in inputs {
        parse_sfc(source).unwrap_or_else(|error| panic!("{name} must parse: {error:?}"));

        c.bench_with_input(
            BenchmarkId::new("parser: parse", name),
            &source,
            |b, &component| b.iter(|| black_box(parse_sfc(black_box(component)))),
        );
    }
}

fn static_template_400() -> String {
    let mut corpus = String::from("<template>\n");
    for row in 0..400 {
        corpus.push_str(&format!(
            "  <div class=\"row-{row}\" data-id=\"{row}\"><span>item {row}</span></div>\n"
        ));
    }
    corpus.push_str("</template>\n");
    corpus
}

fn expression_template_100() -> String {
    let mut corpus = String::from("<template>\n");
    for row in 0..100 {
        corpus.push_str(&format!(
            "  <button :class=\"rowClass({row})\" :title=\"label\" @click=\"select({row})\">{{{{ label + {row} }}}}</button>\n"
        ));
    }
    corpus.push_str("</template>\n");
    corpus
}

fn script_exports_300(is_typescript: bool) -> String {
    let (lang, annotation) = if is_typescript {
        (r#" lang="ts""#, ": number")
    } else {
        ("", "")
    };
    let mut corpus = format!("<template><div>hello</div></template>\n<script{lang}>\n");
    for entry in 0..300 {
        corpus.push_str(&format!(
            "export const entry{entry}{annotation} = Math.max({entry}, 1);\n"
        ));
    }
    corpus.push_str("</script>\n<style>.x { color: red }</style>\n");
    corpus
}

criterion_group!(benches, parser_benchmark);
criterion_main!(benches);

use fervid_core::{AttributeOrBinding, ElementNode, StartingTag, VOnDirective};
use swc_core::{common::DUMMY_SP, ecma::ast::ArrowFunctionBody};

use crate::test_utils::{js, regular_attribute, v_bind_attribute, v_on_attribute};

#[test]
fn it_generates_class_regular() {
    test_out(
        vec![regular_attribute("class", "both regular and bound")],
        r#"{class:"both regular and bound"}"#,
    );
}

#[test]
fn it_generates_class_bound() {
    test_out(
        vec![v_bind_attribute("class", "[item2, index]")],
        r#"{class:_normalizeClass([item2,index])}"#,
    );
}

#[test]
fn it_generates_both_classes() {
    test_out(
        vec![
            regular_attribute("class", "both regular and bound"),
            v_bind_attribute("class", "[item2, index]"),
        ],
        r#"{class:_normalizeClass(["both regular and bound",[item2,index]])}"#,
    );
}

#[test]
fn it_generates_style_regular() {
    test_out(
        vec![regular_attribute(
            "style",
            "margin: 0px; background-color: magenta",
        )],
        // TODO: Optimize the static string
        // r#"{style:{margin:"0px","background-color":"magenta"}}"#,
        r#"{style:"margin: 0px; background-color: magenta"}"#,
    );
}

#[test]
fn it_generates_style_bound() {
    // `:style="{ backgroundColor: v ? 'yellow' : undefined }"`
    test_out(
        vec![v_bind_attribute(
            "style",
            "{ backgroundColor: v ? 'yellow' : undefined }",
        )],
        r#"{style:_normalizeStyle({backgroundColor:v?"yellow":undefined})}"#,
    );
}

#[test]
fn it_generates_both_styles() {
    test_out(
        vec![
            regular_attribute("style", "margin: 0px; background-color: magenta"),
            v_bind_attribute("style", "{ backgroundColor: v ? 'yellow' : undefined }"),
        ],
        // TODO: Optimize the static string and split it into an object
        // r#"{style:_normalizeStyle([{margin:"0px","background-color":"magenta"},{backgroundColor:v?"yellow":undefined}])}"#,
        r#"{style:_normalizeStyle(["margin: 0px; background-color: magenta",{backgroundColor:v?"yellow":undefined}])}"#,
    );
}

#[test]
fn it_generates_v_bind() {
    // :disabled="true"
    test_out(
        vec![v_bind_attribute("disabled", "true")],
        "{disabled:true}",
    );

    // :multi-word-binding="true"
    test_out(
        vec![v_bind_attribute("multi-word-binding", "true")],
        r#"{"multi-word-binding":true}"#,
    );

    // :disabled="some && expression || maybe !== not"
    test_out(
        vec![v_bind_attribute(
            "disabled",
            "some && expression || maybe !== not",
        )],
        "{disabled:some&&expression||maybe!==not}",
    );
}

#[test]
fn it_generates_v_on() {
    // @click
    test_out(
        vec![AttributeOrBinding::VOn(VOnDirective {
            spans: None,
            event: Some("click".into()),
            handler: None,
            modifiers: vec![],
            span: DUMMY_SP,
        })],
        r"{onClick:()=>{}}",
    );

    // @multi-word-event (gets transformed to `onMultiWordEvent`)
    test_out(
        vec![AttributeOrBinding::VOn(VOnDirective {
            spans: None,
            event: Some("multi-word-event".into()),
            handler: None,
            modifiers: vec![],
            span: DUMMY_SP,
        })],
        r"{onMultiWordEvent:()=>{}}",
    );

    // @click="handleClick"
    test_out(
        vec![v_on_attribute("click", "handleClick")],
        r"{onClick:_ctx.handleClick}",
    );

    // TODO
    // This should have been transformed previously
    // @click="console.log('hello')"
    // test_out(
    //     vec![AttributeOrBinding::VOn(VOnDirective {
    //         event: Some("click".into()),
    //         handler: Some(ArrowFunctionBody::Expr(js("() => console.log('hello')"))),
    //         modifiers: vec![],
    //         span: DUMMY_SP
    //     })],
    //     r"{onClick:()=>console.log('hello')}"
    // );

    // @click="() => console.log('hello')"
    test_out(
        vec![v_on_attribute("click", "() => console.log('hello')")],
        r#"{onClick:()=>console.log("hello")}"#,
    );

    // @click="$event => handleClick($event, foo, bar)"
    test_out(
        vec![v_on_attribute(
            "click",
            "$event => handleClick($event, foo, bar)",
        )],
        r"{onClick:$event=>_ctx.handleClick($event,_ctx.foo,_ctx.bar)}",
    );

    // @click.stop.prevent.self
    test_out(
        vec![AttributeOrBinding::VOn(VOnDirective {
            spans: None,
            event: Some("click".into()),
            handler: None,
            modifiers: vec!["stop".into(), "prevent".into(), "self".into()],
            span: DUMMY_SP,
        })],
        r#"{onClick:_withModifiers(()=>{},["stop","prevent","self"])}"#,
    );

    // @click.stop="$event => handleClick($event, foo, bar)"
    test_out(
        vec![AttributeOrBinding::VOn(VOnDirective {
            spans: None,
            event: Some("click".into()),
            handler: Some(ArrowFunctionBody::Expr(js(
                "$event => handleClick($event, foo, bar)",
            ))),
            modifiers: vec!["stop".into()],
            span: DUMMY_SP,
        })],
        r#"{onClick:_withModifiers($event=>_ctx.handleClick($event,_ctx.foo,_ctx.bar),["stop"])}"#,
    );
}

fn test_out(input: Vec<AttributeOrBinding>, expected: &str) {
    let out = crate::test_utils::generate_prepared_props(ElementNode::new(StartingTag {
        tag_name: "div".into(),
        attributes: input,
        directives: None,
    }));
    assert_eq!(crate::test_utils::to_str(out), expected)
}

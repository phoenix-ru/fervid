use fervid_core::{VNodeCall, fervid_atom, wtf8_atom_to_atom};
use swc_core::{
    atoms::Atom,
    common::DUMMY_SP,
    ecma::ast::{
        Expr, GetterProp, IdentName, KeyValueProp, Lit, ObjectLit, Prop, PropName, PropOrSpread,
        Str,
    },
};

use crate::TransformSfcContext;

pub fn convert_to_block(_ctx: &mut TransformSfcContext, vnode_call: &mut VNodeCall) {
    // if !vnode_call.is_block {
    vnode_call.is_block = true;
    // }
    // TODO Helper removal is not supported
    // TODO Helper is not being added here (should it?)
}

/// vuejs-core `selfName` for self-referencing components.
/// The filename without query and extension, camelized and capitalized
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/compiler-core/src/transform.ts#L155-L159
pub(crate) fn infer_self_name(filename: &str) -> Option<String> {
    // `filename.replace(/\?.*$/, '')`
    // The query is not part of the component name
    let path = filename.split('?').next()?;

    // Handles paths like `/foo/bar/filename.ext`
    let file_name = path.rsplit(['/', '\\']).next()?;

    // `/([^/\\]+)\.\w+$/`.
    // The extension must be a non-empty word sequence
    let (base_name, extension) = file_name.rsplit_once('.')?;
    if base_name.is_empty()
        || extension.is_empty()
        || !extension
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }

    let mut self_name = String::with_capacity(base_name.len());
    capitalize_camelize(base_name, &mut self_name);
    Some(self_name)
}

/// vuejs-core `capitalize(camelize(x))` helper.
///
/// `camelize` (`/-\w/g`, ASCII `\w`) consumes each `-` followed by an ASCII word char and uppercases that char.
/// A `-` before any other char (e.g. `--`, a trailing `-`, or non-ASCII) is preserved as-is.
/// The first remaining char is uppercased.
/// https://github.com/vuejs/core/blob/7de9e41b61b2d890fd4be408068da75cbeb05709/packages/shared/src/general.ts#L112-L136
pub(crate) fn capitalize_camelize(raw: &str, out: &mut String) {
    let mut chars = raw.chars().peekable();

    // The first emitted char also takes the `capitalize` step
    let mut first = true;

    while let Some(ch) = chars.next() {
        // `camelize` only matches ASCII `\w` after `-`; JS regex never case-folds or
        // treats non-ASCII letters as word chars
        if ch == '-'
            && let Some(next) = chars.peek().copied()
            && (next.is_ascii_alphanumeric() || next == '_')
        {
            chars.next();
            out.push(next.to_ascii_uppercase());
            first = false;
            continue;
        }

        if first {
            // We try to match the JS version of `capitalize` which works differently from Rust.
            // vuejs-core capitalizes only the first UTF-16 code unit due to
            // `str.charAt(0).toUpperCase() + str.slice(1)`
            // Astral characters span two units, so Vue leaves them unchanged.
            // BMP still uppercase, including expansions such as ß -> SS.
            if ch.len_utf8() == 4 {
                out.push(ch);
            } else {
                for ch_component in ch.to_uppercase() {
                    out.push(ch_component);
                }
            }
            first = false;
        } else {
            out.push(ch);
        }
    }
}

pub fn infer_name(exported_obj: &mut ObjectLit, filename: &str) {
    // Look for a user-defined `name`
    let is_defined = exported_obj.props.iter().any(|prop| {
        let PropOrSpread::Prop(prop) = prop else {
            return false;
        };

        match prop.as_ref() {
            Prop::Shorthand(s) if is_valid_name_sym(&s.sym) => true,
            Prop::KeyValue(KeyValueProp { key, .. }) | Prop::Getter(GetterProp { key, .. }) => {
                match key {
                    PropName::Ident(id) if is_valid_name_sym(&id.sym) => true,
                    PropName::Str(s) if is_valid_name_sym(&wtf8_atom_to_atom(&s.value)) => true,
                    _ => false,
                }
            }
            _ => false,
        }
    });

    if is_defined {
        return;
    }

    // Remove `.vue` from the end of the filename
    let name_without_ext = filename.strip_suffix(".vue").unwrap_or(filename);

    // Add `__name` to the exported object
    exported_obj
        .props
        .push(PropOrSpread::Prop(Box::new(Prop::KeyValue(KeyValueProp {
            key: PropName::Ident(IdentName {
                span: DUMMY_SP,
                sym: fervid_atom!("__name"),
            }),
            value: Box::new(Expr::Lit(Lit::Str(Str {
                span: DUMMY_SP,
                value: name_without_ext.into(),
                raw: None,
            }))),
        }))))
}

#[inline]
fn is_valid_name_sym(sym: &Atom) -> bool {
    sym == "name" || sym == "__name"
}

pub fn unwrap_ts_node_expr(expr: &Expr) -> &Expr {
    match expr {
        Expr::TsConstAssertion(ts_const_assertion) => unwrap_ts_node_expr(&ts_const_assertion.expr),
        Expr::TsNonNull(ts_non_null_expr) => unwrap_ts_node_expr(&ts_non_null_expr.expr),
        Expr::TsAs(ts_as_expr) => unwrap_ts_node_expr(&ts_as_expr.expr),
        Expr::TsInstantiation(ts_instantiation) => unwrap_ts_node_expr(&ts_instantiation.expr),
        Expr::TsSatisfies(ts_satisfies_expr) => unwrap_ts_node_expr(&ts_satisfies_expr.expr),
        _ => expr,
    }
}

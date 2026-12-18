mod all_html_tags;
mod ast;
mod bindings;
pub mod error;
mod sfc;
mod structs;
mod template;
mod utils;
mod vue_builtins;
mod vue_imports;

pub use all_html_tags::is_native_tag;
pub use ast::*;
pub use bindings::*;
pub use sfc::*;
pub use structs::*;
pub use template::is_from_default_slot;
pub use utils::*;
pub use vue_builtins::VUE_BUILTINS;
pub use vue_imports::{VueImports, VueImportsSet};

#[doc(hidden)]
pub use swc_core::atoms::{Wtf8Atom as __Wtf8Atom, atom as __swc_atom};

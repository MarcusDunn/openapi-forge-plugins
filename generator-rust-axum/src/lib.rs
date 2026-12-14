//! `generator-rust-axum` — emits an axum server module tree for an
//! OpenAPI spec.
//!
//! The generated tree gives the service author one trait, `Api`, with
//! one `async` method per operation. Each method takes a typed request
//! (path, query and header parameters plus the body) and returns a typed
//! response enum with one variant per declared status. A generated
//! `router` turns any `Api` implementation into an `axum::Router`, so a
//! missing operation, a renamed field or a response the spec doesn't
//! declare fails to compile instead of drifting from the spec.

#![forbid(unsafe_code)]

mod emit;
mod operation;

use forge_plugin_sdk::convert::generator as conv;
use forge_plugin_sdk::generator::exports::forge::plugin::generator_api::{
    GenerationOutput as WitGenerationOutput, Guest,
};
use forge_plugin_sdk::generator::forge::plugin::stage::StageError;
use forge_plugin_sdk::generator::forge::plugin::types::{Ir as WitIr, PluginInfo as WitPluginInfo};
use forge_plugin_sdk::ir;

struct RustAxum;

impl Guest for RustAxum {
    fn info() -> WitPluginInfo {
        conv::plugin_info_to_wit(ir::PluginInfo {
            name: "generator-rust-axum".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    fn config_schema() -> String {
        include_str!("../schema.json").into()
    }

    fn generate(spec: WitIr, _config: String) -> Result<WitGenerationOutput, StageError> {
        let canonical = conv::ir_from_wit(spec);
        match emit::all(&canonical) {
            emit::Outcome::Generated(out) => Ok(conv::generation_output_to_wit(out)),
            emit::Outcome::Rejected(diagnostics) => Err(conv::rejected(
                "generator-rust-axum: one or more operations or types can't be served from Rust",
                diagnostics,
            )),
        }
    }
}

forge_plugin_sdk::generator::export!(RustAxum with_types_in forge_plugin_sdk::generator);

//! `generator-rust-mcp` — emits a Model Context Protocol server crate
//! for the operations of an OpenAPI spec marked `x-mcp: read` or
//! `x-mcp: write`.
//!
//! Each marked operation becomes one MCP tool. A tool call decodes the
//! arguments into the operation's generated client request (from
//! [`codegen_rust_tower`]), exchanges the caller's token for one meant
//! for the API (RFC 8693), and sends the request on the caller's behalf.
//! The server keeps no standing token of its own. Write tools run the
//! operation as a dry run unless the caller passes `confirm: true`.

#![forbid(unsafe_code)]

mod config;
mod emit;
mod tools;

use forge_plugin_sdk::convert::generator as conv;
use forge_plugin_sdk::generator::exports::forge::plugin::generator_api::{
    GenerationOutput as WitGenerationOutput, Guest,
};
use forge_plugin_sdk::generator::forge::plugin::stage::StageError;
use forge_plugin_sdk::generator::forge::plugin::types::{Ir as WitIr, PluginInfo as WitPluginInfo};
use forge_plugin_sdk::ir;

pub use config::Config;

struct RustMcp;

impl Guest for RustMcp {
    fn info() -> WitPluginInfo {
        conv::plugin_info_to_wit(ir::PluginInfo {
            name: "generator-rust-mcp".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        })
    }

    fn config_schema() -> String {
        include_str!("../schema.json").into()
    }

    fn generate(spec: WitIr, config: String) -> Result<WitGenerationOutput, StageError> {
        let cfg: Config = if config.trim().is_empty() {
            Config::default()
        } else {
            forge_plugin_sdk::serde_json::from_str(&config)
                .map_err(|e| conv::config_invalid(e.to_string()))?
        };
        let canonical = conv::ir_from_wit(spec);
        match emit::all(&canonical, &cfg) {
            emit::Outcome::Generated(out) => Ok(conv::generation_output_to_wit(out)),
            emit::Outcome::Rejected(diagnostics) => Err(conv::rejected(
                "generator-rust-mcp: one or more tools can't be generated",
                diagnostics,
            )),
        }
    }
}

forge_plugin_sdk::generator::export!(RustMcp with_types_in forge_plugin_sdk::generator);

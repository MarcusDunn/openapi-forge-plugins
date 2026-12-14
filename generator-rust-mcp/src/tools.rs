//! Pick the operations marked `x-mcp` and render `src/tools.rs` for the
//! generated crate: the tool definitions MCP clients list, and one
//! argument decoder per tool that builds the generated client request.

use forge_plugin_sdk::diag;
use forge_plugin_sdk::ir;
use forge_plugin_sdk::serde_json::{self, json, Map, Value};
use forge_plugin_sdk::values_ext;
use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use codegen_json_schema::Renderer;
use codegen_rust_serde::types::{self, type_ref_to_rust};
use codegen_rust_serde::{diagnostics, naming};
use codegen_rust_tower::is_json_media_type;

/// The extension that marks an operation as a tool.
pub const EXTENSION: &str = "x-mcp";

/// The query parameter a write operation must accept. The tool sets it
/// from `confirm`, so a call that doesn't confirm changes nothing.
pub const DRY_RUN_PARAM: &str = "dry_run";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

pub struct Tool<'a> {
    pub op: &'a ir::Operation,
    pub access: Access,
}

impl Tool<'_> {
    pub fn name(&self) -> String {
        naming::snake_case(&self.op.id)
    }
}

/// The operations marked `x-mcp: read` or `x-mcp: write`, in spec
/// order. A mark with any other value is fatal, so a typo can't
/// silently drop a tool (or expose a write as a read).
pub fn select(spec: &ir::Ir) -> Vec<Tool<'_>> {
    let mut out = Vec::new();
    for op in &spec.operations {
        let Some((_, value)) = op.extensions.iter().find(|(k, _)| k == EXTENSION) else {
            continue;
        };
        let access = match values_ext::resolve_to_serde(&spec.values, *value) {
            Value::String(s) if s == "read" => Access::Read,
            Value::String(s) if s == "write" => Access::Write,
            other => {
                diagnostics::report_fatal(diag::error(
                    "rust-mcp/invalid-mark",
                    format!(
                        "operation `{}` has `{EXTENSION}: {other}`; use `read` or `write`",
                        op_label(op)
                    ),
                ));
                continue;
            }
        };
        if access == Access::Write {
            check_dry_run(spec, op);
        }
        if !op.cookie_params.is_empty() || !op.querystring_params.is_empty() {
            diagnostics::report_fatal(diag::error(
                "rust-mcp/unsupported-parameter",
                format!(
                    "operation `{}` takes cookie or querystring parameters, which tools can't send",
                    op_label(op)
                ),
            ));
        }
        out.push(Tool { op, access });
    }
    if out.is_empty() {
        diagnostics::report(diag::warning(
            "rust-mcp/no-tools",
            format!("no operation is marked `{EXTENSION}: read` or `{EXTENSION}: write`; the server will list no tools"),
        ));
    }
    out
}

fn op_label(op: &ir::Operation) -> &str {
    op.original_id.as_deref().unwrap_or(&op.id)
}

/// A write tool must reach the API as a dry run unless confirmed, so the
/// operation has to take a boolean `dry_run` query parameter.
fn check_dry_run(spec: &ir::Ir, op: &ir::Operation) {
    let Some(p) = op.query_params.iter().find(|p| p.name == DRY_RUN_PARAM) else {
        diagnostics::report_fatal(diag::error(
            "rust-mcp/write-without-dry-run",
            format!(
                "operation `{}` is marked `{EXTENSION}: write` but has no `{DRY_RUN_PARAM}` query \
                 parameter; write tools run as a dry run unless the caller confirms, so the API \
                 must accept one",
                op_label(op)
            ),
        ));
        return;
    };
    let is_bool = spec.types.iter().any(|t| {
        t.id == p.r#type
            && matches!(
                &t.definition,
                ir::TypeDef::Primitive(prim) if prim.kind == ir::PrimitiveKind::Bool
            )
    });
    if !is_bool {
        diagnostics::report_fatal(diag::error(
            "rust-mcp/write-without-dry-run",
            format!(
                "operation `{}` has a `{DRY_RUN_PARAM}` query parameter that isn't a boolean",
                op_label(op)
            ),
        ));
    }
}

/// The tool definitions as MCP's `tools/list` returns them.
pub fn definitions(spec: &ir::Ir, tools: &[Tool<'_>]) -> Value {
    Value::Array(tools.iter().map(|t| definition(spec, t)).collect())
}

fn definition(spec: &ir::Ir, tool: &Tool<'_>) -> Value {
    let op = tool.op;
    let mut renderer = Renderer::new(&spec.types, &spec.values);
    let mut properties = Map::new();
    let mut required = Vec::new();

    let params = op
        .path_params
        .iter()
        .map(|p| (p, true))
        .chain(op.query_params.iter().map(|p| (p, p.required)))
        .chain(op.header_params.iter().map(|p| (p, p.required)));
    for (p, is_required) in params {
        if tool.access == Access::Write && p.name == DRY_RUN_PARAM {
            continue;
        }
        let field = naming::snake_case(&p.name);
        let mut schema = renderer.render_ref(&p.r#type);
        describe(&mut schema, p.description.as_deref());
        properties.insert(field.clone(), schema);
        if is_required {
            required.push(Value::String(field));
        }
    }
    if let Some(body) = &op.request_body {
        if let Some(content) = body
            .content
            .iter()
            .find(|c| is_json_media_type(&c.media_type))
        {
            let mut schema = renderer.render_ref(&content.r#type);
            describe(
                &mut schema,
                body.description.as_deref().or(Some("The request body.")),
            );
            properties.insert("body".into(), schema);
            if body.required {
                required.push(Value::String("body".into()));
            }
        }
    }
    if tool.access == Access::Write {
        properties.insert(
            "confirm".into(),
            json!({
                "type": "boolean",
                "default": false,
                "description": "Apply the change. Without it the call is a dry run: the API reports what would change and changes nothing."
            }),
        );
    }

    let mut input = Map::new();
    input.insert("type".into(), Value::String("object".into()));
    input.insert("properties".into(), Value::Object(properties));
    if !required.is_empty() {
        input.insert("required".into(), Value::Array(required));
    }
    input.insert("additionalProperties".into(), Value::Bool(false));
    let defs = renderer.into_defs();
    if !defs.is_empty() {
        input.insert("$defs".into(), Value::Object(defs.into_iter().collect()));
    }

    let mut description = op
        .description
        .clone()
        .or_else(|| op.summary.clone())
        .unwrap_or_default();
    if tool.access == Access::Write {
        if !description.is_empty() {
            description.push_str("\n\n");
        }
        description.push_str(
            "Runs as a dry run unless `confirm` is true. Show the dry-run result to the user and get their go-ahead before confirming.",
        );
    }

    let mut def = Map::new();
    def.insert("name".into(), Value::String(tool.name()));
    if let Some(summary) = &op.summary {
        def.insert("title".into(), Value::String(summary.clone()));
    }
    if !description.is_empty() {
        def.insert("description".into(), Value::String(description));
    }
    def.insert("inputSchema".into(), Value::Object(input));
    let mut annotations = Map::new();
    annotations.insert(
        "readOnlyHint".into(),
        Value::Bool(tool.access == Access::Read),
    );
    if tool.access == Access::Write {
        annotations.insert(
            "destructiveHint".into(),
            Value::Bool(matches!(op.method, ir::HttpMethod::Delete)),
        );
        annotations.insert(
            "idempotentHint".into(),
            Value::Bool(matches!(
                op.method,
                ir::HttpMethod::Put | ir::HttpMethod::Delete
            )),
        );
    }
    annotations.insert("openWorldHint".into(), Value::Bool(false));
    def.insert("annotations".into(), Value::Object(annotations));
    Value::Object(def)
}

/// Put a parameter's description on its schema. A `$ref` keeps sibling
/// keywords in 2020-12, so this works for promoted types too.
fn describe(schema: &mut Value, description: Option<&str>) {
    if let (Value::Object(m), Some(d)) = (schema, description) {
        m.insert("description".into(), Value::String(d.to_string()));
    }
}

fn models_path() -> TokenStream {
    quote! { crate::gen::models }
}

/// Render `src/tools.rs`.
pub fn render(
    spec: &ir::Ir,
    tools: &[Tool<'_>],
    server_name: &str,
    env_prefix: &str,
    default_issuer: Option<&str>,
    default_api_url: Option<&str>,
) -> TokenStream {
    let definitions = raw_string(
        &serde_json::to_string_pretty(&definitions(spec, tools)).unwrap_or_else(|_| "[]".into()),
    );
    let title = spec.info.title.as_str();
    let version = spec.info.version.as_str();
    let instructions = spec
        .info
        .description
        .clone()
        .or_else(|| spec.info.summary.clone());
    let instructions = match instructions {
        Some(s) => quote! { Some(#s) },
        None => quote! { None },
    };
    let default_issuer = match default_issuer {
        Some(s) => quote! { Some(#s) },
        None => quote! { None },
    };
    let default_api_url = match default_api_url {
        Some(s) => quote! { Some(#s) },
        None => quote! { None },
    };

    let mut arms = TokenStream::new();
    let mut access_arms = TokenStream::new();
    let mut items = TokenStream::new();
    for tool in tools {
        let name = tool.name();
        let func = types::ident(&name);
        arms.extend(quote! { #name => #func(arguments), });
        let access = match tool.access {
            Access::Read => quote! { Access::Read },
            Access::Write => quote! { Access::Write },
        };
        access_arms.extend(quote! { #name => Some(#access), });
        items.extend(render_tool(spec, tool, &func));
    }

    quote! {
        #![allow(clippy::all, clippy::pedantic, clippy::nursery, unused_imports, dead_code, deprecated)]

        //! The tools this server offers: one per operation marked `x-mcp`.

        use serde::Deserialize;
        use crate::gen::runtime::Operation as _;

        /// Server name reported to MCP clients.
        pub const SERVER_NAME: &str = #server_name;
        /// Human-readable server title (the spec's `info.title`).
        pub const SERVER_TITLE: &str = #title;
        /// The spec's `info.version`.
        pub const SERVER_VERSION: &str = #version;
        /// Guidance for clients, from the spec's `info.description`.
        pub const INSTRUCTIONS: Option<&str> = #instructions;
        /// Prefix of the environment variables `Config::from_env` reads.
        pub const ENV_PREFIX: &str = #env_prefix;
        /// Issuer from the spec's `openIdConnect` security scheme, if any.
        pub const DEFAULT_ISSUER: Option<&str> = #default_issuer;
        /// The spec's first server URL, if any.
        pub const DEFAULT_API_URL: Option<&str> = #default_api_url;

        const DEFINITIONS: &str = #definitions;

        /// The tool definitions, as `tools/list` returns them.
        pub fn definitions() -> &'static serde_json::Value {
            static PARSED: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
            PARSED.get_or_init(|| serde_json::from_str(DEFINITIONS).expect("generated tool definitions are JSON"))
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Access {
            Read,
            Write,
        }

        /// Whether a tool only reads or may change something.
        pub fn access(name: &str) -> Option<Access> {
            match name {
                #access_arms
                _ => None,
            }
        }

        /// A request ready to send to the API.
        #[derive(Debug)]
        pub struct Built {
            pub request: http::Request<http_body_util::Full<bytes::Bytes>>,
            /// True when a write tool was called without `confirm`.
            pub dry_run: bool,
        }

        #[derive(Debug, thiserror::Error)]
        pub enum BuildError {
            #[error("no tool by that name")]
            UnknownTool,
            #[error("{0}")]
            Arguments(String),
        }

        /// Decode a tool call's arguments into the API request it makes.
        pub fn build(name: &str, arguments: serde_json::Value) -> Result<Built, BuildError> {
            match name {
                #arms
                _ => Err(BuildError::UnknownTool),
            }
        }

        fn decode<T: serde::de::DeserializeOwned>(arguments: serde_json::Value) -> Result<T, BuildError> {
            let arguments = if arguments.is_null() {
                serde_json::Value::Object(serde_json::Map::new())
            } else {
                arguments
            };
            serde_json::from_value(arguments).map_err(|e| BuildError::Arguments(e.to_string()))
        }

        #items
    }
}

fn render_tool(spec: &ir::Ir, tool: &Tool<'_>, func: &proc_macro2::Ident) -> TokenStream {
    let op = tool.op;
    let args_name = format_ident!("{}Args", naming::pascal_case(&op.id));
    let op_struct = format_ident!("{}", naming::pascal_case(&op.id));
    let mut fields = TokenStream::new();
    let mut inits = TokenStream::new();
    let is_write = tool.access == Access::Write;

    for p in &op.path_params {
        let field = types::ident(&naming::snake_case(&p.name));
        let ty = type_ref_to_rust(spec, &p.r#type, &models_path());
        fields.extend(quote! { #field: #ty, });
        inits.extend(quote! { #field: args.#field, });
    }
    for p in op.query_params.iter().chain(&op.header_params) {
        let field = types::ident(&naming::snake_case(&p.name));
        if is_write && p.name == DRY_RUN_PARAM {
            let value = if p.required {
                quote! { !args.confirm }
            } else {
                quote! { Some(!args.confirm) }
            };
            inits.extend(quote! { #field: #value, });
            continue;
        }
        let ty = type_ref_to_rust(spec, &p.r#type, &models_path());
        if p.required {
            fields.extend(quote! { #field: #ty, });
        } else {
            fields.extend(quote! {
                #[serde(default)]
                #field: Option<#ty>,
            });
        }
        inits.extend(quote! { #field: args.#field, });
    }
    if let Some(body) = &op.request_body {
        if let Some(content) = body
            .content
            .iter()
            .find(|c| is_json_media_type(&c.media_type))
        {
            let ty = type_ref_to_rust(spec, &content.r#type, &models_path());
            if body.required {
                fields.extend(quote! { body: #ty, });
            } else {
                fields.extend(quote! {
                    #[serde(default)]
                    body: Option<#ty>,
                });
            }
            inits.extend(quote! { body: args.body, });
        } else {
            diagnostics::report_fatal(diag::error(
                "rust-mcp/request-body-non-json",
                format!(
                    "operation `{}` is a tool but its request body isn't JSON; tools only send JSON bodies",
                    op_label(op)
                ),
            ));
        }
    }
    if is_write {
        fields.extend(quote! {
            #[serde(default)]
            confirm: bool,
        });
    }
    let dry_run = if is_write {
        quote! { !args.confirm }
    } else {
        quote! { false }
    };
    let doc = format!(
        "`{}`: `{} {}`",
        tool.name(),
        method_str(&op.method),
        op.path_template
    );
    quote! {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct #args_name {
            #fields
        }

        #[doc = #doc]
        fn #func(arguments: serde_json::Value) -> Result<Built, BuildError> {
            let args: #args_name = decode(arguments)?;
            let dry_run = #dry_run;
            let op = crate::gen::operations::#op_struct { #inits };
            let request = op
                .into_http_request()
                .map_err(|e| BuildError::Arguments(e.to_string()))?;
            Ok(Built { request, dry_run })
        }
    }
}

/// A raw string literal holding `s`, so the JSON reads as JSON in the
/// generated file. Falls back to an escaped literal if no `#` count fits.
fn raw_string(s: &str) -> TokenStream {
    for hashes in 1..8 {
        let fence = "#".repeat(hashes);
        if !s.contains(&format!("\"{fence}")) {
            if let Ok(tokens) = format!("r{fence}\"{s}\"{fence}").parse() {
                return tokens;
            }
        }
    }
    quote! { #s }
}

fn method_str(m: &ir::HttpMethod) -> &str {
    match m {
        ir::HttpMethod::Get => "GET",
        ir::HttpMethod::Put => "PUT",
        ir::HttpMethod::Post => "POST",
        ir::HttpMethod::Delete => "DELETE",
        ir::HttpMethod::Options => "OPTIONS",
        ir::HttpMethod::Head => "HEAD",
        ir::HttpMethod::Patch => "PATCH",
        ir::HttpMethod::Trace => "TRACE",
        ir::HttpMethod::Other(s) => s,
    }
}

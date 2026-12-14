//! Per-operation rendering for `operations/<snake>.rs`.
//!
//! Each operation module holds:
//!  - `<Op>Request`: path, query and header parameters plus the body,
//!    typed from the spec, with a `from_parts` decoder;
//!  - `<Op>Response`: one variant per declared response, with an
//!    `IntoResponse` impl that sets the status and the media type the
//!    spec declares.

use forge_plugin_sdk::diag;
use forge_plugin_sdk::ir;
use proc_macro2::{Ident, Literal, TokenStream};
use quote::{format_ident, quote};

use codegen_rust_serde::diagnostics;
use codegen_rust_serde::http::{is_json_media_type, status_variant};
use codegen_rust_serde::models::doc_attrs;
use codegen_rust_serde::naming;
use codegen_rust_serde::types::{self, type_ref_to_rust, ModelsPath};

fn models_path() -> ModelsPath {
    quote! { super::super::models }
}

pub fn request_name(op: &ir::Operation) -> Ident {
    format_ident!("{}Request", naming::pascal_case(&op.id))
}

pub fn response_name(op: &ir::Operation) -> Ident {
    format_ident!("{}Response", naming::pascal_case(&op.id))
}

pub fn render(spec: &ir::Ir, op: &ir::Operation) -> TokenStream {
    reject_unsupported_params(op);
    let request = render_request(spec, op);
    let response = render_response(spec, op);
    let info = render_operation_info(op);
    quote! {
        #![allow(non_snake_case, non_camel_case_types, clippy::all, clippy::pedantic, clippy::nursery, unused_imports, unused_variables, dead_code)]

        use std::collections::HashMap;

        use super::super::runtime;

        #info
        #request
        #response
    }
}

fn reject_unsupported_params(op: &ir::Operation) {
    for (kind, params) in [
        ("cookie", &op.cookie_params),
        ("querystring", &op.querystring_params),
    ] {
        for p in params {
            diagnostics::report_fatal(diag::error(
                "rust-axum/unsupported-parameter",
                format!(
                    "operation `{}` declares {kind} parameter `{}`; this generator decodes \
                     path, query and header parameters only",
                    op.id, p.name
                ),
            ));
        }
    }
}

fn render_operation_info(op: &ir::Operation) -> TokenStream {
    let id = op.original_id.as_deref().unwrap_or(&op.id);
    let method = op.method.as_str();
    let path = &op.path_template;
    let reqs = op.security.iter().map(|r| {
        let scheme = &r.scheme_id;
        let scopes = &r.scopes;
        quote! { runtime::Requirement { scheme: #scheme, scopes: &[#(#scopes),*] } }
    });
    quote! {
        /// What the spec says about this operation. The router puts it in
        /// the request's extensions; read it with `runtime::Operation::of`.
        pub const OPERATION: runtime::Operation = runtime::Operation {
            id: #id,
            method: #method,
            path: #path,
            security: &[#(#reqs),*],
        };
    }
}

/// How the request body is decoded.
enum BodyKind {
    /// JSON-family media type: decoded into the spec's type.
    Json(TokenStream),
    /// Any other single media type (`application/octet-stream`, `text/csv`,
    /// …): handed to the `Api` method as raw bytes.
    Bytes,
}

fn body_kind(spec: &ir::Ir, op: &ir::Operation, body: &ir::Body) -> Option<BodyKind> {
    if let Some(json) = body
        .content
        .iter()
        .find(|c| is_json_media_type(&c.media_type))
    {
        return Some(BodyKind::Json(type_ref_to_rust(
            spec,
            &json.r#type,
            &models_path(),
        )));
    }
    let form = body.content.iter().find(|c| {
        let essence = c.media_type.to_ascii_lowercase();
        essence.starts_with("multipart/")
            || essence.starts_with("application/x-www-form-urlencoded")
    });
    if let Some(form) = form {
        diagnostics::report_fatal(diag::error(
            "rust-axum/request-body-form",
            format!(
                "operation `{}` takes a `{}` body; this generator decodes JSON bodies or \
                 passes other bodies through as raw bytes, and doesn't decode forms",
                op.id, form.media_type
            ),
        ));
        return None;
    }
    Some(BodyKind::Bytes)
}

fn render_request(spec: &ir::Ir, op: &ir::Operation) -> TokenStream {
    let name = request_name(op);
    let docs = doc_attrs(&op.description.clone().or_else(|| op.summary.clone()));
    let mut fields = TokenStream::new();
    let mut inits = TokenStream::new();

    for p in &op.path_params {
        let field = types::ident(&naming::snake_case(&p.name));
        let ty = type_ref_to_rust(spec, &p.r#type, &models_path());
        let key = &p.name;
        let pdocs = doc_attrs(&p.description);
        fields.extend(quote! { #pdocs pub #field: #ty, });
        inits.extend(quote! { #field: runtime::path_param(path, #key)?, });
    }
    for p in &op.query_params {
        let field = types::ident(&naming::snake_case(&p.name));
        let ty = type_ref_to_rust(spec, &p.r#type, &models_path());
        let key = &p.name;
        let pdocs = doc_attrs(&p.description);
        let (final_ty, init) = match (p.required, is_array_type(spec, &p.r#type)) {
            (true, true) => (ty, quote! { __query.required_many(#key)? }),
            (false, true) => (
                quote! { Option<#ty> },
                quote! { __query.optional_many(#key)? },
            ),
            (true, false) => (ty, quote! { __query.required(#key)? }),
            (false, false) => (quote! { Option<#ty> }, quote! { __query.optional(#key)? }),
        };
        fields.extend(quote! { #pdocs pub #field: #final_ty, });
        inits.extend(quote! { #field: #init, });
    }
    for p in &op.header_params {
        let field = types::ident(&naming::snake_case(&p.name));
        let ty = type_ref_to_rust(spec, &p.r#type, &models_path());
        let key = &p.name;
        let pdocs = doc_attrs(&p.description);
        let (final_ty, init) = if p.required {
            (ty, quote! { runtime::header_required(headers, #key)? })
        } else {
            (
                quote! { Option<#ty> },
                quote! { runtime::header_optional(headers, #key)? },
            )
        };
        fields.extend(quote! { #pdocs pub #field: #final_ty, });
        inits.extend(quote! { #field: #init, });
    }
    if let Some(body) = &op.request_body {
        let bdocs = doc_attrs(&body.description);
        match body_kind(spec, op, body) {
            Some(BodyKind::Json(ty)) => {
                if body.required {
                    fields.extend(quote! { #bdocs pub body: #ty, });
                    inits.extend(quote! { body: runtime::json_body_required(&body)?, });
                } else {
                    fields.extend(quote! { #bdocs pub body: Option<#ty>, });
                    inits.extend(quote! { body: runtime::json_body_optional(&body)?, });
                }
            }
            Some(BodyKind::Bytes) => {
                if body.required {
                    fields.extend(quote! { #bdocs pub body: bytes::Bytes, });
                    inits.extend(quote! { body: runtime::bytes_body_required(body)?, });
                } else {
                    fields.extend(quote! { #bdocs pub body: Option<bytes::Bytes>, });
                    inits.extend(quote! { body: runtime::bytes_body_optional(body), });
                }
            }
            None => {}
        }
    }

    let query_stmt = if op.query_params.is_empty() {
        TokenStream::new()
    } else {
        quote! { let __query = runtime::Query::parse(uri.query()); }
    };

    quote! {
        #docs
        #[derive(Debug, Clone)]
        pub struct #name {
            #fields
        }

        impl #name {
            /// Decode the request from what the router extracted. A
            /// mismatch with the spec answers `400 Bad Request` before the
            /// `Api` method runs.
            pub fn from_parts(
                path: &HashMap<String, String>,
                uri: &http::Uri,
                headers: &http::HeaderMap,
                body: bytes::Bytes,
            ) -> Result<Self, runtime::RequestError> {
                #query_stmt
                Ok(Self { #inits })
            }
        }
    }
}

/// What a response variant carries besides its status.
enum Payload {
    None,
    Json(TokenStream, String),
    Bytes(String),
}

fn payload(spec: &ir::Ir, resp: &ir::Response) -> Payload {
    if let Some(json) = resp
        .content
        .iter()
        .find(|c| is_json_media_type(&c.media_type))
    {
        let ty = type_ref_to_rust(spec, &json.r#type, &models_path());
        return Payload::Json(ty, json.media_type.clone());
    }
    match resp.content.first() {
        Some(c) => Payload::Bytes(c.media_type.clone()),
        None => Payload::None,
    }
}

fn render_response(spec: &ir::Ir, op: &ir::Operation) -> TokenStream {
    let name = response_name(op);
    if op.responses.is_empty() {
        return quote! {
            /// The spec declares no responses; `Ok` answers `200` with no body.
            #[derive(Debug)]
            pub enum #name {
                Ok,
            }

            impl axum::response::IntoResponse for #name {
                fn into_response(self) -> axum::response::Response {
                    http::StatusCode::OK.into_response()
                }
            }
        };
    }

    let mut variants = TokenStream::new();
    let mut arms = TokenStream::new();
    for resp in &op.responses {
        let variant = format_ident!("{}", status_variant(&resp.status));
        let docs = doc_attrs(&Some(response_doc(resp)));
        let fixed_code = match resp.status {
            ir::ResponseStatus::Explicit { code } => Some(code),
            _ => None,
        };
        let status_expr = match fixed_code {
            Some(code) => {
                let lit = Literal::u16_unsuffixed(code);
                quote! { runtime::status(#lit) }
            }
            None => quote! { status },
        };
        let (variant_def, pattern, body) = match payload(spec, resp) {
            Payload::None => (
                if fixed_code.is_some() {
                    quote! { #variant }
                } else {
                    quote! { #variant(http::StatusCode) }
                },
                if fixed_code.is_some() {
                    quote! { Self::#variant }
                } else {
                    quote! { Self::#variant(status) }
                },
                quote! { #status_expr.into_response() },
            ),
            Payload::Json(ty, media) => (
                if fixed_code.is_some() {
                    quote! { #variant(#ty) }
                } else {
                    quote! { #variant(http::StatusCode, #ty) }
                },
                if fixed_code.is_some() {
                    quote! { Self::#variant(body) }
                } else {
                    quote! { Self::#variant(status, body) }
                },
                quote! { runtime::encode_json(#status_expr, #media, &body) },
            ),
            Payload::Bytes(media) => (
                if fixed_code.is_some() {
                    quote! { #variant(bytes::Bytes) }
                } else {
                    quote! { #variant(http::StatusCode, bytes::Bytes) }
                },
                if fixed_code.is_some() {
                    quote! { Self::#variant(body) }
                } else {
                    quote! { Self::#variant(status, body) }
                },
                quote! { runtime::encode_bytes(#status_expr, #media, body) },
            ),
        };
        variants.extend(quote! { #docs #variant_def, });
        arms.extend(quote! { #pattern => #body, });
    }

    quote! {
        /// One variant per response the spec declares. Range (`4XX`) and
        /// `default` variants carry the status to answer with.
        #[derive(Debug)]
        pub enum #name {
            #variants
        }

        impl axum::response::IntoResponse for #name {
            fn into_response(self) -> axum::response::Response {
                use axum::response::IntoResponse as _;
                match self {
                    #arms
                }
            }
        }
    }
}

fn response_doc(resp: &ir::Response) -> String {
    let label = match &resp.status {
        ir::ResponseStatus::Explicit { code } => code.to_string(),
        ir::ResponseStatus::Range { class } => format!("{class}XX"),
        ir::ResponseStatus::Default => "default".to_string(),
    };
    match resp.description.as_deref().filter(|d| !d.trim().is_empty()) {
        Some(d) => format!("`{label}`: {d}"),
        None => format!("`{label}`"),
    }
}

/// Whether a parameter's type ref resolves to a `TypeDef::Array`.
/// Arrays in the query string are the same key repeated.
fn is_array_type(spec: &ir::Ir, type_ref: &str) -> bool {
    spec.types
        .iter()
        .find(|t| t.id == type_ref)
        .is_some_and(|t| matches!(t.definition, ir::TypeDef::Array(_)))
}

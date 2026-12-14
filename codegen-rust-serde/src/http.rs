//! HTTP-shape helpers shared by Rust generators: JSON media-type
//! detection, response-body selection, and the per-status enum variant
//! names. Kept here so a client (`codegen-rust-tower`) and a server
//! (`generator-rust-axum`) generated from one spec agree on variant
//! names like `Ok`, `NotFound` and `TwoXx`.

use forge_plugin_sdk::ir;

/// Recognize JSON-shaped content types: `application/json`, the `+json`
/// structured-syntax suffix (`application/problem+json`,
/// `application/vnd.api+json`), and either with trailing media-type
/// parameters (`; charset=utf-8`). Case-insensitive per RFC 9110.
pub fn is_json_media_type(media_type: &str) -> bool {
    let essence = media_type
        .split(';')
        .next()
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();
    essence == "application/json"
        || essence
            .strip_prefix("application/")
            .is_some_and(|rest| rest.ends_with("+json"))
}

pub fn pick_json_response_body(resp: &ir::Response) -> Option<&str> {
    resp.content
        .iter()
        .find(|c| is_json_media_type(&c.media_type))
        .map(|c| c.r#type.as_str())
}

/// Variant name on the per-op response enum for a given status.
pub fn status_variant(s: &ir::ResponseStatus) -> String {
    match s {
        ir::ResponseStatus::Explicit { code } => {
            well_known_variant(*code).unwrap_or_else(|| format!("Status{code}"))
        }
        ir::ResponseStatus::Range { class } => match class {
            1 => "OneXx".to_string(),
            2 => "TwoXx".to_string(),
            3 => "ThreeXx".to_string(),
            4 => "FourXx".to_string(),
            5 => "FiveXx".to_string(),
            other => format!("Status{other}xx"),
        },
        ir::ResponseStatus::Default => "Default".to_string(),
    }
}

pub fn well_known_variant(code: u16) -> Option<String> {
    let n = match code {
        100 => "Continue",
        101 => "SwitchingProtocols",
        200 => "Ok",
        201 => "Created",
        202 => "Accepted",
        203 => "NonAuthoritativeInformation",
        204 => "NoContent",
        205 => "ResetContent",
        206 => "PartialContent",
        300 => "MultipleChoices",
        301 => "MovedPermanently",
        302 => "Found",
        303 => "SeeOther",
        304 => "NotModified",
        307 => "TemporaryRedirect",
        308 => "PermanentRedirect",
        400 => "BadRequest",
        401 => "Unauthorized",
        402 => "PaymentRequired",
        403 => "Forbidden",
        404 => "NotFound",
        405 => "MethodNotAllowed",
        406 => "NotAcceptable",
        407 => "ProxyAuthenticationRequired",
        408 => "RequestTimeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "LengthRequired",
        412 => "PreconditionFailed",
        413 => "PayloadTooLarge",
        414 => "RequestUriTooLong",
        415 => "UnsupportedMediaType",
        416 => "RangeNotSatisfiable",
        417 => "ExpectationFailed",
        422 => "UnprocessableEntity",
        425 => "TooEarly",
        426 => "UpgradeRequired",
        428 => "PreconditionRequired",
        429 => "TooManyRequests",
        431 => "RequestHeaderFieldsTooLarge",
        500 => "InternalServerError",
        501 => "NotImplemented",
        502 => "BadGateway",
        503 => "ServiceUnavailable",
        504 => "GatewayTimeout",
        505 => "HttpVersionNotSupported",
        _ => return None,
    };
    Some(n.to_string())
}

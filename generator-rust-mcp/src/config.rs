//! Plugin config, parsed from the JSON string the host hands us.

use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Config {
    /// Package / binary name. Defaults to `<kebab info.title>-mcp`.
    pub name: Option<String>,
    /// Environment variable prefix. Defaults to the binary name in
    /// SCREAMING_SNAKE_CASE.
    pub env_prefix: Option<String>,
}

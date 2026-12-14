# generator-rust-mcp

OpenAPI Forge generator that emits a complete [MCP](https://modelcontextprotocol.io)
server crate for an API. Operations you mark become tools. Each tool call
goes to the API through a generated client, as the person who called the
tool.

## Use

```toml
# forge.toml
[generator]
oci = "ghcr.io/marcusdunn/generator-rust-mcp:latest"

[generator.config]
# name = "ledger-mcp"         # package and binary name
# envPrefix = "LEDGER_MCP"    # prefix of the environment variables
```

Mark operations in the spec:

```yaml
/transactions:
  get:
    operationId: listTransactions
    x-mcp: read
/transactions/{transactionId}:
  patch:
    operationId: updateTransaction
    x-mcp: write
    parameters:
      - { name: dry_run, in: query, schema: { type: boolean } }
```

The output is a crate you build and deploy as its own service. Its README
lists the tools and the environment variables it reads.

## What you get

- **Tools from the spec.** A tool's name is the snake_case operation id,
  its input schema is the parameters plus `body`, typed from the spec,
  and arguments that don't fit are refused before anything is sent.
  Unmarked operations are left out, client and all.
- **Write tools are dry runs by default.** A `write` operation must take
  a boolean `dry_run` query parameter. The tool hides it and adds
  `confirm`; a call without `confirm: true` sends `dry_run=true` and
  says so in the result.
- **No token of its own.** Callers bring an access token from the
  issuer. The server verifies it (JWKS, issuer, audience, expiry), and
  for each call exchanges it (RFC 8693) for a token meant for the API.
  It authenticates that exchange with a projected Kubernetes service
  account token, read fresh each time, or a client secret. So the API
  sees the caller, and each caller's data stays theirs.
- **MCP authorization.** Unauthenticated requests get `401` with a
  `WWW-Authenticate` pointing at the protected resource metadata
  (RFC 9728), which names the issuer.
- **Streamable HTTP, stateless.** `POST` with JSON responses, protocol
  versions 2025-11-25, 2025-06-18 and 2025-03-26, an `Origin` allow-list,
  and `GET /healthz`.
- **Quiet logs.** The server logs tool names, statuses and whether a call
  was a dry run, never arguments, results or tokens.

## Diagnostics

Generation stops on `x-mcp` values other than `read` or `write`
(`rust-mcp/invalid-mark`), a write operation without a boolean `dry_run`
query parameter (`rust-mcp/write-without-dry-run`), cookie or
`querystring` parameters on a marked operation
(`rust-mcp/unsupported-parameter`), and non-JSON request bodies on a
marked operation (`rust-mcp/request-body-non-json`). A spec with no
marked operations warns (`rust-mcp/no-tools`).

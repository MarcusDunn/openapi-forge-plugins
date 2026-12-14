# generator-rust-axum

OpenAPI Forge generator that emits an [axum](https://docs.rs/axum) server
module: one async method per operation on a generated `Api` trait, and a
`router()` that decodes each request from the spec before your method runs.

## Use

```toml
# forge.toml
[generator]
oci = "ghcr.io/marcusdunn/generator-rust-axum:latest"
```

The output is a module (`mod.rs`, `api.rs`, `router.rs`, `runtime.rs`,
`models.rs`, `operations/`) to include in your crate:

```rust
#[path = "gen/mod.rs"]
mod api;

#[derive(Clone)]
struct Ledger { /* pool, … */ }

impl api::Api for Ledger {
    type Context = Caller;      // your extractor: the validated caller
    type Error = Internal;      // anything the spec doesn't model

    async fn get_transaction(
        &self,
        caller: Caller,
        req: api::operations::GetTransactionRequest,
    ) -> Result<api::operations::GetTransactionResponse, Internal> {
        // req.transaction_id is already decoded; answer with a variant
        // the spec declares, e.g. GetTransactionResponse::NotFound(problem)
        todo!()
    }
    // … one method per operation
}

let app = api::router(Ledger { /* … */ });
```

Your crate needs `axum` 0.8, `http`, `bytes`, `serde` and `serde_json`.

## What you get

- **Every operation is a required trait method.** An operation added to
  the spec and not implemented, or a request or response shape that
  changed, fails to compile.
- **`<Op>Request`** holds the path, query and header parameters, typed
  from their schemas, and the body: the JSON model, or `bytes::Bytes`
  for other media types. A value that doesn't fit answers
  `400 application/problem+json` and the method never runs.
- **`<Op>Response`** has one variant per declared response. Ranges
  (`4XX`) and `default` carry the status to send. Bodies go out with the
  media type the spec declares.
- **`Context`** is any `FromRequestParts` extractor, so authentication and
  tenancy stay yours. `runtime::Operation::of(parts)` gives the operation
  id and the security the spec declares for it, so one extractor can let
  public operations (`security: []`) through and require a caller
  everywhere else.
- **No logging.** The generated code writes nothing to logs or traces;
  add tracing middleware yourself, and choose what it records.

## Not supported yet

These stop generation with a diagnostic rather than emit a partial
server: `multipart/form-data` and `application/x-www-form-urlencoded`
request bodies (`rust-axum/request-body-form`), cookie and `querystring`
parameters (`rust-axum/unsupported-parameter`), and HTTP methods axum
can't route (`rust-axum/unsupported-method`). Query parameters use
`form` style with `explode: true` (repeated keys for arrays).

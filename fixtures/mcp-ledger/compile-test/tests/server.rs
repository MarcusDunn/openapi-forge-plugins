//! Drives the generated MCP server with a fake verifier, exchanger and
//! API, and checks what reaches the API and what the client gets back.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use bytes::Bytes;
use http::{HeaderMap, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use ledger_api_mcp::auth::{AuthError, Caller, Exchanger, Verifier};
use ledger_api_mcp::mcp::{self, Mcp, Settings};
use ledger_api_mcp::upstream::{Reply, Upstream, UpstreamError};
use serde_json::{json, Value};
use tower::ServiceExt;

const RESOURCE: &str = "https://mcp.example.com/mcp";

struct FakeVerifier;

impl Verifier for FakeVerifier {
    async fn verify(&self, token: &str) -> Result<Caller, AuthError> {
        match token {
            "marcus-token" => Ok(Caller::new("marcus", token, u64::MAX / 2)),
            "partner-token" => Ok(Caller::new("partner", token, u64::MAX / 2)),
            _ => Err(AuthError::Rejected("invalid")),
        }
    }
}

#[derive(Clone, Default)]
struct FakeExchanger {
    subjects: Arc<Mutex<Vec<String>>>,
    fail: bool,
}

impl Exchanger for FakeExchanger {
    async fn exchange(&self, caller: &Caller) -> Result<String, AuthError> {
        self.subjects.lock().unwrap().push(caller.subject.clone());
        if self.fail {
            return Err(AuthError::Refused("access_denied".into()));
        }
        Ok(format!("api-token-for-{}", caller.subject))
    }
}

#[derive(Debug, Clone)]
struct Seen {
    method: http::Method,
    uri: String,
    token: String,
    content_type: Option<String>,
    body: Option<Value>,
}

#[derive(Clone)]
struct FakeApi {
    seen: Arc<Mutex<Vec<Seen>>>,
    reply: Arc<Mutex<(u16, Value)>>,
}

impl FakeApi {
    fn new() -> Self {
        FakeApi {
            seen: Arc::default(),
            reply: Arc::new(Mutex::new((200, json!({ "id": "t1", "flagged": false })))),
        }
    }

    fn answer(&self, status: u16, body: Value) {
        *self.reply.lock().unwrap() = (status, body);
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

impl Upstream for FakeApi {
    async fn send(
        &self,
        request: http::Request<Full<Bytes>>,
        token: &str,
    ) -> Result<Reply, UpstreamError> {
        let (parts, body) = request.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        self.seen.lock().unwrap().push(Seen {
            method: parts.method,
            uri: parts.uri.to_string(),
            token: token.to_owned(),
            content_type: parts
                .headers
                .get(http::header::CONTENT_TYPE)
                .map(|v| v.to_str().unwrap().to_owned()),
            body: (!bytes.is_empty()).then(|| serde_json::from_slice(&bytes).unwrap()),
        });
        let (status, body) = self.reply.lock().unwrap().clone();
        Ok(Reply {
            status: StatusCode::from_u16(status).unwrap(),
            content_type: Some(if status < 300 {
                "application/json".into()
            } else {
                "application/problem+json".into()
            }),
            body: Bytes::from(serde_json::to_vec(&body).unwrap()),
        })
    }
}

struct Harness {
    app: axum::Router,
    api: FakeApi,
    exchanger: FakeExchanger,
}

fn harness_with(exchanger: FakeExchanger) -> Harness {
    let api = FakeApi::new();
    let app = mcp::router(Mcp {
        settings: Settings {
            resource: RESOURCE.into(),
            authorization_servers: vec!["https://keycloak.example/realms/home".into()],
            scopes_supported: vec!["ledger".into()],
            allowed_origins: vec!["https://app.example.com".into()],
        },
        verifier: FakeVerifier,
        exchanger: exchanger.clone(),
        upstream: api.clone(),
    })
    .unwrap();
    Harness {
        app,
        api,
        exchanger,
    }
}

fn harness() -> Harness {
    harness_with(FakeExchanger::default())
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Option<Value>,
}

impl Harness {
    async fn send(&self, req: Request<Body>) -> Answer {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Answer {
            status,
            headers,
            body: (!bytes.is_empty()).then(|| serde_json::from_slice(&bytes).unwrap()),
        }
    }

    async fn post(&self, token: Option<&str>, message: Value) -> Answer {
        let mut b = Request::post("/mcp").header("content-type", "application/json");
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        self.send(b.body(Body::from(message.to_string())).unwrap())
            .await
    }

    async fn call(&self, token: &str, tool: &str, arguments: Value) -> Value {
        let a = self
            .post(
                Some(token),
                json!({
                    "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                    "params": { "name": tool, "arguments": arguments },
                }),
            )
            .await;
        assert_eq!(a.status, StatusCode::OK);
        let body = a.body.unwrap();
        assert_eq!(body["id"], 7);
        body["result"].clone()
    }
}

fn text_of(result: &Value) -> String {
    result["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["text"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn no_token_points_at_the_resource_metadata() {
    let h = harness();
    let a = h
        .post(None, json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
        .await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        a.headers["www-authenticate"],
        "Bearer resource_metadata=\"https://mcp.example.com/.well-known/oauth-protected-resource/mcp\""
    );

    let bad = h
        .post(
            Some("forged"),
            json!({"jsonrpc":"2.0","id":1,"method":"ping"}),
        )
        .await;
    assert_eq!(bad.status, StatusCode::UNAUTHORIZED);
    assert!(bad.headers["www-authenticate"]
        .to_str()
        .unwrap()
        .contains("error=\"invalid_token\""));
}

#[tokio::test]
async fn protected_resource_metadata() {
    let h = harness();
    for path in [
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-protected-resource",
    ] {
        let a = h
            .send(Request::get(path).body(Body::empty()).unwrap())
            .await;
        assert_eq!(a.status, StatusCode::OK, "{path}");
        assert_eq!(
            a.body.unwrap(),
            json!({
                "resource": RESOURCE,
                "authorization_servers": ["https://keycloak.example/realms/home"],
                "bearer_methods_supported": ["header"],
                "resource_name": "Ledger API",
                "scopes_supported": ["ledger"],
            })
        );
    }
}

#[tokio::test]
async fn initialize_negotiates_the_protocol_version() {
    let h = harness();
    let a = h
        .post(
            Some("marcus-token"),
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":"2025-06-18","capabilities":{},
                "clientInfo":{"name":"test","version":"0"}}}),
        )
        .await;
    let result = &a.body.unwrap()["result"];
    assert_eq!(result["protocolVersion"], "2025-06-18");
    assert_eq!(result["capabilities"]["tools"]["listChanged"], false);
    assert_eq!(result["serverInfo"]["name"], "ledger-api-mcp");

    let a = h
        .post(
            Some("marcus-token"),
            json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}),
        )
        .await;
    assert_eq!(a.body.unwrap()["result"]["protocolVersion"], "2025-11-25");
}

#[tokio::test]
async fn tools_are_the_marked_operations() {
    let h = harness();
    let a = h
        .post(
            Some("marcus-token"),
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        )
        .await;
    let tools = a.body.unwrap()["result"]["tools"].clone();
    let names: Vec<&str> = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    // upload_statement and health carry no x-mcp mark.
    assert_eq!(
        names,
        [
            "create_categorize_job",
            "get_transaction",
            "list_transactions",
            "update_transaction"
        ]
    );
    let by_name = |n: &str| {
        tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == n)
            .unwrap()
            .clone()
    };
    let list = by_name("list_transactions");
    assert_eq!(list["annotations"]["readOnlyHint"], true);
    assert_eq!(
        list["inputSchema"]["properties"]["tag"],
        json!({"type":"array","items":{"type":"string"}})
    );
    assert!(list["inputSchema"]["properties"].get("confirm").is_none());

    let update = by_name("update_transaction");
    assert_eq!(update["annotations"]["readOnlyHint"], false);
    let props = &update["inputSchema"]["properties"];
    assert_eq!(props["confirm"]["type"], "boolean");
    assert!(
        props.get("dry_run").is_none(),
        "dry_run is set from confirm"
    );
    assert_eq!(
        update["inputSchema"]["required"],
        json!(["transaction_id", "body"])
    );
    assert_eq!(update["inputSchema"]["additionalProperties"], false);
}

#[tokio::test]
async fn read_tool_calls_the_api_as_the_caller() {
    let h = harness();
    h.api.answer(200, json!([{ "id": "t1" }]));
    let result = h
        .call(
            "marcus-token",
            "list_transactions",
            json!({ "account": "amex", "tag": ["coffee", "work trip"], "limit": 5 }),
        )
        .await;
    assert_eq!(result["isError"], false);
    assert_eq!(text_of(&result), r#"[{"id":"t1"}]"#);
    // structuredContent is only for objects.
    assert!(result.get("structuredContent").is_none());

    let seen = h.api.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, http::Method::GET);
    assert_eq!(
        seen[0].uri,
        "/transactions?account=amex&tag=coffee&tag=work%20trip&limit=5"
    );
    assert_eq!(seen[0].token, "api-token-for-marcus");
    assert_eq!(*h.exchanger.subjects.lock().unwrap(), ["marcus"]);
}

#[tokio::test]
async fn each_caller_gets_their_own_token() {
    let h = harness();
    h.call(
        "marcus-token",
        "get_transaction",
        json!({"transaction_id": "t1"}),
    )
    .await;
    h.call(
        "partner-token",
        "get_transaction",
        json!({"transaction_id": "t9"}),
    )
    .await;
    let tokens: Vec<_> = h.api.seen().into_iter().map(|s| s.token).collect();
    assert_eq!(tokens, ["api-token-for-marcus", "api-token-for-partner"]);
}

#[tokio::test]
async fn write_tool_is_a_dry_run_unless_confirmed() {
    let h = harness();
    h.api
        .answer(200, json!({ "id": "t1", "category": "Dining" }));
    let result = h
        .call(
            "marcus-token",
            "update_transaction",
            json!({ "transaction_id": "t1", "body": { "category": "Dining" } }),
        )
        .await;
    assert_eq!(result["isError"], false);
    assert!(text_of(&result).starts_with("Dry run: nothing was changed."));
    assert_eq!(
        result["structuredContent"],
        json!({ "id": "t1", "category": "Dining" })
    );

    h.call(
        "marcus-token",
        "update_transaction",
        json!({ "transaction_id": "t1", "if_match": "\"v1\"", "body": { "category": "Dining" }, "confirm": true }),
    )
    .await;

    let seen = h.api.seen();
    assert_eq!(seen[0].method, http::Method::PATCH);
    assert_eq!(seen[0].uri, "/transactions/t1?dry_run=true");
    assert_eq!(seen[0].content_type.as_deref(), Some("application/json"));
    assert_eq!(seen[0].body, Some(json!({ "category": "Dining" })));
    assert_eq!(seen[1].uri, "/transactions/t1?dry_run=false");
}

#[tokio::test]
async fn arguments_that_dont_fit_never_reach_the_api() {
    let h = harness();
    for args in [
        json!({ "limit": "lots" }),
        json!({ "sneaky": true }),
        json!({ "dry_run": false }),
    ] {
        let result = h.call("marcus-token", "list_transactions", args).await;
        assert_eq!(result["isError"], true);
        assert!(text_of(&result).starts_with("Invalid arguments:"));
    }
    // A write tool doesn't take dry_run either: confirm is the only switch.
    let result = h
        .call(
            "marcus-token",
            "update_transaction",
            json!({ "transaction_id": "t1", "body": {}, "dry_run": false }),
        )
        .await;
    assert_eq!(result["isError"], true);
    assert!(h.api.seen().is_empty());
    assert!(h.exchanger.subjects.lock().unwrap().is_empty());
}

#[tokio::test]
async fn api_errors_come_back_as_tool_errors() {
    let h = harness();
    h.api.answer(
        404,
        json!({ "title": "No such transaction", "status": 404 }),
    );
    let result = h
        .call(
            "marcus-token",
            "get_transaction",
            json!({"transaction_id": "nope"}),
        )
        .await;
    assert_eq!(result["isError"], true);
    assert!(text_of(&result).starts_with("The API answered 404:"));
}

#[tokio::test]
async fn refused_exchange_is_a_tool_error_and_sends_nothing() {
    let h = harness_with(FakeExchanger {
        fail: true,
        ..Default::default()
    });
    let result = h
        .call(
            "marcus-token",
            "get_transaction",
            json!({"transaction_id": "t1"}),
        )
        .await;
    assert_eq!(result["isError"], true);
    assert!(h.api.seen().is_empty());
}

#[tokio::test]
async fn unknown_tool_and_method_are_protocol_errors() {
    let h = harness();
    let a = h
        .post(
            Some("marcus-token"),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"upload_statement"}}),
        )
        .await;
    assert_eq!(a.body.unwrap()["error"]["code"], -32602);

    let a = h
        .post(
            Some("marcus-token"),
            json!({"jsonrpc":"2.0","id":4,"method":"resources/list"}),
        )
        .await;
    assert_eq!(a.body.unwrap()["error"]["code"], -32601);
}

#[tokio::test]
async fn notifications_batches_and_transport() {
    let h = harness();
    let a = h
        .post(
            Some("marcus-token"),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        )
        .await;
    assert_eq!(a.status, StatusCode::ACCEPTED);
    assert!(a.body.is_none());

    let a = h
        .post(
            Some("marcus-token"),
            json!([{"jsonrpc":"2.0","id":1,"method":"ping"}]),
        )
        .await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);
    assert_eq!(a.body.unwrap()["error"]["code"], -32600);

    let a = h
        .send(Request::get("/mcp").body(Body::empty()).unwrap())
        .await;
    assert_eq!(a.status, StatusCode::METHOD_NOT_ALLOWED);

    let a = h
        .send(
            Request::post("/mcp")
                .header("authorization", "Bearer marcus-token")
                .header("mcp-protocol-version", "1999-01-01")
                .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);

    let a = h
        .send(Request::get("/healthz").body(Body::empty()).unwrap())
        .await;
    assert_eq!(a.status, StatusCode::OK);
}

#[tokio::test]
async fn origins_off_the_allow_list_are_refused() {
    let h = harness();
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    for (origin, expect) in [
        ("https://evil.example", StatusCode::FORBIDDEN),
        ("https://app.example.com", StatusCode::OK),
    ] {
        let a = h
            .send(
                Request::post("/mcp")
                    .header("authorization", "Bearer marcus-token")
                    .header("origin", origin)
                    .body(Body::from(ping))
                    .unwrap(),
            )
            .await;
        assert_eq!(a.status, expect, "{origin}");
    }
}

#[test]
fn caller_debug_never_shows_the_token() {
    let c = Caller::new("marcus", "secret-token-value", 0);
    let shown = format!("{c:?}");
    assert!(!shown.contains("secret-token-value"));
    assert!(shown.contains("marcus"));
}

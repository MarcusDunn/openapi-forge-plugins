//! The generated verifier, token exchanger, upstream and config, run
//! against small local stand-ins for Keycloak and the API.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Form, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use http::StatusCode;
use http_body_util::Full;
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use ledger_api_mcp::auth::{
    discover, AuthError, Caller, ClientAuth, Exchanger, OidcVerifier, TokenExchanger, Verifier,
};
use ledger_api_mcp::config::{Config, DEFAULT_CLIENT_ASSERTION_FILE};
use ledger_api_mcp::upstream::{HttpUpstream, Upstream};
use serde_json::{json, Value};

/// A throwaway Ed25519 key made for these tests.
const PRIVATE_PEM: &str = "-----BEGIN PRIVATE KEY-----
MC4CAQAwBQYDK2VwBCIEIMXrjAWVvRMdDDzM9nKMXkkK8CwHEtdWgefZqE/0P8mb
-----END PRIVATE KEY-----
";
const PUBLIC_X: &str = "-bGL3RaiKJmUkRpvFdwMt04sYC-UnufaRUAZkIBg_Vc";
const AUDIENCE: &str = "https://mcp.example.com/mcp";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn http() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

#[derive(Default)]
struct Idp {
    jwks_fetches: Mutex<usize>,
    exchanges: Mutex<Vec<HashMap<String, String>>>,
}

/// A fake issuer: discovery, a JWKS with one key, and a token endpoint
/// that turns `<subject token>` into `exchanged-<n>`.
async fn idp() -> (String, Arc<Idp>) {
    let state = Arc::new(Idp::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let issuer = base.clone();
    let app = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(move || {
                let issuer = issuer.clone();
                async move {
                    Json(json!({
                        "issuer": issuer,
                        "jwks_uri": format!("{issuer}/certs"),
                        "token_endpoint": format!("{issuer}/token"),
                    }))
                }
            }),
        )
        .route(
            "/certs",
            get(|State(s): State<Arc<Idp>>| async move {
                *s.jwks_fetches.lock().unwrap() += 1;
                Json(json!({ "keys": [{
                    "kty": "OKP", "crv": "Ed25519", "x": PUBLIC_X,
                    "kid": "k1", "alg": "EdDSA", "use": "sig",
                }]}))
            }),
        )
        .route(
            "/token",
            post(
                |State(s): State<Arc<Idp>>, Form(form): Form<HashMap<String, String>>| async move {
                    let mut seen = s.exchanges.lock().unwrap();
                    seen.push(form.clone());
                    if form.get("subject_token").map(String::as_str) == Some("refuse-me") {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({ "error": "access_denied", "error_description": "<secret detail>" })),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "access_token": format!("exchanged-{}", seen.len()),
                            "token_type": "Bearer",
                            "expires_in": 300,
                        })),
                    )
                },
            ),
        )
        .with_state(state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, state)
}

fn token(issuer: &str, claims: Value, kid: Option<&str>) -> String {
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = kid.map(str::to_owned);
    let key = EncodingKey::from_ed_pem(PRIVATE_PEM.as_bytes()).unwrap();
    let mut claims = claims;
    claims
        .as_object_mut()
        .unwrap()
        .entry("iss")
        .or_insert(json!(issuer));
    encode(&header, &claims, &key).unwrap()
}

async fn verifier(issuer: &str) -> OidcVerifier {
    let provider = discover(&http(), issuer, None).await.unwrap();
    assert_eq!(provider.token_endpoint, format!("{issuer}/token"));
    OidcVerifier::new(http(), provider.issuer, provider.jwks_uri, AUDIENCE.into())
}

#[tokio::test]
async fn verifier_accepts_a_good_token() {
    let (issuer, idp) = idp().await;
    let v = verifier(&issuer).await;
    let exp = now() + 600;
    let t = token(
        &issuer,
        json!({ "sub": "marcus", "aud": AUDIENCE, "exp": exp }),
        Some("k1"),
    );
    let caller = v.verify(&t).await.unwrap();
    assert_eq!(caller.subject, "marcus");
    assert_eq!(caller.expires_at, exp);
    // The key set is cached.
    v.verify(&t).await.unwrap();
    assert_eq!(*idp.jwks_fetches.lock().unwrap(), 1);
}

#[tokio::test]
async fn verifier_rejects_what_it_should() {
    let (issuer, _) = idp().await;
    let v = verifier(&issuer).await;
    let exp = now() + 600;
    let cases = [
        (
            "wrong audience",
            token(
                &issuer,
                json!({ "sub": "m", "aud": "account", "exp": exp }),
                Some("k1"),
            ),
        ),
        (
            "expired",
            token(
                &issuer,
                json!({ "sub": "m", "aud": AUDIENCE, "exp": now() - 120 }),
                Some("k1"),
            ),
        ),
        (
            "wrong issuer",
            token(
                &issuer,
                json!({ "sub": "m", "aud": AUDIENCE, "exp": exp, "iss": "https://evil.example" }),
                Some("k1"),
            ),
        ),
        // No subject: there's no caller to act for.
        (
            "invalid",
            token(&issuer, json!({ "aud": AUDIENCE, "exp": exp }), Some("k1")),
        ),
        (
            "signed with an unknown key",
            token(
                &issuer,
                json!({ "sub": "m", "aud": AUDIENCE, "exp": exp }),
                Some("k2"),
            ),
        ),
        (
            "no key id",
            token(
                &issuer,
                json!({ "sub": "m", "aud": AUDIENCE, "exp": exp }),
                None,
            ),
        ),
        ("malformed", "not.a.jwt".to_owned()),
    ];
    for (why, t) in cases {
        match v.verify(&t).await {
            Err(AuthError::Rejected(got)) => assert_eq!(got, why),
            other => panic!("{why}: {other:?}"),
        }
    }

    // A token signed with a shared secret is refused before any key is
    // looked up, so a public value can't be used as an HMAC key.
    let hs = encode(
        &Header {
            kid: Some("k1".into()),
            ..Header::new(Algorithm::HS256)
        },
        &json!({ "sub": "m", "aud": AUDIENCE, "exp": exp, "iss": issuer }),
        &EncodingKey::from_secret(PUBLIC_X.as_bytes()).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        v.verify(&hs).await,
        Err(AuthError::Rejected("unsupported signature algorithm"))
    ));
}

#[tokio::test]
async fn discovery_checks_the_issuer() {
    let (issuer, _) = idp().await;
    let other = format!("{issuer}/realms/other");
    assert!(matches!(
        discover(&http(), &other, None).await,
        Err(AuthError::Unavailable(_))
    ));
}

/// Read inside a cluster: discovery comes from the internal address,
/// names the public issuer, and its endpoints move to the internal one.
#[tokio::test]
async fn discovery_through_an_internal_address() {
    const PUBLIC: &str = "https://auth.example.com/realms/ledger";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let internal = format!("http://{}/realms/ledger", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/realms/ledger/.well-known/openid-configuration",
        get(|| async {
            Json(json!({
                "issuer": PUBLIC,
                "jwks_uri": format!("{PUBLIC}/protocol/openid-connect/certs"),
                "token_endpoint": "https://elsewhere.example.com/token",
            }))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let provider = discover(&http(), PUBLIC, Some(&internal)).await.unwrap();
    assert_eq!(provider.issuer, PUBLIC);
    assert_eq!(
        provider.jwks_uri,
        format!("{internal}/protocol/openid-connect/certs")
    );
    // Not under the issuer: left where the document put it.
    assert_eq!(provider.token_endpoint, "https://elsewhere.example.com/token");

    // The document must still name the public issuer.
    assert!(matches!(
        discover(&http(), "https://other.example.com/realms/ledger", Some(&internal)).await,
        Err(AuthError::Unavailable(_))
    ));
}

#[tokio::test]
async fn exchange_proves_itself_with_the_service_account_token() {
    let (issuer, idp) = idp().await;
    let dir = std::env::temp_dir().join(format!("mcp-ledger-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let assertion = dir.join("oidc-token");
    std::fs::write(&assertion, "sa-token-1\n").unwrap();

    let x = TokenExchanger::new(
        http(),
        format!("{issuer}/token"),
        "ledger-mcp".into(),
        "ledger-api".into(),
        Some("ledger".into()),
        ClientAuth::Assertion(assertion.clone()),
    );
    let marcus = Caller::new("marcus", "marcus-access-token", now() + 600);
    assert_eq!(x.exchange(&marcus).await.unwrap(), "exchanged-1");

    let form = idp.exchanges.lock().unwrap()[0].clone();
    let want: HashMap<String, String> = [
        (
            "grant_type",
            "urn:ietf:params:oauth:grant-type:token-exchange",
        ),
        ("subject_token", "marcus-access-token"),
        (
            "subject_token_type",
            "urn:ietf:params:oauth:token-type:access_token",
        ),
        (
            "requested_token_type",
            "urn:ietf:params:oauth:token-type:access_token",
        ),
        ("audience", "ledger-api"),
        ("client_id", "ledger-mcp"),
        ("scope", "ledger"),
        (
            "client_assertion_type",
            "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
        ),
        ("client_assertion", "sa-token-1"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    assert_eq!(form, want);

    // Cached for the same caller token, so Keycloak isn't asked again.
    assert_eq!(x.exchange(&marcus).await.unwrap(), "exchanged-1");
    assert_eq!(idp.exchanges.lock().unwrap().len(), 1);

    // Another caller gets their own exchange, and a rotated service
    // account token is read fresh.
    std::fs::write(&assertion, "sa-token-2").unwrap();
    let partner = Caller::new("partner", "partner-access-token", now() + 600);
    assert_eq!(x.exchange(&partner).await.unwrap(), "exchanged-2");
    let form = idp.exchanges.lock().unwrap()[1].clone();
    assert_eq!(form["subject_token"], "partner-access-token");
    assert_eq!(form["client_assertion"], "sa-token-2");

    // A caller token about to expire isn't cached past its own life.
    let short = Caller::new("marcus", "short-lived", now() + 10);
    x.exchange(&short).await.unwrap();
    x.exchange(&short).await.unwrap();
    assert_eq!(idp.exchanges.lock().unwrap().len(), 4);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn refused_exchange_keeps_only_the_error_code() {
    let (issuer, _) = idp().await;
    let x = TokenExchanger::new(
        http(),
        format!("{issuer}/token"),
        "ledger-mcp".into(),
        "ledger-api".into(),
        None,
        ClientAuth::Secret("s3cret".into()),
    );
    let caller = Caller::new("m", "refuse-me", now() + 600);
    match x.exchange(&caller).await {
        Err(AuthError::Refused(code)) => assert_eq!(code, "access_denied"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        format!("{:?}", ClientAuth::Secret("s3cret".into())),
        "Secret(<redacted>)"
    );
}

#[tokio::test]
async fn missing_assertion_file_is_unavailable() {
    let x = TokenExchanger::new(
        http(),
        "http://127.0.0.1:9/token".into(),
        "ledger-mcp".into(),
        "ledger-api".into(),
        None,
        ClientAuth::Assertion("/nonexistent/oidc-token".into()),
    );
    let caller = Caller::new("m", "t", now() + 600);
    assert!(matches!(
        x.exchange(&caller).await,
        Err(AuthError::Unavailable(_))
    ));
}

#[tokio::test]
async fn http_upstream_sends_the_exchanged_token() {
    type Seen = Arc<Mutex<Vec<(String, String)>>>;
    let seen: Seen = Arc::default();
    let app = Router::new()
        .fallback(
            |State(seen): State<Seen>, req: http::Request<axum::body::Body>| async move {
                let auth = req.headers()[http::header::AUTHORIZATION]
                    .to_str()
                    .unwrap()
                    .to_owned();
                seen.lock().unwrap().push((req.uri().to_string(), auth));
                (
                    [(http::header::CONTENT_TYPE, "application/json")],
                    r#"{"ok":true}"#,
                )
            },
        )
        .with_state(seen.clone());
    let base = serve(app).await;
    let up = HttpUpstream::new(http(), format!("{base}/api/"));
    let req = http::Request::get("/transactions?limit=1")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let reply = up.send(req, "exchanged-1").await.unwrap();
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.content_type.as_deref(), Some("application/json"));
    assert_eq!(&reply.body[..], br#"{"ok":true}"#);
    assert_eq!(
        *seen.lock().unwrap(),
        [(
            "/api/transactions?limit=1".to_owned(),
            "Bearer exchanged-1".to_owned()
        )]
    );
}

#[test]
fn config_reads_the_prefixed_variables() {
    let env: HashMap<&str, &str> = [
        ("LEDGER_API_MCP_RESOURCE", "https://mcp.example.com/mcp"),
        ("LEDGER_API_MCP_CLIENT_ID", "ledger-mcp"),
        ("LEDGER_API_MCP_API_AUDIENCE", "ledger-api"),
        (
            "LEDGER_API_MCP_ALLOWED_ORIGINS",
            "https://a.example, https://b.example",
        ),
    ]
    .into();
    let c = Config::from_lookup(|k| env.get(k).map(|v| v.to_string())).unwrap();
    assert_eq!(c.listen, "0.0.0.0:8080");
    assert_eq!(c.issuer, "https://keycloak.example/realms/home");
    assert_eq!(c.internal_issuer, None);
    assert_eq!(c.audience, "https://mcp.example.com/mcp");
    assert_eq!(c.api_url, "http://ledger.ledger.svc.cluster.local");
    assert_eq!(
        c.allowed_origins,
        ["https://a.example", "https://b.example"]
    );
    assert!(matches!(
        &c.client_auth,
        ClientAuth::Assertion(p) if p.to_str() == Some(DEFAULT_CLIENT_ASSERTION_FILE)
    ));

    let missing = Config::from_lookup(|k| {
        (k != "LEDGER_API_MCP_CLIENT_ID")
            .then(|| env.get(k).map(|v| v.to_string()))
            .flatten()
    })
    .unwrap_err();
    assert_eq!(missing.to_string(), "LEDGER_API_MCP_CLIENT_ID is not set");

    let relative = Config::from_lookup(|k| {
        if k == "LEDGER_API_MCP_RESOURCE" {
            Some("/mcp".into())
        } else {
            env.get(k).map(|v| v.to_string())
        }
    });
    assert!(relative.is_err());
}

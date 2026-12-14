//! Serves the generated router with an in-memory, multi-tenant fake of
//! the ledger and checks what reaches the service and what goes back.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::response::{IntoResponse, Response};
use compile_test::gen::models::{
    CategorizeJob, CategorizeJobPropertyStatus, CategorySource, Problem, Statement, Transaction,
};
use compile_test::gen::operations::*;
use compile_test::gen::runtime::Operation;
use compile_test::gen::{router, Api};
use http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

/// Who is calling. A stand-in for a validated token: the bearer value
/// is the tenant. Public operations get `Anonymous`.
#[derive(Debug, Clone, PartialEq)]
enum Caller {
    Anonymous,
    Tenant(String),
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        let op = Operation::of(parts).expect("router sets the operation");
        if op.is_public() {
            return Ok(Caller::Anonymous);
        }
        assert_eq!(op.security[0].scheme, "keycloak");
        let tenant = parts
            .headers
            .get(http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::to_owned);
        match tenant {
            Some(t) => Ok(Caller::Tenant(t)),
            None => Err(StatusCode::UNAUTHORIZED.into_response()),
        }
    }
}

#[derive(Debug)]
struct Internal;

impl IntoResponse for Internal {
    fn into_response(self) -> Response {
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    }
}

#[derive(Default)]
struct State {
    rows: Vec<(String, Transaction)>,
    statements: Vec<(String, String)>,
    last_list: Option<ListTransactionsRequest>,
    last_upload: Option<(String, UploadStatementRequest)>,
}

#[derive(Clone, Default)]
struct Ledger(Arc<Mutex<State>>);

fn tx(id: &str, account: &str) -> Transaction {
    Transaction {
        id: id.into(),
        account: account.into(),
        amount: "-12.50".into(),
        category: Some(None),
        category_source: CategorySource::Manual,
        date: "2026-12-01".into(),
        description: "Coffee".into(),
        flagged: false,
    }
}

fn problem(status: u16, title: &str) -> Problem {
    Problem {
        status: status.into(),
        title: title.into(),
        detail: None,
        r#type: None,
    }
}

impl Ledger {
    fn seeded() -> Self {
        let l = Ledger::default();
        {
            let mut s = l.0.lock().unwrap();
            s.rows.push(("marcus".into(), tx("t1", "chequing")));
            s.rows.push(("marcus".into(), tx("t2", "amex")));
            s.rows.push(("partner".into(), tx("t3", "savings")));
        }
        l
    }

    fn tenant(ctx: &Caller) -> &str {
        match ctx {
            Caller::Tenant(t) => t,
            Caller::Anonymous => unreachable!("protected operations never see Anonymous"),
        }
    }
}

impl Api for Ledger {
    type Context = Caller;
    type Error = Internal;

    async fn health(&self, ctx: Caller, _req: HealthRequest) -> Result<HealthResponse, Internal> {
        assert_eq!(ctx, Caller::Anonymous);
        Ok(HealthResponse::NoContent)
    }

    async fn list_transactions(
        &self,
        ctx: Caller,
        req: ListTransactionsRequest,
    ) -> Result<ListTransactionsResponse, Internal> {
        let tenant = Self::tenant(&ctx);
        let mut s = self.0.lock().unwrap();
        let rows = s
            .rows
            .iter()
            .filter(|(t, _)| t == tenant)
            .filter(|(_, r)| req.account.as_ref().is_none_or(|a| &r.account == a))
            .map(|(_, r)| r.clone())
            .take(req.limit.unwrap_or(i32::MAX) as usize)
            .collect();
        s.last_list = Some(req);
        Ok(ListTransactionsResponse::Ok(rows))
    }

    async fn get_transaction(
        &self,
        ctx: Caller,
        req: GetTransactionRequest,
    ) -> Result<GetTransactionResponse, Internal> {
        let tenant = Self::tenant(&ctx);
        let s = self.0.lock().unwrap();
        Ok(
            match s
                .rows
                .iter()
                .find(|(t, r)| t == tenant && r.id == req.transaction_id)
            {
                Some((_, r)) => GetTransactionResponse::Ok(r.clone()),
                None => GetTransactionResponse::NotFound(problem(404, "No such transaction")),
            },
        )
    }

    async fn update_transaction(
        &self,
        ctx: Caller,
        req: UpdateTransactionRequest,
    ) -> Result<UpdateTransactionResponse, Internal> {
        let tenant = Self::tenant(&ctx).to_owned();
        let mut s = self.0.lock().unwrap();
        let Some((_, row)) = s
            .rows
            .iter_mut()
            .find(|(t, r)| *t == tenant && r.id == req.transaction_id)
        else {
            return Ok(UpdateTransactionResponse::NotFound(problem(
                404,
                "No such transaction",
            )));
        };
        if req.if_match.as_deref().is_some_and(|v| v != "\"v1\"") {
            return Ok(UpdateTransactionResponse::FourXx(
                StatusCode::PRECONDITION_FAILED,
                problem(412, "Changed since you read it"),
            ));
        }
        let mut next = row.clone();
        if let Some(c) = req.body.category {
            next.category = Some(Some(c));
            next.category_source = CategorySource::Manual;
        }
        if let Some(f) = req.body.flagged {
            next.flagged = f;
        }
        if !req.dry_run.unwrap_or(false) {
            *row = next.clone();
        }
        Ok(UpdateTransactionResponse::Ok(next))
    }

    async fn create_categorize_job(
        &self,
        ctx: Caller,
        req: CreateCategorizeJobRequest,
    ) -> Result<CreateCategorizeJobResponse, Internal> {
        Self::tenant(&ctx);
        if req.body.transaction_ids.is_empty() {
            return Ok(CreateCategorizeJobResponse::Default(
                StatusCode::UNPROCESSABLE_ENTITY,
                problem(422, "Nothing to categorize"),
            ));
        }
        Ok(CreateCategorizeJobResponse::Accepted(CategorizeJob {
            job_id: "job-1".into(),
            status: if req.dry_run.unwrap_or(false) {
                CategorizeJobPropertyStatus::DryRun
            } else {
                CategorizeJobPropertyStatus::Queued
            },
            transaction_count: Some(req.body.transaction_ids.len() as i64),
        }))
    }

    async fn upload_statement(
        &self,
        ctx: Caller,
        req: UploadStatementRequest,
    ) -> Result<UploadStatementResponse, Internal> {
        let tenant = Self::tenant(&ctx).to_owned();
        let mut s = self.0.lock().unwrap();
        let key = (tenant.clone(), req.x_statement_filename.clone());
        if s.statements.contains(&key) {
            return Ok(UploadStatementResponse::Conflict(problem(
                409,
                "Already uploaded",
            )));
        }
        s.statements.push(key);
        s.last_upload = Some((tenant, req));
        Ok(UploadStatementResponse::Created(Statement {
            statement_id: "s1".into(),
            detected_type: "csv".into(),
            transaction_ids: vec![],
        }))
    }
}

struct Reply {
    status: StatusCode,
    content_type: Option<String>,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

async fn send(ledger: &Ledger, req: Request<Body>) -> Reply {
    let res = router(ledger.clone()).oneshot(req).await.unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get(http::header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_owned());
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    Reply {
        status,
        content_type,
        body,
    }
}

fn get(uri: &str, tenant: Option<&str>) -> Request<Body> {
    let mut b = Request::get(uri);
    if let Some(t) = tenant {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    b.body(Body::empty()).unwrap()
}

fn with_body(
    method: &str,
    uri: &str,
    tenant: &str,
    ct: &str,
    body: impl Into<Body>,
) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {tenant}"))
        .header("content-type", ct)
        .body(body.into())
        .unwrap()
}

#[tokio::test]
async fn public_operation_needs_no_caller() {
    let r = send(&Ledger::seeded(), get("/health", None)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(r.body.is_empty());
}

#[tokio::test]
async fn protected_operation_without_caller_is_rejected_before_the_service() {
    let ledger = Ledger::seeded();
    let r = send(&ledger, get("/transactions", None)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(ledger.0.lock().unwrap().last_list.is_none());
}

#[tokio::test]
async fn tenants_only_see_their_own_rows() {
    let ledger = Ledger::seeded();
    let mine = send(&ledger, get("/transactions", Some("marcus")))
        .await
        .json();
    let ids: Vec<_> = mine
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].clone())
        .collect();
    assert_eq!(ids, vec![json!("t1"), json!("t2")]);

    let theirs = send(&ledger, get("/transactions", Some("partner")))
        .await
        .json();
    assert_eq!(theirs, json!([tx_json("t3", "savings")]));

    let r = send(&ledger, get("/transactions/t3", Some("marcus"))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

fn tx_json(id: &str, account: &str) -> Value {
    serde_json::to_value(tx(id, account)).unwrap()
}

#[tokio::test]
async fn query_parameters_are_decoded_from_the_spec() {
    let ledger = Ledger::seeded();
    let r = send(
        &ledger,
        get(
            "/transactions?account=amex&flagged=true&tag=coffee&tag=work%20trip&limit=5",
            Some("marcus"),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let s = ledger.0.lock().unwrap();
    let req = s.last_list.as_ref().unwrap();
    assert_eq!(req.account.as_deref(), Some("amex"));
    assert_eq!(req.flagged, Some(true));
    assert_eq!(
        req.tag.as_deref(),
        Some(&["coffee".to_owned(), "work trip".to_owned()][..])
    );
    assert_eq!(req.limit, Some(5));
}

#[tokio::test]
async fn query_values_that_dont_fit_answer_400() {
    let ledger = Ledger::seeded();
    for uri in [
        "/transactions?limit=lots",
        "/transactions?limit=1&limit=2",
        "/transactions?flagged=maybe",
    ] {
        let r = send(&ledger, get(uri, Some("marcus"))).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(r.content_type.as_deref(), Some("application/problem+json"));
        assert_eq!(r.json()["status"], 400);
    }
    assert!(ledger.0.lock().unwrap().last_list.is_none());
}

#[tokio::test]
async fn path_parameter_and_declared_problem_response() {
    let ledger = Ledger::seeded();
    let ok = send(&ledger, get("/transactions/t1", Some("marcus"))).await;
    assert_eq!(ok.status, StatusCode::OK);
    assert_eq!(ok.content_type.as_deref(), Some("application/json"));
    assert_eq!(ok.json(), tx_json("t1", "chequing"));

    let missing = send(&ledger, get("/transactions/nope", Some("marcus"))).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(
        missing.content_type.as_deref(),
        Some("application/problem+json")
    );
    assert_eq!(missing.json()["title"], "No such transaction");
}

#[tokio::test]
async fn dry_run_patch_changes_nothing() {
    let ledger = Ledger::seeded();
    let body = r#"{"category":"Dining"}"#;
    let r = send(
        &ledger,
        with_body(
            "PATCH",
            "/transactions/t1?dry_run=true",
            "marcus",
            "application/json",
            body,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["category"], "Dining");
    let after = send(&ledger, get("/transactions/t1", Some("marcus")))
        .await
        .json();
    assert_eq!(after["category"], Value::Null);

    let r = send(
        &ledger,
        with_body(
            "PATCH",
            "/transactions/t1",
            "marcus",
            "application/json",
            body,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    let after = send(&ledger, get("/transactions/t1", Some("marcus")))
        .await
        .json();
    assert_eq!(after["category"], "Dining");
}

#[tokio::test]
async fn header_parameter_and_range_response() {
    let ledger = Ledger::seeded();
    let mut req = with_body(
        "PATCH",
        "/transactions/t1",
        "marcus",
        "application/json",
        r#"{"flagged":true}"#,
    );
    req.headers_mut()
        .insert("if-match", "\"v0\"".parse().unwrap());
    let r = send(&ledger, req).await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(r.content_type.as_deref(), Some("application/problem+json"));
}

#[tokio::test]
async fn body_that_doesnt_fit_answers_400() {
    let ledger = Ledger::seeded();
    let r = send(
        &ledger,
        with_body(
            "PATCH",
            "/transactions/t1",
            "marcus",
            "application/json",
            r#"{"flagged":"yes"}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["status"], 400);
}

#[tokio::test]
async fn accepted_and_default_responses() {
    let ledger = Ledger::seeded();
    let r = send(
        &ledger,
        with_body(
            "POST",
            "/categorize-jobs?dry_run=true",
            "marcus",
            "application/json",
            r#"{"transaction_ids":["t1","t2"]}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(
        r.json(),
        json!({"job_id":"job-1","status":"dry_run","transaction_count":2})
    );

    let r = send(
        &ledger,
        with_body(
            "POST",
            "/categorize-jobs",
            "marcus",
            "application/json",
            r#"{"transaction_ids":[]}"#,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r.json()["title"], "Nothing to categorize");
}

#[tokio::test]
async fn binary_upload_with_required_header() {
    let ledger = Ledger::seeded();
    let csv = b"date,amount\n2026-12-01,-12.50\n".to_vec();
    let mut req = with_body(
        "POST",
        "/statements?auto_categorize=false",
        "partner",
        "application/octet-stream",
        csv.clone(),
    );
    req.headers_mut()
        .insert("x-statement-filename", "dec.csv".parse().unwrap());
    let r = send(&ledger, req).await;
    assert_eq!(r.status, StatusCode::CREATED);
    {
        let s = ledger.0.lock().unwrap();
        let (tenant, up) = s.last_upload.as_ref().unwrap();
        assert_eq!(tenant, "partner");
        assert_eq!(up.x_statement_filename, "dec.csv");
        assert_eq!(up.auto_categorize, Some(false));
        assert_eq!(&up.body[..], &csv[..]);
    }

    let mut again = with_body(
        "POST",
        "/statements",
        "partner",
        "application/octet-stream",
        csv.clone(),
    );
    again
        .headers_mut()
        .insert("x-statement-filename", "dec.csv".parse().unwrap());
    assert_eq!(send(&ledger, again).await.status, StatusCode::CONFLICT);

    let missing = with_body(
        "POST",
        "/statements",
        "partner",
        "application/octet-stream",
        csv,
    );
    let r = send(&ledger, missing).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["detail"]
        .as_str()
        .unwrap()
        .contains("X-Statement-Filename"));
}

#[tokio::test]
async fn unknown_method_is_405() {
    let r = send(
        &Ledger::seeded(),
        Request::delete("/transactions/t1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
}

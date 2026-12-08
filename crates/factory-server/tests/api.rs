//! HTTP tests for the factory server.
//!
//! These drive the real router in-process: health, validation, auth,
//! the plan stub, idempotent delivery, and the absence of a tool endpoint.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use factory_server::{ServerConfig, build_app};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn config(token: Option<&str>) -> ServerConfig {
    ServerConfig {
        bind: "127.0.0.1:0".to_owned(),
        trigger_label: "factory".to_owned(),
        api_token: token.map(str::to_owned),
    }
}

fn app(token: Option<&str>) -> axum::Router {
    build_app(&config(token))
}

async fn call(app: axum::Router, request: Request<Body>) -> (StatusCode, Value, Option<String>) {
    let response = app.oneshot(request).await.expect("router responds");
    let status = response.status();
    let location = response
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }))
    };
    (status, body, location)
}

fn post_run(body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/v1/runs")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).expect("json")))
        .expect("request")
}

fn sample_issue(labels: &[&str], delivery_id: Option<&str>) -> Value {
    let mut body = json!({
        "repository": "acme/widget",
        "issue": {
            "number": 42,
            "title": "Add a health endpoint",
            "body": "Expose GET /health.",
            "labels": labels,
            "html_url": "https://github.com/acme/widget/issues/42"
        }
    });
    if let Some(delivery_id) = delivery_id {
        body["delivery_id"] = json!(delivery_id);
    }
    body
}

#[tokio::test]
async fn health_is_open_and_names_the_service() {
    let (status, body, _) = call(
        app(Some("secret")),
        Request::builder()
            .uri("/health")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["service"], "factory-server");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn labeled_issue_returns_a_plan_and_can_be_read_back() {
    let router = app(None);
    let (status, body, location) = call(
        router.clone(),
        post_run(sample_issue(&[" factory "], Some("delivery-1"))),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["stage"], "plan");
    assert_eq!(body["repository"], "acme/widget");
    assert_eq!(body["issue_number"], 42);
    assert_eq!(body["delivery_id"], "delivery-1");
    assert!(body["rejection_reason"].is_null());
    let summary = body["plan"]["summary"].as_str().expect("summary");
    assert!(summary.contains("Add a health endpoint"));
    assert!(summary.contains("placeholder"));
    assert_eq!(body["plan"]["model"], "stub-planner-v0");
    let steps = body["plan"]["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[2], "Run the project test suite inside the sandbox.");
    let events: Vec<&str> = body["transitions"]
        .as_array()
        .expect("transitions")
        .iter()
        .map(|step| step["event"].as_str().expect("event"))
        .collect();
    assert_eq!(events, ["receive", "accept"]);
    let id = body["id"].as_str().expect("id");
    assert_eq!(
        location.as_deref(),
        Some(format!("/v1/runs/{id}")).as_deref()
    );

    let (status, fetched, _) = call(
        router,
        Request::builder()
            .uri(format!("/v1/runs/{id}"))
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["id"], id);
    assert_eq!(fetched["stage"], "plan");
}

#[tokio::test]
async fn the_same_delivery_replays_the_run() {
    let router = app(None);
    let (status, first, _) = call(
        router.clone(),
        post_run(sample_issue(&["factory"], Some("same"))),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, second, _) =
        call(router, post_run(sample_issue(&["factory"], Some("same")))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["id"], second["id"]);
    assert_eq!(first["plan"]["summary"], second["plan"]["summary"]);
}

#[tokio::test]
async fn missing_label_is_a_rejected_run() {
    let (status, body, _) = call(app(None), post_run(sample_issue(&["bug"], None))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["stage"], "rejected");
    assert_eq!(body["rejection_reason"], "missing_trigger_label");
    assert!(body["plan"].is_null());
    let events: Vec<&str> = body["transitions"]
        .as_array()
        .expect("transitions")
        .iter()
        .map(|step| step["event"].as_str().expect("event"))
        .collect();
    assert_eq!(events, ["receive", "reject"]);
}

#[tokio::test]
async fn invalid_requests_are_400() {
    let cases = [
        json!({"repository": "not a repo", "issue": {"number": 1, "title": "T"}}),
        json!({"repository": "acme/widget", "issue": {"number": 0, "title": "T"}}),
        json!({"repository": "acme/widget", "issue": {"number": 1, "title": "  "}}),
        json!("nope"),
    ];
    for body in cases {
        let (status, payload, _) = call(app(None), post_run(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{payload}");
        assert_eq!(payload["error"], "invalid_request");
        assert!(!payload["message"].as_str().unwrap_or("").is_empty());
    }
}

#[tokio::test]
async fn unknown_and_malformed_ids_are_not_plans() {
    let (status, body, _) = call(
        app(None),
        Request::builder()
            .uri("/v1/runs/00000000-0000-0000-0000-000000000001")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not_found");

    let (status, body, _) = call(
        app(None),
        Request::builder()
            .uri("/v1/runs/not-a-uuid")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_request");
}

#[tokio::test]
async fn bearer_token_gates_runs_but_not_health() {
    let router = app(Some("top-secret"));
    let (status, _, _) = call(router.clone(), post_run(sample_issue(&["factory"], None))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let mut wrong = post_run(sample_issue(&["factory"], None));
    wrong
        .headers_mut()
        .insert("authorization", "Bearer nope".parse().expect("header"));
    let (status, _, _) = call(router.clone(), wrong).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let mut right = post_run(sample_issue(&["factory"], None));
    right.headers_mut().insert(
        "authorization",
        "Bearer top-secret".parse().expect("header"),
    );
    let (status, body, _) = call(router.clone(), right).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["stage"], "plan");

    let (status, _, _) = call(
        router,
        Request::builder()
            .uri("/health")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn oversized_content_length_is_rejected() {
    let request = Request::builder()
        .method("POST")
        .uri("/v1/runs")
        .header("content-type", "application/json")
        .header("content-length", "2000000")
        .body(Body::empty())
        .expect("request");
    let (status, _, _) = call(app(None), request).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn there_is_no_http_tool_endpoint() {
    let request = Request::builder()
        .method("POST")
        .uri("/v1/tools")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"program":"cargo","args":["test"]}"#))
        .expect("request");
    let (status, _, _) = call(app(None), request).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

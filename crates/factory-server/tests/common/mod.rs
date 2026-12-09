//! Shared HTTP assertions, run against whichever store built the router.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use factory_core::{Completion, CompletionRequest, LlmError, LlmProvider};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

pub async fn call(
    app: axum::Router,
    request: Request<Body>,
) -> (StatusCode, Value, Option<String>) {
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

pub fn post_run(body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/v1/runs")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).expect("json")))
        .expect("request")
}

pub fn sample_issue(labels: &[&str], delivery_id: Option<&str>) -> Value {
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

/// Model that counts calls and yields once so concurrent requests overlap.
#[derive(Clone)]
pub struct CountingLlm {
    pub calls: Arc<AtomicUsize>,
}

impl LlmProvider for CountingLlm {
    async fn complete(&self, request: &CompletionRequest) -> Result<Completion, LlmError> {
        tokio::task::yield_now().await;
        self.calls.fetch_add(1, Ordering::SeqCst);
        let headline = request
            .prompt
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("Plan the issue.");
        Ok(Completion {
            model: "counting".to_owned(),
            text: format!("{headline}\n\nplaceholder"),
        })
    }
}

pub async fn health_is_open(router: axum::Router) {
    let (status, body, _) = call(
        router,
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

pub async fn labeled_issue_returns_a_plan_and_can_be_read_back(router: axum::Router) {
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
    assert_eq!(body["mode"], "plan_only");
    assert!(body["repo_config"].is_null());
    assert!(body["config_error"].is_null());
    let comment = body["intake_comment"].as_str().expect("intake comment");
    assert!(comment.contains("plan-only"));
    assert!(comment.contains("sandbox was not started"));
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

pub async fn the_same_delivery_replays_the_run(router: axum::Router) {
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

pub async fn invalid_factory_yml_fails_at_intake_and_names_the_key(router: axum::Router) {
    let mut body = sample_issue(&["factory"], Some("bad-yml"));
    body["repo"] = json!({
        "default_branch": "main",
        "factory_yml": "version: 2\nimage: rust:1.85\ntest: [\"cargo test\"]\nallowed_commands: [\"cargo\"]\n",
        "agents_md": "do not plan this\n",
        "markers": ["Cargo.toml"]
    });
    let (status, body, _) = call(router.clone(), post_run(body)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["stage"], "failed");
    assert!(body["plan"].is_null());
    assert_eq!(body["mode"], "plan_only");
    assert_eq!(body["config_error"]["key"], "version");
    let comment = body["intake_comment"].as_str().expect("comment");
    assert!(comment.contains("`version`"));
    assert!(comment.contains("failed at intake"));
    assert!(comment.contains("sandbox was not started"));
    let events: Vec<&str> = body["transitions"]
        .as_array()
        .expect("transitions")
        .iter()
        .map(|step| step["event"].as_str().expect("event"))
        .collect();
    assert_eq!(events, ["fail"]);

    let id = body["id"].as_str().expect("id");
    let (status, fetched, _) = call(
        router,
        Request::builder()
            .uri(format!("/v1/runs/{id}"))
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["config_error"]["key"], "version");
}

pub async fn a_valid_factory_yml_is_executable(router: axum::Router) {
    let yaml = include_str!("../../../../docs/examples/factory.rust.yml");
    let mut body = sample_issue(&["factory"], Some("valid-yml"));
    body["repo"] = json!({
        "default_branch": "main",
        "factory_yml": yaml,
        "agents_md": "Prefer small diffs.\n",
        "markers": ["Cargo.toml"]
    });
    let (status, body, _) = call(router, post_run(body)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["stage"], "plan");
    assert_eq!(body["mode"], "execute");
    assert_eq!(body["default_branch"], "main");
    assert_eq!(body["repo_config"]["image"], "rust:1.85");
    assert_eq!(body["agents_md"], "Prefer small diffs.\n");
    assert!(body["intake_comment"].is_null());
    assert!(body["config_error"].is_null());
    let allowed = body["repo_config"]["allowed_commands"]
        .as_array()
        .expect("allowed");
    assert_eq!(allowed[0], "cargo");
}

pub async fn a_long_agents_md_is_truncated_instead_of_rejected(router: axum::Router) {
    let mut body = sample_issue(&["factory"], Some("long-agents"));
    body["repo"] = json!({
        "default_branch": "main",
        "factory_yml": null,
        "agents_md": "a".repeat(600_000),
        "markers": ["Cargo.toml"]
    });
    let (status, body, _) = call(router, post_run(body)).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["stage"], "plan");
    assert_eq!(body["mode"], "plan_only");
    let agents = body["agents_md"].as_str().expect("agents");
    assert!(agents.contains("[AGENTS.md truncated]"));
    assert!(agents.len() < 40_000);
}

pub async fn a_pull_request_ref_is_not_a_default_branch(router: axum::Router) {
    let mut body = sample_issue(&["factory"], None);
    body["repo"] = json!({
        "default_branch": "refs/pull/1/head",
        "factory_yml": "version: 1\n"
    });
    let (status, body, _) = call(router, post_run(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_request");
    assert!(
        body["message"]
            .as_str()
            .expect("message")
            .contains("refs/pull")
    );
}

pub async fn missing_label_is_a_rejected_run(router: axum::Router) {
    let (status, body, _) = call(router, post_run(sample_issue(&["bug"], None))).await;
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

pub async fn invalid_requests_are_400(router: axum::Router) {
    let cases = [
        json!({"repository": "not a repo", "issue": {"number": 1, "title": "T"}}),
        json!({"repository": "acme/widget", "issue": {"number": 0, "title": "T"}}),
        json!({"repository": "acme/widget", "issue": {"number": 1, "title": "  "}}),
        json!("nope"),
    ];
    for body in cases {
        let (status, payload, _) = call(router.clone(), post_run(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{payload}");
        assert_eq!(payload["error"], "invalid_request");
        assert!(!payload["message"].as_str().unwrap_or("").is_empty());
    }
}

pub async fn unknown_and_malformed_ids_are_not_plans(router: axum::Router) {
    let (status, body, _) = call(
        router.clone(),
        Request::builder()
            .uri("/v1/runs/00000000-0000-0000-0000-000000000001")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not_found");

    let (status, body, _) = call(
        router,
        Request::builder()
            .uri("/v1/runs/not-a-uuid")
            .body(Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_request");
}

pub async fn bearer_token_gates_runs_but_not_health(router: axum::Router) {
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

pub async fn oversized_content_length_is_rejected(router: axum::Router) {
    let request = Request::builder()
        .method("POST")
        .uri("/v1/runs")
        .header("content-type", "application/json")
        .header("content-length", "2000000")
        .body(Body::empty())
        .expect("request");
    let (status, _, _) = call(router, request).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

pub async fn there_is_no_http_tool_endpoint(router: axum::Router) {
    let request = Request::builder()
        .method("POST")
        .uri("/v1/tools")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"program":"cargo","args":["test"]}"#))
        .expect("request");
    let (status, _, _) = call(router, request).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

pub async fn fifty_concurrent_posts_plan_once(router: axum::Router, calls: &AtomicUsize) {
    let mut tasks = Vec::with_capacity(50);
    for _ in 0..50 {
        let router = router.clone();
        tasks.push(tokio::spawn(async move {
            call(router, post_run(sample_issue(&["factory"], Some("burst")))).await
        }));
    }
    let mut created = 0;
    let mut replayed = 0;
    let mut id = None;
    for task in tasks {
        let (status, body, _) = task.await.expect("join");
        let seen = id
            .get_or_insert_with(|| body["id"].as_str().expect("id").to_owned())
            .clone();
        assert_eq!(body["id"], seen);
        match status {
            StatusCode::CREATED => created += 1,
            StatusCode::OK => replayed += 1,
            other => panic!("unexpected status {other}"),
        }
    }
    assert_eq!(created, 1);
    assert_eq!(replayed, 49);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

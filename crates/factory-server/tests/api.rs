//! HTTP tests for the factory server.
//!
//! These drive the real router in-process: health, validation, auth,
//! the plan stub, idempotent delivery, and the absence of a tool endpoint.
//! The same assertions run against Postgres in `api_pg.rs`.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use factory_core::{
    CredentialGate, DisabledSandbox, EnvCredentialResolver, LlmSettings, MemoryStore, ProviderKind,
};
use factory_server::{
    ServerConfig, StoreMode, build_app, build_app_with_credentials, build_app_with_parts,
};

mod common;

fn config(token: Option<&str>) -> ServerConfig {
    ServerConfig {
        bind: "127.0.0.1:0".to_owned(),
        trigger_label: "factory".to_owned(),
        api_token: token.map(str::to_owned),
        store: StoreMode::Memory,
        database_url: None,
        migrate_on_start: false,
        llm: None,
    }
}

fn app(token: Option<&str>) -> axum::Router {
    build_app(&config(token))
}

#[tokio::test]
async fn health_is_open_and_names_the_service() {
    common::health_is_open(app(Some("secret"))).await;
}

#[tokio::test]
async fn labeled_issue_returns_a_plan_and_can_be_read_back() {
    common::labeled_issue_returns_a_plan_and_can_be_read_back(app(None)).await;
}

#[tokio::test]
async fn the_same_delivery_replays_the_run() {
    common::the_same_delivery_replays_the_run(app(None)).await;
}

#[tokio::test]
async fn missing_label_is_a_rejected_run() {
    common::missing_label_is_a_rejected_run(app(None)).await;
}

#[tokio::test]
async fn invalid_factory_yml_fails_at_intake_and_names_the_key() {
    common::invalid_factory_yml_fails_at_intake_and_names_the_key(app(None)).await;
}

#[tokio::test]
async fn a_valid_factory_yml_is_executable() {
    common::a_valid_factory_yml_is_executable(app(None)).await;
}

#[tokio::test]
async fn a_pull_request_ref_is_not_a_default_branch() {
    common::a_pull_request_ref_is_not_a_default_branch(app(None)).await;
}

#[tokio::test]
async fn invalid_requests_are_400() {
    common::invalid_requests_are_400(app(None)).await;
}

#[tokio::test]
async fn unknown_and_malformed_ids_are_not_plans() {
    common::unknown_and_malformed_ids_are_not_plans(app(None)).await;
}

#[tokio::test]
async fn bearer_token_gates_runs_but_not_health() {
    common::bearer_token_gates_runs_but_not_health(app(Some("top-secret"))).await;
}

#[tokio::test]
async fn oversized_content_length_is_rejected() {
    common::oversized_content_length_is_rejected(app(None)).await;
}

#[tokio::test]
async fn there_is_no_http_tool_endpoint() {
    common::there_is_no_http_tool_endpoint(app(None)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn fifty_concurrent_posts_with_one_delivery_plan_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = build_app_with_parts(
        &config(None),
        common::CountingLlm {
            calls: Arc::clone(&calls),
        },
        DisabledSandbox,
        MemoryStore::default(),
    );
    common::fifty_concurrent_posts_plan_once(router, &calls).await;
}

const SENTINEL: &str = "sk-sentinel-9f3c1a7b0e4d4c8a9b2f6e1d0c7a5b34";

fn openai_gate(demo_mode: bool, key: Option<&str>) -> CredentialGate {
    let owned = key.map(str::to_owned);
    CredentialGate::new(
        LlmSettings {
            kind: ProviderKind::OpenAi,
            model: "gpt-test".to_owned(),
            base_url: None,
            demo_mode,
        },
        Arc::new(EnvCredentialResolver::new(move |name: &str| {
            (name == "FACTORY_LLM_KEY__ACME__OPENAI")
                .then(|| owned.clone())
                .flatten()
        })),
    )
    .expect("settings")
}

#[tokio::test]
async fn a_missing_key_is_a_failed_run_whose_comment_names_the_variable() {
    let router = build_app_with_credentials(
        &config(None),
        factory_core::StubLlm::new(),
        DisabledSandbox,
        MemoryStore::default(),
        openai_gate(false, None),
    );
    let (status, body, _) = common::call(
        router,
        common::post_run(common::sample_issue(&["factory"], Some("missing"))),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CREATED);
    assert_eq!(body["stage"], "failed");
    assert_eq!(body["failure_reason"], "missing_credentials");
    assert_eq!(body["provider_kind"], "openai");
    assert_eq!(body["model"], "gpt-test");
    assert!(body["credential_source"].is_null());
    assert!(body["plan"].is_null());
    assert!(body["delivery_id"].is_null());
    let comment = body["failure_comment"].as_str().expect("comment");
    assert_eq!(
        comment,
        "Set FACTORY_LLM_KEY__ACME__OPENAI to this installation's language-model API key, then redeliver the webhook."
    );
    assert!(!comment.contains('\n'));
    assert!(!body.to_string().contains(SENTINEL));
}

#[tokio::test]
async fn a_resolved_key_is_absent_from_the_run_json() {
    let router = build_app_with_credentials(
        &config(None),
        factory_core::StubLlm::new(),
        DisabledSandbox,
        MemoryStore::default(),
        openai_gate(false, Some(SENTINEL)),
    );
    let (status, body, _) = common::call(
        router,
        common::post_run(common::sample_issue(&["factory"], Some("keyed"))),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CREATED);
    assert_eq!(body["stage"], "plan");
    assert_eq!(body["provider_kind"], "openai");
    assert_eq!(body["model"], "gpt-test");
    assert_eq!(body["credential_source"], "installation");
    assert_eq!(body["plan"]["model"], "stub-planner-v0");
    let rendered = body.to_string();
    assert!(!rendered.contains(SENTINEL), "{rendered}");
}

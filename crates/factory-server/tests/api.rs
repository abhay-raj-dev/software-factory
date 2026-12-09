//! HTTP tests for the factory server.
//!
//! These drive the real router in-process: health, validation, auth,
//! the plan stub, idempotent delivery, and the absence of a tool endpoint.
//! The same assertions run against Postgres in `api_pg.rs`.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use factory_core::{DisabledSandbox, MemoryStore};
use factory_server::{ServerConfig, StoreMode, build_app, build_app_with_parts};

mod common;

fn config(token: Option<&str>) -> ServerConfig {
    ServerConfig {
        bind: "127.0.0.1:0".to_owned(),
        trigger_label: "factory".to_owned(),
        api_token: token.map(str::to_owned),
        store: StoreMode::Memory,
        database_url: None,
        migrate_on_start: false,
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
async fn a_long_agents_md_is_truncated_instead_of_rejected() {
    common::a_long_agents_md_is_truncated_instead_of_rejected(app(None)).await;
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

//! The HTTP suite against Postgres, plus the restart and concurrency checks.
//!
//! `sqlx::test` creates a database per test and applies the store migrations.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use factory_core::DisabledSandbox;
use factory_server::{ServerConfig, StoreMode, build_app_with_parts, build_app_with_store};
use factory_store_pg::PgStore;

mod common;

fn config(token: Option<&str>) -> ServerConfig {
    ServerConfig {
        bind: "127.0.0.1:0".to_owned(),
        trigger_label: "factory".to_owned(),
        api_token: token.map(str::to_owned),
        store: StoreMode::Postgres,
        database_url: None,
        migrate_on_start: false,
    }
}

fn app(pool: &sqlx::PgPool, token: Option<&str>) -> axum::Router {
    build_app_with_store(&config(token), PgStore::new(pool.clone()))
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn health_is_open_and_names_the_service(pool: sqlx::PgPool) {
    common::health_is_open(app(&pool, Some("secret"))).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn labeled_issue_returns_a_plan_and_can_be_read_back(pool: sqlx::PgPool) {
    common::labeled_issue_returns_a_plan_and_can_be_read_back(app(&pool, None)).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn the_same_delivery_replays_the_run(pool: sqlx::PgPool) {
    common::the_same_delivery_replays_the_run(app(&pool, None)).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn missing_label_is_a_rejected_run(pool: sqlx::PgPool) {
    common::missing_label_is_a_rejected_run(app(&pool, None)).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn invalid_factory_yml_fails_at_intake_and_names_the_key(pool: sqlx::PgPool) {
    common::invalid_factory_yml_fails_at_intake_and_names_the_key(app(&pool, None)).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn a_valid_factory_yml_is_executable(pool: sqlx::PgPool) {
    common::a_valid_factory_yml_is_executable(app(&pool, None)).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn a_pull_request_ref_is_not_a_default_branch(pool: sqlx::PgPool) {
    common::a_pull_request_ref_is_not_a_default_branch(app(&pool, None)).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn a_long_agents_md_is_truncated_instead_of_rejected(pool: sqlx::PgPool) {
    common::a_long_agents_md_is_truncated_instead_of_rejected(app(&pool, None)).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn invalid_requests_are_400(pool: sqlx::PgPool) {
    common::invalid_requests_are_400(app(&pool, None)).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn unknown_and_malformed_ids_are_not_plans(pool: sqlx::PgPool) {
    common::unknown_and_malformed_ids_are_not_plans(app(&pool, None)).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn bearer_token_gates_runs_but_not_health(pool: sqlx::PgPool) {
    common::bearer_token_gates_runs_but_not_health(app(&pool, Some("top-secret"))).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn oversized_content_length_is_rejected(pool: sqlx::PgPool) {
    common::oversized_content_length_is_rejected(app(&pool, None)).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn there_is_no_http_tool_endpoint(pool: sqlx::PgPool) {
    common::there_is_no_http_tool_endpoint(app(&pool, None)).await;
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn fifty_concurrent_posts_with_one_delivery_plan_once(pool: sqlx::PgPool) {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = build_app_with_parts(
        &config(None),
        common::CountingLlm {
            calls: Arc::clone(&calls),
        },
        DisabledSandbox,
        PgStore::new(pool.clone()),
    );
    common::fifty_concurrent_posts_plan_once(router, &calls).await;
    let runs: i64 = sqlx::query_scalar("select count(*) from runs")
        .fetch_one(&pool)
        .await
        .expect("count runs");
    let deliveries: i64 = sqlx::query_scalar("select count(*) from webhook_deliveries")
        .fetch_one(&pool)
        .await
        .expect("count deliveries");
    assert_eq!(runs, 1);
    assert_eq!(deliveries, 1);
}

#[sqlx::test(migrations = "../factory-store-pg/migrations")]
async fn runs_survive_a_restart(pool: sqlx::PgPool) {
    let (status, body, _) = common::call(
        app(&pool, None),
        common::post_run(common::sample_issue(&["factory"], Some("restart-1"))),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CREATED);
    let id = body["id"].as_str().expect("id").to_owned();

    let options = (*pool.connect_options()).clone();
    let restarted = sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .expect("reconnect");
    let (status, fetched, _) = common::call(
        build_app_with_store(&config(None), PgStore::new(restarted)),
        axum::http::Request::builder()
            .uri(format!("/v1/runs/{id}"))
            .body(axum::body::Body::empty())
            .expect("request"),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(fetched, body);
}

//! Postgres store behavior: round trip, optimistic concurrency, and delivery claims.
//!
//! Each test gets its own database from `sqlx::test`.

use std::sync::Arc;

use factory_core::{
    CredentialSource, DeliveryReservation, DisabledSandbox, Event, FactoryConfig, FailureReason,
    IssueIntake, LlmError, LlmProvider, Orchestrator, Plan, ProviderKind, RejectionReason,
    RepoSnapshot, RunMode, RunStore, Stage, StoreError, StubLlm, WorkflowRun,
};
use factory_store_pg::PgStore;

fn issue(delivery_id: Option<&str>) -> IssueIntake {
    IssueIntake {
        repository: "acme/widget".to_owned(),
        number: 42,
        title: "Add a health endpoint".to_owned(),
        body: "Expose GET /health.".to_owned(),
        labels: vec!["factory".to_owned()],
        html_url: "https://github.com/acme/widget/issues/42".to_owned(),
        delivery_id: delivery_id.map(str::to_owned),
    }
}

fn planned(delivery_id: Option<&str>) -> WorkflowRun {
    let mut run = WorkflowRun::open(issue(delivery_id));
    run.apply(Event::Receive).expect("receive");
    run.apply(Event::Accept).expect("accept");
    let plan = Plan {
        summary: "Add a health endpoint".to_owned(),
        steps: vec!["Confirm acceptance criteria from the issue body.".to_owned()],
        model: "stub-planner-v0".to_owned(),
    };
    run.plan_hash = Some(plan.content_hash());
    run.model = Some(plan.model.clone());
    run.plan = Some(plan);
    run
}

#[sqlx::test]
async fn a_run_round_trips_and_lists_newest_first(pool: sqlx::PgPool) {
    let store = PgStore::new(pool);
    let first = planned(Some("one"));
    let mut second = planned(None);
    second.created_at = first.created_at - chrono::Duration::seconds(5);
    second.updated_at = second.created_at;
    store
        .reserve_delivery("one", "issues")
        .await
        .expect("claim");
    store.create_run(&first).await.expect("first");
    store.create_run(&second).await.expect("second");

    let loaded = store.get(first.id).await.expect("get").expect("present");
    assert_eq!(loaded, first);
    assert_eq!(
        loaded.plan_hash.as_deref(),
        first.plan.as_ref().map(Plan::content_hash).as_deref()
    );
    let by_delivery = store
        .get_by_delivery("one")
        .await
        .expect("delivery")
        .expect("run");
    assert_eq!(by_delivery, first);
    let listed = store.list().await.expect("list");
    assert_eq!(listed[0].id, first.id);
    assert_eq!(listed[1].id, second.id);
}

#[sqlx::test]
async fn a_stale_version_does_not_overwrite_and_keeps_pr_url(pool: sqlx::PgPool) {
    let store = PgStore::new(pool.clone());
    let run = planned(None);
    store.create_run(&run).await.expect("create");
    sqlx::query("update runs set pr_url = $1, provider = $2 where id = $3")
        .bind("https://github.com/acme/widget/pull/7")
        .bind("stub")
        .bind(run.id)
        .execute(&pool)
        .await
        .expect("annotate");

    let moved = store
        .transition(run.id, run.version, Event::ApprovePlan)
        .await
        .expect("approve");
    assert_eq!(moved.stage, Stage::Implement);
    assert_eq!(moved.version, run.version + 1);

    let stale = store
        .transition(run.id, run.version, Event::Fail)
        .await
        .expect_err("stale");
    assert_eq!(
        stale,
        StoreError::Conflict {
            id: run.id,
            expected_version: run.version,
        }
    );
    let current = store.get(run.id).await.expect("get").expect("present");
    assert_eq!(current.stage, Stage::Implement);
    assert_eq!(current.version, moved.version);

    let pr_url: String = sqlx::query_scalar("select pr_url from runs where id = $1")
        .bind(run.id)
        .fetch_one(&pool)
        .await
        .expect("pr");
    let provider: String = sqlx::query_scalar("select provider from runs where id = $1")
        .bind(run.id)
        .fetch_one(&pool)
        .await
        .expect("provider");
    let model: String = sqlx::query_scalar("select model from runs where id = $1")
        .bind(run.id)
        .fetch_one(&pool)
        .await
        .expect("model");
    assert_eq!(pr_url, "https://github.com/acme/widget/pull/7");
    assert_eq!(provider, "stub");
    assert_eq!(model, "stub-planner-v0");
}

#[sqlx::test]
async fn an_illegal_event_leaves_the_row_unchanged(pool: sqlx::PgPool) {
    let store = PgStore::new(pool);
    let run = planned(None);
    store.create_run(&run).await.expect("create");
    let error = store
        .transition(run.id, run.version, Event::Receive)
        .await
        .expect_err("illegal");
    assert!(matches!(error, StoreError::Transition(_)));
    let current = store.get(run.id).await.expect("get").expect("present");
    assert_eq!(current.stage, Stage::Plan);
    assert_eq!(current.version, run.version);
}

#[sqlx::test]
async fn duplicate_deliveries_insert_once(pool: sqlx::PgPool) {
    let store = PgStore::new(pool.clone());
    let store = Arc::new(store);
    let mut tasks = Vec::with_capacity(50);
    for _ in 0..50 {
        let store = Arc::clone(&store);
        tasks.push(tokio::spawn(async move {
            store
                .reserve_delivery("same", "issues")
                .await
                .expect("reserve")
        }));
    }
    let mut reserved = 0;
    let mut waiting = 0;
    for task in tasks {
        match task.await.expect("join") {
            DeliveryReservation::Reserved => reserved += 1,
            DeliveryReservation::InProgress => waiting += 1,
            DeliveryReservation::Existing(_) => panic!("nothing was stored"),
        }
    }
    assert_eq!(reserved, 1);
    assert_eq!(waiting, 49);

    let run = planned(Some("same"));
    store.create_run(&run).await.expect("create");
    let outcome: String =
        sqlx::query_scalar("select outcome from webhook_deliveries where delivery_id = 'same'")
            .fetch_one(&pool)
            .await
            .expect("outcome");
    assert_eq!(outcome, "planned");
    let rows: i64 = sqlx::query_scalar("select count(*) from webhook_deliveries")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(rows, 1);

    store
        .release_delivery("same")
        .await
        .expect("release leaves a finished claim");
    let still: i64 = sqlx::query_scalar("select count(*) from webhook_deliveries")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(still, 1);
}

#[sqlx::test]
async fn a_provider_failure_releases_the_claim(pool: sqlx::PgPool) {
    struct Failing;
    impl LlmProvider for Failing {
        async fn complete(
            &self,
            _request: &factory_core::CompletionRequest,
        ) -> Result<factory_core::Completion, LlmError> {
            Err(LlmError::new("model unavailable"))
        }
    }

    let store = PgStore::new(pool.clone());
    let failing = Orchestrator::with_store(
        Failing,
        DisabledSandbox,
        FactoryConfig::default(),
        store.clone(),
    );
    let error = failing
        .open_issue(issue(Some("boom")))
        .await
        .expect_err("provider");
    assert_eq!(error.to_string(), "model unavailable");
    let pending: i64 = sqlx::query_scalar("select count(*) from webhook_deliveries")
        .fetch_one(&pool)
        .await
        .expect("deliveries");
    assert_eq!(pending, 0);

    let working = Orchestrator::with_store(
        StubLlm::new(),
        DisabledSandbox,
        FactoryConfig::default(),
        store,
    );
    let opened = working
        .open_issue(issue(Some("boom")))
        .await
        .expect("retry");
    assert!(opened.created);
    assert_eq!(opened.run.stage, Stage::Plan);
    assert_eq!(working.run_count().await.expect("count"), 1);
}

#[sqlx::test]
async fn a_rejected_delivery_is_stored_once(pool: sqlx::PgPool) {
    let store = PgStore::new(pool.clone());
    let orchestrator = Orchestrator::with_store(
        StubLlm::new(),
        DisabledSandbox,
        FactoryConfig::default(),
        store,
    );
    let mut intake = issue(Some("no-label"));
    intake.labels.clear();
    let opened = orchestrator.open_issue(intake).await.expect("open");
    assert_eq!(opened.run.stage, Stage::Rejected);
    assert_eq!(
        opened.run.rejection_reason,
        Some(RejectionReason::MissingTriggerLabel)
    );
    let outcome: String =
        sqlx::query_scalar("select outcome from webhook_deliveries where delivery_id = 'no-label'")
            .fetch_one(&pool)
            .await
            .expect("outcome");
    assert_eq!(outcome, "rejected");
    let again = orchestrator
        .open_issue(issue(Some("no-label")))
        .await
        .expect("replay");
    assert!(!again.created);
    assert_eq!(again.run.id, opened.run.id);
}

#[sqlx::test]
async fn repo_context_round_trips_and_invalid_config_is_failed(pool: sqlx::PgPool) {
    let store = PgStore::new(pool.clone());
    let orchestrator = Orchestrator::with_store(
        StubLlm::new(),
        DisabledSandbox,
        FactoryConfig::default(),
        store,
    );
    let yaml = include_str!("../../../docs/examples/factory.rust.yml");
    let opened = orchestrator
        .open_issue_with_repo(
            issue(Some("configured")),
            RepoSnapshot {
                default_branch: Some("main".to_owned()),
                factory_yml: Some(yaml.to_owned()),
                factory_read_error: None,
                agents_md: Some("Prefer small diffs.\n".to_owned()),
                markers: vec!["Cargo.toml".to_owned()],
            },
        )
        .await
        .expect("open");
    assert_eq!(opened.run.repo.mode, RunMode::Execute);
    let loaded = orchestrator
        .get(opened.run.id)
        .await
        .expect("get")
        .expect("stored");
    assert_eq!(loaded, opened.run);
    assert_eq!(
        loaded
            .repo
            .config
            .as_ref()
            .map(|config| config.image.as_str()),
        Some("rust:1.85")
    );
    assert_eq!(
        loaded.repo.agents_md.as_deref(),
        Some("Prefer small diffs.\n")
    );

    let failed = orchestrator
        .open_issue_with_repo(
            issue(Some("bad-config")),
            RepoSnapshot {
                default_branch: Some("main".to_owned()),
                factory_yml: Some(
                    include_str!("../../../docs/examples/factory.rust.yml")
                        .replace("version: 1", "version: 2"),
                ),
                ..RepoSnapshot::default()
            },
        )
        .await
        .expect("failed open");
    assert_eq!(failed.run.stage, Stage::Failed);
    let again = orchestrator
        .get(failed.run.id)
        .await
        .expect("get")
        .expect("stored");
    assert_eq!(
        again
            .repo
            .config_error
            .as_ref()
            .map(|fault| fault.key.as_str()),
        Some("version")
    );
    let outcome: String = sqlx::query_scalar(
        "select outcome from webhook_deliveries where delivery_id = 'bad-config'",
    )
    .fetch_one(&pool)
    .await
    .expect("outcome");
    assert_eq!(outcome, "failed");
}

#[sqlx::test]
async fn credential_metadata_round_trips_and_a_failed_run_is_stored(pool: sqlx::PgPool) {
    let store = PgStore::new(pool.clone());
    let mut planned = planned(Some("cred"));
    planned.provider_kind = Some(ProviderKind::OpenAi);
    planned.model = Some("gpt-test".to_owned());
    planned.credential_source = Some(CredentialSource::Default);
    store
        .reserve_delivery("cred", "issues")
        .await
        .expect("claim");
    store.create_run(&planned).await.expect("create");
    let loaded = store.get(planned.id).await.expect("get").expect("present");
    assert_eq!(loaded, planned);
    let provider: String = sqlx::query_scalar("select provider from runs where id = $1")
        .bind(planned.id)
        .fetch_one(&pool)
        .await
        .expect("provider");
    let source: String = sqlx::query_scalar("select credential_source from runs where id = $1")
        .bind(planned.id)
        .fetch_one(&pool)
        .await
        .expect("source");
    assert_eq!(provider, "openai");
    assert_eq!(source, "default");

    let mut failed = WorkflowRun::open(issue(Some("miss")));
    failed.apply(Event::Receive).expect("receive");
    failed.apply(Event::Fail).expect("fail");
    failed.provider_kind = Some(ProviderKind::Anthropic);
    failed.model = Some("claude-test".to_owned());
    failed.failure_reason = Some(FailureReason::MissingCredentials);
    failed.failure_comment = Some(
        "Set FACTORY_LLM_KEY__ACME__ANTHROPIC to this installation's language-model API key."
            .to_owned(),
    );
    store
        .reserve_delivery("miss", "issues")
        .await
        .expect("claim");
    store.create_run(&failed).await.expect("create");
    let loaded = store.get(failed.id).await.expect("get").expect("present");
    assert_eq!(loaded, failed);
    let outcome: String =
        sqlx::query_scalar("select outcome from webhook_deliveries where delivery_id = 'miss'")
            .fetch_one(&pool)
            .await
            .expect("outcome");
    assert_eq!(outcome, "failed");
    let comment: String = sqlx::query_scalar("select failure_comment from runs where id = $1")
        .bind(failed.id)
        .fetch_one(&pool)
        .await
        .expect("comment");
    assert!(comment.contains("FACTORY_LLM_KEY__ACME__ANTHROPIC"));
    assert!(!comment.contains("sk-"));
}

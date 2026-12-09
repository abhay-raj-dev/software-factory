//! [`factory_core::RunStore`] backed by the `runs` and `webhook_deliveries` tables.
//!
//! Delivery claims are `INSERT ... ON CONFLICT DO NOTHING`. Stage changes are
//! `UPDATE ... WHERE id = $1 AND version = $2`. Neither holds a transaction
//! across the language-model call.

use chrono::{DateTime, Utc};
use factory_core::{
    CredentialSource, DeliveryReservation, Event, FailureReason, IssueIntake, Plan, ProviderKind,
    RejectionReason, RepoContext, RunStore, Stage, StoreError, Transition, WorkflowRun,
};
use sqlx::postgres::PgPool;
use uuid::Uuid;

macro_rules! selected {
    ($row:expr) => {
        Selected {
            id: $row.id,
            repository: $row.repository,
            issue_number: $row.issue_number,
            issue_title: $row.issue_title,
            issue_body: $row.issue_body,
            issue_labels: $row.issue_labels,
            issue_html_url: $row.issue_html_url,
            stage: $row.stage,
            plan: $row.plan,
            plan_hash: $row.plan_hash,
            rejection_reason: $row.rejection_reason,
            provider: $row.provider,
            model: $row.model,
            credential_source: $row.credential_source,
            failure_reason: $row.failure_reason,
            failure_comment: $row.failure_comment,
            pr_url: $row.pr_url,
            transitions: $row.transitions,
            version: $row.version,
            created_at: $row.created_at,
            updated_at: $row.updated_at,
            delivery_id: $row.delivery_id,
            repo_context: $row.repo_context,
        }
    };
}

/// Postgres [`RunStore`](factory_core::RunStore).
#[derive(Clone)]
pub struct PgStore {
    pub(crate) pool: PgPool,
}

impl PgStore {
    /// Store runs in an existing pool.
    ///
    /// [`PgStore::connect`](crate::PgStore::connect) builds the pool the binary
    /// uses. Tests pass a pool that already points at a migrated database.
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

struct Stored {
    run: WorkflowRun,
    provider: Option<String>,
    pr_url: Option<String>,
}

struct Selected {
    id: Uuid,
    repository: String,
    issue_number: i64,
    issue_title: String,
    issue_body: String,
    issue_labels: serde_json::Value,
    issue_html_url: String,
    stage: String,
    plan: Option<serde_json::Value>,
    plan_hash: Option<String>,
    rejection_reason: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    credential_source: Option<String>,
    failure_reason: Option<String>,
    failure_comment: Option<String>,
    pr_url: Option<String>,
    transitions: serde_json::Value,
    version: i64,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    delivery_id: Option<String>,
    repo_context: serde_json::Value,
}

impl RunStore for PgStore {
    async fn create_run(&self, run: &WorkflowRun) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        insert_run(&mut tx, run, None, None).await?;
        if let Some(delivery_id) = run.delivery_id() {
            attach_delivery(&mut tx, run, delivery_id).await?;
        }
        tx.commit().await.map_err(db)?;
        Ok(())
    }

    async fn get(&self, id: Uuid) -> Result<Option<WorkflowRun>, StoreError> {
        Ok(fetch_run(&self.pool, id).await?.map(|stored| stored.run))
    }

    async fn transition(
        &self,
        id: Uuid,
        expected_version: i64,
        event: Event,
    ) -> Result<WorkflowRun, StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let locked =
            sqlx::query_scalar!(r#"select version from runs where id = $1 for update"#, id,)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        let Some(version) = locked else {
            return Err(StoreError::NotFound { id });
        };
        if version != expected_version {
            return Err(StoreError::Conflict {
                id,
                expected_version,
            });
        }
        let Some(stored) = fetch_run(&mut *tx, id).await? else {
            return Err(StoreError::NotFound { id });
        };
        let mut run = stored.run;
        run.apply(event)?;
        run.version = run.version.saturating_add(1);
        run.updated_at = factory_core::utc_now();
        update_run(
            &mut tx,
            &run,
            stored.provider.as_deref(),
            stored.pr_url.as_deref(),
            expected_version,
        )
        .await?;
        tx.commit().await.map_err(db)?;
        Ok(run)
    }

    async fn list(&self) -> Result<Vec<WorkflowRun>, StoreError> {
        let rows = sqlx::query!(
            r#"
            select
                r.id,
                r.repository,
                r.issue_number,
                r.issue_title,
                r.issue_body,
                r.issue_labels,
                r.issue_html_url,
                r.stage,
                r.plan,
                r.plan_hash,
                r.rejection_reason,
                r.provider,
                r.model,
                r.credential_source,
                r.failure_reason,
                r.failure_comment,
                r.pr_url,
                r.transitions,
                r.version,
                r.created_at,
                r.updated_at,
                r.repo_context,
                d.delivery_id as "delivery_id?"
            from runs r
            left join webhook_deliveries d on d.run_id = r.id
            order by r.created_at desc, r.id desc
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.into_iter()
            .map(|row| decode(selected!(row)).map(|stored| stored.run))
            .collect()
    }

    async fn reserve_delivery(
        &self,
        delivery_id: &str,
        event: &str,
    ) -> Result<DeliveryReservation, StoreError> {
        let received_at = factory_core::utc_now();
        let claimed = sqlx::query_scalar!(
            r#"
            insert into webhook_deliveries (
                delivery_id,
                event,
                received_at,
                run_id,
                outcome,
                actor_login,
                permission_result,
                plan_hash,
                approval_comment_url,
                token_expires_at
            ) values ($1, $2, $3, null, 'pending', null, null, null, null, null)
            on conflict (delivery_id) do nothing
            returning delivery_id
            "#,
            delivery_id,
            event,
            received_at,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        if claimed.is_some() {
            return Ok(DeliveryReservation::Reserved);
        }

        let existing = sqlx::query!(
            r#"select run_id, outcome from webhook_deliveries where delivery_id = $1"#,
            delivery_id,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        let Some(existing) = existing else {
            // The owner released the claim between the conflict and this read.
            return Ok(DeliveryReservation::InProgress);
        };
        let Some(run_id) = existing.run_id else {
            return Ok(DeliveryReservation::InProgress);
        };
        if existing.outcome == "pending" {
            return Ok(DeliveryReservation::InProgress);
        }
        let Some(stored) = fetch_run(&self.pool, run_id).await? else {
            return Err(StoreError::Backend(format!(
                "delivery {delivery_id} points at missing run {run_id}"
            )));
        };
        Ok(DeliveryReservation::Existing(Box::new(stored.run)))
    }

    async fn release_delivery(&self, delivery_id: &str) -> Result<(), StoreError> {
        sqlx::query!(
            r#"
            delete from webhook_deliveries
            where delivery_id = $1
              and outcome = 'pending'
              and run_id is null
            "#,
            delivery_id,
        )
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn get_by_delivery(&self, delivery_id: &str) -> Result<Option<WorkflowRun>, StoreError> {
        let row = sqlx::query!(
            r#"
            select
                r.id,
                r.repository,
                r.issue_number,
                r.issue_title,
                r.issue_body,
                r.issue_labels,
                r.issue_html_url,
                r.stage,
                r.plan,
                r.plan_hash,
                r.rejection_reason,
                r.provider,
                r.model,
                r.credential_source,
                r.failure_reason,
                r.failure_comment,
                r.pr_url,
                r.transitions,
                r.version,
                r.created_at,
                r.updated_at,
                r.repo_context,
                d.delivery_id as "delivery_id?"
            from runs r
            join webhook_deliveries d on d.run_id = r.id
            where d.delivery_id = $1
            "#,
            delivery_id,
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        row.map(|row| decode(selected!(row)).map(|stored| stored.run))
            .transpose()
    }
}

async fn insert_run(
    tx: &mut sqlx::PgConnection,
    run: &WorkflowRun,
    provider: Option<&str>,
    pr_url: Option<&str>,
) -> Result<(), StoreError> {
    let issue_number = i64::try_from(run.issue.number)
        .map_err(|_| StoreError::Backend("issue number does not fit in bigint".to_owned()))?;
    let labels = serde_json::to_value(&run.issue.labels).map_err(json_error)?;
    let plan = match &run.plan {
        Some(plan) => Some(serde_json::to_value(plan).map_err(json_error)?),
        None => None,
    };
    let transitions = serde_json::to_value(&run.history).map_err(json_error)?;
    let repo_context = serde_json::to_value(&run.repo).map_err(json_error)?;
    let model = model_column(run);
    let stage = run.stage.as_str();
    let rejection = run.rejection_reason.map(RejectionReason::as_str);
    let provider = provider_column(run, provider);
    let credential_source = run.credential_source.map(CredentialSource::as_str);
    let failure_reason = run.failure_reason.map(FailureReason::as_str);
    let failure_comment = run.failure_comment.as_deref();
    sqlx::query!(
        r#"
        insert into runs (
            id,
            repository,
            issue_number,
            issue_title,
            issue_body,
            issue_labels,
            issue_html_url,
            stage,
            plan,
            plan_hash,
            rejection_reason,
            provider,
            model,
            pr_url,
            transitions,
            version,
            created_at,
            updated_at,
            credential_source,
            failure_reason,
            failure_comment,
            repo_context
        ) values (
            $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18,
            $19, $20, $21, $22
        )
        "#,
        run.id,
        run.issue.repository,
        issue_number,
        run.issue.title,
        run.issue.body,
        labels,
        run.issue.html_url,
        stage,
        plan,
        run.plan_hash,
        rejection,
        provider,
        model,
        pr_url,
        transitions,
        run.version,
        run.created_at,
        run.updated_at,
        credential_source,
        failure_reason,
        failure_comment,
        repo_context,
    )
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    Ok(())
}

async fn update_run(
    tx: &mut sqlx::PgConnection,
    run: &WorkflowRun,
    provider: Option<&str>,
    pr_url: Option<&str>,
    expected_version: i64,
) -> Result<(), StoreError> {
    let plan = match &run.plan {
        Some(plan) => Some(serde_json::to_value(plan).map_err(json_error)?),
        None => None,
    };
    let transitions = serde_json::to_value(&run.history).map_err(json_error)?;
    let model = model_column(run);
    let stage = run.stage.as_str();
    let rejection = run.rejection_reason.map(RejectionReason::as_str);
    let provider = provider_column(run, provider);
    let credential_source = run.credential_source.map(CredentialSource::as_str);
    let failure_reason = run.failure_reason.map(FailureReason::as_str);
    let failure_comment = run.failure_comment.as_deref();
    let result = sqlx::query!(
        r#"
        update runs
        set
            stage = $3,
            plan = $4,
            plan_hash = $5,
            rejection_reason = $6,
            provider = $7,
            model = $8,
            pr_url = $9,
            transitions = $10,
            version = version + 1,
            updated_at = $11,
            credential_source = $12,
            failure_reason = $13,
            failure_comment = $14
        where id = $1 and version = $2
        "#,
        run.id,
        expected_version,
        stage,
        plan,
        run.plan_hash,
        rejection,
        provider,
        model,
        pr_url,
        transitions,
        run.updated_at,
        credential_source,
        failure_reason,
        failure_comment,
    )
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    if result.rows_affected() != 1 {
        return Err(StoreError::Conflict {
            id: run.id,
            expected_version,
        });
    }
    Ok(())
}

async fn attach_delivery(
    tx: &mut sqlx::PgConnection,
    run: &WorkflowRun,
    delivery_id: &str,
) -> Result<(), StoreError> {
    let outcome = match run.stage {
        Stage::Rejected => "rejected",
        Stage::Failed => "failed",
        // Intake stores a plan, a rejection, a config failure, or a credential failure.
        // Later stages do not rewrite this.
        _ => "planned",
    };
    let attached = sqlx::query_scalar!(
        r#"
        insert into webhook_deliveries (
            delivery_id,
            event,
            received_at,
            run_id,
            outcome,
            actor_login,
            permission_result,
            plan_hash,
            approval_comment_url,
            token_expires_at
        ) values ($1, 'issues', $2, $3, $4, null, null, $5, null, null)
        on conflict (delivery_id) do update
        set
            run_id = excluded.run_id,
            outcome = excluded.outcome,
            plan_hash = excluded.plan_hash
        where webhook_deliveries.outcome = 'pending'
          and webhook_deliveries.run_id is null
        returning delivery_id
        "#,
        delivery_id,
        run.created_at,
        run.id,
        outcome,
        run.plan_hash,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    if attached.is_some() {
        return Ok(());
    }
    let owner = sqlx::query_scalar!(
        r#"select run_id from webhook_deliveries where delivery_id = $1"#,
        delivery_id,
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    match owner.flatten() {
        Some(run_id) => Err(StoreError::DeliveryTaken {
            delivery_id: delivery_id.to_owned(),
            run_id,
        }),
        None => Err(StoreError::Backend(format!(
            "delivery {delivery_id} could not be attached"
        ))),
    }
}

async fn fetch_run<'c, E>(executor: E, id: Uuid) -> Result<Option<Stored>, StoreError>
where
    E: sqlx::PgExecutor<'c>,
{
    let row = sqlx::query!(
        r#"
        select
            r.id,
            r.repository,
            r.issue_number,
            r.issue_title,
            r.issue_body,
            r.issue_labels,
            r.issue_html_url,
            r.stage,
            r.plan,
            r.plan_hash,
            r.rejection_reason,
            r.provider,
            r.model,
            r.credential_source,
            r.failure_reason,
            r.failure_comment,
            r.pr_url,
            r.transitions,
            r.version,
            r.created_at,
            r.updated_at,
            r.repo_context,
            d.delivery_id as "delivery_id?"
        from runs r
        left join webhook_deliveries d on d.run_id = r.id
        where r.id = $1
        "#,
        id,
    )
    .fetch_optional(executor)
    .await
    .map_err(db)?;
    row.map(|row| decode(selected!(row))).transpose()
}

fn decode(selected: Selected) -> Result<Stored, StoreError> {
    let stage = Stage::parse(&selected.stage)
        .ok_or_else(|| StoreError::Backend(format!("unknown stage {}", selected.stage)))?;
    let rejection_reason = selected
        .rejection_reason
        .map(|value| {
            RejectionReason::parse(&value)
                .ok_or_else(|| StoreError::Backend(format!("unknown rejection reason {value}")))
        })
        .transpose()?;
    let credential_source = selected
        .credential_source
        .map(|value| {
            CredentialSource::parse(&value)
                .ok_or_else(|| StoreError::Backend(format!("unknown credential source {value}")))
        })
        .transpose()?;
    let failure_reason = selected
        .failure_reason
        .map(|value| {
            FailureReason::parse(&value)
                .ok_or_else(|| StoreError::Backend(format!("unknown failure reason {value}")))
        })
        .transpose()?;
    let provider_kind = selected.provider.as_deref().and_then(ProviderKind::parse);
    let labels: Vec<String> = serde_json::from_value(selected.issue_labels).map_err(json_error)?;
    let plan: Option<Plan> = selected
        .plan
        .map(serde_json::from_value)
        .transpose()
        .map_err(json_error)?;
    let history: Vec<Transition> =
        serde_json::from_value(selected.transitions).map_err(json_error)?;
    let repo: RepoContext = serde_json::from_value(selected.repo_context).map_err(json_error)?;
    let number = u64::try_from(selected.issue_number)
        .map_err(|_| StoreError::Backend("issue number is negative".to_owned()))?;
    let run = WorkflowRun {
        id: selected.id,
        stage,
        issue: IssueIntake {
            repository: selected.repository,
            number,
            title: selected.issue_title,
            body: selected.issue_body,
            labels,
            html_url: selected.issue_html_url,
            delivery_id: selected.delivery_id,
        },
        plan,
        plan_hash: selected.plan_hash,
        rejection_reason,
        provider_kind,
        model: selected.model,
        credential_source,
        failure_reason,
        failure_comment: selected.failure_comment,
        version: selected.version,
        history,
        created_at: selected.created_at,
        updated_at: selected.updated_at,
        repo,
    };
    Ok(Stored {
        run,
        provider: selected.provider,
        pr_url: selected.pr_url,
    })
}

/// Prefer the domain's provider kind. An unknown column value (the store test
/// writes `stub`) is preserved across a transition that does not set a kind.
fn provider_column<'a>(run: &'a WorkflowRun, preserved: Option<&'a str>) -> Option<&'a str> {
    match run.provider_kind {
        Some(kind) => Some(kind.as_str()),
        None => preserved,
    }
}

fn model_column(run: &WorkflowRun) -> Option<&str> {
    run.model
        .as_deref()
        .or_else(|| run.plan.as_ref().map(|plan| plan.model.as_str()))
}

fn db(error: sqlx::Error) -> StoreError {
    StoreError::Backend(error.to_string())
}

fn json_error(error: serde_json::Error) -> StoreError {
    StoreError::Backend(error.to_string())
}

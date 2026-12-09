-- Which credential matched, and why a run failed for credentials.
--
-- The key itself is never stored. credential_source names the match
-- (installation, default, or demo). failure_comment is the one-line operator
-- message and must not contain a key.
-- run_events (issue #4) and run_jobs (issue #12) are not created here.

alter table runs
    add column credential_source text,
    add column failure_reason text,
    add column failure_comment text;

alter table runs
    add constraint runs_credential_source_known check (
        credential_source is null
        or credential_source in ('installation', 'default', 'demo')
    ),
    add constraint runs_failure_reason_known check (
        failure_reason is null
        or failure_reason in ('missing_credentials', 'demo_credentials')
    );

alter table webhook_deliveries
    drop constraint webhook_deliveries_outcome_known;

alter table webhook_deliveries
    add constraint webhook_deliveries_outcome_known check (
        outcome in ('pending', 'planned', 'rejected', 'failed')
    );

comment on column runs.provider is
    'Provider kind (openai, anthropic, openai_compat). Not a key.';
comment on column runs.model is
    'Model id recorded for the run. Not a key.';
comment on column runs.credential_source is
    'Which key matched: installation, default, or demo. The key is not stored.';
comment on column runs.failure_reason is
    'Why a failed run stopped: missing_credentials or demo_credentials.';
comment on column runs.failure_comment is
    'One-line operator message. Must not contain a key.';

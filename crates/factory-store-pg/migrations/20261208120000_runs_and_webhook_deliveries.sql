-- Runs and webhook deliveries.
--
-- v1 is self-hosted and single-tenant (decision D1). The application connects
-- as the database owner, so row level security is not enabled: there is no
-- second tenant to hide rows from. Do not store secrets here. Installation
-- tokens, LLM keys, and sandbox environment values stay out of these tables.
-- `token_expires_at` is only the expiry instant.
--
-- `run_events` (issue #4) and `run_jobs` (issue #12) are not created here.
-- `runs.transitions` keeps the accepted edges so GET /v1/runs/{id} still
-- returns them after a restart. Issue #4 moves that list into run_events.

create table runs (
    id uuid primary key,
    repository text not null,
    issue_number bigint not null,
    issue_title text not null,
    issue_body text not null,
    issue_labels jsonb not null,
    issue_html_url text not null,
    stage text not null,
    plan jsonb,
    plan_hash text,
    rejection_reason text,
    provider text,
    model text,
    pr_url text,
    transitions jsonb not null,
    version bigint not null,
    created_at timestamptz not null,
    updated_at timestamptz not null,
    constraint runs_issue_number_positive check (issue_number > 0),
    constraint runs_version_positive check (version > 0),
    constraint runs_updated_at_not_before_created check (updated_at >= created_at),
    constraint runs_stage_known check (
        stage in (
            'intake',
            'triage',
            'plan',
            'implement',
            'test',
            'review',
            'done',
            'rejected',
            'failed'
        )
    ),
    constraint runs_rejection_reason_known check (
        rejection_reason is null
        or rejection_reason in ('missing_trigger_label')
    ),
    constraint runs_plan_hash_hex check (
        plan_hash is null or plan_hash ~ '^[0-9a-f]{64}$'
    ),
    constraint runs_issue_labels_array check (jsonb_typeof(issue_labels) = 'array'),
    constraint runs_plan_object check (plan is null or jsonb_typeof(plan) = 'object'),
    constraint runs_transitions_array check (jsonb_typeof(transitions) = 'array')
);

comment on table runs is
    'One factory attempt to take a GitHub issue through the SDLC.';
comment on column runs.transitions is
    'Accepted stage edges. Issue #4 moves this timeline to run_events.';
comment on column runs.plan_hash is
    'SHA-256 hex of the canonical plan JSON. Not a secret.';
comment on column runs.version is
    'Optimistic concurrency token. Writers must match it in WHERE.';

create index runs_created_at_id_idx on runs (created_at desc, id desc);

create table webhook_deliveries (
    delivery_id text primary key,
    event text not null,
    received_at timestamptz not null,
    run_id uuid,
    outcome text not null,
    actor_login text,
    permission_result text,
    plan_hash text,
    approval_comment_url text,
    token_expires_at timestamptz,
    constraint webhook_deliveries_delivery_id_length check (
        char_length(delivery_id) between 1 and 200
    ),
    constraint webhook_deliveries_event_length check (char_length(event) between 1 and 100),
    constraint webhook_deliveries_run_id_fkey
        foreign key (run_id) references runs (id),
    constraint webhook_deliveries_outcome_known check (
        outcome in ('pending', 'planned', 'rejected')
    ),
    constraint webhook_deliveries_pending_has_no_run check (
        (outcome = 'pending' and run_id is null)
        or (outcome <> 'pending' and run_id is not null)
    ),
    constraint webhook_deliveries_plan_hash_hex check (
        plan_hash is null or plan_hash ~ '^[0-9a-f]{64}$'
    )
);

comment on table webhook_deliveries is
    'One inbound webhook delivery. The primary key makes a redelivery a no-op.';
comment on column webhook_deliveries.actor_login is
    'GitHub login recorded for a later audit. Unused until comment commands exist.';
comment on column webhook_deliveries.permission_result is
    'Result of the permission check. Unused until comment commands exist.';
comment on column webhook_deliveries.approval_comment_url is
    'URL of the approval comment. Unused until plan approval exists.';
comment on column webhook_deliveries.token_expires_at is
    'When a GitHub installation token would expire. The token itself is never stored.';

-- One delivery per run. Also the index Postgres does not create for the foreign key.
create unique index webhook_deliveries_run_id_key
    on webhook_deliveries (run_id)
    where run_id is not null;

-- Resolved per-repo config from the default branch (issue #15).
--
-- The GitHub App reads `.github/factory.yml` and `AGENTS.md`. The core stores
-- the resolved document here. It is not a secret. `run_events` (issue #4)
-- and `run_jobs` (issue #12) are still not created.

alter table runs
    add column repo_context jsonb not null default '{"mode":"plan_only"}'::jsonb;

alter table runs
    add constraint runs_repo_context_object
    check (jsonb_typeof(repo_context) = 'object');

comment on column runs.repo_context is
    'Resolved .github/factory.yml, plan-only mode, AGENTS.md excerpt, and intake comment. Not a secret.';

alter table webhook_deliveries drop constraint webhook_deliveries_outcome_known;

alter table webhook_deliveries
    add constraint webhook_deliveries_outcome_known
    check (outcome in ('pending', 'planned', 'rejected', 'failed'));

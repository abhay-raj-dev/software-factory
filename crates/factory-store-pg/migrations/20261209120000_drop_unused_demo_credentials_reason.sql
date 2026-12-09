-- demo_credentials was reserved and never written. Keep the check aligned
-- with the only failure reason the application stores.
-- run_events (issue #4) and run_jobs (issue #12) are not created here.

alter table runs drop constraint runs_failure_reason_known;

alter table runs
    add constraint runs_failure_reason_known check (
        failure_reason is null
        or failure_reason in ('missing_credentials')
    );

comment on column runs.failure_reason is
    'Why a failed run stopped. The only stored reason is missing_credentials.';

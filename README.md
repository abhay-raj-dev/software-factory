# Software Factory

[![CI](https://github.com/abhay-raj-dev/software-factory/actions/workflows/ci.yml/badge.svg)](https://github.com/abhay-raj-dev/software-factory/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Software Factory is an open-source SDLC agent. It takes a GitHub issue from triage through a plan, code changes, tests, and a pull request. A Rust workflow engine owns the stages. A TypeScript GitHub App receives webhooks and talks to that engine over HTTP.

This repository is the scaffold: the domain model, the state machine, a health check, and one path that runs end to end. Label a GitHub issue `factory` and the app asks the core for a plan, then posts that plan as an issue comment. The plan is a placeholder. No model is called, no command runs, and no pull request is opened.

## Architecture

```mermaid
flowchart LR
  GH[GitHub issue labeled factory]
  APP[GitHub App]
  API[factory-server]
  CORE[factory-core]
  LLM[LlmProvider]
  BOX[Sandbox]

  GH -->|issues.labeled webhook| APP
  APP -->|POST /v1/runs| API
  API --> CORE
  CORE --> STORE[(RunStore)]
  CORE --> LLM
  CORE -.-> BOX
  API -->|plan JSON| APP
  APP -->|issue comment| GH
```

```mermaid
sequenceDiagram
  participant GH as GitHub
  participant App as GitHub App
  participant API as factory-server
  participant Core as Orchestrator

  GH->>App: issues.labeled (factory)
  App->>App: verify X-Hub-Signature-256
  App->>API: POST /v1/runs
  API->>Core: open_issue
  Core->>Core: intake, triage, plan
  Core-->>API: WorkflowRun and placeholder plan
  API-->>App: 201 Run
  App->>GH: issues.createComment
  App-->>GH: 200
```

The state machine is exhaustive. Adding a stage or an event fails compilation until the new edge is written down.

```mermaid
stateDiagram-v2
  [*] --> Intake
  Intake --> Triage: receive
  Triage --> Plan: accept
  Triage --> Rejected: reject
  Plan --> Implement: approve_plan
  Implement --> Test: start_tests
  Test --> Review: tests_passed
  Test --> Implement: tests_failed
  Review --> Done: approve
  Review --> Implement: request_changes
```

`fail` moves any non-terminal stage to `Failed`. `Done`, `Rejected`, and `Failed` accept nothing further.

### Layout

```
crates/factory-core       Workflow engine: stages, runs, LlmProvider, Sandbox, RunStore
crates/factory-store-pg   Postgres RunStore and sqlx migrations
crates/factory-server     HTTP API. No tool endpoint.
apps/github-app           GitHub App. Verifies webhooks and posts the plan comment.
fixtures/                 Sample POST /v1/runs body
scripts/smoke.sh          Both processes, one signed webhook
docker-compose.yml        Local Postgres
```

`LlmProvider` is the model port. The server wires `StubLlm`, which writes a deterministic summary and records the model id `stub-planner-v0`. The four plan steps are fixed until a provider returns structured output.

Set `FACTORY_LLM_PROVIDER` when a real provider should be selected. The server then resolves a key before planning, records `provider_kind`, `model`, and `credential_source` on the run, and drops the key. Keys belong in `.env.llm`, which only `factory-server` loads. The GitHub App loads the shared `.env` and must not see them. The plan text is still the stub until the HTTP client exists. A missing key fails the run with `missing_credentials` and a one-line comment that names the variable to set. That failure does not keep the webhook delivery, so redelivering after the key is set plans the issue. `FACTORY_DEMO_MODE` is separate from `FACTORY_DRY_RUN`: demo mode may use the demo key for the plan stage only.

`Sandbox` is the tool port. `DisabledSandbox` refuses every command. `Orchestrator::run_tool` is the in-process seam for a later implement stage. The HTTP API does not expose it.

Webhooks are verified with `@octokit/webhooks`. Comments use `@octokit/rest` with GitHub App installation auth from `@octokit/auth-app`. The decision of what to do with a label lives in `handleLabeledIssue`, which the tests call directly.

A repeated webhook delivery id returns the same run and does not call the stub model again, except a missing-key failure, which releases the delivery so a redelivery can retry. The claim is taken before the model call, so two overlapping requests with the same id share one plan. `FACTORY_STORE=memory` keeps that state in the process and drops it on exit. `FACTORY_STORE=postgres` (or an unset store with `DATABASE_URL`) writes runs and webhook deliveries to Postgres. The delivery primary key plus `INSERT ... ON CONFLICT DO NOTHING` makes the claim atomic. Stage changes use `UPDATE ... WHERE id = $1 AND version = $2`, and a stale version is rejected.

## Local development

Install Rust stable (1.94 or newer; `rustup` will read `rust-toolchain.toml`) and Node.js 22 or newer. `sqlx` 0.9 requires 1.94.

```bash
git clone https://github.com/abhay-raj-dev/software-factory.git
cd software-factory
cp .env.example .env
cp .env.llm.example .env.llm
```

### Core

From the repository root:

```bash
cargo run -p factory-server
```

The server listens on `127.0.0.1:8080`. It loads `.env.llm` and then `.env` from the current directory when those files exist. A variable already set in the environment is left as it is, and a key in `.env.llm` is not replaced by the shared `.env`. An empty `FACTORY_API_TOKEN` leaves the API open and logs a warning. That is the local default. The example `.env` sets `FACTORY_STORE=memory`, so a copied file starts without Postgres and logs that runs will be discarded on exit.

To keep runs across a restart:

```bash
docker compose up -d
```

Then set `FACTORY_STORE=postgres`, `DATABASE_URL=postgres://factory:factory@127.0.0.1:5432/factory`, and `FACTORY_MIGRATE_ON_START=true`. The compose password is a local default. Migrations run at startup only when that flag is on. The JSON for `POST /v1/runs` and `GET /v1/runs/{id}` is unchanged.

```bash
curl -s http://127.0.0.1:8080/health
curl -s -X POST http://127.0.0.1:8080/v1/runs \
  -H 'content-type: application/json' \
  -d @fixtures/create-run.json
```

Health:

```json
{ "status": "ok", "service": "factory-server", "version": "0.1.0" }
```

A labeled issue comes back as `201` with `stage` `plan`, a `plan.summary`, four `plan.steps`, and a `Location` header. Posting the same `delivery_id` again returns `200` and the same run id.

### GitHub App and the dry-run comment

In a second terminal:

```bash
npm --prefix apps/github-app ci
npm --prefix apps/github-app run dev
```

`npm run dev` reads `../../.env`, so the copy at the repository root is the one that counts. The app listens on `127.0.0.1:3000`.

In a third terminal:

```bash
npm --prefix apps/github-app run demo
```

The demo signs `apps/github-app/fixtures/issues.labeled.json` with `GITHUB_WEBHOOK_SECRET` and posts it to `/api/github/webhooks`. With `FACTORY_DRY_RUN=true` (the example default) the app process prints the plan comment instead of calling GitHub. You should see a `Software Factory plan` banner in the `npm run dev` terminal.

`make smoke` does this without a checked-in `.env`: it builds the server, starts both processes on free ports, sends the webhook with a bearer token, and checks the comment text.

## Register a GitHub App

Do this when you want the comment to land on a real issue. Until then, dry-run is enough.

1. Open **GitHub → Settings → Developer settings → GitHub Apps → New GitHub App**.
2. **GitHub App name:** something unique, for example `software-factory-yourname`.
3. **Homepage URL:** `https://github.com/abhay-raj-dev/software-factory`.
4. **Webhook URL:** a public URL that forwards to `http://127.0.0.1:3000/api/github/webhooks`. For a laptop, create a channel at [smee.io](https://smee.io) and run:

   ```bash
   npx --yes smee-client \
     --url https://smee.io/YOUR_CHANNEL \
     --target http://127.0.0.1:3000/api/github/webhooks
   ```

   Use the smee URL as the app's webhook URL. Webhook delivery is `POST /api/github/webhooks`.
5. **Webhook secret:** generate one and set `GITHUB_WEBHOOK_SECRET` in `.env`. Do not reuse `dev-only-change-me` once the URL is public.
6. **Repository permissions:**
   - Issues: Read and write (read the issue, post the plan)
   - Metadata: Read (GitHub requires this)
   - Contents: Read and write, and Pull requests: Read and write, when you start the later implement and pull-request stages. They are unused today.
7. **Subscribe to events:** Issues.
8. **Where can this GitHub App be installed:** Only on this account, while you are developing.
9. Create the app. Copy the **App ID** into `GITHUB_APP_ID`. Generate a private key, save the `.pem` outside git, and set `GITHUB_APP_PRIVATE_KEY_PATH` to its absolute path. `*.pem` is gitignored.
10. Install the app on a repository you can label.
11. Set `FACTORY_DRY_RUN=false`, restart `npm run dev`, and keep the core running. If you set `FACTORY_API_TOKEN`, set the same value in `.env` for both processes.
12. On an issue in the installed repository, add the label `factory`.

The app verifies the signature, reads `.github/factory.yml` and `AGENTS.md` from the repository **default branch** (never from a pull request head), `POST`s that snapshot with the issue to the core, and comments with the placeholder plan. The label match is exact and case-sensitive. `Factory` does not trigger. Dry-run does not call GitHub, so the demo run is plan-only.

## Repository config

Executable settings live in [`.github/factory.yml`](docs/factory-config.md) on the default branch. The published contract is [`schema/factory-config.schema.json`](schema/factory-config.schema.json). Examples for Rust, Node, and Python are in [docs/factory-config.md](docs/factory-config.md).

A missing file does not refuse the run. The run is plan-only: a plan is still posted, the comment explains how to add the file, and the sandbox is not started. An invalid file fails the run at intake. The comment names the offending key. `AGENTS.md` on the same branch is truncated and added to the planning prompt. It is not executed.

Commands outside `allowed_commands` are refused before the sandbox starts.

## Configuration

| Variable | Process | Default | Purpose |
| --- | --- | --- | --- |
| `FACTORY_BIND` | server | `127.0.0.1:8080` | Listen address |
| `FACTORY_TRIGGER_LABEL` | both | `factory` | Label that triage accepts |
| `FACTORY_API_TOKEN` | both | empty | Bearer token for `/v1/*`. Empty means open, for localhost only. |
| `FACTORY_STORE` | server |  | `memory` or `postgres`. Unset uses Postgres when `DATABASE_URL` is set, and refuses to start otherwise. |
| `DATABASE_URL` | server |  | Postgres URL. Required unless `FACTORY_STORE=memory`. |
| `FACTORY_MIGRATE_ON_START` | server | off | `true`, `1`, or `yes` applies sqlx migrations before serving. |
| `FACTORY_LLM_PROVIDER` | server | unset | `openai`, `anthropic`, or `openai_compat`. Unset keeps the stub planner and reads no key. |
| `FACTORY_LLM_MODEL` | server |  | Model id. Required when a provider is set. Recorded on the run. |
| `FACTORY_LLM_BASE_URL` | server |  | Required for `openai_compat`. Optional for the other kinds. Not logged. |
| `FACTORY_DEMO_MODE` | server | off | `true`, `1`, or `yes` allows the demo key in `.env.llm` as the last resort, for the plan stage only. |
| `FACTORY_LLM_KEY__<OWNER>__<PROVIDER>` | server, `.env.llm` only |  | Installation key. `<OWNER>` is the GitHub owner, uppercased, with other characters turned into `_`. `<PROVIDER>` is `OPENAI`, `ANTHROPIC`, or `OPENAI_COMPAT`. |
| `FACTORY_LLM_KEY__DEFAULT__<PROVIDER>` | server, `.env.llm` only |  | Used when the installation variable is unset. |
| `FACTORY_DEMO_LLM_KEY` | server, `.env.llm` only |  | Shared demo key. Ignored unless `FACTORY_DEMO_MODE` is on. Refused after the plan stage. |
| `RUST_LOG` | server | `info` | Tracing filter |
| `SQLX_OFFLINE` | build |  | `true` compiles `query!` from the committed `.sqlx` data and does not open a database. |
| `GITHUB_APP_HOST` | app | `127.0.0.1` | Listen host |
| `GITHUB_APP_PORT` | app | `3000` | Listen port |
| `GITHUB_WEBHOOK_SECRET` | app | required | Verifies `X-Hub-Signature-256` |
| `FACTORY_API_URL` | app | `http://127.0.0.1:8080` | Core origin |
| `FACTORY_DRY_RUN` | app | `true` when app id or key is missing | Print the comment instead of posting it |
| `GITHUB_APP_ID` | app | empty | Required when dry-run is false |
| `GITHUB_APP_PRIVATE_KEY_PATH` | app | empty | PEM file. Relative paths use the app working directory, `apps/github-app`. |
| `GITHUB_APP_PRIVATE_KEY` | app | empty | Inline PEM. Used instead of the path when set. |

`/health` on the core stays open when the token is set. `/v1/runs` returns `401` without `Authorization: Bearer <token>`.

## HTTP API

`GET /health`

`POST /v1/runs`

```json
{
  "repository": "acme/widget",
  "delivery_id": "optional-idempotency-key",
  "issue": {
    "number": 42,
    "title": "Add a health endpoint",
    "body": "Expose GET /health.",
    "labels": ["factory"],
    "html_url": "https://github.com/acme/widget/issues/42"
  }
}
```

`201` creates a run. `200` returns the run already stored for that `delivery_id`. The body looks like:

```json
{
  "id": "7c1b0c5e-2a4a-4e0e-9f4a-6b8e1d2c3a40",
  "stage": "plan",
  "repository": "acme/widget",
  "issue_number": 42,
  "delivery_id": "optional-idempotency-key",
  "plan": {
    "summary": "Plan GitHub issue #42 in acme/widget: Add a health endpoint\n\nThis is a placeholder produced by `stub-planner-v0` because no language-model provider is configured yet.",
    "steps": [
      "Confirm acceptance criteria from the issue body.",
      "Draft the code change on a feature branch.",
      "Run the project test suite inside the sandbox.",
      "Open a pull request that references the issue."
    ],
    "model": "stub-planner-v0"
  },
  "rejection_reason": null,
  "mode": "plan_only",
  "default_branch": null,
  "repo_config": null,
  "agents_md": null,
  "config_error": null,
  "intake_comment": "This run is plan-only: no .github/factory.yml was found, so the sandbox was not started.",
  "provider_kind": null,
  "model": "stub-planner-v0",
  "credential_source": null,
  "failure_reason": null,
  "failure_comment": null,
  "transitions": [
    { "from": "intake", "to": "triage", "event": "receive", "at": "2026-01-01T00:00:00Z" },
    { "from": "triage", "to": "plan", "event": "accept", "at": "2026-01-01T00:00:01Z" }
  ],
  "created_at": "2026-01-01T00:00:00Z"
}
```

An issue without the trigger label is still `201`, with `stage` `rejected`, `rejection_reason` `missing_trigger_label`, and `plan` `null`. Validation failures are `400`:

```json
{ "error": "invalid_request", "message": "repository must be owner/name with no spaces" }
```

`GET /v1/runs/{id}` returns the stored run, or `404`.

Request bodies are limited to 1 MiB.

## Tests

```bash
make ci
make smoke
```

`make ci` is what GitHub Actions runs, split into a Rust job and a GitHub App job. A third job runs `scripts/smoke.sh`.

- Rust: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, then `cargo sqlx prepare --check --workspace` against Postgres
- GitHub App: `npm run lint`, `npm run typecheck`, `npm test` (ESLint, `tsc`, Vitest)

`cargo test` includes the Postgres store. Start the database and export the URL first:

```bash
docker compose up -d
export DATABASE_URL=postgres://factory:factory@127.0.0.1:5432/factory
export SQLX_OFFLINE=true
cargo test --workspace
```

`SQLX_OFFLINE=true` uses the committed `.sqlx` metadata. Regenerating it needs a migrated database and `SQLX_OFFLINE` unset:

```bash
cargo sqlx migrate run --source crates/factory-store-pg/migrations
cargo sqlx prepare --workspace
```

`make smoke` sets `FACTORY_STORE=memory` and does not need Postgres.

## Roadmap

1. **Scaffold.** This tree. State machine, stub plan, webhook, comment, CI.
2. **Persistence.** Runs and webhook deliveries are stored in Postgres. A delivery id is claimed once, and a stale run version does not overwrite. The event timeline is still on the run; `run_events` is a later step.
3. **Model providers.** Credential resolution and the provider registry are in place. The HTTP clients behind `LlmProvider` are next, and they replace the stub plan text.
4. **Plan approval.** A comment command such as `/factory approve` applies `approve_plan` and moves the run to `Implement`.
5. **Sandbox.** Run git, formatters, and tests in a worktree inside a container or a Dagger pipeline. The factory host stays off limits, and the HTTP API still has no tool route.
6. **Implement.** Branch, edit, and commit from the approved plan.
7. **Pull request.** Open the PR, link the run, and answer review comments. `request_changes` returns the run to `Implement`.
8. **Trace the run.** Carry the GitHub delivery id through logs so one issue can be followed from webhook to comment.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)

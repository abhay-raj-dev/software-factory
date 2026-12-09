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
apps/github-app/app.yml   Least-privilege GitHub App manifest
docs/permissions.md       Permission and event tables for that manifest
fixtures/                 Sample POST /v1/runs body
scripts/smoke.sh          Both processes, one signed webhook
docker-compose.yml        Local Postgres
```

`LlmProvider` is the model port. The server wires `StubLlm`, which writes a deterministic summary and records the model id `stub-planner-v0`. The four plan steps are fixed until a provider returns structured output.

`Sandbox` is the tool port. `DisabledSandbox` refuses every command. `Orchestrator::run_tool` is the in-process seam for a later implement stage. The HTTP API does not expose it.

Webhooks are verified with `@octokit/webhooks`. Comments use `@octokit/rest` with GitHub App installation auth from `@octokit/auth-app`. The decision of what to do with a label lives in `handleLabeledIssue`, which the tests call directly.

A repeated webhook delivery id returns the same run and does not call the stub model again. The claim is taken before the model call, so two overlapping requests with the same id share one plan. `FACTORY_STORE=memory` keeps that state in the process and drops it on exit. `FACTORY_STORE=postgres` (or an unset store with `DATABASE_URL`) writes runs and webhook deliveries to Postgres. The delivery primary key plus `INSERT ... ON CONFLICT DO NOTHING` makes the claim atomic. Stage changes use `UPDATE ... WHERE id = $1 AND version = $2`, and a stale version is rejected.

## Local development

Install Rust stable (1.94 or newer; `rustup` will read `rust-toolchain.toml`) and Node.js 22 or newer. `sqlx` 0.9 requires 1.94.

```bash
git clone https://github.com/abhay-raj-dev/software-factory.git
cd software-factory
cp .env.example .env
```

### Core

From the repository root:

```bash
cargo run -p factory-server
```

The server listens on `127.0.0.1:8080`. It loads `.env` from the current directory when that file exists. An empty `FACTORY_API_TOKEN` leaves the API open and logs a warning. That is the local default. The example `.env` sets `FACTORY_STORE=memory`, so a copied file starts without Postgres and logs that runs will be discarded on exit.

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

The manifest in [`apps/github-app/app.yml`](apps/github-app/app.yml) is the grant. Setup registers that grant, then writes `GITHUB_APP_ID`, `GITHUB_WEBHOOK_SECRET`, and `GITHUB_APP_PRIVATE_KEY_PATH` into the repository `.env`. The private key itself goes to `apps/github-app/github-app.pem`. The Rust core loads the repository `.env` and does not receive the key. `FACTORY_DRY_RUN` stays as it was, so a new app does not post comments until you turn dry-run off.

```bash
git clone https://github.com/abhay-raj-dev/software-factory.git
cd software-factory
npm --prefix apps/github-app ci && npm --prefix apps/github-app run setup
```

Open the URL the command prints. The page binds to `127.0.0.1` only. Choose your user account, or the organization that owns the repositories, because the manifest is private to that account. Paste an https webhook URL. For a laptop, create a channel at [smee.io](https://smee.io) and use that URL. Confirm the permissions, then create the app on GitHub. Leave the permissions unchanged. The command writes `.env` when GitHub redirects back.

Forward the webhook while the app is running:

```bash
npx --yes smee-client \
  --url https://smee.io/YOUR_CHANNEL \
  --target http://127.0.0.1:3000/api/github/webhooks
```

Webhook delivery is `POST /api/github/webhooks`. Install the app on a repository you can label. Set `FACTORY_DRY_RUN=false`, restart `npm run dev`, and keep the core running. If you set `FACTORY_API_TOKEN`, set the same value for both processes. Add the label `factory` to an issue. The match is exact and case-sensitive. `Factory` does not trigger.

The app verifies the signature, reads `.github/factory.yml` and `AGENTS.md` from the repository **default branch** (never from a pull request head), `POST`s that snapshot with the issue to the core, and comments with the placeholder plan. Dry-run does not call GitHub, so the demo run is plan-only.

`actions`, `administration`, `secrets`, and `workflows` are not requested. The reason for each refusal is in [docs/permissions.md](docs/permissions.md). These are the same tables as that file.

<!-- permissions:begin -->
| Permission | Access | Why | Used by |
| --- | --- | --- | --- |
| `contents` | `write` | Create the branch and the squashed commit through the Git Data API. Write includes read. Tokens are narrowed again at mint time. | #10 |
| `issues` | `write` | Read the triggering issue and post the plan, denial, and approval comments. Write includes read. | #1, #6, #7, #13 |
| `metadata` | `read` | Required on every GitHub App. Reads collaborator permission for the write-access gate. | #7, #13 |
| `pull_requests` | `write` | Open the draft pull request and read it back. Write includes read. | #10 |
<!-- permissions:end -->

<!-- events:begin -->
| Event | Why | Used by |
| --- | --- | --- |
| `issue_comment` | Deliver `/factory approve` and `/factory reject`. Edited comments are not a trigger. | #7 |
| `issues` | Deliver the `factory` label that starts a run, after the sender is checked. | #1, #13 |
<!-- events:end -->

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
| `RUST_LOG` | server | `info` | Tracing filter |
| `SQLX_OFFLINE` | build |  | `true` compiles `query!` from the committed `.sqlx` data and does not open a database. |
| `GITHUB_APP_HOST` | app | `127.0.0.1` | Listen host |
| `GITHUB_APP_PORT` | app | `3000` | Listen port |
| `GITHUB_WEBHOOK_SECRET` | app | required | Verifies `X-Hub-Signature-256`. `npm run setup` replaces the local placeholder. |
| `FACTORY_API_URL` | app | `http://127.0.0.1:8080` | Core origin |
| `FACTORY_DRY_RUN` | app | `true` when app id or key is missing | Print the comment instead of posting it |
| `GITHUB_APP_ID` | app | empty | App id written by `npm run setup`. Required when dry-run is false. |
| `GITHUB_APP_PRIVATE_KEY_PATH` | app | empty | PEM path relative to `apps/github-app`. `npm run setup` writes `github-app.pem` and sets this. The key is not in this file. |
| `GITHUB_APP_PRIVATE_KEY` | app | empty | Inline PEM. Setup does not set this, so the Rust core never loads the key. Used instead of the path when set. |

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
3. **Model providers.** OpenAI-compatible and Anthropic clients behind `LlmProvider`, with the plan steps coming back as structured output.
4. **Plan approval.** A comment command such as `/factory approve` applies `approve_plan` and moves the run to `Implement`.
5. **Sandbox.** Run git, formatters, and tests in a worktree inside a container or a Dagger pipeline. The factory host stays off limits, and the HTTP API still has no tool route.
6. **Implement.** Branch, edit, and commit from the approved plan.
7. **Pull request.** Open the PR, link the run, and answer review comments. `request_changes` returns the run to `Implement`.
8. **Trace the run.** Carry the GitHub delivery id through logs so one issue can be followed from webhook to comment.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)

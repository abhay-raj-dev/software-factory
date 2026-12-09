# Contributing

Thanks for looking at the factory. The scaffold is small on purpose: a workflow engine, an HTTP API, and a GitHub App. Changes that keep those boundaries clear are the ones that help.

## Prerequisites

- Rust stable, 1.94 or newer (`rustup` installs the toolchain in `rust-toolchain.toml`, including rustfmt and clippy). `sqlx` 0.9 sets this floor.
- Node.js 22 or newer

## Setup

```bash
cp .env.example .env
cargo test --workspace
npm --prefix apps/github-app ci
npm --prefix apps/github-app test
```

`make ci` runs formatting, clippy, the TypeScript lint and typecheck, and both test suites. The Rust tests need Postgres (`docker compose up -d` and `DATABASE_URL=postgres://factory:factory@127.0.0.1:5432/factory`). `make smoke` starts both processes with `FACTORY_STORE=memory` and sends a signed webhook.

## What to change where

| You want to… | Look at |
| --- | --- |
| Add or change an SDLC stage | `crates/factory-core/src/workflow.rs`. The `transition` match names every stage and event, so a new one will not compile until you decide its edges. Add a unit test in the same file. |
| Change when an issue is accepted or how a plan is built | `crates/factory-core/src/orchestrator.rs` |
| Change `.github/factory.yml` or `AGENTS.md` loading | `crates/factory-core/src/config.rs` and `schema/factory-config.schema.json` |
| Change how runs are stored | `RunStore` in `crates/factory-core/src/store.rs`. The Postgres implementation and migrations are `crates/factory-store-pg`. |
| Add a model provider | Implement `LlmProvider` in `crates/factory-core/src/llm.rs`. Keys are resolved in `credentials.rs` and are not stored on a run. The server still plans with `StubLlm`; the HTTP client is the next change. |
| Run tools | Implement `Sandbox`. `DisabledSandbox` is the default and the HTTP API has no tool route. Do not shell out on the factory host. |
| Change the JSON API | `crates/factory-server` and the parser in `apps/github-app/src/core-client.ts`. Update both tests. |
| Change the GitHub comment or which label triggers a run | `apps/github-app/src` |

## Checks before a pull request

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo sqlx prepare --check --workspace
npm --prefix apps/github-app run lint
npm --prefix apps/github-app run typecheck
npm --prefix apps/github-app test
```

GitHub Actions runs those on every pull request, plus `scripts/smoke.sh`.

## Secrets

Do not commit `.env`, `.env.llm`, private keys, or webhook secrets. `.env.example` holds shared placeholders and must not name an LLM key. Those keys belong in `.env.llm`, copied from `.env.llm.example`, because only `factory-server` reads that file. The local value `dev-only-change-me` is for signing demo webhooks on your machine.

## License

By contributing, you agree that your contributions are licensed under the MIT license in `LICENSE`.

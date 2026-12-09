# Repository config

The factory reads two files from the **default branch** when a run starts. It does not read them from the issue body or from a pull request branch.

| File | Role |
| --- | --- |
| `.github/factory.yml` | Executable contract: image, setup, tests, the commands the model may run, limits, and denied paths. Validated against [`schema/factory-config.schema.json`](../schema/factory-config.schema.json). |
| `AGENTS.md` | Advisory context for the planning prompt. It is truncated and is never executed. |

Missing `.github/factory.yml` does not refuse the run. The run is **plan-only**: a plan is still written, and the sandbox is not started. The issue comment includes a starter file for the language detected from the default-branch root (`Cargo.toml`, then `package.json`, then Python project files).

An invalid file fails the run at intake. The issue comment names the offending key, for example `` `version` `` or `` `limits.command_timeout` ``. No plan is written and the sandbox is not started.

Commands are argv, split on single spaces. They are not a shell: `;`, `|`, quotes, and redirects are rejected. Every program used by `setup` or `test` must also appear in `allowed_commands`. A later sandbox call whose program is outside that list is refused before the sandbox starts.

Omitted `limits` use `max_test_attempts: 3`, `command_timeout: 10m` (at most 60m), and `run_timeout: 45m` (1m to 3h). `command_timeout` cannot be longer than `run_timeout`. `paths.deny` always includes `.github/workflows/**` and `**/*.pem` after the patterns you list. `image` is a name and tag, not a digest.

`Cargo.toml` wins when a default-branch root also has `package.json` or a Python manifest, so one suggestion is offered.

## Rust

`docs/examples/factory.rust.yml`:

```yaml
version: 1
image: rust:1.85
setup:
  - cargo fetch
test:
  - cargo test --workspace
allowed_commands:
  - cargo
limits:
  max_test_attempts: 3
  command_timeout: 10m
  run_timeout: 45m
paths:
  deny:
    - ".github/workflows/**"
    - "**/*.pem"
```

## Node

`docs/examples/factory.node.yml`:

```yaml
version: 1
image: node:22
setup:
  - npm ci
test:
  - npm test
allowed_commands:
  - npm
  - npx
limits:
  max_test_attempts: 3
  command_timeout: 10m
  run_timeout: 45m
paths:
  deny:
    - ".github/workflows/**"
    - "**/*.pem"
```

## Python

`docs/examples/factory.python.yml`:

```yaml
version: 1
image: python:3.12
setup:
  - pip install -r requirements.txt
test:
  - pytest
allowed_commands:
  - pip
  - pytest
limits:
  max_test_attempts: 3
  command_timeout: 10m
  run_timeout: 45m
paths:
  deny:
    - ".github/workflows/**"
    - "**/*.pem"
```

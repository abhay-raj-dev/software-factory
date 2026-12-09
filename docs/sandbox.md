# Sandbox

The factory runs tools inside a workspace, not on the host. `DisabledSandbox` is still what `factory-server` wires. `DaggerSandbox` in `factory-sandbox-dagger` is the backend that actually executes.

## What a caller passes

`ToolRequest` is an argv vector (`["cargo", "test"]`), a timeout, recorded CPU and memory limits, and a network intent (`denied` or a host list). It is not a shell string.

A shell runs only through `ToolRequest::shell`, and only when the script matches an allow-list entry exactly. The command becomes `["/bin/sh", "-c", <script>]`. That is how a later `.github/factory.yml` can hand `setup` and `test` strings to the sandbox. This crate does not parse that file. `allowed_commands` map to `CommandPolicy` program names (`cargo` matches `/usr/bin/cargo`; a path entry matches the full argv0 only).

Defaults are 10 minutes per command and 45 minutes per workspace. The run clock starts at `prepare`. A command that exceeds its deadline is cancelled and reported as `timeout`.

`ResourceLimits` are stored on the command log. Dagger's public `withExec` has no per-exec CPU, memory, or network switch, so v1 does not pretend to apply them there. The engine container's cgroup is the cap. See `deploy/dagger/docker-compose.yml` (2 CPUs, 4 GB, 256 pids).

## Workspace

`prepare(snapshot, image)` copies a directory or a tar (optionally gzip) that the control plane already fetched. There is no git URL on the sandbox, so a token cannot be written into `.git/config` by `git clone`.

Import drops:

- any `.git` directory
- `.git-credentials`, `.netrc`, `.pypirc`
- `id_rsa`, `id_dsa`, `id_ecdsa`, `id_ed25519`
- symlinks

`exec`, `diff`, `read_file`, and `write_file` use the workspace id from `prepare`. `run` without a workspace returns `workspace_required`, so a caller cannot skip the import. Writes must be UTF-8. Paths may not escape the tree or name a credential file.

Every exec sets `disableDaggerInDagger`, leaves insecure root capabilities off, does not expand env vars in argv, and runs as the image user (`nobody` unless `ImageSpec` says otherwise). `root` and `0` are rejected. No host environment is copied in. Names starting with `GITHUB_`, `FACTORY_`, `OPENAI_`, `ANTHROPIC_`, `LLM_`, `DAGGER_`, `_EXPERIMENTAL_DAGGER_`, or `AZURE_OPENAI_` are treated as secrets if an overlay is ever passed.

Stdout and stderr are kept up to 64 KiB. The cut is flagged on `ToolOutput`. Persisting that flag as a run event belongs to a later change.

Each finished command logs `image_digest`, `network_policy`, `exit_code`, `timeout_ms`, and `status` (`exited`, `timeout`, or `security_denied`). The image digest is the engine's `imageRef`, which is pinned by digest.

A background heartbeat pings the engine every 30 seconds. The lease dies after 90 idle seconds, or immediately when a command times out or the ping fails. A dead lease does not revive. The next `prepare` starts a clean workspace.

## Egress

Dagger cannot turn the network off for one exec. v1 uses a host firewall allowlist (decision D4). No paid sandbox.

`deploy/dagger/allowlist.txt` is the reference list: crate, npm, PyPI, Go, and public GitHub download hosts, plus `*.docker.io`. `api.github.com` is not listed. The sandbox has no GitHub token.

`NetworkPolicy::Allowlist` is checked against that list before the exec. A host that is not listed is refused and logged as `security_denied`. `NetworkPolicy::Denied` names no hosts. The firewall is still what drops unexpected destinations, including from a command that was not given a host list.

`deploy/dagger/egress.nft` is the host policy: established traffic, loopback, and DNS are accepted; everything else is logged with the prefix `security_denied` and dropped. DNS stays open so the allowlist can be resolved. Fill the address sets from `allowlist.txt` before applying the file on a machine that should keep its other outbound traffic. `deploy/dagger/apply-egress-allowlist.sh --print` shows the rules. Applying them needs `nft` and root, on the factory host, not inside a sandbox command.

`render_nftables` in `factory-core` builds the same rules for a resolved address list.

## Engine

`deploy/dagger/docker-compose.yml` is the reference engine. It is not part of the root compose file, so `docker compose up` still starts only Postgres.

The engine image tag matches `dagger-sdk` `1.0.0-beta.31` (the stable `0.21.12` Rust SDK cannot set `disableDaggerInDagger`). The container is privileged because the engine needs `CAP_SYS_ADMIN`. It publishes no host port. The CLI on this machine reaches it through the Docker socket.

`deploy/dagger/engine.json` sets `security.insecureRootCapabilities` to false. That also withholds the host-network entitlement. Mount it at `/etc/dagger/engine.json`.

The SDK session used by tests provisions its own engine. It still sends the per-exec flags above. It does not mount `engine.json` unless the operator's dagger config already does.

## Tests

Unit tests do not need Docker. The integration test prepares `fixtures/sandbox-repo`, runs it, checks the diff, the environment, `.git/config`, engine reachability, and a sleep timeout. CI sets `FACTORY_DAGGER_INTEGRATION=1`. Locally:

```bash
FACTORY_DAGGER_INTEGRATION=1 cargo test -p factory-sandbox-dagger -- --nocapture
```

Docker is required for that run. Without the variable the test returns immediately.

# GitHub App permissions

Software Factory registers its GitHub App from [`apps/github-app/app.yml`](../apps/github-app/app.yml). These tables are the grant. The same permission and event tables are in the README, beside the install commands. CI fails if `app.yml`, this file, or the README tables disagree.

`write` includes read. GitHub has no separate read-and-write level. The manifest is the ceiling: installation tokens minted for a run are narrowed further (#10). Only the TypeScript GitHub App holds the private key (#18, D5). Setup writes it to `apps/github-app/github-app.pem`. The repository `.env` stores the path (`GITHUB_APP_PRIVATE_KEY_PATH`), which is what the app reads. The Rust core loads that `.env` and does not receive the key.

The app is private (`public: false`). Install it on the user or organization that owns it. Setup does not request a user OAuth callback. v1 uses installation tokens only.

`GET /repos/{owner}/{repo}/collaborators/{username}/permission` is listed under repository Metadata read in GitHub's [permissions required for GitHub Apps](https://docs.github.com/en/rest/overview/permissions-required-for-github-apps) (checked 2026-12-08). #7 and #13 use that endpoint for the write-access gate. The manifest does not add Members or Administration.

No organization or account permissions are requested.

## Repository permissions

<!-- permissions:begin -->
| Permission | Access | Why | Used by |
| --- | --- | --- | --- |
| `contents` | `write` | Create the branch and the squashed commit through the Git Data API. Write includes read. Tokens are narrowed again at mint time. | #10 |
| `issues` | `write` | Read the triggering issue and post the plan, denial, and approval comments. Write includes read. | #1, #6, #7, #13 |
| `metadata` | `read` | Required on every GitHub App. Reads collaborator permission for the write-access gate. | #7, #13 |
| `pull_requests` | `write` | Open the draft pull request and read it back. Write includes read. | #10 |
<!-- permissions:end -->

## Events

Webhook subscriptions. Opening a pull request does not need the `pull_request` event; #10 calls the REST API. Review-comment delivery is not part of this grant.

<!-- events:begin -->
| Event | Why | Used by |
| --- | --- | --- |
| `issue_comment` | Deliver `/factory approve` and `/factory reject`. Edited comments are not a trigger. | #7 |
| `issues` | Deliver the `factory` label that starts a run, after the sender is checked. | #1, #13 |
<!-- events:end -->

## Not requested

<!-- refused:begin -->
- actions
- administration
- secrets
- workflows
<!-- refused:end -->

`actions` would allow dispatching and reading GitHub Actions. `administration` would allow changing repository settings. `secrets` would allow reading or writing Actions and Dependabot secrets, which the app must not do (#13). `workflows` would allow editing `.github/workflows`. #10 refuses those paths before any write, so the app does not need that permission.

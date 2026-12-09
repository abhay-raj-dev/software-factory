import { Hono } from "hono";
import { Webhooks } from "@octokit/webhooks";

import { createCommenter, type ConnectInstallation } from "./comment.js";
import type { AppConfig } from "./config.js";
import type { CoreClient } from "./core-client.js";
import { handleLabeledIssue } from "./handler.js";
import { log } from "./log.js";
import type { DefaultBranchFiles, IssueCommenter, IssueContext, RepoConfigSource } from "./types.js";

export interface AppDeps {
  config: AppConfig;
  core: CoreClient;
  /**
   * Builds the commenter for one delivery.
   * Production passes {@link createCommenter} bound to `connectGitHubApp`.
   * Tests pass a fake.
   */
  commenterFor: (installationId: number | undefined) => Promise<IssueCommenter>;
  /**
   * Reads `.github/factory.yml` from the default branch when the app can
   * authenticate. Dry-run omits it, and the core then stays plan-only.
   */
  repoSourceFor?: (installationId: number | undefined) => Promise<RepoConfigSource | undefined>;
}

export function createApp(deps: AppDeps): Hono {
  const webhooks = new Webhooks({ secret: deps.config.webhookSecret });

  webhooks.on("issues.labeled", async (event) => {
    const labelName = event.payload.label?.name;
    if (!labelName) {
      throw new Error("webhook payload is missing label.name");
    }
    const issue = readIssue(event.payload);
    if (labelName !== deps.config.triggerLabel) {
      log.info("ignored labeled issue", {
        reason: "label_mismatch",
        label: labelName,
        repository: issue.repository,
        issue: issue.number,
      });
      return;
    }
    const commenter = await deps.commenterFor(event.payload.installation?.id);
    const repo = await readRepo(deps, event.payload.installation?.id, issue.repository, event.payload.repository.default_branch);
    const result = await handleLabeledIssue({
      label: labelName,
      triggerLabel: deps.config.triggerLabel,
      deliveryId: event.id,
      issue,
      core: deps.core,
      commenter,
      repo,
    });
    if (result.acted) {
      log.info("posted plan comment", {
        runId: result.runId,
        repository: issue.repository,
        issue: issue.number,
      });
      return;
    }
    log.info("ignored labeled issue", {
      reason: result.reason,
      label: labelName,
      repository: issue.repository,
      issue: issue.number,
    });
  });

  const app = new Hono();

  app.get("/health", (c) => c.json({ status: "ok", service: "github-app" }));

  app.post("/api/github/webhooks", async (c) => {
    const payload = await c.req.text();
    const signature = c.req.header("x-hub-signature-256");
    const id = c.req.header("x-github-delivery");
    const name = c.req.header("x-github-event");
    if (!signature || !id || !name) {
      return c.json({ error: "invalid_request", message: "missing webhook headers" }, 400);
    }

    try {
      await webhooks.verifyAndReceive({ id, name, payload, signature });
      return c.json({ ok: true });
    } catch (error) {
      if (isInvalidSignature(error)) {
        return c.json({ error: "unauthorized", message: "invalid webhook signature" }, 401);
      }
      if (isInvalidJson(error)) {
        return c.json({ error: "invalid_request", message: "invalid JSON payload" }, 400);
      }
      log.error("webhook handler failed", {
        error: error instanceof Error ? error.message : "unknown error",
      });
      return c.json({ error: "internal", message: "webhook handler failed" }, 500);
    }
  });

  app.onError((error, c) => {
    log.error("request failed", { error: error.message });
    return c.json({ error: "internal", message: "request failed" }, 500);
  });

  return app;
}

/**
 * Production wiring: dry-run prints the comment, otherwise the GitHub App posts it.
 */
export function commenterForConfig(
  config: AppConfig,
  connect: ConnectInstallation,
): AppDeps["commenterFor"] {
  return (installationId) => createCommenter(config, installationId, connect);
}

async function readRepo(
  deps: AppDeps,
  installationId: number | undefined,
  repository: string,
  defaultBranch: string | undefined,
): Promise<{ defaultBranch: string; files: DefaultBranchFiles } | undefined> {
  if (!deps.repoSourceFor || !defaultBranch) {
    return undefined;
  }
  const source = await deps.repoSourceFor(installationId);
  if (!source) {
    return undefined;
  }
  const files = await source.read(repository, defaultBranch);
  return { defaultBranch, files };
}

function readIssue(payload: {
  repository: { full_name: string };
  issue: {
    number: number;
    title: string;
    body?: string | null;
    html_url: string;
    labels?: ReadonlyArray<{ name: string } | string>;
  };
}): IssueContext {
  const labels = (payload.issue.labels ?? []).flatMap((label) => {
    if (typeof label === "string") {
      return label ? [label] : [];
    }
    return label.name ? [label.name] : [];
  });
  return {
    repository: payload.repository.full_name,
    number: payload.issue.number,
    title: payload.issue.title,
    body: payload.issue.body ?? "",
    labels,
    htmlUrl: payload.issue.html_url,
  };
}

function isInvalidSignature(error: unknown): boolean {
  return error instanceof Error && error.message.includes("signature does not match");
}

function isInvalidJson(error: unknown): boolean {
  return error instanceof Error && error.message.includes("Invalid JSON");
}

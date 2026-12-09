import { describe, expect, it } from "vitest";

import { createApp } from "../src/app.js";
import type { AppConfig } from "../src/config.js";
import { signPayload } from "../src/sign.js";
import type { IssueCommenter, RepoConfigSource } from "../src/types.js";
import { recordingCommenter, sampleRun, scriptedCore } from "./helpers.js";

const SECRET = "test-secret";

function config(): AppConfig {
  return {
    host: "127.0.0.1",
    port: 3000,
    webhookSecret: SECRET,
    triggerLabel: "factory",
    coreBaseUrl: "http://127.0.0.1:8080",
    dryRun: true,
  };
}

function labeledPayload(label = "factory") {
  return {
    action: "labeled",
    label: { name: label },
    installation: { id: 7 },
    repository: { full_name: "acme/widget" },
    issue: {
      number: 42,
      title: "Add a health endpoint",
      body: "Expose GET /health.",
      html_url: "https://github.com/acme/widget/issues/42",
      labels: [{ name: label }],
    },
  };
}

async function postWebhook(
  app: ReturnType<typeof createApp>,
  options: {
    event?: string;
    payload?: unknown;
    secret?: string;
    delivery?: string;
    signature?: string;
    raw?: string;
  } = {},
): Promise<Response> {
  const raw = options.raw ?? JSON.stringify(options.payload ?? labeledPayload());
  const secret = options.secret ?? SECRET;
  return app.request("http://factory.local/api/github/webhooks", {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-github-event": options.event ?? "issues",
      "x-github-delivery": options.delivery ?? "delivery-1",
      "x-hub-signature-256": options.signature ?? signPayload(secret, raw),
    },
    body: raw,
  });
}

describe("webhook", () => {
  it("serves its own health check", async () => {
    const { core } = scriptedCore(sampleRun());
    const app = createApp({
      config: config(),
      core,
      commenterFor: () => Promise.resolve(recordingCommenter().commenter),
    });
    const response = await app.request("http://factory.local/health");
    expect(response.status).toBe(200);
    await expect(response.json()).resolves.toEqual({ status: "ok", service: "github-app" });
  });

  it("turns a signed factory label into a plan comment", async () => {
    const { core, requests } = scriptedCore(sampleRun());
    const recorded = recordingCommenter();
    const app = createApp({
      config: config(),
      core,
      commenterFor: () => Promise.resolve(recorded.commenter),
    });

    const response = await postWebhook(app);
    expect(response.status).toBe(200);
    await expect(response.json()).resolves.toEqual({ ok: true });
    expect(requests[0]?.delivery_id).toBe("delivery-1");
    expect(requests[0]?.issue.labels).toEqual(["factory"]);
    expect(recorded.comments).toHaveLength(1);
    expect(recorded.comments[0]?.body).toContain("Software Factory plan");
    expect(recorded.comments[0]?.body).toContain("placeholder");
  });

  it("reads the default branch and ignores a pull request head", async () => {
    const { core, requests } = scriptedCore(sampleRun());
    const recorded = recordingCommenter();
    const reads: Array<{ repository: string; defaultBranch: string }> = [];
    const source: RepoConfigSource = {
      read(repository, defaultBranch) {
        reads.push({ repository, defaultBranch });
        return Promise.resolve({
          factoryYml: null,
          factoryReadError: null,
          agentsMd: null,
          markers: ["package.json"],
        });
      },
    };
    const app = createApp({
      config: config(),
      core,
      commenterFor: () => Promise.resolve(recorded.commenter),
      repoSourceFor: () => Promise.resolve(source),
    });
    const payload = {
      ...labeledPayload(),
      repository: {
        full_name: "acme/widget",
        default_branch: "develop",
        head: "refs/pull/9/head",
      },
    };

    const response = await postWebhook(app, { payload });
    expect(response.status).toBe(200);
    expect(reads).toEqual([{ repository: "acme/widget", defaultBranch: "develop" }]);
    expect(requests[0]?.repo?.default_branch).toBe("develop");
    expect(requests[0]?.repo?.markers).toEqual(["package.json"]);
    expect(JSON.stringify(requests[0])).not.toContain("refs/pull");
  });

  it("does not invent a branch when the payload has no default branch", async () => {
    const { core, requests } = scriptedCore(sampleRun());
    let reads = 0;
    const app = createApp({
      config: config(),
      core,
      commenterFor: () => Promise.resolve(recordingCommenter().commenter),
      repoSourceFor: () => {
        reads += 1;
        return Promise.resolve({
          read() {
            return Promise.reject(new Error("should not read"));
          },
        });
      },
    });

    const response = await postWebhook(app);
    expect(response.status).toBe(200);
    expect(reads).toBe(0);
    expect(requests[0]?.repo).toBeUndefined();
  });

  it("acks other labels and other events without calling the core", async () => {
    const { core, requests } = scriptedCore(sampleRun());
    const recorded = recordingCommenter();
    let commenters = 0;
    const app = createApp({
      config: config(),
      core,
      commenterFor: () => {
        commenters += 1;
        return Promise.resolve(recorded.commenter);
      },
    });

    const labeled = await postWebhook(app, { payload: labeledPayload("bug") });
    expect(labeled.status).toBe(200);
    const opened = await postWebhook(app, {
      payload: { action: "opened", issue: { number: 1 }, repository: { full_name: "acme/widget" } },
    });
    expect(opened.status).toBe(200);
    expect(requests).toHaveLength(0);
    expect(recorded.comments).toHaveLength(0);
    expect(commenters).toBe(0);
  });

  it("rejects a bad signature before calling the core", async () => {
    const { core, requests } = scriptedCore(sampleRun());
    let commenters = 0;
    const app = createApp({
      config: config(),
      core,
      commenterFor: () => {
        commenters += 1;
        return Promise.resolve(recordingCommenter().commenter);
      },
    });

    const response = await postWebhook(app, { secret: "wrong-secret" });
    expect(response.status).toBe(401);
    const body = (await response.json()) as { error: string };
    expect(body.error).toBe("unauthorized");
    expect(requests).toHaveLength(0);
    expect(commenters).toBe(0);
  });

  it("rejects a payload that is not JSON", async () => {
    const { core } = scriptedCore(sampleRun());
    const app = createApp({
      config: config(),
      core,
      commenterFor: () => Promise.resolve(recordingCommenter().commenter),
    });
    const raw = "not-json";
    const response = await postWebhook(app, { raw, signature: signPayload(SECRET, raw) });
    expect(response.status).toBe(400);
  });

  it("returns 400 when the signature headers are missing", async () => {
    const { core } = scriptedCore(sampleRun());
    const app = createApp({
      config: config(),
      core,
      commenterFor: () => Promise.resolve(recordingCommenter().commenter),
    });
    const response = await app.request("http://factory.local/api/github/webhooks", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: "{}",
    });
    expect(response.status).toBe(400);
  });

  it("returns 500 when the core fails so GitHub will retry", async () => {
    const commenter: IssueCommenter = {
      createComment() {
        return Promise.reject(new Error("should not comment"));
      },
    };
    const app = createApp({
      config: config(),
      core: {
        health() {
          return Promise.resolve({ status: "ok", service: "factory-server", version: "0.1.0" });
        },
        createRun() {
          return Promise.reject(new Error("core down"));
        },
      },
      commenterFor: () => Promise.resolve(commenter),
    });
    const response = await postWebhook(app);
    expect(response.status).toBe(500);
    const body = (await response.json()) as { error: string };
    expect(body.error).toBe("internal");
  });
});

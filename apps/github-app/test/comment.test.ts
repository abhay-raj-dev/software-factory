import { describe, expect, it, vi } from "vitest";

import { createCommenter, createOctokitCommenter, renderPlanComment } from "../src/comment.js";
import type { AppConfig } from "../src/config.js";
import { sampleRun } from "./helpers.js";

function config(overrides: Partial<AppConfig> = {}): AppConfig {
  return {
    host: "127.0.0.1",
    port: 3000,
    webhookSecret: "secret",
    triggerLabel: "factory",
    coreBaseUrl: "http://127.0.0.1:8080",
    dryRun: true,
    ...overrides,
  };
}

describe("renderPlanComment", () => {
  it("omits the markdown link when the issue has no url", () => {
    const body = renderPlanComment(sampleRun(), "");
    expect(body).toContain("#42");
    expect(body).not.toContain("](");
    expect(body).not.toContain("Demo mode");
  });

  it("marks a plan that used the demo key", () => {
    const body = renderPlanComment(sampleRun({ credential_source: "demo" }), "");
    expect(body).toContain(
      "Demo mode. This plan used the shared demo key and will not continue past planning.",
    );
  });
});

describe("createCommenter", () => {
  it("does not connect to GitHub in dry-run", async () => {
    const connect = vi.fn();
    const commenter = await createCommenter(config({ dryRun: true }), undefined, connect);
    await commenter.createComment({ owner: "acme", repo: "widget", issueNumber: 7 }, "hello");
    expect(connect).not.toHaveBeenCalled();
  });

  it("connects with the installation id when dry-run is off", async () => {
    const createComment = vi.fn().mockResolvedValue({});
    const connect = vi.fn().mockResolvedValue({
      rest: { issues: { createComment } },
    });
    const commenter = await createCommenter(
      config({ dryRun: false, appId: "1", privateKey: "pem" }),
      99,
      connect,
    );
    await commenter.createComment({ owner: "acme", repo: "widget", issueNumber: 7 }, "hello");
    expect(connect).toHaveBeenCalledOnce();
    expect(connect.mock.calls[0]?.[1]).toBe(99);
    expect(createComment).toHaveBeenCalledWith({
      owner: "acme",
      repo: "widget",
      issue_number: 7,
      body: "hello",
    });
  });

  it("refuses a live comment when the installation id is missing", async () => {
    const connect = vi.fn();
    await expect(
      createCommenter(config({ dryRun: false, appId: "1", privateKey: "pem" }), undefined, connect),
    ).rejects.toThrow(/installation\.id/);
    expect(connect).not.toHaveBeenCalled();
  });
});

describe("createOctokitCommenter", () => {
  it("forwards the comment to the issues API", async () => {
    const createComment = vi.fn().mockResolvedValue({});
    const commenter = createOctokitCommenter({
      rest: { issues: { createComment } },
    });
    await commenter.createComment({ owner: "acme", repo: "widget", issueNumber: 3 }, "body");
    expect(createComment).toHaveBeenCalledWith({
      owner: "acme",
      repo: "widget",
      issue_number: 3,
      body: "body",
    });
  });
});

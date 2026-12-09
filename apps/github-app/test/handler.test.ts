import { describe, expect, it } from "vitest";

import { handleLabeledIssue, splitRepository } from "../src/handler.js";
import { recordingCommenter, sampleIssue, sampleRun, scriptedCore } from "./helpers.js";

describe("handleLabeledIssue", () => {
  it("ignores labels other than the trigger", async () => {
    const { core, requests } = scriptedCore(sampleRun());
    const { commenter, comments } = recordingCommenter();

    const result = await handleLabeledIssue({
      label: "bug",
      triggerLabel: "factory",
      deliveryId: "delivery-1",
      issue: sampleIssue(),
      core,
      commenter,
    });

    expect(result).toEqual({ acted: false, reason: "label_mismatch" });
    expect(requests).toHaveLength(0);
    expect(comments).toHaveLength(0);
  });

  it("asks the core for a plan and posts it as a comment", async () => {
    const { core, requests } = scriptedCore(sampleRun());
    const { commenter, comments } = recordingCommenter();

    const result = await handleLabeledIssue({
      label: "factory",
      triggerLabel: "factory",
      deliveryId: "delivery-1",
      issue: sampleIssue({ labels: ["enhancement", "factory"] }),
      core,
      commenter,
    });

    expect(result.acted).toBe(true);
    expect(requests).toEqual([
      {
        repository: "acme/widget",
        delivery_id: "delivery-1",
        issue: {
          number: 42,
          title: "Add a health endpoint",
          body: "Expose GET /health.",
          labels: ["enhancement", "factory"],
          html_url: "https://github.com/acme/widget/issues/42",
        },
      },
    ]);
    expect(comments).toHaveLength(1);
    const comment = comments[0];
    expect(comment?.owner).toBe("acme");
    expect(comment?.repo).toBe("widget");
    expect(comment?.issueNumber).toBe(42);
    expect(comment?.body).toContain("## Software Factory plan");
    expect(comment?.body).toContain("`run-1`");
    expect(comment?.body).toContain("placeholder");
    expect(comment?.body).toContain("1. Confirm acceptance criteria from the issue body.");
    expect(comment?.body).toContain("4. Open a pull request that references the issue.");
    expect(comment?.body).toContain("[#42](https://github.com/acme/widget/issues/42)");
    expect(comment?.body).toContain("`stub-planner-v0`");
    expect(comment?.body).toContain("No code has been changed");
  });

  it("does not comment when triage rejects the issue", async () => {
    const { core } = scriptedCore(
      sampleRun({
        stage: "rejected",
        plan: null,
        rejection_reason: "missing_trigger_label",
      }),
    );
    const { commenter, comments } = recordingCommenter();

    const result = await handleLabeledIssue({
      label: "factory",
      triggerLabel: "factory",
      deliveryId: "delivery-1",
      issue: sampleIssue({ labels: [] }),
      core,
      commenter,
    });

    expect(result).toEqual({ acted: false, reason: "not_planned", runId: "run-1" });
    expect(comments).toHaveLength(0);
  });

  it("posts the intake comment when config is invalid and names the key", async () => {
    const { core } = scriptedCore(
      sampleRun({
        stage: "failed",
        plan: null,
        mode: "plan_only",
        intake_comment:
          "## Software Factory stopped at intake\n\n`.github/factory.yml` is invalid at `version`.",
        config_error: { key: "version", message: "must be 1" },
      }),
    );
    const { commenter, comments } = recordingCommenter();

    const result = await handleLabeledIssue({
      label: "factory",
      triggerLabel: "factory",
      deliveryId: "delivery-1",
      issue: sampleIssue(),
      core,
      commenter,
    });

    expect(result.acted).toBe(true);
    expect(comments).toHaveLength(1);
    expect(comments[0]?.body).toContain("`version`");
    expect(comments[0]?.body).toContain("stopped at intake");
    expect(comments[0]?.body).not.toContain("## Software Factory plan");
  });

  it("appends the plan-only guidance to the plan comment", async () => {
    const { core } = scriptedCore(
      sampleRun({
        intake_comment: "This run is plan-only. The sandbox was not started.\n\n```yaml\nnpm test\n```",
      }),
    );
    const { commenter, comments } = recordingCommenter();

    await handleLabeledIssue({
      label: "factory",
      triggerLabel: "factory",
      deliveryId: "delivery-1",
      issue: sampleIssue(),
      core,
      commenter,
    });

    expect(comments[0]?.body).toContain("## Software Factory plan");
    expect(comments[0]?.body).toContain("plan-only");
    expect(comments[0]?.body).toContain("npm test");
  });

  it("sends the default-branch snapshot and not a pull request ref", async () => {
    const { core, requests } = scriptedCore(sampleRun());
    const { commenter } = recordingCommenter();

    await handleLabeledIssue({
      label: "factory",
      triggerLabel: "factory",
      deliveryId: "delivery-1",
      issue: sampleIssue(),
      core,
      commenter,
      repo: {
        defaultBranch: "main",
        files: {
          factoryYml: "version: 1\n",
          factoryReadError: null,
          agentsMd: "Be careful.\n",
          markers: ["Cargo.toml"],
        },
      },
    });

    expect(requests[0]?.repo).toEqual({
      default_branch: "main",
      factory_yml: "version: 1\n",
      factory_read_error: null,
      agents_md: "Be careful.\n",
      markers: ["Cargo.toml"],
    });
    expect(JSON.stringify(requests[0])).not.toContain("refs/pull");
  });

  it("posts the one-line missing-key comment", async () => {
    const comment =
      "Set FACTORY_LLM_KEY__ACME__OPENAI to this installation's language-model API key.";
    const { core } = scriptedCore(
      sampleRun({
        stage: "failed",
        plan: null,
        failure_reason: "missing_credentials",
        failure_comment: comment,
      }),
    );
    const { commenter, comments } = recordingCommenter();

    const result = await handleLabeledIssue({
      label: "factory",
      triggerLabel: "factory",
      deliveryId: "delivery-1",
      issue: sampleIssue(),
      core,
      commenter,
    });

    expect(result).toEqual({ acted: true, runId: "run-1", body: comment });
    expect(comments).toEqual([{ owner: "acme", repo: "widget", issueNumber: 42, body: comment }]);
  });
});

describe("splitRepository", () => {
  it("splits owner and name", () => {
    expect(splitRepository("acme/widget")).toEqual({ owner: "acme", repo: "widget" });
  });

  it("rejects names that are not owner/name", () => {
    for (const name of ["widget", "/widget", "acme/", "acme/widget/extra", ""]) {
      expect(() => splitRepository(name)).toThrow(/owner\/name/);
    }
  });
});

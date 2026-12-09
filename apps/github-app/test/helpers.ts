import type { CoreClient } from "../src/core-client.js";
import type { CreateRunRequest, IssueCommenter, IssueContext, RunResponse } from "../src/types.js";

export function sampleIssue(overrides: Partial<IssueContext> = {}): IssueContext {
  return {
    repository: "acme/widget",
    number: 42,
    title: "Add a health endpoint",
    body: "Expose GET /health.",
    labels: ["factory"],
    htmlUrl: "https://github.com/acme/widget/issues/42",
    ...overrides,
  };
}

export function sampleRun(overrides: Partial<RunResponse> = {}): RunResponse {
  return {
    id: "run-1",
    stage: "plan",
    repository: "acme/widget",
    issue_number: 42,
    delivery_id: "delivery-1",
    plan: {
      summary: "Plan GitHub issue #42 in acme/widget: Add a health endpoint\n\nThis is a placeholder.",
      steps: [
        "Confirm acceptance criteria from the issue body.",
        "Draft the code change on a feature branch.",
        "Run the project test suite inside the sandbox.",
        "Open a pull request that references the issue.",
      ],
      model: "stub-planner-v0",
    },
    rejection_reason: null,
    mode: "plan_only",
    default_branch: null,
    repo_config: null,
    agents_md: null,
    intake_comment: null,
    config_error: null,
    transitions: [
      { from: "intake", to: "triage", event: "receive", at: "2026-01-01T00:00:00Z" },
      { from: "triage", to: "plan", event: "accept", at: "2026-01-01T00:00:01Z" },
    ],
    created_at: "2026-01-01T00:00:00Z",
    ...overrides,
  };
}

export function recordingCommenter(): {
  commenter: IssueCommenter;
  comments: Array<{ owner: string; repo: string; issueNumber: number; body: string }>;
} {
  const comments: Array<{ owner: string; repo: string; issueNumber: number; body: string }> = [];
  return {
    comments,
    commenter: {
      createComment(target, body) {
        comments.push({ ...target, body });
        return Promise.resolve();
      },
    },
  };
}

export function scriptedCore(run: RunResponse): {
  core: CoreClient;
  requests: CreateRunRequest[];
} {
  const requests: CreateRunRequest[] = [];
  return {
    requests,
    core: {
      health() {
        return Promise.resolve({ status: "ok", service: "factory-server", version: "0.1.0" });
      },
      createRun(request) {
        requests.push(request);
        return Promise.resolve(run);
      },
    },
  };
}

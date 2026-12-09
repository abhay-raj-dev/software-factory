import type { CoreClient } from "./core-client.js";
import { renderPlanComment } from "./comment.js";
import type {
  CreateRunRequest,
  DefaultBranchFiles,
  IssueCommenter,
  IssueContext,
} from "./types.js";

export type HandleResult =
  | { acted: false; reason: "label_mismatch" }
  | { acted: false; reason: "not_planned"; runId: string }
  | { acted: true; runId: string; body: string };

export interface HandleInput {
  /** Label that was just added. */
  label: string;
  triggerLabel: string;
  deliveryId: string;
  issue: IssueContext;
  core: CoreClient;
  commenter: IssueCommenter;
  /**
   * Files already read from the default branch.
   * Absent when this process cannot call GitHub (dry-run).
   */
  repo?: {
    defaultBranch: string;
    files: DefaultBranchFiles;
  };
}

/**
 * Turn one `issues.labeled` event into a core run and, when the core plans
 * it, an issue comment. Other labels are acknowledged and ignored.
 */
export async function handleLabeledIssue(input: HandleInput): Promise<HandleResult> {
  if (input.label !== input.triggerLabel) {
    return { acted: false, reason: "label_mismatch" };
  }

  const run = await input.core.createRun(toCreateRunRequest(input));
  const { owner, repo } = splitRepository(input.issue.repository);
  if (run.stage === "failed" && run.intake_comment) {
    await input.commenter.createComment(
      { owner, repo, issueNumber: input.issue.number },
      run.intake_comment,
    );
    return { acted: true, runId: run.id, body: run.intake_comment };
  }
  if (
    run.stage === "failed" &&
    run.failure_reason === "missing_credentials" &&
    run.failure_comment
  ) {
    const body = run.failure_comment;
    await input.commenter.createComment(
      { owner, repo, issueNumber: input.issue.number },
      body,
    );
    return { acted: true, runId: run.id, body };
  }
  if (run.stage !== "plan" || run.plan === null) {
    return { acted: false, reason: "not_planned", runId: run.id };
  }

  const body = renderPlanComment(run, input.issue.htmlUrl);
  await input.commenter.createComment(
    { owner, repo, issueNumber: input.issue.number },
    body,
  );
  return { acted: true, runId: run.id, body };
}

export function splitRepository(fullName: string): { owner: string; repo: string } {
  const slash = fullName.indexOf("/");
  if (slash <= 0 || slash !== fullName.lastIndexOf("/") || slash === fullName.length - 1) {
    throw new Error(`repository must be owner/name, got ${fullName}`);
  }
  return { owner: fullName.slice(0, slash), repo: fullName.slice(slash + 1) };
}

function toCreateRunRequest(input: HandleInput): CreateRunRequest {
  const request: CreateRunRequest = {
    repository: input.issue.repository,
    delivery_id: input.deliveryId,
    issue: {
      number: input.issue.number,
      title: input.issue.title,
      body: input.issue.body,
      labels: input.issue.labels,
      html_url: input.issue.htmlUrl,
    },
  };
  if (input.repo) {
    request.repo = {
      default_branch: input.repo.defaultBranch,
      factory_yml: input.repo.files.factoryYml,
      factory_read_error: input.repo.files.factoryReadError,
      agents_md: input.repo.files.agentsMd,
      markers: input.repo.files.markers,
    };
  }
  return request;
}

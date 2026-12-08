import type { CoreClient } from "./core-client.js";
import { renderPlanComment } from "./comment.js";
import type { CreateRunRequest, IssueCommenter, IssueContext } from "./types.js";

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
  if (run.stage !== "plan" || run.plan === null) {
    return { acted: false, reason: "not_planned", runId: run.id };
  }

  const body = renderPlanComment(run, input.issue.htmlUrl);
  const { owner, repo } = splitRepository(input.issue.repository);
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
  return {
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
}

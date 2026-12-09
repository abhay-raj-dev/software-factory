import { writeSync } from "node:fs";

import type { AppConfig } from "./config.js";
import { log } from "./log.js";
import type { CommentApi, CommentTarget, IssueCommenter, RunResponse } from "./types.js";

/** Markdown comment posted on the issue. Stable enough to assert in tests. */
export function renderPlanComment(run: RunResponse, issueUrl: string): string {
  const summary = run.plan?.summary ?? "_No plan was produced._";
  const steps = (run.plan?.steps ?? []).map((step, index) => `${index + 1}. ${step}`).join("\n");
  const issueRef = issueUrl ? `[#${run.issue_number}](${issueUrl})` : `#${run.issue_number}`;
  const model = run.plan?.model ?? "unknown";
  const demo =
    run.credential_source === "demo"
      ? ["", "_Demo mode. This plan used the shared demo key and will not continue past planning._"]
      : [];
  const plan = [
    "## Software Factory plan",
    "",
    `**Run** \`${run.id}\` · **Stage** \`${run.stage}\` · **Issue** ${issueRef} in \`${run.repository}\``,
    ...demo,
    "",
    summary,
    "",
    "### Steps",
    steps,
    "",
    `_Model \`${model}\`. Placeholder plan from the factory scaffold. No code has been changed and no pull request has been opened._`,
  ].join("\n");
  if (run.intake_comment) {
    return `${plan}\n\n${run.intake_comment}`;
  }
  return plan;
}

export function createLoggingCommenter(): IssueCommenter {
  return {
    createComment(target, body) {
      const banner = [
        `----- factory dry-run comment on ${target.owner}/${target.repo}#${target.issueNumber} -----`,
        body,
        "----- end comment -----",
      ].join("\n");
      writeSync(1, `${banner}\n`);
      log.info("dry-run comment", {
        owner: target.owner,
        repo: target.repo,
        issue: target.issueNumber,
      });
      return Promise.resolve();
    },
  };
}

export function createOctokitCommenter(client: CommentApi): IssueCommenter {
  return {
    async createComment(target: CommentTarget, body: string) {
      await client.rest.issues.createComment({
        owner: target.owner,
        repo: target.repo,
        issue_number: target.issueNumber,
        body,
      });
    },
  };
}

export type ConnectInstallation = (config: AppConfig, installationId: number) => Promise<CommentApi>;

/**
 * Dry-run returns a commenter that prints the plan.
 * Otherwise `connect` builds an installation client and the comment is posted.
 */
export async function createCommenter(
  config: AppConfig,
  installationId: number | undefined,
  connect: ConnectInstallation,
): Promise<IssueCommenter> {
  if (config.dryRun) {
    return createLoggingCommenter();
  }
  if (installationId === undefined) {
    throw new Error("webhook payload is missing installation.id");
  }
  const client = await connect(config, installationId);
  return createOctokitCommenter(client);
}

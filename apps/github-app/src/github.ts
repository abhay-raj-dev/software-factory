import { createAppAuth } from "@octokit/auth-app";
import { Octokit } from "@octokit/rest";

import type { AppConfig } from "./config.js";
import type { CommentApi } from "./types.js";

/** Installation client that can post issue comments. */
export function connectGitHubApp(config: AppConfig, installationId: number): Promise<CommentApi> {
  if (!config.appId || !config.privateKey) {
    throw new Error("GitHub App id and private key are required");
  }
  const octokit = new Octokit({
    authStrategy: createAppAuth,
    auth: {
      appId: config.appId,
      privateKey: config.privateKey,
      installationId,
    },
  });
  return Promise.resolve({
    rest: {
      issues: {
        createComment: (params) => octokit.rest.issues.createComment(params),
      },
    },
  });
}

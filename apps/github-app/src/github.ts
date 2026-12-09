import { createAppAuth } from "@octokit/auth-app";
import { Octokit } from "@octokit/rest";

import type { AppConfig } from "./config.js";
import { readDefaultBranch } from "./repo-config.js";
import type { CommentApi, RepoConfigSource } from "./types.js";

function installationOctokit(config: AppConfig, installationId: number): Octokit {
  if (!config.appId || !config.privateKey) {
    throw new Error("GitHub App id and private key are required");
  }
  return new Octokit({
    authStrategy: createAppAuth,
    auth: {
      appId: config.appId,
      privateKey: config.privateKey,
      installationId,
    },
  });
}

/** Installation client that can post issue comments. */
export function connectGitHubApp(config: AppConfig, installationId: number): Promise<CommentApi> {
  const octokit = installationOctokit(config, installationId);
  return Promise.resolve({
    rest: {
      issues: {
        createComment: (params) => octokit.rest.issues.createComment(params),
      },
    },
  });
}

/**
 * Reads `.github/factory.yml` and `AGENTS.md` with the installation token.
 * The only ref passed to GitHub is the default branch the caller supplies.
 */
export function connectRepoSource(config: AppConfig, installationId: number): RepoConfigSource {
  const octokit = installationOctokit(config, installationId);
  return {
    read(repository, defaultBranch) {
      return readDefaultBranch(
        {
          getContent: (params) => octokit.rest.repos.getContent(params),
        },
        repository,
        defaultBranch,
      );
    },
  };
}

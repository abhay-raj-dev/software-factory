import { serve } from "@hono/node-server";

import { commenterForConfig, createApp } from "./app.js";
import { ConfigError, loadConfig } from "./config.js";
import { createCoreClient } from "./core-client.js";
import { connectGitHubApp, connectRepoSource } from "./github.js";
import { log } from "./log.js";

async function main(): Promise<void> {
  const config = loadConfig();
  const core = createCoreClient({
    baseUrl: config.coreBaseUrl,
    token: config.apiToken,
  });
  const app = createApp({
    config,
    core,
    commenterFor: commenterForConfig(config, connectGitHubApp),
    repoSourceFor: config.dryRun
      ? undefined
      : (installationId) => {
          if (installationId === undefined) {
            return Promise.reject(new Error("webhook payload is missing installation.id"));
          }
          return Promise.resolve(connectRepoSource(config, installationId));
        },
  });

  try {
    const health = await core.health();
    log.info("factory core reachable", { service: health.service, version: health.version });
  } catch (error) {
    log.info("factory core is not reachable yet", {
      error: error instanceof Error ? error.message : "unknown error",
    });
  }

  serve(
    {
      fetch: app.fetch,
      hostname: config.host,
      port: config.port,
    },
    (info) => {
      log.info("github app listening", {
        host: config.host,
        port: info.port,
        dryRun: config.dryRun,
        triggerLabel: config.triggerLabel,
        core: config.coreBaseUrl,
      });
    },
  );
}

main().catch((error: unknown) => {
  const message = error instanceof ConfigError || error instanceof Error ? error.message : "failed to start";
  log.error(message);
  process.exitCode = 1;
});

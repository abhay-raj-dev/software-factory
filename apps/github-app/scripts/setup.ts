/**
 * Register a GitHub App from apps/github-app/app.yml and write the
 * App id, webhook secret, and private-key path into the repository .env.
 * The PEM itself is apps/github-app/github-app.pem, which the Rust core
 * does not load.
 */
import { createServer, type Server } from "node:http";
import { readFileSync } from "node:fs";
import path from "node:path";
import { randomBytes } from "node:crypto";

import { parseAppManifest } from "../src/manifest.js";
import { SETUP_HELP, parseSetupArgs } from "../src/setup-cli.js";
import { createSetupHandler, installUrl } from "../src/setup-http.js";
import { APP_PRIVATE_KEY_FILENAME, writeEnvFile } from "../src/setup-env.js";
import { SetupError } from "../src/setup-error.js";

const repoRoot = path.resolve(import.meta.dirname, "../../..");

async function main(): Promise<void> {
  const args = parseSetupArgs(process.argv.slice(2));
  if (args.help) {
    process.stdout.write(SETUP_HELP);
    return;
  }

  const manifest = parseAppManifest(
    readFileSync(path.join(repoRoot, "apps/github-app/app.yml"), "utf8"),
  );
  const state = randomBytes(32).toString("hex");
  const redirectUrl = `http://127.0.0.1:${args.port}/callback`;
  const server = createServer();

  await new Promise<void>((resolve, reject) => {
    let settled = false;
    const finish = (error: Error | null): void => {
      if (settled) {
        return;
      }
      settled = true;
      server.close(() => {
        if (error === null) {
          resolve();
          return;
        }
        reject(error);
      });
    };
    // The open server keeps the process alive. Unref so a finished setup can exit
    // while this hour-long cap is still pending.
    const timer = setTimeout(() => {
      finish(new SetupError("setup timed out before GitHub redirected back. Run it again."));
    }, 55 * 60 * 1000);
    timer.unref();

    const handler = createSetupHandler({
      manifest,
      state,
      redirectUrl,
      port: args.port,
      prefill: { webhookUrl: args.webhookUrl, org: args.org, name: args.name },
      fetch: globalThis.fetch,
      writeEnv: (credentials) => {
        const envPath = path.join(repoRoot, ".env");
        const pemPath = path.join(repoRoot, "apps/github-app", APP_PRIVATE_KEY_FILENAME);
        writeEnvFile(envPath, path.join(repoRoot, ".env.example"), pemPath, credentials);
        const install = installUrl(credentials.slug);
        process.stdout.write(`Wrote ${envPath}\n`);
        process.stdout.write(`Private key: ${pemPath}\n`);
        process.stdout.write(`GitHub App ID: ${credentials.appId}\n`);
        if (install !== undefined) {
          process.stdout.write(`Install: ${install}\n`);
        }
        process.stdout.write("FACTORY_DRY_RUN was left unchanged.\n");
      },
      onDone: finish,
    });

    server.on("request", handler);
    listen(server, args.port)
      .then(() => {
        process.stdout.write(`Open http://127.0.0.1:${args.port}\n`);
        process.stdout.write(
          "Register the app in the browser. GitHub redirects back here and this command writes .env.\n",
        );
      })
      .catch((error: unknown) => {
        finish(error instanceof Error ? error : new SetupError("setup server failed to start"));
      });
  });
}

function listen(server: Server, port: number): Promise<void> {
  return new Promise((resolve, reject) => {
    const onError = (error: NodeJS.ErrnoException) => {
      if (error.code === "EADDRINUSE") {
        reject(new SetupError(`port ${port} is in use. Pass --port with a free port.`));
        return;
      }
      reject(error);
    };
    server.once("error", onError);
    server.listen(port, "127.0.0.1", () => {
      server.off("error", onError);
      resolve();
    });
  });
}

main().catch((error: unknown) => {
  const message = error instanceof Error ? error.message : "setup failed";
  process.stderr.write(`${message}\n`);
  process.exitCode = 1;
});

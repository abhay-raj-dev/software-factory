import { SetupError } from "./setup-error.js";

export type SetupArgs =
  | { help: true }
  | { help: false; port: number; webhookUrl?: string; org?: string; name?: string };

export function parseSetupArgs(argv: readonly string[]): SetupArgs {
  if (argv.includes("--help") || argv.includes("-h")) {
    return { help: true };
  }

  let port = 8787;
  let webhookUrl: string | undefined;
  let org: string | undefined;
  let name: string | undefined;

  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === "--port") {
      port = readPort(takeValue(argv, index, "--port"));
      index += 1;
      continue;
    }
    if (arg === "--webhook-url") {
      webhookUrl = takeValue(argv, index, "--webhook-url");
      index += 1;
      continue;
    }
    if (arg === "--org") {
      org = takeValue(argv, index, "--org");
      index += 1;
      continue;
    }
    if (arg === "--name") {
      name = takeValue(argv, index, "--name");
      index += 1;
      continue;
    }
    throw new SetupError(`unknown argument ${arg ?? ""}. Pass --help for usage.`);
  }

  const args: SetupArgs = { help: false, port };
  if (webhookUrl !== undefined) {
    args.webhookUrl = webhookUrl;
  }
  if (org !== undefined) {
    args.org = org;
  }
  if (name !== undefined) {
    args.name = name;
  }
  return args;
}

export const SETUP_HELP = `Register a least-privilege Software Factory GitHub App and write .env.

Usage:
  npm --prefix apps/github-app run setup -- [options]

Options:
  --webhook-url URL   Prefill the https webhook URL (smee.io or your public URL)
  --org LOGIN         Prefill an organization owner instead of your user account
  --name NAME         Prefill the GitHub App name
  --port PORT         Loopback port for the redirect (default 8787)
  --help              Show this help

Open the printed URL, confirm the permissions, and finish on GitHub.
The command writes GITHUB_APP_ID, GITHUB_WEBHOOK_SECRET, and
GITHUB_APP_PRIVATE_KEY_PATH into the repository .env, and the private key
to apps/github-app/github-app.pem. FACTORY_DRY_RUN is left as it is.
`;

function takeValue(argv: readonly string[], index: number, flag: string): string {
  const value = argv[index + 1];
  if (value === undefined || value.startsWith("--")) {
    throw new SetupError(`${flag} requires a value`);
  }
  return value;
}

function readPort(raw: string): number {
  if (!/^[0-9]+$/.test(raw)) {
    throw new SetupError("--port must be an integer from 1 to 65535");
  }
  const port = Number(raw);
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    throw new SetupError("--port must be an integer from 1 to 65535");
  }
  return port;
}

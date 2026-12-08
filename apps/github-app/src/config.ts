import { readFileSync } from "node:fs";

export class ConfigError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ConfigError";
  }
}

export interface AppConfig {
  host: string;
  port: number;
  webhookSecret: string;
  triggerLabel: string;
  coreBaseUrl: string;
  apiToken?: string;
  /** When true, plan comments are printed instead of posted to GitHub. */
  dryRun: boolean;
  appId?: string;
  privateKey?: string;
}

export type ReadFile = (path: string) => string;

/**
 * Read process environment into config.
 *
 * `readFile` loads `GITHUB_APP_PRIVATE_KEY_PATH`. Tests pass a fake.
 * An inline `GITHUB_APP_PRIVATE_KEY` wins over the path. Newlines may be
 * written as the two characters `\` and `n`.
 */
export function loadConfig(
  env: NodeJS.ProcessEnv = process.env,
  readFile: ReadFile = (path) => readFileSync(path, "utf8"),
): AppConfig {
  const webhookSecret = env.GITHUB_WEBHOOK_SECRET?.trim() ?? "";
  if (!webhookSecret) {
    throw new ConfigError(
      "GITHUB_WEBHOOK_SECRET is required. Copy .env.example to .env and set a local secret.",
    );
  }

  const appId = blankToUndefined(env.GITHUB_APP_ID);
  const privateKey = loadPrivateKey(env, readFile);
  const dryRun = readDryRun(env.FACTORY_DRY_RUN, Boolean(appId && privateKey));
  if (!dryRun && (!appId || !privateKey)) {
    throw new ConfigError("FACTORY_DRY_RUN=false requires GITHUB_APP_ID and a private key");
  }

  const coreBaseUrl = readHttpUrl(
    blankToUndefined(env.FACTORY_API_URL) ?? "http://127.0.0.1:8080",
    "FACTORY_API_URL",
  );

  return {
    host: blankToUndefined(env.GITHUB_APP_HOST) ?? "127.0.0.1",
    port: readPort(env.GITHUB_APP_PORT),
    webhookSecret,
    triggerLabel: blankToUndefined(env.FACTORY_TRIGGER_LABEL) ?? "factory",
    coreBaseUrl,
    apiToken: blankToUndefined(env.FACTORY_API_TOKEN),
    dryRun,
    appId,
    privateKey,
  };
}

function loadPrivateKey(env: NodeJS.ProcessEnv, readFile: ReadFile): string | undefined {
  const inline = env.GITHUB_APP_PRIVATE_KEY;
  if (inline && inline.trim()) {
    return inline.includes("\\n") ? inline.replaceAll("\\n", "\n") : inline;
  }
  const path = env.GITHUB_APP_PRIVATE_KEY_PATH?.trim();
  if (!path) {
    return undefined;
  }
  try {
    return readFile(path);
  } catch (error) {
    const detail = error instanceof Error ? error.message : "unreadable";
    throw new ConfigError(`could not read GITHUB_APP_PRIVATE_KEY_PATH (${path}): ${detail}`);
  }
}

function readDryRun(raw: string | undefined, credentialsPresent: boolean): boolean {
  const value = raw?.trim().toLowerCase() ?? "";
  if (value === "") {
    return !credentialsPresent;
  }
  if (value === "true" || value === "1") {
    return true;
  }
  if (value === "false" || value === "0") {
    return false;
  }
  throw new ConfigError("FACTORY_DRY_RUN must be true or false");
}

function readPort(raw: string | undefined): number {
  if (raw === undefined || raw.trim() === "") {
    return 3000;
  }
  const port = Number(raw);
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    throw new ConfigError("GITHUB_APP_PORT must be an integer from 1 to 65535");
  }
  return port;
}

function readHttpUrl(value: string, name: string): string {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    throw new ConfigError(`${name} must be an absolute http(s) URL`);
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    throw new ConfigError(`${name} must be an absolute http(s) URL`);
  }
  return url.origin;
}

function blankToUndefined(value: string | undefined): string | undefined {
  const trimmed = value?.trim() ?? "";
  return trimmed === "" ? undefined : trimmed;
}

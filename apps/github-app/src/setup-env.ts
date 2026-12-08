import { chmodSync, readFileSync, renameSync, unlinkSync, writeFileSync } from "node:fs";

import { grantsMatch, type AppManifest } from "./manifest.js";
import { SetupError } from "./setup-error.js";

export interface AppCredentials {
  appId: string;
  privateKey: string;
  webhookSecret: string;
  htmlUrl: string;
  slug: string;
}

const MANAGED_KEYS = ["GITHUB_APP_ID", "GITHUB_WEBHOOK_SECRET", "GITHUB_APP_PRIVATE_KEY"] as const;

type ManagedKey = (typeof MANAGED_KEYS)[number];

/**
 * Credentials produced by the manifest exchange, checked against `app.yml`
 * before anything is written. `client_secret` is intentionally dropped.
 */
export function parseConversionResponse(body: unknown, expected: AppManifest): AppCredentials {
  if (!isRecord(body)) {
    throw new SetupError("GitHub returned an unexpected manifest response");
  }
  const appId = readAppId(body.id);
  const privateKey = body.pem;
  if (typeof privateKey !== "string" || !privateKey.includes("PRIVATE KEY")) {
    throw new SetupError("GitHub response is missing the private key");
  }
  const webhookSecret = body.webhook_secret;
  if (typeof webhookSecret !== "string" || webhookSecret.trim() === "") {
    throw new SetupError("GitHub response is missing the webhook secret");
  }
  const permissions = readStringMap(body.permissions);
  const events = readStringList(body.events);
  if (!grantsMatch(permissions, events, expected)) {
    throw new SetupError(
      "GitHub registered a different permission set than apps/github-app/app.yml. Delete that app and run setup again without editing permissions. Credentials were not written.",
    );
  }
  return {
    appId,
    privateKey,
    webhookSecret,
    htmlUrl: typeof body.html_url === "string" ? body.html_url : "",
    slug: typeof body.slug === "string" ? body.slug : "",
  };
}

/** Merge the App id, webhook secret, and PEM into a .env file. Other keys stay put. */
export function renderEnvFile(existing: string | null, example: string, credentials: AppCredentials): string {
  const base = existing ?? example;
  if (base.trim() === "") {
    throw new SetupError("missing .env.example; cannot write .env");
  }
  const seen = new Set<ManagedKey>();
  const lines = base.split(/\r?\n/);
  const body = base.endsWith("\n") ? lines.slice(0, -1) : lines;
  const next = body.map((line) => {
    const key = assignmentKey(line);
    if (!isManagedKey(key)) {
      return line;
    }
    seen.add(key);
    return `${key}=${formatValue(key, credentials)}`;
  });
  for (const key of MANAGED_KEYS) {
    if (!seen.has(key)) {
      next.push(`${key}=${formatValue(key, credentials)}`);
    }
  }
  return `${next.join("\n")}\n`;
}

export function writeEnvFile(envPath: string, examplePath: string, credentials: AppCredentials): void {
  const existing = fileText(envPath);
  const example = existing === null ? readFileSync(examplePath, "utf8") : "";
  const next = renderEnvFile(existing, example, credentials);
  const tmp = `${envPath}.setup.tmp`;
  try {
    writeFileSync(tmp, next, { mode: 0o600 });
    renameSync(tmp, envPath);
    chmodSync(envPath, 0o600);
  } catch (error) {
    try {
      unlinkSync(tmp);
    } catch {
      // The temp file may not exist if the write itself failed.
    }
    throw error;
  }
}

/**
 * Quote a value for Node's `--env-file` loader.
 *
 * Single quotes keep newlines, backslashes, and double quotes as written.
 * Double quotes are the fallback when the value itself contains a single
 * quote; Node expands `\n` inside them, so a backslash in that fallback is refused.
 */
export function quoteEnv(value: string): string {
  if (!value.includes("'")) {
    return `'${value}'`;
  }
  if (!value.includes('"') && !value.includes("\\")) {
    return `"${value}"`;
  }
  throw new SetupError(
    "credential contains a single quote plus a double quote or backslash, so it cannot be written to .env unambiguously",
  );
}

function formatValue(key: ManagedKey, credentials: AppCredentials): string {
  if (key === "GITHUB_APP_ID") {
    return credentials.appId;
  }
  if (key === "GITHUB_WEBHOOK_SECRET") {
    return quoteEnv(credentials.webhookSecret);
  }
  return quoteEnv(credentials.privateKey);
}

function assignmentKey(line: string): string | undefined {
  const match = /^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)=/.exec(line);
  return match?.[1];
}

function isManagedKey(key: string | undefined): key is ManagedKey {
  return MANAGED_KEYS.some((candidate) => candidate === key);
}

function fileText(path: string): string | null {
  try {
    return readFileSync(path, "utf8");
  } catch (error) {
    if (isNotFound(error)) {
      return null;
    }
    throw error;
  }
}

function isNotFound(error: unknown): boolean {
  return typeof error === "object" && error !== null && "code" in error && error.code === "ENOENT";
}

function readAppId(value: unknown): string {
  const appId = typeof value === "number" && Number.isSafeInteger(value) ? String(value) : "";
  const fromString = typeof value === "string" ? value.trim() : appId;
  if (!/^[0-9]+$/.test(fromString) || fromString === "0") {
    throw new SetupError("GitHub response is missing the app id");
  }
  return fromString;
}

function readStringMap(value: unknown): Record<string, string> {
  if (!isRecord(value)) {
    throw new SetupError("GitHub response is missing permissions");
  }
  const permissions: Record<string, string> = {};
  for (const [name, access] of Object.entries(value)) {
    if (typeof access !== "string") {
      throw new SetupError("GitHub response has a non-string permission");
    }
    permissions[name] = access;
  }
  return permissions;
}

function readStringList(value: unknown): string[] {
  if (!Array.isArray(value)) {
    throw new SetupError("GitHub response is missing events");
  }
  return value.map((event) => {
    if (typeof event !== "string") {
      throw new SetupError("GitHub response has a non-string event");
    }
    return event;
  });
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

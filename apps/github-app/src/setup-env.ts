import { chmodSync, readFileSync, renameSync, unlinkSync, writeFileSync } from "node:fs";

import { grantsMatch, type AppManifest } from "./manifest.js";
import { isRecord, SetupError } from "./setup-error.js";

export interface AppCredentials {
  appId: string;
  privateKey: string;
  webhookSecret: string;
  htmlUrl: string;
  slug: string;
}

/**
 * PEM file name relative to `apps/github-app`, which is the app's working
 * directory. The repository `.env` stores this path, not the key. The Rust
 * core loads that `.env` and must not receive the key (D5).
 */
export const APP_PRIVATE_KEY_FILENAME = "github-app.pem";

export interface EnvUpdate {
  appId: string;
  webhookSecret: string;
  privateKeyPath: string;
}

const WRITTEN_KEYS = ["GITHUB_APP_ID", "GITHUB_WEBHOOK_SECRET", "GITHUB_APP_PRIVATE_KEY_PATH"] as const;

/** Dropped from the root `.env` so a previous inline key cannot linger. */
const STRIPPED_KEYS = ["GITHUB_APP_PRIVATE_KEY"] as const;

const MANAGED_KEYS = new Set<string>([...WRITTEN_KEYS, ...STRIPPED_KEYS]);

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

/**
 * Merge the app id, webhook secret, and private-key path into a `.env` file.
 * A previous inline `GITHUB_APP_PRIVATE_KEY`, including a quoted value that
 * spans lines, is removed. Other keys stay put.
 */
export function renderEnvFile(existing: string | null, example: string, update: EnvUpdate): string {
  const base = existing ?? example;
  if (base.trim() === "") {
    throw new SetupError("missing .env.example; cannot write .env");
  }
  const privateKeyPath = assertKeyPath(update.privateKeyPath);
  const lines = base.split(/\r?\n/);
  const body = base.endsWith("\n") ? lines.slice(0, -1) : lines;
  const kept: string[] = [];
  for (let index = 0; index < body.length; index += 1) {
    const line = body[index] ?? "";
    const key = assignmentKey(line);
    if (key !== undefined && MANAGED_KEYS.has(key)) {
      index += quotedContinuationLines(line, body, index + 1);
      continue;
    }
    kept.push(line);
  }
  kept.push(`GITHUB_APP_ID=${update.appId}`);
  kept.push(`GITHUB_WEBHOOK_SECRET=${quoteEnv(update.webhookSecret)}`);
  kept.push(`GITHUB_APP_PRIVATE_KEY_PATH=${privateKeyPath}`);
  return `${kept.join("\n")}\n`;
}

export function writeEnvFile(
  envPath: string,
  examplePath: string,
  pemPath: string,
  credentials: AppCredentials,
): void {
  writePrivateKey(pemPath, credentials.privateKey);
  const existing = fileText(envPath);
  const example = existing === null ? readFileSync(examplePath, "utf8") : "";
  const next = renderEnvFile(existing, example, {
    appId: credentials.appId,
    webhookSecret: credentials.webhookSecret,
    privateKeyPath: APP_PRIVATE_KEY_FILENAME,
  });
  writeAtomic(envPath, next);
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

function assertKeyPath(value: string): string {
  if (value !== APP_PRIVATE_KEY_FILENAME) {
    throw new SetupError("private key path must be github-app.pem");
  }
  return value;
}

/**
 * How many lines after `first` belong to its quoted value.
 * A quote that opens and does not close on the assignment line runs until
 * the line that contains the closing quote.
 */
function quotedContinuationLines(first: string, lines: readonly string[], start: number): number {
  const eq = first.indexOf("=");
  const value = eq < 0 ? "" : first.slice(eq + 1).trimStart();
  const quote = value[0];
  if ((quote !== "'" && quote !== '"') || value.slice(1).includes(quote)) {
    return 0;
  }
  let skipped = 0;
  for (let index = start; index < lines.length; index += 1) {
    skipped += 1;
    if ((lines[index] ?? "").includes(quote)) {
      return skipped;
    }
  }
  return skipped;
}

function assignmentKey(line: string): string | undefined {
  const match = /^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)=/.exec(line);
  return match?.[1];
}

function writePrivateKey(pemPath: string, pem: string): void {
  const text = pem.endsWith("\n") ? pem : `${pem}\n`;
  writeAtomic(pemPath, text);
}

function writeAtomic(path: string, contents: string): void {
  const tmp = `${path}.setup.tmp`;
  try {
    writeFileSync(tmp, contents, { mode: 0o600 });
    renameSync(tmp, path);
    chmodSync(path, 0o600);
  } catch (error) {
    try {
      unlinkSync(tmp);
    } catch {
      // The temp file may not exist if the write itself failed.
    }
    throw error;
  }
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

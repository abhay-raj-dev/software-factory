import { parseDocument } from "yaml";

import { isRecord, SetupError } from "./setup-error.js";

export class ManifestError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ManifestError";
  }
}

/** Repository permissions the v1 manifest must not request. */
export const REFUSED_PERMISSIONS = ["actions", "administration", "secrets", "workflows"] as const;

/** GitHub rejects an app name longer than this. */
export const GITHUB_APP_NAME_MAX = 34;

export type PermissionAccess = "read" | "write";

export interface AppManifest {
  name: string;
  description: string;
  url: string;
  public: boolean;
  permissions: Readonly<Record<string, PermissionAccess>>;
  events: readonly string[];
}

export interface RegistrationManifest {
  name: string;
  description: string;
  url: string;
  public: boolean;
  hook_attributes: { url: string; active: true };
  redirect_url: string;
  default_permissions: Record<string, PermissionAccess>;
  default_events: string[];
}

const MANIFEST_FIELDS = new Set([
  "name",
  "description",
  "url",
  "public",
  "default_permissions",
  "default_events",
]);

/**
 * Parse `app.yml`. Unknown fields throw so a new permission cannot hide
 * outside `default_permissions`.
 */
export function parseAppManifest(text: string): AppManifest {
  const document = parseDocument(text, { uniqueKeys: true, strict: true });
  if (document.errors.length > 0) {
    throw new ManifestError(document.errors.map((error) => error.message).join("; "));
  }
  const parsed: unknown = document.toJS();
  if (!isRecord(parsed)) {
    throw new ManifestError("manifest must be a map");
  }
  for (const key of Object.keys(parsed)) {
    if (!MANIFEST_FIELDS.has(key)) {
      throw new ManifestError(`unexpected manifest field ${key}`);
    }
  }

  const name = requiredString(parsed, "name");
  const description = requiredString(parsed, "description");
  const url = requiredString(parsed, "url");
  if (!url.startsWith("https://")) {
    throw new ManifestError("url must be an https URL");
  }
  if (typeof parsed.public !== "boolean") {
    throw new ManifestError("public must be true or false");
  }
  const permissions = readPermissions(parsed.default_permissions);
  const events = readEvents(parsed.default_events);
  return { name, description, url, public: parsed.public, permissions, events };
}

export function assertNoRefusedPermissions(manifest: AppManifest): void {
  const present = REFUSED_PERMISSIONS.filter((name) => manifest.permissions[name] !== undefined);
  if (present.length > 0) {
    throw new ManifestError(`manifest requests refused permissions: ${present.join(", ")}`);
  }
}

/** Private, least-privilege registration. Setup refuses anything else. */
export function assertRegistrationPolicy(manifest: AppManifest): void {
  assertNoRefusedPermissions(manifest);
  if (manifest.public) {
    throw new ManifestError("refusing to register a public GitHub App");
  }
}

export function buildRegistrationManifest(
  manifest: AppManifest,
  input: { name?: string; webhookUrl: string; redirectUrl: string },
): RegistrationManifest {
  assertRegistrationPolicy(manifest);
  const name = (input.name ?? manifest.name).trim();
  if (!isAppName(name)) {
    throw new SetupError(`app name must be 1 to ${GITHUB_APP_NAME_MAX} characters without control characters`);
  }
  return {
    name,
    description: manifest.description,
    url: manifest.url,
    public: manifest.public,
    hook_attributes: { url: assertPublicHttpsUrl(input.webhookUrl), active: true },
    redirect_url: assertLoopbackRedirect(input.redirectUrl),
    default_permissions: { ...manifest.permissions },
    default_events: [...manifest.events],
  };
}

export function githubRegistrationAction(state: string, org?: string): string {
  if (!/^[a-f0-9]{64}$/.test(state)) {
    throw new SetupError("setup state is invalid");
  }
  const base =
    org === undefined
      ? "https://github.com/settings/apps/new"
      : `https://github.com/organizations/${encodeURIComponent(assertOrgSlug(org))}/settings/apps/new`;
  return `${base}?state=${state}`;
}

export function grantsMatch(
  permissions: Readonly<Record<string, string>>,
  events: readonly string[],
  expected: AppManifest,
): boolean {
  const actualKeys = Object.keys(permissions).sort();
  const expectedKeys = Object.keys(expected.permissions).sort();
  if (actualKeys.length !== expectedKeys.length) {
    return false;
  }
  for (const [index, key] of actualKeys.entries()) {
    if (key !== expectedKeys[index] || permissions[key] !== expected.permissions[key]) {
      return false;
    }
  }
  const actualEvents = [...events].sort();
  const expectedEvents = [...expected.events].sort();
  return (
    actualEvents.length === expectedEvents.length &&
    actualEvents.every((event, index) => event === expectedEvents[index])
  );
}

export function assertPublicHttpsUrl(raw: string): string {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    throw new SetupError("webhook URL must be an absolute https URL");
  }
  if (url.protocol !== "https:") {
    throw new SetupError("webhook URL must use https");
  }
  if (url.username !== "" || url.password !== "") {
    throw new SetupError("webhook URL must not include credentials");
  }
  const host = url.hostname.replaceAll("[", "").replaceAll("]", "").toLowerCase();
  if (
    host === "localhost" ||
    host === "127.0.0.1" ||
    host === "::1" ||
    host === "0.0.0.0" ||
    host.endsWith(".localhost")
  ) {
    throw new SetupError(
      "webhook URL must be reachable by GitHub. Use an https tunnel such as https://smee.io",
    );
  }
  return url.toString();
}

export function assertOrgSlug(raw: string): string {
  const org = raw.trim();
  if (!/^[A-Za-z0-9-]{1,39}$/.test(org) || org.startsWith("-") || org.endsWith("-")) {
    throw new SetupError("organization login must be 1 to 39 letters, numbers, or hyphens");
  }
  return org;
}

export function assertLoopbackRedirect(raw: string): string {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    throw new SetupError("redirect URL must be a loopback http URL");
  }
  if (url.protocol !== "http:" || url.hostname !== "127.0.0.1" || url.pathname !== "/callback") {
    throw new SetupError("redirect URL must be http://127.0.0.1:<port>/callback");
  }
  if (url.username !== "" || url.password !== "" || url.search !== "" || url.hash !== "") {
    throw new SetupError("redirect URL must not include credentials or a query");
  }
  return url.toString();
}

function isAppName(name: string): boolean {
  if (name.length < 1 || name.length > GITHUB_APP_NAME_MAX) {
    return false;
  }
  for (const char of name) {
    const code = char.codePointAt(0) ?? 0;
    if (code < 32 || code === 127) {
      return false;
    }
  }
  return true;
}

function requiredString(doc: Readonly<Record<string, unknown>>, key: string): string {
  const value = doc[key];
  if (typeof value !== "string" || value.trim() === "") {
    throw new ManifestError(`${key} must be a string`);
  }
  return value.trim();
}

function readPermissions(value: unknown): Record<string, PermissionAccess> {
  if (!isRecord(value)) {
    throw new ManifestError("default_permissions must be a map");
  }
  const permissions: Record<string, PermissionAccess> = {};
  for (const [name, access] of Object.entries(value)) {
    if (!/^[a-z_]+$/.test(name)) {
      throw new ManifestError(`invalid permission name ${name}`);
    }
    if (access !== "read" && access !== "write") {
      throw new ManifestError(`${name} access must be read or write`);
    }
    permissions[name] = access;
  }
  if (Object.keys(permissions).length === 0) {
    throw new ManifestError("default_permissions is empty");
  }
  return permissions;
}

function readEvents(value: unknown): string[] {
  if (!Array.isArray(value) || value.length === 0) {
    throw new ManifestError("default_events must be a non-empty list");
  }
  const events: string[] = [];
  for (const event of value) {
    if (typeof event !== "string" || !/^[a-z_]+$/.test(event)) {
      throw new ManifestError("default_events entries must be event names");
    }
    if (events.includes(event)) {
      throw new ManifestError(`duplicate event ${event}`);
    }
    events.push(event);
  }
  return events;
}


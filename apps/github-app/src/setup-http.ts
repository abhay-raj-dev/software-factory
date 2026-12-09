import { timingSafeEqual } from "node:crypto";
import type { IncomingMessage, ServerResponse } from "node:http";

import {
  assertOrgSlug,
  buildRegistrationManifest,
  githubRegistrationAction,
  GITHUB_APP_NAME_MAX,
  REFUSED_PERMISSIONS,
  type AppManifest,
  type RegistrationManifest,
} from "./manifest.js";
import { parseConversionResponse, type AppCredentials } from "./setup-env.js";
import { isRecord, SetupError } from "./setup-error.js";

export interface SetupPrefill {
  webhookUrl?: string;
  org?: string;
  name?: string;
}

export interface SetupHttpDeps {
  manifest: AppManifest;
  state: string;
  /** Loopback port this server is bound to. `Host` must be `127.0.0.1` or `localhost` on that port. */
  port: number;
  redirectUrl: string;
  prefill: SetupPrefill;
  fetch: typeof fetch;
  writeEnv: (credentials: AppCredentials) => void;
  onDone?: (error: Error | null) => void;
}

interface PendingRegistration {
  finished: boolean;
}

/**
 * Local manifest flow. The browser posts the manifest to GitHub, GitHub
 * redirects back with a code, and this handler exchanges it.
 */
export function createSetupHandler(
  deps: SetupHttpDeps,
): (req: IncomingMessage, res: ServerResponse) => void {
  const pending: PendingRegistration = { finished: false };
  return (req, res) => {
    void route(req, res, deps, pending).catch((error: unknown) => {
      if (res.headersSent) {
        res.end();
        return;
      }
      const message = error instanceof Error ? error.message : "setup failed";
      const status = error instanceof SetupError ? 400 : 500;
      send(res, status, `${message}\n`, "text/plain");
    });
  };
}

export function renderIndexPage(manifest: AppManifest, prefill: SetupPrefill, state: string): string {
  const name = prefill.name?.trim() || manifest.name;
  const org = prefill.org ?? "";
  const webhook = prefill.webhookUrl ?? "";
  const orgChecked = org !== "";
  const permissionRows = Object.entries(manifest.permissions)
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([permission, access]) => `<li><code>${escapeHtml(permission)}</code>: ${escapeHtml(access)}</li>`)
    .join("");
  const eventItems = [...manifest.events]
    .sort()
    .map((event) => `<li><code>${escapeHtml(event)}</code></li>`)
    .join("");
  const refused = [...REFUSED_PERMISSIONS]
    .sort()
    .map((permission) => `<code>${escapeHtml(permission)}</code>`)
    .join(", ");
  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Register Software Factory</title>
  <style>
    body { font: 16px/1.45 system-ui, sans-serif; max-width: 40rem; margin: 2rem auto; padding: 0 1rem; color: #1c1917; }
    code { font-family: ui-monospace, monospace; }
    label { display: block; margin: 0.8rem 0 0.2rem; }
    input[type="text"], input[type="url"] { width: 100%; box-sizing: border-box; padding: 0.4rem; }
    button { margin-top: 1rem; padding: 0.45rem 0.8rem; }
    .choices label { display: inline; margin-right: 1rem; }
  </style>
</head>
<body>
  <h1>Register a GitHub App</h1>
  <p>This registers the grant in <code>apps/github-app/app.yml</code> on the account you choose. The private key is written to <code>apps/github-app/github-app.pem</code>. The Rust core does not receive it.</p>
  <h2>Permissions</h2>
  <ul>${permissionRows}</ul>
  <h2>Events</h2>
  <ul>${eventItems}</ul>
  <p>Not requested: ${refused}.</p>
  <form method="post" action="/register">
    <label for="name">App name</label>
    <input type="hidden" name="state" value="${escapeHtml(state)}">
    <input id="name" name="name" type="text" required maxlength="${GITHUB_APP_NAME_MAX}" value="${escapeHtml(name)}">
    <label for="webhook_url">Webhook URL</label>
    <input id="webhook_url" name="webhook_url" type="url" required placeholder="https://smee.io/CHANNEL" value="${escapeHtml(webhook)}">
    <p>GitHub must be able to reach this URL. For a laptop, open <a href="https://smee.io">smee.io</a>, start a channel, and paste it here.</p>
    <div class="choices">
      <label><input type="radio" name="account" value="user"${orgChecked ? "" : " checked"}> Personal account</label>
      <label><input type="radio" name="account" value="org"${orgChecked ? " checked" : ""}> Organization</label>
    </div>
    <label for="org">Organization login</label>
    <input id="org" name="org" type="text" autocapitalize="none" spellcheck="false" value="${escapeHtml(org)}" placeholder="required when the owner is an organization">
    <button type="submit">Continue to GitHub</button>
  </form>
</body>
</html>
`;
}

export function renderForwardPage(action: string, manifest: RegistrationManifest): string {
  const payload = escapeHtml(JSON.stringify(manifest));
  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Continue to GitHub</title>
</head>
<body>
  <p>Continue to GitHub to create the app. You can change the name there. Leave the permissions as they are.</p>
  <form id="register" action="${escapeHtml(action)}" method="post">
    <input type="hidden" name="manifest" value="${payload}">
    <button type="submit">Create GitHub App</button>
  </form>
  <script>document.getElementById("register").submit()</script>
</body>
</html>
`;
}

export function renderSuccessPage(credentials: AppCredentials): string {
  const appUrl = safeGitHubUrl(credentials.htmlUrl);
  const install = installUrl(credentials.slug);
  const links = [
    appUrl === undefined ? "" : `<li><a href="${escapeHtml(appUrl)}">App settings</a></li>`,
    install === undefined ? "" : `<li><a href="${escapeHtml(install)}">Install the app</a></li>`,
  ].join("");
  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>GitHub App registered</title>
</head>
<body>
  <h1>Credentials saved</h1>
  <p>GitHub App ID <code>${escapeHtml(credentials.appId)}</code>. The private key is in <code>apps/github-app/github-app.pem</code>. The repository <code>.env</code> has the app id, the webhook secret, and the key path. Dry-run was left unchanged.</p>
  <ul>${links}</ul>
  <p>You can close this tab and stop the setup command.</p>
</body>
</html>
`;
}

export function installUrl(slug: string): string | undefined {
  if (!/^[A-Za-z0-9-]+$/.test(slug)) {
    return undefined;
  }
  return `https://github.com/apps/${slug}/installations/new`;
}

export function safeGitHubUrl(value: string): string | undefined {
  try {
    const url = new URL(value);
    if (url.protocol !== "https:" || url.hostname !== "github.com") {
      return undefined;
    }
    return url.toString();
  } catch {
    return undefined;
  }
}

async function route(
  req: IncomingMessage,
  res: ServerResponse,
  deps: SetupHttpDeps,
  pending: PendingRegistration,
): Promise<void> {
  assertLocalRequest(req, deps.port);
  const url = new URL(req.url ?? "/", "http://127.0.0.1");
  if ((req.method === "GET" || req.method === "HEAD") && (url.pathname === "/" || url.pathname === "/setup")) {
    send(res, 200, renderIndexPage(deps.manifest, deps.prefill, deps.state), "text/html");
    return;
  }
  if (req.method === "POST" && url.pathname === "/register") {
    const registration = await readRegistration(req, deps);
    send(res, 200, renderForwardPage(registration.action, registration.manifest), "text/html");
    return;
  }
  if (req.method === "GET" && url.pathname === "/callback") {
    await completeRegistration(url, res, deps, pending);
    return;
  }
  send(res, 404, "not found\n", "text/plain");
}

async function readRegistration(
  req: IncomingMessage,
  deps: SetupHttpDeps,
): Promise<{ action: string; manifest: RegistrationManifest }> {
  const body = await readBody(req, 16 * 1024);
  const params = new URLSearchParams(body);
  if (!statesMatch(deps.state, params.get("state") ?? "")) {
    throw new SetupError("setup state did not match. Run setup again.");
  }
  const account = params.get("account") ?? "user";
  const org = account === "org" ? assertOrgSlug(params.get("org") ?? "") : undefined;
  if (account !== "user" && account !== "org") {
    throw new SetupError("account must be user or org");
  }
  const manifest = buildRegistrationManifest(deps.manifest, {
    name: params.get("name") ?? undefined,
    webhookUrl: params.get("webhook_url") ?? "",
    redirectUrl: deps.redirectUrl,
  });
  return { action: githubRegistrationAction(deps.state, org), manifest };
}

async function completeRegistration(
  url: URL,
  res: ServerResponse,
  deps: SetupHttpDeps,
  pending: PendingRegistration,
): Promise<void> {
  if (pending.finished) {
    throw new SetupError("this setup session already finished. Run setup again.");
  }
  const state = url.searchParams.get("state") ?? "";
  if (!statesMatch(deps.state, state)) {
    throw new SetupError("setup state did not match. Run setup again.");
  }
  const code = url.searchParams.get("code") ?? "";
  if (!/^[A-Za-z0-9]+$/.test(code) || code.length > 200) {
    throw new SetupError("GitHub did not return a usable code.");
  }
  pending.finished = true;
  try {
    const credentials = await exchangeCode(deps, code);
    try {
      deps.writeEnv(credentials);
    } catch (error) {
      const detail = error instanceof Error ? error.message : "could not write credentials";
      throw new SetupError(
        `GitHub created the app, but saving credentials failed (${detail}). Delete that app, or generate a new private key from its settings page, then run setup again.`,
      );
    }
    send(res, 200, renderSuccessPage(credentials), "text/html", () => {
      deps.onDone?.(null);
    });
  } catch (error) {
    const failure = error instanceof Error ? error : new SetupError("setup failed");
    if (!res.headersSent) {
      const status = failure instanceof SetupError ? 400 : 500;
      send(res, status, `${failure.message}\n`, "text/plain", () => {
        deps.onDone?.(failure);
      });
      return;
    }
    deps.onDone?.(failure);
  }
}

async function exchangeCode(deps: SetupHttpDeps, code: string): Promise<AppCredentials> {
  const response = await deps.fetch(
    `https://api.github.com/app-manifests/${encodeURIComponent(code)}/conversions`,
    {
      method: "POST",
      headers: {
        accept: "application/vnd.github+json",
        "content-type": "application/json",
        "user-agent": "software-factory-setup",
        "x-github-api-version": "2022-11-28",
      },
      body: "{}",
      signal: AbortSignal.timeout(30_000),
    },
  );
  const text = await response.text();
  if (!response.ok) {
    throw new SetupError(
      `GitHub manifest exchange failed (${response.status}). ${githubErrorMessage(text)} Run setup again.`,
    );
  }
  let body: unknown;
  try {
    body = JSON.parse(text) as unknown;
  } catch {
    throw new SetupError("GitHub returned a non-JSON manifest response");
  }
  return parseConversionResponse(body, deps.manifest);
}

function githubErrorMessage(text: string): string {
  try {
    const parsed: unknown = JSON.parse(text);
    if (isRecord(parsed) && typeof parsed.message === "string") {
      return parsed.message.replaceAll(/[\r\n]/g, " ").slice(0, 200);
    }
  } catch {
    // Ignore a non-JSON error body. It is not shown.
  }
  return "request rejected";
}

function assertLocalRequest(req: IncomingMessage, port: number): void {
  const host = req.headers.host?.toLowerCase();
  if (host !== `127.0.0.1:${port}` && host !== `localhost:${port}`) {
    throw new SetupError("setup only accepts requests to 127.0.0.1 or localhost");
  }
  if (req.headers["sec-fetch-site"] === "cross-site") {
    throw new SetupError("cross-site setup requests are refused");
  }
}

function statesMatch(expected: string, received: string): boolean {
  const left = Buffer.from(expected);
  const right = Buffer.from(received);
  if (left.length !== right.length || left.length === 0) {
    return false;
  }
  return timingSafeEqual(left, right);
}

function readBody(req: IncomingMessage, limit: number): Promise<string> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    let total = 0;
    let failed = false;
    req.on("data", (chunk: Buffer | string) => {
      if (failed) {
        return;
      }
      const buf = typeof chunk === "string" ? Buffer.from(chunk) : chunk;
      total += buf.length;
      if (total > limit) {
        failed = true;
        req.pause();
        reject(new SetupError("request body is too large"));
        return;
      }
      chunks.push(buf);
    });
    req.on("end", () => {
      if (!failed) {
        resolve(Buffer.concat(chunks).toString("utf8"));
      }
    });
    req.on("error", () => {
      if (!failed) {
        failed = true;
        reject(new SetupError("could not read the request body"));
      }
    });
  });
}

function send(
  res: ServerResponse,
  status: number,
  body: string,
  type: string,
  onFinish?: () => void,
): void {
  res.writeHead(status, {
    "content-type": `${type}; charset=utf-8`,
    "cache-control": "no-store",
    "x-content-type-options": "nosniff",
  });
  res.end(body, onFinish);
}

function escapeHtml(value: string): string {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}


import { createServer, request as httpRequest, type Server } from "node:http";
import { readFileSync } from "node:fs";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";

import { parseAppManifest } from "../src/manifest.js";
import { parseSetupArgs } from "../src/setup-cli.js";
import { createSetupHandler, installUrl } from "../src/setup-http.js";
import type { AppCredentials } from "../src/setup-env.js";
import { SetupError } from "../src/setup-error.js";

const repoRoot = path.resolve(import.meta.dirname, "../../..");
const manifest = parseAppManifest(readFileSync(path.join(repoRoot, "apps/github-app/app.yml"), "utf8"));
const state = "ab".repeat(32);
const pem = "-----BEGIN RSA PRIVATE KEY-----\nPEM-BYTES-not-for-the-page\n-----END RSA PRIVATE KEY-----\n";
const clientSecret = "client-secret-should-not-leak";

describe("setup args", () => {
  it("defaults the loopback port and reads optional flags", () => {
    expect(parseSetupArgs([])).toEqual({ help: false, port: 8787 });
    expect(
      parseSetupArgs(["--port", "9", "--org", "acme", "--name", "Factory", "--webhook-url", "https://smee.io/x"]),
    ).toEqual({
      help: false,
      port: 9,
      org: "acme",
      name: "Factory",
      webhookUrl: "https://smee.io/x",
    });
  });

  it("rejects unknown flags and a missing value", () => {
    expect(() => parseSetupArgs(["--force"])).toThrow(SetupError);
    expect(() => parseSetupArgs(["--port"])).toThrow(/--port/);
    expect(parseSetupArgs(["--help"])).toEqual({ help: true });
  });
});

const openServers: Server[] = [];

describe("setup http", () => {
  afterEach(async () => {
    await Promise.all(openServers.splice(0).map((server) => closeServer(server)));
  });

  it("shows the grant and posts that same grant to GitHub", async () => {
    const ctx = await start();
    const index = await request(ctx.port, "GET", "/");
    expect(index.status).toBe(200);
    expect(index.text).toContain("<code>contents</code>: write");
    expect(index.text).toContain("<code>issues</code>: write");
    expect(index.text).toContain("<code>metadata</code>: read");
    expect(index.text).toContain("<code>pull_requests</code>: write");
    expect(index.text).toContain("<code>issue_comment</code>");
    expect(index.text).toContain("workflows");
    expect(index.text).not.toContain(pem);

    const posted = await request(ctx.port, "POST", "/register", registrationBody());
    expect(posted.status).toBe(200);
    expect(posted.text).toContain(`https://github.com/organizations/acme/settings/apps/new?state=${state}`);
    expect(posted.text).toContain(`${ctx.redirectUrl}`);
    expect(posted.text).toContain("contents");
    expect(posted.text).not.toContain("callback_urls");
    expect(posted.text).not.toContain("workflows");
  });

  it("rejects a webhook GitHub cannot reach", async () => {
    const ctx = await start();
    const response = await request(
      ctx.port,
      "POST",
      "/register",
      registrationBody({ webhook_url: "https://127.0.0.1/hook", account: "user", org: "" }),
    );
    expect(response.status).toBe(400);
    expect(response.text).toMatch(/https/);
    expect(response.text).not.toContain("settings/apps/new");
  });

  it("rejects registration without the setup nonce, a foreign host, or a cross-site fetch", async () => {
    const ctx = await start();
    const missing = await request(
      ctx.port,
      "POST",
      "/register",
      new URLSearchParams({
        name: "Software Factory",
        webhook_url: "https://attacker.example/hook",
        account: "user",
      }).toString(),
    );
    expect(missing.status).toBe(400);
    expect(missing.text).toMatch(/state/);
    expect(missing.text).not.toContain("settings/apps/new");

    const wrong = await request(ctx.port, "POST", "/register", registrationBody({ state: "nope" }));
    expect(wrong.status).toBe(400);
    expect(wrong.text).not.toContain("settings/apps/new");

    const foreignHost = await rawRequest(ctx.port, {
      method: "POST",
      path: "/register",
      headers: { host: `evil.example:${ctx.port}`, "content-type": "application/x-www-form-urlencoded" },
      body: registrationBody(),
    });
    expect(foreignHost.status).toBe(400);
    expect(foreignHost.text).toMatch(/127\.0\.0\.1/);
    expect(foreignHost.text).not.toContain("settings/apps/new");

    const crossSite = await rawRequest(ctx.port, {
      method: "POST",
      path: "/register",
      headers: {
        host: `127.0.0.1:${ctx.port}`,
        "content-type": "application/x-www-form-urlencoded",
        "sec-fetch-site": "cross-site",
      },
      body: registrationBody(),
    });
    expect(crossSite.status).toBe(400);
    expect(crossSite.text).toMatch(/cross-site/);

    const local = await rawRequest(ctx.port, {
      method: "POST",
      path: "/register",
      headers: {
        host: `localhost:${ctx.port}`,
        "content-type": "application/x-www-form-urlencoded",
      },
      body: registrationBody(),
    });
    expect(local.status).toBe(200);
    expect(local.text).toContain("https://github.com/organizations/acme/settings/apps/new");
  });

  it("writes credentials only when the registered grant matches", async () => {
    const ctx = await start();
    const ok = await request(ctx.port, "GET", `/callback?code=abc123&state=${state}`);
    expect(ok.status).toBe(200);
    expect(ctx.fetchUrls).toEqual(["https://api.github.com/app-manifests/abc123/conversions"]);
    expect(ctx.written).toHaveLength(1);
    expect(ctx.written[0]?.privateKey).toBe(pem);
    expect(ok.text).toContain("12345");
    expect(ok.text).toContain(installUrl("software-factory"));
    expect(ok.text).not.toContain(pem);
    expect(ok.text).not.toContain(clientSecret);
    expect(ok.text).not.toContain("whsec-generated");

    const again = await start({ permissions: { ...manifest.permissions, workflows: "write" } });
    const rejected = await request(again.port, "GET", `/callback?code=abc123&state=${state}`);
    expect(rejected.status).toBe(400);
    expect(rejected.text).toMatch(/were not written/);
    expect(again.written).toHaveLength(0);
    expect(rejected.text).not.toContain(pem);
    expect(rejected.text).not.toContain(clientSecret);
  });

  it("does not exchange a callback whose state does not match", async () => {
    const ctx = await start();
    const response = await request(ctx.port, "GET", "/callback?code=abc123&state=nope");
    expect(response.status).toBe(400);
    expect(ctx.fetchUrls).toEqual([]);
    expect(ctx.written).toHaveLength(0);
  });

  it("reports exchange and save failures without echoing the private key", async () => {
    const rejected = await start({ status: 422, message: "bad code" });
    const exchange = await request(rejected.port, "GET", `/callback?code=abc123&state=${state}`);
    expect(exchange.status).toBe(400);
    expect(exchange.text).toMatch(/422/);
    expect(exchange.text).toMatch(/Run setup again/);
    expect(exchange.text).not.toContain(pem);
    expect(exchange.text).not.toContain(clientSecret);
    expect(rejected.written).toHaveLength(0);

    const replay = await start();
    const first = await request(replay.port, "GET", `/callback?code=abc123&state=${state}`);
    expect(first.status).toBe(200);
    const second = await request(replay.port, "GET", `/callback?code=abc123&state=${state}`);
    expect(second.status).toBe(400);
    expect(second.text).toMatch(/already finished/);
    expect(replay.fetchUrls).toHaveLength(1);

    const unsaved = await start({ writeError: new Error("EACCES") });
    const save = await request(unsaved.port, "GET", `/callback?code=abc123&state=${state}`);
    expect(save.status).toBe(400);
    expect(save.text).toMatch(/generate a new private key/);
    expect(save.text).toMatch(/EACCES/);
    expect(save.text).not.toContain(pem);
    expect(save.text).not.toContain(clientSecret);

    const huge = await start();
    const oversized = await request(huge.port, "POST", "/register", `state=${state}&name=${"n".repeat(20 * 1024)}`);
    expect(oversized.status).toBe(400);
    expect(oversized.text).toMatch(/too large/);
    expect(huge.fetchUrls).toHaveLength(0);
  });
});

interface Harness {
  port: number;
  redirectUrl: string;
  written: AppCredentials[];
  fetchUrls: string[];
}

function registrationBody(overrides: Record<string, string> = {}): string {
  return new URLSearchParams({
    state,
    name: "Software Factory",
    webhook_url: "https://smee.io/channel",
    account: "org",
    org: "acme",
    ...overrides,
  }).toString();
}

async function start(
  overrides: { permissions?: Record<string, string>; status?: number; message?: string; writeError?: Error } = {},
): Promise<Harness> {
  const written: AppCredentials[] = [];
  const fetchUrls: string[] = [];
  const server = createServer();
  openServers.push(server);
  await listen(server);
  const address = server.address();
  if (address === null || typeof address === "string") {
    throw new Error("setup test server did not bind");
  }
  const redirectUrl = `http://127.0.0.1:${address.port}/callback`;
  const fetchMock: typeof fetch = (input) => {
    fetchUrls.push(input instanceof URL ? input.toString() : typeof input === "string" ? input : input.url);
    const body =
      overrides.status !== undefined && overrides.status !== 200
        ? { message: overrides.message ?? "rejected" }
        : {
            id: 12345,
            slug: "software-factory",
            html_url: "https://github.com/apps/software-factory",
            client_id: "Iv1.client",
            client_secret: clientSecret,
            webhook_secret: "whsec-generated",
            pem,
            permissions: overrides.permissions ?? { ...manifest.permissions },
            events: [...manifest.events],
          };
    return Promise.resolve(new Response(JSON.stringify(body), { status: overrides.status ?? 200 }));
  };
  server.on(
    "request",
    createSetupHandler({
      manifest,
      state,
      port: address.port,
      redirectUrl,
      prefill: {},
      fetch: fetchMock,
      writeEnv: (credentials) => {
        if (overrides.writeError !== undefined) {
          throw overrides.writeError;
        }
        written.push(credentials);
      },
    }),
  );
  return { port: address.port, redirectUrl, written, fetchUrls };
}

function request(port: number, method: string, pathname: string, body?: string): Promise<{ status: number; text: string }> {
  return fetch(`http://127.0.0.1:${port}${pathname}`, {
    method,
    headers: body === undefined ? undefined : { "content-type": "application/x-www-form-urlencoded" },
    body,
  }).then(async (response) => ({ status: response.status, text: await response.text() }));
}

function rawRequest(
  port: number,
  options: { method: string; path: string; headers: Record<string, string>; body?: string },
): Promise<{ status: number; text: string }> {
  return new Promise((resolve, reject) => {
    const req = httpRequest(
      { hostname: "127.0.0.1", port, method: options.method, path: options.path, headers: options.headers },
      (res) => {
        const chunks: Buffer[] = [];
        res.on("data", (chunk: Buffer) => {
          chunks.push(chunk);
        });
        res.on("end", () => {
          resolve({ status: res.statusCode ?? 0, text: Buffer.concat(chunks).toString("utf8") });
        });
      },
    );
    req.on("error", reject);
    req.end(options.body);
  });
}

function listen(server: Server): Promise<void> {
  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      resolve();
    });
  });
}

function closeServer(server: Server): Promise<void> {
  return new Promise((resolve) => {
    if (!server.listening) {
      resolve();
      return;
    }
    server.close(() => resolve());
  });
}

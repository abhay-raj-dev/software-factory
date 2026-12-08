import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";

import { parseAppManifest } from "../src/manifest.js";
import { loadConfig } from "../src/config.js";
import {
  parseConversionResponse,
  quoteEnv,
  renderEnvFile,
  writeEnvFile,
  type AppCredentials,
} from "../src/setup-env.js";
import { SetupError } from "../src/setup-error.js";

const repoRoot = path.resolve(import.meta.dirname, "../../..");
const manifest = parseAppManifest(readFileSync(path.join(repoRoot, "apps/github-app/app.yml"), "utf8"));
const example = readFileSync(path.join(repoRoot, ".env.example"), "utf8");

const pem = "-----BEGIN RSA PRIVATE KEY-----\nABC+/=\\secret\n-----END RSA PRIVATE KEY-----\n";

function credentials(overrides: Partial<AppCredentials> = {}): AppCredentials {
  return {
    appId: "12345",
    privateKey: pem,
    webhookSecret: 'whsec-"quoted"\nline',
    htmlUrl: "https://github.com/apps/software-factory",
    slug: "software-factory",
    ...overrides,
  };
}

function conversionBody(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: 12345,
    slug: "software-factory",
    html_url: "https://github.com/apps/software-factory",
    client_id: "Iv1.client",
    client_secret: "client-secret-should-not-leak",
    webhook_secret: credentials().webhookSecret,
    pem,
    permissions: { ...manifest.permissions },
    events: [...manifest.events],
    ...overrides,
  };
}

describe("manifest conversion", () => {
  it("keeps the app id, PEM, and webhook secret and drops the client secret", () => {
    const parsed = parseConversionResponse(conversionBody(), manifest);
    expect(Object.keys(parsed).sort()).toEqual(["appId", "htmlUrl", "privateKey", "slug", "webhookSecret"]);
    expect(parsed.appId).toBe("12345");
    expect(parsed.privateKey).toBe(pem);
    expect(JSON.stringify(parsed)).not.toContain("client-secret-should-not-leak");
  });

  it("refuses a grant that does not match the manifest", () => {
    expect(() =>
      parseConversionResponse(
        conversionBody({ permissions: { ...manifest.permissions, workflows: "write" } }),
        manifest,
      ),
    ).toThrow(/were not written/);
    expect(() => parseConversionResponse(conversionBody({ events: ["issues"] }), manifest)).toThrow(SetupError);
  });
});

describe("env file", () => {
  it("quotes values that Node's env loader can round-trip", () => {
    expect(quoteEnv('a"b\\c\n')).toBe("'a\"b\\c\n'");
    expect(quoteEnv("it's")).toBe('"it\'s"');
    expect(() => quoteEnv('say "it\'s" \\')).toThrow(SetupError);
  });

  it("fills a new .env from the example without dropping dry-run", () => {
    const rendered = renderEnvFile(null, example, credentials());
    expect(rendered).toContain("FACTORY_DRY_RUN=true");
    expect(rendered).toContain("FACTORY_BIND=127.0.0.1:8080");
    expect(rendered).toContain("GITHUB_APP_ID=12345");
    expect(rendered).not.toContain("client-secret-should-not-leak");
    expect(rendered.match(/^GITHUB_APP_PRIVATE_KEY=/gm)).toHaveLength(1);

    const loaded = loadEnvFile(rendered);
    const config = loadConfig(
      {
        GITHUB_WEBHOOK_SECRET: loaded.secret,
        GITHUB_APP_ID: loaded.id,
        GITHUB_APP_PRIVATE_KEY: loaded.key,
        FACTORY_DRY_RUN: loaded.dry,
      },
      () => {
        throw new Error("should not read a key path");
      },
    );
    expect(config.appId).toBe("12345");
    expect(config.webhookSecret).toBe(credentials().webhookSecret);
    expect(config.privateKey).toBe(pem);
    expect(config.dryRun).toBe(true);
  });

  it("replaces only the app credentials in an existing file", () => {
    const existing = [
      "FACTORY_API_TOKEN=keep-me",
      "FACTORY_DRY_RUN=false",
      "GITHUB_APP_ID=1",
      "GITHUB_WEBHOOK_SECRET=old",
      "# GITHUB_APP_PRIVATE_KEY=leave-this-comment",
      "",
    ].join("\n");
    const rendered = renderEnvFile(existing, example, credentials());
    expect(rendered).toContain("FACTORY_API_TOKEN=keep-me");
    expect(rendered).toContain("FACTORY_DRY_RUN=false");
    expect(rendered).toContain("# GITHUB_APP_PRIVATE_KEY=leave-this-comment");
    expect(rendered).toContain("GITHUB_APP_ID=12345");
    expect(rendered).not.toContain("GITHUB_WEBHOOK_SECRET=old");
    expect(rendered).not.toContain("GITHUB_APP_ID=1\n");
  });

  it("writes the file mode 0600 and removes the temp file", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "sf-setup-"));
    try {
      const envPath = path.join(dir, ".env");
      const examplePath = path.join(dir, ".env.example");
      writeFileSync(examplePath, example);
      writeEnvFile(envPath, examplePath, credentials());
      expect(statSync(envPath).mode & 0o777).toBe(0o600);
      expect(() => statSync(`${envPath}.setup.tmp`)).toThrow();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

function loadEnvFile(contents: string): { id: string; secret: string; key: string; dry: string } {
  const dir = mkdtempSync(path.join(tmpdir(), "sf-env-"));
  const file = path.join(dir, ".env");
  try {
    writeFileSync(file, contents, { mode: 0o600 });
    const env = { ...process.env };
    delete env.GITHUB_APP_ID;
    delete env.GITHUB_WEBHOOK_SECRET;
    delete env.GITHUB_APP_PRIVATE_KEY;
    delete env.GITHUB_APP_PRIVATE_KEY_PATH;
    delete env.FACTORY_DRY_RUN;
    const result = spawnSync(
      process.execPath,
      [
        "--env-file",
        file,
        "--eval",
        "process.stdout.write(JSON.stringify({id:process.env.GITHUB_APP_ID,secret:process.env.GITHUB_WEBHOOK_SECRET,key:process.env.GITHUB_APP_PRIVATE_KEY,dry:process.env.FACTORY_DRY_RUN}))",
      ],
      { encoding: "utf8", env },
    );
    expect(result.status).toBe(0);
    return JSON.parse(result.stdout) as { id: string; secret: string; key: string; dry: string };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

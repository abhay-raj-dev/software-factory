import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";

import { parseAppManifest } from "../src/manifest.js";
import { loadConfig } from "../src/config.js";
import {
  APP_PRIVATE_KEY_FILENAME,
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
const secondPem = "-----BEGIN RSA PRIVATE KEY-----\nSECOND-KEY\n-----END RSA PRIVATE KEY-----\n";

function envUpdate(overrides: Partial<{ appId: string; webhookSecret: string }> = {}) {
  return {
    appId: overrides.appId ?? "12345",
    webhookSecret: overrides.webhookSecret ?? credentials().webhookSecret,
    privateKeyPath: APP_PRIVATE_KEY_FILENAME,
  };
}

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

  it("fills a new .env from the example without putting the key in it", () => {
    const rendered = renderEnvFile(null, example, envUpdate());
    expect(rendered).toContain("FACTORY_DRY_RUN=true");
    expect(rendered).toContain("FACTORY_BIND=127.0.0.1:8080");
    expect(rendered).toContain("GITHUB_APP_ID=12345");
    expect(rendered).toContain(`GITHUB_APP_PRIVATE_KEY_PATH=${APP_PRIVATE_KEY_FILENAME}`);
    expect(rendered).not.toMatch(/^GITHUB_APP_PRIVATE_KEY=/m);
    expect(rendered).not.toContain(pem);
    expect(rendered).not.toContain("client-secret-should-not-leak");

    const loaded = loadEnvFile(rendered);
    expect(loaded.key).toBeUndefined();
    const config = loadConfig(
      {
        GITHUB_WEBHOOK_SECRET: loaded.secret,
        GITHUB_APP_ID: loaded.id,
        GITHUB_APP_PRIVATE_KEY_PATH: loaded.path,
        FACTORY_DRY_RUN: loaded.dry,
      },
      (keyPath) => {
        expect(keyPath).toBe(APP_PRIVATE_KEY_FILENAME);
        return pem;
      },
    );
    expect(config.appId).toBe("12345");
    expect(config.webhookSecret).toBe(credentials().webhookSecret);
    expect(config.privateKey).toBe(pem);
    expect(config.dryRun).toBe(true);
  });

  it("replaces a previous multiline private key instead of leaving the body behind", () => {
    const first = renderEnvFile(null, example, envUpdate({ webhookSecret: "first-secret" }));
    const stale = [
      "FACTORY_API_TOKEN=keep-me",
      "FACTORY_DRY_RUN=false",
      "GITHUB_APP_PRIVATE_KEY='-----BEGIN RSA PRIVATE KEY-----",
      "OLDKEYMATERIAL",
      "-----END RSA PRIVATE KEY-----",
      "'",
      first.trimEnd(),
      "",
    ].join("\n");
    const second = renderEnvFile(stale, example, envUpdate({ appId: "99", webhookSecret: "second-secret" }));
    expect(second).toContain("FACTORY_API_TOKEN=keep-me");
    expect(second).toContain("FACTORY_DRY_RUN=false");
    expect(second).not.toContain("OLDKEYMATERIAL");
    expect(second).not.toContain("BEGIN RSA");
    expect(second).not.toMatch(/^GITHUB_APP_PRIVATE_KEY=/m);
    expect(second).not.toContain("first-secret");
    expect(second).toContain("second-secret");
    expect(second.match(/^GITHUB_APP_ID=/gm)).toHaveLength(1);
    expect(second.match(/^GITHUB_WEBHOOK_SECRET=/gm)).toHaveLength(1);
    expect(second.match(/^GITHUB_APP_PRIVATE_KEY_PATH=/gm)).toHaveLength(1);

    const third = renderEnvFile(second, example, envUpdate({ webhookSecret: "third-secret" }));
    expect(third).not.toContain("second-secret");
    expect(third).toContain("third-secret");
    expect(third.match(/^GITHUB_WEBHOOK_SECRET=/gm)).toHaveLength(1);
    const loaded = loadEnvFile(third);
    expect(loaded.secret).toBe("third-secret");
    expect(loaded.key).toBeUndefined();
  });

  it("writes the pem and the env at mode 0600 and replaces the key on a second run", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "sf-setup-"));
    try {
      const envPath = path.join(dir, ".env");
      const examplePath = path.join(dir, ".env.example");
      const pemPath = path.join(dir, APP_PRIVATE_KEY_FILENAME);
      writeFileSync(examplePath, example);
      writeEnvFile(envPath, examplePath, pemPath, credentials());
      writeEnvFile(envPath, examplePath, pemPath, credentials({ privateKey: secondPem, appId: "77" }));
      const envText = readFileSync(envPath, "utf8");
      const pemText = readFileSync(pemPath, "utf8");
      expect(statSync(envPath).mode & 0o777).toBe(0o600);
      expect(statSync(pemPath).mode & 0o777).toBe(0o600);
      expect(pemText).toBe(secondPem.endsWith("\n") ? secondPem : `${secondPem}\n`);
      expect(pemText).not.toContain("ABC+/=\\secret");
      expect(envText).not.toContain("PRIVATE KEY");
      expect(envText).not.toContain("OLDKEY");
      expect(envText).toContain("GITHUB_APP_ID=77");
      expect(() => statSync(`${envPath}.setup.tmp`)).toThrow();
      expect(() => statSync(`${pemPath}.setup.tmp`)).toThrow();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

function loadEnvFile(contents: string): { id?: string; secret?: string; key?: string; path?: string; dry?: string } {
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
        "process.stdout.write(JSON.stringify({id:process.env.GITHUB_APP_ID,secret:process.env.GITHUB_WEBHOOK_SECRET,key:process.env.GITHUB_APP_PRIVATE_KEY,path:process.env.GITHUB_APP_PRIVATE_KEY_PATH,dry:process.env.FACTORY_DRY_RUN}))",
      ],
      { encoding: "utf8", env },
    );
    expect(result.status).toBe(0);
    return JSON.parse(result.stdout) as { id?: string; secret?: string; key?: string; path?: string; dry?: string };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

import { describe, expect, it } from "vitest";

import { ConfigError, loadConfig } from "../src/config.js";

const secret = { GITHUB_WEBHOOK_SECRET: "dev-only-change-me" };

describe("loadConfig", () => {
  it("defaults to a local dry-run against the core", () => {
    const config = loadConfig(secret, () => {
      throw new Error("should not read a file");
    });
    expect(config).toMatchObject({
      host: "127.0.0.1",
      port: 3000,
      webhookSecret: "dev-only-change-me",
      triggerLabel: "factory",
      coreBaseUrl: "http://127.0.0.1:8080",
      dryRun: true,
    });
    expect(config.apiToken).toBeUndefined();
    expect(config.privateKey).toBeUndefined();
  });

  it("requires a webhook secret", () => {
    expect(() => loadConfig({})).toThrow(ConfigError);
  });

  it("rejects a live app that has no credentials", () => {
    expect(() => loadConfig({ ...secret, FACTORY_DRY_RUN: "false" })).toThrow(/private key/);
  });

  it("stays in dry-run when credentials exist and dry-run is explicit", () => {
    const config = loadConfig({
      ...secret,
      FACTORY_DRY_RUN: "true",
      GITHUB_APP_ID: "123",
      GITHUB_APP_PRIVATE_KEY: "-----BEGIN PRIVATE KEY-----\\nabc\\n-----END PRIVATE KEY-----",
      FACTORY_API_TOKEN: "top-secret",
      FACTORY_API_URL: "http://core.internal:8080/ignored",
      FACTORY_TRIGGER_LABEL: "beta",
      GITHUB_APP_PORT: "4000",
    });
    expect(config.dryRun).toBe(true);
    expect(config.appId).toBe("123");
    expect(config.privateKey).toBe("-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----");
    expect(config.apiToken).toBe("top-secret");
    expect(config.coreBaseUrl).toBe("http://core.internal:8080");
    expect(config.triggerLabel).toBe("beta");
    expect(config.port).toBe(4000);
  });

  it("reads the private key from a path and can leave dry-run", () => {
    const config = loadConfig(
      {
        ...secret,
        FACTORY_DRY_RUN: "0",
        GITHUB_APP_ID: "9",
        GITHUB_APP_PRIVATE_KEY_PATH: "/keys/app.pem",
      },
      (path) => {
        expect(path).toBe("/keys/app.pem");
        return "pem-bytes";
      },
    );
    expect(config.dryRun).toBe(false);
    expect(config.privateKey).toBe("pem-bytes");
  });

  it("reports an unreadable private key path", () => {
    expect(() =>
      loadConfig({ ...secret, GITHUB_APP_PRIVATE_KEY_PATH: "/missing.pem" }, () => {
        throw new Error("ENOENT");
      }),
    ).toThrow(/ENOENT/);
  });

  it("rejects a bad port and a non-http core url", () => {
    expect(() => loadConfig({ ...secret, GITHUB_APP_PORT: "0" })).toThrow(/PORT/);
    expect(() => loadConfig({ ...secret, FACTORY_API_URL: "ftp://files" })).toThrow(/FACTORY_API_URL/);
  });
});

import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

import {
  assertRegistrationPolicy,
  buildRegistrationManifest,
  GITHUB_APP_NAME_MAX,
  ManifestError,
  parseAppManifest,
  REFUSED_PERMISSIONS,
} from "../src/manifest.js";
import { extractBlock, parsePermissionDoc } from "../src/permission-doc.js";
import { SetupError } from "../src/setup-error.js";

const repoRoot = path.resolve(import.meta.dirname, "../../..");
const manifestYaml = readFileSync(path.join(repoRoot, "apps/github-app/app.yml"), "utf8");
const docs = readFileSync(path.join(repoRoot, "docs/permissions.md"), "utf8");
const readme = readFileSync(path.join(repoRoot, "README.md"), "utf8");

const EXPECTED_PERMISSIONS = {
  contents: "write",
  issues: "write",
  metadata: "read",
  pull_requests: "write",
};

describe("app manifest", () => {
  const manifest = parseAppManifest(manifestYaml);

  it("matches the v1 grant exactly", () => {
    expect(manifest.public).toBe(false);
    expect(manifest.url).toBe("https://github.com/abhay-raj-dev/software-factory");
    expect(manifest.permissions).toEqual(EXPECTED_PERMISSIONS);
    expect(manifest.events).toEqual(["issue_comment", "issues"]);
    expect([...REFUSED_PERMISSIONS].sort()).toEqual([
      "actions",
      "administration",
      "secrets",
      "workflows",
    ]);
    expect(() => assertRegistrationPolicy(manifest)).not.toThrow();
  });

  it("matches the documented permission and event tables", () => {
    expect(extractBlock(readme, "permissions")).toBe(extractBlock(docs, "permissions"));
    expect(extractBlock(readme, "events")).toBe(extractBlock(docs, "events"));

    const documented = parsePermissionDoc(docs);
    expect(documented.permissions).toEqual(manifest.permissions);
    expect(Object.keys(documented.events).sort()).toEqual([...manifest.events].sort());
    expect(documented.refused).toEqual([...REFUSED_PERMISSIONS]);
    for (const refused of REFUSED_PERMISSIONS) {
      expect(manifest.permissions[refused]).toBeUndefined();
      expect(readme).toContain(refused);
    }
  });

  it("is what the README install commands register", () => {
    expect(readme).toContain("git clone https://github.com/abhay-raj-dev/software-factory.git");
    expect(readme).toContain("cd software-factory");
    expect(readme).toContain("npm --prefix apps/github-app ci && npm --prefix apps/github-app run setup");
    const pkg = readFileSync(path.join(repoRoot, "apps/github-app/package.json"), "utf8");
    expect(pkg).toContain('"setup": "node --import tsx scripts/setup.ts"');
  });

  it("rejects a permission outside the committed shape", () => {
    const extra = manifestYaml.replace(
      "  metadata: read\n",
      "  metadata: read\n  workflows: write\n",
    );
    expect(() => assertRegistrationPolicy(parseAppManifest(extra))).toThrow(/workflows/);
  });

  it("rejects unknown fields, duplicates, and a public app", () => {
    expect(() => parseAppManifest(`${manifestYaml}workflows: write\n`)).toThrow(ManifestError);
    expect(() =>
      parseAppManifest(manifestYaml.replace("public: false", "public: false\nname: Other")),
    ).toThrow(/duplicate key/);
    expect(() => assertRegistrationPolicy(parseAppManifest(manifestYaml.replace("public: false", "public: true")))).toThrow(
      /public/,
    );
  });

  it("builds a registration manifest without widening the grant", () => {
    const registration = buildRegistrationManifest(manifest, {
      webhookUrl: "https://smee.io/channel",
      redirectUrl: "http://127.0.0.1:8787/callback",
      name: "Software Factory Dev",
    });
    expect(Object.keys(registration).sort()).toEqual([
      "default_events",
      "default_permissions",
      "description",
      "hook_attributes",
      "name",
      "public",
      "redirect_url",
      "url",
    ]);
    expect(registration.default_permissions).toEqual(EXPECTED_PERMISSIONS);
    expect(registration.default_events).toEqual(["issue_comment", "issues"]);
    expect(registration.public).toBe(false);
    expect(registration.hook_attributes).toEqual({ url: "https://smee.io/channel", active: true });
    expect(registration).not.toHaveProperty("callback_urls");
    const redirect = "http://127.0.0.1:8787/callback";
    const webhook = "https://smee.io/channel";
    expect(() =>
      buildRegistrationManifest(manifest, { name: "a".repeat(GITHUB_APP_NAME_MAX), webhookUrl: webhook, redirectUrl: redirect }),
    ).not.toThrow();
    expect(() =>
      buildRegistrationManifest(manifest, {
        name: "a".repeat(GITHUB_APP_NAME_MAX + 1),
        webhookUrl: webhook,
        redirectUrl: redirect,
      }),
    ).toThrow(/34/);
    expect(() =>
      buildRegistrationManifest(manifest, {
        webhookUrl: "http://127.0.0.1:3000/hook",
        redirectUrl: "http://127.0.0.1:8787/callback",
      }),
    ).toThrow(SetupError);
  });
});

describe("permission doc parser", () => {
  it("rejects a duplicate permission row", () => {
    const markdown = `<!-- permissions:begin -->
| Permission | Access | Why | Used by |
| --- | --- | --- | --- |
| \`issues\` | \`write\` | Read and comment. | #1 |
| \`issues\` | \`read\` | Again. | #1 |
<!-- permissions:end -->
<!-- events:begin -->
| Event | Why | Used by |
| --- | --- | --- |
| \`issues\` | Label. | #1 |
<!-- events:end -->
<!-- refused:begin -->
- workflows
<!-- refused:end -->
`;
    expect(() => parsePermissionDoc(markdown)).toThrow(/duplicate permission/);
  });
});

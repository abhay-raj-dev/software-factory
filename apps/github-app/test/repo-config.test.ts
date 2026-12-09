import { describe, expect, it } from "vitest";

import {
  AGENTS_PATH,
  FACTORY_PATH,
  readDefaultBranch,
  type ContentsClient,
} from "../src/repo-config.js";

function contentResponse(data: unknown): Promise<{ data: unknown }> {
  return Promise.resolve({ data });
}

function notFound(): Error & { status: number } {
  const error = new Error("Not Found") as Error & { status: number };
  error.status = 404;
  return error;
}

function encode(text: string): { type: "file"; encoding: "base64"; content: string } {
  return { type: "file", encoding: "base64", content: Buffer.from(text, "utf8").toString("base64") };
}

describe("readDefaultBranch", () => {
  it("requests only the default branch and decodes the files", async () => {
    const calls: Array<{ path: string; ref: string }> = [];
    const client: ContentsClient = {
      getContent(params) {
        calls.push({ path: params.path, ref: params.ref });
        if (params.path === FACTORY_PATH) {
          return contentResponse(encode("version: 1\n"));
        }
        if (params.path === AGENTS_PATH) {
          return contentResponse(encode("Use cargo fmt.\n"));
        }
        return contentResponse([
          { type: "file", name: "Cargo.toml" },
          { type: "dir", name: "crates" },
          { type: "file", name: "README.md" },
        ]);
      },
    };

    const files = await readDefaultBranch(client, "acme/widget", "main");

    expect(calls).toEqual([
      { path: FACTORY_PATH, ref: "main" },
      { path: AGENTS_PATH, ref: "main" },
      { path: "", ref: "main" },
    ]);
    expect(calls.every((call) => call.ref === "main")).toBe(true);
    expect(files).toEqual({
      factoryYml: "version: 1\n",
      factoryReadError: null,
      agentsMd: "Use cargo fmt.\n",
      markers: ["Cargo.toml", "README.md"],
    });
  });

  it("treats a missing file as absent and a directory as unreadable", async () => {
    const client: ContentsClient = {
      getContent(params) {
        expect(params.ref).toBe("trunk");
        expect(params.ref).not.toContain("pull");
        if (params.path === FACTORY_PATH) {
          return contentResponse([{ type: "file", name: "not-the-config" }]);
        }
        if (params.path === AGENTS_PATH) {
          return Promise.reject(notFound());
        }
        return Promise.reject(notFound());
      },
    };

    const files = await readDefaultBranch(client, "acme/widget", "trunk");
    expect(files.factoryYml).toBeNull();
    expect(files.factoryReadError).toContain("not a file");
    expect(files.agentsMd).toBeNull();
    expect(files.markers).toEqual([]);
  });

  it("propagates a non-404 contents error", async () => {
    const client: ContentsClient = {
      getContent() {
        const error = new Error("GitHub unavailable") as Error & { status: number };
        error.status = 503;
        return Promise.reject(error);
      },
    };
    await expect(readDefaultBranch(client, "acme/widget", "main")).rejects.toThrow(/unavailable/);
  });
});

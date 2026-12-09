import { splitRepository } from "./handler.js";
import type { DefaultBranchFiles } from "./types.js";

/** Path of the executable config. Always read at the default-branch ref. */
export const FACTORY_PATH = ".github/factory.yml";

/** Path of the advisory agent notes. Always read at the default-branch ref. */
export const AGENTS_PATH = "AGENTS.md";

/**
 * The slice of the GitHub contents API the reader uses.
 * `ref` is the only revision argument, and callers pass the default branch.
 */
export interface ContentsClient {
  getContent(params: {
    owner: string;
    repo: string;
    path: string;
    ref: string;
  }): Promise<{ data: unknown }>;
}

type ReadBody =
  | { kind: "missing" }
  | { kind: "text"; text: string }
  | { kind: "not-file" };

/**
 * Read factory config from `defaultBranch` only.
 *
 * Every contents request sets `ref` to that name. A 404 is a missing file.
 * A directory at `.github/factory.yml` becomes a read error the core can
 * name. Other failures propagate so the webhook can be retried.
 */
export async function readDefaultBranch(
  client: ContentsClient,
  repository: string,
  defaultBranch: string,
): Promise<DefaultBranchFiles> {
  const { owner, repo } = splitRepository(repository);
  const factory = await readPath(client, owner, repo, FACTORY_PATH, defaultBranch);
  const agents = await readPath(client, owner, repo, AGENTS_PATH, defaultBranch);
  const markers = await readMarkers(client, owner, repo, defaultBranch);
  return {
    factoryYml: factory.kind === "text" ? factory.text : null,
    factoryReadError:
      factory.kind === "not-file"
        ? "`.github/factory.yml` on the default branch is not a file"
        : null,
    agentsMd: agents.kind === "text" ? agents.text : null,
    markers,
  };
}

async function readPath(
  client: ContentsClient,
  owner: string,
  repo: string,
  path: string,
  ref: string,
): Promise<ReadBody> {
  let data: unknown;
  try {
    data = (await client.getContent({ owner, repo, path, ref })).data;
  } catch (error) {
    if (isNotFound(error)) {
      return { kind: "missing" };
    }
    throw error;
  }
  return decodeFile(data);
}

async function readMarkers(
  client: ContentsClient,
  owner: string,
  repo: string,
  ref: string,
): Promise<string[]> {
  let data: unknown;
  try {
    data = (await client.getContent({ owner, repo, path: "", ref })).data;
  } catch (error) {
    if (isNotFound(error)) {
      return [];
    }
    throw error;
  }
  if (!Array.isArray(data)) {
    throw new Error("default branch root is not a directory");
  }
  return data.flatMap((entry) => {
    if (!isRecord(entry) || entry.type !== "file" || typeof entry.name !== "string") {
      return [];
    }
    return [entry.name];
  });
}

function decodeFile(data: unknown): ReadBody {
  if (Array.isArray(data) || !isRecord(data) || data.type !== "file") {
    return { kind: "not-file" };
  }
  if (typeof data.content !== "string" || data.encoding !== "base64") {
    return { kind: "not-file" };
  }
  return { kind: "text", text: Buffer.from(data.content.replace(/\s/g, ""), "base64").toString("utf8") };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isNotFound(error: unknown): boolean {
  return isRecord(error) && error.status === 404;
}

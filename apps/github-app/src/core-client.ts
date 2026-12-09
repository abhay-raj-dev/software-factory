import type { CreateRunRequest, HealthResponse, Plan, RunResponse, TransitionRecord } from "./types.js";

export class CoreClientError extends Error {
  readonly status: number;
  readonly responseBody: string;

  constructor(status: number, responseBody: string) {
    super(`factory core returned HTTP ${status}`);
    this.name = "CoreClientError";
    this.status = status;
    this.responseBody = responseBody;
  }
}

export interface CoreClient {
  health(): Promise<HealthResponse>;
  createRun(request: CreateRunRequest): Promise<RunResponse>;
}

export type FetchLike = (input: string | URL, init?: RequestInit) => Promise<Response>;

export function createCoreClient(options: {
  baseUrl: string;
  token?: string;
  fetchImpl?: FetchLike;
}): CoreClient {
  const fetchImpl = options.fetchImpl ?? fetch;
  const headersFor = (json: boolean): Headers => {
    const headers = new Headers({ accept: "application/json" });
    if (json) {
      headers.set("content-type", "application/json");
    }
    if (options.token) {
      headers.set("authorization", `Bearer ${options.token}`);
    }
    return headers;
  };

  return {
    async health() {
      const response = await fetchImpl(endpoint(options.baseUrl, "/health"), {
        method: "GET",
        headers: headersFor(false),
        signal: AbortSignal.timeout(10_000),
      });
      const body = await readBody(response);
      if (!isHealth(body)) {
        throw new Error("factory core returned an unexpected health payload");
      }
      return body;
    },

    async createRun(request) {
      const response = await fetchImpl(endpoint(options.baseUrl, "/v1/runs"), {
        method: "POST",
        headers: headersFor(true),
        body: JSON.stringify(request),
        signal: AbortSignal.timeout(10_000),
      });
      const body = await readBody(response);
      if (!isRunResponse(body)) {
        throw new Error("factory core returned an unexpected run payload");
      }
      return body;
    },
  };
}

function endpoint(baseUrl: string, path: string): URL {
  const base = baseUrl.endsWith("/") ? baseUrl : `${baseUrl}/`;
  return new URL(path.replace(/^\//, ""), base);
}

async function readBody(response: Response): Promise<unknown> {
  const text = await response.text();
  if (!response.ok) {
    throw new CoreClientError(response.status, text);
  }
  try {
    return JSON.parse(text) as unknown;
  } catch {
    throw new Error("factory core returned a body that is not JSON");
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isHealth(value: unknown): value is HealthResponse {
  if (!isRecord(value)) {
    return false;
  }
  return (
    typeof value.status === "string" &&
    typeof value.service === "string" &&
    typeof value.version === "string"
  );
}

function isPlan(value: unknown): value is Plan {
  if (!isRecord(value)) {
    return false;
  }
  const steps = value.steps;
  return (
    typeof value.summary === "string" &&
    typeof value.model === "string" &&
    Array.isArray(steps) &&
    steps.every((step) => typeof step === "string")
  );
}

function isTransition(value: unknown): value is TransitionRecord {
  if (!isRecord(value)) {
    return false;
  }
  return (
    typeof value.from === "string" &&
    typeof value.to === "string" &&
    typeof value.event === "string" &&
    typeof value.at === "string"
  );
}

function isRunResponse(value: unknown): value is RunResponse {
  if (!isRecord(value)) {
    return false;
  }
  const planOk = value.plan === null || isPlan(value.plan);
  const rejectionOk = value.rejection_reason === null || typeof value.rejection_reason === "string";
  const deliveryOk = value.delivery_id === null || typeof value.delivery_id === "string";
  const optionalText = (field: unknown) =>
    field === undefined || field === null || typeof field === "string";
  const transitions = value.transitions;
  const branchOk = value.default_branch === null || typeof value.default_branch === "string";
  const agentsOk = value.agents_md === null || typeof value.agents_md === "string";
  const commentOk = value.intake_comment === null || typeof value.intake_comment === "string";
  const configOk = value.repo_config === null || isRecord(value.repo_config);
  return (
    typeof value.id === "string" &&
    typeof value.stage === "string" &&
    typeof value.repository === "string" &&
    typeof value.issue_number === "number" &&
    typeof value.created_at === "string" &&
    (value.mode === "plan_only" || value.mode === "execute") &&
    planOk &&
    rejectionOk &&
    deliveryOk &&
    branchOk &&
    agentsOk &&
    commentOk &&
    configOk &&
    isConfigError(value.config_error) &&
    optionalText(value.provider_kind) &&
    optionalText(value.model) &&
    optionalText(value.credential_source) &&
    optionalText(value.failure_reason) &&
    optionalText(value.failure_comment) &&
    Array.isArray(transitions) &&
    transitions.every(isTransition)
  );
}

function isConfigError(value: unknown): boolean {
  if (value === null) {
    return true;
  }
  if (!isRecord(value)) {
    return false;
  }
  return typeof value.key === "string" && typeof value.message === "string";
}

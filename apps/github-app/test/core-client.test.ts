import { describe, expect, it } from "vitest";

import { CoreClientError, createCoreClient, type FetchLike } from "../src/core-client.js";
import { sampleRun } from "./helpers.js";

function fetchReturning(
  status: number,
  body: unknown,
  onCall?: (input: string, init?: RequestInit) => void,
): FetchLike {
  return (input, init) => {
    onCall?.(String(input), init);
    return Promise.resolve(
      new Response(JSON.stringify(body), {
        status,
        headers: { "content-type": "application/json" },
      }),
    );
  };
}

describe("createCoreClient", () => {
  it("posts the run and sends the bearer token", async () => {
    const calls: Array<{ input: string; init?: RequestInit }> = [];
    const client = createCoreClient({
      baseUrl: "http://127.0.0.1:8080",
      token: "top-secret",
      fetchImpl: fetchReturning(201, sampleRun(), (input, init) => {
        calls.push({ input, init });
      }),
    });

    const run = await client.createRun({
      repository: "acme/widget",
      delivery_id: "delivery-1",
      issue: {
        number: 42,
        title: "Add a health endpoint",
        body: "",
        labels: ["factory"],
        html_url: "",
      },
    });

    expect(run.id).toBe("run-1");
    expect(run.stage).toBe("plan");
    expect(calls).toHaveLength(1);
    expect(calls[0]?.input).toBe("http://127.0.0.1:8080/v1/runs");
    const headers = new Headers(calls[0]?.init?.headers);
    expect(headers.get("authorization")).toBe("Bearer top-secret");
    expect(headers.get("content-type")).toBe("application/json");
    const rawBody = calls[0]?.init?.body;
    if (typeof rawBody !== "string") {
      throw new Error("expected a string request body");
    }
    expect(JSON.parse(rawBody)).toMatchObject({
      repository: "acme/widget",
      delivery_id: "delivery-1",
    });
  });

  it("omits the authorization header when no token is configured", async () => {
    let headers = new Headers();
    const client = createCoreClient({
      baseUrl: "http://127.0.0.1:8080/",
      fetchImpl: fetchReturning(200, { status: "ok", service: "factory-server", version: "0.1.0" }, (_input, init) => {
        headers = new Headers(init?.headers);
      }),
    });
    const health = await client.health();
    expect(health.service).toBe("factory-server");
    expect(headers.get("authorization")).toBeNull();
  });

  it("raises CoreClientError on a non-2xx response", async () => {
    const client = createCoreClient({
      baseUrl: "http://127.0.0.1:8080",
      fetchImpl: fetchReturning(401, { error: "unauthorized", message: "missing or invalid bearer token" }),
    });
    await expect(client.health()).rejects.toBeInstanceOf(CoreClientError);
    try {
      await client.health();
    } catch (error) {
      expect(error).toBeInstanceOf(CoreClientError);
      expect((error as CoreClientError).status).toBe(401);
    }
  });

  it("rejects a run payload that does not match the contract", async () => {
    const client = createCoreClient({
      baseUrl: "http://127.0.0.1:8080",
      fetchImpl: fetchReturning(200, { id: 1 }),
    });
    await expect(
      client.createRun({
        repository: "acme/widget",
        issue: { number: 1, title: "T", body: "", labels: [], html_url: "" },
      }),
    ).rejects.toThrow(/unexpected run payload/);
  });
});

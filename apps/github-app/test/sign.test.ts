import { createHmac } from "node:crypto";
import { describe, expect, it } from "vitest";

import { signPayload } from "../src/sign.js";

describe("signPayload", () => {
  it("matches GitHub's sha256 hex prefix", () => {
    const payload = "{\"ok\":true}";
    const expected = `sha256=${createHmac("sha256", "secret").update(payload).digest("hex")}`;
    expect(signPayload("secret", payload)).toBe(expected);
    expect(signPayload("secret", payload)).not.toBe(signPayload("other", payload));
  });
});

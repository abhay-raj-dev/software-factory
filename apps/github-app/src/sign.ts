import { createHmac } from "node:crypto";

/** `X-Hub-Signature-256` value for a raw webhook body. */
export function signPayload(secret: string, payload: string): string {
  const digest = createHmac("sha256", secret).update(payload).digest("hex");
  return `sha256=${digest}`;
}

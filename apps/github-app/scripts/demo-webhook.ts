/**
 * Send a signed `issues.labeled` webhook at the local GitHub App.
 *
 * The app must already be running (`npm run dev`). With `FACTORY_DRY_RUN=true`
 * the plan comment is printed in that process instead of posted to GitHub.
 */
import payload from "../fixtures/issues.labeled.json" with { type: "json" };

import { signPayload } from "../src/sign.js";

const port = process.env.GITHUB_APP_PORT?.trim() || "3000";
const secret = process.env.GITHUB_WEBHOOK_SECRET?.trim();
if (!secret) {
  process.stderr.write(
    "GITHUB_WEBHOOK_SECRET is required. Copy .env.example to .env at the repository root.\n",
  );
  process.exit(1);
}

const body = JSON.stringify(payload);
const response = await fetch(`http://127.0.0.1:${port}/api/github/webhooks`, {
  method: "POST",
  headers: {
    "content-type": "application/json",
    "x-github-event": "issues",
    "x-github-delivery": `demo-${Date.now()}`,
    "x-hub-signature-256": signPayload(secret, body),
  },
  body,
});
const text = await response.text();
process.stdout.write(`webhook ${response.status} ${text}\n`);
if (!response.ok) {
  process.exit(1);
}

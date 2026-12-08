/** Issue fields the factory needs. Mapped from a GitHub webhook. */
export interface IssueContext {
  repository: string;
  number: number;
  title: string;
  body: string;
  labels: string[];
  htmlUrl: string;
}

/** JSON body for `POST /v1/runs`. Field names match the Rust API. */
export interface CreateRunRequest {
  repository: string;
  delivery_id?: string;
  issue: {
    number: number;
    title: string;
    body: string;
    labels: string[];
    html_url: string;
  };
}

export interface Plan {
  summary: string;
  steps: string[];
  model: string;
}

export interface TransitionRecord {
  from: string;
  to: string;
  event: string;
  at: string;
}

/** JSON body returned by the factory core. */
export interface RunResponse {
  id: string;
  stage: string;
  repository: string;
  issue_number: number;
  delivery_id: string | null;
  plan: Plan | null;
  rejection_reason: string | null;
  transitions: TransitionRecord[];
  created_at: string;
}

export interface HealthResponse {
  status: string;
  service: string;
  version: string;
}

export interface CommentTarget {
  owner: string;
  repo: string;
  issueNumber: number;
}

/** Posts one issue comment. Tests and dry-run use their own implementations. */
export interface IssueCommenter {
  createComment(target: CommentTarget, body: string): Promise<void>;
}

/**
 * The slice of Octokit the commenter calls.
 * A wrapper in `github.ts` adapts the real client to this shape.
 */
export interface CommentApi {
  rest: {
    issues: {
      createComment(params: {
        owner: string;
        repo: string;
        issue_number: number;
        body: string;
      }): Promise<unknown>;
    };
  };
}

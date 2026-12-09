/** Issue fields the factory needs. Mapped from a GitHub webhook. */
export interface IssueContext {
  repository: string;
  number: number;
  title: string;
  body: string;
  labels: string[];
  htmlUrl: string;
}

/** Files read from the repository default branch. Field names match the Rust API. */
export interface RepoFilesRequest {
  default_branch: string;
  factory_yml: string | null;
  factory_read_error: string | null;
  agents_md: string | null;
  markers: string[];
}

/**
 * Default-branch snapshot the GitHub App passes to the core.
 * `ref` is never a pull request head.
 */
export interface DefaultBranchFiles {
  factoryYml: string | null;
  factoryReadError: string | null;
  agentsMd: string | null;
  markers: string[];
}

/** Reads `.github/factory.yml` and `AGENTS.md` at one default branch. */
export interface RepoConfigSource {
  read(repository: string, defaultBranch: string): Promise<DefaultBranchFiles>;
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
  repo?: RepoFilesRequest;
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
  /** Configured provider. Null when the stub planner is used with no provider. */
  provider_kind?: string | null;
  /** Model recorded on the run. Distinct from `plan.model` when a provider is configured. */
  model?: string | null;
  /** `installation`, `default`, or `demo` when a key was resolved. */
  credential_source?: string | null;
  /** Set when the run failed before planning, for example `missing_credentials`. */
  failure_reason?: string | null;
  /** One-line operator comment. Names an environment variable, never a key. */
  failure_comment?: string | null;
  transitions: TransitionRecord[];
  created_at: string;
  mode: "plan_only" | "execute";
  default_branch: string | null;
  repo_config: Record<string, unknown> | null;
  agents_md: string | null;
  intake_comment: string | null;
  config_error: { key: string; message: string } | null;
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

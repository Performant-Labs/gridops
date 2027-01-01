import type { JobAgentState } from "~/features/agent/agent.functions";
import type { BudgetSource, BuiltinHostBudget } from "~/features/runner-pools/builtin-host";
import type { GitlabPoolConnection } from "~/features/runner-pools/runner-pools.functions";
import { api } from "~/lib/api";

type Page<T> = { authenticated: boolean; items: T[] };

export type PaginatedPage<T> = Page<T> & {
  total: number;
  page: number;
  perPage: number;
};

export type RepositoryPage = PaginatedPage<Repository> & {
  query: string;
};

export type Repository = {
  id: number; fullName: string; private: boolean; archived: boolean; defaultBranch: string;
  htmlUrl: string; permission: string | null; connected: boolean; lastSyncedAt: string; installationId: number;
  accountLogin: string; accountType: string; repositorySelection: string; poolCount: number;
  runCount: number; lastRunAt: string | null;
};

export type RunnerPool = {
  id: string; name: string; scope: string; mode: string; provider: "docker" | "tart"; providers: Array<"docker" | "tart">; labels: string[]; image: string;
  dockerImage: string; tartImage: string; macosRuntime?: "vm" | "native";
  desiredCount: number; minCount: number; maxCount: number; cpuLimit: number; memoryLimitMb: number;
  paused: boolean; state: string; accountLogin: string; repository: string | null; repositoryCount: number;
  provisionFailureCount: number; provisionRetryAt: string | null; provisionCircuitOpen: boolean;
  /** Why the pool is waiting, in the runner manager's words; absent from an older server. */
  provisionWaitReason?: string | null;
  accountCount: number;
  totalRunners: number; onlineRunners: number; busyRunners: number; failedRunners: number;
  outdatedRunners: number; createdAt: string; canManage: boolean;
  /** Set while the built-in runner host is off and the pool has no fleet execution to run on instead. */
  cannotRun?: { code: string; message: string } | null;
  /** The GitLab connections the pool uses, in the pool detail's order; absent from a server before #159. */
  gitlabConnections?: GitlabPoolConnection[];
};

/** The enrolled machine a fleet runner was placed on. */
export type RunnerMachine = { id: string; name: string | null; runtime: "docker" | "native_process" | "tart_vm" | null; os: "linux" | "macos" | "windows" | null; architecture?: "x64" | "arm64" | null };

/** Where a run's jobs ran: an enrolled machine, the GridOps host, or GitHub's own runners. */
export type RunPlatform = {
  kind: "machine" | "host" | "github" | "external"; machine: { id: string; name: string | null } | null;
  runtime: RunnerMachine["runtime"]; os: string | null; architecture: string | null;
};

export type Runner = {
  id: string; name: string; provider: "docker" | "tart"; platform: "github" | "bitbucket" | "gitlab"; status: string; busy: boolean; ephemeral: boolean; os: string;
  architecture: string; containerId: string | null; githubRunnerId: number | null; bitbucketRunnerUuid: string | null;
  failureReason: string | null; registeredAt: string | null; lastHeartbeatAt: string | null;
  createdAt: string; poolId: string; poolName: string; poolPaused: boolean; accountLogin: string;
  repository: string | null; currentJobName: string | null; currentRunId: number | null; machine: RunnerMachine | null; canManage: boolean;
  /** A GitLab runner's id and its connection's address and path (the runner link); null otherwise, absent from an older server. */
  gitlabRunnerId?: number | null; gitlabBaseUrl?: string | null; gitlabScopePath?: string | null;
  /** The scope of the runner's pool, which names the platform the runner registers with; absent from an older server. */
  poolScope?: string;
  /** A GitLab runner's connection name; null otherwise or for a deleted connection, absent from an older server. */
  gitlabConnectionName?: string | null;
  /**
   * The runner is idle and keeps its place although GitHub gives no answer about it, and since when
   * it is marked so (#448): set together, `false` and null otherwise, absent from an older server.
   */
  unansweredPlaceHeld?: boolean; unansweredSince?: string | null;
};

export type WorkflowRun = {
  id: number; workflowName: string; runNumber: number; runAttempt: number; event: string;
  status: string; conclusion: string | null; headBranch: string | null; headSha: string;
  actorLogin: string | null; htmlUrl: string; startedAt: string | null; completedAt: string | null;
  createdAt: string; repository: string; jobCount: number; activeJobs: number; failedJobs: number; canManage: boolean;
  /** Jobs that haven't started yet; 0 once the run has finished. */
  waitingJobs: number;
  runsOn?: RunPlatform[];
  /** Its repository is prioritised in a runner pool. */
  prioritised?: boolean;
};

/**
 * A pool assigned to a queued job's repository, as the run page shows it. Which pool runs the job
 * comes from the same rule as the Overview's queue counts, so they agree.
 * - `ready`: it owns the job and will start or free a runner for it.
 * - `manual`: it can run the job but is in manual mode, so no runner is started for it; the job
 *   waits for one of the pool's own runners.
 * - `standby`: it can run the job and has room, but an earlier pool owns it.
 * - `at_capacity`, `circuit_open`, `paused`, `incompatible`: it won't start a runner for the job.
 * Newer servers may send other statuses.
 */
export type QueuedJobCandidate = {
  id: string; name: string;
  status: "paused" | "circuit_open" | "incompatible" | "manual" | "at_capacity" | "standby" | "ready" | (string & {});
  provider: string | null;
  /** The pool the Overview counts the job under; older servers omit it. */
  owner?: boolean;
  activeRunners: number; busyRunners: number; maximumRunners: number; availableCapacity: number;
};

export type WorkflowRunDetail = Omit<WorkflowRun, "jobCount" | "activeJobs" | "failedJobs" | "runsOn"> & {
  jobs: Array<{ id: number; name: string; status: string; conclusion: string | null; runnerName: string | null;
    runnerGroupName: string | null; labels: string[]; htmlUrl: string; startedAt: string | null; completedAt: string | null;
    liveRunnerId: string | null; archivedLogId: string | null; machine: RunnerMachine | null;
    diagnosis: null | {
      summary: string; requestedLabels: string[];
      candidates: Array<QueuedJobCandidate>;
    } }>;
};

export type WebhookDelivery = {
  id: string; event: string; action: string | null; installationId: number | null;
  repositoryId: number | null; signatureValid: boolean; status: string; error: string | null;
  receivedAt: string; processedAt: string | null; accountLogin: string | null; repository: string | null;
  canRetry: boolean; hasPayload: boolean;
};

export type WebhookPayload = {
  id: string; event: string; payload: unknown | null; payloadBytes: number;
};

export type AuditEvent = {
  id: string; actorLabel: string; action: string; targetType: string; targetId: string | null;
  metadata: string; ipAddress: string | null; createdAt: string;
};

export type LogTarget = {
  id: string; runnerId?: string | null; name: string; status: string; busy: boolean;
  containerId: string | null; updatedAt: string; poolName: string; repository: string | null;
  kind: "live" | "archive"; sizeBytes?: number; jobId: number; runId: number; jobName: string;
  jobStatus: string; jobConclusion: string | null; runNumber: number; workflowName: string;
  machine?: RunnerMachine | null;
};

export type StructuredJobLog = {
  id: number; runId: number; runNumber: number; workflowName: string; repository: string;
  name: string; status: string; conclusion: string | null; startedAt: string | null;
  completedAt: string | null; source: "github" | "runner" | "pending"; truncated: boolean;
  metadataWarning: string | null; hiddenDiagnosticLines: number; lineCount: number;
  annotations: Array<{ level: "error" | "warning"; message: string; stepNumber: number; stepName: string }>;
  steps: Array<{
    number: number; name: string; status: string; conclusion: string | null;
    startedAt: string | null; completedAt: string | null;
    lines: Array<{ timestamp: string | null; text: string; level: "output" | "group" | "command" | "error" | "warning" | "notice" }>;
  }>;
  /** Fix-with-agent availability for this job; missing from servers without the agent. */
  agent?: JobAgentState;
};

export type SettingsPage = {
  authenticated: boolean;
  data: null | {
    configuration: {
      githubOAuth: boolean; githubAppControl: boolean; webhookActive: boolean; webhookVerification: boolean;
      secureStorage: boolean; runnerManager: boolean; installationTokens: boolean;
      callbackUrl: string; webhookUrl: string;
    };
    githubApp: null | { slug: string; appUrl: string; installUrl: string };
    installations: Array<{
      id: number; accountLogin: string; accountType: string; accountAvatarUrl: string | null;
      repositorySelection: string; permission: string; suspended: boolean; lastSyncedAt: string | null;
      poolCount: number; manageUrl: string;
    }>;
    manager: {
      ok: boolean; dockerVersion?: string; apiVersion?: string; hostName?: string; availableCpus?: number;
      totalMemoryMb?: number; provisioningPaused?: boolean; error?: string;
      /** What the manager has been told about the built-in host, and whether it has Docker access at all. */
      builtinHost?: { enabled: boolean | null; dockerAvailable: boolean };
      capacity?: {
        cpuBudget: number; memoryBudgetMb: number; maxRunners: number;
        /** Where each figure comes from; absent from a manager that predates the budget setting. */
        budgetSource?: { cpu: BudgetSource; memory: BudgetSource };
        active: { activeRunners: number; cpu: number; memoryMb: number };
        reserved: { activeRunners: number; cpu: number; memoryMb: number };
      };
      disk?: { totalMb: number; availableMb: number; minimumFreeMb: number };
      /**
       * The Tart host's macOS VM slots as the runner manager counts them, with the Tart agent's own
       * runner cap (`agentMaxRunners`) and the manager's warning when that cap is below the slot
       * limit. Null without a Tart agent; absent from an older server.
       */
      tartVmSlots?: null | {
        limit: number; inUse: number; free: number;
        agentMaxRunners?: number | null; warning?: string | null;
      };
    };
    settings: { logRetentionDays: number; logStorageBudgetMb: number; webhookRetentionDays: number; auditRetentionDays: number;
      reconcileIntervalSeconds: number; githubSyncIntervalSeconds: number; autoUpdateImages: boolean; provisioningPaused: boolean;
      builtinRunnerHostEnabled: boolean;
      /** The built-in host's budget as set in GridOps; absent from an older server. */
      builtinRunnerHostBudget?: BuiltinHostBudget;
      /** The Tart host's macOS VM slots (1 or 2); absent from an older server. */
      macosVmSlots?: number };
    user: { id: string; login: string; role: "admin" | "member" };
    users: Array<{ id: string; login: string; name: string | null; avatarUrl: string | null;
      role: "admin" | "member"; lastLoginAt: string; canDemote: boolean }>;
  };
};

const paginatedUrl = (path: string, page: number) => `${path}?page=${page}&perPage=25`;

export const getRunnerPoolsPage = ({ page = 1 }: { page?: number } = {}) =>
  api<PaginatedPage<RunnerPool>>(paginatedUrl("/api/v1/runner-pools", page));
export const getRunnersPage = ({ page = 1, pool }: { page?: number; pool?: string } = {}) =>
  api<PaginatedPage<Runner>>(`${paginatedUrl("/api/v1/runners", page)}${pool ? `&pool=${encodeURIComponent(pool)}` : ""}`);
export const getRepositoriesPage = ({ query = "", page = 1 }: { query?: string; page?: number } = {}) =>
  api<RepositoryPage>(`/api/v1/repositories?q=${encodeURIComponent(query)}&page=${page}&perPage=50`);
export const getWorkflowRunsPage = ({ page = 1 }: { page?: number } = {}) =>
  api<PaginatedPage<WorkflowRun>>(paginatedUrl("/api/v1/workflow-runs", page));
export const getWebhooksPage = ({ page = 1 }: { page?: number } = {}) =>
  api<PaginatedPage<WebhookDelivery> & { failedTotal: number }>(paginatedUrl("/api/v1/webhooks", page));
export const getAuditLogPage = ({ page = 1 }: { page?: number } = {}) =>
  api<PaginatedPage<AuditEvent>>(paginatedUrl("/api/v1/audit", page));
export const getLiveLogsPage = ({ page = 1, target }: { page?: number; target?: string } = {}) =>
  api<PaginatedPage<LogTarget>>(`${paginatedUrl("/api/v1/log-streams", page)}${target ? `&target=${encodeURIComponent(target)}` : ""}`);
export const getSettingsPage = () => api<SettingsPage>("/api/v1/settings");

export const getWorkflowRunDetailAction = ({ data }: { data: { runId: number } }) =>
  api<WorkflowRunDetail>(`/api/v1/workflow-runs/${data.runId}`);
export const syncGitHubAction = () => api<{ repositories: number }>("/api/v1/repositories/sync", { method: "POST" });
export const workflowRunAction = ({ data }: { data: { runId: number; action: "cancel" | "force-cancel" | "rerun" | "rerun-failed" } }) =>
  api<{ ok: true }>(`/api/v1/workflow-runs/${data.runId}/action`, { method: "POST", body: { action: data.action } });
export const runnerLogsAction = ({ data }: { data: { runnerId: string } }) =>
  api<{ runnerId: string; name: string; logs: string }>(`/api/v1/runners/${data.runnerId}/logs`);
export const archivedLogsAction = ({ data }: { data: { streamId: string } }) =>
  api<{ streamId: string; name: string; logs: string }>(`/api/v1/log-streams/${data.streamId}/logs`);
export const getWorkflowJobLogAction = ({ data }: { data: { jobId: number } }) =>
  api<StructuredJobLog>(`/api/v1/workflow-jobs/${data.jobId}/logs`);
export const searchAction = ({ data }: { data: { query: string } }) =>
  api<Array<{ kind: string; id: string; title: string; subtitle: string; href: string }>>(`/api/v1/search?q=${encodeURIComponent(data.query)}`);
export const retryWebhookAction = ({ data }: { data: { deliveryId: string } }) =>
  api<{ ok: true }>(`/api/v1/webhooks/${data.deliveryId}/retry`, { method: "POST" });
export const dismissFailedWebhooksAction = () =>
  api<{ ok: true; dismissed: number }>("/api/v1/webhooks/dismiss-failed", { method: "POST" });
export const getWebhookPayloadAction = ({ data }: { data: { deliveryId: string } }) =>
  api<WebhookPayload>(`/api/v1/webhooks/${encodeURIComponent(data.deliveryId)}`);
export const saveSettingsAction = ({ data }: { data: {
  logRetentionDays: number; logStorageBudgetMb: number; webhookRetentionDays: number; auditRetentionDays: number;
  reconcileIntervalSeconds: number; githubSyncIntervalSeconds: number; autoUpdateImages: boolean; provisioningPaused: boolean;
  macosVmSlots?: number;
} }) => api<{ ok: true }>("/api/v1/settings", { method: "PUT", body: data });
export const updateUserRoleAction = ({ data }: { data: { userId: string; role: "admin" | "member" } }) =>
  api<{ ok: true }>(`/api/v1/users/${encodeURIComponent(data.userId)}/role`, { method: "PUT", body: { role: data.role } });
export const createGitHubAppManifestAction = ({ data }: { data: {
  ownerType: "user" | "organization"; organization?: string; name?: string;
} }) => api<{ action: string; state: string; manifest: string; webhookActive: boolean }>(
  "/api/v1/github-app/manifest",
  { method: "POST", body: data },
);

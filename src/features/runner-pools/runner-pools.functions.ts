import {
  type CreateRunnerPoolInput,
  type UpdateRunnerPoolInput,
  parseCreateRunnerPoolInput,
  parseUpdateRunnerPoolInput,
} from "./schemas";
import { api } from "~/lib/api";
import type { CannotRun } from "./builtin-host";
import type { RunnerHost } from "./resource-risk";

/** A GitLab connection as a pool's options and detail carry it (#138). */
export type GitlabPoolConnection = { id: string; name: string; baseUrl: string; scopeKind: "project" | "group"; scopePath: string };

type BaseOptions = {
  installations: Array<{ id: number; accountLogin: string; accountType: string }>;
  repositories: Array<{ id: number; installationId: number; fullName: string; private: boolean }>;
  runnerGroups: Array<{ installationId: number; id: number; name: string; visibility: string; isDefault: boolean }>;
  bitbucketConnections: Array<{ id: string; name: string; workspace: string; workspaceUuid: string }>;
  /** Every GitLab connection a new pool may target. Absent from a server before #138. */
  gitlabConnections?: GitlabPoolConnection[];
};

export type RunnerGroupOption = {
  id: number;
  name: string;
  visibility: string;
  isDefault: boolean;
};

export type RepositoryOption = {
  id: number;
  installationId: number;
  accountLogin: string;
  accountType: string;
  fullName: string;
  private: boolean;
};

export type RunnerPoolOptions = (BaseOptions & {
  authenticated: false;
  installUrl: null;
  defaults: null;
}) | (BaseOptions & {
  authenticated: true;
  installUrl: string;
  /** Off: pools run on enrolled machines only. */
  builtinRunnerHostEnabled?: boolean;
  defaults: {
    provider: "docker" | "tart"; providers: Array<"docker" | "tart">; image: string; dockerImage: string; tartImage: string; macosRuntime: "vm" | "native"; labels: string[]; cpuLimit: number; memoryLimitMb: number;
    desiredCount: number; minCount: number; maxCount: number; autoscalingEnabled: boolean;
    queueScaleFactor: number; idleTimeoutMinutes: number; runnerGroupId: number;
    maxCpuLimit: number; maxMemoryLimitMb: number;
    runnerHost?: RunnerHost;
  };
});

export type RunnerPoolDetail = {
  id: string;
  installationId: number;
  repositoryId: number | null;
  repository: string | null;
  repositoryIds: number[];
  repositories: Array<RepositoryOption & { prioritised?: boolean }>;
  priorityRepositoryIds: number[];
  priorityWaitMinutes: number;
  bitbucketConnections: Array<{ id: string; name: string; workspace: string; workspaceUuid: string }>;
  bitbucketConnectionIds: string[];
  /** The GitLab connections the pool uses (only those). Absent from a server before #138. */
  gitlabConnections?: GitlabPoolConnection[];
  gitlabConnectionIds?: string[];
  /** Whether a GitLab pool's runners also take jobs with no tags. */
  runUntagged?: boolean;
  /** "Choose first" (#310): taken before the other pools that can run a job. Absent from a server before #310. */
  chooseFirst?: boolean;
  /** "Choose last" (#310): takes only the overflow of the other pools that can run a job. Absent from a server before #310. */
  chooseLast?: boolean;
  accountLogin: string;
  name: string;
  scope: "repository" | "organization" | "gitlab";
  mode: "ephemeral" | "persistent";
  provider: "docker" | "tart";
  providers: Array<"docker" | "tart">;
  labels: string[];
  image: string;
  dockerImage: string;
  tartImage: string;
  macosRuntime: "vm" | "native";
  desiredCount: number;
  minCount: number;
  maxCount: number;
  cpuLimit: number;
  memoryLimitMb: number;
  maxCpuLimit?: number;
  maxMemoryLimitMb?: number;
  /** The built-in runner host those limits belong to. */
  runnerHost?: RunnerHost;
  /** Whether runners may start on the machine GridOps runs on. */
  builtinRunnerHostEnabled?: boolean;
  /** Set while the host is off and the pool has no fleet execution to run on instead. */
  cannotRun?: { code: string; message: string } | null;
  runnerGroupId: number;
  paused: boolean;
  state: string;
  autoscalingEnabled: boolean;
  queueScaleFactor: number;
  idleTimeoutMinutes: number;
  configurationVersion: number;
  provisionFailureCount: number;
  provisionRetryAt: string | null;
  provisionCircuitOpen: boolean;
  /** Why the pool is waiting, in the runner manager's words; null when it is not. Absent from an older server. */
  provisionWaitReason?: string | null;
  canManage: boolean;
};

export type RunnerPoolEvent = {
  id: string; runnerId: string | null; level: "info" | "warning" | "error"; event: string;
  message: string; metadata: string; createdAt: string;
  capacitySnapshot?: {
    cpuBudget: number; memoryBudgetMb: number; maxRunners: number;
    active: { activeRunners: number; cpu: number; memoryMb: number };
    reserved: { activeRunners: number; cpu: number; memoryMb: number };
  };
};

export const getCreateRunnerPoolOptions = () => api<RunnerPoolOptions>("/api/v1/runner-pools/options");
export const getRunnerPoolAction = ({ data }: { data: { poolId: string } }) =>
  api<RunnerPoolDetail>(`/api/v1/runner-pools/${data.poolId}`);
export const getRunnerPoolEvents = (poolId: string, page = 1, signal?: AbortSignal) =>
  api<{ authenticated: boolean; items: RunnerPoolEvent[]; total: number; page: number; perPage: number }>(
    `/api/v1/runner-pools/${encodeURIComponent(poolId)}/events?page=${page}&perPage=25`,
    { signal },
  );
export const getInstallationRunnerGroups = (installationId: number, signal?: AbortSignal) =>
  api<{ items: RunnerGroupOption[] }>(`/api/v1/installations/${installationId}/runner-groups`, { signal });
export const getInstallationRepositories = (installationId: number, signal?: AbortSignal) =>
  api<{ items: RepositoryOption[] }>(`/api/v1/installations/${installationId}/repositories`, { signal });
export const getRunnerPoolRepositories = (signal?: AbortSignal) =>
  api<{ items: RepositoryOption[] }>("/api/v1/runner-pools/repositories", { signal });

export function createRunnerPoolAction({ data }: { data: CreateRunnerPoolInput }) {
  const input = parseCreateRunnerPoolInput(data);
  return api<{ id: string; cannotRun?: CannotRun }>("/api/v1/runner-pools", { method: "POST", body: input });
}

/**
 * `dockerImageOptional` is the settings form's word that the pool's platform has a default Docker
 * image; like `poolId` it is never sent in the request body.
 */
export function updateRunnerPoolAction({ data }: { data: UpdateRunnerPoolInput & { poolId: string; dockerImageOptional?: boolean } }) {
  const { poolId, dockerImageOptional, ...values } = data;
  const input = parseUpdateRunnerPoolInput(values, { dockerImageOptional });
  return api<{ ok: true; configurationVersion: number; rollingReplacement: boolean }>(
    `/api/v1/runner-pools/${poolId}`,
    { method: "PUT", body: input },
  );
}

export function runnerPoolAction({ data }: { data: {
  action: "pause" | "resume" | "retry" | "reconcile" | "delete" | "scale";
  poolId: string;
  desiredCount?: number;
} }) {
  if (data.action === "delete") return api<{ ok: true; deleting?: true }>(`/api/v1/runner-pools/${data.poolId}`, { method: "DELETE" });
  return api<{ ok: true }>(`/api/v1/runner-pools/${data.poolId}/action`, {
    method: "POST", body: { action: data.action, desiredCount: data.desiredCount },
  });
}

export function runnerAction({ data }: { data: {
  runnerId: string;
  action: "start" | "stop" | "pause" | "resume" | "restart" | "rebuild" | "delete";
} }) {
  return api<{ ok: true }>(`/api/v1/runners/${data.runnerId}/action`, { method: "POST", body: { action: data.action } });
}

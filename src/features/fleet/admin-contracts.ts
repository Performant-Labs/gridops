/**
 * Browser contracts for fleet administration: host lifecycle, backend
 * enablement, CI targets, pool execution profiles and API tokens.
 */
import { z } from "zod";
import { fleetCounterSchema, fleetIdSchema, fleetTimestampSchema } from "./contracts";
import { hostReadV1Schema } from "./query-contracts";

const safeInteger = z.number().int().min(0).max(Number.MAX_SAFE_INTEGER);

export const hostLifecycleSchema = z.enum(["active", "paused", "draining", "maintenance"]);
export const lifecycleRequestSchema = z.strictObject({
  expectedRevision: fleetCounterSchema,
  lifecycle: hostLifecycleSchema,
});
export const backendEnabledRequestSchema = z.strictObject({ enabled: z.boolean() });

/** The most runners a machine may be set to hold prepared but not yet started (#318). */
export const MAX_PENDING_PREPARES_LIMIT = 64;
const pendingPrepares = z.number().int().min(1).max(MAX_PENDING_PREPARES_LIMIT);

/**
 * Any of the three figures, each at least 1, and the machine's prepare cap (#318);
 * the server also bounds the figures by what the machine reports.
 */
export const budgetRequestSchema = z.strictObject({
  cpuMillis: safeInteger.min(1).optional(),
  memoryMib: safeInteger.min(1).optional(),
  diskBytes: safeInteger.min(1).optional(),
  maxPendingPrepares: pendingPrepares.optional(),
}).refine((value) => Object.keys(value).length > 0, { message: "Set at least one budget figure." });
export const budgetResultSchema = z.strictObject({
  budget: z.strictObject({
    cpuMillis: safeInteger,
    memoryMib: safeInteger,
    diskBytes: safeInteger,
    maxPendingPrepares: pendingPrepares.optional(),
  }),
});
export type BudgetRequest = z.infer<typeof budgetRequestSchema>;

export const fleetTargetSchema = z.strictObject({
  id: fleetIdSchema,
  kind: z.enum(["github_repository", "github_organization"]),
  label: z.string().min(1).max(512),
});
export const fleetTargetListSchema = z.strictObject({ items: z.array(fleetTargetSchema).max(10_000) });

export const grantPolicySchema = z.strictObject({
  allowSchedule: z.boolean(),
  allowNative: z.boolean(),
  allowDockerSocket: z.boolean(),
});
export const hostGrantSchema = grantPolicySchema.extend({
  targetId: fleetIdSchema,
  label: z.string().min(1).max(512),
});
export const hostGrantListSchema = z.strictObject({ items: z.array(hostGrantSchema).max(10_000) });

// Pool IDs are GridOps' own identifiers, not fleet UUIDs.
export const fleetPoolIdSchema = z.string().min(1).max(128).regex(/^[A-Za-z0-9._-]+$/);

/** The size of the in-memory /tmp of a pool that never set one (#502). */
export const DEFAULT_IN_MEMORY_TMP_MIB = 1024;

export const platformInputSchema = z.strictObject({
  id: fleetIdSchema.optional(),
  runtimeKind: z.enum(["docker", "native_process", "tart_vm"]),
  executionOs: z.enum(["linux", "macos", "windows"]),
  architecture: z.enum(["x64", "arm64"]),
  image: z.string().trim().min(1).max(512),
  requiresDockerSocket: z.boolean(),
});
export const profileInputSchema = z.strictObject({
  enabled: z.boolean(),
  placement: z.enum(["machines", "machines_first", "host_first"]),
  mode: z.enum(["ephemeral", "persistent"]),
  cpuMillis: safeInteger.min(1).max(0xffff_ffff),
  memoryMib: safeInteger.min(1).max(0xffff_ffff),
  diskBytes: safeInteger,
  platforms: z.array(platformInputSchema).max(12),
  // In-memory /tmp (#394) and its size (#502); left out, the pool keeps what it has.
  inMemoryTmp: z.boolean().optional(),
  inMemoryTmpMib: safeInteger.min(1).max(0xffff_ffff).optional(),
});
export const profileSchema = profileInputSchema.extend({
  platforms: z.array(platformInputSchema.extend({ id: fleetIdSchema, revision: fleetCounterSchema })).max(12),
  targetIds: z.array(fleetIdSchema).max(10_000),
  // Pinned machines (#131); a server from before pinning sends none.
  hostIds: z.array(fleetIdSchema).max(64).default([]),
  // Exclusive labels (#134); a server from before it sends none.
  exclusiveLabels: z.boolean().default(false),
  // In-memory /tmp (#394); a server from before it sends none.
  inMemoryTmp: z.boolean().default(false),
  // Its size (#502); a server from before it sends none and gives every pool this one.
  inMemoryTmpMib: safeInteger.min(1).max(0xffff_ffff).default(DEFAULT_IN_MEMORY_TMP_MIB),
  // First on shared machines (#461); a server from before it sends none.
  firstOnSharedMachines: z.boolean().default(false),
});
export const profileResultSchema = z.strictObject({ item: profileSchema.nullable() });
export const savedProfileResultSchema = z.strictObject({ item: profileSchema });

export const agentLogSchema = z.strictObject({
  id: z.number().int(),
  loggedAt: z.number().int(),
  level: z.enum(["error", "warn", "info", "debug", "trace"]),
  target: z.string().max(128),
  message: z.string().max(8192),
});
export const agentLogListSchema = z.strictObject({ items: z.array(agentLogSchema).max(1000) });
export type AgentLog = z.infer<typeof agentLogSchema>;

export const queuedRunnerSchema = z.strictObject({
  runnerId: z.string().min(1).max(128),
  runnerName: z.string().max(256).nullable(),
  reason: z.string().max(64).nullable(),
  queuedAt: z.number().int().nonnegative(),
});
/** A machine that could run the pool's work but is held back by unconfirmed placements. */
export const blockedHostSchema = z.strictObject({
  hostId: fleetIdSchema,
  name: z.string().max(256),
  unconfirmed: z.number().int().positive(),
  since: safeInteger,
});
export const poolQueueSchema = z.strictObject({
  items: z.array(queuedRunnerSchema).max(50),
  blockedHosts: z.array(blockedHostSchema).max(1_000),
});
/** A pool's runner counts, whether GridOps sets the maximum itself, and the places per machine (#461). */
export const poolCapacitySchema = z.object({
  minCount: z.number().int().nonnegative(),
  desiredCount: z.number().int().nonnegative(),
  maxCount: z.number().int().nonnegative(),
  // A server from before the automatic limit sends neither.
  automatic: z.boolean().default(false),
  machines: z.array(z.object({ hostId: fleetIdSchema, name: z.string(), places: z.number().int().nonnegative() })).default([]),
  // Runners that take none of these places; an older server doesn't send it (#492).
  runnersWithoutPlace: z.number().int().nonnegative().default(0),
  // null: it couldn't be read, so it is unknown.
  emptyPlaces: z.object({
    waitingJobs: z.number().int().nonnegative(),
    machines: z.array(z.object({ hostId: fleetIdSchema, name: z.string(), places: z.number().int().positive(), since: safeInteger, cause: z.string() })),
  }).nullish(),
  // The places of idle runners GitHub gives no answer about, and the earliest mark (#448). null: unknown; an older server doesn't send it.
  silentRunners: z.object({ places: z.number().int().nonnegative(), since: safeInteger.nullable() }).nullish(),
});
export type PoolCapacity = z.infer<typeof poolCapacitySchema>;
export type QueuedRunner = z.infer<typeof queuedRunnerSchema>;
export type BlockedHost = z.infer<typeof blockedHostSchema>;

/** Each machine's runners, CPU load and memory over time, for the overview chart. */
const machineLoadSchema = z.strictObject({
  runners: z.number().nonnegative(),
  cpuPercent: z.number().nonnegative().nullable(),
  memoryPercent: z.number().nonnegative().nullable(),
});
export const fleetWorkloadSchema = z.strictObject({
  machines: z.array(z.strictObject({
    id: z.string().min(1).max(128),
    name: z.string().max(256),
    cpuMillis: z.number().int().nullable(),
    memoryMib: z.number().int().nullable(),
  })).max(1_000),
  points: z.array(z.strictObject({
    recordedAt: z.number().int(),
    machines: z.array(machineLoadSchema).max(1_000),
  })).max(1_000),
});
export type FleetWorkload = z.infer<typeof fleetWorkloadSchema>;
export type WorkloadWindow = "24h" | "7d" | "30d";

/**
 * A placement an administrator can repair: one whose last command nobody answered, which keeps its
 * machine from taking work, or a running one lost with its machine (`release_lost`, #422).
 */
export const unconfirmedPlacementSchema = z.strictObject({
  placementId: fleetIdSchema,
  runnerId: z.string().max(128).nullable(),
  runnerName: z.string().max(256).nullable(),
  poolId: z.string().min(1).max(128),
  poolName: z.string().max(256).nullable(),
  since: safeInteger,
  command: z.strictObject({ kind: z.string().min(1).max(64), issuedAt: safeInteger, interrupted: z.boolean() }).nullable(),
  repair: z.enum(["reinspect", "release", "release_lost"]),
});
export const unconfirmedListSchema = z.strictObject({ items: z.array(unconfirmedPlacementSchema).max(1_000) });
/** What a delete returns: the machine that is gone. */
export const deletedHostSchema = z.strictObject({ hostId: fleetIdSchema });
/** A start-gate lift (#397): whether it lifted a gate or found none, and the machine's read after it. */
export const startGateLiftResultSchema = z.strictObject({
  status: z.enum(["lifted", "not_gated"]),
  item: hostReadV1Schema,
});
export type StartGateLiftResult = z.infer<typeof startGateLiftResultSchema>;
export const repairResultSchema = z.strictObject({ repaired: z.array(fleetIdSchema).max(64) });
export type UnconfirmedPlacement = z.infer<typeof unconfirmedPlacementSchema>;

/** The token scopes, in the order the server stores them. No scope implies another. */
export const apiTokenScopes = [
  "fleet:read", "fleet:enroll", "fleet:approve", "fleet:operate", "fleet:retire", "pools:read", "pools:manage", "fleet:recover",
  "timing:read",
] as const;
export const apiTokenScopeSchema = z.enum(apiTokenScopes);
export const API_TOKEN_DEFAULT_DAYS = 90;
export const API_TOKEN_MAX_DAYS = 365;
export const API_TOKEN_MAX_NAME_CHARS = 64;

// Counted in code points and free of control characters, as the server checks it.
export const apiTokenNameSchema = z.string().refine((value) => {
  const length = [...value].length;
  return length > 0 && length <= API_TOKEN_MAX_NAME_CHARS && !/\p{Cc}/u.test(value);
}, "Name must be 1–64 characters without control characters");
const scopeList = z.array(apiTokenScopeSchema).min(1).max(apiTokenScopes.length)
  .refine((scopes) => new Set(scopes).size === scopes.length, "Duplicate scope");

export const createApiTokenRequestSchema = z.strictObject({
  name: apiTokenNameSchema,
  scopes: scopeList,
  expiresInDays: fleetCounterSchema.max(API_TOKEN_MAX_DAYS).optional(),
});

/**
 * Everything about a token except its secret. Strict, so a list or replay
 * item that ever carried `tokenSecret`, a verifier or any other extra field
 * is rejected instead of being kept in memory.
 */
export const apiTokenSchema = z.strictObject({
  id: fleetIdSchema,
  name: apiTokenNameSchema,
  displayPrefix: z.string().regex(/^[A-Za-z0-9_-]{8}$/),
  scopes: scopeList,
  createdAt: fleetTimestampSchema,
  expiresAt: fleetTimestampSchema,
  lastUsedAt: fleetTimestampSchema.nullable(),
  revokedAt: fleetTimestampSchema.nullable(),
});
export const apiTokenListSchema = z.strictObject({ items: z.array(apiTokenSchema).max(10_000) });
export const apiTokenResultSchema = z.strictObject({ token: apiTokenSchema });

// `gat_` plus a canonical, unpadded base64url encoding of 32 bytes.
const apiTokenSecretSchema = z.string().regex(/^gat_[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/);

/**
 * `201` carries the plaintext once, flattened beside the metadata; a replay of
 * the same key is `200` with the metadata only. Both normalise to one union so
 * callers cannot mistake a replay for a fresh secret.
 */
export const createApiTokenResultSchema = z.union([
  apiTokenSchema.extend({ tokenSecret: apiTokenSecretSchema })
    .refine((value) => value.tokenSecret.slice(4, 12) === value.displayPrefix, "Prefix must match the secret")
    .transform(({ tokenSecret, ...token }) => ({ status: "created" as const, token, secret: tokenSecret })),
  apiTokenResultSchema.transform(({ token }) => ({ status: "replay" as const, token })),
]);

export type HostLifecycle = z.infer<typeof hostLifecycleSchema>;
export type GrantPolicy = z.infer<typeof grantPolicySchema>;
export type HostGrant = z.infer<typeof hostGrantSchema>;
export type FleetTarget = z.infer<typeof fleetTargetSchema>;
export type ProfileInput = z.input<typeof profileInputSchema>;
export type PlatformInput = z.input<typeof platformInputSchema>;
export type Profile = z.infer<typeof profileSchema>;
export type ApiTokenScope = z.infer<typeof apiTokenScopeSchema>;
export type ApiToken = z.infer<typeof apiTokenSchema>;
export type CreateApiTokenRequest = z.input<typeof createApiTokenRequestSchema>;
export type CreateApiTokenResult = z.infer<typeof createApiTokenResultSchema>;
